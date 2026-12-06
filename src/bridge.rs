use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use serde_json::Value;
use tokio::{
    sync::{Notify, oneshot},
    time,
};
use uuid::Uuid;

use crate::{
    config::{MAX_ACTIVE_REQUESTS, MAX_QUEUE_BYTES, MAX_QUEUE_REQUESTS, Model},
    context::RequestContext,
    wire::{Protocol, WireReply},
};

const RECONNECT_GRACE: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub(crate) struct Bridge(Arc<Mutex<State>>, Arc<Notify>);

struct State {
    inboxes: BTreeMap<String, Inbox>,
    hashes: BTreeMap<String, Uuid>,
    requests: BTreeMap<Uuid, String>,
    next_hash: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            inboxes: BTreeMap::new(),
            hashes: BTreeMap::new(),
            requests: BTreeMap::new(),
            next_hash: Uuid::new_v4().as_u64_pair().0,
        }
    }
}

struct Inbox {
    protocol: Protocol,
    protocols: BTreeSet<Protocol>,
    configured: bool,
    pending: BTreeMap<Uuid, Pending>,
    buffered: VecDeque<Buffered>,
    request_bytes: usize,
}

struct Buffered {
    request: Request,
    bytes: usize,
    reconnect_until: Option<Instant>,
}

struct Pending {
    session: Session,
    sender: oneshot::Sender<WireReply>,
    received: Option<Received>,
}

struct Received {
    request: Arc<Request>,
    bytes: usize,
}

#[derive(Clone, Serialize)]
pub(crate) struct Session {
    pub request_id: Uuid,
    pub session_id: Uuid,
    pub model_id: String,
    pub protocol: Protocol,
    pub stream: bool,
    #[serde(flatten)]
    pub context: RequestContext,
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

#[derive(Clone, Serialize)]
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
    protocols: Vec<Protocol>,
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

impl Session {
    fn supports_reconnect(&self) -> bool {
        self.protocol == Protocol::OpenaiResponses
            && self.stream
            && self.context.conversation_id.is_some()
    }
}

impl Bridge {
    pub fn configure(&self, models: &[Model]) {
        let mut state = self.state();
        let inboxes = &mut state.inboxes;
        for inbox in inboxes.values_mut() {
            inbox.configured = false;
            inbox.protocols.clear();
        }
        for model in models {
            let inbox = inboxes.entry(model.id.clone()).or_insert_with(|| Inbox {
                protocol: model.protocol,
                protocols: BTreeSet::new(),
                configured: true,
                pending: BTreeMap::new(),
                buffered: VecDeque::new(),
                request_bytes: 0,
            });
            inbox.protocol = model.protocol;
            inbox.protocols.insert(model.protocol);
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
        context: RequestContext,
        request: Value,
        bytes: usize,
    ) -> Result<Waiting, EnqueueError> {
        let mut state = self.state();
        let State {
            inboxes,
            hashes,
            requests,
            next_hash,
        } = &mut *state;
        let Some(inbox) = inboxes
            .get_mut(model_id)
            .filter(|inbox| inbox.protocols.contains(&protocol))
        else {
            return Err(EnqueueError::Unavailable);
        };
        if inbox.pending.len() >= MAX_ACTIVE_REQUESTS {
            return Err(EnqueueError::Full);
        }
        let now = Instant::now();
        if let Some(entry) = inbox.buffered.iter_mut().rev().find(|entry| {
            entry.reconnect_until.is_some_and(|deadline| now < deadline)
                && entry.request.session.protocol == protocol
                && entry.request.session.stream == stream
                && entry.request.session.context == context
                && entry.request.request == request
        }) {
            entry.reconnect_until = None;
            entry.request.active = true;
            let session = entry.request.session.clone();
            let receiver = inbox.start(&session);
            self.1.notify_waiters();
            return Ok(Waiting {
                bridge: self.clone(),
                session,
                receiver,
            });
        }
        for entry in inbox.make_room(bytes)? {
            let session = entry.request.session;
            hashes.remove(&session.session_hash);
            requests.remove(&session.request_id);
        }
        let session_hash = URL_SAFE_NO_PAD.encode(next_hash.to_be_bytes());
        // The odd increment visits each 64-bit value once, including after wraparound.
        *next_hash = next_hash.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let request_id = Uuid::new_v4();
        let session = Session {
            session_hash,
            request_id,
            session_id: request_id,
            model_id: model_id.into(),
            protocol,
            stream,
            context,
            received_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        };
        let receiver = inbox.start(&session);
        inbox.buffered.push_back(Buffered {
            request: Request {
                session: session.clone(),
                request,
                active: true,
            },
            bytes,
            reconnect_until: None,
        });
        inbox.request_bytes += bytes;
        requests.insert(request_id, model_id.into());
        self.1.notify_waiters();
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
                protocols: inbox.protocols.iter().copied().collect(),
                configured: inbox.configured,
                buffered_requests: inbox.buffered.len(),
                active_requests: inbox.pending.len(),
            })
            .collect()
    }

    pub fn sessions(
        &self,
        model_id: Option<&str>,
        conversation_id: Option<&str>,
        workspace: Option<&str>,
        active: Option<bool>,
        buffered: Option<bool>,
    ) -> Result<Vec<SessionStatus>> {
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
            .filter(|status| {
                conversation_id
                    .is_none_or(|id| status.session.context.conversation_id.as_deref() == Some(id))
                    && workspace.is_none_or(|path| status.session.context.matches_workspace(path))
                    && active.is_none_or(|active| status.active == active)
                    && buffered.is_none_or(|buffered| status.buffered == buffered)
            })
            .collect();
        sessions.sort_by_key(|status| (status.session.received_at, status.session.session_id));
        Ok(sessions)
    }

    pub fn inspect(
        &self,
        model_id: &str,
        request_id: Uuid,
        path: &str,
    ) -> Result<(Session, Value)> {
        let state = self.state();
        let inbox = state
            .inboxes
            .get(model_id)
            .with_context(|| format!("unknown model ID {model_id}"))?;
        let pending = inbox
            .pending
            .get(&request_id)
            .with_context(|| format!("no active harness request for {model_id} ({request_id})"))?;
        let request = if let Some(received) = &pending.received {
            received.request.as_ref()
        } else {
            &inbox
                .buffered
                .iter()
                .find(|entry| entry.request.session.request_id == request_id)
                .context("active harness request has no stored body")?
                .request
        };
        let value = request
            .request
            .pointer(path)
            .with_context(|| format!("no request value at JSON pointer {path:?}"))?;
        Ok((pending.session.clone(), value.clone()))
    }

    pub fn receive(&self, model_id: &str, session_id: Uuid) -> Result<Arc<Request>> {
        self.state().receive(model_id, session_id, None)
    }

    pub async fn wait_for_conversation(
        &self,
        model_id: Option<&str>,
        conversation_id: &str,
        wait: Duration,
    ) -> Result<Arc<Request>> {
        let deadline = time::Instant::now() + wait;
        loop {
            let mut changed = std::pin::pin!(self.1.notified());
            changed.as_mut().enable();
            if let Some(request) = self.find_conversation(model_id, conversation_id, None)? {
                return Ok(request);
            }
            if time::timeout_at(deadline, changed).await.is_err() {
                bail!("no active harness request for conversation {conversation_id:?}");
            }
        }
    }

    pub fn receive_conversation(
        &self,
        model_id: Option<&str>,
        conversation_id: &str,
        request_id: Option<Uuid>,
    ) -> Result<Arc<Request>> {
        self.find_conversation(model_id, conversation_id, request_id)?
            .with_context(|| {
                format!("no active harness request for conversation {conversation_id:?}")
            })
    }

    fn find_conversation(
        &self,
        model_id: Option<&str>,
        conversation_id: &str,
        request_id: Option<Uuid>,
    ) -> Result<Option<Arc<Request>>> {
        ensure!(
            !conversation_id.trim().is_empty()
                && conversation_id.len() <= 256
                && !conversation_id.chars().any(char::is_control),
            "conversation_id must be a non-empty identifier of at most 256 bytes without control characters"
        );
        let mut state = self.state();
        let (model, id) = if let Some(id) = request_id {
            let actual = state
                .requests
                .get(&id)
                .with_context(|| format!("no active or buffered harness request ({id})"))?;
            if let Some(expected) = model_id {
                ensure!(
                    actual == expected,
                    "request {id} does not belong to model {expected:?}"
                );
            }
            (actual.clone(), id)
        } else {
            if let Some(model) = model_id {
                ensure!(
                    state.inboxes.contains_key(model),
                    "unknown model ID {model}"
                );
            }
            let mut matches = state
                .inboxes
                .iter()
                .filter(|(model, _)| model_id.is_none_or(|expected| expected == *model))
                .flat_map(|(model, inbox)| {
                    inbox.pending.values().map(move |pending| (model, pending))
                })
                .filter(|(_, pending)| {
                    pending.session.context.conversation_id.as_deref() == Some(conversation_id)
                });
            let Some((model, pending)) = matches.next() else {
                return Ok(None);
            };
            ensure!(
                matches.next().is_none(),
                "multiple active harness requests match conversation {conversation_id:?}; provide request_id or narrow model_id"
            );
            (model.clone(), pending.session.request_id)
        };
        // Selection, assertions and reading share the lock: a failed filter cannot consume a request.
        state.receive(&model, id, Some(conversation_id)).map(Some)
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
        let mut state = self.state();
        let pending = state.finish(session, false);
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
                .or_insert(session.session_id);
        }
        session.session_hash.clone()
    }

    pub fn resolve_hash(&self, hash: &str) -> Result<Uuid> {
        self.state()
            .hashes
            .get(hash)
            .cloned()
            .context("unknown or expired session_hash; use list_sessions")
    }

    pub fn request_model(&self, request_id: Uuid) -> Result<String> {
        self.state()
            .requests
            .get(&request_id)
            .cloned()
            .with_context(|| format!("no active or buffered harness request ({request_id})"))
    }
}

impl State {
    fn finish(&mut self, session: &Session, disconnected: bool) -> Option<Pending> {
        let inbox = self.inboxes.get_mut(&session.model_id)?;
        let mut pending = inbox.pending.remove(&session.request_id)?;
        let reconnect_until = (disconnected && session.supports_reconnect())
            .then(|| Instant::now() + RECONNECT_GRACE);
        if let Some(received) = pending.received.take() {
            inbox.request_bytes -= received.bytes;
            if reconnect_until.is_some()
                && let Ok(evictions) = inbox.make_room(received.bytes)
            {
                for entry in evictions {
                    self.hashes.remove(&entry.request.session.session_hash);
                    self.requests.remove(&entry.request.session.request_id);
                }
                let mut request = Arc::unwrap_or_clone(received.request);
                request.active = false;
                inbox.buffered.push_back(Buffered {
                    request,
                    bytes: received.bytes,
                    reconnect_until,
                });
                inbox.request_bytes += received.bytes;
            }
        } else if let Some(entry) = inbox
            .buffered
            .iter_mut()
            .find(|entry| entry.request.session.request_id == session.request_id)
        {
            entry.request.active = false;
            entry.reconnect_until = reconnect_until;
        }
        self.prune(session);
        Some(pending)
    }

    fn receive(
        &mut self,
        model_id: &str,
        session_id: Uuid,
        conversation_id: Option<&str>,
    ) -> Result<Arc<Request>> {
        let Some(inbox) = self.inboxes.get_mut(model_id) else {
            bail!("unknown model ID {model_id}");
        };
        if let Some(expected) = conversation_id {
            let session = inbox
                .pending
                .get(&session_id)
                .map(|pending| &pending.session)
                .or_else(|| {
                    inbox
                        .buffered
                        .iter()
                        .find(|entry| entry.request.session.session_id == session_id)
                        .map(|entry| &entry.request.session)
                })
                .with_context(|| format!("no active or buffered harness request ({session_id})"))?;
            ensure!(
                session.context.conversation_id.as_deref() == Some(expected),
                "request {session_id} does not belong to conversation {expected:?}"
            );
        }
        if let Some(received) = inbox
            .pending
            .get(&session_id)
            .and_then(|pending| pending.received.as_ref())
        {
            return Ok(Arc::clone(&received.request));
        }
        let queued = inbox
            .buffered
            .iter()
            .position(|entry| entry.request.session.session_id == session_id)
            .and_then(|index| inbox.buffered.remove(index));
        let Some(Buffered {
            mut request, bytes, ..
        }) = queued
        else {
            bail!("no buffered harness request for {model_id} ({session_id})");
        };

        request.active = inbox.pending.contains_key(&session_id);
        let request = Arc::new(request);
        if let Some(pending) = inbox.pending.get_mut(&session_id) {
            pending.received = Some(Received {
                request: Arc::clone(&request),
                bytes,
            });
        } else {
            inbox.request_bytes -= bytes;
        }
        self.prune(&request.session);
        Ok(request)
    }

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
            self.requests.remove(&session.request_id);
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
    fn start(&mut self, session: &Session) -> oneshot::Receiver<WireReply> {
        let (sender, receiver) = oneshot::channel();
        self.pending.insert(
            session.request_id,
            Pending {
                session: session.clone(),
                sender,
                received: None,
            },
        );
        receiver
    }

    fn make_room(&mut self, bytes: usize) -> Result<Vec<Buffered>, EnqueueError> {
        let mut total = self.request_bytes + bytes;
        let mut count = self.buffered.len() + 1;
        let mut evictions = Vec::new();
        if total > MAX_QUEUE_BYTES || count > MAX_QUEUE_REQUESTS {
            for (index, entry) in self.buffered.iter().enumerate() {
                if self.pending.contains_key(&entry.request.session.session_id) {
                    continue;
                }
                evictions.push(index);
                total -= entry.bytes;
                count -= 1;
                if total <= MAX_QUEUE_BYTES && count <= MAX_QUEUE_REQUESTS {
                    break;
                }
            }
        }
        if total > MAX_QUEUE_BYTES || count > MAX_QUEUE_REQUESTS {
            return Err(EnqueueError::Full);
        }
        Ok(evictions
            .into_iter()
            .rev()
            .map(|index| {
                let entry = self
                    .buffered
                    .remove(index)
                    .expect("buffered eviction index");
                self.request_bytes -= entry.bytes;
                entry
            })
            .collect())
    }

    fn is_empty_and_retired(&self) -> bool {
        !self.configured && self.pending.is_empty() && self.buffered.is_empty()
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut state = self.bridge.state();
        self.receiver.close();
        state.finish(&self.session, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Bridge {
        let bridge = Bridge::default();
        bridge.configure(&[Model {
            id: "fixture".into(),
            host: "127.0.0.1".into(),
            port: 7330,
            token_env: None,
            base_path: String::new(),
            protocol: Protocol::OpenaiChat,
            catalog_path: None,
        }]);
        bridge
    }

    fn enqueue(bridge: &Bridge, bytes: usize) -> Result<Waiting, EnqueueError> {
        bridge.enqueue(
            "fixture",
            Protocol::OpenaiChat,
            false,
            RequestContext {
                conversation_id: Some("thread".into()),
                ..RequestContext::default()
            },
            json!({}),
            bytes,
        )
    }

    #[test]
    fn conversation_selection_is_active_unique_and_does_not_consume_failed_assertions() {
        let bridge = fixture();
        let first = enqueue(&bridge, 7).unwrap();
        for invalid in ["".to_owned(), "x".repeat(257), "thread\n".to_owned()] {
            assert!(bridge.receive_conversation(None, &invalid, None).is_err());
        }
        assert!(
            bridge
                .receive_conversation(Some("missing"), "thread", None)
                .is_err()
        );
        assert!(
            bridge
                .receive_conversation(None, "other", Some(first.session.request_id))
                .is_err()
        );
        assert!(
            bridge
                .receive_conversation(Some("other"), "thread", Some(first.session.request_id))
                .is_err()
        );
        {
            let state = bridge.state();
            let inbox = &state.inboxes["fixture"];
            assert_eq!(inbox.buffered.len(), 1);
            assert_eq!(inbox.request_bytes, 7);
            assert!(inbox.pending[&first.session.request_id].received.is_none());
        }
        let second = enqueue(&bridge, 11).unwrap();
        let second_id = second.session.request_id;
        let error = bridge
            .receive_conversation(Some("fixture"), "thread", None)
            .err()
            .unwrap();
        assert!(error.to_string().contains("multiple active"));
        assert_eq!(bridge.state().inboxes["fixture"].buffered.len(), 2);
        drop(second);

        let received = bridge.receive_conversation(None, "thread", None).unwrap();
        assert_eq!(received.session.request_id, first.session.request_id);
        assert!(received.active);
        let again = bridge
            .receive_conversation(Some("fixture"), "thread", None)
            .unwrap();
        assert!(Arc::ptr_eq(&received, &again));
        drop(first);
        assert!(bridge.receive_conversation(None, "thread", None).is_err());
        assert_eq!(bridge.state().inboxes["fixture"].buffered.len(), 1);
        assert!(
            bridge
                .receive_conversation(None, "other", Some(second_id))
                .is_err()
        );
        assert_eq!(bridge.state().inboxes["fixture"].request_bytes, 11);
        let ended = bridge
            .receive_conversation(None, "thread", Some(second_id))
            .unwrap();
        assert_eq!(ended.session.request_id, second_id);
        assert!(!ended.active);
        assert_eq!(bridge.state().inboxes["fixture"].request_bytes, 0);
    }

    #[test]
    fn inspection_keeps_buffers_and_budget_and_allows_reply_before_receive() {
        let bridge = fixture();
        let mut waiting = enqueue(&bridge, 7).unwrap();
        let id = waiting.session.request_id;
        let (session, value) = bridge.inspect("fixture", id, "").unwrap();
        assert_eq!(value, json!({}));
        assert!(bridge.inspect("fixture", id, "/missing").is_err());
        assert!(bridge.inspect("other", id, "").is_err());
        {
            let state = bridge.state();
            let inbox = &state.inboxes["fixture"];
            assert_eq!(inbox.buffered.len(), 1);
            assert_eq!(inbox.request_bytes, 7);
            assert!(inbox.pending[&id].received.is_none());
        }
        bridge
            .respond(
                &session,
                WireReply {
                    content_type: "application/json",
                    body: b"{}".to_vec(),
                },
            )
            .unwrap();
        assert_eq!(waiting.receiver.try_recv().unwrap().body, b"{}".to_vec());
        assert!(bridge.inspect("fixture", id, "").is_err());
        assert_eq!(bridge.state().inboxes["fixture"].buffered.len(), 1);
        assert_eq!(bridge.state().inboxes["fixture"].request_bytes, 7);
        assert!(!bridge.receive("fixture", id).unwrap().active);
        assert_eq!(bridge.state().inboxes["fixture"].request_bytes, 0);

        let next = enqueue(&bridge, 11).unwrap();
        bridge.receive("fixture", next.session.request_id).unwrap();
        assert_eq!(
            bridge
                .inspect("fixture", next.session.request_id, "")
                .unwrap()
                .1,
            json!({})
        );
        assert_eq!(bridge.state().inboxes["fixture"].buffered.len(), 0);
        assert_eq!(bridge.state().inboxes["fixture"].request_bytes, 11);
    }

    #[test]
    fn rereading_retains_budget_until_reply_and_releases_it_once() {
        let bridge = fixture();
        let mut waiting: Vec<_> = (0..4)
            .map(|_| enqueue(&bridge, MAX_QUEUE_BYTES / 4).unwrap())
            .collect();
        let session = waiting[0].session.clone();
        let first = bridge.receive("fixture", session.session_id).unwrap();
        for _ in 0..3 {
            let again = bridge.receive("fixture", session.session_id).unwrap();
            assert!(Arc::ptr_eq(&first, &again));
            assert!(matches!(enqueue(&bridge, 1), Err(EnqueueError::Full)));
        }
        bridge
            .respond(
                &session,
                WireReply {
                    content_type: "application/json",
                    body: b"{}".to_vec(),
                },
            )
            .unwrap();
        let replacement = enqueue(&bridge, MAX_QUEUE_BYTES / 4).unwrap();
        drop(waiting.remove(0));
        assert!(matches!(enqueue(&bridge, 1), Err(EnqueueError::Full)));
        drop(replacement);
    }

    #[test]
    fn pressure_evicts_only_as_many_inactive_requests_as_needed() {
        let bridge = fixture();
        let old = enqueue(&bridge, MAX_QUEUE_BYTES / 4).unwrap();
        let hash = bridge.bind_hash(&old.session);
        let old_id = old.session.request_id;
        drop(old);
        let recent = enqueue(&bridge, MAX_QUEUE_BYTES / 4).unwrap();
        let recent_id = recent.session.request_id;
        drop(recent);
        let active = enqueue(&bridge, MAX_QUEUE_BYTES / 2).unwrap();

        assert!(matches!(
            enqueue(&bridge, MAX_QUEUE_BYTES),
            Err(EnqueueError::Full)
        ));
        assert!(bridge.resolve_hash(&hash).is_ok());
        let replacement = enqueue(&bridge, 1).unwrap();
        assert!(bridge.request_model(old_id).is_err());
        assert!(bridge.resolve_hash(&hash).is_err());
        assert!(bridge.session("fixture", active.session.session_id).is_ok());
        assert!(
            bridge
                .session("fixture", replacement.session.session_id)
                .is_ok()
        );
        let request = bridge.receive("fixture", recent_id).unwrap();
        assert!(!request.active);
    }

    #[test]
    fn full_buffer_evicts_oldest_inactive_request() {
        let bridge = fixture();
        let active = enqueue(&bridge, 1).unwrap();
        let inactive: Vec<_> = (1..MAX_QUEUE_REQUESTS)
            .map(|_| enqueue(&bridge, 1).unwrap().session.request_id)
            .collect();
        let _replacement = enqueue(&bridge, 1).unwrap();
        assert!(bridge.request_model(inactive[0]).is_err());
        assert!(bridge.request_model(inactive[1]).is_ok());
        assert!(bridge.session("fixture", active.session.session_id).is_ok());
    }
}
