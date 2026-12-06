use anyhow::{Result, anyhow, bail, ensure};
use rmcp::schemars;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zconv::{
    Operation, Options, Workspace,
    api::GenerationEndpoint,
    ir::{Context, Policy, Record},
    json::Token,
    sse,
    stream::{
        ActiveItem, BufferKind, Event, EventEncoderBuffers, EventEncoderState, EventKind,
        EventText, FinishReason, Key, Status, StreamConfig, StreamContext, Usage,
    },
};

use crate::{bridge::Session, config::MAX_BODY_BYTES};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Protocol {
    OpenaiResponses,
    OpenaiChat,
    AnthropicMessages,
    GeminiGenerateContent,
}

impl Protocol {
    fn codec(self) -> zconv::Protocol {
        match self {
            Self::OpenaiResponses => zconv::Protocol::OpenAiResponses,
            Self::OpenaiChat => zconv::Protocol::OpenAiChat,
            Self::AnthropicMessages => zconv::Protocol::AnthropicMessages,
            Self::GeminiGenerateContent => zconv::Protocol::GeminiGenerateContent,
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
            Self::GeminiGenerateContent => json!({
                "name": format!("models/{id}"), "displayName": id,
                "description": "Replies supplied by an external MCP client.",
                "supportedGenerationMethods": ["generateContent", "streamGenerateContent"],
            }),
            _ => json!({"id": id, "object": "model", "created": 0, "owned_by": "p2mcp"}),
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolCallKind {
    #[default]
    Function,
    Custom,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolCall {
    /// Tool-call ID, preserved unchanged. For Claude Code, independently generate
    /// a new UUID-based ID per call instead of adding a suffix to an earlier ID.
    pub id: String,
    pub name: String,
    /// Exact namespace from the request's tool definition; OpenAI Responses only.
    pub namespace: Option<String>,
    /// Defaults to function. Custom tools take raw input instead of arguments.
    #[serde(default, rename = "type")]
    pub kind: ToolCallKind,
    pub arguments: Option<serde_json::Map<String, Value>>,
    pub input: Option<String>,
}

pub(crate) struct WireReply {
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl WireReply {
    pub fn new(
        session: &Session,
        text: Option<String>,
        tool_calls: Option<Vec<ToolCall>>,
        response_json: Option<Value>,
        response_sse: Option<String>,
    ) -> Result<Self> {
        let body = match (
            text,
            tool_calls,
            response_json,
            response_sse,
            session.stream,
        ) {
            (Some(text), None, None, None, true) => text_stream(session, &text)?,
            (Some(text), None, None, None, false) => text_json(session, &text)?,
            (text, Some(calls), None, None, _) => tool_reply(session, text.as_deref(), &calls)?,
            (None, None, Some(response), None, false) => {
                ensure!(response.is_object(), "response_json must be a JSON object");
                let payload = serde_json::to_vec(&response)?;
                convert_json(session, session.protocol.codec(), &payload, 1)?
            }
            (None, None, None, Some(sse), true) => {
                validate_sse(session.protocol, sse.as_bytes())?;
                sse.into_bytes()
            }
            (None, None, Some(_), None, true) => {
                bail!("harness requested streaming; use response_sse or text")
            }
            (None, None, None, Some(_), false) => {
                bail!("harness requested JSON; use response_json or text")
            }
            _ => bail!(
                "provide exactly one reply form: text, tool_calls, text with tool_calls, response_json, or response_sse"
            ),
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

fn tool_reply(session: &Session, text: Option<&str>, calls: &[ToolCall]) -> Result<Vec<u8>> {
    ensure!(!calls.is_empty(), "tool_calls must not be empty");
    let mut ids = std::collections::BTreeSet::new();
    for call in calls {
        ensure!(
            !call.id.is_empty() && !call.name.is_empty(),
            "tool call id and name must not be empty"
        );
        ensure!(ids.insert(&call.id), "tool call IDs must be unique");
        ensure!(
            call.namespace.as_ref().is_none_or(|name| !name.is_empty()),
            "tool namespace must not be empty"
        );
        match call.kind {
            ToolCallKind::Function => ensure!(
                call.arguments.is_some() && call.input.is_none(),
                "function tool calls require arguments and must not include input"
            ),
            ToolCallKind::Custom => ensure!(
                call.input.is_some() && call.arguments.is_none(),
                "custom tool calls require input and must not include arguments"
            ),
        }
    }
    if session.protocol == Protocol::OpenaiResponses {
        return responses_tool_reply(session, text, calls);
    }
    ensure!(
        calls
            .iter()
            .all(|call| call.namespace.is_none() && call.kind == ToolCallKind::Function),
        "namespace and custom tool calls require OpenAI Responses"
    );
    if session.protocol == Protocol::AnthropicMessages {
        return anthropic_tool_reply(session, text, calls);
    }
    ensure!(
        text.is_none(),
        "text with tool_calls requires OpenAI Responses or Anthropic Messages"
    );
    if session.stream {
        let mut payload = Vec::new();
        let mut events = vec![Event {
            kind: EventKind::Begin,
            ..Event::EMPTY
        }];
        for (index, call) in calls.iter().enumerate() {
            let arguments = serde_json::to_vec(&call.arguments)?;
            let id = append_span(&mut payload, call.id.as_bytes());
            let name = append_span(&mut payload, call.name.as_bytes());
            let arguments = append_span(&mut payload, &arguments);
            events.push(Event {
                kind: EventKind::ToolComplete,
                key: Key {
                    choice: 0,
                    index: u32::try_from(index)?,
                    part: 0,
                },
                a: id,
                b: name,
                c: arguments,
                ..Event::EMPTY
            });
        }
        events.extend([
            Event {
                kind: EventKind::ChoiceEnd,
                reason: FinishReason::ToolCalls,
                ..Event::EMPTY
            },
            Event {
                kind: EventKind::Finish,
                ..Event::EMPTY
            },
        ]);
        encode_stream(session, &payload, &events, calls.len())
    } else {
        let calls = calls.iter().map(|call| {
            Ok(json!({
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": serde_json::to_string(&call.arguments)?},
            }))
        }).collect::<Result<Vec<_>>>()?;
        let response = json!({
            "id": response_id(session), "object": "chat.completion",
            "created": session.received_at, "model": session.model_id,
            "choices": [{"index": 0, "message": {
                "role": "assistant", "content": null, "tool_calls": calls,
            }, "finish_reason": "tool_calls"}],
            "usage": if session.protocol == Protocol::AnthropicMessages { json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}) } else { Value::Null },
        });
        convert_json(
            session,
            zconv::Protocol::OpenAiChat,
            &serde_json::to_vec(&response)?,
            calls.len(),
        )
    }
}

// Preserve native Anthropic block order, tool IDs and object inputs. Tool replies
// can include progress text; the final stop_reason must still hand off to tools.
fn anthropic_tool_reply(
    session: &Session,
    text: Option<&str>,
    calls: &[ToolCall],
) -> Result<Vec<u8>> {
    let mut content = Vec::new();
    if let Some(text) = text {
        content.push(json!({"type": "text", "text": text}));
    }
    for call in calls {
        content.push(json!({
            "type": "tool_use", "id": call.id, "name": call.name,
            "input": call.arguments,
        }));
    }
    let response = json!({
        "id": response_id(session), "type": "message", "role": "assistant",
        "model": session.model_id, "content": content, "stop_reason": "tool_use",
        "stop_sequence": null, "usage": {"input_tokens": 0, "output_tokens": 0},
    });
    if !session.stream {
        let body = serde_json::to_vec(&response)?;
        ensure!(
            body.len() <= MAX_BODY_BYTES,
            "JSON response exceeds byte limit"
        );
        return Ok(body);
    }

    let mut body = Vec::new();
    let mut emit = |kind: &str, mut event: Value| -> Result<()> {
        event["type"] = json!(kind);
        let frame = format!("event: {kind}\ndata: {event}\n\n");
        ensure!(
            frame.len() <= MAX_BODY_BYTES - body.len(),
            "streaming reply exceeds byte limit"
        );
        body.extend_from_slice(frame.as_bytes());
        Ok(())
    };
    let mut started = response.clone();
    started["content"] = json!([]);
    started["stop_reason"] = Value::Null;
    emit("message_start", json!({"message": started}))?;
    for (index, block) in content.iter().enumerate() {
        let is_text = block["type"] == "text";
        let mut start = block.clone();
        start[if is_text { "text" } else { "input" }] = if is_text { json!("") } else { json!({}) };
        emit(
            "content_block_start",
            json!({"index": index, "content_block": start}),
        )?;
        let delta = if is_text {
            json!({"type": "text_delta", "text": block["text"]})
        } else {
            json!({
                "type": "input_json_delta",
                "partial_json": serde_json::to_string(&block["input"])?,
            })
        };
        emit(
            "content_block_delta",
            json!({"index": index, "delta": delta}),
        )?;
        emit("content_block_stop", json!({"index": index}))?;
    }
    emit(
        "message_delta",
        json!({
            "delta": {"stop_reason": "tool_use", "stop_sequence": null},
            "usage": {"output_tokens": 0},
        }),
    )?;
    emit("message_stop", json!({}))?;
    Ok(body)
}

// Keep Responses-only fields out of the Chat conversion path.
fn responses_tool_reply(
    session: &Session,
    text: Option<&str>,
    calls: &[ToolCall],
) -> Result<Vec<u8>> {
    let mut items = Vec::new();
    if let Some(text) = text {
        items.push(json!({
            "type": "message", "id": format!("msg_{}", session.session_id.simple()),
            "role": "assistant", "status": "completed", "phase": "commentary",
            "content": [{"type": "output_text", "text": text, "annotations": []}],
        }));
    }
    for (index, call) in calls.iter().enumerate() {
        let mut item = json!({
            "type": match call.kind {
                ToolCallKind::Function => "function_call",
                ToolCallKind::Custom => "custom_tool_call",
            },
            "id": format!("tool_{}_{index}", session.session_id.simple()),
            "call_id": call.id, "name": call.name, "status": "completed",
        });
        if let Some(namespace) = &call.namespace {
            item["namespace"] = json!(namespace);
        }
        match call.kind {
            ToolCallKind::Function => {
                item["arguments"] = json!(serde_json::to_string(&call.arguments)?);
            }
            ToolCallKind::Custom => item["input"] = json!(call.input),
        }
        items.push(item);
    }
    let response = json!({
        "id": response_id(session), "object": "response", "status": "completed",
        "created_at": session.received_at, "model": session.model_id, "output": items,
    });
    if !session.stream {
        let body = serde_json::to_vec(&response)?;
        ensure!(
            body.len() <= MAX_BODY_BYTES,
            "JSON response exceeds byte limit"
        );
        return Ok(body);
    }

    let mut body = Vec::new();
    let mut sequence = 0;
    let mut emit = |kind: &str, mut event: Value| -> Result<()> {
        event["type"] = json!(kind);
        event["sequence_number"] = json!(sequence);
        sequence += 1;
        let frame = format!("event: {kind}\ndata: {event}\n\n");
        ensure!(
            frame.len() <= MAX_BODY_BYTES - body.len(),
            "streaming reply exceeds byte limit"
        );
        body.extend_from_slice(frame.as_bytes());
        Ok(())
    };
    let mut started = response.clone();
    started["status"] = json!("in_progress");
    started["output"] = json!([]);
    emit("response.created", json!({"response": started}))?;
    for (index, item) in response["output"]
        .as_array()
        .expect("response output")
        .iter()
        .enumerate()
    {
        let message = item["type"] == "message";
        let mut added = item.clone();
        added["status"] = json!("in_progress");
        if message {
            added["content"] = json!([]);
        } else if item["type"] == "function_call" {
            added["arguments"] = json!("");
        } else {
            added["input"] = json!("");
        }
        emit(
            "response.output_item.added",
            json!({"output_index": index, "item": added}),
        )?;
        if message {
            let part = &item["content"][0];
            emit(
                "response.content_part.added",
                json!({
                    "item_id": item["id"], "output_index": index, "content_index": 0,
                    "part": {"type": "output_text", "text": "", "annotations": []},
                }),
            )?;
            emit(
                "response.output_text.delta",
                json!({
                    "item_id": item["id"], "output_index": index, "content_index": 0,
                    "delta": part["text"],
                }),
            )?;
            emit(
                "response.output_text.done",
                json!({
                    "item_id": item["id"], "output_index": index, "content_index": 0,
                    "text": part["text"],
                }),
            )?;
            emit(
                "response.content_part.done",
                json!({
                    "item_id": item["id"], "output_index": index, "content_index": 0, "part": part,
                }),
            )?;
        } else {
            let (field, event) = if item["type"] == "function_call" {
                ("arguments", "response.function_call_arguments")
            } else {
                ("input", "response.custom_tool_call_input")
            };
            emit(
                &format!("{event}.delta"),
                json!({
                    "item_id": item["id"], "call_id": item["call_id"],
                    "output_index": index, "delta": item[field],
                }),
            )?;
            let mut done = json!({"item_id": item["id"], "output_index": index});
            done[field] = item[field].clone();
            emit(&format!("{event}.done"), done)?;
        }
        emit(
            "response.output_item.done",
            json!({"output_index": index, "item": item}),
        )?;
    }
    emit("response.completed", json!({"response": response}))?;
    Ok(body)
}

fn append_span(payload: &mut Vec<u8>, bytes: &[u8]) -> EventText {
    let offset = payload.len();
    payload.extend_from_slice(bytes);
    EventText {
        offset,
        length: bytes.len(),
        present: true,
        ..EventText::default()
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
        "usage": if session.protocol == Protocol::AnthropicMessages { json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}) } else { Value::Null },
    });
    convert_json(
        session,
        zconv::Protocol::OpenAiChat,
        &serde_json::to_vec(&completion)?,
        1,
    )
}

fn convert_json(
    session: &Session,
    source: zconv::Protocol,
    payload: &[u8],
    item_count: usize,
) -> Result<Vec<u8>> {
    ensure!(
        payload.len() <= MAX_BODY_BYTES,
        "JSON response exceeds byte limit"
    );
    let id = response_id(session);
    let item_ids: Vec<_> = (0..item_count)
        .map(|index| format!("msg_{}_{index}", session.session_id.simple()))
        .collect();
    let item_refs: Vec<_> = item_ids.iter().map(String::as_str).collect();
    let options = Options {
        policy: Policy {
            drop_metadata: source != session.protocol.codec(),
            ..Policy::default()
        },
        context: Context {
            response_id: Some(&id),
            model: Some(&session.model_id),
            created: Some(session.received_at),
            item_ids: &item_refs,
            ..Context::default()
        },
        ..Options::default()
    };
    let mut tokens = vec![Token::EMPTY; 256];
    let mut records = vec![Record::EMPTY; 32];
    let mut scratch = Vec::new();
    let mut nested_tokens = vec![Token::EMPTY; 256];
    let mut output = vec![0; payload.len().max(1024)];
    loop {
        let workspace = Workspace {
            tokens: &mut tokens,
            records: &mut records,
            scratch: &mut scratch,
            nested_tokens: &mut nested_tokens,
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
                nested_tokens.resize(tokens.len(), Token::EMPTY);
            }
            Err(zconv::Error::ScratchTooSmall { needed }) if needed <= MAX_BODY_BYTES => {
                scratch.resize(needed, 0);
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
        Protocol::GeminiGenerateContent => "gemini",
    };
    format!("{prefix}_{}", session.session_id.simple())
}

fn text_stream(session: &Session, text: &str) -> Result<Vec<u8>> {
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
            kind: EventKind::ChoiceEnd,
            ..Event::EMPTY
        },
        Event {
            kind: EventKind::Finish,
            ..Event::EMPTY
        },
    ]);
    encode_stream(session, text.as_bytes(), &events, 1)
}

fn encode_stream(
    session: &Session,
    payload: &[u8],
    events: &[Event],
    slots: usize,
) -> Result<Vec<u8>> {
    ensure!(
        payload.len() <= MAX_BODY_BYTES,
        "streaming reply exceeds byte limit"
    );
    let id = response_id(session);
    let prefix = format!("msg_{}_", session.session_id.simple());
    let context = StreamContext {
        response_id: Some(&id),
        model: Some(&session.model_id),
        created: Some(session.received_at),
        item_id_prefix: Some(&prefix),
        // Unknown OpenAI usage must not reset the client's local context estimate.
        initial_usage: if session.protocol == Protocol::AnthropicMessages {
            Usage {
                input: Some(0),
                output: Some(0),
                total: Some(0),
                ..Usage::default()
            }
        } else {
            Usage::default()
        },
        ..StreamContext::default()
    };
    let mut config = StreamConfig::new(zconv::Protocol::OpenAiChat, session.protocol.codec());
    config.context = context;
    let mut encoder = EventEncoderState::new(config).map_err(|error| anyhow!(error))?;
    let mut tokens = vec![Token::EMPTY; 256];
    let mut items = vec![ActiveItem::EMPTY; slots];
    let mut checkpoints = vec![ActiveItem::EMPTY; slots];
    let mut aggregate = vec![0; (payload.len() + 1024).min(MAX_BODY_BYTES)];
    let mut output = vec![0; (payload.len() + 4096).min(MAX_BODY_BYTES)];
    loop {
        let buffers = EventEncoderBuffers {
            tokens: &mut tokens,
            items: &mut items,
            checkpoints: &mut checkpoints,
            aggregate: &mut aggregate,
        };
        match encoder.encode(context, payload, events, buffers, &mut output) {
            Ok(written) => {
                output.truncate(written);
                return Ok(output);
            }
            Err(Status::NeedBuffer { buffer, needed, .. }) if needed <= MAX_BODY_BYTES => {
                match buffer {
                    BufferKind::Pending => {
                        output.resize(needed.max(output.len() * 2).min(MAX_BODY_BYTES), 0)
                    }
                    BufferKind::Tokens => tokens.resize(
                        needed.max(tokens.len() * 2).min(MAX_BODY_BYTES),
                        Token::EMPTY,
                    ),
                    BufferKind::Aggregate => {
                        aggregate.resize(needed.max(aggregate.len() * 2).min(MAX_BODY_BYTES), 0)
                    }
                    BufferKind::Items => {
                        items.resize(needed, ActiveItem::EMPTY);
                        checkpoints.resize(needed, ActiveItem::EMPTY);
                    }
                    _ => bail!("could not encode streaming reply: missing {buffer:?} buffer"),
                }
            }
            Err(Status::NeedOutput) if output.len() < MAX_BODY_BYTES => {
                output.resize((output.len() * 2).min(MAX_BODY_BYTES), 0);
            }
            Err(status) => bail!("could not encode streaming reply: {status:?}"),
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
    let mut gemini = GeminiCompletion::default();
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
            terminal = if protocol == Protocol::GeminiGenerateContent {
                let value: Value = serde_json::from_slice(content)?;
                gemini.observe(&value)?;
                false
            } else if protocol == Protocol::OpenaiChat && content == b"[DONE]" {
                true
            } else {
                let value: Value = serde_json::from_slice(content)?;
                ensure!(value.is_object(), "SSE data must be a JSON object");
                let kind = value.get("type").and_then(Value::as_str);
                if protocol == Protocol::OpenaiResponses
                    && (kind == Some("response.completed")
                        || (kind == Some("response.incomplete")
                            && value
                                .pointer("/response/incomplete_details/reason")
                                .and_then(Value::as_str)
                                == Some("interrupted")))
                {
                    ensure!(
                        value
                            .pointer("/response/id")
                            .and_then(Value::as_str)
                            .is_some(),
                        "Responses completion event requires a string response.id"
                    );
                }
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
                    Protocol::GeminiGenerateContent => unreachable!("handled above"),
                }
            };
        }
        decoder.consume_event();
    }
    ensure!(!decoder.finish(), "SSE ends with an incomplete frame");
    ensure!(
        if protocol == Protocol::GeminiGenerateContent {
            gemini.finished()
        } else {
            terminal
        },
        "SSE response is missing its terminal event"
    );
    Ok(())
}

#[derive(Default)]
struct GeminiCompletion {
    candidates: std::collections::BTreeSet<u64>,
    completed: std::collections::BTreeSet<u64>,
    terminal: bool,
}

impl GeminiCompletion {
    fn observe(&mut self, value: &Value) -> Result<()> {
        ensure!(value.is_object(), "SSE data must be a JSON object");
        ensure!(!self.terminal, "SSE contains data after the terminal event");
        if value.get("error").is_some_and(Value::is_object)
            || value
                .pointer("/promptFeedback/blockReason")
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.is_empty() && reason != "BLOCK_REASON_UNSPECIFIED")
        {
            self.terminal = true;
            return Ok(());
        }
        let Some(candidates) = value.get("candidates") else {
            return Ok(());
        };
        let candidates = candidates
            .as_array()
            .ok_or_else(|| anyhow!("Gemini candidates must be an array"))?;
        for candidate in candidates {
            ensure!(candidate.is_object(), "Gemini candidate must be an object");
            let index = match candidate.get("index") {
                Some(index) => index.as_u64().ok_or_else(|| {
                    anyhow!("Gemini candidate index must be a nonnegative integer")
                })?,
                None => 0,
            };
            ensure!(
                !self.completed.contains(&index),
                "Gemini SSE contains a candidate after its finishReason"
            );
            self.candidates.insert(index);
            if let Some(reason) = candidate.get("finishReason") {
                let reason = reason
                    .as_str()
                    .ok_or_else(|| anyhow!("Gemini finishReason must be a string"))?;
                if !reason.is_empty() && reason != "FINISH_REASON_UNSPECIFIED" {
                    self.completed.insert(index);
                }
            }
        }
        Ok(())
    }

    fn finished(&self) -> bool {
        self.terminal || (!self.candidates.is_empty() && self.candidates == self.completed)
    }
}
