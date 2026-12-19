//! The streamed wire format of the OpenAI Responses API, which Codex speaks.

use serde_json::{Value, json};

use crate::stub::{FINISHED, Reply};

/// `reply` as the events of one streamed response. `number` makes the response's id unique.
pub fn stream(reply: &Reply, number: usize, _request: &Value) -> Vec<Value> {
    let id = format!("resp_{number}");
    let mut items: Vec<Value> = reply
        .iter()
        .map(|call| match &call.input {
            Value::String(text) => json!({
                "type": "custom_tool_call",
                "call_id": call.id,
                "name": call.tool,
                "input": text,
            }),
            input => {
                let mut item = json!({
                    "type": "function_call",
                    "call_id": call.id,
                    "name": call.tool,
                    "arguments": input.to_string(),
                });
                // Codex names a tool of an MCP server by its namespace and its own name.
                if let Some((namespace, name)) = call.tool.rsplit_once("::") {
                    item["namespace"] = json!(namespace);
                    item["name"] = json!(name);
                }
                item
            }
        })
        .collect();
    if items.is_empty() {
        items.push(json!({
            "type": "message",
            "role": "assistant",
            "id": format!("msg_{number}"),
            "content": [{ "type": "output_text", "text": FINISHED }],
        }));
    }
    let mut events = vec![json!({ "type": "response.created", "response": { "id": id } })];
    for (index, item) in items.iter().enumerate() {
        events.push(json!({
            "type": "response.output_item.done",
            "output_index": index,
            "item": item,
        }));
    }
    events.push(json!({
        "type": "response.completed",
        "response": {
            "id": id,
            "usage": {
                "input_tokens": 9,
                "input_tokens_details": null,
                "output_tokens": 9,
                "output_tokens_details": null,
                "total_tokens": 18,
            },
        },
    }));
    events
}

/// The text of the output that the request's input holds for the call `id`.
pub fn tool_output(request: &Value, id: &str) -> Option<String> {
    let output = request["input"].as_array()?.iter().find(|item| {
        item["call_id"] == id
            && item["type"]
                .as_str()
                .is_some_and(|kind| kind.ends_with("_output"))
    })?;
    Some(match &output["output"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let texts = parts.iter().filter_map(|part| part["text"].as_str());
            texts.collect::<Vec<_>>().join("\n")
        }
        other => other.to_string(),
    })
}

/// The session id that the last output of the request names, as in `session ID 7`.
pub fn session_id(request: &Value) -> Option<String> {
    let mut items = request["input"].as_array()?.iter();
    let last = items.rfind(|item| {
        let kind = item["type"].as_str();
        kind.is_some_and(|kind| kind.ends_with("_output"))
    })?;
    let text = tool_output(request, last["call_id"].as_str()?)?;
    let id = text.split_once("session ID ")?.1;
    let id = id.split(|c: char| !c.is_ascii_digit()).next()?;
    Some(id.to_owned())
}
