use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, Request, State},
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
    context::RequestContext,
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
                post(move |State(api), headers, body| generate(api, protocol, headers, body, None)),
            );
        }
    }
    if models
        .values()
        .any(|configured| configured.contains(&Protocol::GeminiGenerateContent))
    {
        router = router.route("/v1beta/models", get(gemini_models)).route(
            "/v1beta/models/{segment}",
            get(gemini_model).post(gemini_generate),
        );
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
    if bearer == Some(token.as_bytes())
        || headers.get("x-api-key") == Some(&token)
        || headers.get("x-goog-api-key") == Some(&token)
    {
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
    protocols.iter().copied().find(|protocol| match catalog {
        Protocol::AnthropicMessages => *protocol == Protocol::AnthropicMessages,
        Protocol::GeminiGenerateContent => *protocol == Protocol::GeminiGenerateContent,
        _ => matches!(protocol, Protocol::OpenaiChat | Protocol::OpenaiResponses),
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
    } else if protocol == Protocol::GeminiGenerateContent {
        Json(json!({"models": data.into_iter().map(|(_, info)| info).collect::<Vec<_>>()}))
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

async fn gemini_models(State(api): State<Api>) -> Json<Value> {
    Json(json!({
        "models": api.models.iter()
            .filter(|(_, protocols)| protocols.contains(&Protocol::GeminiGenerateContent))
            .map(|(id, _)| Protocol::GeminiGenerateContent.model_info(id))
            .collect::<Vec<_>>(),
    }))
}

async fn gemini_model(State(api): State<Api>, Path(id): Path<String>) -> Response {
    if api
        .models
        .get(&id)
        .is_some_and(|protocols| protocols.contains(&Protocol::GeminiGenerateContent))
    {
        Json(Protocol::GeminiGenerateContent.model_info(&id)).into_response()
    } else {
        api_error(
            Protocol::GeminiGenerateContent,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "unknown model for this protocol endpoint",
        )
    }
}

async fn gemini_generate(
    State(api): State<Api>,
    Path(segment): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let protocol = Protocol::GeminiGenerateContent;
    let Some((model_id, action)) = segment.rsplit_once(':') else {
        return api_error(
            protocol,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "expected a Gemini model action",
        );
    };
    if !api
        .models
        .get(model_id)
        .is_some_and(|protocols| protocols.contains(&protocol))
    {
        return api_error(
            protocol,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "unknown model for this protocol endpoint",
        );
    }
    let stream = match action {
        "generateContent" => false,
        "streamGenerateContent" => true,
        "countTokens" => {
            return api_error(
                protocol,
                StatusCode::NOT_IMPLEMENTED,
                "not_implemented_error",
                "p2mcp does not have the external model's tokenizer; use the client's local estimate",
            );
        }
        _ => {
            return api_error(
                protocol,
                StatusCode::NOT_FOUND,
                "not_found_error",
                "unsupported Gemini model action",
            );
        }
    };
    if query
        .get("alt")
        .is_some_and(|alt| if stream { alt != "sse" } else { alt != "json" })
    {
        return api_error(
            protocol,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "streamGenerateContent supports alt=sse; generateContent returns JSON",
        );
    }
    generate(api, protocol, headers, body, Some((model_id, stream))).await
}

async fn generate(
    api: Api,
    protocol: Protocol,
    headers: HeaderMap,
    body: Bytes,
    target: Option<(&str, bool)>,
) -> Response {
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return api_error(
            protocol,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid JSON request",
        );
    };
    if !request.is_object() {
        return api_error(
            protocol,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "request must be a JSON object",
        );
    }
    let (model_id, stream) = if let Some(target) = target {
        target
    } else {
        let Some(model_id) = request.get("model").and_then(Value::as_str) else {
            return api_error(
                protocol,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "model must be a string",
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
        (model_id, stream)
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
    let context = RequestContext::from_request(&headers, &request);
    let mut waiting =
        match api
            .bridge
            .enqueue(model_id, protocol, stream, context, request, body.len())
        {
            Ok(waiting) => waiting,
            Err(EnqueueError::Full) => {
                return api_error(
                    protocol,
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    "p2mcp inbox is full; wait for active requests to finish and retry",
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
                    Bytes::from_static(if protocol == Protocol::GeminiGenerateContent {
                        // Gemini CLI's Google SDK expects data frames, including keepalives.
                        b"data: {\"candidates\":[]}\n\n"
                    } else {
                        b": p2mcp waiting\n\n"
                    }),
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
        Protocol::GeminiGenerateContent => format!(
            "data: {}\n\n",
            gemini_error(StatusCode::GATEWAY_TIMEOUT, message)
        ),
    }
}

fn api_error(protocol: Protocol, status: StatusCode, kind: &str, message: &str) -> Response {
    let mut body = if protocol == Protocol::GeminiGenerateContent {
        gemini_error(status, message)
    } else {
        json!({"error": {"type": kind, "message": message}})
    };
    if protocol == Protocol::AnthropicMessages {
        body["type"] = json!("error");
    }
    (status, Json(body)).into_response()
}

fn gemini_error(status: StatusCode, message: &str) -> Value {
    let name = match status {
        StatusCode::BAD_REQUEST => "INVALID_ARGUMENT",
        StatusCode::UNAUTHORIZED => "UNAUTHENTICATED",
        StatusCode::NOT_FOUND => "NOT_FOUND",
        StatusCode::TOO_MANY_REQUESTS => "RESOURCE_EXHAUSTED",
        StatusCode::NOT_IMPLEMENTED => "UNIMPLEMENTED",
        StatusCode::GATEWAY_TIMEOUT => "DEADLINE_EXCEEDED",
        _ => "INTERNAL",
    };
    json!({"error": {"code": status.as_u16(), "status": name, "message": message}})
}
