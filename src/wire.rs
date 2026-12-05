use anyhow::{Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zconv::{
    Operation, Options, Workspace,
    api::GenerationEndpoint,
    ir::{Context, Policy, Record},
    json::Token,
    sse,
    stream::{
        ActiveItem, Event, EventEncoderBuffers, EventEncoderState, EventKind, EventText, Status,
        StreamConfig, StreamContext, Usage,
    },
};

use crate::{bridge::Session, config::MAX_BODY_BYTES};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Protocol {
    OpenaiResponses,
    OpenaiChat,
    AnthropicMessages,
}

impl Protocol {
    fn codec(self) -> zconv::Protocol {
        match self {
            Self::OpenaiResponses => zconv::Protocol::OpenAiResponses,
            Self::OpenaiChat => zconv::Protocol::OpenAiChat,
            Self::AnthropicMessages => zconv::Protocol::AnthropicMessages,
        }
    }

    pub fn generation_path(self) -> String {
        let endpoint = GenerationEndpoint::new(self.codec(), false);
        format!(
            "/{}/{}",
            endpoint.api_version(),
            endpoint.segments().join("/")
        )
    }

    pub fn model_info(self, id: &str) -> Value {
        match self {
            Self::AnthropicMessages => json!({
                "id": id, "type": "model", "display_name": id, "created_at": "1970-01-01T00:00:00Z",
            }),
            _ => json!({"id": id, "object": "model", "created": 0, "owned_by": "p2mcp"}),
        }
    }
}

pub(crate) struct WireReply {
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl WireReply {
    pub fn new(
        session: &Session,
        text: Option<String>,
        response_json: Option<Value>,
        response_sse: Option<String>,
    ) -> Result<Self> {
        let body = match (text, response_json, response_sse, session.stream) {
            (Some(text), None, None, true) => text_stream(session, &text)?,
            (Some(text), None, None, false) => text_json(session, &text)?,
            (None, Some(response), None, false) => {
                ensure!(response.is_object(), "response_json must be a JSON object");
                let payload = serde_json::to_vec(&response)?;
                convert_json(session, session.protocol.codec(), &payload)?
            }
            (None, None, Some(sse), true) => {
                validate_sse(session.protocol, sse.as_bytes())?;
                sse.into_bytes()
            }
            (None, Some(_), None, true) => {
                bail!("harness requested streaming; use response_sse or text")
            }
            (None, None, Some(_), false) => {
                bail!("harness requested JSON; use response_json or text")
            }
            _ => bail!("provide exactly one of text, response_json, or response_sse"),
        };
        Ok(Self {
            content_type: if session.stream {
                "text/event-stream"
            } else {
                "application/json"
            },
            body,
        })
    }
}

fn text_json(session: &Session, text: &str) -> Result<Vec<u8>> {
    ensure!(
        text.len() <= MAX_BODY_BYTES,
        "text reply exceeds byte limit"
    );
    let id = response_id(session);
    let completion = json!({
        "id": id, "object": "chat.completion", "model": session.model_id,
        "created": session.received_at,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
    });
    convert_json(
        session,
        zconv::Protocol::OpenAiChat,
        &serde_json::to_vec(&completion)?,
    )
}

fn convert_json(session: &Session, source: zconv::Protocol, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        payload.len() <= MAX_BODY_BYTES,
        "JSON response exceeds byte limit"
    );
    let id = response_id(session);
    let item_id = format!("msg_{}", session.session_id.simple());
    let options = Options {
        policy: Policy {
            drop_metadata: source != session.protocol.codec(),
            ..Policy::default()
        },
        context: Context {
            response_id: Some(&id),
            model: Some(&session.model_id),
            created: Some(session.received_at),
            item_ids: &[&item_id],
            ..Context::default()
        },
        ..Options::default()
    };
    let mut tokens = vec![Token::EMPTY; 256];
    let mut records = vec![Record::EMPTY; 32];
    let mut output = vec![0; payload.len().max(1024)];
    loop {
        let workspace = Workspace {
            tokens: &mut tokens,
            records: &mut records,
            scratch: &mut [],
            nested_tokens: &mut [],
        };
        match zconv::convert(
            source.into(),
            session.protocol.codec().into(),
            Operation::Response,
            payload,
            &mut output,
            options,
            workspace,
        ) {
            Ok(result) => {
                output.truncate(result.written());
                return Ok(output);
            }
            Err(zconv::Error::WorkspaceTooSmall { needed }) if needed <= payload.len() => {
                tokens.resize(
                    needed.max(tokens.len() * 2).min(payload.len()),
                    Token::EMPTY,
                );
            }
            Err(zconv::Error::IrTooSmall { needed }) if needed <= 256 => {
                records.resize(needed.max(records.len() * 2).min(256), Record::EMPTY);
            }
            Err(zconv::Error::OutputTooSmall { needed }) if needed <= MAX_BODY_BYTES => {
                output.resize(needed, 0);
            }
            Err(error) => bail!("invalid {} response: {error}", session.model_id),
        }
    }
}

fn response_id(session: &Session) -> String {
    let prefix = match session.protocol {
        Protocol::OpenaiResponses => "resp",
        Protocol::OpenaiChat => "chatcmpl",
        Protocol::AnthropicMessages => "msg",
    };
    format!("{prefix}_{}", session.session_id.simple())
}

fn text_stream(session: &Session, text: &str) -> Result<Vec<u8>> {
    ensure!(
        text.len() <= MAX_BODY_BYTES,
        "text reply exceeds byte limit"
    );
    let id = response_id(session);
    let prefix = format!("msg_{}_", session.session_id.simple());
    let usage = Usage {
        input: Some(0),
        output: Some(0),
        total: Some(0),
        ..Usage::default()
    };
    let context = StreamContext {
        response_id: Some(&id),
        model: Some(&session.model_id),
        created: Some(session.received_at),
        item_id_prefix: Some(&prefix),
        initial_usage: usage,
        ..StreamContext::default()
    };
    let mut config = StreamConfig::new(zconv::Protocol::OpenAiChat, session.protocol.codec());
    config.context = context;
    let mut encoder = EventEncoderState::new(config).map_err(|error| anyhow!(error))?;
    let mut events = vec![
        Event {
            kind: EventKind::Begin,
            ..Event::EMPTY
        },
        Event {
            kind: EventKind::BlockStart,
            ..Event::EMPTY
        },
    ];
    if !text.is_empty() {
        events.push(Event {
            kind: EventKind::Delta,
            a: EventText {
                length: text.len(),
                present: true,
                ..EventText::default()
            },
            ..Event::EMPTY
        });
    }
    events.extend([
        Event {
            kind: EventKind::BlockEnd,
            ..Event::EMPTY
        },
        Event {
            kind: EventKind::Usage,
            usage,
            ..Event::EMPTY
        },
        Event {
            kind: EventKind::ChoiceEnd,
            ..Event::EMPTY
        },
        Event {
            kind: EventKind::Finish,
            ..Event::EMPTY
        },
    ]);
    let mut aggregate = vec![0; text.len() + 1024];
    let mut output = vec![0; (text.len() + 4096).min(MAX_BODY_BYTES)];
    loop {
        let buffers = EventEncoderBuffers {
            tokens: &mut [],
            items: &mut [ActiveItem::EMPTY; 1],
            checkpoints: &mut [ActiveItem::EMPTY; 1],
            aggregate: &mut aggregate,
        };
        match encoder.encode(context, text.as_bytes(), &events, buffers, &mut output) {
            Ok(written) => {
                output.truncate(written);
                return Ok(output);
            }
            Err(Status::NeedOutput) if output.len() < MAX_BODY_BYTES => {
                output.resize((output.len() * 2).min(MAX_BODY_BYTES), 0);
            }
            Err(status) => bail!("could not encode streaming text reply: {status:?}"),
        }
    }
}

fn validate_sse(protocol: Protocol, mut input: &[u8]) -> Result<()> {
    ensure!(
        input.len() <= MAX_BODY_BYTES,
        "SSE response exceeds byte limit"
    );
    let mut framing = vec![0; input.len()];
    let mut data = vec![0; input.len()];
    let mut decoder = sse::Decoder::new(&mut framing);
    let mut terminal = false;
    while !input.is_empty() {
        let progress = decoder.push(input);
        input = &input[progress.consumed..];
        let Some(event) = decoder.event() else {
            ensure!(
                progress.status == sse::Status::NeedInput,
                "invalid SSE frame"
            );
            break;
        };
        if let Some(size) = event.data_into(&mut data).map_err(|error| anyhow!(error))? {
            ensure!(!terminal, "SSE contains data after the terminal event");
            let content = &data[..size];
            terminal = if protocol == Protocol::OpenaiChat && content == b"[DONE]" {
                true
            } else {
                let value: Value = serde_json::from_slice(content)?;
                ensure!(value.is_object(), "SSE data must be a JSON object");
                let kind = value.get("type").and_then(Value::as_str);
                match protocol {
                    Protocol::OpenaiResponses => matches!(
                        kind,
                        Some(
                            "response.completed"
                                | "response.incomplete"
                                | "response.failed"
                                | "error"
                        )
                    ),
                    Protocol::AnthropicMessages => matches!(kind, Some("message_stop" | "error")),
                    Protocol::OpenaiChat => value.get("error").is_some_and(Value::is_object),
                }
            };
        }
        decoder.consume_event();
    }
    ensure!(!decoder.finish(), "SSE ends with an incomplete frame");
    ensure!(terminal, "SSE response is missing its terminal event");
    Ok(())
}
