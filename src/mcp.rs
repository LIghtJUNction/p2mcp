use std::sync::Arc;

use anyhow::{Result, bail};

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

use crate::{bridge::Bridge, config::MAX_BODY_BYTES, wire::WireReply};

#[derive(Clone)]
pub(crate) struct Mcp {
    bridge: Bridge,
    tools: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RequestArgs {
    /// Virtual model ID. Provide with session_id when opening a request.
    model_id: Option<String>,
    /// Request UUID from list_sessions. Provide with model_id.
    #[schemars(with = "Option<String>")]
    session_id: Option<Uuid>,
    /// Short ID returned by an earlier receive or respond. Use by itself.
    session_hash: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SessionArgs {
    /// Optional model filter. Omit to list every active or buffered request.
    model_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReplyArgs {
    /// Virtual model ID. Provide with session_id when opening a request.
    model_id: Option<String>,
    /// Request UUID from list_sessions. Provide with model_id.
    #[schemars(with = "Option<String>")]
    session_id: Option<Uuid>,
    /// Short ID returned by an earlier receive or respond. Use by itself.
    session_hash: Option<String>,
    /// Plain assistant text. Encoded for the harness's protocol and streaming mode.
    text: Option<String>,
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
        description = "List active and buffered harness requests, including their model_id and session_id."
    )]
    fn list_sessions(&self, Parameters(args): Parameters<SessionArgs>) -> CallToolResult {
        tool_result(
            self.bridge
                .sessions(args.model_id.as_deref())
                .map(|sessions| json!({"sessions": sessions})),
        )
    }

    #[tool(
        description = "Take a buffered request using model_id and session_id, or reuse its session_hash."
    )]
    fn receive(&self, Parameters(args): Parameters<RequestArgs>) -> CallToolResult {
        tool_result((|| {
            let (model_id, session_id) =
                self.target(args.model_id, args.session_id, args.session_hash)?;
            let request = self.bridge.receive(&model_id, session_id)?;
            let session_hash = self.bridge.bind_hash(&request.session);
            Ok(json!({"requests": [request], "session_hash": session_hash}))
        })())
    }

    #[tool(
        description = "Reply to an active request using model_id and session_id, or reuse its session_hash."
    )]
    fn respond(&self, Parameters(args): Parameters<ReplyArgs>) -> CallToolResult {
        tool_result((|| {
            let (model_id, session_id) =
                self.target(args.model_id, args.session_id, args.session_hash)?;
            let session = self.bridge.session(&model_id, session_id)?;
            let reply = WireReply::new(
                &session,
                args.text,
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
        session_id: Option<Uuid>,
        session_hash: Option<String>,
    ) -> Result<(String, Uuid)> {
        match (model_id, session_id, session_hash) {
            (Some(model_id), Some(session_id), None) => Ok((model_id, session_id)),
            (None, None, Some(hash)) => self.bridge.resolve_hash(&hash),
            _ => bail!("provide both model_id and session_id, or session_hash alone"),
        }
    }
}

#[tool_handler(router = self.tools)]
impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions("Use list_models to discover harnesses, list_sessions to find active and buffered requests, then use their model_id and session_id once. Reuse the returned session_hash by itself for later calls on that request.")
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
