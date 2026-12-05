use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use anyhow::{Context, Result};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{bridge::Request, wire::Protocol};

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
        history: history.map(|items| (items.len(), digest(items.as_slice()))),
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
                    if items
                        .get(..count)
                        .is_some_and(|prefix| digest(prefix) == hash) =>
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
