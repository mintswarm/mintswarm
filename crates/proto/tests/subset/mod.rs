//! A validator for the keyword subset `mintswarm_proto::schema` writes, shared by the schema
//! tests: `type` (one name, or a list with `"null"`), `enum`, `properties`,
//! `additionalProperties`, `required`, `items`, `minimum`, `maximum` and `pattern`, of which only
//! `schema::SINGLE_LINE` is known; any other pattern or type is a problem.

use mintswarm_proto::schema::SINGLE_LINE;
use serde_json::Value;

/// Whether `value` is of the JSON Schema type `name`, within `schema`'s bounds for integers.
fn is_type(value: &Value, name: &str, schema: &Value) -> Option<bool> {
    Some(match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "integer" => value.as_u64().is_some_and(|n| {
            schema["minimum"].as_u64().is_none_or(|min| n >= min)
                && schema["maximum"].as_u64().is_none_or(|max| n <= max)
        }),
        _ => return None,
    })
}

/// Collects into `problems` where `value` breaks `schema`, read through the keyword subset.
fn validate(value: &Value, schema: &Value, at: &str, problems: &mut Vec<String>) {
    let names: Vec<&str> = match &schema["type"] {
        Value::String(name) => vec![name.as_str()],
        Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
        other => {
            problems.push(format!("{at}: unknown type {other}"));
            return;
        }
    };
    let mut fits = false;
    for name in &names {
        match is_type(value, name, schema) {
            Some(true) => fits = true,
            Some(false) => {}
            None => {
                problems.push(format!("{at}: unknown type {name}"));
                return;
            }
        }
    }
    if !fits {
        problems.push(format!("{at}: {value} is not {}", schema["type"]));
        return;
    }
    if let Some(names) = schema.get("enum").and_then(Value::as_array)
        && !names.contains(value)
    {
        problems.push(format!("{at}: {value} is not in the enum"));
    }
    if let Some(pattern) = schema.get("pattern") {
        if pattern != SINGLE_LINE {
            problems.push(format!("{at}: unknown pattern {pattern}"));
        } else if value
            .as_str()
            .is_some_and(|text| text.contains(['\r', '\n']))
        {
            problems.push(format!("{at}: holds a line break"));
        }
    }
    if let Some(object) = value.as_object() {
        let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
        for (key, field) in object {
            match schema["properties"].get(key) {
                Some(property) => validate(field, property, &format!("{at}.{key}"), problems),
                None if closed => problems.push(format!("{at}: unknown key {key}")),
                None => {}
            }
        }
        for name in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !object.contains_key(name) {
                problems.push(format!("{at}: missing key {name}"));
            }
        }
    }
    if let Some(items) = value.as_array() {
        for (index, item) in items.iter().enumerate() {
            validate(item, &schema["items"], &format!("{at}[{index}]"), problems);
        }
    }
}

/// The problems `value` has against `schema`.
pub fn problems(value: &Value, schema: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    validate(value, schema, "$", &mut problems);
    problems
}
