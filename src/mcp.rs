use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail, ensure};

use axum::Router;
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    bridge::Bridge,
    config::MAX_BODY_BYTES,
    view,
    wire::{ToolCall, WireReply},
};

#[derive(Clone)]
pub(crate) struct Mcp {
    bridge: Bridge,
    tools: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RequestArgs {
    /// Optional model ID assertion for a request.
    model_id: Option<String>,
    /// Select the unique active request in this harness conversation, or assert a request's conversation.
    /// May combine with model_id and request_id/session_id; not with session_hash.
    conversation_id: Option<String>,
    /// Request UUID from list_sessions.
    #[schemars(with = "Option<String>")]
    request_id: Option<Uuid>,
    /// Legacy name for request_id.
    #[schemars(with = "Option<String>")]
    session_id: Option<Uuid>,
    /// Short ID returned by an earlier receive or respond. Use by itself.
    session_hash: Option<String>,
    /// Omit to deduplicate tools with cursor; true forces inclusion; false omits known definitions.
    include_tools: Option<bool>,
    /// Previous receive cursor, only while its full context is retained. Omit to recover a full view.
    cursor: Option<String>,
    /// Wait up to 20000 ms for the next active request, when selecting by conversation_id only.
    wait_ms: Option<u64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct InspectArgs {
    /// Optional model ID assertion for a request UUID.
    model_id: Option<String>,
    /// Request UUID from list_sessions. Keep the same request across pages.
    #[schemars(with = "Option<String>")]
    request_id: Option<Uuid>,
    /// Legacy name for request_id.
    #[schemars(with = "Option<String>")]
    session_id: Option<Uuid>,
    /// Short request ID. Use by itself instead of a UUID or model ID.
    session_hash: Option<String>,
    /// JSON Pointer within the native request; omit or use "" for the whole body.
    path: Option<String>,
    /// UTF-8 byte offset in the selected value's compact JSON. Defaults to zero.
    offset: Option<usize>,
    /// Maximum page text bytes, from 1 to 65536. Defaults to 16384.
    limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SessionArgs {
    /// Optional model filter. Omit to list every active or buffered request.
    model_id: Option<String>,
    /// Optional conversation filter. Select one harness thread across model requests.
    conversation_id: Option<String>,
    /// Exact working directory or workspace root. Combined with other filters.
    workspace: Option<String>,
    /// true selects waiting requests; false selects ended requests still buffered.
    active: Option<bool>,
    /// true selects unread requests; false selects requests already received.
    buffered: Option<bool>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReplyArgs {
    /// Optional model ID assertion for a request.
    model_id: Option<String>,
    /// Request UUID from list_sessions.
    #[schemars(with = "Option<String>")]
    request_id: Option<Uuid>,
    /// Legacy name for request_id.
    #[schemars(with = "Option<String>")]
    session_id: Option<Uuid>,
    /// Short ID returned by an earlier receive or respond. Use by itself.
    session_hash: Option<String>,
    /// Assistant text. With tool_calls, Anthropic emits a text block first;
    /// OpenAI Responses emits commentary before the calls.
    text: Option<String>,
    /// Tool calls with id/name and function arguments, or type=custom and raw input.
    /// Anthropic and OpenAI Responses accept accompanying text. Responses also preserves namespace.
    tool_calls: Option<Vec<ToolCall>>,
    /// Complete native JSON response for a non-streaming request.
    response_json: Option<serde_json::Map<String, Value>>,
    /// Complete native SSE response for a streaming request, including its terminal event.
    response_sse: Option<String>,
}

#[tool_router(router = tools)]
impl Mcp {
    pub fn new(bridge: Bridge) -> Self {
        Self {
            bridge,
            tools: Self::tools(),
        }
    }

    #[tool(
        description = "List virtual models, their configured status, protocols, and buffered and active request counts."
    )]
    fn list_models(&self) -> CallToolResult {
        CallToolResult::structured(json!({"models": self.bridge.models()}))
    }

    #[tool(
        description = "Find harness requests by model, conversation, exact workspace and state. Includes working directory, workspace roots and a short user-text preview."
    )]
    fn list_sessions(&self, Parameters(args): Parameters<SessionArgs>) -> CallToolResult {
        tool_result(
            self.bridge
                .sessions(
                    args.model_id.as_deref(),
                    args.conversation_id.as_deref(),
                    args.workspace.as_deref(),
                    args.active,
                    args.buffered,
                )
                .map(|sessions| json!({"sessions": sessions})),
        )
    }

    #[tool(
        description = "Read a request by request_id/session_hash, or select the unique active request by conversation_id. Use wait_ms with a conversation to wait briefly for a retry or next turn. Reuse cursor to omit unchanged context; omit cursor for the full request."
    )]
    async fn receive(&self, Parameters(args): Parameters<RequestArgs>) -> CallToolResult {
        tool_result(async {
            let request = if let Some(wait_ms) = args.wait_ms {
                let Some(conversation_id) = args.conversation_id.as_deref() else {
                    bail!("wait_ms requires conversation_id");
                };
                ensure!(
                    args.request_id.is_none() && args.session_id.is_none() && args.session_hash.is_none(),
                    "wait_ms matches future requests and cannot be combined with a request ID or hash"
                );
                ensure!(wait_ms <= 20_000, "wait_ms must be between 0 and 20000");
                self.bridge
                    .wait_for_conversation(args.model_id.as_deref(), conversation_id, Duration::from_millis(wait_ms))
                    .await?
            } else if let Some(conversation_id) = args.conversation_id.as_deref() {
                if args.session_hash.is_some() {
                    bail!("use session_hash by itself; do not combine it with conversation_id");
                }
                let request_id = match (args.request_id, args.session_id) {
                    (Some(id), None) | (None, Some(id)) => Some(id),
                    (None, None) => None,
                    _ => bail!("provide only one of request_id and its legacy alias session_id"),
                };
                self.bridge.receive_conversation(
                    args.model_id.as_deref(),
                    conversation_id,
                    request_id,
                )?
            } else {
                let (model_id, session_id) = self.target(
                    args.model_id,
                    args.request_id,
                    args.session_id,
                    args.session_hash,
                )?;
                self.bridge.receive(&model_id, session_id)?
            };
            let session_hash = self.bridge.bind_hash(&request.session);
            let mut result = view::receive(&request, args.cursor.as_deref(), args.include_tools)?;
            result["session_hash"] = json!(session_hash);
            Ok(result)
        }.await)
    }

    #[tool(
        description = "Inspect one active request without consuming its buffer. Select a JSON Pointer and page through compact JSON text, 16 KiB by default and at most 64 KiB. Reuse the same request_id/session_hash and path with next_offset; partial reads never issue a context cursor."
    )]
    fn inspect_request(&self, Parameters(args): Parameters<InspectArgs>) -> CallToolResult {
        tool_result((|| {
            let (model_id, request_id) = self.target(
                args.model_id,
                args.request_id,
                args.session_id,
                args.session_hash,
            )?;
            let path = args.path.as_deref().unwrap_or("");
            let (session, value) = self.bridge.inspect(&model_id, request_id, path)?;
            let mut result = view::inspect(
                &value,
                args.offset.unwrap_or(0),
                args.limit.unwrap_or(view::DEFAULT_INSPECTION_BYTES),
            )?;
            result["request_id"] = json!(session.request_id);
            result["model_id"] = json!(&session.model_id);
            result["conversation_id"] = json!(&session.context.conversation_id);
            result["path"] = json!(path);
            result["session_hash"] = json!(self.bridge.bind_hash(&session));
            Ok(result)
        })())
    }

    #[tool(description = "Reply to an active request using request_id or session_hash.")]
    fn respond(&self, Parameters(args): Parameters<ReplyArgs>) -> CallToolResult {
        tool_result((|| {
            let (model_id, session_id) = self.target(
                args.model_id,
                args.request_id,
                args.session_id,
                args.session_hash,
            )?;
            let session = self.bridge.session(&model_id, session_id)?;
            let reply = WireReply::new(
                &session,
                args.text,
                args.tool_calls,
                args.response_json.map(Value::Object),
                args.response_sse,
            )?;
            self.bridge.respond(&session, reply)?;
            let session_hash = self.bridge.bind_hash(&session);
            Ok(json!({"session_hash": session_hash, "delivered": true}))
        })())
    }

    fn target(
        &self,
        model_id: Option<String>,
        request_id: Option<Uuid>,
        session_id: Option<Uuid>,
        session_hash: Option<String>,
    ) -> Result<(String, Uuid)> {
        let id = match (request_id, session_id, session_hash) {
            (Some(id), None, None) | (None, Some(id), None) => id,
            (None, None, Some(hash)) if model_id.is_none() => self.bridge.resolve_hash(&hash)?,
            _ => bail!("provide request_id or session_hash; session_id is a legacy alias"),
        };
        let actual = match model_id {
            Some(expected) => {
                let actual = self.bridge.request_model(id)?;
                if expected != actual {
                    bail!("request {id} does not belong to model {expected:?}");
                }
                actual
            }
            None => self.bridge.request_model(id)?,
        };
        Ok((actual, id))
    }
}

#[tool_handler(router = self.tools)]
impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions("Use list_models to discover harnesses and list_sessions to find conversations or buffered requests. Use inspect_request for bounded JSON Pointer reads of a large active request without consuming its buffer; keep the same request and path across pages. Receive by conversation_id to select its unique active request across turns; multiple matches require model_id or request_id. Respond with the returned request_id or session_hash, never conversation_id. Reuse session_hash by itself for later calls on that request.")
    }
}

pub(crate) fn router(bridge: Bridge, host: &str) -> Router {
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation()
        .with_max_request_body_bytes(MAX_BODY_BYTES);
    // Wildcard bind addresses are not the hostnames clients will use.
    if !matches!(host, "0.0.0.0" | "::") {
        config = config.with_allowed_hosts([
            host.to_owned(),
            "localhost".into(),
            "127.0.0.1".into(),
            "::1".into(),
        ]);
    } else {
        config = config.with_allowed_hosts(Vec::<String>::new());
    }
    let service = StreamableHttpService::new(
        move || Ok(Mcp::new(bridge.clone())),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    Router::new().nest_service("/mcp", service).layer(
        tower_http::limit::RequestBodyLimitLayer::new(MAX_BODY_BYTES),
    )
}

fn tool_result(result: anyhow::Result<Value>) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_selector_is_receive_only_and_unknown_fields_stay_rejected() {
        let args: RequestArgs =
            serde_json::from_value(json!({"conversation_id": "thread"})).unwrap();
        assert_eq!(args.conversation_id.as_deref(), Some("thread"));
        for invalid in [
            json!({"conversation_id": "thread"}),
            json!({"cursor": "cursor"}),
            json!({"include_tools": false}),
        ] {
            assert!(serde_json::from_value::<InspectArgs>(invalid).is_err());
        }
        assert!(
            serde_json::from_value::<ReplyArgs>(json!({
                "conversation_id": "thread", "text": "not a request-specific reply",
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<RequestArgs>(json!({
                "conversation_id": "thread", "conversation": "unknown alias",
            }))
            .is_err()
        );
    }
}
