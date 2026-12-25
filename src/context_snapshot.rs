//! One claude session's context size, as its status line last said it: a file per agent in the
//! instance's data dir, written by `hook statusline` and read by the host and the other hooks.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::state::SNAPSHOT_FRESH;

/// One claude session's context size, dropped by `hook statusline` for the host to read.
/// Keyed by agent id: a rotation keeps the name, so the fresh session's smaller snapshot
/// replaces the old one in place.
pub struct ContextSnapshot {
    pub session: String,
    pub tokens: u64,
    /// The program's own `used_percentage`, absent from a snapshot an older hook wrote.
    pub used_pct: Option<f64>,
    pub read_at: DateTime<Utc>,
}

/// Agent ids hold `:` and `/`; the snapshot file name may not.
fn safe_name(agent: &str) -> String {
    agent
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(crate) fn context_file(data_dir: &Path, agent: &str) -> PathBuf {
    data_dir
        .join("claude-context")
        .join(format!("{}.json", safe_name(agent)))
}

/// The context window's live size in a statusline input: the last request's input
/// (`current_usage`: uncached, cache-written and cache-read input tokens). `used_percentage` is
/// not a share of `context_window_size` (18 with a 1M window at 70k tokens, Claude Code 2.1.346,
/// #458), and `total_input_tokens` is the session's cumulative input; neither is read. Before
/// the first response `current_usage` is null, which is "no data", as is a zero.
pub fn context_tokens(input: &Value) -> Option<u64> {
    let u = input["context_window"]["current_usage"].as_object()?;
    let tokens: u64 = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ]
    .iter()
    .filter_map(|k| u.get(*k).and_then(Value::as_u64))
    .sum();
    (tokens > 0).then_some(tokens)
}

/// Drop the hooked session's context snapshot for the host, whole or not at all. Best effort:
/// a statusline never fails over the fleet.
pub fn store_context(data_dir: &Path, agent: &str, input: &Value) {
    let (Some(session), Some(tokens)) = (input["session_id"].as_str(), context_tokens(input))
    else {
        return;
    };
    let file = context_file(data_dir, agent);
    let Some(dir) = file.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let mut body = json!({ "read_at": Utc::now(), "session": session, "context_tokens": tokens });
    if let Some(pct) = input["context_window"]["used_percentage"].as_f64() {
        body["used_percentage"] = pct.into();
    }
    let body = body.to_string();
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

/// The session's latest snapshot, if the hook ever wrote one.
pub fn read_context(data_dir: &Path, agent: &str) -> Option<ContextSnapshot> {
    let text = std::fs::read_to_string(context_file(data_dir, agent)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some(ContextSnapshot {
        session: v["session"].as_str()?.to_string(),
        tokens: v["context_tokens"].as_u64()?,
        used_pct: v["used_percentage"].as_f64(),
        read_at: serde_json::from_value(v["read_at"].clone()).ok()?,
    })
}

/// The session's snapshot if the hook wrote it in the last `SNAPSHOT_FRESH`.
pub fn fresh_context(data_dir: &Path, agent: &str, now: DateTime<Utc>) -> Option<ContextSnapshot> {
    read_context(data_dir, agent).filter(|c| now - c.read_at <= SNAPSHOT_FRESH)
}
