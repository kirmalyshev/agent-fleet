//! Every shape `State` can hold is written and read back (#2923): `rename`, `Client::state` and
//! the saved state all go through its JSON. The values are made from the state's own schema, so a
//! new field, record or variant is in without a line here: a flattened part that shares a key
//! with what holds it reads back as another state, or not at all.

use serde_json::{Map, Value, json};

use crate::state::State;

/// A value of `node` with every property in it, taking the `n`th of each choice.
fn value(node: &Value, root: &Value, n: usize, depth: usize) -> Value {
    assert!(depth < 40, "a schema that goes on for ever");
    let of = |node: &Value| value(node, root, n, depth + 1);
    if let Some(v) = node.get("const") {
        return v.clone();
    }
    if let Some(e) = node["enum"].as_array() {
        return e[n % e.len()].clone();
    }
    let mut out = Map::new();
    let mut other = None;
    let mut add = |v: Value| match v {
        Value::Object(o) => out.extend(o),
        v => other = Some(v),
    };
    // Beside its own properties where an internally tagged variant wraps a named type.
    if let Some(to) = node["$ref"].as_str() {
        add(of(root.pointer(to.trim_start_matches('#')).unwrap()));
    }
    for choice in ["oneOf", "anyOf"] {
        if let Some(c) = node[choice].as_array() {
            let c: Vec<_> = c.iter().filter(|c| c["type"] != "null").collect();
            add(of(c[n % c.len()]));
        }
    }
    for part in node["allOf"].as_array().into_iter().flatten() {
        add(of(part));
    }
    let kind = match &node["type"] {
        Value::Array(a) => a.iter().find(|t| *t != "null").and_then(Value::as_str),
        t => t.as_str(),
    };
    match kind {
        Some("object") => {
            for (name, p) in node["properties"].as_object().into_iter().flatten() {
                add(json!({ name: of(p) }));
            }
            if node["additionalProperties"].is_object() {
                // A key that is also a date, for a map by day.
                add(json!({ "2026-01-01": of(&node["additionalProperties"]) }));
            }
        }
        Some("array") => {
            return match node["prefixItems"].as_array() {
                Some(items) => items.iter().map(of).collect(),
                None => json!([of(&node["items"])]),
            };
        }
        Some("string") if node["format"] == "date-time" => return json!("2026-01-01T00:00:00Z"),
        Some("string") => return json!("x"),
        Some("integer" | "number") => return json!(1),
        Some("boolean") => return json!(true),
        Some("null") => return Value::Null,
        _ => {}
    }
    match other {
        Some(v) if out.is_empty() => v,
        _ => Value::Object(out),
    }
}

#[test]
fn every_shape_of_the_state_reads_back() {
    let schema = serde_json::to_value(schemars::schema_for!(State)).unwrap();
    // More than the longest list of choices.
    for n in 0..64 {
        let made = value(&schema, &schema, n, 0);
        let state: State = serde_json::from_value(made)
            .unwrap_or_else(|e| panic!("choice {n}: the schema's value is not read: {e}"));
        let text = serde_json::to_string(&state).unwrap();
        let back: State = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("choice {n}: not read back: {e}"));
        assert_eq!(back, state, "choice {n}");
    }
}
