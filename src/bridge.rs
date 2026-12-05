use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::{
    config::{MAX_ACTIVE_REQUESTS, MAX_QUEUE_BYTES, MAX_QUEUE_REQUESTS, Model},
    wire::{Protocol, WireReply},
};

#[derive(Clone, Default)]
pub(crate) struct Bridge(Arc<Mutex<BTreeMap<String, Inbox>>>);

struct Inbox {
    protocol: Protocol,
    configured: bool,
    pending: BTreeMap<Uuid, Pending>,
    buffered: VecDeque<Request>,
    buffered_bytes: usize,
}

struct Pending {
    session: Session,
    sender: oneshot::Sender<WireReply>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Session {
    pub session_id: Uuid,
    pub model_id: String,
    pub protocol: Protocol,
    pub stream: bool,
    pub conversation_id: Option<String>,
    pub received_at: u64,
}

#[derive(Serialize)]
pub(crate) struct Request {
    #[serde(flatten)]
    session: Session,
    request: Value,
    active: bool,
}

#[derive(Serialize)]
pub(crate) struct ModelStatus {
    model_id: String,
    protocol: Protocol,
    configured: bool,
    buffered_requests: usize,
    active_requests: usize,
}

#[derive(Debug)]
pub(crate) enum EnqueueError {
    Full,
    Unavailable,
}

pub(crate) struct Waiting {
    bridge: Bridge,
    session: Session,
    pub receiver: oneshot::Receiver<WireReply>,
}

impl Bridge {
    pub fn configure(&self, models: &[Model]) {
        let mut inboxes = self.inboxes();
        for inbox in inboxes.values_mut() {
            inbox.configured = false;
        }
        for model in models {
            let inbox = inboxes.entry(model.id.clone()).or_insert_with(|| Inbox {
                protocol: model.protocol,
                configured: true,
                pending: BTreeMap::new(),
                buffered: VecDeque::new(),
                buffered_bytes: 0,
            });
            inbox.protocol = model.protocol;
            inbox.configured = true;
        }
        inboxes.retain(|_, inbox| !inbox.is_empty_and_retired());
    }

    fn inboxes(&self) -> MutexGuard<'_, BTreeMap<String, Inbox>> {
        self.0.lock().expect("bridge inbox mutex poisoned")
    }

    pub fn enqueue(
        &self,
        model_id: &str,
        protocol: Protocol,
        stream: bool,
        conversation_id: Option<String>,
        request: Value,
        bytes: usize,
    ) -> Result<Waiting, EnqueueError> {
        let mut inboxes = self.inboxes();
        let Some(inbox) = inboxes
            .get_mut(model_id)
            .filter(|inbox| inbox.configured && inbox.protocol == protocol)
        else {
            return Err(EnqueueError::Unavailable);
        };
        if inbox.pending.len() >= MAX_ACTIVE_REQUESTS
            || inbox.buffered.len() >= MAX_QUEUE_REQUESTS
            || inbox.buffered_bytes + bytes > MAX_QUEUE_BYTES
        {
            return Err(EnqueueError::Full);
        }
        let session = Session {
            session_id: Uuid::new_v4(),
            model_id: model_id.into(),
            protocol: inbox.protocol,
            stream,
            conversation_id,
            received_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        };
        let (sender, receiver) = oneshot::channel();
        inbox.pending.insert(
            session.session_id,
            Pending {
                session: session.clone(),
                sender,
            },
        );
        inbox.buffered.push_back(Request {
            session: session.clone(),
            request,
            active: true,
        });
        inbox.buffered_bytes += bytes;
        Ok(Waiting {
            bridge: self.clone(),
            session,
            receiver,
        })
    }

    pub fn models(&self) -> Vec<ModelStatus> {
        self.inboxes()
            .iter()
            .map(|(id, inbox)| ModelStatus {
                model_id: id.clone(),
                protocol: inbox.protocol,
                configured: inbox.configured,
                buffered_requests: inbox.buffered.len(),
                active_requests: inbox.pending.len(),
            })
            .collect()
    }

    pub fn sessions(&self, model_id: Option<&str>) -> Result<Vec<Session>> {
        let inboxes = self.inboxes();
        if let Some(id) = model_id {
            ensure!(inboxes.contains_key(id), "unknown model ID {id}");
        }
        let mut sessions: Vec<_> = inboxes
            .iter()
            .filter(|(id, _)| model_id.is_none_or(|filter| filter == *id))
            .flat_map(|(_, inbox)| {
                inbox
                    .pending
                    .values()
                    .map(|pending| pending.session.clone())
            })
            .collect();
        sessions.sort_by_key(|session| (session.received_at, session.session_id));
        Ok(sessions)
    }

    pub fn receive(&self, model_id: &str) -> Result<Vec<Request>> {
        let (buffered, active) = {
            let mut inboxes = self.inboxes();
            let Some(inbox) = inboxes.get_mut(model_id) else {
                bail!("unknown model ID {model_id}");
            };
            let active: Vec<_> = inbox.pending.keys().copied().collect();
            inbox.buffered_bytes = 0;
            let buffered = std::mem::take(&mut inbox.buffered);
            if inbox.is_empty_and_retired() {
                inboxes.remove(model_id);
            }
            (buffered, active)
        };
        Ok(buffered
            .into_iter()
            .map(|mut request| {
                request.active = active.binary_search(&request.session.session_id).is_ok();
                request
            })
            .collect())
    }

    pub fn session(&self, model_id: &str, session_id: Option<Uuid>) -> Result<Session> {
        let inboxes = self.inboxes();
        let Some(inbox) = inboxes.get(model_id) else {
            bail!("unknown model ID {model_id}");
        };
        let pending = match session_id {
            Some(id) => inbox.pending.get(&id),
            None => {
                ensure!(
                    inbox.pending.len() <= 1,
                    "multiple active harness requests for {model_id}; specify session_id"
                );
                inbox.pending.values().next()
            }
        };
        pending.map(|entry| entry.session.clone()).ok_or_else(|| {
            anyhow::anyhow!("no active harness request for {model_id} ({session_id:?})")
        })
    }

    pub fn respond(&self, session: &Session, reply: WireReply) -> Result<()> {
        let pending = self.remove(session);
        ensure!(
            pending.is_some_and(|pending| pending.sender.send(reply).is_ok()),
            "no active harness request for {} ({})",
            session.model_id,
            session.session_id
        );
        Ok(())
    }

    fn remove(&self, session: &Session) -> Option<Pending> {
        let mut inboxes = self.inboxes();
        let inbox = inboxes.get_mut(&session.model_id)?;
        let pending = inbox.pending.remove(&session.session_id);
        if inbox.is_empty_and_retired() {
            inboxes.remove(&session.model_id);
        }
        pending
    }
}

impl Inbox {
    fn is_empty_and_retired(&self) -> bool {
        !self.configured && self.pending.is_empty() && self.buffered.is_empty()
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.receiver.close();
        self.bridge.remove(&self.session);
    }
}
