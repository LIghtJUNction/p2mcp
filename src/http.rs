use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::stream;
use serde_json::{Value, json};
use tokio::time;

use crate::{
    bridge::{Bridge, EnqueueError, Waiting},
    config::MAX_BODY_BYTES,
    wire::Protocol,
};

#[derive(Clone)]
struct Api {
    bridge: Bridge,
    models: Arc<BTreeMap<String, BTreeSet<Protocol>>>,
    catalog_protocol: Protocol,
    timeout: Duration,
}

pub(crate) fn router(
    bridge: Bridge,
    models: BTreeMap<String, BTreeSet<Protocol>>,
    catalog_paths: BTreeSet<String>,
    catalog_default: Option<Protocol>,
    timeout: Duration,
) -> Router {
    let mut router = Router::new()
        .route("/v1/models", get(models_list))
        .route("/v1/models/{id}", get(model_info));

    for protocol in [
        Protocol::OpenaiResponses,
        Protocol::OpenaiChat,
        Protocol::AnthropicMessages,
    ] {
        if models
            .values()
            .any(|configured| configured.contains(&protocol))
        {
            router = router.route(
                &protocol.generation_path(),
                post(move |State(api), headers, body| generate(api, protocol, headers, body)),
            );
        }
    }
    for path in catalog_paths {
        router = router.route(&path, get(codex_models));
    }
    let protocols: BTreeSet<_> = models.values().flatten().copied().collect();
    let catalog_protocol = catalog_default
        .filter(|protocol| protocols.contains(protocol))
        .or_else(|| protocols.first().copied())
        .unwrap_or(Protocol::OpenaiResponses);
    router
        .with_state(Api {
            bridge,
            models: Arc::new(models),
            catalog_protocol,
            timeout,
        })
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

pub(crate) fn with_token(router: Router, token: Option<HeaderValue>) -> Router {
    match token {
        Some(token) => router.route_layer(middleware::from_fn_with_state(token, authorize)),
        None => router,
    }
}

async fn authorize(State(token): State<HeaderValue>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let bearer = headers.get(header::AUTHORIZATION).and_then(|value| {
        let (scheme, value) = value.to_str().ok()?.split_once(' ')?;
        scheme
            .eq_ignore_ascii_case("bearer")
            .then_some(value.as_bytes())
    });
    if bearer == Some(token.as_bytes()) || headers.get("x-api-key") == Some(&token) {
        next.run(request).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(
                json!({"error": {"type": "authentication_error", "message": "invalid API token"}}),
            ),
        )
            .into_response()
    }
}

fn catalog_protocol(headers: &HeaderMap, default: Protocol) -> Protocol {
    if headers.contains_key("anthropic-version") {
        Protocol::AnthropicMessages
    } else {
        default
    }
}

fn catalog_model(protocols: &BTreeSet<Protocol>, catalog: Protocol) -> Option<Protocol> {
    protocols.iter().copied().find(|protocol| {
        (*protocol == Protocol::AnthropicMessages) == (catalog == Protocol::AnthropicMessages)
    })
}

async fn models_list(State(api): State<Api>, headers: HeaderMap) -> Json<Value> {
    let protocol = catalog_protocol(&headers, api.catalog_protocol);
    let data: Vec<_> = api
        .models
        .iter()
        .filter_map(|(id, protocols)| {
            catalog_model(protocols, protocol).map(|selected| (id, selected.model_info(id)))
        })
        .collect();
    if protocol == Protocol::AnthropicMessages {
        Json(json!({
            "data": data.iter().map(|(_, info)| info).collect::<Vec<_>>(),
            "has_more": false,
            "first_id": data.first().map(|(id, _)| id),
            "last_id": data.last().map(|(id, _)| id),
        }))
    } else {
        Json(
            json!({"object": "list", "data": data.into_iter().map(|(_, info)| info).collect::<Vec<_>>()}),
        )
    }
}

async fn codex_models(State(api): State<Api>) -> Json<Value> {
    let models: Vec<_> = api
        .models
        .iter()
        .filter(|(_, protocols)| protocols.contains(&Protocol::OpenaiResponses))
        .enumerate()
        .map(|(priority, (id, _))| {
            json!({
                "slug": id,
                "display_name": id,
                "description": "Replies supplied by an external MCP client.",
                "supported_reasoning_levels": [],
                "shell_type": "unified_exec",
                "visibility": "list",
                "supported_in_api": true,
                "priority": priority,
                "support_verbosity": false,
                "supports_reasoning_summary_parameter": true,
                "default_reasoning_summary": "auto",
                // Preserve Codex 0.174's fallback compaction policy without claiming a model capacity.
                "auto_compact_token_limit": 244_800,
                "truncation_policy": {"mode": "bytes", "limit": 10_000},
                "experimental_supported_tools": [],
                "include_skills_usage_instructions": false,
                "include_plugin_usage_instructions": false,
                "include_apps_usage_instructions": false,
                "base_instructions": include_str!("../contrib/codex/prompt.md"),
            })
        })
        .collect();
    Json(json!({"models": models}))
}

async fn model_info(
    State(api): State<Api>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let protocol = catalog_protocol(&headers, api.catalog_protocol);
    match api
        .models
        .get(&id)
        .and_then(|protocols| catalog_model(protocols, protocol))
    {
        Some(protocol) => Json(protocol.model_info(&id)).into_response(),
        None => api_error(
            protocol,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "unknown model ID",
        ),
    }
}

async fn generate(api: Api, protocol: Protocol, headers: HeaderMap, body: Bytes) -> Response {
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return api_error(
            protocol,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid JSON request",
        );
    };
    let Some(model_id) = request.get("model").and_then(Value::as_str) else {
        return api_error(
            protocol,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "model must be a string",
        );
    };
    let Some((model_id, _)) = api
        .models
        .get_key_value(model_id)
        .filter(|(_, candidates)| candidates.contains(&protocol))
    else {
        return api_error(
            protocol,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "unknown model for this protocol endpoint",
        );
    };
    let stream = match request.get("stream") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(stream)) => *stream,
        _ => {
            return api_error(
                protocol,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "stream must be a boolean",
            );
        }
    };
    let conversation = conversation_id(&headers, &request);
    let mut waiting = match api.bridge.enqueue(
        model_id,
        protocol,
        stream,
        conversation,
        request,
        body.len(),
    ) {
        Ok(waiting) => waiting,
        Err(EnqueueError::Full) => {
            return api_error(
                protocol,
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "p2mcp inbox is full; finish active requests or drain inactive buffered requests and retry",
            );
        }
        Err(EnqueueError::Unavailable) => {
            return api_error(
                protocol,
                StatusCode::NOT_FOUND,
                "not_found_error",
                "model is unavailable after configuration reload",
            );
        }
    };
    if stream {
        return streaming_response(waiting, api.timeout, protocol);
    }
    match time::timeout(api.timeout, &mut waiting.receiver).await {
        Ok(Ok(reply)) => (
            [
                (header::CONTENT_TYPE, reply.content_type),
                (header::CACHE_CONTROL, "no-store"),
            ],
            reply.body,
        )
            .into_response(),
        _ => api_error(
            protocol,
            StatusCode::GATEWAY_TIMEOUT,
            "timeout_error",
            "no MCP reply arrived before the harness deadline",
        ),
    }
}

fn conversation_id(headers: &HeaderMap, request: &Value) -> Option<String> {
    let metadata_id = |metadata: &Value| {
        ["thread_id", "session_id"]
            .iter()
            .filter_map(|key| metadata.get(*key).and_then(Value::as_str))
            .find(|id| !id.is_empty() && id.len() <= 256)
            .map(str::to_owned)
    };
    [
        "x-p2mcp-conversation-id",
        "thread-id",
        "session-id",
        "session_id",
        "x-claude-code-session-id",
    ]
    .iter()
    .filter_map(|header| headers.get(*header).and_then(|value| value.to_str().ok()))
    .find(|id| !id.is_empty() && id.len() <= 256)
    .map(str::to_owned)
    .or_else(|| {
        let metadata = request.get("client_metadata")?;
        metadata_id(metadata).or_else(|| {
            let encoded = metadata.get("x-codex-turn-metadata")?.as_str()?;
            let decoded: Value = serde_json::from_str(encoded).ok()?;
            metadata_id(&decoded)
        })
    })
}

fn streaming_response(waiting: Waiting, timeout: Duration, protocol: Protocol) -> Response {
    const KEEP_ALIVE: Duration = Duration::from_secs(10);

    let deadline = time::Instant::now() + timeout;
    let frames = stream::unfold(
        Some((waiting, time::interval(KEEP_ALIVE))),
        move |state| async move {
            let (mut waiting, mut interval) = state?;
            let (bytes, next) = tokio::select! {
                biased;
                _ = time::sleep_until(deadline) => (
                    Bytes::from(stream_error(protocol)),
                    None,
                ),
                reply = &mut waiting.receiver => (
                    reply.map_or_else(|_| Bytes::from(stream_error(protocol)), |reply| Bytes::from(reply.body)),
                    None,
                ),
                _ = interval.tick() => (
                    Bytes::from_static(b": p2mcp waiting\n\n"),
                    Some((waiting, interval)),
                ),
            };
            Some((Ok::<_, Infallible>(bytes), next))
        },
    );
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(frames),
    )
        .into_response()
}

fn stream_error(protocol: Protocol) -> String {
    let message = "no MCP reply arrived before the harness deadline";
    let error = json!({"type": "timeout_error", "message": message});
    match protocol {
        Protocol::OpenaiResponses => format!(
            "event: response.failed\ndata: {}\n\n",
            json!({
                "type": "response.failed",
                "sequence_number": 0,
                "response": {
                    "status": "failed",
                    "error": {"code": "timeout", "message": message},
                },
            })
        ),
        Protocol::AnthropicMessages => format!(
            "event: error\ndata: {}\n\n",
            json!({"type": "error", "error": error})
        ),
        Protocol::OpenaiChat => format!("data: {}\n\n", json!({"error": error})),
    }
}

fn api_error(protocol: Protocol, status: StatusCode, kind: &str, message: &str) -> Response {
    let mut body = json!({"error": {"type": kind, "message": message}});
    if protocol == Protocol::AnthropicMessages {
        body["type"] = json!("error");
    }
    (status, Json(body)).into_response()
}
