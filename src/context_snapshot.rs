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

/// The session the status line last named, and the agent program above it (#2215).
pub struct SessionSeen {
    pub session: String,
    /// The nearest agent program the hook runs under: a `claude` an agent started itself
    /// names itself here, not the agent's.
    pub program: u32,
    /// Where the program says it keeps this session (`transcript_path`); `None`: it did not.
    pub transcript: Option<PathBuf>,
    pub read_at: DateTime<Utc>,
}

/// How often an unchanged session is written again, so that it stays fresh.
const SESSION_AGAIN: chrono::Duration = chrono::Duration::minutes(1);

pub(crate) fn session_file(data_dir: &Path, agent: &str) -> PathBuf {
    context_file(data_dir, agent).with_extension("session")
}

pub fn read_session(data_dir: &Path, agent: &str) -> Option<SessionSeen> {
    let text = std::fs::read_to_string(session_file(data_dir, agent)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some(SessionSeen {
        session: v["session"].as_str()?.to_string(),
        program: v["program"].as_u64()?.try_into().ok()?,
        transcript: v["transcript"].as_str().map(PathBuf::from),
        read_at: serde_json::from_value(v["read_at"].clone()).ok()?,
    })
}

/// Which session the status line names, written with no tokens too: after `/clear` the
/// context snapshot holds the old one until the first answer. Best effort, whole or not at
/// all. `program` is asked only when something is written: it reads the process table.
pub fn store_session(
    data_dir: &Path,
    agent: &str,
    input: &Value,
    program: impl FnOnce() -> Option<u32>,
) {
    let Some(session) = input["session_id"].as_str() else {
        return;
    };
    let now = Utc::now();
    // Read as written: one with no program waits its minute too, and does not read the
    // process table at every status line.
    let had = std::fs::read_to_string(session_file(data_dir, agent))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let transcript = input["transcript_path"].as_str();
    if had.is_some_and(|v| {
        v["session"] == session
            // One an older build wrote gets the path at once.
            && v["transcript"].as_str() == transcript
            && serde_json::from_value::<DateTime<Utc>>(v["read_at"].clone())
                .is_ok_and(|at| now - at < SESSION_AGAIN)
    }) {
        return;
    }
    let file = session_file(data_dir, agent);
    let Some(dir) = file.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let mut body = json!({ "read_at": now, "session": session });
    // Nobody to name: an older word must not stand for this session.
    if let Some(program) = program() {
        body["program"] = program.into();
    }
    if let Some(path) = transcript {
        body["transcript"] = path.into();
    }
    let tmp = file.with_extension("session-tmp");
    if std::fs::write(&tmp, body.to_string()).is_ok() {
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

#[cfg(test)]
mod session_tests {
    use super::*;

    #[test]
    fn a_session_is_named_before_any_answer_so_a_clear_leaves_the_old_one_behind() {
        let d = tempfile::tempdir().unwrap();
        let answered = json!({ "session_id": "A",
            "context_window": { "current_usage": { "input_tokens": 5 } } });
        store_context(d.path(), "agent:h/s/a", &answered);
        store_session(d.path(), "agent:h/s/a", &answered, || Some(7));
        // `/clear`: another session, and no tokens yet.
        let cleared = json!({ "session_id": "B" });
        store_context(d.path(), "agent:h/s/a", &cleared);
        store_session(d.path(), "agent:h/s/a", &cleared, || Some(7));
        let seen = read_session(d.path(), "agent:h/s/a").unwrap();
        assert_eq!((seen.session.as_str(), seen.program), ("B", 7));
        // Unchanged and fresh: nothing is written and no table is read.
        store_session(d.path(), "agent:h/s/a", &cleared, || unreachable!());
        // A writer that cannot name its program leaves nothing to believe.
        store_session(d.path(), "agent:h/s/a", &answered, || None);
        assert!(read_session(d.path(), "agent:h/s/a").is_none());
        store_session(d.path(), "agent:h/s/a", &answered, || unreachable!());
    }

    #[test]
    fn the_transcript_path_is_kept_and_an_older_file_gets_it_at_once() {
        let d = tempfile::tempdir().unwrap();
        let old = json!({ "session_id": "A" });
        store_session(d.path(), "agent:h/s/a", &old, || Some(7));
        assert_eq!(
            read_session(d.path(), "agent:h/s/a").unwrap().transcript,
            None
        );
        // Within the minute: written for the path alone.
        let new = json!({ "session_id": "A", "transcript_path": "/p/A.jsonl" });
        store_session(d.path(), "agent:h/s/a", &new, || Some(7));
        let seen = read_session(d.path(), "agent:h/s/a").unwrap();
        assert_eq!(seen.transcript, Some("/p/A.jsonl".into()));
        store_session(d.path(), "agent:h/s/a", &new, || unreachable!());
    }
}
