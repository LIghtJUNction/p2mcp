use std::collections::BTreeSet;

use axum::http::HeaderMap;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

const MAX_PATH_BYTES: usize = 4096;
const MAX_CLAUDE_METADATA_BYTES: usize = 4096;
const MAX_WORKSPACES: usize = 32;
const PREVIEW_CHARS: usize = 160;

/// Client-provided context for finding requests, never a filesystem authority.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct RequestContext {
    pub conversation_id: Option<String>,
    pub cwd: Option<String>,
    pub cwd_source: Option<&'static str>,
    pub workspace_roots: Vec<String>,
    pub preview: Option<String>,
}

impl RequestContext {
    pub fn from_request(headers: &HeaderMap, request: &Value) -> Self {
        let metadata = request.get("client_metadata").unwrap_or(&Value::Null);
        let encoded = metadata
            .get("x-codex-turn-metadata")
            .and_then(Value::as_str);
        let turn: Value = encoded
            .filter(|text| text.len() <= 65_536)
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(Value::Null);
        let metadata_id = |value: &Value| {
            ["thread_id", "session_id"]
                .into_iter()
                .find_map(|key| value.get(key).and_then(|id| identifier(id, 256)))
        };
        let conversation_id = [
            "x-p2mcp-conversation-id",
            "thread-id",
            "session-id",
            "session_id",
            "x-claude-code-session-id",
        ]
        .into_iter()
        .find_map(|name| header(headers, name, 256))
        .or_else(|| metadata_id(metadata))
        .or_else(|| metadata_id(&turn))
        .or_else(|| claude_session_id(request));

        let texts = user_texts(request);
        let environment = texts.iter().rev().find_map(|text| {
            text.trim()
                .strip_prefix("<environment_context>")?
                .strip_suffix("</environment_context>")
        });
        let cwd = header(headers, "x-p2mcp-cwd", MAX_PATH_BYTES)
            .map(|cwd| (cwd, "header"))
            .or_else(|| {
                metadata
                    .get("cwd")
                    .and_then(|cwd| identifier(cwd, MAX_PATH_BYTES))
                    .map(|cwd| (cwd, "client_metadata"))
            })
            .or_else(|| {
                turn.get("cwd")
                    .and_then(|cwd| identifier(cwd, MAX_PATH_BYTES))
                    .map(|cwd| (cwd, "codex_turn_metadata"))
            })
            .or_else(|| {
                let cwd = element(environment?, "cwd")?;
                valid(cwd, MAX_PATH_BYTES).map(|cwd| (cwd, "environment_context"))
            });

        let mut workspace_roots = workspaces(metadata);
        if workspace_roots.is_empty() {
            workspace_roots = workspaces(&turn);
        }
        if workspace_roots.is_empty()
            && let Some(roots) = environment.and_then(|env| element(env, "workspace_roots"))
        {
            workspace_roots = roots
                .split("<root>")
                .skip(1)
                .filter_map(|tail| tail.split_once("</root>"))
                .filter_map(|(root, _)| valid(root, MAX_PATH_BYTES))
                .take(MAX_WORKSPACES)
                .collect();
        }
        let (cwd, cwd_source) = cwd.map_or((None, None), |(cwd, source)| (Some(cwd), Some(source)));
        Self {
            conversation_id,
            cwd,
            cwd_source,
            workspace_roots: workspace_roots.into_iter().collect(),
            preview: texts.into_iter().rev().find_map(preview),
        }
    }

    pub fn matches_workspace(&self, workspace: &str) -> bool {
        self.cwd.as_deref() == Some(workspace)
            || self.workspace_roots.iter().any(|root| root == workspace)
    }
}

// Claude Code 2.1.334 supplies a JSON envelope in metadata.user_id. The API's
// generic user_id identifies a user, not a conversation: only use a validated
// session UUID from this envelope, after explicit context headers/metadata.
fn claude_session_id(request: &Value) -> Option<String> {
    let encoded = request.pointer("/metadata/user_id")?.as_str()?;
    if encoded.len() > MAX_CLAUDE_METADATA_BYTES {
        return None;
    }
    let envelope: Value = serde_json::from_str(encoded).ok()?;
    let session = envelope.get("session_id")?.as_str()?;
    Some(Uuid::parse_str(session).ok()?.to_string())
}

fn valid(text: &str, limit: usize) -> Option<String> {
    (!text.trim().is_empty() && text.len() <= limit && !text.chars().any(char::is_control))
        .then(|| text.to_owned())
}

fn identifier(value: &Value, limit: usize) -> Option<String> {
    valid(value.as_str()?, limit)
}

fn header(headers: &HeaderMap, name: &str, limit: usize) -> Option<String> {
    valid(headers.get(name)?.to_str().ok()?, limit)
}

fn element<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (_, tail) = text.split_once(&format!("<{name}>"))?;
    tail.split_once(&format!("</{name}>"))
        .map(|(value, _)| value)
}

fn workspaces(metadata: &Value) -> BTreeSet<String> {
    metadata
        .get("workspaces")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|workspaces| workspaces.keys())
        .filter_map(|root| valid(root, MAX_PATH_BYTES))
        .take(MAX_WORKSPACES)
        .collect()
}

fn user_texts(request: &Value) -> Vec<&str> {
    let history = request
        .get("input")
        .or_else(|| request.get("messages"))
        .or_else(|| request.get("contents"));
    let Some(history) = history else {
        return Vec::new();
    };
    if let Some(text) = history.as_str() {
        return vec![text];
    }
    let mut texts = Vec::new();
    for message in history.as_array().into_iter().flatten() {
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let content = message.get("content").or_else(|| message.get("parts"));
        if let Some(text) = content.and_then(Value::as_str) {
            texts.push(text);
        } else {
            for block in content.and_then(Value::as_array).into_iter().flatten() {
                if matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("text" | "input_text") | None
                ) && let Some(text) = block.get("text").and_then(Value::as_str)
                {
                    texts.push(text);
                }
            }
        }
    }
    texts
}

fn preview(text: &str) -> Option<String> {
    let mut text = text.trim();
    if text.starts_with("<codex_internal_context source=\"user_goal\">") {
        let tail = text.split_once("User set the goal: \"")?.1;
        let end = tail
            .find("\nUser set goal status:")
            .or_else(|| tail.find("\n</codex_internal_context>"))?;
        text = tail[..end].trim_end().strip_suffix('"')?;
    } else if text.starts_with("<environment_context>")
        || text.starts_with("<codex_internal_context")
        || text.starts_with("# AGENTS.md instructions")
    {
        return None;
    }
    let mut output = String::new();
    let mut pending_space = false;
    let mut count = 0;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = !output.is_empty();
            continue;
        }
        if ch.is_control() {
            continue;
        }
        if count >= PREVIEW_CHARS {
            output.push('…');
            break;
        }
        if pending_space {
            output.push(' ');
            pending_space = false;
            count += 1;
            if count >= PREVIEW_CHARS {
                output.pop();
                output.push('…');
                break;
            }
        }
        output.push(ch);
        count += 1;
    }
    (!output.is_empty()).then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_context_uses_current_environment_and_sorted_workspace_keys() {
        let request = json!({
            "client_metadata": {"thread_id": "thread", "x-codex-turn-metadata": json!({
                "workspaces": {"/work/z/app": {"secret": "not exposed"}, "/work/a/app": {}}
            }).to_string()},
            "input": [
                {"role": "user", "content": [{"type": "input_text", "text": "<environment_context><cwd>/old</cwd></environment_context>"}]},
                {"role": "user", "content": [
                    {"type": "input_text", "text": "<environment_context><cwd>/work/a/app/src</cwd></environment_context>"},
                    {"type": "input_text", "text": "修复  并行\n会话"}
                ]}
            ]
        });
        let context = RequestContext::from_request(&HeaderMap::new(), &request);
        assert_eq!(context.cwd.as_deref(), Some("/work/a/app/src"));
        assert_eq!(context.cwd_source, Some("environment_context"));
        assert_eq!(context.workspace_roots, ["/work/a/app", "/work/z/app"]);
        assert_eq!(context.preview.as_deref(), Some("修复 并行 会话"));
        assert!(context.matches_workspace("/work/a/app"));
        assert!(!context.matches_workspace("app"));
    }

    #[test]
    fn explicit_context_wins_and_invalid_values_fall_back_without_truncation() {
        let mut headers = HeaderMap::new();
        headers.insert("x-p2mcp-cwd", "/header".parse().unwrap());
        headers.insert("thread-id", "header-thread".parse().unwrap());
        let request = json!({"client_metadata": {"cwd": "C:\\项目\\app", "thread_id": "body"}});
        let context = RequestContext::from_request(&headers, &request);
        assert_eq!(context.cwd.as_deref(), Some("/header"));
        assert_eq!(context.conversation_id.as_deref(), Some("header-thread"));
        headers.insert(
            "x-p2mcp-cwd",
            "x".repeat(MAX_PATH_BYTES + 1).parse().unwrap(),
        );
        assert_eq!(
            RequestContext::from_request(&headers, &request)
                .cwd
                .as_deref(),
            Some("C:\\项目\\app")
        );
        assert!(valid("/bad\npath", MAX_PATH_BYTES).is_none());
        assert!(valid(" ", MAX_PATH_BYTES).is_none());
    }

    #[test]
    fn previews_skip_tools_images_and_context_and_bound_unicode() {
        let request = json!({"messages": [
            {"role": "user", "content": "真正任务"},
            {"role": "assistant", "content": "not the task"},
            {"role": "user", "content": [
                {"type": "tool_result", "content": "private tool output"},
                {"type": "image", "source": {"data": "base64"}},
                {"type": "text", "text": "<environment_context><cwd>/app</cwd></environment_context>"}
            ]}
        ]});
        assert_eq!(
            RequestContext::from_request(&HeaderMap::new(), &request)
                .preview
                .as_deref(),
            Some("真正任务")
        );
        let long = "猫".repeat(200);
        let brief = preview(&long).unwrap();
        assert_eq!(brief.chars().count(), PREVIEW_CHARS + 1);
        assert!(brief.ends_with('…'));
        assert_eq!(preview("<codex_internal_context source=\"user_goal\">\nUser set the goal: \"完成任务\"\n</codex_internal_context>").as_deref(), Some("完成任务"));
    }
    #[test]
    fn claude_json_session_metadata_is_a_bounded_uuid_fallback() {
        let id = "5f4e6a7b-42c3-4c5e-8f9a-0123456789ab";
        let request = json!({"metadata": {"user_id": json!({
            "device_id": "same-device", "account_uuid": "same-account",
            "session_id": id.to_uppercase(),
        }).to_string()}});
        let original = request.clone();
        let context = RequestContext::from_request(&HeaderMap::new(), &request);
        assert_eq!(context.conversation_id.as_deref(), Some(id));
        assert_eq!(request, original);

        let mut headers = HeaderMap::new();
        headers.insert(
            "x-claude-code-session-id",
            "explicit-claude-session".parse().unwrap(),
        );
        assert_eq!(
            RequestContext::from_request(&headers, &request)
                .conversation_id
                .as_deref(),
            Some("explicit-claude-session")
        );
        headers.insert(
            "x-p2mcp-conversation-id",
            "explicit-p2mcp-session".parse().unwrap(),
        );
        assert_eq!(
            RequestContext::from_request(&headers, &request)
                .conversation_id
                .as_deref(),
            Some("explicit-p2mcp-session")
        );
        let mut request = request;
        request["client_metadata"] = json!({"thread_id": "explicit-thread"});
        assert_eq!(
            RequestContext::from_request(&HeaderMap::new(), &request)
                .conversation_id
                .as_deref(),
            Some("explicit-thread")
        );
    }

    #[test]
    fn claude_account_ids_and_malformed_metadata_are_not_conversations() {
        for value in [
            Value::Null,
            json!("account-only"),
            json!("5f4e6a7b-42c3-4c5e-8f9a-0123456789ab"),
            json!(json!({"account_uuid": "same-account", "device_id": "same-device"}).to_string()),
            json!(json!({"session_id": 42}).to_string()),
            json!(json!({"session_id": "not-a-uuid"}).to_string()),
            json!("[\"5f4e6a7b-42c3-4c5e-8f9a-0123456789ab\"]"),
            json!("{\"session_id\":"),
            json!({"session_id": "5f4e6a7b-42c3-4c5e-8f9a-0123456789ab"}),
            json!(
                json!({
                    "session_id": "5f4e6a7b-42c3-4c5e-8f9a-0123456789ab",
                    "padding": "x".repeat(MAX_CLAUDE_METADATA_BYTES),
                })
                .to_string()
            ),
        ] {
            let request = json!({"metadata": {"user_id": value}});
            assert!(
                RequestContext::from_request(&HeaderMap::new(), &request)
                    .conversation_id
                    .is_none(),
                "{request}"
            );
        }
    }
}
