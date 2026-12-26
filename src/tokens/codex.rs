//! Codex's rollout files (#1721). Each `token_count` record holds the session's total so far, so
//! an answer is what the total grew by: a record written twice adds nothing.
//!
//! A fork starts with its parent's records copied in, all stamped at the fork, and its totals go
//! on from theirs. They only set the total to count from. A child agent's file counts its own.

use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::{Ledger, Transcript, label};

/// A record a fork holds from this long after it was made is its parent's, copied: the first
/// answer of its own takes longer.
const COPIED_MS: i64 = 2_000;

/// What the lines read before say about the next one.
#[derive(Default)]
pub(super) struct Rollout {
    /// When the session was made; `None` until its `session_meta` is read.
    started: Option<i64>,
    forked: bool,
    model: Option<String>,
    effort: Option<String>,
    total: Counts,
    /// The service tier its thread says; a rollout that says none is billed as the default.
    tier: Option<String>,
    /// Its tier is not known: a part of it was read by a binary that kept none. What is
    /// counted until a settings record is read has no `billing`.
    blind: bool,
}

/// The totals of a record. Input holds what was read from the cache and written to it.
#[derive(Default, Clone, Copy, PartialEq)]
struct Counts {
    input: i64,
    cached: i64,
    written: i64,
    output: i64,
}

impl Counts {
    fn of(usage: &Value) -> Option<Self> {
        let n = |k: &str| usage[k].as_i64();
        Some(Self {
            input: n("input_tokens")?,
            cached: n("cached_input_tokens").unwrap_or(0),
            written: n("cache_write_input_tokens").unwrap_or(0),
            output: n("output_tokens")?,
        })
    }

    /// What was added since `before`; `None` when the total did not only grow.
    fn since(self, before: Self) -> Option<Self> {
        let grew = |a: i64, b: i64| (a >= b).then(|| a - b);
        Some(Self {
            input: grew(self.input, before.input)?,
            cached: grew(self.cached, before.cached)?,
            written: (self.written - before.written).max(0),
            output: grew(self.output, before.output)?,
        })
    }
}

/// The rollout files under `dir`, at any depth: `rollout-<time>-<session id>.jsonl`.
pub(super) fn rollouts_under(dir: &Path, out: &mut Vec<Transcript>) {
    let mut dirs: Vec<PathBuf> = vec![dir.into()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(path);
                continue;
            }
            let name = e.file_name();
            let session = name
                .to_str()
                .and_then(|n| n.strip_prefix("rollout-")?.strip_suffix(".jsonl"))
                .and_then(|n| n.get(n.len().checked_sub(36)?..));
            if let Some(session) = session {
                out.push(Transcript {
                    session: session.into(),
                    folder: String::new(),
                    path,
                    rollout: true,
                });
            }
        }
    }
}

impl Ledger {
    /// Where the file at `path` stands; a file read from its start has no past.
    pub(super) fn rollout_state(&self, path: &Path, at: u64) -> Result<Rollout> {
        if at == 0 {
            return Ok(Rollout::default());
        }
        let q = "SELECT started, forked, model, effort, input, cached, written, output
                 FROM rollouts WHERE path = ?1";
        let row = |r: &rusqlite::Row| {
            Ok(Rollout {
                started: r.get(0)?,
                forked: r.get(1)?,
                model: r.get(2)?,
                effort: r.get(3)?,
                tier: None,
                blind: false,
                total: Counts {
                    input: r.get(4)?,
                    cached: r.get(5)?,
                    written: r.get(6)?,
                    output: r.get(7)?,
                },
            })
        };
        let found = self.db.query_row(q, [path.to_string_lossy()], row);
        let mut rollout = found.optional()?.unwrap_or_default();
        // The tier stands only for the offset it was saved with: an older binary reads on
        // without keeping it.
        let q = "SELECT tier FROM rollout_tiers WHERE path = ?1 AND upto = ?2";
        let known: Option<Option<String>> = self
            .db
            .query_row(q, params![path.to_string_lossy(), at as i64], |r| r.get(0))
            .optional()?;
        rollout.blind = known.is_none();
        rollout.tier = known.flatten();
        Ok(rollout)
    }

    /// `upto`: the offset the file was read to.
    pub(super) fn save_rollout(&self, path: &Path, r: &Rollout, upto: u64) -> Result<()> {
        let path = path.to_string_lossy();
        if r.blind {
            let q = "DELETE FROM rollout_tiers WHERE path = ?1";
            self.db.execute(q, [&path])?;
        } else {
            let q = "INSERT OR REPLACE INTO rollout_tiers VALUES (?1, ?2, ?3)";
            self.db.execute(q, params![path, r.tier, upto as i64])?;
        }
        self.db.execute(
            "INSERT OR REPLACE INTO rollouts VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                path,
                r.started,
                r.forked,
                r.model,
                r.effort,
                r.total.input,
                r.total.cached,
                r.total.written,
                r.total.output
            ],
        )?;
        Ok(())
    }

    /// One line of a rollout file. Only its ids, times, names and numbers are kept.
    pub(super) fn rollout_line(
        &self,
        r: &mut Rollout,
        line: &[u8],
        session: &str,
        oldest: DateTime<Utc>,
    ) -> Result<()> {
        let has = |word: &[u8]| line.windows(word.len()).any(|w| w == word);
        let words: [&[u8]; 4] = [
            b"\"token_count\"",
            b"\"turn_context\"",
            b"\"session_meta\"",
            b"\"thread_settings\"",
        ];
        if !words.into_iter().any(has) {
            return Ok(());
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return Ok(());
        };
        let time = |v: &Value| DateTime::parse_from_rfc3339(v.as_str()?).ok();
        let payload = &v["payload"];
        match v["type"].as_str() {
            // The first is this session's; a fork holds its parent's after it.
            Some("session_meta") if r.started.is_none() => {
                let made = time(&payload["timestamp"]).or_else(|| time(&v["timestamp"]));
                r.started = made.map(|t| t.timestamp_millis());
                r.forked = payload["forked_from_id"].is_string();
                if let Some(cwd) = payload["cwd"].as_str() {
                    self.folder_of(session, &crate::transcripts::encode(cwd))?;
                }
            }
            Some("turn_context") => {
                r.model = label(&payload["model"]);
                r.effort = label(&payload["effort"]);
            }
            Some("event_msg") if payload["thread_settings"].is_object() => {
                r.tier = label(&payload["thread_settings"]["service_tier"]);
                r.blind = false;
            }
            Some("event_msg") if payload["type"] == "token_count" => {
                let info = &payload["info"];
                let (Some(total), Some(at)) = (
                    Counts::of(&info["total_token_usage"]),
                    time(&v["timestamp"]),
                ) else {
                    return Ok(());
                };
                let before = std::mem::replace(&mut r.total, total);
                let made = r.started.unwrap_or(0);
                if r.forked && at.timestamp_millis() - made < COPIED_MS {
                    return Ok(());
                }
                // A total that fell started again: the record's own numbers are what it added.
                let Some(new) = total
                    .since(before)
                    .or_else(|| Counts::of(&info["last_token_usage"]))
                else {
                    return Ok(());
                };
                if new == Counts::default() || at < oldest {
                    return Ok(());
                }
                // A count before any turn named its model.
                let model = r.model.as_deref().unwrap_or("unknown");
                let id = format!(
                    "codex:{session}:{}:{}:{}",
                    total.input, total.cached, total.output
                );
                self.db.execute(
                    "INSERT OR IGNORE INTO answers
                     (id, session, at, model, effort, input, cache_write, cache_read, output,
                      off, prompt, billed)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        id,
                        session,
                        at.timestamp_millis(),
                        model,
                        r.effort,
                        (new.input - new.cached - new.written).max(0),
                        new.written,
                        new.cached,
                        new.output,
                        r.tier.as_deref().and_then(super::billing::codex_off_list),
                        // The size of the request itself, where the record says it.
                        Counts::of(&info["last_token_usage"]).map_or(new.input, |c| c.input),
                        (!r.blind).then_some(1),
                    ],
                )?;
            }
            _ => {}
        }
        Ok(())
    }
}
