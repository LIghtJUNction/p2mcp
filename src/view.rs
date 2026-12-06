use std::{
    borrow::Cow,
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{bridge::Request, wire::Protocol};

pub(crate) const DEFAULT_INSPECTION_BYTES: usize = 16 * 1024;
const MAX_INSPECTION_BYTES: usize = 64 * 1024;

pub(crate) fn inspect(value: &Value, offset: usize, limit: usize) -> Result<Value> {
    ensure!(
        (1..=MAX_INSPECTION_BYTES).contains(&limit),
        "limit must be between 1 and {MAX_INSPECTION_BYTES} bytes"
    );
    let text = serde_json::to_string(value)?;
    ensure!(
        offset <= text.len(),
        "offset exceeds the selected JSON text"
    );
    ensure!(
        text.is_char_boundary(offset),
        "offset must be a UTF-8 character boundary"
    );
    let mut end = offset.saturating_add(limit).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    ensure!(
        end > offset || offset == text.len(),
        "limit is too small for the next UTF-8 character"
    );
    Ok(json!({
        "view": "partial",
        "cursor": null,
        "text": &text[offset..end],
        "offset": offset,
        "next_offset": (end < text.len()).then_some(end),
        "total_bytes": text.len(),
    }))
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    version: u8,
    scope: u64,
    history: Option<(usize, u64)>,
    fields: BTreeMap<String, u64>,
}

fn digest<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    hash.finish()
}

fn history_digest(protocol: Protocol, items: &[Value]) -> u64 {
    if protocol != Protocol::AnthropicMessages {
        return digest(items);
    }
    // Claude Code moves cache breakpoints between turns. They do not change
    // model-visible history. Only strip the content block's own hint: a tool
    // input or nested tool result may contain application data with this name.
    let normalized: Vec<Cow<'_, Value>> = items
        .iter()
        .map(|item| {
            let has_hint = item
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|content| {
                    content.iter().any(|block| {
                        block
                            .as_object()
                            .is_some_and(|block| block.contains_key("cache_control"))
                    })
                });
            if !has_hint {
                return Cow::Borrowed(item);
            }
            let mut normalized = item.clone();
            if let Some(content) = normalized.get_mut("content").and_then(Value::as_array_mut) {
                for block in content {
                    if let Some(block) = block.as_object_mut() {
                        block.remove("cache_control");
                    }
                }
            }
            Cow::Owned(normalized)
        })
        .collect();
    digest(normalized.as_slice())
}

pub(crate) fn receive(
    request: &Request,
    cursor: Option<&str>,
    include_tools: Option<bool>,
) -> Result<Value> {
    let mut viewed = serde_json::to_value(request)?;
    let body = viewed["request"]
        .as_object_mut()
        .context("harness request must be an object")?;
    let history_field = match request.session.protocol {
        Protocol::OpenaiResponses => "input",
        Protocol::OpenaiChat | Protocol::AnthropicMessages => "messages",
        Protocol::GeminiGenerateContent => "contents",
    };
    let scope = request
        .session
        .context
        .conversation_id
        .as_ref()
        .map(|conversation| {
            digest(&json!([
                request.session.protocol,
                request.session.model_id,
                conversation,
                request.session.context.cwd,
                request.session.context.workspace_roots,
            ]))
        });
    let history = body.get(history_field).and_then(Value::as_array);
    let mut next = Cursor {
        version: 3,
        scope: scope.unwrap_or_default(),
        history: history
            .map(|items| (items.len(), history_digest(request.session.protocol, items))),
        fields: ["tools", "system", "instructions", "systemInstruction"]
            .into_iter()
            .filter_map(|key| body.get(key).map(|value| (key.to_owned(), digest(value))))
            .collect(),
    };
    let previous = cursor
        .filter(|encoded| encoded.len() <= 4096)
        .and_then(|encoded| URL_SAFE_NO_PAD.decode(encoded).ok())
        .and_then(|decoded| serde_json::from_slice::<Cursor>(&decoded).ok())
        .filter(|previous| previous.version == 3);
    let mut offset = 0;
    let reset = if cursor.is_none() {
        None
    } else if scope.is_none() {
        Some("missing_conversation")
    } else if let Some(previous) = &previous {
        if Some(previous.scope) != scope {
            Some("conversation_changed")
        } else {
            match (previous.history, history) {
                (Some((count, hash)), Some(items))
                    if items.get(..count).is_some_and(|prefix| {
                        history_digest(request.session.protocol, prefix) == hash
                    }) =>
                {
                    offset = count;
                    None
                }
                (None, None) => None,
                _ => Some("history_changed"),
            }
        }
    } else {
        Some("invalid_cursor")
    };
    let delta = cursor.is_some() && reset.is_none();
    let mut omitted = Vec::new();
    if delta && let Some(items) = body.get_mut(history_field).and_then(Value::as_array_mut) {
        items.drain(..offset);
    }
    let tools_count = body.get("tools").map(|tools| match tools {
        Value::Array(tools) => json!(tools.len()),
        _ => Value::Null,
    });
    for key in ["tools", "system", "instructions", "systemInstruction"] {
        let explicit_omit = key == "tools" && include_tools == Some(false);
        let unchanged = delta
            && previous.as_ref().and_then(|known| known.fields.get(key)) == next.fields.get(key)
            && !(key == "tools" && include_tools == Some(true));
        if (explicit_omit || unchanged) && body.remove(key).is_some() {
            omitted.push(key);
        }
        if explicit_omit {
            next.fields.remove(key);
        }
    }
    if include_tools == Some(false) || omitted.contains(&"tools") {
        viewed["tools_count"] = tools_count.unwrap_or(json!(0));
    }
    let mut result = json!({
        "requests": [viewed],
        "view": if delta { "delta" } else { "full" },
        "history_offset": offset,
        "omitted_fields": omitted,
        "cursor": scope.map(|_| serde_json::to_vec(&next).map(|bytes| URL_SAFE_NO_PAD.encode(bytes))).transpose()?,
    });
    if let Some(reason) = reset {
        result["reset_reason"] = json!(reason);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspection_pages_preserve_json_and_utf8_boundaries() {
        let value = json!("中文😀\\\"\n");
        let expected = serde_json::to_string(&value).unwrap();
        let mut joined = String::new();
        let mut offset = 0;
        loop {
            let page = inspect(&value, offset, 4).unwrap();
            let text = page["text"].as_str().unwrap();
            assert!(text.len() <= 4);
            assert_eq!(page["view"], "partial");
            assert!(page["cursor"].is_null());
            assert_eq!(page["offset"], offset);
            assert_eq!(page["total_bytes"], expected.len());
            joined.push_str(text);
            let Some(next) = page["next_offset"].as_u64() else {
                break;
            };
            assert!(next as usize > offset);
            offset = next as usize;
        }
        assert_eq!(joined, expected);
        assert_eq!(serde_json::from_str::<Value>(&joined).unwrap(), value);
        assert!(inspect(&value, 2, 4).is_err());
        assert!(inspect(&value, 1, 1).is_err());
        assert!(inspect(&value, expected.len() + 1, 4).is_err());
        let end = inspect(&value, expected.len(), 4).unwrap();
        assert_eq!(end["text"], "");
        assert!(end["next_offset"].is_null());
    }

    #[test]
    fn inspection_enforces_default_and_maximum_page_sizes() {
        let value = json!("x".repeat(2 * MAX_INSPECTION_BYTES));
        for limit in [DEFAULT_INSPECTION_BYTES, MAX_INSPECTION_BYTES] {
            let page = inspect(&value, 0, limit).unwrap();
            assert_eq!(page["text"].as_str().unwrap().len(), limit);
            assert_eq!(page["next_offset"], limit);
        }
        assert!(inspect(&value, 0, 0).is_err());
        assert!(inspect(&value, 0, MAX_INSPECTION_BYTES + 1).is_err());
        assert!(inspect(&value, usize::MAX, 4).is_err());
    }

    #[test]
    fn anthropic_cache_breakpoints_do_not_change_history() {
        let plain = vec![json!({"role": "user", "content": [
            {"type": "text", "text": "retain this text"},
            {"type": "text", "text": "and this text"},
        ]})];
        let mut cached = plain.clone();
        cached[0]["content"][0]["cache_control"] = json!({"type": "ephemeral"});
        let original = cached.clone();
        let hash = history_digest(Protocol::AnthropicMessages, &cached);
        assert_eq!(hash, digest(plain.as_slice()));
        assert_eq!(
            cached, original,
            "fingerprinting must not mutate the request"
        );
        cached[0]["content"][0]
            .as_object_mut()
            .unwrap()
            .remove("cache_control");
        cached[0]["content"][1]["cache_control"] = json!({"type": "ephemeral", "ttl": "1h"});
        assert_eq!(history_digest(Protocol::AnthropicMessages, &cached), hash);

        for protocol in [
            Protocol::OpenaiResponses,
            Protocol::OpenaiChat,
            Protocol::GeminiGenerateContent,
        ] {
            assert_ne!(
                history_digest(protocol, &cached),
                history_digest(protocol, &plain)
            );
        }
    }

    #[test]
    fn anthropic_fingerprint_keeps_content_and_nested_application_fields() {
        let history = vec![
            json!({"role": "assistant", "content": [{
                "type": "tool_use", "id": "toolu_1", "name": "Bash",
                "input": {"command": "printf result", "cache_control": {"application": 1}},
                "cache_control": {"type": "ephemeral"},
            }]}),
            json!({"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "toolu_1", "is_error": false,
                "content": [{"type": "text", "text": "result", "cache_control": "nested data"}],
            }]}),
        ];
        let hash = history_digest(Protocol::AnthropicMessages, &history);
        for (index, path, value) in [
            (
                0,
                "/content/0/input/cache_control",
                json!({"application": 2}),
            ),
            (0, "/content/0/id", json!("toolu_other")),
            (
                1,
                "/content/0/content/0/cache_control",
                json!("changed nested data"),
            ),
            (1, "/content/0/content/0/text", json!("changed result")),
            (1, "/content/0/is_error", json!(true)),
            (1, "/role", json!("assistant")),
        ] {
            let mut changed = history.clone();
            *changed[index].pointer_mut(path).unwrap() = value;
            assert_ne!(
                history_digest(Protocol::AnthropicMessages, &changed),
                hash,
                "{path}"
            );
        }
        let mut changed = history.clone();
        changed[0]["cache_control"] = json!({"message_level": "not a content block"});
        assert_ne!(history_digest(Protocol::AnthropicMessages, &changed), hash);
    }
}
