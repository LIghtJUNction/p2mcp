use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::{
    config::{MAX_ACTIVE_REQUESTS, MAX_QUEUE_BYTES, MAX_QUEUE_REQUESTS, Model},
    wire::{Protocol, WireReply},
};

#[derive(Clone, Default)]
pub(crate) struct Bridge(Arc<Mutex<State>>);

struct State {
    inboxes: BTreeMap<String, Inbox>,
    hashes: BTreeMap<String, (String, Uuid)>,
    next_hash: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            inboxes: BTreeMap::new(),
            hashes: BTreeMap::new(),
            next_hash: Uuid::new_v4().as_u64_pair().0,
        }
    }
}

struct Inbox {
    protocol: Protocol,
    configured: bool,
    pending: BTreeMap<Uuid, Pending>,
    buffered: VecDeque<Buffered>,
    buffered_bytes: usize,
}

struct Buffered {
    request: Request,
    bytes: usize,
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
    #[serde(skip)]
    session_hash: String,
}

#[derive(Serialize)]
pub(crate) struct SessionStatus {
    #[serde(flatten)]
    session: Session,
    active: bool,
    buffered: bool,
}

#[derive(Serialize)]
pub(crate) struct Request {
    #[serde(flatten)]
    pub session: Session,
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
        let mut state = self.state();
        let inboxes = &mut state.inboxes;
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

    fn state(&self) -> MutexGuard<'_, State> {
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
        let mut state = self.state();
        let State {
            inboxes, next_hash, ..
        } = &mut *state;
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
        let session_hash = URL_SAFE_NO_PAD.encode(next_hash.to_be_bytes());
        // The odd increment visits each 64-bit value once, including after wraparound.
        *next_hash = next_hash.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let session = Session {
            session_hash,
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
        inbox.buffered.push_back(Buffered {
            request: Request {
                session: session.clone(),
                request,
                active: true,
            },
            bytes,
        });
        inbox.buffered_bytes += bytes;
        Ok(Waiting {
            bridge: self.clone(),
            session,
            receiver,
        })
    }

    pub fn models(&self) -> Vec<ModelStatus> {
        self.state()
            .inboxes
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

    pub fn sessions(&self, model_id: Option<&str>) -> Result<Vec<SessionStatus>> {
        let state = self.state();
        let inboxes = &state.inboxes;
        if let Some(id) = model_id {
            ensure!(inboxes.contains_key(id), "unknown model ID {id}");
        }
        let mut sessions: Vec<_> = inboxes
            .iter()
            .filter(|(id, _)| model_id.is_none_or(|filter| filter == *id))
            .flat_map(|(_, inbox)| {
                let mut sessions: BTreeMap<_, _> = inbox
                    .pending
                    .iter()
                    .map(|(id, pending)| {
                        (
                            *id,
                            SessionStatus {
                                session: pending.session.clone(),
                                active: true,
                                buffered: false,
                            },
                        )
                    })
                    .collect();
                for entry in &inbox.buffered {
                    let session = &entry.request.session;
                    sessions
                        .entry(session.session_id)
                        .and_modify(|status| status.buffered = true)
                        .or_insert_with(|| SessionStatus {
                            session: session.clone(),
                            active: false,
                            buffered: true,
                        });
                }
                sessions.into_values()
            })
            .collect();
        sessions.sort_by_key(|status| (status.session.received_at, status.session.session_id));
        Ok(sessions)
    }

    pub fn receive(&self, model_id: &str, session_id: Uuid) -> Result<Request> {
        let mut state = self.state();
        let Some(inbox) = state.inboxes.get_mut(model_id) else {
            bail!("unknown model ID {model_id}");
        };
        let queued = inbox
            .buffered
            .iter()
            .position(|entry| entry.request.session.session_id == session_id)
            .and_then(|index| inbox.buffered.remove(index));
        let Some(Buffered { mut request, bytes }) = queued else {
            bail!("no buffered harness request for {model_id} ({session_id})");
        };

        inbox.buffered_bytes -= bytes;
        request.active = inbox.pending.contains_key(&session_id);
        state.prune(&request.session);
        Ok(request)
    }

    pub fn session(&self, model_id: &str, session_id: Uuid) -> Result<Session> {
        let state = self.state();
        let inboxes = &state.inboxes;
        let Some(inbox) = inboxes.get(model_id) else {
            bail!("unknown model ID {model_id}");
        };
        inbox
            .pending
            .get(&session_id)
            .map(|entry| entry.session.clone())
            .ok_or_else(|| {
                anyhow::anyhow!("no active harness request for {model_id} ({session_id})")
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

    pub fn bind_hash(&self, session: &Session) -> String {
        let mut state = self.state();
        if state.session_exists(session) {
            state
                .hashes
                .entry(session.session_hash.clone())
                .or_insert_with(|| (session.model_id.clone(), session.session_id));
        }
        session.session_hash.clone()
    }

    pub fn resolve_hash(&self, hash: &str) -> Result<(String, Uuid)> {
        self.state()
            .hashes
            .get(hash)
            .cloned()
            .context("unknown or expired session_hash; use list_sessions")
    }

    fn remove(&self, session: &Session) -> Option<Pending> {
        let mut state = self.state();
        let pending = state
            .inboxes
            .get_mut(&session.model_id)?
            .pending
            .remove(&session.session_id);
        state.prune(session);
        pending
    }
}

impl State {
    fn session_exists(&self, session: &Session) -> bool {
        self.inboxes.get(&session.model_id).is_some_and(|inbox| {
            inbox.pending.contains_key(&session.session_id)
                || inbox
                    .buffered
                    .iter()
                    .any(|entry| entry.request.session.session_id == session.session_id)
        })
    }

    fn prune(&mut self, session: &Session) {
        if !self.session_exists(session) {
            self.hashes.remove(&session.session_hash);
        }
        if self
            .inboxes
            .get(&session.model_id)
            .is_some_and(Inbox::is_empty_and_retired)
        {
            self.inboxes.remove(&session.model_id);
        }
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
