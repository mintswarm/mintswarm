//! The streamed wire format of the Anthropic Messages API, which Claude Code speaks.

use serde_json::{Value, json};

use crate::stub::{FINISHED, Reply};

/// `reply` as the events of one streamed message. `number` makes the message's id unique.
pub fn stream(reply: &Reply, number: usize, request: &Value) -> Vec<Value> {
    let stop = if reply.is_empty() {
        "end_turn"
    } else {
        "tool_use"
    };
    let mut events = vec![json!({
        "type": "message_start",
        "message": {
            "id": format!("msg_{number}"),
            "type": "message",
            "role": "assistant",
            "model": request["model"],
            "content": [],
            "stop_reason": null,
            "stop_sequence": null,
            "usage": { "input_tokens": 9, "output_tokens": 1 },
        },
    })];
    let mut block = |start: Value, delta: Value| {
        let index = events.len() / 3;
        events.push(json!({"type": "content_block_start", "index": index, "content_block": start}));
        events.push(json!({ "type": "content_block_delta", "index": index, "delta": delta }));
        events.push(json!({ "type": "content_block_stop", "index": index }));
    };
    if reply.is_empty() {
        block(
            json!({ "type": "text", "text": "" }),
            json!({ "type": "text_delta", "text": FINISHED }),
        );
    }
    for call in reply {
        block(
            json!({ "type": "tool_use", "id": call.id, "name": call.tool, "input": {} }),
            json!({ "type": "input_json_delta", "partial_json": call.input.to_string() }),
        );
    }
    events.push(json!({
        "type": "message_delta",
        "delta": { "stop_reason": stop, "stop_sequence": null },
        "usage": { "output_tokens": 9 },
    }));
    events.push(json!({ "type": "message_stop" }));
    events
}

/// The text of the result that the request's messages hold for the call `id`.
pub fn tool_result(request: &Value, id: &str) -> Option<String> {
    let messages = request["messages"].as_array()?;
    let blocks = messages.iter().filter_map(|m| m["content"].as_array());
    let result = blocks
        .flatten()
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)?;
    Some(match &result["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let texts = parts.iter().filter_map(|part| part["text"].as_str());
            texts.collect::<Vec<_>>().join("\n")
        }
        other => other.to_string(),
    })
}

/// The id that the last tool result of the request names, as in `with ID: b1` or `job b1`.
pub fn named_id(request: &Value) -> Option<String> {
    let messages = request["messages"].as_array()?;
    let blocks = messages.iter().filter_map(|m| m["content"].as_array());
    let last = blocks
        .flatten()
        .rfind(|block| block["type"] == "tool_result")?;
    let text = tool_result(request, last["tool_use_id"].as_str()?)?;
    let (_, after) = text
        .split_once("ID: ")
        .or_else(|| text.split_once("job "))?;
    let id = after.split(|c: char| !c.is_ascii_alphanumeric() && c != '-');
    id.into_iter().next().map(str::to_owned)
}
