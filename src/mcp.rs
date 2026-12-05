use std::sync::Arc;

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
struct ModelArgs {
    /// Virtual model ID returned by list_models.
    model_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SessionArgs {
    /// Optional model filter. Omit to list every active request.
    model_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReplyArgs {
    /// Virtual model ID returned by list_models.
    model_id: String,
    /// Request UUID returned by receive or list_sessions. Required when the model has multiple active requests.
    #[schemars(with = "Option<String>")]
    session_id: Option<Uuid>,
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
        description = "List harness requests currently waiting for a reply. Optionally filter by model_id."
    )]
    fn list_sessions(&self, Parameters(args): Parameters<SessionArgs>) -> CallToolResult {
        tool_result(
            self.bridge
                .sessions(args.model_id.as_deref())
                .map(|sessions| json!({"sessions": sessions})),
        )
    }

    #[tool(
        description = "Drain this virtual model's buffered harness requests in arrival order. Each includes a request UUID and an active flag."
    )]
    fn receive(&self, Parameters(args): Parameters<ModelArgs>) -> CallToolResult {
        tool_result(
            self.bridge
                .receive(&args.model_id)
                .map(|requests| json!({"requests": requests})),
        )
    }

    #[tool(
        description = "Reply to a waiting harness request with exactly one of text, response_json, or response_sse. An inactive request produces a tool error."
    )]
    fn respond(&self, Parameters(args): Parameters<ReplyArgs>) -> CallToolResult {
        tool_result((|| {
            let session = self.bridge.session(&args.model_id, args.session_id)?;
            let reply = WireReply::new(
                &session,
                args.text,
                args.response_json.map(Value::Object),
                args.response_sse,
            )?;
            self.bridge.respond(&session, reply)?;
            Ok(
                json!({"model_id": session.model_id, "session_id": session.session_id, "delivered": true}),
            )
        })())
    }
}

#[tool_handler(router = self.tools)]
impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions("Use list_models to discover harnesses, list_sessions to find live requests, receive to read their queued inputs, and respond to answer a waiting request.")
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
