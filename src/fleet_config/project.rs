//! What a project's fleet.toml sets for the work in it: `[slow]` and `[chores]`.

use std::collections::BTreeMap;

use chrono::NaiveTime;
use serde::Deserialize;

/// `[slow]` in fleet.toml.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SlowConfig {
    /// Multipliers of the expected duration at which the owner, its lead and the root are rung.
    pub k: [f64; 3],
    /// Minutes a task is expected to take when neither a flag nor the profile's history says.
    pub default_expect: u64,
    /// Minutes a blocker may hold a task that others wait behind before the root hears.
    pub chain_min: u64,
    /// Minutes an ask may stay open before the root hears.
    pub ask_min: u64,
    /// Minutes a stall only a person can clear may hold before the root's host asks (#567).
    pub escalate_min: u64,
    /// Local time (`HH:MM`) of the root's daily digest.
    pub digest_at: String,
}

impl Default for SlowConfig {
    fn default() -> Self {
        Self {
            k: [1.0, 1.5, 2.0],
            default_expect: 60,
            chain_min: 60,
            ask_min: 120,
            escalate_min: 15,
            digest_at: "08:00".into(),
        }
    }
}

impl SlowConfig {
    pub fn digest_time(&self) -> Option<NaiveTime> {
        NaiveTime::parse_from_str(&self.digest_at, "%H:%M").ok()
    }
}

/// `[chores]` in fleet.toml. Every part is off unless its table is present.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChoresConfig {
    pub nudge: Option<NudgeCfg>,
    pub queue: Option<QueueCfg>,
    pub sweep: Option<SweepCfg>,
    /// `[chores.watch.<name>]`: things on this host whose failure doctor should show.
    #[serde(default)]
    pub watch: BTreeMap<String, WatchCfg>,
}

/// `[chores.nudge]`: which agents get the nudges, and what else counts as an unsent prompt.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NudgeCfg {
    /// The programs nudged (`agent.kind`).
    #[serde(default = "default_kinds")]
    pub kinds: Vec<String>,
    /// A line near the bottom of the screen holding one of these means a message sits queued
    /// behind a busy turn, so Enter sends it. The program's own hint is always one.
    #[serde(default)]
    pub unsent_hints: Vec<String>,
}

fn default_kinds() -> Vec<String> {
    vec!["devin".into()]
}

/// `[chores.queue]`: issues waiting for a seat.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueCfg {
    /// One entry per line: `owner/repo#N [scope words]`. `#` starts a comment. A line that is
    /// not an issue reference is left alone. Absolute, or `~/…`.
    pub file: String,
    /// Short names for a repository: with `"dv-" = "owner/repo"`, the line `dv-12` is
    /// `owner/repo#12`. The longest matching prefix wins; the rest of the word must be digits.
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
    /// Optional admission limit: while this profile's `cap` is used up for the repository, the
    /// queue spawns nothing. It never picks the spawn's profile: the rules do, as for
    /// `spawn <ref>`, and `spawn` itself refuses a rule-selected profile at its own cap.
    #[serde(default)]
    pub profile: Option<String>,
    /// Only the host with this name drains the queue; absent, every host that has the file.
    #[serde(default)]
    pub on: Option<String>,
    /// Ignored since #486: the rules choose the host. Still read so an old fleet.toml loads.
    #[serde(default)]
    #[allow(dead_code)]
    pub spawn_host: Option<String>,
    /// The agent the spawns are written as (`spawn --as`), and so the new agent's lead:
    /// `agent:<host>/<session>/<name>`. The host has no agent identity of its own.
    #[serde(default, rename = "as")]
    pub write_as: Option<String>,
}

/// `[chores.sweep]`: a command run in the project checkout.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweepCfg {
    /// The program and its arguments, run without a shell, in the checkout.
    pub run: Vec<String>,
    #[serde(default = "default_every")]
    pub every_min: u64,
    /// Only the host with this name runs it; absent, every host that serves the checkout.
    #[serde(default)]
    pub on: Option<String>,
    /// Other checkouts of the same project (absolute, or `~/…`): the command runs in each of
    /// them after the owning one, so a merged worktree of a second repository is retired too.
    #[serde(default)]
    pub also: Vec<String>,
}

fn default_every() -> u64 {
    5
}

/// `[chores.watch.<name>]`: one thing a host reports as `watch.reported` when it changes. Set
/// exactly one of `log` and `unit`. Names are unique per host.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchCfg {
    /// A log file (absolute, or `~/…`): not ok while its last non-empty line holds `bad`.
    #[serde(default)]
    pub log: Option<String>,
    /// The text that marks a bad last line of `log`.
    #[serde(default)]
    pub bad: Option<String>,
    /// A systemd user unit: not ok while its ActiveState is `failed`.
    #[serde(default)]
    pub unit: Option<String>,
    /// Only the host with this name reports it; absent, every host that serves the checkout.
    #[serde(default)]
    pub on: Option<String>,
}

impl ChoresConfig {
    /// What fleet.toml may not say: an empty command, a zero interval.
    pub fn check(&self, profiles: &BTreeMap<String, super::Profile>) -> Result<(), String> {
        if let Some(s) = &self.sweep
            && (s.run.is_empty() || s.every_min == 0)
        {
            return Err("[chores.sweep] needs a `run` command and every_min >= 1".into());
        }
        for (name, w) in &self.watch {
            let log_ok = w.log.is_some()
                && w.unit.is_none()
                && w.bad.as_ref().is_some_and(|b| !b.is_empty());
            let unit_ok = w.unit.is_some() && w.log.is_none() && w.bad.is_none();
            if name.is_empty() || !(log_ok || unit_ok) {
                return Err(format!(
                    "[chores.watch.{name}] needs `log` with a non-empty `bad`, or `unit` alone"
                ));
            }
        }
        if let Some(pr) = self.queue.as_ref().and_then(|q| q.profile.as_ref()) {
            match profiles.get(pr) {
                None => return Err(format!("[chores.queue] profile {pr:?} is unknown")),
                Some(p) if p.cap.is_none() => {
                    return Err(format!(
                        "[chores.queue] profile {pr:?} has no `cap`: a queue limit needs a seat count"
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }
}
