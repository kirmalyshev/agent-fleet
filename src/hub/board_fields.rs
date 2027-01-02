//! What `/board` leaves out of the state it sends (#2405): fields no page reads, which a phone on
//! a slow line waits for. `/state` and the events keep them all.
//!
//! What goes out is in `web/test/boardFields.txt`, held against the types by the tests here and
//! against the page's own types by `web/test/boardFields.test.ts`.

use serde_json::{Map, Value};

/// Keys of the state itself: in the board's projection they are empty, but for `signals`, which
/// `episodes` says better.
const STATE: &[&str] = &[
    "breakers",
    "carded_for",
    "compactions",
    "disk_sweeps",
    "early_queue_events",
    "early_spawn_results",
    "first_cwd",
    "gone_trees",
    "held_streak",
    "hogs",
    "idle_rung",
    "job_sessions",
    "killed",
    "lead_idled",
    "lead_load",
    "left_pane",
    "never_started",
    "proofs",
    "recent_tells",
    "refused_kills",
    "refused_panes",
    "renamed",
    "retiring",
    "review_trust",
    "rotations",
    "signals",
    "spawn_started",
    "spawned",
    "stalls",
    "standing_leads",
    "sweeps",
    "tools",
    "tree_claims",
    "turns",
    "untaken",
    "updates",
    "watches",
    "woken_for",
];
const TASK: &[&str] = &[
    "assigned_at",
    "before",
    "created_by",
    "expect",
    "freed",
    "handoffs",
    "let_go",
    "record",
];
const PHASE: &[&str] = &["assigned_at", "assignment", "by", "terminal"];
const AGENT: &[&str] = &["bg_job", "worked"];
const HOST: &[&str] = &[
    "claude_untrusted",
    "gives",
    "heavy_running",
    "scanned_at",
    "succeeds",
    "with_cleanup",
];
const BLOCKER: &[&str] = &["wake_at", "woken"];
const ASK: &[&str] = &["passes", "project", "reference", "reminder"];

fn drop_keys(of: &mut Map<String, Value>, keys: &[&str]) {
    for key in keys {
        of.remove(*key);
    }
}

/// Each entry of the map `name` of the state without `keys`.
fn drop_in_each(state: &mut Map<String, Value>, name: &str, keys: &[&str]) {
    let entries = state.get_mut(name).and_then(Value::as_object_mut);
    for entry in entries.into_iter().flat_map(Map::values_mut) {
        if let Some(entry) = entry.as_object_mut() {
            drop_keys(entry, keys);
        }
    }
}

/// The board's `state` without what no page reads.
pub(super) fn leave_out(state: &mut Value) {
    let Some(state) = state.as_object_mut() else {
        return;
    };
    drop_keys(state, STATE);
    drop_in_each(state, "tasks", TASK);
    drop_in_each(state, "agents", AGENT);
    drop_in_each(state, "hosts", HOST);
    drop_in_each(state, "blockers", BLOCKER);
    drop_in_each(state, "asks", ASK);
    let tasks = state.get_mut("tasks").and_then(Value::as_object_mut);
    for task in tasks.into_iter().flat_map(Map::values_mut) {
        if let Some(phase) = task["phase"].as_object_mut() {
            drop_keys(phase, PHASE);
        }
    }
}

/// An Inbox card's question without what no page reads: the same as its copy in `state.asks`.
pub(super) fn leave_out_of_ask(ask: &mut Value) {
    if let Some(ask) = ask.as_object_mut() {
        drop_keys(ask, ASK);
    }
}

#[cfg(test)]
pub(super) mod tests;
