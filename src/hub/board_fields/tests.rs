use std::collections::{BTreeMap, BTreeSet};

use super::*;

const LIST: &str = include_str!("../../../web/test/boardFields.txt");

type Keys = BTreeSet<String>;

/// `web/test/boardFields.txt`: the keys that go out, by entry.
fn listed() -> BTreeMap<&'static str, Keys> {
    let lines = LIST
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    lines
        .map(|line| {
            let (entry, keys) = line.split_once(": ").expect("<entry>: <keys>");
            (entry, keys.split(' ').map(String::from).collect())
        })
        .collect()
}

/// Every key the type can write, an absent one too: the keys of its schema.
fn can_write(schema: &Value) -> Keys {
    let one_of = schema["oneOf"].as_array().into_iter().flatten();
    std::iter::once(schema)
        .chain(one_of)
        .filter_map(|s| s["properties"].as_object())
        .flat_map(|p| p.keys().cloned())
        .collect()
}

#[test]
fn what_goes_out_of_each_board_entry_is_listed() {
    let schema = schemars::schema_for!(crate::state::State).to_value();
    let of = |name: &str| &schema["$defs"][name];
    let entries: [(&str, &Value, &[&str]); 7] = [
        ("state", &schema, STATE),
        ("task", of("Task"), TASK),
        ("phase", of("TaskPhase"), PHASE),
        ("agent", of("Agent"), AGENT),
        ("host", of("Host"), HOST),
        ("blocker", of("Blocker"), BLOCKER),
        ("ask", of("Ask"), ASK),
    ];
    let list = listed();
    assert_eq!(list.len(), entries.len(), "an entry with no type here");
    for (entry, schema, out) in entries {
        let all = can_write(schema);
        for key in out {
            assert!(all.contains(*key), "{entry} has no `{key}` to leave out");
        }
        let sent: Keys = all
            .into_iter()
            .filter(|k| !out.contains(&k.as_str()))
            .collect();
        let new: Vec<_> = sent.difference(&list[entry]).collect();
        let gone: Vec<_> = list[entry].difference(&sent).collect();
        assert!(
            new.is_empty() && gone.is_empty(),
            "`/board` is what a phone waits for. New on its `{entry}`: {new:?}: name the reader or \
             leave the field out. With a reader in web/src, add the key to \
             web/test/boardFields.txt; with none, to the list in src/hub/board_fields.rs. Listed \
             and not sent any more: {gone:?}: take it off web/test/boardFields.txt"
        );
    }
}

/// An object with every key of `keys`.
fn with(keys: &[&str]) -> Value {
    let all = keys.iter().map(|k| (k.to_string(), Value::from("x")));
    Value::Object(all.collect())
}

#[test]
fn only_what_is_unread_is_left_out() {
    let mut task = with(TASK);
    task["title"] = "t".into();
    task["phase"] = with(PHASE);
    task["phase"]["kind"] = "finished".into();
    let mut state = with(STATE);
    state["tasks"] = serde_json::json!({ "task:p/1": task });
    state["agents"] = serde_json::json!({ "a": with(AGENT) });
    state["hosts"] = serde_json::json!({ "h": with(HOST) });
    state["blockers"] = serde_json::json!({ "b": with(BLOCKER) });
    state["asks"] = serde_json::json!({ "q": with(ASK) });
    leave_out(&mut state);
    assert_eq!(
        state,
        serde_json::json!({
            "tasks": { "task:p/1": { "title": "t", "phase": { "kind": "finished" } } },
            "agents": { "a": {} }, "hosts": { "h": {} }, "blockers": { "b": {} }, "asks": { "q": {} },
        })
    );
}

/// Holds `board`, a whole `/board`, against the list, and prints how many keys and bytes of each
/// entry went out (`-- --nocapture`): a count to read, no limit.
pub(in crate::hub) fn all_listed(board: &Value) {
    let state = &board["state"];
    let each = |name: &str| state[name].as_object().into_iter().flat_map(Map::values);
    let cards = board["inbox"].as_array().into_iter().flatten();
    let sent: [(&str, Vec<&Value>); 7] = [
        ("state", vec![state]),
        ("task", each("tasks").collect()),
        ("phase", each("tasks").map(|t| &t["phase"]).collect()),
        ("agent", each("agents").collect()),
        ("host", each("hosts").collect()),
        ("blocker", each("blockers").collect()),
        (
            "ask",
            each("asks").chain(cards.map(|c| &c["ask"])).collect(),
        ),
    ];
    let list = listed();
    for (entry, values) in sent {
        assert!(!values.is_empty(), "the board has no {entry}");
        let keys: Keys = values
            .iter()
            .flat_map(|v| v.as_object().unwrap().keys().cloned())
            .collect();
        let bytes: usize = values.iter().map(|v| v.to_string().len()).sum();
        println!("{entry}: {} keys, {bytes} bytes", keys.len());
        let off: Vec<_> = keys.difference(&list[entry]).collect();
        assert!(off.is_empty(), "{entry} sent {off:?}, not on the list");
    }
}
