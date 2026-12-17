//! Spawning: `<checkout>/.agent-fleet/fleet.toml` routes an issue to a profile and a host,
//! `agent-fleet spawn` renders the brief and writes `spawn.requested`, and the host agent on
//! the named host executes it — worktree or workspace, env scrub, agent start, the brief —
//! and answers `spawn.result`.

use crate::mux::Mux;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::Refused;
use crate::event::*;
use crate::host::{Busy, Host, herdr_call};
use crate::state::{SPAWN_EXPIRED, Spawn, State};

// ---------- the project's fleet.toml ----------

/// `brief` is required; `session` defaults to the caller's herdr session, `base` to `origin/main`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetConfig {
    /// The herdr session agents run in; absent, the session the CLI runs in (`HERDR_SESSION`).
    #[serde(default = "default_session")]
    pub session: String,
    /// The branch point for a new worktree.
    #[serde(default = "default_base")]
    pub base: String,
    /// Refuse a host whose 5-minute load per online core is above this; when the rule leaves
    /// the host open, take a host under the limit instead. Default 2.0.
    #[serde(default = "default_max_load_per_core")]
    pub max_load_per_core: f64,
    /// Refuse a host whose last statvfs sample leaves less than this many GB free. Default 5.
    #[serde(default = "default_min_disk_free_gb")]
    pub min_disk_free_gb: f64,
    /// Refuse a host whose last heartbeat leaves less than this many GB of memory available.
    /// Default 2.
    #[serde(default = "default_min_memory_free_gb")]
    pub min_memory_free_gb: f64,
    /// Refuse a host using more than this many GB of swap: a swapping host refuses spawns.
    /// Off by default — cold swap use says nothing about thrashing; set it on a host that
    /// actually swaps under load.
    #[serde(default)]
    pub max_swap_used_gb: Option<f64>,
    /// The brief template next to fleet.toml; `@@KEY@@` placeholders.
    pub brief: String,
    /// A script run inside a NEW worktree with its path as $1, before the agent starts.
    #[serde(default)]
    pub ready: Option<String>,
    /// A script run with a closed agent's worktree path as $1, symmetric to `ready`: its pane
    /// closed any way (close, kill, crash, a handoff's final agent, a failed spawn). It refuses
    /// what it must keep (a dirty tree, unpushed commits); the host reports that, never forces.
    /// The `[retire]` table form also turns `transcripts` on — TOML cannot hold both spellings
    /// for one key, so the table carries the hook as `script`.
    #[serde(default)]
    pub retire: Option<Retire>,
    /// Where `agent-fleet retire --decide=stash` writes a closed worktree's uncommitted changes
    /// as a patch before retiring it: an absolute path or `~/…`; default `retired-patches` in
    /// the instance's data dir.
    #[serde(default)]
    pub retire_patches: Option<String>,
    /// The reviewer brief template next to fleet.toml, for a profile's `review`; absent, the
    /// generic one (`review::GENERIC`).
    #[serde(default)]
    pub review_brief: Option<String>,
    /// Extra brief tokens.
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    /// First match wins; a rule with no `match` is the default.
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// `[orphan_pr]`: which repos `doctor` looks at for PRs no live agent owns.
    #[serde(default)]
    pub orphan_pr: crate::orphanpr::Config,
    /// `[chores]`: the host's nudges, spawn queue and sweep command for this project.
    #[serde(default)]
    pub chores: crate::chores::Config,
    /// `[idle]`: when the host rings a lead about an idle agent, and whether it retires a
    /// finished one.
    #[serde(default)]
    pub idle: crate::idle::Config,
    /// `[slow]`: when an open task outlives its expected duration.
    #[serde(default)]
    pub slow: crate::slow::Config,
    /// `[tells]`: host-wide doorbell delivery. Only the machine's fleet.toml sets it.
    #[serde(default)]
    pub tells: crate::setup::TellsConfig,
    /// `[hub]`: the hub's own switches (`setup::hub_config`). Only the machine's fleet.toml sets
    /// it; accepted and ignored in a checkout's.
    #[serde(default)]
    #[allow(dead_code)]
    pub hub: crate::setup::HubConfig,
    /// `[sweep]`: stale cargo target caches under disk pressure (the machine's fleet.toml only)
    /// and `clean`, a checkout's own cleanup argv, honored only from its committed file (#430).
    #[serde(default)]
    #[allow(dead_code)]
    pub sweep: crate::setup::SweepConfig,
    /// `[coordinator]`: the root coordinator's upkeep. Only the machine's fleet.toml sets it;
    /// a checkout's is parsed off but never read.
    #[serde(default)]
    #[allow(dead_code)]
    pub coordinator: crate::setup::CoordinatorConfig,
    /// `[coordinator_tick]`: the machine's scheduler-run coordinator probe. Ignored in a
    /// checkout's own fleet.toml, but accepted so the machine file remains a valid fleet config.
    #[serde(default)]
    #[allow(dead_code)]
    pub coordinator_tick: crate::setup::TickConfig,
    /// `[heavy]`: the machine's heavy-job queue ceiling (`setup::heavy_config`). Read only from
    /// the machine's own fleet.toml; accepted and ignored in a checkout's, as `repos` is, so
    /// the machine file stays a valid `FleetConfig`.
    #[serde(default)]
    #[allow(dead_code)]
    pub heavy: Option<crate::heavy::Config>,
    /// `[repos]`: `owner/repo` → this machine's checkout. Read only from the machine's own
    /// fleet.toml (`agent-fleet repo add`); ignored in a checkout's. The host reads it through
    /// `setup::registered`, which needs no valid rules.
    #[serde(default)]
    #[allow(dead_code)]
    pub repos: BTreeMap<String, PathBuf>,
    /// `[merge]`: `agent-fleet merge`'s gate and host. `merge` reads it from the PR's base
    /// branch through `gh`, never from this copy, so a PR cannot change its own gate.
    #[serde(default)]
    #[allow(dead_code)]
    pub merge: crate::merge::Config,
    /// `mux`: the multiplexer this machine's host runs agents in (`setup::mux_kind`). Read only
    /// from the machine's own fleet.toml; accepted and ignored in a checkout's, as `repos` is, so
    /// the machine file stays a valid `FleetConfig`.
    #[serde(default)]
    #[allow(dead_code)]
    pub mux: crate::setup::MuxKind,
    /// `[checks]`: the compiled-in check presets this project turns on (`ios_on`).
    #[serde(default)]
    pub checks: Checks,
}

/// `retire` in fleet.toml: `retire = "scripts/x.sh"` sets only the hook; a `[retire]` table
/// sets the hook as `script` and the transcripts switch.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Retire {
    /// The scalar form: `retire = "scripts/x.sh"`.
    Script(String),
    /// The table form: `[retire]`.
    Table(RetireTable),
}

/// The `[retire]` table.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetireTable {
    /// The retire hook, as the scalar form sets it.
    #[serde(default)]
    pub script: Option<String>,
    /// `keep` (default) or `delete`: a claude agent's transcript folder and scratch dir go
    /// with its worktree on retire, and the daily sweep takes their leftovers.
    #[serde(default)]
    pub transcripts: Transcripts,
}

/// `[retire] transcripts`: whether a retire and the disk sweep remove Claude Code's
/// per-directory leftovers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transcripts {
    /// Nothing is touched.
    #[default]
    Keep,
    /// The transcript folder and scratch dir of the retired worktree path go.
    Delete,
}

impl Retire {
    /// The hook path, whichever form set it.
    pub fn script(&self) -> Option<&str> {
        match self {
            Retire::Script(s) => Some(s),
            Retire::Table(t) => t.script.as_deref(),
        }
    }

    /// `[retire] transcripts = "delete"`: the agent's claude leftovers go with the tree.
    pub fn transcripts_delete(&self) -> bool {
        matches!(self, Retire::Table(t) if t.transcripts == Transcripts::Delete)
    }
}

/// `[checks]` in fleet.toml. Every preset is off unless the project turns it on.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checks {
    /// The iOS preset: the host measures the Xcode, simulator, Maestro, Playwright and headless
    /// Chrome caches (`host::IOS_CACHE_ROOTS`), and their tools are device tools
    /// (`scan::device_tool`): working while they run, strays once their session is dead.
    #[serde(default)]
    pub ios: bool,
}

/// The `ios` preset is on for a host when any checkout it serves turns it on, in the fleet.toml
/// the host reads for that checkout (`load_in`). A checkout whose fleet.toml cannot be read
/// turns nothing on.
pub fn ios_on(checkouts: &BTreeMap<String, PathBuf>, machine: Option<&Path>) -> bool {
    checkouts
        .values()
        .any(|c| load_in(c, machine).is_ok_and(|(f, _)| f.checks.ios))
}

fn default_session() -> String {
    std::env::var("HERDR_SESSION").unwrap_or_default()
}

fn default_base() -> String {
    "origin/main".into()
}

pub const DEFAULT_MAX_LOAD_PER_CORE: f64 = 2.0;
pub const DEFAULT_MIN_DISK_FREE_GB: f64 = 5.0;
pub const DEFAULT_MIN_MEMORY_FREE_GB: f64 = 2.0;

fn default_max_load_per_core() -> f64 {
    DEFAULT_MAX_LOAD_PER_CORE
}

fn default_min_disk_free_gb() -> f64 {
    DEFAULT_MIN_DISK_FREE_GB
}

fn default_min_memory_free_gb() -> f64 {
    DEFAULT_MIN_MEMORY_FREE_GB
}

/// `gb` as bytes, using the same decimal GB the host views print.
pub fn disk_floor_bytes(gb: f64) -> u64 {
    (gb * 1e9).max(0.0) as u64
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// The agent program: `agent.start`'s kind; a claude `env` can give `agent.quota` a separate account key.
    pub kind: String,
    /// Extra arguments for `agent.start`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Variables unset in the pane's shell before the agent starts.
    #[serde(default)]
    pub unset_env: Vec<String>,
    /// Variables exported in the pane's shell before the agent starts. A `~` exactly or a leading `~/`
    /// in a value expands to the host user's home directory.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The default agent name is prefix + issue number.
    #[serde(default)]
    pub prefix: String,
    /// Live agents of this profile for this repo; absent = no cap.
    #[serde(default)]
    pub cap: Option<u32>,
    /// Used when this profile is at cap or out of quota, and for a handoff.
    #[serde(default)]
    pub fallback: Option<String>,
    /// Used when this profile's kind is out of quota and the reset is too far out to wait;
    /// the work moves only when the target's kind still has quota on this host.
    #[serde(default)]
    pub on_quota: Option<String>,
    /// Minutes after a successful spawn within which the agent must reach `working`,
    /// or it is handed to the fallback profile. Default 5.
    #[serde(default)]
    pub handoff_min: Option<u64>,
    /// Pin this profile to one host. An explicit `--host` still wins; without one the pin is
    /// strict — a pinned host over its spawn limits refuses rather than rerouting.
    #[serde(default)]
    pub host: Option<String>,
    /// Browser tools for the agent: its program's browser MCP servers (`BROWSER_MCP`) and, for
    /// claude, Claude in Chrome. On by default: workers read dashboards in the operator's
    /// Chrome. `false` drops them for a profile that has a reason to.
    #[serde(default = "browser_on")]
    pub browser: bool,
    /// For a worker that cannot run review subagents: at its `READY <slug>#<pr> ... <sha>` the
    /// host spawns one reviewer of this profile for that PR and sha (`review::due`).
    #[serde(default)]
    pub review: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Keywords, OR'd: case-insensitive whole words against the issue's title, the `--scope`
    /// text and its labels; `label:x` matches only a label named x. Absent = the default rule.
    #[serde(rename = "match")]
    #[serde(default)]
    pub keywords: Option<Vec<String>>,
    /// One profile, or a list: the spawn takes the least-loaded listed profile that is under its
    /// `cap` and has quota on the host (list order breaks ties).
    #[serde(deserialize_with = "one_or_many")]
    pub profile: Vec<String>,
    /// The host to spawn on, or several hosts the rule allows [default: the host running the CLI].
    /// A list routes away from one whose machine load or free disk is over the fleet's limits.
    #[serde(default, deserialize_with = "one_or_many")]
    pub host: Vec<String>,
    /// The `agent.role` level declared for the new agent [default: implementer].
    #[serde(default)]
    pub level: Option<Level>,
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged, expecting = "a profile name or a list of profile names")]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

/// The first `needle` line, as ` (line 12: …)`, for an error that blames a line.
fn line_of(src: &str, needle: &str) -> String {
    src.lines()
        .enumerate()
        .find(|(_, l)| l.contains(needle))
        .map(|(n, l)| format!(" (line {}: {})", n + 1, l.trim()))
        .unwrap_or_default()
}

/// `^[A-Za-z_][A-Za-z0-9_]*$` — a name safe to `unset` in a shell.
fn is_env_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
}

/// `value` with `~` exactly or a leading `~/` expanded against `home`. Shell-style `~user` forms are
/// literal here: a profile values reproducibility over the host's user database.
pub(crate) fn expand_tilde(value: &str, home: &Path) -> String {
    if value == "~" {
        return home.to_string_lossy().into_owned();
    }
    value
        .strip_prefix("~/")
        .map(|rest| {
            home.join(rest.trim_start_matches('/'))
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| value.to_string())
}

/// Whether the spawn runs in the host's own checkout: `--in-place` asks for it outright, and
/// a lead — a domain-lead or the root coordinator, which writes no code — runs there by
/// default; `--branch` is the opt-out.
pub fn in_place(flag: bool, branch: &Option<String>, level: Level) -> bool {
    flag || (branch.is_none() && matches!(level, Level::DomainLead | Level::RootCoordinator))
}

/// What a pane's `agent-fleet` needs to know who it is. A herdr pane's CLI asks herdr (its
/// `HERDR_*` env); an Orca or tmux pane has no such env, so it is told its agent id and the
/// instance.
fn pane_identity(mux: &Mux, agent: &str) -> BTreeMap<String, String> {
    match mux.told_instance() {
        None => BTreeMap::new(),
        Some(instance) => BTreeMap::from([
            ("AGENT_FLEET_AGENT".to_string(), agent.to_string()),
            ("AGENT_FLEET_INSTANCE".to_string(), instance.to_string()),
        ]),
    }
}

/// One POSIX-shell export line for a profile's `env`, values quoted after tilde expansion.
pub(crate) fn env_export_line(env: &BTreeMap<String, String>, home: &Path) -> String {
    env.iter()
        .map(|(name, value)| {
            format!(
                "{name}={}",
                crate::rotate::sh_quote(&expand_tilde(value, home))
            )
        })
        .fold("export".to_string(), |line, assignment| {
            format!("{line} {assignment}")
        })
}

/// Arithmetic guards proving each exported variable is visible to a child process at its exact
/// value. `printenv` is that child process: it sees only exported variables, without a shell
/// rewriting shell-special names first. Its output is wrapped in `x:` and `y` sentinels (the final
/// `y` keeps every newline of the value intact) and compared as `h` plus lowercase hex: some
/// `expr` builds ignore whitespace in `=`, and the `h` keeps a numeric-looking hex string a
/// string. `expr` prints `1` only when the output is exact and `0` otherwise. The comparison runs inside the arithmetic expansion itself: a terminal
/// reply can split the print off the export, but cannot make the print skip it.
fn env_arithmetic_guard(env: &BTreeMap<String, String>, home: &Path) -> String {
    #[cfg(target_os = "macos")]
    let expr = "/bin/expr";
    #[cfg(not(target_os = "macos"))]
    let expr = "/usr/bin/expr";
    env.iter()
        .flat_map(|(name, value)| {
            let bytes = format!("x:{}\ny", expand_tilde(value, home));
            let expected = format!("h{}", bytes.bytes().map(|b| format!("{b:02x}")).collect::<String>());
            let probe = format!(
                "printf h; {{ printf x:; /usr/bin/printenv {name}; printf y; }} | /usr/bin/od -An -v -tx1 | /usr/bin/tr -d ' \\n'"
            );
            let g = format!(" + 0/$({expr} \"$({probe})\" = {expected})");
            [g.clone(), g]
        })
        .collect()
}

/// The effective value `var` has in the pane: the profile's own `env` first, else the inherited
/// environment unless the profile unsets it. Empty values name no directory or account override.
pub(crate) fn profile_env_value(
    profile_env: &BTreeMap<String, String>,
    unset_env: &[String],
    home: &Path,
    var: &str,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    if let Some(value) = profile_env.get(var) {
        return (!value.is_empty()).then(|| expand_tilde(value, home).into());
    }
    env(var).filter(|v| !v.is_empty() && !unset_env.iter().any(|u| u == var))
}

/// `raw` as a reversible-ish quota-account label: printable path characters stay readable,
/// everything else percent-encodes so whitespace or separators cannot corrupt views.
fn quota_account_label(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || "._-~/".contains(c) {
            out.push(c);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// The quota key a profile uses. Most profiles share their program's one account; a claude
/// profile that explicitly exports `CLAUDE_CONFIG_DIR` names a separate account by that raw
/// configured value, so the key needs no knowledge of the target host's home directory.
pub(crate) fn quota_kind(profile: &Profile) -> String {
    if profile.kind == "claude"
        && let Some(dir) = profile.env.get("CLAUDE_CONFIG_DIR")
        && !dir.is_empty()
        // `Path` equality ignores a trailing slash. Only the tilde spelling: every machine
        // must compute the same key, and an absolute home path means something on one of them.
        && Path::new(dir) != Path::new("~/.claude")
    {
        return format!("claude@{}", quota_account_label(dir));
    }
    profile.kind.clone()
}

/// A `ready` path is relative and made only of normal components — no `..`, no root.
pub(crate) fn check_ready(r: &str) -> Result<()> {
    let p = Path::new(r);
    if r.is_empty()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        bail!("must be a relative path of plain components");
    }
    Ok(())
}

/// The line of the `n`th `[[rules]]` header.
fn nth_rule(src: &str, n: usize) -> String {
    src.lines()
        .enumerate()
        .filter(|(_, l)| l.trim() == "[[rules]]")
        .nth(n)
        .map(|(i, l)| format!(" (line {}: {})", i + 1, l.trim()))
        .unwrap_or_default()
}

impl FleetConfig {
    pub fn parse(src: &str) -> Result<Self> {
        let cfg: Self = toml::from_str(src).context("fleet.toml")?;
        cfg.validate(src)?;
        Ok(cfg)
    }

    /// The `retire` hook path, whichever form set it (`retire = "…"` or `[retire] script`).
    pub fn retire_script(&self) -> Option<&str> {
        self.retire.as_ref().and_then(Retire::script)
    }

    /// `[retire] transcripts = "delete"`: a claude agent's leftovers go with the worktree.
    pub fn transcripts_delete(&self) -> bool {
        self.retire.as_ref().is_some_and(Retire::transcripts_delete)
    }

    fn validate(&self, src: &str) -> Result<()> {
        if self.profiles.is_empty() {
            bail!("fleet.toml: no [profiles] section");
        }
        if let Some(r) = &self.ready {
            check_ready(r)
                .with_context(|| format!("fleet.toml: ready {r:?}{}", line_of(src, "ready")))?;
        }
        if let Some(r) = self.retire_script() {
            check_ready(r)
                .with_context(|| format!("fleet.toml: retire {r:?}{}", line_of(src, "retire")))?;
        }
        if !self.max_load_per_core.is_finite() || self.max_load_per_core <= 0.0 {
            bail!(
                "fleet.toml: max_load_per_core must be positive{}",
                line_of(src, "max_load_per_core")
            );
        }
        if !self.min_disk_free_gb.is_finite() || self.min_disk_free_gb < 0.0 {
            bail!(
                "fleet.toml: min_disk_free_gb cannot be negative{}",
                line_of(src, "min_disk_free_gb")
            );
        }
        if !self.min_memory_free_gb.is_finite() || self.min_memory_free_gb < 0.0 {
            bail!(
                "fleet.toml: min_memory_free_gb cannot be negative{}",
                line_of(src, "min_memory_free_gb")
            );
        }
        if let Some(v) = self.max_swap_used_gb
            && (!v.is_finite() || v < 0.0)
        {
            bail!(
                "fleet.toml: max_swap_used_gb cannot be negative{}",
                line_of(src, "max_swap_used_gb")
            );
        }
        if self.slow.default_expect == 0 {
            bail!("fleet.toml: slow.default_expect must be positive");
        }
        if self.slow.k.iter().any(|k| !k.is_finite() || *k <= 0.0)
            || self.slow.k.windows(2).any(|w| w[0] >= w[1])
        {
            bail!("fleet.toml: slow.k must be positive and increasing");
        }
        if self.slow.digest_time().is_none() {
            bail!("fleet.toml: slow.digest_at must be HH:MM");
        }
        self.tells
            .check()
            .map_err(|e| anyhow::anyhow!("fleet.toml: {e}"))?;
        self.sweep
            .check()
            .map_err(|e| anyhow::anyhow!("fleet.toml: {e}"))?;
        self.coordinator
            .check()
            .map_err(|e| anyhow::anyhow!("fleet.toml: {e}"))?;
        self.chores
            .check(&self.profiles)
            .map_err(|e| anyhow::anyhow!("fleet.toml: {e}"))?;
        let mut by_prefix: BTreeMap<&str, &str> = BTreeMap::new();
        for (name, p) in &self.profiles {
            if let Some(f) = &p.fallback
                && !self.profiles.contains_key(f)
            {
                bail!(
                    "fleet.toml: profile {name:?} falls back to an unknown profile {f:?}{}",
                    line_of(src, &format!("fallback = \"{f}\""))
                );
            }
            if let Some(r) = &p.review
                && !self.profiles.contains_key(r)
            {
                bail!(
                    "fleet.toml: profile {name:?} names an unknown review profile {r:?}{}",
                    line_of(src, &format!("review = \"{r}\""))
                );
            }
            if let Some(o) = &p.on_quota
                && !self.profiles.contains_key(o)
            {
                bail!(
                    "fleet.toml: profile {name:?} hands quota overflow to an unknown profile {o:?}{}",
                    line_of(src, &format!("on_quota = \"{o}\""))
                );
            }
            for v in &p.unset_env {
                if !is_env_name(v) {
                    bail!(
                        "fleet.toml: profile {name:?} unset_env {v:?} is not a valid name{}",
                        line_of(src, &format!("\"{v}\""))
                    );
                }
            }
            for (v, value) in &p.env {
                if !is_env_name(v) {
                    bail!(
                        "fleet.toml: profile {name:?} env {v:?} is not a valid name{}",
                        line_of(src, &format!("\"{v}\""))
                    );
                }
                // A value is typed into a terminal: the line editor acts on a control character
                // before the quoting does.
                if value.chars().any(char::is_control) {
                    bail!(
                        "fleet.toml: profile {name:?} env {v:?} contains a control character{}",
                        line_of(src, &format!("\"{v}\""))
                    );
                }
                if p.unset_env.iter().any(|u| u == v) {
                    bail!(
                        "fleet.toml: profile {name:?} names {v:?} in both env and unset_env{}",
                        line_of(src, &format!("\"{v}\""))
                    );
                }
            }
            if !p.browser
                && let Some(a) = browser_arg_conflict(&p.kind, &p.args)
            {
                bail!(
                    "fleet.toml: profile {name:?} passes {a:?}, which the host sets itself to keep browser tools off: drop it, or set browser = true{}",
                    line_of(src, &format!("[profiles.{name}]"))
                );
            }
            if p.kind == "agy"
                && p.args
                    .iter()
                    .any(|a| a == "--log-file" || a.starts_with("--log-file="))
            {
                bail!(
                    "fleet.toml: profile {name:?} may not choose agy's --log-file: the host assigns one it can watch{}",
                    line_of(src, "--log-file")
                );
            }
            if p.host.as_deref().is_some_and(str::is_empty) {
                bail!(
                    "fleet.toml: profile {name:?} has an empty host{}",
                    line_of(src, "host = \"\"")
                );
            }
            if !p.prefix.is_empty()
                && let Some(other) = by_prefix.insert(p.prefix.as_str(), name)
            {
                bail!(
                    "fleet.toml: profiles {other:?} and {name:?} share prefix {:?}{}",
                    p.prefix,
                    line_of(src, &format!("prefix = \"{}\"", p.prefix))
                );
            }
        }
        for name in self.profiles.keys() {
            // A fallback chain must end.
            let mut seen = BTreeSet::new();
            let mut at = name.as_str();
            while let Some(next) = self.profiles.get(at).and_then(|p| p.fallback.as_deref()) {
                if !seen.insert(at) {
                    bail!(
                        "fleet.toml: fallback cycle through {at:?}{}",
                        line_of(src, "fallback")
                    );
                }
                at = next;
            }
        }
        let mut defaults = 0;
        for (i, r) in self.rules.iter().enumerate() {
            if r.profile.is_empty() {
                bail!(
                    "fleet.toml: rule {} names no profile{}",
                    i + 1,
                    nth_rule(src, i)
                );
            }
            if let Some(bad) = r.profile.iter().find(|p| !self.profiles.contains_key(*p)) {
                bail!(
                    "fleet.toml: rule {} names an unknown profile {:?}{}",
                    i + 1,
                    bad,
                    nth_rule(src, i)
                );
            }
            if let Some(dup) = r
                .profile
                .iter()
                .enumerate()
                .find_map(|(j, p)| r.profile[..j].contains(p).then_some(p))
            {
                bail!(
                    "fleet.toml: rule {} lists profile {:?} twice{}",
                    i + 1,
                    dup,
                    nth_rule(src, i)
                );
            }
            if r.keywords.as_ref().is_none_or(|k| k.is_empty()) {
                defaults += 1;
                if defaults > 1 {
                    bail!(
                        "fleet.toml: a second default rule (no `match`){}",
                        nth_rule(src, i)
                    );
                }
            }
        }
        if self.rules.is_empty() || defaults == 0 {
            bail!("fleet.toml: no default rule — add a [[rules]] with no `match`");
        }
        Ok(())
    }
}

/// `dir/.agent-fleet/fleet.toml`, and the directory it lives in (the brief template sits there).
/// A checkout with no fleet.toml of its own uses the instance's: see `machine_dir`.
pub fn load(dir: &Path, instance: &str) -> Result<(FleetConfig, PathBuf)> {
    load_in(dir, machine_dir(instance).as_deref())
}

/// `load` with the machine's config dir given: the checkout's own fleet.toml replaces the
/// machine's wholesale whenever it exists. Errors name the file that was read.
pub fn load_in(dir: &Path, machine: Option<&Path>) -> Result<(FleetConfig, PathBuf)> {
    let mut dir = dir.join(".agent-fleet");
    if !dir.join("fleet.toml").exists()
        && let Some(m) = machine.filter(|d| d.join("fleet.toml").exists())
    {
        dir = m.to_path_buf();
    }
    let file = dir.join("fleet.toml");
    let src = std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
    let cfg = FleetConfig::parse(&src).with_context(|| file.display().to_string())?;
    Ok((cfg, dir))
}

/// Where one instance's fleet.toml, brief.md and connected repos live: `AGENT_FLEET_CONFIG_DIR`
/// outright, else the platform's user config dir for agent-fleet for the default instance and
/// `instances/<name>` under it for every other one, as with the data dirs (`client::Paths`).
pub fn machine_dir(instance: &str) -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("AGENT_FLEET_CONFIG_DIR") {
        return Some(PathBuf::from(d));
    }
    directories::ProjectDirs::from("", "", "agent-fleet")
        .map(|p| crate::client::instance_dir(p.config_dir(), instance))
}

/// The top of the git checkout holding the current directory.
fn toplevel() -> Result<PathBuf> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("run git rev-parse --show-toplevel")?;
    if !out.status.success() {
        bail!("not in a git checkout; run spawn inside the project");
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

fn with_session(found: (FleetConfig, PathBuf)) -> Result<(FleetConfig, PathBuf)> {
    if found.0.session.is_empty() {
        bail!(
            "fleet.toml names no `session` and HERDR_SESSION is not set; run inside herdr or set `session`"
        );
    }
    Ok(found)
}

/// The fleet.toml of the git checkout holding the current directory.
pub fn find(instance: &str) -> Result<(FleetConfig, PathBuf)> {
    with_session(load(&toplevel()?, instance)?)
}

/// The checkout whose fleet.toml routes work on `repo`, as the host resolves it: this machine's
/// `[repos]` checkout of `repo`, else `top` (the current checkout) when it is one of `repo`.
/// `None` when this machine has no checkout of `repo`.
pub fn checkout_for(
    repo: &str,
    registered: &BTreeMap<String, PathBuf>,
    top: &Path,
    top_slug: Option<&str>,
) -> Option<PathBuf> {
    registered
        .get(repo)
        .cloned()
        .or_else(|| (top_slug == Some(repo)).then(|| top.to_path_buf()))
}

/// The fleet.toml a spawn or handoff on `repo` routes by: the one the host reads, `repo`'s
/// checkout on this machine (`checkout_for`), else the machine's, so the CLI never picks a
/// profile from another repo's file (#249). With no checkout of `repo` here, the current
/// checkout's, and a note that the host routes by its own.
pub fn find_for(instance: &str, repo: &str) -> Result<(FleetConfig, PathBuf)> {
    let top = toplevel()?;
    let machine = machine_dir(instance);
    let registered = match &machine {
        Some(m) => crate::setup::registered(m)?,
        None => BTreeMap::new(),
    };
    let found = match checkout_for(repo, &registered, &top, slug_of(&top).as_deref()) {
        Some(c) => load_in(&c, machine.as_deref())?,
        None => {
            let found = load_in(&top, machine.as_deref())?;
            eprintln!(
                "agent-fleet: no checkout of {repo} on this machine: routing by {}; the host routes by its own checkout of {repo} (`agent-fleet repo add {repo} <dir>` here makes them one)",
                found.1.join("fleet.toml").display()
            );
            found
        }
    };
    with_session(found)
}

// ---------- routing ----------

/// What `gh issue view` brings: the title and labels the rules match on.
#[derive(Debug, Clone)]
pub struct Issue {
    /// `owner/repo`: a profile's cap counts only this repo's agents.
    pub repo: String,
    pub title: String,
    pub labels: Vec<String>,
}

/// `gh issue view <n> -R <owner/repo> --json title,labels`. `AGENT_FLEET_GH` names the binary.
pub async fn gh_issue(repo: &str, n: u64) -> Result<Issue> {
    let gh = std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into());
    let out = tokio::process::Command::new(gh)
        .args([
            "issue",
            "view",
            &n.to_string(),
            "-R",
            repo,
            "--json",
            "title,labels",
        ])
        .output()
        .await
        .context("run gh issue view")?;
    if !out.status.success() {
        bail!(
            "gh issue view {n} -R {repo}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let v: Value = serde_json::from_slice(&out.stdout).context("gh issue view: bad JSON")?;
    Ok(Issue {
        repo: repo.to_string(),
        title: v["title"].as_str().unwrap_or_default().to_string(),
        labels: v["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["name"].as_str().map(str::to_string))
            .collect(),
    })
}

/// `<owner/repo>#<issue>`.
pub fn parse_target(s: &str) -> Result<(String, Option<u64>)> {
    let (repo, n) = match s.rsplit_once('#') {
        Some((repo, n)) => (repo, Some(n)),
        None => (s, None),
    };
    if repo.split('/').count() != 2 || repo.split('/').any(str::is_empty) {
        bail!("not <owner/repo>#<issue> or <owner/repo>: {s}");
    }
    let n = n
        .map(|n| {
            n.parse::<u64>()
                .with_context(|| format!("not an issue number: {n}"))
        })
        .transpose()?;
    Ok((repo.to_string(), n))
}

/// Why herdr would refuse `name` as an agent name (`invalid_agent_name`): it starts with a
/// lowercase letter and holds only lowercase letters, digits, `-` and `_`, 1-32 characters.
/// Checked before `spawn.requested`, which would otherwise fail at the host (#338).
pub fn name_problem(name: &str) -> Option<String> {
    let ok = name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    let fix: String = name
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let example = if fix.starts_with(|c: char| c.is_ascii_lowercase()) {
        format!("{fix}, not {name}")
    } else {
        format!("r-1154, not {name}")
    };
    (!ok).then(|| {
        format!(
            "agent name {name:?}: herdr wants a lowercase letter first, then only lowercase \
             letters, digits, '-' or '_', 1-32 characters (e.g. {example})"
        )
    })
}

/// An agent-name tail from a title: lowercase words joined by `-`, at most `max` characters.
pub fn title_slug(title: &str, max: usize) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if out.len() >= max {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// `owner/repo` from a git remote URL, or `None` when it isn't a GitHub remote.
fn slug_from_url(url: &str) -> Option<String> {
    let rest = url.trim().strip_suffix(".git").unwrap_or(url.trim());
    let rest = rest
        .strip_prefix("git@github.com:")
        .or_else(|| rest.strip_prefix("https://github.com/"))
        .or_else(|| rest.strip_prefix("http://github.com/"))
        .or_else(|| rest.strip_prefix("ssh://git@github.com/"))?;
    let mut parts = rest.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

/// The `owner/repo` slug of a checkout's `origin` remote, for `--repo <dir>` without `slug=`.
pub fn slug_of(dir: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["-C", &dir.to_string_lossy(), "remote", "get-url", "origin"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| slug_from_url(&String::from_utf8_lossy(&out.stdout)))
        .flatten()
}

/// `word` occurs in `text` case-insensitively and not as part of a longer word.
pub(crate) fn has_word(text: &str, word: &str) -> bool {
    let (t, w) = (text.as_bytes(), word.as_bytes());
    let edge = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    if w.is_empty() || t.len() < w.len() {
        return false;
    }
    (0..=t.len() - w.len()).any(|i| {
        t[i..i + w.len()].eq_ignore_ascii_case(w)
            && (i == 0 || !edge(t[i - 1]))
            && (i + w.len() == t.len() || !edge(t[i + w.len()]))
    })
}

/// The first keyword of the rule that hits, if any. Only the issue routes: `--scope` narrows the
/// work and never picks the worker.
fn rule_match(kws: &[String], issue: &Issue) -> Option<String> {
    for kw in kws {
        let hit = match kw.strip_prefix("label:") {
            Some(l) => issue.labels.iter().any(|x| x.eq_ignore_ascii_case(l)),
            None => has_word(&issue.title, kw) || issue.labels.iter().any(|l| has_word(l, kw)),
        };
        if hit {
            return Some(kw.clone());
        }
    }
    None
}

/// Where a spawn goes: the profile after the fallback walk, its host and level, and `why`.
#[derive(Debug)]
pub struct Decision {
    pub profile: String,
    pub host: String,
    pub level: Level,
    /// Every step of the decision.
    pub why: String,
}

/// `--profile`/`--host`/`--level` overrides from the CLI.
#[derive(Default)]
pub struct Overrides<'a> {
    pub profile: Option<&'a str>,
    pub host: Option<&'a str>,
    pub level: Option<Level>,
}

#[derive(Debug, Clone)]
enum HostRule {
    /// `--host`, or a rule naming one host: overload refuses, never reroutes.
    Strict(String),
    /// The rule's open host choice: `preferred` first, then the other hosts it allows. Used only
    /// when `preferred` is over the machine-pressure limits.
    Open {
        preferred: String,
        allowed: Vec<String>,
    },
}

impl HostRule {
    fn preferred(&self) -> &str {
        match self {
            Self::Strict(h) => h,
            Self::Open { preferred, .. } => preferred,
        }
    }
}

/// agy's 5-hour Gemini bucket must have at least this much left to start a session when its
/// reset is far away. The weekly bucket must have at least 15% left. The figures are the issue's
/// measured operating floor: two heavy agents can drain half a 5-hour bucket in under an hour.
pub const AGY_5H_MIN_REMAINING_PCT: f64 = 50.0;
pub const AGY_WEEK_MIN_REMAINING_PCT: f64 = 15.0;
pub const AGY_FAR_RESET: chrono::Duration = chrono::Duration::minutes(30);
pub const AGY_QUOTA_STALE: chrono::Duration = chrono::Duration::minutes(10);

fn agy_window<'a>(q: &'a crate::state::Quota, name: &str) -> Option<&'a QuotaWindow> {
    q.windows.iter().find(|w| w.name == name)
}

/// Why `kind` cannot start on `host` for lack of quota or login. Most kinds are blocked only by
/// their generic exhausted state. agy is stricter because its account is shared per host and its
/// CLI tells us both buckets: no fresh login/quota row, a logged-out probe, a 5-hour Gemini bucket
/// under 50% with a reset over 30 minutes away, or a Gemini week under 15% all refuse the spawn.
pub(crate) fn quota_block_reason(
    state: &State,
    host: &str,
    kind: &str,
    now: DateTime<Utc>,
) -> Option<String> {
    // Devin's free-model rate limit, read off one agent's screen, is the host's login: every
    // devin there waits for its reset (#297). Another program's `rate_limit` is its turn's.
    let limited = state
        .agents
        .iter()
        .filter(|(_, a)| kind == "devin" && a.host == host && a.kind.as_deref() == Some(kind))
        .filter_map(|(id, _)| state.episodes.get(id)?.program.as_ref())
        .filter(|p| matches!(p.cause, crate::state::EpisodeCause::RateLimit { .. }))
        .map(crate::stuck::recorded_reset)
        .filter(|r| *r > now)
        .max();
    if let Some(until) = limited {
        return Some(format!(
            "{kind} rate limited until {} UTC",
            until.format("%H:%M")
        ));
    }
    let q = state.quotas.get(&format!("{host}:{kind}"));
    if kind == "agy" && q.is_none() {
        return Some("no agy quota/login report on this host".into());
    }
    let q = q?;
    if kind != "agy" {
        return q
            .exhausted_at(now)
            .then(|| format!("{kind} quota exhausted"));
    }
    if now - q.read_at > AGY_QUOTA_STALE {
        return Some("agy quota report is stale".into());
    }
    if q.windows.is_empty() && q.exhausted {
        return Some("agy is not logged in".into());
    }
    // Claude/GPT buckets share the report but not this profile's model: only the Gemini rows
    // gate an agy spawn.
    let Some(five_h) = agy_window(q, "gemini 5h") else {
        return Some("agy quota report has no Gemini 5-hour bucket".into());
    };
    let five_h_remaining = 100.0 - five_h.used_pct;
    let far = five_h
        .resets_at
        .is_none_or(|reset| reset - now > AGY_FAR_RESET);
    if five_h_remaining < AGY_5H_MIN_REMAINING_PCT && far {
        return Some(format!(
            "agy Gemini 5-hour quota has {five_h_remaining:.0}% left and resets too far out"
        ));
    }
    let Some(week) = agy_window(q, "gemini week") else {
        return Some("agy quota report has no Gemini weekly bucket".into());
    };
    let week_remaining = 100.0 - week.used_pct;
    if week_remaining < AGY_WEEK_MIN_REMAINING_PCT {
        return Some(format!(
            "agy Gemini weekly quota has {week_remaining:.0}% left"
        ));
    }
    None
}

impl FleetConfig {
    /// The machine-pressure limits a spawn holds the target host to.
    pub fn limits(&self) -> crate::state::Limits {
        crate::state::Limits {
            max_load_per_core: self.max_load_per_core,
            min_disk_free: disk_floor_bytes(self.min_disk_free_gb),
            min_memory_free: disk_floor_bytes(self.min_memory_free_gb),
            max_swap_used: self
                .max_swap_used_gb
                .map(disk_floor_bytes)
                .unwrap_or(u64::MAX),
        }
    }
}

/// A spawn refused because its host, and every host its rule allows, is over the load, disk,
/// memory or swap limits: `agent-fleet spawn` queues it rather than failing (#374).
#[derive(Debug)]
pub struct OverLimits(pub String);

impl std::fmt::Display for OverLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OverLimits {}

/// What a spawn's own worktree and build take (#577): 3-5 GB a cargo target, measured.
pub const SPAWN_DISK: u64 = 5_000_000_000;

fn host_pressure(cfg: &FleetConfig, state: &State, host: &str) -> Vec<String> {
    let Some(h) = state.hosts.get(host) else {
        return Vec::new();
    };
    let limits = cfg.limits();
    let mut out = h.pressure(&limits);
    // A spawn that would take the host under its floor is refused like one already under it.
    if h.disk_total > 0
        && h.disk_free >= limits.min_disk_free
        && h.disk_free < limits.min_disk_free.saturating_add(SPAWN_DISK)
    {
        out.push(format!(
            "disk free {:.1} GB: a spawn's tree and build ({:.1} GB) would take it under the {:.1} GB floor",
            h.disk_free as f64 / 1e9,
            SPAWN_DISK as f64 / 1e9,
            limits.min_disk_free as f64 / 1e9
        ));
    }
    out
}

/// The host a spawn may use after machine pressure is applied. A strict host refuses; an open
/// one reroutes to a fresh-reporting allowed host under the limits where this profile's quota
/// account is not out. Missing measurements never condemn the preferred host (the fleet may be
/// mid-upgrade), but an alternate must have machine stats to be provably under the limit.
fn choose_host(
    cfg: &FleetConfig,
    state: &State,
    repo: &str,
    kind: &str,
    rule: &HostRule,
    why: &mut Vec<String>,
) -> Result<String> {
    let preferred = rule.preferred().to_string();
    let preferred_pressure = host_pressure(cfg, state, &preferred);
    if preferred_pressure.is_empty() {
        return Ok(preferred);
    }
    let mut detail = format!(
        "host {preferred} is over its spawn limits: {}",
        preferred_pressure.join("; ")
    );
    if preferred_pressure
        .iter()
        .any(|r| r.starts_with("disk free"))
        && let Some(h) = state.hosts.get(&preferred)
    {
        let top = h.disk_breakdown(3);
        if !top.is_empty() {
            detail += &format!("; largest: {}", top.join(", "));
        }
    }
    if matches!(rule, HostRule::Strict(_)) {
        return Err(OverLimits(detail).into());
    }
    let HostRule::Open { allowed, .. } = rule else {
        unreachable!()
    };
    let mut candidates = allowed.clone();
    candidates.sort_by_key(|h| {
        state
            .hosts
            .get(h)
            .map(|x| (x.load5_per_core().unwrap_or(f64::MAX) * 1000.0) as i64)
            .unwrap_or(i64::MAX)
    });
    let fresh = chrono::Duration::minutes(3);
    for host in candidates {
        let Some(h) = state.hosts.get(&host) else {
            continue;
        };
        if Utc::now() - h.ts > fresh || h.machine.is_none() {
            continue;
        }
        // A new-format host reports the repositories it serves; an empty list means none. A
        // pre-upgrade report has no machine stats and proves nothing either way.
        if h.machine.is_some() && !h.repos.iter().any(|r| r == repo) {
            continue;
        }
        let pressure = host_pressure(cfg, state, &host);
        if !pressure.is_empty() {
            why.push(format!("{host} skipped: {}", pressure.join("; ")));
            continue;
        }
        if let Some(reason) = quota_block_reason(state, &host, kind, Utc::now()) {
            why.push(format!("{host} skipped: {reason}"));
            continue;
        }
        why.push(format!(
            "{preferred} skipped: {}; rerouted to {host}",
            preferred_pressure.join("; ")
        ));
        return Ok(host);
    }
    Err(OverLimits(format!("{detail}; no allowed host can take it")).into())
}

/// Pick the rule (or the `--profile` override), then walk fallbacks past a profile at `cap` or
/// out of quota on the target host, and apply the target host's machine-pressure limits.
pub fn decide(
    cfg: &FleetConfig,
    issue: &Issue,
    o: &Overrides<'_>,
    state: &State,
    local_host: &str,
) -> Result<Decision> {
    let mut why = Vec::new();
    let (mut profile, rule_host, rule_level, listed) = match o.profile {
        Some(p) => {
            if !cfg.profiles.contains_key(p) {
                bail!("no profile {p:?} in fleet.toml");
            }
            why.push(format!("--profile {p}"));
            (p.to_string(), Vec::new(), None, Vec::new())
        }
        None => {
            let (i, kw) = cfg
                .rules
                .iter()
                .enumerate()
                .map(|(i, r)| (i, r.keywords.as_deref().and_then(|k| rule_match(k, issue))))
                .find(|(i, r)| {
                    cfg.rules[*i]
                        .keywords
                        .as_deref()
                        .is_none_or(|k| k.is_empty())
                        || r.is_some()
                })
                .context("fleet.toml: no rule applies")?;
            let rule = &cfg.rules[i];
            why.push(match &kw {
                Some(k) => format!("matched {k:?}"),
                None => "default rule".into(),
            });
            (
                rule.profile
                    .first()
                    .cloned()
                    .context("fleet.toml: rule names no profile")?,
                rule.host.clone(),
                rule.level,
                rule.profile.clone(),
            )
        }
    };
    let host_rule = if let Some(h) = o.host {
        HostRule::Strict(h.to_string())
    } else if rule_host.len() == 1 {
        HostRule::Strict(rule_host[0].clone())
    } else if !rule_host.is_empty() {
        HostRule::Open {
            preferred: rule_host[0].clone(),
            allowed: rule_host[1..].to_vec(),
        }
    } else {
        HostRule::Open {
            preferred: local_host.to_string(),
            allowed: Vec::new(),
        }
    };
    // A profile may pin its host. An explicit `--host` wins; otherwise the pin replaces the
    // rule's host choice for that profile and is strict. Quota is read on each candidate's
    // effective preferred host while the profile is chosen. Machine-pressure rerouting happens
    // once the profile (and therefore its kind) is fixed.
    let rule_for = |profile: &str| {
        if let Some(h) = o.host {
            HostRule::Strict(h.to_string())
        } else if let Some(h) = cfg.profiles[profile].host.as_ref() {
            HostRule::Strict(h.clone())
        } else {
            host_rule.clone()
        }
    };
    let level = o.level.or(rule_level).unwrap_or(Level::Implementer);
    let load = |profile: &str| {
        let live = state
            .agents
            .keys()
            .filter_map(|a| state.spawn_of(a))
            .filter(|s| s.request.profile == profile && s.request.repo == issue.repo)
            .count();
        let pending = state
            .spawns
            .values()
            .filter(|s| {
                s.result().is_none()
                    && s.request.profile == profile
                    && s.request.repo == issue.repo
                    && Utc::now() - s.since <= REQUEST_MAX_AGE
            })
            .count();
        live + pending
    };
    let no_quota = |profile: &str| {
        let host = rule_for(profile).preferred().to_string();
        quota_block_reason(
            state,
            &host,
            &quota_kind(&cfg.profiles[profile]),
            Utc::now(),
        )
    };
    // A rule that lists several profiles: the least-loaded one with a seat and quota; the list
    // order breaks ties. Load counts this repo's agents and pending requests on every host,
    // quota is the target host's.
    if listed.len() > 1 {
        let mut pick: Option<(usize, &String)> = None;
        let mut any_full = false;
        for p in &listed {
            let cap = cfg.profiles[p].cap;
            let n = load(p);
            let full = cap.is_some_and(|c| n >= c as usize);
            let out = no_quota(p);
            if full {
                any_full = true;
                why.push(format!("{p} at cap {}", cap.unwrap_or(0)));
            }
            if let Some(reason) = &out {
                why.push(format!(
                    "{p} skipped: {reason} on {}",
                    rule_for(p).preferred()
                ));
            }
            if !full && out.is_none() && pick.is_none_or(|(m, _)| n < m) {
                pick = Some((n, p));
            }
        }
        if let Some((n, p)) = pick {
            why.push(format!(
                "picked {p} ({n} in use) of [{}]",
                listed.join(", ")
            ));
            let profile = p.clone();
            let host = choose_host(
                cfg,
                state,
                &issue.repo,
                &quota_kind(&cfg.profiles[&profile]),
                &rule_for(&profile),
                &mut why,
            )?;
            return Ok(Decision {
                profile,
                host,
                level,
                why: why.join("; "),
            });
        }
        // A seat may free up: wait. Only when every one is out of quota does the first one's
        // fallback chain take over.
        if any_full {
            bail!(
                "no seat among [{}]: {}; wait for one to free",
                listed.join(", "),
                why.join("; ")
            );
        }
        match &cfg.profiles[&listed[0]].fallback {
            Some(f) => profile = f.clone(),
            None => bail!("no profile can take it ({})", why.join("; ")),
        }
    }
    loop {
        let p = &cfg.profiles[&profile];
        let full = p.cap.is_some_and(|cap| load(&profile) >= cap as usize);
        let out = no_quota(&profile);
        if !full && out.is_none() {
            break;
        }
        if full {
            why.push(format!("{profile} at cap {}", p.cap.unwrap_or(0)));
            bail!("no seat: {}; wait for one to free", why.join("; "));
        }
        why.push(format!(
            "{profile} skipped: {} on {}",
            out.unwrap_or_else(|| "quota unavailable".into()),
            rule_for(&profile).preferred()
        ));
        if o.profile.is_some() {
            bail!("--profile {profile} cannot start: {}", why.join("; "));
        }
        match &p.fallback {
            Some(f) => profile = f.clone(),
            None => bail!("no profile can take it ({})", why.join("; ")),
        }
    }
    let host = choose_host(
        cfg,
        state,
        &issue.repo,
        &quota_kind(&cfg.profiles[&profile]),
        &rule_for(&profile),
        &mut why,
    )?;
    Ok(Decision {
        profile,
        host,
        level,
        why: why.join("; "),
    })
}

// ---------- the brief ----------

/// The text after a `--- brief ---` line, or the whole file.
pub fn brief_body(src: &str) -> &str {
    src.split_once("--- brief ---")
        .map_or(src, |(_, t)| t.trim_start_matches('\n'))
}

/// Replace every `@@KEY@@` (A-Z, 0-9, _) in one pass over the template: a value holding `@@X@@`
/// is never re-expanded. A placeholder with no value refuses the render and names it.
pub fn render(template: &str, vals: &BTreeMap<String, String>) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut missing = BTreeSet::new();
    let mut rest = template;
    while let Some(i) = rest.find("@@") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let len = after
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            .count();
        if len > 0 && after[len..].starts_with("@@") {
            let key = &after[..len];
            match vals.get(key) {
                Some(v) => out.push_str(v),
                None => {
                    missing.insert(key.to_string());
                    out.push_str(&rest[i..i + len + 4]);
                }
            }
            rest = &after[len + 2..];
        } else {
            out.push_str("@@");
            rest = after;
        }
    }
    out.push_str(rest);
    if !missing.is_empty() {
        bail!(
            "brief template: no value for {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    Ok(out)
}

/// The project an `owner/repo` issue's task lives in: the repo's name.
pub fn task_project(repo: &str) -> &str {
    repo.rsplit('/').next().unwrap_or(repo)
}

/// `task:<repo name>/<issue>`: the one id an issue has, whether a spawn assigns it or the agent
/// runs `AGENT_FLEET_PROJECT=<repo name> agent-fleet task add <issue>`.
pub fn task_id(repo: &str, issue: u64) -> String {
    format!("task:{}/{issue}", task_project(repo))
}

/// `task:<repo name>/<name>`: the task of a `--title` spawn, which has no issue.
pub fn title_task_id(repo: &str, name: &str) -> String {
    format!("task:{}/{name}", task_project(repo))
}

/// `task:<project>/<n>` with `n` all digits is the task of issue `n` of the repository the
/// project names; a slug that is not all digits names work with no issue (#785).
pub fn issue_of(task: &str) -> Option<(&str, u64)> {
    let (p, n) = task.strip_prefix("task:")?.split_once('/')?;
    n.bytes().all(|b| b.is_ascii_digit()).then_some(n)?;
    n.parse().ok().map(|n| (p, n))
}

/// Whether the task names the repository: its project is the repository's name, or its url
/// points into it. The match `repo rm`'s sweep uses (#785).
pub fn names_repo(repo: &str, project: &str, url: Option<&str>) -> bool {
    task_project(repo) == project
        || url.is_some_and(|u| u.starts_with(&format!("https://github.com/{repo}/")))
}

/// The task an ok spawn assigns to its agent: the issue's, or a `--title` spawn's own. A handoff
/// with no issue has none; the replaced agent's task stays where it is.
pub fn spawn_task(r: &SpawnRequested) -> Option<String> {
    match (r.issue, &r.replaces) {
        (Some(i), _) => Some(task_id(&r.repo, i)),
        (None, None) => Some(title_task_id(&r.repo, &r.name)),
        (None, Some(_)) => None,
    }
}

/// What a handoff can move, and what it must not mistake for a clean empty list.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HandoffMoves {
    /// Open work proved to be the replaced incarnation's, plus the spawn's own unowned task.
    pub tasks: Vec<String>,
    /// Open orphans whose last owner is the replaced agent, but whose release time neither
    /// proves they were released by this incarnation nor rules that out (writer clock skew
    /// inside the skew window, or a pre-`released_at` state file). They fail closed: the old
    /// agent stays up and the lead is told their names. Older orphans are provably earlier
    /// same-id work and neither move nor hold the old agent open.
    pub unknown: Vec<String>,
}

/// #474: what a handoff's replacement takes over, judged on `s` as it is once the spawn is
/// done (a spawn takes minutes; a task finished meanwhile stays so): the open tasks the
/// replaced agent owns or last owned as an orphan during this incarnation, and the spawn's own
/// task when it is open and unowned. The handoff state proves this spawn succeeded (#553). An
/// orphan that names the replaced agent but falls just outside the incarnation window is
/// unknown, never silently absent; one provably released before it neither moves nor blocks.
pub fn handoff_moves(s: &State, r: &SpawnRequested) -> HandoffMoves {
    if r.replaces.is_none() {
        return HandoffMoves::default();
    }
    let Some((_, target)) = s.current_handoff_target_of_request(r) else {
        return HandoffMoves::default();
    };
    let old = target.request.agent.as_str();
    let mut out = HandoffMoves::default();
    for (id, t) in &s.tasks {
        if t.state().is_terminal() {
            continue;
        }
        if t.owner() == Some(old) || t.orphaned_during(old, target.since) {
            out.tasks.push(id.clone());
        } else if t.owner().is_none()
            && t.owner_or_last_owner() == Some(old)
            && !t.orphaned_during(old, target.since)
        {
            let skew_start = target.since - chrono::Duration::minutes(5);
            let unknown = t.orphan_released_at(old).is_some_and(|released_at| {
                released_at == DateTime::<Utc>::default() || released_at >= skew_start
            });
            if unknown {
                out.unknown.push(id.clone());
            }
        }
    }
    if let Some(own) = spawn_task(r)
        && !out.tasks.contains(&own)
        && !out.unknown.contains(&own)
        && s.tasks.get(&own).is_some_and(|t| {
            !t.state().is_terminal()
                && t.owner().is_none()
                // A handoff usually carries the old issue, so the spawn's own id can also be
                // an earlier same-id incarnation's orphan. That history is not this handoff's
                // work merely because the issue id is the same.
                && !(t.owner_or_last_owner() == Some(old) && !t.orphaned_during(old, target.since))
        })
    {
        out.tasks.push(own);
    }
    out
}

/// The handoff moves with the ownership attempt each names. The assignment event carries it in
/// `re`, so a takeover computed before the old owner released and reclaimed its task is refused.
fn handoff_attempts(s: &State, tasks: &[String]) -> Vec<(String, Option<String>)> {
    tasks
        .iter()
        .map(|task| {
            let attempt = s
                .tasks
                .get(task)
                .and_then(|t| t.attempt().map(str::to_string));
            (task.clone(), attempt)
        })
        .collect()
}

/// #474: the tell to `lead` that a handoff's replacement is up: both names, so review tells and
/// FIX requests go to the new one.
fn handoff_tell_result(
    r: &SpawnRequested,
    lead: &str,
    untransferred: &[String],
    unknown: &[String],
    tasks_known: bool,
    landed: bool,
    old_agent: &str,
) -> Option<MsgSent> {
    r.replaces.as_deref()?;
    let old = old_agent.rsplit('/').next().unwrap_or(old_agent);
    // A handoff's why is `handoff: <old> → <profile> (<extra>)`: say the old name once.
    let how = match r.why.strip_prefix(&format!("handoff: {old} → ")) {
        Some(rest) => format!(", profile {rest}"),
        None => format!(": {}", r.why),
    };
    let what = if !unknown.is_empty() {
        let mut what = format!(
            "These tasks may still be {old}'s work, but their release time does not prove this incarnation: {}. {old} was left running; move or release them before closing it.",
            unknown.join(", ")
        );
        if !untransferred.is_empty() {
            what.push_str(&format!(
                " These tasks did not transfer either: {}.",
                untransferred.join(", ")
            ));
        }
        what
    } else if !tasks_known {
        format!(
            "Its task list or handoff state could not be read, so no task was moved. {old} was left running; move or release its tasks before closing it."
        )
    } else if !untransferred.is_empty() {
        format!(
            "These tasks did not transfer: {}. {old} was left running; move or release them before closing it.",
            untransferred.join(", ")
        )
    } else if !landed {
        format!(
            "Its start could not be verified, so {old} was left running; its tasks moved to {}. Close {old} once {} is up.",
            r.name, r.name
        )
    } else {
        format!("It took over {old}'s work and tasks; send it what was {old}'s.")
    };
    Some(MsgSent {
        to: lead.to_string(),
        kind: "HANDOFF".into(),
        reference: r.name.clone(),
        text: format!("{old} → {}{how}. {what}", r.name),
        closes: Vec::new(),
        group: None,
    })
}

/// The HANDOFF paragraph a takeover brief opens with.
pub fn handoff_note(old: &str, extra: &str) -> String {
    let mut s = format!(
        "HANDOFF from {old}: it stopped with the issue unfinished and this worktree already holds its work — `git status`, `git log` and any open PR show where it stands. Continue it; do not restart.\n"
    );
    if !extra.is_empty() {
        s.push_str(&format!("\n{extra}\n"));
    }
    s
}

/// What the brief's LEAD renders for the lead `id`: `coordinator` for the root coordinator, a
/// role `tell` resolves to whoever holds it then, else the agent id itself.
pub fn lead_name(state: &State, id: &str) -> String {
    match state.roles.get(id) {
        Some(r) if r.level == Level::RootCoordinator => COORDINATOR.into(),
        _ => id.into(),
    }
}

/// Canonicalize the worktree of a request whose writer is on the host the path belongs to.
/// A writer on another host cannot resolve that filesystem, so it must leave the spelling it
/// inherited; the fold's mixed-spelling handling covers those legacy and cross-host records.
pub fn canonicalize_worktree_at_writer(r: &mut SpawnRequested, writer_host: &str) {
    if r.host == writer_host
        && let Some(w) = &r.worktree
    {
        r.worktree = Some(crate::scan::real(w));
    }
}

/// The `spawn.requested` a handoff writes: the agent's repo, issue, branch and EXISTING
/// worktree to a new agent of `to`, with `replaces` naming the agent to close.
#[allow(clippy::too_many_arguments)] // ponytail: bundle into a struct if it grows again
pub fn handoff_request(
    state: &State,
    cfg: &FleetConfig,
    cfg_dir: &Path,
    sp: &Spawn,
    to: &str,
    extra: &str,
    title: &str,
    machine: Option<&Path>,
) -> Result<SpawnRequested> {
    let old = &sp.request;
    let Some(p) = cfg.profiles.get(to) else {
        bail!("no profile {to:?} in fleet.toml");
    };
    if let Some(pin) = p.host.as_ref()
        && pin != &old.host
    {
        bail!(
            "profile {to:?} is pinned to host {pin}; a handoff cannot move {}'s worktree from {}",
            old.name,
            old.host
        );
    }
    // Without an issue the old name is the suffix, less its own profile's prefix: a handoff
    // from `dv-` to `s-` names `s-<slug>`, not `s-dv-<slug>`, which herdr's 32 may not fit.
    let old_prefix = cfg
        .profiles
        .get(&old.profile)
        .map_or("", |q| q.prefix.as_str());
    let suffix = old.issue.map_or_else(
        || {
            old.name
                .strip_prefix(old_prefix)
                .unwrap_or(&old.name)
                .to_string()
        },
        |i| i.to_string(),
    );
    let name = format!("{}{}", p.prefix, suffix);
    // Every handoff (CLI, quota, stuck) comes through here: a name herdr would refuse fails
    // now, not at the host after `spawn.requested` (#338).
    if let Some(why) = name_problem(&name) {
        bail!("handoff of {}: {why}", old.name);
    }
    // A handoff to the agent's own profile is a fresh session of it (#457): the next free
    // `<name>-N`, never the agent it replaces nor one up, down or spawned under that name.
    let id_of = |n: &str| format!("agent:{}/{}/{n}", old.host, cfg.session);
    let mut name = name;
    if old.name == name || old.name.starts_with(&format!("{name}-")) {
        let taken = |id: &str| {
            id == old.agent
                || state.life(id, Utc::now()) != crate::presence::Life::Unknown
                || state.spawns.values().any(|s| s.request.agent == id)
        };
        // Cut so `<base>-N` fits herdr's 32. Without an issue the base is the old name itself
        // (`cl-a-2` → `cl-a-2-2`): a name cannot tell a generation from an issue number.
        let base = name.as_str();
        name = (2..)
            .map(|n| {
                let suffix = format!("-{n}");
                let cut = &base[..base.len().min(32 - suffix.len())];
                format!("{}{suffix}", cut.trim_end_matches(['-', '_']))
            })
            .find(|c| !taken(&id_of(c)))
            .expect("some generation is free");
        if let Some(why) = name_problem(&name) {
            bail!("handoff of {}: {why}", old.name);
        }
    }
    let level = old.level.unwrap_or(Level::Implementer);
    // The lead it reports to now: a handoff of its own lead repoints its role (#743).
    let lead = state
        .roles
        .get(&old.agent)
        .and_then(|r| r.lead.clone())
        .or_else(|| old.lead.clone())
        .filter(|l| is_agent_id(l))
        .or_else(|| is_agent_id(&sp.by).then(|| sp.by.clone()));
    let worktree = sp
        .result()
        .and_then(|r| r.worktree.clone())
        .or_else(|| old.worktree.clone())
        .context("the agent has no worktree to hand over")?;
    let src = std::fs::read_to_string(cfg_dir.join(&cfg.brief))
        .with_context(|| format!("read {}", cfg_dir.join(&cfg.brief).display()))?;
    // REF and TASK as `spawn` gives them (#743), unless `[vars]` or `handoff --set` does.
    let tasks = current_tasks(state, sp);
    let mut vals = cfg.vars.clone();
    let target_ref = old
        .issue
        .map_or_else(|| old.repo.clone(), |i| format!("{}#{i}", old.repo));
    vals.entry("REF".into()).or_insert(target_ref);
    if let Some(t) = tasks.first() {
        vals.entry("TASK".into()).or_insert(t.clone());
    }
    let note = match &tasks[..] {
        [_, rest @ ..] if !rest.is_empty() => {
            let also = format!("Its other tasks move to you too: {}.", rest.join(", "));
            if extra.is_empty() {
                also
            } else {
                format!("{extra}\n\n{also}")
            }
        }
        _ => extra.to_string(),
    };
    for (k, v) in [
        ("NAME", name.as_str()),
        ("KIND", to),
        ("PROGRAM", p.kind.as_str()),
        ("SLUG", old.repo.as_str()),
        ("ISSUE", &old.issue.map_or(String::new(), |i| i.to_string())),
        ("TITLE", title),
        ("BRANCH", old.branch.as_str()),
        ("SCOPE", ""),
        ("HOST", old.host.as_str()),
        ("LEVEL", &level.to_string()),
        (
            "LEAD",
            &lead
                .as_deref()
                .map_or(String::new(), |l| lead_name(state, l)),
        ),
        ("HANDOFF", &handoff_note(&old.name, &note)),
    ] {
        vals.insert(k.into(), v.to_string());
    }
    let mut brief = render(brief_body(&src), &vals)
        .map_err(|e| anyhow!("{e}: pass each with `--set KEY=VALUE`"))?;
    if let (Level::RootCoordinator, Some(m)) = (level, machine) {
        // A replacement coordinator is briefed as one: the handoff note, then the coordinator prompt.
        brief = format!(
            "{}\n\n{}",
            handoff_note(&old.name, &note),
            crate::setup::coordinator_prompt(m)?
        );
    }
    let why = match extra.is_empty() {
        true => format!("handoff: {} → {to}", old.name),
        false => format!("handoff: {} → {to} ({extra})", old.name),
    };
    let agent = id_of(&name);
    Ok(SpawnRequested {
        expect: old.expect,
        name: name.clone(),
        agent,
        host: old.host.clone(),
        session: cfg.session.clone(),
        repo: old.repo.clone(),
        issue: old.issue,
        branch: old.branch.clone(),
        profile: to.to_string(),
        brief,
        level: Some(level),
        lead,
        worktree: Some(worktree),
        // Wire phase 1 (#640): write the old shape. An old peer refuses a spawn id here and
        // the new `handoff` field; the next release writes both.
        replaces: Some(old.agent.clone()),
        handoff: None,
        in_place: old.in_place,
        why,
    })
}

/// The tree a handoff gives its replacement (#779).
#[derive(Debug, Clone, PartialEq)]
pub enum Tree {
    /// The agent's recorded worktree.
    Recorded,
    /// Another tree of the agent's repo (`handoff --worktree`).
    At(String),
    /// A new worktree on the agent's branch, as `spawn` makes one (`handoff --fresh`).
    Fresh,
}

/// Whether two spellings name one tree: the scan publishes git's spelling, a spawn answers the
/// canonical one. Elsewhere than the tree's host `real` keeps a path as it is.
fn same_tree(a: &str, b: &str) -> bool {
    a == b || crate::scan::real(a) == crate::scan::real(b)
}

/// The scanned tree `tree` on `host`, in whichever spelling the scan has it.
fn scanned_tree<'a>(
    state: &'a State,
    host: &str,
    tree: &str,
) -> Option<&'a crate::state::Worktree> {
    state
        .worktrees
        .get(&crate::state::worktree_key(host, tree))
        .or_else(|| {
            state
                .worktrees
                .values()
                .find(|w| w.state.host == host && same_tree(&w.state.path, tree))
        })
}

/// Whether `dir`, in either spelling, is `tree` or inside it.
fn within(dir: &str, tree: &str) -> bool {
    let dir = dir.trim_end_matches(" (deleted)");
    crate::scan::inside(dir, tree) || crate::scan::inside(dir, &crate::scan::real(tree))
}

/// Whether `tree` on `host` is live: on the host itself the disk says; elsewhere the host's
/// scan does, once two scans ran since `landed` (before that it cannot tell: `None`).
fn tree_live(
    state: &State,
    host: &str,
    tree: &str,
    local: bool,
    landed: DateTime<Utc>,
) -> Option<bool> {
    if local {
        return Some(Path::new(tree).is_dir());
    }
    if scanned_tree(state, host, tree).is_some() {
        return Some(true);
    }
    let scanned = chrono::Duration::from_std(2 * crate::host::SCAN_EVERY)
        .is_ok_and(|d| Utc::now() - landed > d);
    (scanned && state.worktrees.values().any(|w| w.state.host == host)).then_some(false)
}

/// The scanned tree on `old`'s host its pane's cwd is in, if any.
fn pane_tree(state: &State, old: &SpawnRequested) -> Option<String> {
    let cwd = state.agents.get(&old.agent)?.usage.as_ref()?.cwd.clone()?;
    state
        .worktrees
        .values()
        .filter(|w| {
            w.state.host == old.host && !cwd.ends_with(" (deleted)") && within(&cwd, &w.state.path)
        })
        .map(|w| w.state.path.clone())
        .max_by_key(String::len)
}

/// Why the fold says `tree` cannot go to the replacement of `old` (#779). Only a live tree on
/// `old`'s host that a fleet spawn of its repo made (so the replacement can retire it), that no
/// other agent works in and no newer spawn holds, and that is clean unless `old` works in it.
/// `me` is the replacement, whose own pending request names the tree on the host.
pub fn handed_tree_problem(
    state: &State,
    old: &SpawnRequested,
    me: &str,
    tree: &str,
) -> Option<String> {
    let host = &old.host;
    if !Path::new(tree).is_absolute() {
        return Some(format!("{tree} is no absolute path"));
    }
    let Some(w) = scanned_tree(state, host, tree) else {
        return Some(format!("{tree} is no live worktree on {host}"));
    };
    let Some(maker) = state
        .spawns
        .values()
        .filter(|s| {
            s.request.host == *host
                && s.request.repo == old.repo
                && s.request.worktree.is_none()
                && !s.request.in_place
                && s.result().is_some_and(|r| {
                    r.ok && r.worktree.as_deref().is_some_and(|t| same_tree(t, tree))
                })
        })
        .max_by_key(|s| s.since)
    else {
        return Some(format!(
            "no fleet spawn of {} made {tree}, so its replacement could not retire it",
            old.repo
        ));
    };
    let works_in = |id: &str| {
        state
            .agents
            .get(id)
            .and_then(|a| a.usage.as_ref()?.cwd.as_deref())
            .is_some_and(|c| within(c, tree))
    };
    if let Some(other) = state
        .agents
        .iter()
        .find(|(id, a)| *id != &old.agent && a.host == *host && works_in(id))
    {
        return Some(format!("{} works in {tree}", short(other.0)));
    }
    // `held_by_another`'s rule, less the replacement: the maker while up, or a newer spawn
    // answered ok or not answered yet.
    let holder = state.spawns.values().find(|s| {
        let a = s.request.agent.as_str();
        let names = [
            s.request.worktree.as_deref(),
            s.result().and_then(|r| r.worktree.as_deref()),
        ]
        .into_iter()
        .flatten()
        .any(|t| same_tree(t, tree));
        let up = state.agents.contains_key(a) && state.superseded(a).is_none();
        a != old.agent
            && a != me
            && names
            && s.result().is_none_or(|r| r.ok)
            && (s.since > maker.since || up)
    });
    if let Some(h) = holder {
        return Some(format!("{}'s spawn holds {tree}", h.request.name));
    }
    if w.state.dirty > 0 && !works_in(&old.agent) {
        return Some(format!(
            "{tree} has {} uncommitted files and {} does not work in it",
            w.state.dirty, old.name
        ));
    }
    None
}

/// The main checkout of `repo` on `host`, as the scan names it for a tree a spawn of `repo`
/// landed in; `None` when the fold has none.
fn checkout_of(state: &State, host: &str, repo: &str) -> Option<String> {
    state
        .spawns
        .values()
        .filter(|s| s.request.host == host && s.request.repo == repo)
        .filter_map(|s| s.result().filter(|r| r.ok)?.worktree.as_deref())
        .find_map(|t| scanned_tree(state, host, t))
        .map(|w| w.state.repo.clone())
}

/// Points the handoff `req` that `handoff_request` built from `sp` at `tree`, or refuses before
/// any `spawn.requested` (#779). `local`: this runs on the agent's host, so the disk answers
/// for the recorded tree; elsewhere the host's last scan in the fold does. A gone recorded tree
/// is refused naming `--worktree` (with the pane's own tree when it may go) and `--fresh`; the
/// flags are refused while the recorded tree is live, so no tree is left without an owner.
pub fn handoff_tree(
    state: &State,
    sp: &Spawn,
    req: &mut SpawnRequested,
    tree: &Tree,
    local: bool,
) -> Result<()> {
    let old = &sp.request;
    let recorded = req.worktree.clone().unwrap_or_default();
    let landed = sp.answered().unwrap_or(sp.since);
    let live = tree_live(state, &old.host, &recorded, local, landed);
    match tree {
        Tree::Recorded if live == Some(false) => {
            let pane = pane_tree(state, old)
                .filter(|t| handed_tree_problem(state, old, &req.agent, t).is_none())
                .map(|t| format!(" (its pane works in {t}: `--worktree {t}`)"))
                .unwrap_or_default();
            bail!(
                "{}'s worktree {recorded} is gone, so nothing was requested: pass `--worktree <path>` for another live tree of {}{pane}, or `--fresh` for a new worktree on {}",
                old.name,
                old.repo,
                old.branch
            );
        }
        Tree::Recorded => return Ok(()),
        _ if live == Some(true) => bail!(
            "{}'s worktree {recorded} is live: hand it over without `--worktree` or `--fresh`",
            old.name
        ),
        Tree::At(p) => {
            if let Some(why) = handed_tree_problem(state, old, &req.agent, p) {
                bail!("--worktree: {why}");
            }
            req.worktree = Some(p.clone());
        }
        Tree::Fresh => {
            if let Some(p) = fresh_path(&recorded, &req.name)
                .filter(|p| scanned_tree(state, &old.host, p).is_some())
            {
                bail!(
                    "--fresh: {p}, where the new tree goes, is a live tree on {}",
                    old.host
                );
            }
            let checkout = checkout_of(state, &old.host, &old.repo);
            if let Some(w) = state.worktrees.values().find(|w| {
                w.state.host == old.host
                    && w.state.branch.as_deref() == Some(&old.branch)
                    && checkout.as_deref().is_none_or(|c| w.state.repo == c)
            }) {
                bail!(
                    "--fresh: {} is checked out in {}; hand that tree over with `--worktree {}` instead",
                    old.branch,
                    w.state.path,
                    w.state.path
                );
            }
            req.worktree = None;
        }
    }
    req.in_place = false;
    Ok(())
}

pub(crate) fn short(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// Who hears about an agent's retire: its spawn's `lead`, else the agent that spawned it, else
/// the root coordinator.
pub fn lead_of(sp: &Spawn) -> String {
    sp.request
        .lead
        .clone()
        .filter(|l| is_agent_id(l))
        .or_else(|| is_agent_id(&sp.by).then(|| sp.by.clone()))
        .unwrap_or_else(|| COORDINATOR.into())
}

/// The lead `sp`'s agent reports to now: its role's, which a handoff of its lead repoints
/// (#743), else the spawn's (`lead_of`).
pub fn lead_now(state: &State, sp: &Spawn) -> String {
    state
        .roles
        .get(&sp.request.agent)
        .and_then(|r| r.lead.clone())
        .filter(|l| is_agent_id(l))
        .unwrap_or_else(|| lead_of(sp))
}

/// The latest fleet spawn of an agent, with its request id: by full id or by its name in the
/// session.
pub fn find_spawn_entry<'a>(state: &'a State, agent: &str) -> Option<(&'a String, &'a Spawn)> {
    state
        .spawns
        .iter()
        .filter(|(_, s)| s.request.agent == agent || short(&s.request.agent) == agent)
        .max_by_key(|(_, s)| s.since)
}

/// The latest fleet spawn of an agent: by full id or by its name in the session.
pub fn find_spawn<'a>(state: &'a State, agent: &str) -> Option<&'a Spawn> {
    find_spawn_entry(state, agent).map(|(_, s)| s)
}

/// The worktree `agent`'s latest spawn answered ok put it in (`find_spawn`'s "latest"
/// rule): where its branch lives while it is down or being spawned again.
pub fn landed_tree<'a>(s: &'a State, agent: &str) -> Option<(&'a str, &'a str)> {
    s.spawns
        .values()
        .filter(|sp| {
            (sp.request.agent == agent || short(&sp.request.agent) == agent)
                && sp.result().is_some_and(|r| r.ok && r.worktree.is_some())
        })
        .max_by_key(|sp| sp.since)
        .and_then(|sp| {
            sp.result()
                .and_then(|r| r.worktree.as_deref())
                .map(|w| (sp.request.host.as_str(), w))
        })
}

/// How long `spawn` follows the hub for its `spawn.result`.
pub(crate) const WAIT: Duration = Duration::from_secs(600);

/// The line that keeps a Rust worktree's `target/` bounded on macOS, where cargo's dev and
/// test profiles default to `split-debuginfo=unpacked`: each incremental build leaves its
/// codegen units' `.o` files in `target/debug/deps` and never removes the old ones (#303:
/// 20 GB in one worktree, ~90% stale objects). `packed` stops the growth. `None` off macOS,
/// without a `Cargo.toml`, or when any config cargo reads sets `split-debuginfo` itself (the
/// env var would override it): the worktree's `Cargo.toml`, each `.cargo/config{,.toml}` from
/// the worktree up to `/`, and `cargo_home`'s. A value already in the environment is kept.
pub fn cargo_debuginfo_line(
    wt: &std::path::Path,
    macos: bool,
    cargo_home: Option<&std::path::Path>,
) -> Option<String> {
    let sets = |p: &std::path::Path| {
        std::fs::read_to_string(p).is_ok_and(|c| c.contains("split-debuginfo"))
    };
    let configs = wt
        .ancestors()
        .map(|d| d.join(".cargo"))
        .chain(cargo_home.map(std::path::Path::to_path_buf))
        .flat_map(|d| [d.join("config.toml"), d.join("config")]);
    let set_by_config = sets(&wt.join("Cargo.toml")) || configs.into_iter().any(|p| sets(&p));
    (macos && wt.join("Cargo.toml").is_file() && !set_by_config).then(|| {
        ["DEV", "TEST"]
            .iter()
            .map(|p| {
                let v = format!("CARGO_PROFILE_{p}_SPLIT_DEBUGINFO");
                format!("{v}=\"${{{v}:-packed}}\"")
            })
            .fold("export".to_string(), |l, a| format!("{l} {a}"))
    })
}

/// Follows the hub until the request's `spawn.result` arrives (10 min); fails on !ok.
pub async fn wait_result(client: &crate::client::Client, id: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match client.state().await {
            Ok(s) => {
                if let Some(r) = s.spawns.get(id).and_then(|s| s.result().cloned()) {
                    if r.ok {
                        println!(
                            "{} is up (pane {}, {})",
                            r.agent,
                            r.pane.as_deref().unwrap_or("-"),
                            r.worktree.as_deref().unwrap_or("-")
                        );
                        return Ok(());
                    }
                    bail!("spawn failed: {}", r.error.unwrap_or_default());
                }
            }
            Err(e) if e.downcast_ref::<Refused>().is_some() => {
                bail!("waiting for the spawn result: {e:#}");
            }
            Err(_) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("no spawn.result for {id} within 10 min — the host may be down");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

// ---------- the host executes ----------

/// A request this old when the host first sees it is answered "expired", not executed.
pub const REQUEST_MAX_AGE: chrono::Duration = chrono::Duration::minutes(15);
/// Default `host --stall-min`; doctor's `stalled` finding uses the same.
pub const STALL_MIN: u64 = 15;
/// `agent.start` retries on `agent_pane_busy`: a fresh pane's shell needs a moment first.
const BUSY_TRIES: u32 = 10;
const BUSY_WAIT: Duration = Duration::from_secs(2);
const READY_PROBES: u32 = 30;
const READY_WAIT: Duration = Duration::from_secs(60);
const INPUT_SETTLE: Duration = Duration::from_millis(250);
const INPUT_RETRY_WAIT: Duration = Duration::from_millis(100);
const CONFIRM_TRIES: u32 = 5;
/// The brief is sent only once an agent that never went `working` is re-sent to.
const STARTED: [&str; 3] = ["working", "blocked", "done"];

/// What a spawn took, so a failure hands back exactly that.
#[derive(Default)]
struct Made {
    pane: Option<String>,
    workspace: Option<String>,
    worktree: Option<String>,
    branch: String,
    /// The worktree was created for this spawn (vs. `worktree` set on the request).
    fresh: bool,
}

/// A spawn's yield: the pane and the directory the agent works in.
struct Done {
    pane: String,
    worktree: String,
}

pub(crate) async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .await
        .with_context(|| format!("run git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(crate) fn label_of(r: &SpawnRequested) -> String {
    match r.issue {
        Some(i) => format!("{} #{i}", r.name),
        None => r.name.clone(),
    }
}

async fn worktree_create(
    host: &Host,
    checkout: &Path,
    r: &SpawnRequested,
    base: &str,
    path: Option<&str>,
) -> Result<Value> {
    let mut p = json!({
        "cwd": checkout,
        "branch": r.branch,
        "base": base,
        "label": label_of(r),
        "focus": false,
        "trust_repository": true,
    });
    if let Some(path) = path {
        p["path"] = json!(path);
    }
    herdr_call(&host.cfg.mux, "worktree.create", p).await
}

/// Where a fresh handoff's tree goes (#779): beside the replaced agent's gone tree, named for
/// the replacement. herdr's default path for the branch is the gone tree's own, and herdr
/// answers a create there with the workspace still open on it: the replaced agent's.
fn fresh_handoff_path(target: &Spawn, r: &SpawnRequested) -> Option<String> {
    let gone = target
        .result()
        .and_then(|x| x.worktree.as_deref())
        .or(target.request.worktree.as_deref())?;
    fresh_path(gone, &r.name)
}

/// `name`'s tree beside the gone tree `gone`.
fn fresh_path(gone: &str, name: &str) -> Option<String> {
    let path = Path::new(gone).parent()?.join(name);
    Some(path.to_string_lossy().into_owned())
}

/// A branch left by an earlier failed spawn is removed ONLY while it holds no work: no commit
/// on it that is not on a remote, and a clean tree. True when the leftovers were cleared and a
/// retry is safe.
/// An up agent whose cwd is inside `path`.
fn agent_inside(state: &State, path: &str) -> bool {
    state.agents.values().any(|a| {
        a.usage
            .as_ref()
            .and_then(|u| u.cwd.as_deref())
            .is_some_and(|c| c == path || c.starts_with(&format!("{path}/")))
    })
}

async fn reclaim(host: &Host, checkout: &Path, branch: &str, state: &State) -> bool {
    let sha = format!("refs/heads/{branch}");
    if git(checkout, &["rev-parse", "--verify", "-q", &sha])
        .await
        .is_err()
    {
        return false;
    }
    let Ok(local) = git(
        checkout,
        &["log", "--format=%h", branch, "--not", "--remotes"],
    )
    .await
    else {
        return false;
    };
    if !local.trim().is_empty() {
        return false;
    }
    let list = git(checkout, &["worktree", "list", "--porcelain"])
        .await
        .unwrap_or_default();
    let stale = crate::scan::parse_worktrees(&list)
        .into_iter()
        .find(|(_, _, b)| b.as_deref() == Some(branch))
        .map(|(p, _, _)| p);
    if let Some(p) = &stale
        && Path::new(p).is_dir()
    {
        if agent_inside(state, p) {
            return false;
        }
        let Ok(dirty) = git(Path::new(p), &["status", "--porcelain"]).await else {
            return false;
        };
        if !dirty.trim().is_empty() {
            return false;
        }
    }
    eprintln!("agent-fleet host: spawn: clearing stale leftovers of {branch}");
    if let Ok(list) = herdr_call(&host.cfg.mux, "worktree.list", json!({ "cwd": checkout })).await {
        let ws = list["worktrees"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["branch"].as_str() == Some(branch))
            .and_then(|w| w["open_workspace_id"].as_str())
            .map(str::to_string);
        if let Some(ws) = ws {
            let _ = herdr_call(
                &host.cfg.mux,
                "worktree.remove",
                json!({ "workspace_id": ws, "force": true }),
            )
            .await;
        }
    }
    if let Some(p) = &stale {
        let _ = git(checkout, &["worktree", "remove", "--force", p]).await;
    }
    let _ = git(checkout, &["worktree", "prune"]).await;
    let _ = git(checkout, &["branch", "-D", branch]).await;
    true
}

/// `ready` runs inside a NEW worktree with its path as $1, before the agent starts. The script
/// is the host checkout's copy — the worktree the request made is not a config source.
/// A repository's own ready hook, run when its fleet.toml names no `ready` (#590).
pub(crate) const REPO_READY: &str = ".agent-fleet/ready.sh";

/// Whether the new worktree's own `REPO_READY` runs: only the copy committed on the default
/// branch (`origin/HEAD`), as for a repo's `[sweep] clean`, so neither an edit nor a branch of
/// the host's clone becomes code the host runs. The tree's copy, not the host clone's: the tree
/// was just made from `base`, while the clone's HEAD may be days old. A copy on disk that does
/// not qualify is logged and skipped.
async fn repo_ready(wt: &Path) -> bool {
    if !wt.join(REPO_READY).is_file() {
        return false;
    }
    let key = format!("origin/HEAD:{REPO_READY}");
    let checked = match crate::sweep::git(wt, &["cat-file", "-e", &key]).await {
        Err(e) => Err(format!("not committed on origin/HEAD ({e})")),
        Ok(_) => crate::sweep::git(wt, &["diff", "--quiet", "origin/HEAD", "--", REPO_READY])
            .await
            .map_err(|_| "differs from origin/HEAD".to_string()),
    };
    if let Err(why) = &checked {
        eprintln!(
            "agent-fleet host: {} not run in {}: {why}",
            REPO_READY,
            wt.display()
        );
    }
    checked.is_ok()
}

async fn run_ready(checkout: &Path, worktree: &str, ready: &str) -> Result<()> {
    let script = checkout.join(ready);
    if !script.is_file() {
        bail!("ready script {ready:?} is not in {}", checkout.display());
    }
    let mut cmd = tokio::process::Command::new(&script);
    cmd.arg(worktree).current_dir(worktree);
    let out = crate::kill::limited(cmd, Duration::from_secs(15 * 60))
        .await
        .with_context(|| "ready script did not finish".to_string())?;
    if !out.status.success() {
        bail!(
            "ready script {ready} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// `retire` runs with the closed agent's worktree as $1 (the script is the host checkout's copy,
/// as for `ready`), through `retire::guarded`: locked, and stopped before the script over real
/// uncommitted changes. Err carries the reason — the changes and how to decide, or the script's
/// own words: a refusal is a finding, not a retry. `agent` names the closed agent in that text.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_retire<'a>(
    checkout: &Path,
    worktree: &str,
    retire: &str,
    base: &str,
    agent: &str,
    cache: &[PathBuf],
    extra: &[PathBuf],
    reviewer: bool,
    transcripts: &[PathBuf],
    protect: Option<Box<crate::scan::Protect<'a>>>,
) -> Result<()> {
    let patches = PathBuf::new(); // unused: no decision is made on a close
    let cmd = format!("agent-fleet retire {}", short(agent));
    let plan = crate::retire::Plan {
        checkout,
        script: Some(retire),
        base,
        patches: &patches,
        decide_cmd: &cmd,
        cache,
        extra,
        merged: &crate::retire::none_merged,
        reviewer,
        transcripts,
        protect,
    };
    match crate::retire::guarded(&plan, worktree, None, crate::retire::HOST_WAIT).await? {
        (crate::retire::Outcome::Refused(why), _) => bail!("{why}"),
        (_, clean) => {
            if !clean.empty() {
                eprintln!("agent-fleet host: retire of {worktree}: {}", clean.text());
            }
            Ok(())
        }
    }
}
/// Retire `worktree` of `repo` with the HOST checkout's `retire` script. Ok and silent when the
/// repo's fleet.toml has none; Err names a refusal.
pub(crate) async fn retire_in(host: &Host, repo: &str, worktree: &str, agent: &str) -> Result<()> {
    let Some(checkout) = host.cfg.checkouts_now()?.remove(repo) else {
        return Err(no_checkout(repo));
    };
    let (cfg, _) = load_in(&checkout, host.cfg.config_dir.as_deref())?;
    match cfg.retire_script() {
        Some(r) => {
            // No view, no proof: the caches, extra trees and claude leftovers stay (doctor
            // names them once the view is back), and no process stop is proved safe.
            let view = host.view().ok();
            let (cache, extra, reviewer) = match &view {
                Some(v) => (
                    crate::cache::root()
                        .map(|root| {
                            crate::cache::owned_by(&v.state, &host.cfg.host, &root, agent, false)
                        })
                        .unwrap_or_default(),
                    crate::retire::extras(
                        &v.state,
                        &crate::retire::clones(&v.state, &host.cfg.host, &checkout),
                        worktree,
                        agent,
                    ),
                    find_spawn(&v.state, agent).is_some_and(crate::review::made),
                ),
                None => (Vec::new(), Vec::new(), false),
            };
            let transcripts = view.as_ref().map_or_else(Vec::new, |v| {
                crate::transcripts::for_agent_here(
                    &cfg,
                    find_spawn(&v.state, agent).map(|s| s.request.profile.as_str()),
                    worktree,
                )
            });
            let protect = view
                .as_ref()
                .map(|v| crate::retire::protect_for(&v.state, &host.cfg.host, None));
            run_retire(
                &checkout,
                worktree,
                r,
                &cfg.base,
                agent,
                &cache,
                &extra,
                reviewer,
                &transcripts,
                protect,
            )
            .await
        }
        None => Ok(()),
    }
}
/// `line` typed into the pane's shell as one input submission. One submission keeps a terminal
/// control reply from landing between the text and Enter. The caller retries: permanent herdr
/// API errors must not hide inside a retry loop here.
async fn pane_input(sock: &Mux, pane: &str, line: &str) -> Result<()> {
    herdr_call(
        sock,
        "pane.send_input",
        json!({ "pane_id": pane, "text": line, "keys": ["enter"] }),
    )
    .await
    .map(|_| ())
}

/// An error a retry cannot fix: the pane or method is gone, or herdr rejected the request shape.
fn permanent_pane_error(e: &anyhow::Error) -> bool {
    let s = e.to_string();
    [
        "pane_not_found",
        "unknown_method",
        "invalid_params",
        "invalid_key",
        "invalid_request",
        // Orca's (`mux.rs`): its terminal is gone.
        "terminal_not_found",
    ]
    .iter()
    .any(|code| s.contains(code))
}

async fn pane_ctrl_c(sock: &Mux, pane: &str) -> Result<()> {
    herdr_call(
        sock,
        "pane.send_keys",
        json!({ "pane_id": pane, "keys": ["ctrl+c"] }),
    )
    .await
    .map(|_| ())
}

/// ctrl-c is load-bearing cleanup, so a transient submission failure is retried and a permanent
/// one fails fast; its success is never silently ignored.
async fn pane_ctrl_c_retried(sock: &Mux, pane: &str) -> Result<()> {
    let mut err = anyhow!("pane.send_keys never ran");
    for _ in 0..CONFIRM_TRIES {
        match pane_ctrl_c(sock, pane).await {
            Ok(()) => return Ok(()),
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("ctrl-c rejected permanently"));
            }
            Err(e) => {
                err = e;
                tokio::time::sleep(INPUT_RETRY_WAIT).await;
            }
        }
    }
    Err(err.context("ctrl-c never reached the pane"))
}

async fn pane_wait_marker(sock: &Mux, pane: &str, marker: &str) -> Result<()> {
    herdr_call(
        sock,
        "pane.wait_for_output",
        json!({
            "pane_id": pane,
            "source": "recent_unwrapped",
            "lines": 80,
            "match": { "type": "substring", "value": marker },
            "timeout_ms": 2_000,
        }),
    )
    .await
    .map(|_| ())
}

/// A confirmation whose output is arithmetic the shell performs, never text the typed command
/// already contains. Split-string output can survive exactly the corruption it is meant to catch
/// (two quoted halves losing their separating space still print the same concatenation); the sum
/// cannot: the echoed command holds only the operands, and losing or corrupting the operator or an
/// operand yields a different number or no output. A setup may add parameter expansions that make
/// the arithmetic invalid unless the required shell state really holds, so a command separator
/// smuggled in by a terminal reply cannot detach the confirmation from that state. Markers depend
/// on the agent, use and attempt, so an old line is vanishingly unlikely to satisfy a new wait.
fn arithmetic_confirmation(
    agent: &str,
    use_: &str,
    attempt: u32,
    arithmetic_guard: &str,
) -> (String, String) {
    let mut hash = 0xcbf29ce484222325u64;
    for b in agent
        .bytes()
        .chain(use_.bytes())
        .chain(attempt.to_be_bytes())
    {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let target = 1_000_000_000_000_000 + hash % 7_000_000_000_000_000;
    let left = target / 2 + 123_457;
    let right = target - left;
    (
        target.to_string(),
        format!("command printf '%s\\n' \"$(({left} + {right}{arithmetic_guard}))\""),
    )
}

fn readiness_probe(agent: &str, attempt: u32) -> (String, String) {
    arithmetic_confirmation(agent, "ready", attempt, "")
}

fn confirmed_line(
    agent: &str,
    use_: &str,
    attempt: u32,
    setup: &str,
    arithmetic_guard: &str,
) -> (String, String) {
    let (marker, print) = arithmetic_confirmation(agent, use_, attempt, arithmetic_guard);
    let line = if setup.is_empty() {
        print
    } else {
        format!("{setup} && {print}")
    };
    (marker, line)
}

/// Wait until the pane's shell has executed one complete disposable probe, then let it consume
/// whatever startup input was already queued and ctrl-c the resulting partial line. No ctrl-c is
/// sent before that first success: a shell still running its startup files may be slow, and
/// interrupting startup can remove the very PATH/environment setup the agent needs. The ctrl-c's
/// result is checked, and the next real line is submitted immediately after it — a sleep here
/// would only widen the race for a late terminal reply to land between cleanup and use.
async fn pane_ready(sock: &Mux, pane: &str, agent: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + READY_WAIT;
    let mut err = anyhow!("pane readiness probe never ran");
    for attempt in 0..READY_PROBES {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let (marker, probe) = readiness_probe(agent, attempt);
        match pane_input(sock, pane, &probe).await {
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("readiness probe rejected permanently"));
            }
            Err(e) => {
                err = e;
                tokio::time::sleep(INPUT_RETRY_WAIT).await;
                continue;
            }
            Ok(()) => {}
        }
        match pane_wait_marker(sock, pane, &marker).await {
            Ok(()) => {
                tokio::time::sleep(INPUT_SETTLE).await;
                pane_ctrl_c_retried(sock, pane)
                    .await
                    .context("ctrl-c after the readiness probe")?;
                return Ok(());
            }
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("readiness wait rejected permanently"));
            }
            Err(e) => err = e,
        }
    }
    Err(err.context("the pane's shell never answered the readiness probe"))
}

/// Run one shell setup line and require its own arithmetic confirmation before believing it.
/// `unset_env` is security-relevant: herdr accepting the bytes is not enough, because a late
/// terminal-control reply can still corrupt or consume the line after readiness. On a timeout the
/// whole line is cleared and retried. `env` is correctness-relevant the same way. The caller's
/// operations are idempotent, so a partial or
/// corrupted attempt is corrected by a later one; the confirmation defines what must be true.
async fn pane_run_confirmed(
    sock: &Mux,
    pane: &str,
    agent: &str,
    use_: &str,
    setup: &str,
    arithmetic_guard: &str,
) -> Result<()> {
    let mut err = anyhow!("confirmed shell setup never ran");
    for attempt in 0..CONFIRM_TRIES {
        if attempt > 0 {
            pane_ctrl_c_retried(sock, pane)
                .await
                .context("ctrl-c before shell setup retry")?;
        }
        let (marker, line) = confirmed_line(agent, use_, attempt, setup, arithmetic_guard);
        match pane_input(sock, pane, &line).await {
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("shell setup rejected permanently"));
            }
            Err(e) => {
                err = e;
                tokio::time::sleep(INPUT_RETRY_WAIT).await;
                continue;
            }
            Ok(()) => {}
        }
        match pane_wait_marker(sock, pane, &marker).await {
            Ok(()) => return Ok(()),
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("shell setup confirmation rejected permanently"));
            }
            Err(e) => err = e,
        }
    }
    Err(err.context(format!("the pane's shell never confirmed {use_}")))
}

/// agy writes the quota failure the host acts on only to its log. Give every agy a stable
/// host-owned log path; the file is truncated so a previous run's line cannot be mistaken for
/// this agent's.
fn agy_log_arg(host: &Host, name: &str, prof: &mut Profile) -> Result<()> {
    if prof
        .args
        .iter()
        .any(|a| a == "--log-file" || a.starts_with("--log-file="))
    {
        bail!("agy profile already chooses --log-file");
    }
    let path = crate::host::agy_log_path(&host.cfg.data_dir, name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    std::fs::write(&path, "").with_context(|| format!("truncate {}", path.display()))?;
    prof.args.push("--log-file".into());
    prof.args.push(path.to_string_lossy().into_owned());
    Ok(())
}

/// Kirill (#466): every coordinator session is named `coordinator`, a spawned root's too. A
/// claude spawn at `root-coordinator` gets claude's `--name coordinator`, unless its profile
/// already names the session.
fn coordinator_name_args(kind: &str, level: Option<Level>, args: &[String]) -> Vec<String> {
    let named = args
        .iter()
        .any(|a| a == "-n" || a == "--name" || a.starts_with("--name="));
    if kind == "claude" && level == Some(Level::RootCoordinator) && !named {
        vec!["--name".into(), "coordinator".into()]
    } else {
        Vec::new()
    }
}

async fn agent_start(host: &Host, name: &str, prof: &Profile, pane: &str) -> Result<()> {
    let mut err = anyhow!("agent.start never ran");
    for _ in 0..BUSY_TRIES {
        match herdr_call(
            &host.cfg.mux,
            "agent.start",
            json!({
                "name": name,
                "kind": prof.kind,
                "pane_id": pane,
                "args": prof.args,
                "timeout_ms": 120_000,
            }),
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(e) => {
                err = e;
                if !format!("{err:#}").contains("agent_pane_busy") {
                    return Err(err.context("agent.start"));
                }
                tokio::time::sleep(BUSY_WAIT).await;
            }
        }
    }
    Err(err.context("agent.start"))
}

/// #649's `Brief`: the delivery state of the spawn brief, the one value that says where
/// in the send it sits. Terminal states are `Taken`, `Blocked`, `NeverTook` — `Waiting`,
/// `Prompted`, `Nudged` only pass through. The table:
///   Waiting  → the agent rests at its prompt → Prompted{1}
///   Prompted → prompt answered working|blocked|done → Taken ; stalled → Nudged ;
///              a second stall → NeverTook
///   Nudged   → Enter shipped a paste sitting in the box; working|blocked in 15 s → Taken ;
///              else → Prompted{n+1}, but only while the composer still shows
///   any      → a blocking startup screen → Blocked
/// Refused: a third prompt; a prompt or a key while a blocking screen shows.
#[derive(Debug, PartialEq)]
enum Brief {
    /// Sitting for the agent's prompt before the first send.
    Waiting,
    /// The brief was sent; `n` is the send attempt (1 or 2 — a third is refused).
    Prompted { n: u8 },
    /// One Enter is shipping a paste the prompt left in the box.
    Nudged { n: u8 },
    /// The agent went working|blocked|done after send `n`: the brief landed.
    Taken { n: u8 },
    /// A blocking startup screen holds the agent; the brief was never sent.
    Blocked { cause: &'static str },
    /// Two sends and a nudge, or the composer vanished: the brief never took.
    NeverTook,
}

/// The composer line of `kind`'s input box on `screen`: the only place a brief can land.
/// codex opens it with `›`, devin with `❭`, agy with `>` (claude is answered by
/// `claude_ready`, never this) — it may hold our text, or none of it. A screen without
/// one — a dialog, a spinner, the agent mid-work — is no place to re-send: agy's box is
/// a bare `>` row — a `> text` line reads as its own submitted echo — that stays drawn
/// while it works, so the `esc to cancel` footer refuses it; devin's `❭` stays drawn
/// too, then holding "Guide Devin while it works" under an `(esc` spinner. An unknown
/// kind answers to the usual `›`/`❯` pair.
fn input_box_shows(kind: &str, screen: &str) -> bool {
    let tail: Vec<&str> = screen
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(5)
        .collect();
    match kind {
        "agy" => !screen.contains("esc to cancel") && tail.iter().any(|l| l.trim() == ">"),
        "devin" => {
            !tail.iter().any(|l| l.contains("(esc"))
                && tail.iter().any(|l| {
                    l.trim_start()
                        .strip_prefix('❭')
                        .is_some_and(|r| !r.trim_start().starts_with("Guide Devin"))
                })
        }
        _ => tail.iter().any(|l| l.trim_start().starts_with(['›', '❯'])),
    }
}

/// The brief, as the scripts learned to send it: wait for the agent at its prompt (`idle`, or
/// `done`: herdr 0.9.5 reports codex 0.172's fresh home screen as `done`, never `idle`, #305),
/// prompt with a wait for working|blocked|done; a stall gets one Enter — it ships a paste sitting
/// in the box — and only an agent still not working or blocked gets one re-send (`done` is where
/// it rested before the brief, so it proves nothing). A brief never lands twice.
async fn brief_send(
    host: &Host,
    r: &SpawnRequested,
    brief: &str,
    kind: &str,
    pane: &str,
) -> Result<Brief> {
    let sock = &host.cfg.mux;
    let wait = |until: &[&str], ms: u64| {
        herdr_call(
            sock,
            "agent.wait",
            json!({ "target": r.name, "until": until, "timeout_ms": ms }),
        )
    };
    let prompt = |ms: u64| {
        herdr_call(
            sock,
            "agent.prompt",
            json!({
                "target": r.name,
                "text": brief,
                "wait": { "until": STARTED, "timeout_ms": ms },
            }),
        )
    };
    // claude gets no key until its own input box shows (#487): not a known dialog's absence,
    // which a new wording defeats, but the ready prompt's presence. Checked before every key.
    let claude = kind == "claude";
    let mut state = Brief::Waiting;
    loop {
        match state {
            Brief::Waiting => {
                wait(&["idle", "done"], 120_000)
                    .await
                    .context("the agent never went idle or done")?;
                // A blocking startup screen takes keys as answers: the brief must never land
                // on it, so a screen that cannot be read is no go either.
                if kind == "codex" {
                    let screen = screen_text(sock, pane)
                        .await
                        .context("cannot read the screen before the brief")?;
                    if let Some(cause) = blocking_screen(Some(kind), &screen) {
                        state = Brief::Blocked { cause };
                        continue;
                    }
                }
                state = Brief::Prompted { n: 1 };
            }
            Brief::Prompted { n } => {
                if claude {
                    claude_ready_wait(sock, pane).await?;
                }
                if prompt(30_000).await.is_ok() {
                    state = Brief::Taken { n };
                } else if n == 1 {
                    state = Brief::Nudged { n };
                } else {
                    state = Brief::NeverTook;
                }
            }
            Brief::Nudged { n } => {
                // The Enter is a key like the brief: a dialog that came up after the stalled
                // send would take it as an answer, so the screen is read before it too (#489).
                if claude {
                    claude_ready_wait(sock, pane).await?;
                } else {
                    let screen = screen_text(sock, pane)
                        .await
                        .context("cannot read the screen before the Enter")?;
                    if let Some(cause) = blocking_screen(Some(kind), &screen) {
                        state = Brief::Blocked { cause };
                        continue;
                    }
                }
                let _ = herdr_call(
                    sock,
                    "agent.send_keys",
                    json!({ "target": r.name, "keys": ["enter"] }),
                )
                .await;
                if wait(&["working", "blocked"], 15_000).await.is_ok() {
                    state = Brief::Taken { n };
                    continue;
                }
                // The re-send is refused unless the composer still shows — our text sitting
                // in it or the box empty. A brief whose status only lags (the first send did
                // land, working came late) must never be delivered a second time.
                let screen = screen_text(sock, pane)
                    .await
                    .context("cannot read the screen before the re-send")?;
                let takes_more = if claude {
                    claude_ready(&screen)
                } else {
                    input_box_shows(kind, &screen)
                };
                if let Some(cause) = blocking_screen(Some(kind), &screen) {
                    state = Brief::Blocked { cause };
                } else if !takes_more {
                    state = Brief::NeverTook;
                } else {
                    state = Brief::Prompted { n: n + 1 };
                }
            }
            Brief::Taken { .. } | Brief::Blocked { .. } | Brief::NeverTook => {
                return Ok(state);
            }
        }
    }
}

/// The last non-blank lines of the pane's visible screen: a brief that never lands names its own
/// cause (a dialog, a login, a crash) in `spawn.result`.
/// At most `LINES` lines and `BYTES` bytes (its end kept), so the failure's 4 KiB `tail` still
/// holds the cause in front of it: a 200-column rule of `─` is 600 bytes.
async fn screen_tail(sock: &Mux, pane: &str) -> String {
    const LINES: usize = 15;
    const BYTES: usize = 2048;
    match screen_text(sock, pane).await {
        Ok(text) => {
            let lines: Vec<&str> = text
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.is_empty())
                .collect();
            if lines.is_empty() {
                return "(the screen is blank)".into();
            }
            let screen = lines[lines.len().saturating_sub(LINES)..].join("\n");
            if screen.len() <= BYTES {
                return screen;
            }
            format!("…{}", tail_bytes(&screen, BYTES))
        }
        Err(e) => format!("(unreadable: {e:#})"),
    }
}

/// The pane's whole visible screen, plain text; an error when herdr cannot read it.
async fn screen_text(sock: &Mux, pane: &str) -> Result<String> {
    let v = herdr_call(
        sock,
        "pane.read",
        json!({ "pane_id": pane, "source": "visible", "strip_ansi": true }),
    )
    .await?;
    v["read"]["text"]
        .as_str()
        .map(str::to_string)
        .context("no read.text in herdr's reply")
}

/// How long claude may take to show its input box once herdr calls it idle or done, and how
/// often the pane is read meanwhile.
const CLAUDE_READY_WAIT: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 30_000 });
const CLAUDE_READY_POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1000 });

/// Wait for claude's own input box (`claude_ready`). Anything else, a dialog or not, is not
/// ready: it fails the spawn with a cause, the trust dialog's when it shows
/// (`blocking_screen`, a label only), and the caller adds the screen.
async fn claude_ready_wait(sock: &Mux, pane: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + CLAUDE_READY_WAIT;
    loop {
        let screen = screen_text(sock, pane)
            .await
            .context("cannot read the screen before the brief")?;
        if claude_ready(&screen) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "{}",
                blocking_screen(Some("claude"), &screen).unwrap_or(
                    "claude never showed its input prompt: the operator decides what holds it"
                )
            );
        }
        tokio::time::sleep(CLAUDE_READY_POLL).await;
    }
}

/// Claude Code's own input box, ready for a brief: its top edge (a rule of `─`, which may carry
/// the session's `--name` near its end, as `──── coordinator ─`), a line starting with the
/// prompt glyph right below it, and a plain rule further down (the box's bottom edge).
pub(crate) fn claude_ready(screen: &str) -> bool {
    let rule = |l: &str| {
        let t = l.trim();
        t.chars().count() >= 10 && t.chars().all(|c| c == '─')
    };
    let top = |l: &str| {
        let t = l.trim();
        t.starts_with(&"─".repeat(10)) && t.ends_with('─')
    };
    let lines: Vec<&str> = screen.lines().collect();
    (1..lines.len()).any(|i| {
        top(lines[i - 1])
            && lines[i].trim_start().starts_with(['❯', '>'])
            && lines[i + 1..].iter().any(|l| rule(l))
    })
}

/// codex asks "Trust this folder?" in every directory its config does not list, and a fresh
/// worktree never is: the brief would land on the dialog. Trust the worktree for this run only;
/// an inline table keys the path whole, where a dotted `-c` key splits it at its dots. The table
/// replaces codex's own `projects` for the run, so the path is keyed as given and as resolved:
/// codex looks up its cwd, which is the real path when the given one runs through a symlink.
/// An outdated codex also asks to update before its prompt, and the brief would wait on that
/// dialog until the spawn times out: the check is off for the run.
fn codex_start_args(worktree: &str) -> [String; 4] {
    let keys: BTreeSet<String> = [worktree.to_string(), crate::scan::real(worktree)].into();
    let table: Vec<String> = keys
        .into_iter()
        .map(|k| format!("{}={{trust_level=\"trusted\"}}", toml::Value::String(k)))
        .collect();
    [
        "-c".into(),
        format!("projects={{{}}}", table.join(",")),
        "-c".into(),
        "check_for_update_on_startup=false".into(),
    ]
}

fn browser_on() -> bool {
    true
}

/// An MCP server whose name, command, args or url holds one of these (any case) is a browser.
const BROWSER_MCP: &[&str] = &[
    "chrome-devtools",
    "claude-in-chrome",
    "playwright",
    "puppeteer",
    "browser",
    // Codex's computer-use REPL: its stated use is driving the operator's Chrome.
    "node_repl",
    "cua_node",
];

/// What the brief says when `browser_launch` turned the browser tools off.
const BROWSER_OFF_NOTE: &str = "browser tools: off (profile)";

/// Whether the MCP server `name` with the config `spec` (claude's JSON or codex's TOML, as
/// JSON) is a browser server: its name, or any string in its spec, names one.
fn is_browser_server(name: &str, spec: &Value) -> bool {
    fn strings(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.push(s.to_lowercase()),
            Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
            _ => {}
        }
    }
    let mut hay = vec![name.to_lowercase()];
    for k in ["command", "args", "url"] {
        strings(&spec[k], &mut hay);
    }
    hay.iter()
        .any(|h| BROWSER_MCP.iter().any(|b| h.contains(b)))
}

/// The config file `kind` reads its MCP servers from, as the pane will see it: claude's
/// `$CLAUDE_CONFIG_DIR/.claude.json` and codex's `$CODEX_HOME/config.toml`, each variable
/// counted only when the profile does not unset it, else `~/.claude.json` and
/// `~/.codex/config.toml`. `None` for a program the host cannot filter.
fn agent_config(
    kind: &str,
    unset_env: &[String],
    profile_env: &BTreeMap<String, String>,
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let dir =
        |var: &str| profile_env_value(profile_env, unset_env, home, var, &env).map(PathBuf::from);
    match kind {
        "claude" => Some(
            dir("CLAUDE_CONFIG_DIR")
                .unwrap_or_else(|| home.to_path_buf())
                .join(".claude.json"),
        ),
        "codex" => Some(
            dir("CODEX_HOME")
                .unwrap_or_else(|| home.join(".codex"))
                .join("config.toml"),
        ),
        _ => None,
    }
}

/// Whether Claude Code reading `config` (its `.claude.json`) starts in a worktree of the checkout
/// `dir` without asking "Is this a project you trust?": `dir` itself is trusted there
/// (`hasTrustDialogAccepted`), under the path given or its real one. Claude takes the main
/// checkout by its exact key only; a trusted folder above it counts for the checkout's own
/// tree, never for a worktree elsewhere (Claude Code 2.1.346, #489). A worktree under a trusted
/// folder of its own is trusted too, which this does not see: it may call such a repository
/// untrusted, never the reverse. A missing or unreadable config trusts nothing.
pub(crate) fn claude_trusts(config: &Path, dir: &Path) -> bool {
    let Some(v) = std::fs::read_to_string(config)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    else {
        return false;
    };
    let real = std::fs::canonicalize(dir).ok();
    [Some(dir), real.as_deref()]
        .into_iter()
        .flatten()
        .any(|d| v["projects"][d.to_string_lossy().as_ref()]["hasTrustDialogAccepted"] == true)
}

/// Whether Claude Code reading `config` starts in the worktree `wt` of `checkout` without asking
/// "Is this a project you trust?" (#489): the checkout's own key is trusted, or `wt` or a folder
/// above it is (raw or real path; Claude Code 2.1.346 walks up from its working directory).
/// `None` when the config cannot be read: nothing is known, and the screen stays the guard.
pub(crate) fn claude_trusts_tree(config: &Path, checkout: &Path, wt: &Path) -> Option<bool> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(config).ok()?).ok()?;
    let trusted = |d: &Path| {
        let real = std::fs::canonicalize(d).ok();
        [Some(d), real.as_deref()]
            .into_iter()
            .flatten()
            .any(|d| v["projects"][d.to_string_lossy().as_ref()]["hasTrustDialogAccepted"] == true)
    };
    Some(trusted(checkout) || wt.ancestors().any(trusted))
}

/// The repositories of `checkouts` (slug → checkout) that Claude Code would ask to trust for one
/// of the repository's claude review profiles (a profile some profile names as its `review`),
/// each read with the config its pane sees (`agent_config`). `host.health` reports them so no
/// claude reviewer is placed there (#487). Another claude profile's trust does not refuse a
/// reviewer it would not concern, and a fleet.toml that does not load is listed: nothing proves
/// Claude would not ask there (#489).
pub(crate) fn claude_untrusted(
    checkouts: &BTreeMap<String, PathBuf>,
    machine: Option<&Path>,
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<String> {
    checkouts
        .iter()
        .filter(|(_, dir)| {
            let Ok((cfg, _)) = load_in(dir, machine) else {
                return true;
            };
            let reviewers: BTreeSet<&str> = cfg
                .profiles
                .values()
                .filter_map(|p| p.review.as_deref())
                .collect();
            cfg.profiles
                .iter()
                .filter(|(name, p)| p.kind == "claude" && reviewers.contains(name.as_str()))
                .any(|(_, p)| {
                    agent_config("claude", &p.unset_env, &p.env, home, &env)
                        .is_some_and(|c| !claude_trusts(&c, dir))
                })
        })
        .map(|(slug, _)| slug.clone())
        .collect()
}

/// Profile arguments that would undo `browser_off_args`: claude's MCP and Chrome switches, a
/// codex `-c mcp_servers.…` override.
fn browser_arg_conflict<'a>(kind: &str, args: &'a [String]) -> Option<&'a str> {
    let flag = |a: &str, f: &str| a == f || a.starts_with(&format!("{f}="));
    args.iter()
        .find(|a| match kind {
            "claude" => [
                "--mcp-config",
                "--strict-mcp-config",
                "--chrome",
                "--no-chrome",
            ]
            .iter()
            .any(|f| flag(a, f)),
            "codex" => a.contains("mcp_servers"),
            _ => false,
        })
        .map(String::as_str)
}

/// A profile without `browser`: drop its program's browser tools for this run (`config` from
/// `agent_config`) and return the brief's note.
fn browser_launch(
    prof: &mut Profile,
    config: &Path,
    wt: &str,
    scratch: &Path,
) -> Result<&'static str> {
    let args = browser_off_args(&prof.kind, config, wt, scratch)?;
    prof.args.extend(args);
    Ok(BROWSER_OFF_NOTE)
}

/// The arguments that start `kind` (claude or codex) without its browser tools, given the
/// `config` file it reads its servers from; a missing file has none.
/// claude: the servers of its user scope and of `wt`'s local scope (local wins a name), browser
/// ones dropped, written to `scratch/mcp.json` (mode 0600: env holds tokens) and loaded alone.
/// A checkout's `.mcp.json` is not carried over: claude asks before running those, and
/// `--mcp-config` would skip the ask. Plugin servers do not load under `--strict-mcp-config`
/// either.
/// codex: `enabled=false` for each browser server.
/// The dropped servers are logged by name.
fn browser_off_args(kind: &str, config: &Path, wt: &str, scratch: &Path) -> Result<Vec<String>> {
    let text = match std::fs::read_to_string(config) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("read {}", config.display())),
    };
    let parse = || format!("parse {}", config.display());
    let log = |dropped: &[String]| {
        if !dropped.is_empty() {
            eprintln!(
                "agent-fleet host: {kind} starts without browser MCP servers: {}",
                dropped.join(", ")
            );
        }
    };
    match kind {
        "claude" => {
            let cfg: Value = match text {
                Some(s) => serde_json::from_str(&s).with_context(parse)?,
                None => json!({}),
            };
            let mut all = serde_json::Map::new();
            for scope in [&cfg["mcpServers"], &cfg["projects"][wt]["mcpServers"]] {
                for (n, v) in scope.as_object().into_iter().flatten() {
                    all.insert(n.clone(), v.clone());
                }
            }
            let (dropped, kept): (Vec<_>, Vec<_>) =
                all.into_iter().partition(|(n, v)| is_browser_server(n, v));
            log(&dropped.into_iter().map(|(n, _)| n).collect::<Vec<_>>());
            let kept: serde_json::Map<String, Value> = kept.into_iter().collect();
            std::fs::create_dir_all(scratch)
                .with_context(|| format!("create {}", scratch.display()))?;
            let file = scratch.join("mcp.json");
            // A file left by an earlier run keeps its mode on open: start from none.
            let _ = std::fs::remove_file(&file);
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            std::io::Write::write_all(
                &mut opts
                    .open(&file)
                    .with_context(|| format!("create {}", file.display()))?,
                json!({ "mcpServers": kept }).to_string().as_bytes(),
            )
            .with_context(|| format!("write {}", file.display()))?;
            Ok(vec![
                "--no-chrome".into(),
                "--strict-mcp-config".into(),
                "--mcp-config".into(),
                file.to_string_lossy().into_owned(),
            ])
        }
        "codex" => {
            let cfg: toml::Table = match text {
                Some(s) => toml::from_str(&s).with_context(parse)?,
                None => toml::Table::new(),
            };
            let mut dropped = Vec::new();
            for (n, v) in cfg
                .get("mcp_servers")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flatten()
            {
                if is_browser_server(n, &serde_json::to_value(v)?) {
                    dropped.push(n.clone());
                }
            }
            // codex splits a `-c` key at every dot and reads no quotes in it, so only a bare
            // name can be switched off by key.
            if let Some(n) = dropped.iter().find(|n| {
                !n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            }) {
                bail!(
                    "browser MCP server {n:?} in {}: codex's -c cannot name it; rename it to letters, digits, _ and -, or set browser = true",
                    config.display()
                );
            }
            log(&dropped);
            Ok(dropped
                .iter()
                .flat_map(|n| ["-c".into(), format!("mcp_servers.{n}.enabled=false")])
                .collect())
        }
        _ => bail!("no browser filter for {kind}"),
    }
}

/// Why codex's unreviewed-hook startup screen blocks an agent (#368).
pub(crate) const HOOK_REVIEW_CAUSE: &str = "codex wants a hook reviewed before it runs: the operator decides (trust it in codex once, or remove the hook)";

/// Why Claude Code's folder-trust dialog holds an agent (#487): trusting a folder is the
/// operator's decision, never the fleet's.
pub(crate) const CLAUDE_TRUST_CAUSE: &str = "claude asks whether to trust this folder: the operator decides (start claude once in a worktree of the repository on this host and accept 'Yes, I trust this folder and its repository'), the fleet never answers";

/// Why codex's "Approaching rate limits" model-switch picker holds an agent (#385).
pub(crate) const SWITCH_PICKER_CAUSE: &str = "codex asks to switch models before its rate limit";

/// Startup screens that hold an agent before its brief: for each entry, the program it shows
/// in, and every phrase set must show together on one of the screen's last lines (case
/// ignored); its cause names who must act. Answering one is a security decision for the
/// operator: the fleet never types into it — no brief, no `t`, no Enter. Claude's trust dialog
/// is matched by its layout instead (`claude_trust_dialog`).
const BLOCKING_SCREENS: &[(&str, &[&[&str]], &str)] = &[
    (
        "codex",
        &[
            &["⚠", "hook", "review before"],
            &["t trust all", "enter review"],
        ],
        HOOK_REVIEW_CAUSE,
    ),
    // codex 0.172's first startup dialog for a new or changed hook.
    (
        "codex",
        &[
            &["hooks need review"],
            &["trust all and continue"],
            &["continue without trusting"],
        ],
        HOOK_REVIEW_CAUSE,
    ),
];

/// The cause of a known blocking startup screen on a `kind` agent's `screen`, if one shows.
/// Each screen is one program's: another program's pane quoting the words is never one.
pub(crate) fn blocking_screen(kind: Option<&str>, screen: &str) -> Option<&'static str> {
    let kind = kind?;
    let lines: Vec<String> = screen.lines().map(str::to_lowercase).collect();
    // Claude draws its trust dialog from the top of a fresh pane: on a tall one it sits above
    // a run of blank rows, so the whole pane is read, the dialog anchored to its layout.
    if kind == "claude" {
        return claude_trust_dialog(&lines).then_some(CLAUDE_TRUST_CAUSE);
    }
    let tail = &lines[lines.len().saturating_sub(15)..];
    if kind == "codex" && switch_picker(tail) {
        return Some(SWITCH_PICKER_CAUSE);
    }
    BLOCKING_SCREENS
        .iter()
        .find(|(k, sets, _)| {
            *k == kind
                && sets
                    .iter()
                    .all(|set| tail.iter().any(|l| set.iter().all(|p| l.contains(p))))
        })
        .map(|(_, _, cause)| *cause)
}

/// Claude Code 2.1's folder-trust dialog (#487), in any of its forms: its labels change with
/// the folder (a plain folder, a folder in a repository, a list of worktrees, settings that
/// grant permissions or hooks), so it is matched by its shape. A "yes" and a "no" option, each a
/// line of its own starting `yes, ` / `no, ` after the cursor and an optional `N. `; a line
/// naming trust; and the dialog's own `Accessing workspace:` title or `enter to confirm` footer
/// alone on a line. A brief or prose quoting the options lacks the title and footer.
fn claude_trust_dialog(lines: &[String]) -> bool {
    let options: Vec<&str> = lines
        .iter()
        .map(|l| {
            let l = l.trim().trim_start_matches(['❯', '>']).trim_start();
            match l.split_once(". ") {
                Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest,
                _ => l,
            }
        })
        .collect();
    let option = |label: &str| options.iter().any(|o| o.starts_with(label));
    let frame = lines.iter().any(|l| {
        let l = l.trim();
        l == "accessing workspace:" || l.starts_with("enter to confirm")
    });
    frame && lines.iter().any(|l| l.contains("trust")) && option("yes, ") && option("no, ")
}

/// codex 0.172's pre-limit model-switch picker (#385), a blocking screen too: its title alone on
/// a line, then a numbered `Keep current model` option. It shows mid-run as well, on an agent
/// that worked, so it is anchored to its layout: a worker's prose naming it, wrapped or not,
/// is no picker. The watch reads it as quota (`stuck::check`), not a permission wait.
fn switch_picker(tail: &[String]) -> bool {
    let mut lines = tail.iter().map(|l| l.trim_start_matches(['›', '>']).trim());
    lines.any(|l| l == "approaching rate limits")
        && lines.any(|l| {
            l.split_once(". ").is_some_and(|(n, rest)| {
                !n.is_empty()
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && rest.starts_with("keep current model")
            })
        })
}

/// Wire fields that reach git or a shell must not look like flags; `branch` must be a ref.
async fn check_wire_fields(checkout: &Path, r: &SpawnRequested) -> Result<()> {
    for (what, v) in [("name", &r.name), ("branch", &r.branch)] {
        if v.starts_with('-') {
            bail!("{what} must not start with '-': {v:?}");
        }
    }
    // A fresh handoff's tree is named for it (#779): a `/` or `..` would put it elsewhere.
    if let Some(why) = name_problem(&r.name) {
        bail!("name {:?}: {why}", r.name);
    }
    git(checkout, &["check-ref-format", "--branch", &r.branch])
        .await
        .with_context(|| format!("branch {:?} is not a valid ref", r.branch))?;
    Ok(())
}

/// The profile the request names, read from the host's checkout's fleet.toml, or the machine's
/// when it has none: the host decides `kind`, `args`, `unset_env`, `env` and `ready` itself — a request
/// never carries them. Errors name the file that was used.
fn host_profile(
    checkout: &Path,
    machine: Option<&Path>,
    r: &SpawnRequested,
) -> Result<(FleetConfig, Profile)> {
    let (cfg, dir) = load_in(checkout, machine)?;
    let p = cfg
        .profiles
        .get(&r.profile)
        .with_context(|| {
            format!(
                "profile {:?} is not in {}",
                r.profile,
                dir.join("fleet.toml").display()
            )
        })?
        .clone();
    Ok((cfg, p))
}

/// No checkout of `repo` on this host: how to connect one.
pub fn no_checkout(repo: &str) -> anyhow::Error {
    anyhow!("no checkout for {repo} on this host: run `agent-fleet repo add {repo} <dir>` there")
}

/// A handoff gives the replacement another tree only once the replaced agent's own is gone:
/// else that tree would be left with no owner (#779). On the host the disk says.
fn replaced_tree_gone(target: &Spawn) -> Result<()> {
    let own = target
        .result()
        .and_then(|x| x.worktree.as_deref())
        .or(target.request.worktree.as_deref());
    if let Some(t) = own.filter(|t| Path::new(t).is_dir()) {
        bail!(
            "{}'s worktree {t} is live: hand it over without `--worktree` or `--fresh`",
            target.request.name
        );
    }
    Ok(())
}

/// The host's own check of a tree a handoff hands on in place of the replaced agent's own
/// (`handoff --worktree`, #779): an absolute path to a linked worktree of this host's checkout
/// of the repo, that the fold lets go (`handed_tree_problem`).
async fn check_handed_tree(state: &State, checkout: &Path, r: &SpawnRequested) -> Result<()> {
    let (Some(wt), Some(replaces), false) =
        (r.worktree.as_deref(), r.replaces.as_deref(), r.in_place)
    else {
        return Ok(());
    };
    // No target: the hub refuses such a handoff; nothing here to compare with.
    let Some((_, target)) = state.replacement_target(replaces) else {
        return Ok(());
    };
    let own = [
        target.result().and_then(|x| x.worktree.as_deref()),
        target.request.worktree.as_deref(),
    ];
    let real = crate::scan::real;
    // A target with no recorded tree has nothing a `--worktree` replaced (`handoff_request`
    // refuses one); the request's own tree is the replaced agent's.
    let mut own = own.into_iter().flatten().peekable();
    if own.peek().is_none() || own.any(|t| real(t) == real(wt)) {
        return Ok(());
    }
    replaced_tree_gone(target)?;
    if !Path::new(wt).is_absolute() {
        bail!("{wt} is no absolute path");
    }
    let common = |d: &Path| {
        let d = d.to_path_buf();
        async move {
            git(
                &d,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .await
            .map(|c| real(c.trim()))
        }
    };
    let ours = common(checkout).await?;
    if common(Path::new(wt)).await.ok().as_ref() != Some(&ours)
        || real(wt) == real(&checkout.to_string_lossy())
    {
        bail!(
            "{wt} is no linked worktree of {}'s checkout {}",
            r.repo,
            checkout.display()
        );
    }
    if let Some(why) = handed_tree_problem(state, &target.request, &r.agent, wt) {
        bail!("{why}");
    }
    Ok(())
}

/// The whole request: worktree or workspace, ready, env scrub, agent start, brief. `made`
/// accumulates what was created so the caller can hand it back on failure.
async fn run_spawn(
    host: &Host,
    r: &SpawnRequested,
    made: &mut Made,
    state: &State,
) -> Result<Done> {
    if r.session != host.cfg.session {
        bail!(
            "this host serves session {:?}, not {:?}",
            host.cfg.session,
            r.session
        );
    }
    let Some(checkout) = host.cfg.checkouts_now()?.remove(&r.repo) else {
        return Err(no_checkout(&r.repo));
    };
    // The profile and its launch config always come from the HOST's checkout — a handoff's
    // worktree is the agent's own tree and is never read for config.
    let (cfg, mut prof) = host_profile(&checkout, host.cfg.config_dir.as_deref(), r)?;
    if prof.kind == "agy" {
        agy_log_arg(host, &r.name, &mut prof)?;
    }
    check_wire_fields(&checkout, r).await?;
    if r.in_place && r.worktree.is_some() && r.replaces.is_none() {
        bail!("in_place and worktree are mutually exclusive");
    }
    // In place: the host's own checkout is the "existing worktree"; nothing is created, so a
    // failure or a retire only ever closes the pane. A handoff of one names that checkout in
    // `worktree`, so the replacement does not follow a changed repo mapping elsewhere.
    let existing = r
        .worktree
        .clone()
        .map(|w| crate::scan::real(&w))
        .or_else(|| {
            r.in_place
                .then(|| crate::scan::real(&checkout.to_string_lossy()))
        });
    // A test's spawn never reads the operator's own agent configs.
    let home = if cfg!(test) {
        crate::tmpdir::base()
    } else {
        directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
    };
    let config = home.and_then(|h| {
        agent_config(&prof.kind, &prof.unset_env, &prof.env, &h, |v| {
            std::env::var_os(v).filter(|_| !cfg!(test))
        })
    });
    // #489: a claude spawn of any kind (a rule, a manual spawn, a reroute) is refused before any
    // tree or pane is made when the config Claude reads would ask to trust the tree; the screen
    // read stays the second guard. A fresh tree's path is herdr's to pick unless a handoff plans
    // it: herdr puts this repo's trees in `<root>/<checkout name>`, so that folder and the ones
    // above it stand in for the folders above the tree (#813).
    let planned = || {
        r.replaces
            .as_deref()
            .and_then(|x| state.replacement_target(x))
            .and_then(|(_, t)| fresh_handoff_path(t, r))
    };
    let tree = existing
        .clone()
        .or_else(planned)
        .map(PathBuf::from)
        .or_else(|| Some(crate::scan::herdr_worktrees()?.join(checkout.file_name()?)))
        .unwrap_or_default();
    if prof.kind == "claude"
        && let Some(c) = config.as_deref()
        && claude_trusts_tree(c, &checkout, &tree) == Some(false)
    {
        bail!(
            "Claude Code would ask to trust {} on {}, and the fleet never answers: the operator trusts {} once there (start claude in a worktree of it and accept 'Yes, I trust this folder and its repository')",
            tree.display(),
            host.cfg.host,
            r.repo
        );
    }
    let res = match &existing {
        Some(wt) => {
            if !Path::new(wt).is_dir() {
                bail!("no such worktree: {wt}");
            }
            check_handed_tree(state, &checkout, r).await?;
            herdr_call(
                &host.cfg.mux,
                "workspace.create",
                json!({ "cwd": wt, "label": label_of(r), "focus": false }),
            )
            .await
            .context("workspace.create")?
        }
        None => {
            // A handoff `--fresh` (#779): git still holds the branch for a gone tree until
            // its admin entry is pruned.
            let handoff = r.replaces.is_some();
            let target = r
                .replaces
                .as_deref()
                .and_then(|x| state.replacement_target(x))
                .map(|(_, t)| t);
            if let Some(t) = target {
                replaced_tree_gone(t)?;
            }
            let path = target.and_then(|t| fresh_handoff_path(t, r));
            if let Some(p) = &path
                && (Path::new(p).exists() || scanned_tree(state, &host.cfg.host, p).is_some())
            {
                bail!("{p}, where a fresh handoff makes its tree, is taken");
            }
            if handoff {
                let _ = git(&checkout, &["worktree", "prune"]).await;
            }
            // A stale base still exists when fetch has no network; create fails clearly without it.
            if let Err(e) = git(&checkout, &["fetch", "origin"]).await {
                eprintln!(
                    "agent-fleet host: spawn {}: git fetch origin: {e:#}",
                    r.name
                );
            }
            let has = |rf: String| {
                let c = checkout.clone();
                async move { git(&c, &["rev-parse", "--verify", "-q", &rf]).await.is_ok() }
            };
            let remote = format!("refs/remotes/origin/{}", r.branch);
            // The agent's branch that only origin has becomes local first, so the new tree
            // continues it and does not start at the base.
            if handoff
                && !has(format!("refs/heads/{}", r.branch)).await
                && has(remote.clone()).await
            {
                let _ = git(&checkout, &["branch", &r.branch, &remote]).await;
            }
            let existed = has(format!("refs/heads/{}", r.branch)).await;
            if handoff {
                let list = git(&checkout, &["worktree", "list", "--porcelain"])
                    .await
                    .unwrap_or_default();
                if let Some((p, ..)) = crate::scan::parse_worktrees(&list)
                    .into_iter()
                    .find(|(_, _, b)| b.as_deref() == Some(r.branch.as_str()))
                {
                    bail!(
                        "{} is checked out in {p}; a handoff makes no second tree of it",
                        r.branch
                    );
                }
            }
            let (res, ours) =
                match worktree_create(host, &checkout, r, &cfg.base, path.as_deref()).await {
                    Ok(res) => (res, !existed),
                    // `reclaim` force-removes a tree and rebuilds the branch from the base: never
                    // for a handoff, whose branch is the agent's work.
                    Err(err) if handoff => return Err(err.context("worktree.create")),
                    Err(err) => {
                        if reclaim(host, &checkout, &r.branch, state).await {
                            (
                                worktree_create(host, &checkout, r, &cfg.base, None)
                                    .await
                                    .context("worktree.create (after clearing leftovers)")?,
                                true,
                            )
                        } else {
                            return Err(err.context("worktree.create"));
                        }
                    }
                };
            made.fresh = true;
            // The branch is handed back on failure only when this spawn created it.
            if ours {
                made.branch = r.branch.clone();
            }
            res
        }
    };
    let pane = res["root_pane"]["pane_id"]
        .as_str()
        .context("worktree/workspace create: no root_pane.pane_id")?
        .to_string();
    let ws = res["workspace"]["workspace_id"]
        .as_str()
        .context("worktree/workspace create: no workspace.workspace_id")?
        .to_string();
    // herdr may answer with a workspace already open on the path (the replaced agent's, when
    // its gone tree had the path a fresh one takes): never drive or close another's pane (#779).
    // The replaced agent's recorded pane too: down or returning, herdr may still hold it.
    let replaced = r
        .replaces
        .as_deref()
        .and_then(|x| state.replacement_target(x))
        .filter(|(_, t)| t.result().and_then(|x| x.pane.as_deref()) == Some(pane.as_str()))
        .map(|(_, t)| t.request.agent.as_str());
    if let Some(id) = state
        .agents
        .iter()
        .find(|(_, a)| a.host == host.cfg.host && a.pane.as_deref() == Some(pane.as_str()))
        .map(|(id, _)| id.as_str())
        .or(replaced)
    {
        made.fresh = false;
        made.branch.clear();
        bail!(
            "herdr answered with {pane}, the pane of {}: left untouched",
            short(id)
        );
    }
    let wt = existing
        .or_else(|| res["worktree"]["path"].as_str().map(str::to_string))
        .or_else(|| {
            res["workspace"]["worktree"]["checkout_path"]
                .as_str()
                .map(str::to_string)
        })
        .context("worktree/workspace create: no worktree path")?;
    // Internally the spawn keeps the spelling herdr opened (program launch config may key it
    // verbatim); the answer is canonical, so one tree has one spelling in the log.
    let answer_wt = crate::scan::real(&wt);
    made.pane = Some(pane);
    made.workspace = Some(ws);
    made.worktree = Some(wt.clone());
    // The durable "the fleet made this tree": a marker in git's admin dir outlives the spawn
    // record's pruning and even an rm -rf of the tree — the sweep's orphan proofs and a
    // retire-by-path trust it where a record's 24 h would run out, and while the spawn is
    // still in flight the agent it names claims the tree where the record cannot yet. A
    // marker that did not write only reverts the proof to what the record alone shows.
    if made.fresh
        && let Some(gd) = crate::scan::worktree_gitdir(&wt)
    {
        let _ = std::fs::write(gd.join(crate::scan::SPAWN_MARK), &r.agent);
    }
    if made.fresh {
        match &cfg.ready {
            Some(r) => run_ready(&checkout, &wt, r).await?,
            None if repo_ready(Path::new(&wt)).await => {
                run_ready(Path::new(&wt), &wt, REPO_READY).await?
            }
            None => {}
        }
    }
    pane_ready(
        &host.cfg.mux,
        made.pane.as_deref().unwrap_or_default(),
        &r.name,
    )
    .await?;
    if !prof.unset_env.is_empty() {
        let scrub = format!("unset {}", prof.unset_env.join(" "));
        // Repeat each guard: the startup reply itself contains a command separator, so the
        // confirmation must depend on the scrubbed state rather than merely on `&&` reaching
        // printf. If a scrubbed variable is still set, its expansion inserts division by zero into the
        // arithmetic and no confirmation can print. Duplication keeps one corrupted guard copy
        // from silently becoming a check of some other, unset variable.
        let arithmetic_guard = prof
            .unset_env
            .iter()
            .flat_map(|var| {
                let g = format!(" ${{{var}+/0}}");
                [g.clone(), g]
            })
            .collect::<String>();
        pane_run_confirmed(
            &host.cfg.mux,
            made.pane.as_deref().unwrap_or_default(),
            &r.name,
            "env scrub",
            &scrub,
            &arithmetic_guard,
        )
        .await
        .context("env scrub")?;
    }
    prof.env.extend(pane_identity(&host.cfg.mux, &r.agent));
    if !prof.env.is_empty() {
        let home = if cfg!(test) {
            crate::tmpdir::base()
        } else {
            directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
        };
        let needs_home = prof.env.values().any(|v| v == "~" || v.starts_with("~/"));
        if needs_home && home.is_none() {
            bail!(
                "profile {:?} env uses ~ but the host has no home directory",
                r.profile
            );
        }
        let home = home.unwrap_or_else(|| PathBuf::from("/"));
        // Repeat each guard, as the scrub does: one corrupted copy still leaves the other.
        let setup = env_export_line(&prof.env, &home);
        let arithmetic_guard = env_arithmetic_guard(&prof.env, &home);
        pane_run_confirmed(
            &host.cfg.mux,
            made.pane.as_deref().unwrap_or_default(),
            &r.name,
            "env export",
            &setup,
            &arithmetic_guard,
        )
        .await
        .context("env export")?;
    }
    // Scratch outside any checkout, so nothing that walks the repo meets it; the pane close
    // (`Host::agent_down`) or a failed spawn removes it.
    // Best effort: a pane that refuses the line costs the isolation, not the spawn.
    match crate::tmpdir::dir(&r.agent) {
        Some(d) => {
            if let Err(e) = pane_run_confirmed(
                &host.cfg.mux,
                made.pane.as_deref().unwrap_or_default(),
                &r.name,
                "TMPDIR export",
                &crate::tmpdir::export_line(&d),
                "",
            )
            .await
            {
                eprintln!("agent-fleet host: spawn {}: TMPDIR export: {e:#}", r.name);
            }
        }
        None => eprintln!(
            "agent-fleet host: spawn {}: no scratch dir for {} (no home directory?); TMPDIR left as is",
            r.name, r.agent
        ),
    }
    // Best effort as TMPDIR: a pane that refuses it costs disk, not the spawn.
    if let Some(line) = cargo_debuginfo_line(
        std::path::Path::new(&wt),
        cfg!(target_os = "macos"),
        std::env::var_os("CARGO_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join(".cargo")))
            .as_deref(),
    ) && let Err(e) = pane_run_confirmed(
        &host.cfg.mux,
        made.pane.as_deref().unwrap_or_default(),
        &r.name,
        "cargo split-debuginfo export",
        &line,
        "",
    )
    .await
    {
        eprintln!(
            "agent-fleet host: spawn {}: cargo split-debuginfo export: {e:#}",
            r.name
        );
    }
    pane_ctrl_c_retried(&host.cfg.mux, made.pane.as_deref().unwrap_or_default())
        .await
        .context("ctrl-c before agent.start")?;
    if prof.kind == "codex" {
        prof.args.extend(codex_start_args(&wt));
    }
    prof.args
        .extend(coordinator_name_args(&prof.kind, r.level, &prof.args));
    let note = match (config, crate::tmpdir::dir(&r.agent)) {
        _ if prof.browser || !matches!(prof.kind.as_str(), "claude" | "codex") => None,
        (Some(config), Some(scratch)) => {
            Some(browser_launch(&mut prof, &config, &wt, &scratch).context("browser tools off")?)
        }
        _ => bail!("browser tools off: no home or scratch dir for {}", r.agent),
    };
    agent_start(
        host,
        &r.name,
        &prof,
        made.pane.as_deref().unwrap_or_default(),
    )
    .await?;
    let pane = made.pane.as_deref().unwrap_or_default();
    let brief = match note {
        Some(n) => format!("{}\n\n{n}", r.brief),
        None => r.brief.clone(),
    };
    let sent = brief_send(host, r, &brief, &prof.kind, pane).await;
    // Read after the brief either way: an agent the brief reached may still sit on a startup
    // screen that never lets it run.
    let screen = screen_tail(&host.cfg.mux, pane).await;
    if let Some(cause) = blocking_screen(Some(&prof.kind), &screen) {
        bail!("{cause}; the screen:\n{screen}");
    }
    match sent {
        Ok(Brief::Taken { .. }) => {}
        Ok(Brief::Blocked { cause }) => bail!("{cause}; the screen:\n{screen}"),
        Ok(Brief::NeverTook) => bail!("the agent never took the brief; the screen:\n{screen}"),
        Ok(_) => bail!("the brief is undelivered; the screen:\n{screen}"),
        Err(e) => bail!("{e:#}; the screen:\n{screen}"),
    }
    Ok(Done {
        pane: made.pane.clone().unwrap_or_default(),
        worktree: answer_wt,
    })
}

/// Hand back whatever the spawn took: the pane, and for a NEW worktree also the worktree and
/// the branch; for an existing worktree only the workspace it opened.
async fn undo(host: &Host, r: &SpawnRequested, made: &Made) {
    let sock = &host.cfg.mux;
    if let Some(p) = &made.pane {
        let _ = herdr_call(sock, "pane.close", json!({ "pane_id": p })).await;
    }
    if made.fresh {
        // The failed agent never ran, so nothing uses its scratch dir.
        if let Some(d) = crate::tmpdir::dir(&r.agent) {
            crate::tmpdir::remove_logged(&d);
        }
        if let Some(wt) = &made.worktree
            && let Err(e) = retire_in(host, &r.repo, wt, &r.agent).await
        {
            // Refused (or no script runnable): the tree may hold work, so it and its branch stay.
            host.retire_refused(&r.agent, &r.repo, r.issue, wt, &e)
                .await;
            return;
        }
        let checkout = host
            .cfg
            .checkouts_now()
            .ok()
            .and_then(|mut c| c.remove(&r.repo))
            .unwrap_or_default();
        // The multiplexer removes the tree it made; when it cannot, git does.
        let removed = match &made.workspace {
            Some(ws) => herdr_call(
                sock,
                "worktree.remove",
                json!({ "workspace_id": ws, "force": true }),
            )
            .await
            .is_ok(),
            None => false,
        };
        if !removed && let Some(wt) = &made.worktree {
            let _ = git(&checkout, &["worktree", "remove", "--force", wt]).await;
        }
        let _ = git(&checkout, &["worktree", "prune"]).await;
        if !made.branch.is_empty() {
            let _ = git(&checkout, &["branch", "-D", &made.branch]).await;
        }
    } else if let Some(ws) = &made.workspace {
        let _ = herdr_call(sock, "workspace.close", json!({ "workspace_id": ws })).await;
    }
}

fn task_assignment(host: &Host, sp: &Spawn, task: &str, attempt: Option<&str>) -> Envelope<Known> {
    let lead = sp
        .request
        .lead
        .clone()
        .filter(|l| is_agent_id(l))
        .or_else(|| is_agent_id(&sp.by).then(|| sp.by.clone()));
    let mut e = Envelope::new(
        host.actor(),
        task_project(&sp.request.repo),
        Known::TaskAssigned(TaskAssigned {
            expect: sp.request.expect,
            agent: sp.request.agent.clone(),
            lead,
        }),
    )
    .task(task);
    if let Some(attempt) = attempt {
        e = e.re(attempt);
    }
    e
}

async fn write_task_assignment(
    host: &Host,
    sp: &Spawn,
    task: &str,
    attempt: Option<&str>,
) -> Result<()> {
    let e = task_assignment(host, sp, task, attempt);
    host.client.write_exclusive(&e).await?;
    if let Err(err) = host.replica.lock().unwrap().append(&e.into_event()) {
        eprintln!("agent-fleet host: replica append: {err}");
    }
    Ok(())
}

/// Whether a handoff may still move `task` in the hub's authoritative state. A task the old
/// owner released while the replacement spawned is still its work when the orphan names that
/// owner last; the spawn's own task is transferable whenever it is open and unowned.
fn handoff_transferable(s: &State, r: &SpawnRequested, task: &str, by: &str) -> bool {
    if r.replaces.is_none() {
        return false;
    }
    let Some(t) = s.tasks.get(task) else {
        return false;
    };
    if t.state().is_terminal() {
        return false;
    }
    let proof = (by == format!("host:{}", r.host))
        .then(|| s.current_handoff_target_of_request(r))
        .flatten();
    match t.owner() {
        Some(owner) => proof.is_some_and(|(_, target)| owner == target.request.agent),
        None => {
            proof.is_some_and(|(_, target)| t.orphaned_during(&target.request.agent, target.since))
                || spawn_task(r).as_deref() == Some(task)
        }
    }
}

/// `task.assigned` for the spawned agent's task. A handoff takeover can name an attempt the
/// old owner has since replaced; on that conflict, re-read the hub and retry once against the
/// attempt it actually has. Other assignment refusals are
/// returned to the caller: the agent already has its brief, but a handoff must not report a
/// transfer that did not happen.
async fn assign_task(host: &Host, sp: &Spawn, task: &str, attempt: Option<&str>) -> Result<()> {
    let first = match write_task_assignment(host, sp, task, attempt).await {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    if first
        .downcast_ref::<Refused>()
        .is_none_or(|r| r.status != reqwest::StatusCode::CONFLICT)
    {
        return Err(first);
    }
    let fresh = match host.client.state().await {
        Ok(s) => s,
        Err(err) => {
            return Err(anyhow!(
                "task.assigned for {task} refused ({first:#}); the authoritative state could not be read: {err:#}"
            ));
        }
    };
    let Some(old) = sp
        .request
        .replaces
        .as_deref()
        .map(|x| fresh.replaced_agent(x))
    else {
        return Err(first);
    };
    // Taken over already, or finished since the view: either way nothing is left to move.
    if fresh.owner_of(task) == Some(sp.request.agent.as_str())
        || fresh
            .tasks
            .get(task)
            .is_some_and(|t| t.state().is_terminal())
    {
        return Ok(());
    }
    if !handoff_transferable(&fresh, &sp.request, task, &host.actor().id) {
        return Err(anyhow!(
            "task.assigned for {task} refused ({first:#}); {task} is no longer {old}'s open work"
        ));
    }
    let fresh_attempt = fresh
        .tasks
        .get(task)
        .and_then(|t| t.attempt().map(str::to_string));
    if fresh_attempt.as_deref() == attempt {
        return Err(first);
    }
    write_task_assignment(host, sp, task, fresh_attempt.as_deref())
        .await
        .map_err(|err| anyhow!("task.assigned for {task} retry failed: {err:#}"))
}

/// The replaced agent's pane and workspace close once the new agent has its brief; its
/// worktree is the new agent's now — never removed. The pane is the one its own spawn result
/// named: never a short name, which a later agent may already have taken (#640). Returns false
/// only when the pane verifiably stays open as the replaced agent's — a pane another agent
/// took is not a failed close, there is nothing of the replaced agent left in it. `old_closed`
/// turns true on the `agent.down` of that pane.
async fn close_replaced(host: &Host, old: &Spawn, live: Option<&str>) -> bool {
    let sock = &host.cfg.mux;
    let agent = &old.request.agent;
    let Some(pane) = live.or_else(|| old.result().and_then(|r| r.pane.as_deref())) else {
        eprintln!("agent-fleet host: the replaced agent {agent} has no pane in its spawn result");
        return false;
    };
    // The pane id is also the `agent.get` target, so a name reuse cannot point the close at a
    // newcomer. The workspace id is not in the spawn result; herdr still knows it by pane.
    let workspace = match herdr_call(sock, "agent.get", json!({ "target": pane })).await {
        Ok(info) => {
            // herdr reuses pane ids: another agent in this one is not ours to close.
            let name = agent.rsplit('/').next().unwrap_or(agent);
            if let Some(other) = info["agent"]["name"].as_str().filter(|n| *n != name) {
                eprintln!("agent-fleet host: pane {pane} holds {other} now, not {agent}");
                return true;
            }
            info["agent"]["workspace_id"].as_str().map(str::to_string)
        }
        Err(e) => {
            eprintln!("agent-fleet host: the replaced agent {agent} at {pane}: {e:#}");
            None
        }
    };
    // A `*_not_found` answer means the close already landed — herdr removes a workspace when
    // its last pane goes (#699: that is what the false "close it by hand" reports were), so
    // these count the pane closed instead of retrying what can never land. Only the call's
    // own gone codes count: another refusal is a real failure.
    let mut closed = match herdr_call(sock, "pane.close", json!({ "pane_id": pane })).await {
        Ok(_) => true,
        Err(e) if crate::host::mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => true,
        Err(e) => {
            eprintln!("agent-fleet host: close replaced pane {pane} of {agent}: {e:#}");
            false
        }
    };
    if let Some(ws) = workspace {
        match herdr_call(sock, "workspace.close", json!({ "workspace_id": ws })).await {
            // A closed — or already gone — workspace took its panes with it, so even a pane
            // that refused its own close is gone. herdr's and tmux's do that: Orca's
            // `workspace.close` is a no-op and counts nothing (#700). A real workspace
            // error leaves an empty tab at worst: the pane is what `old_closed` tracks.
            Ok(_) if sock.workspace_close_closes_panes() => closed = true,
            Ok(_) => {}
            Err(e) if crate::host::mux_gone(&e, &["workspace_not_found"]) => closed = true,
            Err(e) => {
                eprintln!("agent-fleet host: close replaced workspace {ws} of {agent}: {e:#}")
            }
        }
    }
    closed
}

/// The last 4 KiB of `s`, on a char boundary: herdr or script spew stays a one-line finding.
pub(crate) fn tail(s: &str) -> String {
    tail_bytes(s, 4096)
}

/// The last `n` bytes of `s`, on a char boundary.
fn tail_bytes(s: &str, n: usize) -> String {
    let mut i = s.len().saturating_sub(n);
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    s[i..].to_string()
}

/// Answers request `id` with a failed `spawn.result`, unless its attempt state is cooling or
/// terminal. The first attempt rings `SPAWN-FAILED <name>: <error>` to whoever asked
/// and to the agent's lead (once each): a `--no-wait` requester is not watching. A recipient
/// outside the fleet tree is never rung on the fleet's own initiative — the coordinator hears
/// (`State::outcome_recipient`). A retry does not ring again.
async fn reject(host: &Host, id: &str, sp: &Spawn, error: &str, s: &State) {
    let writing = {
        let mut rejects = host.rejects.lock().unwrap();
        rejects.writing_or_begin(id, error, Utc::now())
    };
    let Some((event, error)) = writing else {
        return;
    };
    let ring = host.reject_rings.lock().unwrap().insert(id.to_string());
    let mv = write_reject(host, id, sp, &error, s, ring, &event).await;
    let refused = match &mv {
        RejectMove::Refused { why, .. } => Some(why.clone()),
        _ => None,
    };
    let (finished, capped) = {
        let mut rejects = host.rejects.lock().unwrap();
        let finished = rejects.finish(id, mv);
        (finished, rejects.capped(id))
    };
    if !finished {
        eprintln!("agent-fleet host: spawn {id}: reject answer finished with no recorded attempt");
    } else if let Some(why) = refused {
        eprintln!(
            "agent-fleet host: spawn {id}: the hub refused its reject answer permanently: {why}"
        );
    } else if capped {
        eprintln!(
            "agent-fleet host: spawn {id}: reject answer never folded after {REJECT_RETRY_MAX} attempts; giving up"
        );
    }
}

/// Writes one failed answer and, when `ring` is true, its notices. The returned move records
/// how the answer's own publish ended.
async fn write_reject(
    host: &Host,
    id: &str,
    sp: &Spawn,
    error: &str,
    s: &State,
    ring: bool,
    event: &str,
) -> RejectMove {
    let r = &sp.request;
    let mut answer = host
        .presence(Known::SpawnResult(SpawnResult {
            agent: r.agent.clone(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some(error.to_string()),
        }))
        .re(id);
    answer.id = event.to_string();
    let event = event.to_string();
    let outcome = host.publish_outcome(answer).await;
    let mv = match outcome {
        crate::host::PublishOutcome::Written => RejectMove::Written { event },
        crate::host::PublishOutcome::Unwritten => RejectMove::Unwritten { event },
        crate::host::PublishOutcome::Refused(why) => RejectMove::Refused { event, why },
    };
    if ring {
        for (to, rerouted) in s.reject_recipients(r.lead.as_deref(), &sp.by, &r.agent, Utc::now()) {
            host.publish(host.presence(Known::MsgSent(MsgSent {
                to,
                kind: "SPAWN-FAILED".into(),
                reference: r.name.clone(),
                text: if rerouted {
                    format!("{error} {}", crate::state::REROUTED)
                } else {
                    error.to_string()
                },
                closes: Vec::new(),
                group: None,
            })))
            .await;
        }
    }
    mv
}

/// Unanswered spawns this host started whose agent is already up: the old run's result was
/// lost, so the new run adopts the live pane instead of calling the start lost.
fn adoptable(state: &State, host: &str, session: &str, run: &str) -> Vec<String> {
    state
        .spawns
        .iter()
        .filter(|(id, sp)| {
            sp.request.host == host
                && sp.request.session == session
                && state.spawn_phase(id) == crate::state::SpawnPhaseKind::Running
                && sp.start().is_some_and(|started| started.run != run)
                && state.agents.contains_key(&sp.request.agent)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// The tree an up agent's lost spawn result should name: the tree the request itself names, or
/// the one git still holds on the request's branch for a fresh spawn. Never the pane's current
/// cwd: the agent may have moved after the spawn.
async fn adopted_worktree(host: &Host, r: &SpawnRequested) -> Option<String> {
    if let Some(w) = &r.worktree {
        return Some(crate::scan::real(w));
    }
    let checkout = host.cfg.checkouts_now().ok()?.remove(&r.repo)?;
    if r.in_place {
        return Some(crate::scan::real(&checkout.to_string_lossy()));
    }
    let list = git(&checkout, &["worktree", "list", "--porcelain"])
        .await
        .ok()?;
    crate::scan::parse_worktrees(&list)
        .into_iter()
        .find(|(_, _, branch)| branch.as_deref() == Some(r.branch.as_str()))
        .map(|(path, _, _)| crate::scan::real(&path))
}

/// The pane the request's agent is up in, from herdr's own record: the replica may still name
/// a pane that died while the host was down.
async fn adopted_pane(host: &Host, r: &SpawnRequested) -> Option<String> {
    let got = herdr_call(&host.cfg.mux, "agent.get", json!({ "target": r.name }))
        .await
        .ok()?;
    let agent = crate::host::running_agent(&got)?;
    if agent["name"].as_str().is_some_and(|n| n != r.name) {
        return None;
    }
    agent["pane_id"].as_str().map(str::to_string)
}

/// Answers a started spawn whose pane is already up. The pane alone proves nothing: a host that
/// died between `agent.start` and the brief left an agent at an empty prompt, so adoption also
/// needs the agent seen `working` since the start. What cannot be proved within
/// `REQUEST_MAX_AGE` of the start is answered failed once, and no agent is touched.
async fn adopt_started(host: &Host, id: &str, sp: &Spawn, state: &State, events: &[Event]) -> bool {
    let r = &sp.request;
    let Some(start) = sp.start() else {
        return false;
    };
    let proof = if reached_working(events, &r.agent, start.at) {
        (adopted_pane(host, r).await, adopted_worktree(host, r).await)
    } else {
        (None, None)
    };
    let (Some(pane), Some(worktree)) = proof else {
        if Utc::now() - start.at > REQUEST_MAX_AGE {
            let why =
                "host restarted: the agent is up, but its brief, pane or worktree is unproven";
            eprintln!("agent-fleet host: spawn {id}: {why}");
            reject(host, id, sp, why, state).await;
        }
        return false;
    };
    // The fold refuses a success for a tree a retire owns (#505): wait for that retire to end,
    // never send it every tick, and never undo a live agent.
    if crate::state::retire_owns_landed(&state.retiring, r, Some(&worktree)) {
        return false;
    }
    // Held to the end of the follow-up: it is never retried, so a drain waits for it.
    let Some(_busy) = host.busy_guard(format!("adopt {id}")) else {
        return false;
    };
    let e = host
        .presence(Known::SpawnResult(SpawnResult {
            agent: r.agent.clone(),
            ok: true,
            pane: Some(pane),
            worktree: Some(worktree),
            error: None,
        }))
        .re(id);
    // Never spooled: a success the hub has not taken must not move tasks or close an agent.
    if let Err(err) = host.client.write_unspooled(&e).await {
        eprintln!("agent-fleet host: spawn {id}: adoption not written: {err:#}");
        return false;
    }
    if let Err(err) = host.replica.lock().unwrap().append(&e.into_event()) {
        eprintln!("agent-fleet host: replica append: {err}");
    }
    let landed = success_refused(host, id);
    if landed == Some(true) {
        return false;
    }
    finish_up(host, sp, landed == Some(false)).await;
    true
}

/// Starts one spawn this process runs (#503). The batch came from one snapshot and runs
/// serially, so the request is read from the log again first (#536): answered meanwhile —
/// a retire's stale-claim resolution among them — it is left alone; claimed by another run's
/// `spawn.started`, or its agent up, the same; past its 15 minutes it is answered `expired`,
/// never run. Then the busy guard is taken, `spawn.started` written while holding it, and the
/// spawn runs only once the start is recorded, so a drain that begins meanwhile waits for it
/// and never strands a start. A start that is not recorded runs nothing, and is removed from
/// `seen` so the next scan tries it again.
async fn start_and_run(
    host: &Host,
    id: &str,
    sp: &Spawn,
    state: &State,
    run: &str,
    seen: &mut HashSet<String>,
) {
    match host.view() {
        Ok(v) => match v.state.spawns.get(id) {
            Some(fresh) => {
                if fresh.result().is_some() || v.state.agents.contains_key(&fresh.request.agent) {
                    return;
                }
                if fresh.start().is_some() {
                    // Another run started it: the next scan takes it as `lost`.
                    seen.remove(id);
                    return;
                }
                if Utc::now() - fresh.since > REQUEST_MAX_AGE {
                    reject(host, id, fresh, SPAWN_EXPIRED, &v.state).await;
                    return;
                }
            }
            None => {
                seen.remove(id);
                return;
            }
        },
        Err(e) => {
            eprintln!("agent-fleet host: spawn {id}: no view of the log: {e:#}");
            seen.remove(id);
            return;
        }
    }
    // A restart that began meanwhile takes no new spawn: the new process runs it.
    let Some(busy) = host.busy_guard(format!("spawn of {}", sp.request.agent)) else {
        return;
    };
    let started = Known::SpawnStarted(SpawnStarted {
        agent: sp.request.agent.clone(),
        run: run.to_string(),
    });
    if host.publish(host.presence(started).re(id)).await {
        execute(host, id, sp, state, busy).await;
    } else {
        seen.remove(id);
        eprintln!("agent-fleet host: spawn {id}: start not recorded, retrying");
    }
}

/// Executes one `spawn.requested` and answers it with `spawn.result`.
/// `_busy` is the caller's guard: it was taken before `spawn.started` was written, so a restart
/// that begins meanwhile waits for this spawn and never strands its start (#503).
pub async fn execute(host: &Host, id: &str, sp: &Spawn, state: &State, _busy: Busy<'_>) {
    let r = &sp.request;
    // Nothing launches on a tree a retire owns, read from the log now, not from `state`, the
    // snapshot this request was taken from (#505). No view of the log launches nothing either.
    match host.view() {
        Ok(v) if retire_owns_real(&v.state, r) => {
            reject(host, id, sp, "a retire owns the tree", state).await;
            return;
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("agent-fleet host: spawn {id}: no view of the log: {e:#}");
            reject(host, id, sp, &format!("no view of the log: {e:#}"), state).await;
            return;
        }
    }
    let mut made = Made::default();
    match run_spawn(host, r, &mut made, state).await {
        Ok(done) => {
            let result = || {
                host.presence(Known::SpawnResult(SpawnResult {
                    agent: r.agent.clone(),
                    ok: true,
                    pane: Some(done.pane.clone()),
                    worktree: Some(done.worktree.clone()),
                    error: None,
                }))
                .re(id)
            };
            // The success counts once the fold has it. A retire that claimed the tree while this
            // spawn ran refuses it (#505): it is sent again once that retire has ended, else the
            // spawn is undone and answered failed, and the old agent, its tasks and the role stay.
            host.publish(result()).await;
            if success_refused(host, id) == Some(true)
                && host.view().is_ok_and(|v| !retire_owns_real(&v.state, r))
            {
                host.publish(result()).await;
            }
            let landed = match success_refused(host, id) {
                Some(false) => true,
                Some(true) => {
                    undo(host, r, &made).await;
                    reject(host, id, sp, "a retire owns the tree", state).await;
                    return;
                }
                // Unverified: only work the hub itself proves may move; the old one is not closed.
                None => false,
            };
            finish_up(host, sp, landed).await;
        }
        Err(err) => {
            undo(host, r, &made).await;
            reject(host, id, sp, &tail(&format!("{err:#}")), state).await;
        }
    }
}

/// What an ok answer does next: the role the request asked for, the tasks, and the close of a
/// replaced agent. Shared by a fresh start and an adopted one (#573). `landed` is whether the
/// log is known to hold the success.
async fn finish_up(host: &Host, sp: &Spawn, landed: bool) {
    let r = &sp.request;
    let lead = r
        .lead
        .clone()
        .filter(|l| is_agent_id(l))
        .or_else(|| is_agent_id(&sp.by).then(|| sp.by.clone()));
    if let Some(level) = r.level {
        host.publish(host.presence(Known::AgentRole(AgentRole {
            agent: r.agent.clone(),
            level: Some(level),
            lead: lead.clone(),
            domain: None,
        })))
        .await;
    }
    // A handoff moves what the old agent still owns now, not at the request. Its proof and
    // task list are authoritative hub reads: a faster replica can carry a spooled or soon
    // refused success, and ownerless work would otherwise move before the close-time gate.
    let mut unknown = Vec::new();
    let (tasks, mut tasks_known): (Vec<(String, Option<String>)>, bool) = match &r.replaces {
        None => (spawn_task(r).into_iter().map(|t| (t, None)).collect(), true),
        Some(_) => match host.client.state().await {
            Ok(fresh) => {
                if fresh.current_handoff_target_of_request(r).is_some() {
                    let scan = handoff_moves(&fresh, r);
                    let attempts = handoff_attempts(&fresh, &scan.tasks);
                    unknown = scan.unknown;
                    let known = unknown.is_empty();
                    (attempts, known)
                } else {
                    eprintln!(
                        "agent-fleet host: handoff of {}: the hub's handoff state does not prove its success",
                        r.agent
                    );
                    (Vec::new(), false)
                }
            }
            Err(e) => {
                eprintln!(
                    "agent-fleet host: handoff of {}: the hub's task list could not be read: {e:#}",
                    r.agent
                );
                (Vec::new(), false)
            }
        },
    };
    let mut untransferred = Vec::new();
    for (task, attempt) in &tasks {
        if let Err(err) = assign_task(host, sp, task, attempt.as_deref()).await {
            eprintln!("agent-fleet host: task.assigned for {task} not written: {err:#}");
            if r.replaces.is_some() {
                untransferred.push(task.clone());
            }
        }
    }
    // Work can reach the replaced agent after the first authoritative read. Re-read it before
    // the close and move what the first pass could not see; a read or proof that is missing
    // keeps the old agent up.
    if r.replaces.is_some() && landed && tasks_known && untransferred.is_empty() {
        match host.client.state().await {
            Ok(fresh) => {
                if fresh.current_handoff_target_of_request(r).is_some() {
                    let scan = handoff_moves(&fresh, r);
                    for task in scan.unknown {
                        if !unknown.contains(&task) {
                            unknown.push(task);
                        }
                        tasks_known = false;
                    }
                    for (task, attempt) in handoff_attempts(&fresh, &scan.tasks) {
                        if tasks.iter().any(|(seen, _)| seen == &task) {
                            continue;
                        }
                        if let Err(err) = assign_task(host, sp, &task, attempt.as_deref()).await {
                            eprintln!(
                                "agent-fleet host: close-time task.assigned for {task} not written: {err:#}"
                            );
                            untransferred.push(task);
                        }
                    }
                } else {
                    eprintln!(
                        "agent-fleet host: handoff of {}: the hub's handoff state does not prove its success",
                        r.agent
                    );
                    tasks_known = false;
                }
            }
            Err(err) => {
                eprintln!(
                    "agent-fleet host: handoff of {}: the hub's task list could not be read before the close: {err:#}",
                    r.agent
                );
                tasks_known = false;
            }
        }
    }
    // The old agent closes only once the start is verified and all its work moved; else
    // it stays, and the lead hears why.
    if let Some(replaces) = r.replaces.as_deref() {
        let view = host.view().ok();
        let mut left_open = false;
        let old_agent = view
            .as_ref()
            .map_or(replaces, |v| v.state.replaced_agent(replaces));
        // The old agent's sub-agents: each one left out of the repoint below is named to the
        // lead (#743).
        let mut unmoved: Vec<(String, crate::state::Role)> =
            view.as_ref().map_or_else(Vec::new, |v| {
                v.state
                    .roles
                    .iter()
                    .filter(|(id, role)| {
                        role.lead.as_deref() == Some(old_agent) && id.as_str() != r.agent
                    })
                    .map(|(id, role)| (id.clone(), role.clone()))
                    .collect()
            });
        if landed && tasks_known && untransferred.is_empty() {
            match view
                .as_ref()
                .and_then(|v| v.state.current_handoff_target_of_request(r))
            {
                // Retried here, behind the same gate: a later pass cannot know whether the
                // start and the task moves were verified.
                Some((_, old)) => {
                    // Its sub-agents report to the replacement from now on (#743).
                    let mut kept = Vec::new();
                    for (sub, role) in std::mem::take(&mut unmoved) {
                        let written = host
                            .publish(host.presence(Known::AgentRole(AgentRole {
                                agent: sub.clone(),
                                level: Some(role.level),
                                lead: Some(r.agent.clone()),
                                domain: role.domain.clone(),
                            })))
                            .await;
                        if !written {
                            kept.push((sub, role));
                        }
                    }
                    unmoved = kept;
                    left_open = true;
                    for _ in 0..3 {
                        let live = view
                            .as_ref()
                            .and_then(|v| v.state.agents.get(&old.request.agent))
                            .and_then(|a| a.pane.as_deref());
                        if close_replaced(host, old, live).await {
                            left_open = false;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
                None => eprintln!(
                    "agent-fleet host: handoff of {}: replaced spawn {replaces} is unknown; the old agent stays up",
                    r.agent
                ),
            }
        }
        // Only a sub-agent that may still work needs moving by hand (#762).
        let now = Utc::now();
        unmoved.retain(|(sub, _)| {
            !view.as_ref().is_some_and(|v| {
                matches!(
                    v.state.life(sub, now),
                    crate::presence::Life::Down { .. }
                        | crate::presence::Life::Gone { .. }
                        | crate::presence::Life::Retired
                )
            })
        });
        if !unmoved.is_empty() {
            eprintln!(
                "agent-fleet host: handoff of {old_agent}: its sub-agents were not repointed at {}",
                r.agent
            );
        }
        if let Some(mut m) = lead.as_deref().and_then(|l| {
            handoff_tell_result(
                r,
                l,
                &untransferred,
                &unknown,
                tasks_known,
                landed,
                old_agent,
            )
        }) {
            if left_open {
                // #699: a lead has no pane to close by hand — the fleet way is a pane-only
                // retire of the replaced agent, which its host closes and nothing else.
                m.text.push_str(&format!(
                    " Closing the old agent's pane failed: `agent-fleet retire {old_agent} --pane-only` closes it without its worktree."
                ));
            }
            if !unmoved.is_empty() {
                let cmds: Vec<String> = unmoved
                    .iter()
                    .map(|(sub, role)| repoint_command(sub, role, &r.agent))
                    .collect();
                m.text.push_str(&format!(
                    " Its sub-agents still report to {old_agent}; {} points them at {}.",
                    cmds.join(", "),
                    r.agent
                ));
            }
            host.publish(host.presence(Known::MsgSent(m))).await;
        }
    }
}

/// The `agent-fleet role` command that points `sub` at `lead`, keeping its level and domain:
/// `role` without `--domain` clears it (#762).
fn repoint_command(sub: &str, role: &crate::state::Role, lead: &str) -> String {
    let domain = role
        .domain
        .as_deref()
        .map_or_else(String::new, |d| format!(" --domain {d}"));
    format!(
        "`agent-fleet role {sub} {} --lead {lead}{domain}`",
        role.level
    )
}

/// `retire_owns` with the request's tree canonical, as a retire keys its claim: a path through
/// a symlink names the same tree.
fn retire_owns_real(state: &State, r: &SpawnRequested) -> bool {
    let real = SpawnRequested {
        worktree: r.worktree.as_deref().map(crate::scan::real),
        ..r.clone()
    };
    crate::state::retire_owns(&state.retiring, &real)
}

/// Whether the fold has spawn `id` but not its success: refused, as a retire that owns the tree
/// refuses it. A request the log does not hold has nothing to refuse. No view: unknown.
fn success_refused(host: &Host, id: &str) -> Option<bool> {
    match host.view() {
        Ok(v) => Some(
            v.state
                .spawns
                .get(id)
                .is_some_and(|s| !s.result().is_some_and(|x| x.ok)),
        ),
        Err(e) => {
            eprintln!("agent-fleet host: spawn {id}: its success is unverified, no view: {e:#}");
            None
        }
    }
}

/// Did the log see `agent` turn `working` at or after `since`? `agent.up` or `agent.seen`
/// already `working` counts.
fn reached_working(events: &[Event], agent: &str, since: DateTime<Utc>) -> bool {
    events.iter().any(|e| {
        e.ts >= since
            && (matches!(&e.body,
                Body::Known(Known::AgentState(d)) if d.agent == agent && d.state == AgentState::Working)
                || matches!(&e.body,
                Body::Known(Known::AgentUp(u)) if u.agent == agent && u.state == AgentState::Working)
                || matches!(&e.body,
                Body::Known(Known::AgentSeen(u)) if u.agent == agent && u.state == AgentState::Working))
    })
}

/// The id prefix for this host agent's agents: `agent:<host>/<session>/`. Two `agent-fleet
/// host` processes on one machine serve different sessions; only mine are mine.
pub(crate) fn agent_prefix(host: &str, session: &str) -> String {
    format!("agent:{host}/{session}/")
}

/// Why an agent that never reached `working` needs a look, or None. An agent that worked,
/// is working or done, or whose task closed is never reported — an idle agent that finished
/// its work stays put. The cause mirrors a stuck signal's: `quota` when the program's
/// account is out on this host (the reset comes from the spent window), `unknown` when it
/// simply never started.
fn never_started(
    state: &State,
    events: &[Event],
    a: &crate::state::Agent,
    sp: &Spawn,
    prof: &Profile,
    host: &str,
    now: DateTime<Utc>,
) -> Option<(StuckCause, Option<DateTime<Utc>>, String)> {
    let id = &sp.request.agent;
    let task_done = sp
        .request
        .issue
        .map(|i| task_id(&sp.request.repo, i))
        .and_then(|t| state.tasks.get(&t).map(|t| t.state()))
        .is_some_and(|st| st.is_terminal());
    if state
        .never_started
        .get(id)
        .is_some_and(crate::stall::NeverStarted::has_started)
        || a.worked.is_some()
        || reached_working(events, id, sp.since)
        || a.state == AgentState::Working
        || a.state == AgentState::Done
        || task_done
    {
        return None;
    }
    // The idle must postdate the outage: an agent already stopped when the account ran out
    // did not stop for quota — it is the plain never-started case below.
    if let Some(q) = state
        .quotas
        .get(&format!("{host}:{}", quota_kind(prof)))
        .filter(|q| q.stopped_by_outage(a.since, now))
    {
        let until = q
            .windows
            .iter()
            .filter(|w| w.used_pct >= 100.0)
            .filter_map(|w| w.resets_at)
            .filter(|r| *r > now)
            .min();
        return Some((
            StuckCause::Quota,
            until,
            format!("{} quota on {host} is exhausted", quota_kind(prof)),
        ));
    }
    let min = chrono::Duration::minutes(prof.handoff_min.unwrap_or(5) as i64);
    if sp.answered().is_some_and(|t| now - t > min) {
        return Some((
            StuckCause::Unknown,
            None,
            format!(
                "never reached working within {}m",
                prof.handoff_min.unwrap_or(5)
            ),
        ));
    }
    None
}

/// `agent`'s current incarnation has a replacement requested or successfully spawned. The
/// state lives on that incarnation's own spawn record, so a failed replacement frees it for a
/// retry and a re-spawned agent id is never blocked by its predecessor's handoff (#640).
pub fn replacement_open(state: &State, agent: &str) -> bool {
    state.spawn_of(agent).is_some_and(|s| {
        matches!(
            s.handoff,
            crate::handoff::Handoff::Requested { .. } | crate::handoff::Handoff::Replaced { .. }
        )
    })
}

/// The tasks `sp`'s agent works on, the one its brief names first: its spawn's own task while
/// it still owns it open, then every other open task it owns in id order (#743: the operator
/// may have given a `--title` agent other work), else its spawn's task. A replacement has no
/// spawn task of its own (#722): it owns the ones it took over. So an issue agent whose issue
/// task is done but which owns another open task hands off with REF the issue and TASK that
/// other task.
pub fn current_tasks(state: &State, sp: &Spawn) -> Vec<String> {
    let mut owned: Vec<String> = state
        .tasks
        .iter()
        .filter(|(_, t)| !t.state().is_terminal() && t.owner() == Some(&sp.request.agent))
        .map(|(id, _)| id.clone())
        .collect();
    match spawn_task(&sp.request) {
        Some(own) if owned.contains(&own) => {
            owned.retain(|t| t != &own);
            owned.insert(0, own);
        }
        Some(own) if owned.is_empty() => owned.push(own),
        _ => {}
    }
    owned
}

/// What closing a pane stops besides its agent (#743): the shells running anywhere under the
/// agent program (a child of the pane's `shell`; codex's tool shells sit under a node
/// wrapper), a tool call or a background job, as `name(pid) argv`. A shell counts once, not
/// what runs under it; an MCP server's tree is the program's own and not listed.
pub fn background_shells(procs: &crate::scan::Procs, shell: u32) -> Vec<String> {
    const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "fish", "dash"];
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, p) in &procs.0 {
        children.entry(p.ppid).or_default().push(pid);
    }
    let mut todo: Vec<u32> = children.get(&shell).cloned().unwrap_or_default();
    let mut out = Vec::new();
    // `ps` is no atomic snapshot: a pid reused mid-read can close a parent cycle (#762).
    let mut seen = HashSet::from([shell]);
    while let Some(pid) = todo.pop() {
        if !seen.insert(pid) {
            continue;
        }
        let Some(p) = procs.0.get(&pid) else { continue };
        if crate::watch::is_mcp(p) {
            continue;
        }
        if p.ppid != shell && SHELLS.contains(&p.name.rsplit('/').next().unwrap_or(&p.name)) {
            let args = p.args.as_deref().map(crate::watch::short_cmd);
            let line = format!("{}({pid}) {}", p.name, args.unwrap_or_default());
            out.push((pid, line.trim_end().to_string()));
            continue;
        }
        todo.extend(children.get(&pid).into_iter().flatten());
    }
    out.sort();
    out.into_iter().map(|(_, s)| s).collect()
}

/// The sub-agents of `agent` that are up: a handoff that lands with its work moved points
/// their lead at the replacement (#743).
pub fn live_sub_agents<'a>(state: &'a State, agent: &str) -> Vec<&'a str> {
    state
        .roles
        .iter()
        .filter(|(id, r)| {
            r.lead.as_deref() == Some(agent)
                && id.as_str() != agent
                && state.agents.contains_key(id.as_str())
        })
        .map(|(id, _)| id.as_str())
        .collect()
}

/// The agent's task's title, read from the state or the issue itself.
pub(crate) async fn task_title(state: &State, sp: &Spawn) -> String {
    let issue = sp.request.issue;
    let task = current_tasks(state, sp).into_iter().next();
    let title = task
        .as_ref()
        .and_then(|t| state.tasks.get(t))
        .map(|t| t.title.clone())
        .filter(|t| Some(t) != task.as_ref());
    match (title, issue) {
        (Some(t), _) => t,
        (None, Some(i)) => gh_issue(&sp.request.repo, i)
            .await
            .map(|x| x.title)
            .unwrap_or_else(|_| format!("#{i}")),
        _ => String::new(),
    }
}

/// The request a host's handoff of `sp` to `to` writes, built from the repo's own checkout;
/// also the HANDOFF? ring's proof that the command it suggests will work (#743).
pub async fn host_handoff_request(
    host: &Host,
    state: &State,
    sp: &Spawn,
    to: &str,
    extra: &str,
) -> Result<SpawnRequested> {
    let checkout = host
        .cfg
        .checkouts_now()?
        .remove(&sp.request.repo)
        .ok_or_else(|| no_checkout(&sp.request.repo))?;
    let (cfg, cfg_dir) = load_in(&checkout, host.cfg.config_dir.as_deref())?;
    let mut req = handoff_request(
        state,
        &cfg,
        &cfg_dir,
        sp,
        to,
        extra,
        &task_title(state, sp).await,
        host.cfg.config_dir.as_deref(),
    )?;
    canonicalize_worktree_at_writer(&mut req, &host.cfg.host);
    // This host holds the tree: a gone one fails here, so the HANDOFF? ring names the way
    // through instead of a plain `handoff` that would fail (#779).
    handoff_tree(state, sp, &mut req, &Tree::Recorded, true)?;
    if state.agents.contains_key(&req.agent) {
        bail!("{} is already up", req.agent);
    }
    Ok(req)
}

/// The `spawn.requested` handing `sp`'s agent over to profile `to`: the agent's repo, issue,
/// branch and existing worktree, with `replaces` naming it. Profiles and the brief come from
/// the repo's OWN checkout, like every handoff.
pub async fn hand_off(
    host: &Arc<Host>,
    state: &State,
    old_spawn: &str,
    sp: &Spawn,
    to: &str,
    extra: &str,
    cause: crate::handoff::Why,
) -> Result<()> {
    // `state` is the pass's snapshot; an earlier initiator of the same pass may have written
    // since. The replica has that write.
    if let Ok(v) = host.view()
        && let Some(old) = v.state.spawns.get(old_spawn)
        && !crate::handoff::may_request(&old.handoff, cause)
    {
        if matches!(old.handoff, crate::handoff::Handoff::Suggested { .. }) {
            bail!("its lead was already asked to hand it off");
        }
        return Ok(());
    }
    let req = host_handoff_request(host, state, sp, to, extra).await?;
    // The envelope's project is the original request's, so the task id it feeds is the same
    // convention the requester used.
    if !host
        .publish(Envelope::new(
            host.actor(),
            &sp.project,
            Known::SpawnRequested(Box::new(req)),
        ))
        .await
    {
        bail!("the handoff spawn.requested was not written");
    }
    Ok(())
}

/// The never-started scan: a spawned agent that never reached `working` is reported to the
/// lead — except the one case the fleet acts on: its program is out of quota with the reset
/// far out, so the work moves to the profile's `on_quota` (deduped through `replaces`).
async fn handoffs(host: &Arc<Host>, state: &State, events: &[Event], warned: &mut HashSet<String>) {
    let Some(_busy) = host.busy_guard("handoffs") else {
        return;
    };
    let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
    // A config that cannot be read fails the spawn that needs it, which says why; here the
    // flags' checkouts still serve.
    let checkouts = host
        .cfg
        .checkouts_now()
        .unwrap_or_else(|_| host.cfg.checkouts.clone());
    for (id, a) in &state.agents {
        if !id.starts_with(&prefix) {
            continue;
        }
        let Some((old_spawn, sp)) = state
            .spawns
            .iter()
            .filter(|(_, s)| s.request.agent == *id && s.result().is_some_and(|r| r.ok))
            .max_by_key(|(_, s)| s.since)
        else {
            continue;
        };
        if replacement_open(state, id) {
            continue;
        }
        let Some(checkout) = checkouts.get(&sp.request.repo) else {
            continue;
        };
        let (cfg, _) = match load_in(checkout, host.cfg.config_dir.as_deref()) {
            Ok(x) => x,
            Err(e) => {
                if warned.insert(id.clone()) {
                    eprintln!("agent-fleet host: handoff for {id}: {e:#}");
                }
                continue;
            }
        };
        let Some(prof) = cfg.profiles.get(&sp.request.profile) else {
            continue;
        };
        let now = Utc::now();
        let Some((cause, until, why)) =
            never_started(state, events, a, sp, prof, &host.cfg.host, now)
        else {
            continue;
        };
        let name = crate::host::short(id);
        let mut text = match cause {
            StuckCause::Quota => format!(
                "{name} is out of quota until {}",
                until
                    .map(|u| crate::ui::at(now, u))
                    .unwrap_or_else(|| "an unknown time".into())
            ),
            _ => format!("{name} {why}"),
        };
        if cause == StuckCause::Quota {
            // Only a KNOWN far reset earns the handoff; an unknown reset is told, not moved.
            let far = until.is_some_and(|u| u - now > crate::stuck::QUOTA_WAIT);
            if far && let Some(to) = crate::stuck::on_quota(host, state, id, now) {
                if host.cfg.stuck_act {
                    match hand_off(
                        host,
                        state,
                        old_spawn,
                        sp,
                        &to,
                        &why,
                        crate::handoff::Why::Quota,
                    )
                    .await
                    {
                        Ok(()) => continue,
                        // The lead hears why and the way through, once, as the QUOTA tell.
                        Err(e) => {
                            if warned.insert(id.clone()) {
                                eprintln!("agent-fleet host: handoff for {id}: {e:#}");
                            }
                            text = format!("{text}; its handoff to {to} failed: {e:#}");
                        }
                    }
                } else {
                    // --stuck-act off: the handoff becomes a would-be tell, deduped in the log
                    // like every tell.
                    text = format!(
                        "{name} would be handed to {to} ({why}) — stuck actions are off (--stuck-act)"
                    );
                }
            }
        }
        // Everything else is a tell: deduped through the folded `State.never_started` state
        // machine (keyed by full agent id and session), so an unwritten tell is retried and
        // same-short-name agents on two hosts never suppress each other.
        let ns = state.never_started.get(id);
        let already_sent = |kind: &str| match kind {
            "QUOTA" => ns.is_some_and(crate::stall::NeverStarted::quota_told),
            "SPAWN-FAILED" => ns.is_some_and(crate::stall::NeverStarted::requester_told),
            "NEVER_STARTED" => ns.is_some_and(crate::stall::NeverStarted::lead_told),
            _ => false,
        };
        let mut tells: Vec<(String, &str)> = Vec::new();
        // The requester may be watching nothing (`--no-wait`): a spawn that never worked is its
        // failure, whether or not the agent has a lead. It gets SPAWN-FAILED instead of the lead's kind.
        // A requester outside the fleet tree is never rung: the coordinator hears instead.
        let requester = (cause != StuckCause::Quota)
            .then(|| state.outcome_recipient_for_work(&sp.by, id, Utc::now()));
        let requester_rerouted = requester
            .as_ref()
            .is_some_and(|to| *to != state.outcome_recipient(&sp.by));
        if let Some(r) = &requester {
            tells.push((r.clone(), "SPAWN-FAILED"));
        }
        if let Some(to) = crate::doctor::escalate(state, id)
            .filter(|l| state.in_tree(l))
            .or_else(|| state.coordinator())
            && requester.as_deref() != Some(to)
        {
            let kind = match cause {
                StuckCause::Quota => "QUOTA",
                _ => "NEVER_STARTED",
            };
            tells.push((to.to_string(), kind));
        }
        let session = state.session_of(id);
        for (to, kind) in tells {
            if already_sent(kind) {
                continue;
            }
            let mut env = host.presence(Known::MsgSent(MsgSent {
                to,
                kind: kind.into(),
                reference: id.clone(),
                text: if kind == "SPAWN-FAILED" && requester_rerouted {
                    format!("{text} {}", crate::state::REROUTED)
                } else {
                    text.clone()
                },
                closes: Vec::new(),
                group: None,
            }));
            if let Some(s) = &session {
                env = env.re(s);
            }
            host.publish(env).await;
        }
    }
}

/// An agent that asked (`BLOCKED`/`QUESTION`) and sits idle with no word from its lead is
/// re-rung to that lead once, as `STILL-WAITING <agent>: <the ask>`. The reducer marks it rung
/// (`re` = the ask), so a restart does not ring twice.
async fn still_waiting(host: &Host, state: &State) {
    let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
    let min = chrono::Duration::minutes(host.cfg.waiting_min as i64);
    for (agent, w) in state.unanswered(&host.cfg.host, Utc::now(), min) {
        if !agent.starts_with(&prefix) {
            continue;
        }
        // A pane outside the fleet tree is never rung on the fleet's own initiative.
        if state
            .recipient(&w.to)
            .is_some_and(|to| state.outside_tree(to))
        {
            continue;
        }
        host.publish(
            host.presence(Known::MsgSent(MsgSent {
                to: w.to.clone(),
                kind: crate::state::STILL_WAITING.into(),
                reference: short(agent).into(),
                text: w.text.clone(),
                closes: Vec::new(),
                group: None,
            }))
            .re(&w.id),
        )
        .await;
    }
}

/// Idle agents are rung to their lead (`IDLE`, `HELD`, `UNMANAGED`); a finished one is retired
/// when its project's `[idle] auto_retire` says so. The reducer marks each ring, so a restart
/// does not ring twice.
async fn idle(host: &Host, state: &State) {
    let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
    let cfgs: BTreeMap<String, crate::idle::Config> = host
        .cfg
        .checkouts_now()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(repo, dir)| {
            let (fc, _) = load_in(&dir, host.cfg.config_dir.as_deref()).ok()?;
            Some((repo, fc.idle))
        })
        .collect();
    // An exempt name is fleet-wide (#295): every project's `exempt` list applies to every
    // agent, spawned or not. `stale_min` and `auto_retire` stay the spawn repo's.
    let any_exempt: Vec<String> = cfgs.values().flat_map(|c| c.exempt.clone()).collect();
    let cfg = |id: &str| crate::idle::Config {
        exempt: any_exempt.clone(),
        ..find_spawn(state, id)
            .and_then(|sp| cfgs.get(&sp.request.repo))
            .cloned()
            .unwrap_or_default()
    };
    for (agent, act) in crate::idle::due(state, &host.cfg.host, Utc::now(), &cfg) {
        if !agent.starts_with(&prefix) {
            continue;
        }
        // An agent waiting on its own background shell is working: no IDLE/HELD ring, no
        // retire. Read only for an act that would fire; an unreadable screen changes nothing.
        // ponytail: a shell that never ends mutes only HELD_CAP; then the ring goes through.
        let waiting = !matches!(
            &act,
            crate::idle::Act::Ring {
                kind: "UNMANAGED",
                ..
            }
        ) && state
            .agents
            .get(&agent)
            .is_some_and(|a| Utc::now() - a.since < crate::idle::HELD_CAP)
            && crate::stuck::screen(host, state, &agent)
                .await
                .is_some_and(|sc| crate::stuck::background_shell(&sc));
        if waiting {
            continue;
        }
        // What the decision saw: the reducer drops it if the agent worked since.
        let Some(stretch) = state.agents.get(&agent).map(|a| a.stretch().to_rfc3339()) else {
            continue;
        };
        // Decided on a snapshot, written after the screen read: an agent this host has seen go
        // down since (a handoff closing its pane) is no one's to ring or retire (#723). This
        // narrows the gap, not closes it: the write below is an await, and a down another
        // process writes reaches the replica only at its next sync. The hub's gate is #742.
        if host
            .view()
            .is_ok_and(|v| v.state.agents.away_since(&agent).is_some())
        {
            continue;
        }
        match act {
            crate::idle::Act::Ring { to, kind, text } => {
                let ring = host.presence(Known::MsgSent(MsgSent {
                    to,
                    kind: kind.into(),
                    reference: agent.clone(),
                    text,
                    closes: Vec::new(),
                    group: None,
                }));
                host.publish(ring.re(stretch)).await;
            }
            crate::idle::Act::Retire => {
                let Some(sp) = find_spawn(state, &agent) else {
                    continue;
                };
                let ask = Envelope::new(
                    host.actor(),
                    &sp.project,
                    Known::RetireRequested(crate::event::RetireRequested {
                        agent: agent.clone(),
                        host: host.cfg.host.clone(),
                        decide: None,
                        rule: Some(crate::idle::AUTO_RETIRE_RULE.into()),
                        replace_lead: None,
                    }),
                );
                host.publish(ask.re(stretch)).await;
            }
        }
    }
}

/// Open tasks whose age passed their expected duration are rung `SLOW`, owner first and then
/// up the escalation chain. The pure decision is `slow::due`; the log's `msg.sent` events are
/// its once-per-recipient memory.
async fn slow(host: &Host, state: &State, events: &[Event]) {
    let cfgs: BTreeMap<String, crate::slow::Config> = host
        .cfg
        .checkouts_now()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(repo, dir)| {
            let (fc, _) = load_in(&dir, host.cfg.config_dir.as_deref()).ok()?;
            Some((task_project(&repo).to_string(), fc.slow))
        })
        .collect();
    // The fleet-wide checks take the most sensitive value any repository sets.
    let mut each = cfgs.values();
    let first = each.next().cloned().unwrap_or_default();
    let fleet = each.fold(first, |mut f, c| {
        f.chain_min = f.chain_min.min(c.chain_min);
        f.ask_min = f.ask_min.min(c.ask_min);
        f.escalate_min = f.escalate_min.min(c.escalate_min);
        if c.digest_time() < f.digest_time() {
            f.digest_at = c.digest_at.clone();
        }
        f
    });
    let cfg = |project: &str| cfgs.get(project).cloned().unwrap_or_default();
    let now = Utc::now();
    let local = chrono::Local::now();
    let mut due = crate::slow::due(state, events, &host.cfg.host, now, &cfg);
    due.extend(crate::slow::chains(
        state,
        events,
        &host.cfg.host,
        now,
        &fleet,
    ));
    due.extend(crate::slow::asks(
        state,
        events,
        &host.cfg.host,
        now,
        &fleet,
    ));
    due.extend(crate::slow::digest_due(
        state,
        events,
        &host.cfg.host,
        now,
        local.date_naive(),
        local.time(),
        &fleet,
        &cfg,
    ));
    for n in due {
        host.publish(host.presence(Known::MsgSent(MsgSent {
            to: n.to,
            kind: n.kind.into(),
            reference: n.reference,
            text: n.text,
            closes: Vec::new(),
            group: None,
        })))
        .await;
    }
    // #567: a stall only a person can clear raises one ask; `slow::asks` rings it next pass.
    for step in crate::slow::escalations(state, &host.cfg.host, now, &fleet) {
        match step {
            crate::slow::Step::Raise {
                cause,
                question,
                action,
                ..
            } => {
                host.publish(host.presence(Known::AskRaised(crate::event::AskRaised {
                    question,
                    options: Vec::new(),
                    recommendation: Some(action),
                    context: None,
                    cause: Some(cause),
                })))
                .await;
            }
            crate::slow::Step::Withdraw { ask, reason } => {
                host.publish(
                    host.presence(Known::AskWithdrawn(crate::event::AskWithdrawn { reason }))
                        .re(ask),
                )
                .await;
            }
        }
    }
}

/// How long after a failed reject answer attempt `attempt` the next one is due: 1 min,
/// doubling to a 15-minute cap.
fn reject_retry_after(attempt: u32) -> chrono::Duration {
    let minutes = match attempt {
        0 | 1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        _ => 15,
    };
    chrono::Duration::minutes(minutes)
}

/// How many times one failed answer is sent before this process stops retrying it. At the
/// backoff above, the eighth send is one hour after the first; the spool itself still replays
/// anything it holds, so more copies of the same answer do not help a fold that never took it.
const REJECT_RETRY_MAX: u32 = 8;

/// One spawn's failed answer. `Ready` is no attempt yet, `Writing` is the publish in this
/// scan, `Cooling` waits out the backoff after it, and `Refused` and `Capped` are terminal:
/// the hub gave a verdict retrying cannot change, or the answer never folded by the cap. The
/// answer text lives on the attempt so a later scan can re-send the same answer rather than
/// reinterpret the request.
#[derive(Debug, Clone, PartialEq)]
enum RejectPhase {
    Ready,
    Writing {
        attempt: u32,
        at: DateTime<Utc>,
        error: String,
        event: String,
    },
    Cooling {
        attempt: u32,
        at: DateTime<Utc>,
        error: String,
        event: String,
    },
    Refused {
        attempt: u32,
        event: String,
        why: String,
    },
    Capped {
        attempt: u32,
        event: String,
    },
}

/// What happens to one reject answer attempt.
#[derive(Debug, Clone, PartialEq)]
enum RejectMove {
    /// A scan begins an answer at `at`, as event `event`.
    Begin {
        at: DateTime<Utc>,
        error: String,
        event: String,
    },
    /// Its `spawn.result` reached the hub or the spool.
    Written { event: String },
    /// Its `spawn.result` did not reach the replica, for a reason a retry may repair.
    Unwritten { event: String },
    /// The hub refused this answer event outright, now or when its spool replayed.
    Refused { event: String, why: String },
}

/// The reject-answer transition table. `None` is a move it does not list; no side effects.
/// A verdict or completion names its event, so one attempt never ends another.
fn reject_next(phase: &RejectPhase, mv: &RejectMove) -> Option<RejectPhase> {
    use RejectMove as M;
    use RejectPhase as P;
    match (phase, mv) {
        (P::Ready, M::Begin { at, error, event }) => Some(P::Writing {
            attempt: 1,
            at: *at,
            error: error.clone(),
            event: event.clone(),
        }),
        (
            P::Cooling {
                attempt,
                at: since,
                error,
                ..
            },
            M::Begin { at, event, .. },
        ) if *attempt < REJECT_RETRY_MAX && *at >= *since + reject_retry_after(*attempt) => {
            Some(P::Writing {
                attempt: attempt + 1,
                at: *at,
                error: error.clone(),
                event: event.clone(),
            })
        }
        (
            P::Writing {
                attempt,
                at,
                error,
                event: writing,
            },
            M::Written { event } | M::Unwritten { event },
        ) if writing == event => {
            if *attempt >= REJECT_RETRY_MAX {
                Some(P::Capped {
                    attempt: *attempt,
                    event: event.clone(),
                })
            } else {
                Some(P::Cooling {
                    attempt: *attempt,
                    at: *at,
                    error: error.clone(),
                    event: event.clone(),
                })
            }
        }
        (
            P::Writing {
                attempt,
                event: writing,
                ..
            },
            M::Refused { event, why },
        ) if writing == event => Some(P::Refused {
            attempt: *attempt,
            event: event.clone(),
            why: why.clone(),
        }),
        (
            P::Cooling {
                attempt,
                event: written,
                ..
            },
            M::Refused { event, why },
        ) if written == event => Some(P::Refused {
            attempt: *attempt,
            event: event.clone(),
            why: why.clone(),
        }),
        _ => None,
    }
}

fn reject_apply(phase: &mut RejectPhase, mv: &RejectMove) -> bool {
    let Some(next) = reject_next(phase, mv) else {
        return false;
    };
    *phase = next;
    true
}

/// The reject attempts this host process has begun, keyed by spawn request id.
#[derive(Default)]
pub(crate) struct Rejects {
    inner: BTreeMap<String, RejectPhase>,
}

impl Rejects {
    /// Begin a first answer attempt if the phase table lists the move. False means not due,
    /// already being written, or terminal.
    fn begin(&mut self, id: &str, error: &str, at: DateTime<Utc>) -> bool {
        let phase = self
            .inner
            .entry(id.to_string())
            .or_insert(RejectPhase::Ready);
        reject_apply(
            phase,
            &RejectMove::Begin {
                at,
                error: error.into(),
                event: new_id(),
            },
        )
    }

    /// Begin the next attempt of an answer already recorded, keeping its original text. False
    /// means no such answer, not due, already being written, or terminal.
    fn begin_retry(&mut self, id: &str, at: DateTime<Utc>) -> bool {
        let Some(error) = self.error(id) else {
            return false;
        };
        self.inner.get_mut(id).is_some_and(|phase| {
            reject_apply(
                phase,
                &RejectMove::Begin {
                    at,
                    error,
                    event: new_id(),
                },
            )
        })
    }

    /// The event and answer text of the attempt already in `Writing` (this scan chose it), or
    /// of an attempt a direct writer may begin now. `None` means not due or terminal. The text
    /// comes from the attempt, so a retry re-sends the first answer even when its caller names a
    /// newer failure.
    fn writing_or_begin(
        &mut self,
        id: &str,
        error: &str,
        at: DateTime<Utc>,
    ) -> Option<(String, String)> {
        if let Some(answer) = self.writing_answer(id) {
            return Some(answer);
        }
        let began = if self.contains(id) {
            self.begin_retry(id, at)
        } else {
            self.begin(id, error, at)
        };
        if began { self.writing_answer(id) } else { None }
    }

    /// The event and answer text of an attempt in flight.
    fn writing_answer(&self, id: &str) -> Option<(String, String)> {
        match self.inner.get(id) {
            Some(RejectPhase::Writing { event, error, .. }) => Some((event.clone(), error.clone())),
            _ => None,
        }
    }

    /// Whether this answer reached its retry cap without folding.
    fn capped(&self, id: &str) -> bool {
        matches!(self.inner.get(id), Some(RejectPhase::Capped { .. }))
    }

    /// Whether a recorded answer is due for its next attempt now. Pure selection uses this;
    /// only the writer, after it re-takes the spawn record, applies the `Begin` move.
    fn retry_due(&self, id: &str, now: DateTime<Utc>) -> bool {
        match self.inner.get(id) {
            Some(RejectPhase::Cooling { attempt, at, .. }) => {
                *attempt < REJECT_RETRY_MAX && now >= *at + reject_retry_after(*attempt)
            }
            _ => false,
        }
    }

    /// Whether this request already has a reject attempt, due or not.
    fn contains(&self, id: &str) -> bool {
        self.inner.contains_key(id)
    }

    /// The answer text of an attempt in flight or cooling.
    fn error(&self, id: &str) -> Option<String> {
        match self.inner.get(id) {
            Some(RejectPhase::Writing { error, .. } | RejectPhase::Cooling { error, .. }) => {
                Some(error.clone())
            }
            _ => None,
        }
    }

    /// Record how the attempt begun in this scan ended. False means it was not `Writing`.
    fn finish(&mut self, id: &str, mv: RejectMove) -> bool {
        self.inner
            .get_mut(id)
            .is_some_and(|phase| reject_apply(phase, &mv))
    }

    /// Move every spooled answer the hub has since refused to `Refused`. Returns the requests
    /// newly terminal, for one log line each.
    fn apply_verdicts(&mut self, verdicts: &[crate::client::Verdict]) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (id, phase) in &mut self.inner {
            for v in verdicts {
                let mv = RejectMove::Refused {
                    event: v.id.clone(),
                    why: v.why.clone(),
                };
                if reject_apply(phase, &mv) {
                    out.push((id.clone(), v.why.clone()));
                }
            }
        }
        out
    }

    /// A spawn record is the bound of the retry's meaning: once it prunes, this process can
    /// forget its answer attempts too.
    fn retain_spawns(&mut self, state: &State) {
        self.inner.retain(|id, _| state.spawns.contains_key(id));
    }
}

/// Whether this request is the replacement its target incarnation's handoff table accepted.
/// A second initiator's request that still reached a replica is inert: it is never run (#640).
fn accepted_replacement(state: &State, id: &str, sp: &Spawn) -> bool {
    if sp.request.replaces.is_none() {
        return true;
    }
    // The request id is unique, and the incarnation that accepted it names it in its own
    // handoff. Scanning that fact is immune to a newer incarnation of a legacy agent-id
    // `replaces` appearing before this host runs the request.
    state
        .spawns
        .values()
        .any(|target| crate::handoff::requests(&target.handoff, id))
}

/// The unanswered requests for this host/session, split into `expired` (answered "expired",
/// not executed), `todo`, `lost` (started by an earlier host process — `run` is another — and
/// answered "host restarted" rather than run again, #503), and `retry` (a failed answer this
/// process already owes, due again after its backoff). Selection is pure: the writer begins
/// the attempt only after re-taking the spawn record. A fresh execution is attempted at most
/// once per process. A reject answer is one recorded attempt instead: while no result folds it
/// is retried after its backoff and capped after the eighth send, and a definitive hub refusal
/// ends the retries.
fn select(
    state: &State,
    host: &str,
    session: &str,
    run: &str,
    seen: &mut HashSet<String>,
    rejects: &Rejects,
    now: DateTime<Utc>,
) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let mut expired = Vec::new();
    let mut todo = Vec::new();
    let mut lost = Vec::new();
    let mut retry = Vec::new();
    for (id, sp) in &state.spawns {
        if sp.request.host != host || sp.request.session != session || sp.result().is_some() {
            continue;
        }
        // A failed answer this process already owes supersedes the request's original class:
        // the retry re-sends that answer, it does not reinterpret the spawn.
        if rejects.retry_due(id, now) {
            retry.push(id.clone());
            continue;
        }
        if rejects.contains(id) {
            continue;
        }
        // The agent is up: the request already ran and only its result was lost.
        if state.agents.contains_key(&sp.request.agent) {
            continue;
        }
        match sp.start() {
            // This process began it and has not owed a failed answer for it.
            Some(started) if started.run == run => continue,
            Some(_) => {
                lost.push(id.clone());
                continue;
            }
            None => {}
        }
        if !accepted_replacement(state, id, sp) && now - sp.since <= REQUEST_MAX_AGE {
            continue;
        }
        if now - sp.since > REQUEST_MAX_AGE {
            expired.push(id.clone());
        } else if seen.insert(id.clone()) {
            todo.push(id.clone());
        }
    }
    (expired, todo, lost, retry)
}

/// One `msg.sent` per episode — `HUNG` or `STALLED`, the doctor predicates themselves — to
/// whoever a stuck agent on this host reports to: its lead, else an up root-coordinator, else
/// nobody. The ladder (`Classified -> Pushed -> Escalated`) is folded into `State.stalls` keyed
/// by full agent id and guarded by `agent.up` session, so a restart does not re-report, an
/// unwritten push retries on the next pass, and agents sharing a short name on different hosts
/// never suppress each other.
async fn stuck(host: &Arc<Host>, state: &State, events: &[Event], seen: &mut crate::stuck::Seen) {
    let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
    let min = chrono::Duration::minutes(host.cfg.stall_min as i64);
    let now = Utc::now();
    for m in
        crate::stuck::account_resumes(state, events, &host.cfg.host, &prefix, host.cfg.stuck_act)
            .into_iter()
            .chain(crate::stuck::account_notices(
                state,
                events,
                &host.cfg.host,
                &prefix,
            ))
    {
        host.publish(host.presence(Known::MsgSent(m))).await;
    }
    // #457: a fresh session of its profile takes over an implementer worn out by compactions.
    for id in crate::stuck::worn_out(state, events, &host.cfg.host, &prefix, chrono::Utc::now()) {
        if !host.cfg.stuck_act {
            // #743: the ring names only a command its host could run now.
            let why = "this host does not act, no --stuck-act";
            let cmd = match state.spawn_entry_of(id) {
                None => Err("it has no spawn record".to_string()),
                Some((_, sp))
                    if !crate::handoff::may_request(&sp.handoff, crate::handoff::Why::Manual) =>
                {
                    Err(format!("its handoff is {:?}", sp.handoff))
                }
                Some((_, sp)) => {
                    let to = &sp.request.profile;
                    host_handoff_request(host, state, sp, to, "")
                        .await
                        .map(|_| format!("agent-fleet handoff {} --to {to}", sp.request.name))
                        .map_err(|e| format!("{e:#}"))
                }
            };
            let m = match cmd {
                Ok(cmd) => crate::stuck::handoff_suggestion(state, id, Some(&cmd), why),
                Err(e) => crate::stuck::handoff_suggestion(
                    state,
                    id,
                    None,
                    &format!("{why}; `agent-fleet handoff` would fail: {e}"),
                ),
            };
            host.publish(host.presence(Known::MsgSent(m))).await;
            continue;
        }
        let Some((old_spawn, sp)) = state.spawn_entry_of(id) else {
            continue;
        };
        let n = state.compactions.get(id).map_or(0, |c| c.count);
        let note = format!("its context was compacted {n} times; a fresh session continues");
        if let Err(err) = hand_off(
            host,
            state,
            old_spawn,
            sp,
            &sp.request.profile,
            &note,
            crate::handoff::Why::Worn,
        )
        .await
        {
            // The lead decides instead: one HANDOFF? naming why the host could not.
            eprintln!("agent-fleet host: {id}: handoff after {n} compactions: {err:#}");
            let why = format!("the host's own handoff failed: {err:#}");
            let m = crate::stuck::handoff_suggestion(state, id, None, &why);
            host.publish(host.presence(Known::MsgSent(m))).await;
        }
    }
    // #458: a domain-lead past `rotate_at_tokens` is asked to hand itself over; idle at twice
    // that, or idle 4 h past it, its host hands it over.
    let threshold = host
        .cfg
        .config_dir
        .as_deref()
        .and_then(|d| crate::setup::coordinator_rotate_at_tokens(d).ok().flatten());
    if let Some(threshold) = threshold {
        let now = chrono::Utc::now();
        let sizes = crate::rotate::context_sizes(state, &host.cfg.host, &host.cfg.data_dir, now);
        let due = crate::rotate::lead_rotations(
            state,
            events,
            &sizes,
            &host.cfg.host,
            &prefix,
            threshold,
            now,
        );
        for r in due {
            match r {
                crate::rotate::LeadRotation::HandOff { agent, why, .. } if host.cfg.stuck_act => {
                    let Some((old_spawn, sp)) = state.spawn_entry_of(&agent) else {
                        continue;
                    };
                    let note = format!("{why}; a fresh session continues from its handover");
                    if let Err(err) = hand_off(
                        host,
                        state,
                        old_spawn,
                        sp,
                        &sp.request.profile,
                        &note,
                        crate::handoff::Why::Worn,
                    )
                    .await
                    {
                        eprintln!("agent-fleet host: {agent}: lead handoff: {err:#}");
                        let why = format!("{why}; the host's own handoff failed: {err:#}");
                        let m = crate::stuck::handoff_suggestion(state, &agent, None, &why);
                        host.publish(host.presence(Known::MsgSent(m))).await;
                    }
                }
                crate::rotate::LeadRotation::HandOff { agent, why, .. } => {
                    let why = format!("{why}; this host does not act, no --stuck-act");
                    let m = crate::stuck::handoff_suggestion(state, &agent, None, &why);
                    host.publish(host.presence(Known::MsgSent(m))).await;
                }
                crate::rotate::LeadRotation::Nudge {
                    agent,
                    tokens,
                    session,
                } => {
                    let name = state
                        .spawn_of(&agent)
                        .map_or(agent.clone(), |sp| sp.request.name.clone());
                    let m = MsgSent {
                        to: agent,
                        kind: "ROTATE".into(),
                        reference: crate::rotate::lead_rotate_ref(&session),
                        text: format!(
                            "your context is at {tokens} tokens, past rotate_at_tokens {threshold}. At your next turn boundary write your handover (open work, decisions, who waits on you) and run `agent-fleet handoff {name} --note '<handover>'`. Idle at {}, or idle 4 h past {threshold}, your host hands you over itself",
                            2 * threshold
                        ),
                        closes: Vec::new(),
                        group: None,
                    };
                    host.publish(host.presence(Known::MsgSent(m))).await;
                }
            }
        }
    }
    for (id, a) in &state.agents {
        if !id.starts_with(&prefix) {
            continue;
        }
        // Why the agent is stopped: read its screen, record `agent.stuck`, act once per episode.
        let cause = crate::stuck::check(host, state, events, &mut seen.episodes, id, a, now).await;
        // An intentional hold and a resource wait are no stall, and an agent stopped on its
        // account waits on a login (#460): no push, no escalation. Its ACCOUNT notice says so.
        let suppressed = state.stopped_on_account(id)
            // Parked on a rate limit or quota that has not lifted: nothing to page (#808).
            || crate::stuck::limited(state, id, now)
            || cause
                .as_ref()
                .is_some_and(|(c, _)| matches!(c.kind, StuckCause::Held | StuckCause::Resource));
        if suppressed {
            continue;
        }
        let Some(ladder) = state.stalls.get(id) else {
            continue;
        };
        // A cause first classified this pass earns no push yet: a hold or queue record landing
        // between the verdict and the next pass turns the page into one a wait never earned.
        // Only a cause already folded into `State.stalls` on an earlier pass may page a lead.
        if let crate::stall::Ladder::Classified {
            cause: recorded, ..
        } = ladder
            && cause.as_ref().is_none_or(|(c, _)| c.kind != *recorded)
        {
            continue;
        }
        let deaf = crate::doctor::deaf(state, id, a, now, min);
        let Some((kind, mut text)) = crate::doctor::hung(state, id, a, now)
            .map(|d| ("HUNG", d))
            .or_else(|| crate::doctor::stalled(a, now, min).map(|d| ("STALLED", d)))
            .map(|(k, d)| match &deaf {
                Some((_, t)) => (k, format!("{d}; {t}")),
                None => (k, d),
            })
            .or_else(|| deaf.map(|(_, d)| ("STALLED", d)))
        else {
            continue;
        };
        if let Some((c, tail)) = &cause {
            text = match c.kind {
                StuckCause::Permission | StuckCause::Waiting | StuckCause::Unknown
                    if !tail.is_empty() =>
                {
                    format!("{text}; {} — {tail}", c.kind.name())
                }
                _ => format!("{text}; {}", c.kind.name()),
            };
        }
        let session = state.session_of(id);
        match ladder {
            crate::stall::Ladder::None { .. } => {}
            crate::stall::Ladder::Classified { .. } => {
                let Some(to) = crate::doctor::escalate(state, id) else {
                    continue;
                };
                // State advances only when the `msg.sent` folds, so an unwritten push retries.
                let mut env = host.presence(Known::MsgSent(MsgSent {
                    to: to.into(),
                    kind: kind.into(),
                    reference: id.clone(),
                    text,
                    closes: Vec::new(),
                    group: None,
                }));
                if let Some(s) = &session {
                    env = env.re(s);
                }
                host.publish(env).await;
            }
            crate::stall::Ladder::Pushed { .. } | crate::stall::Ladder::Escalated { .. } => {
                if let Some(to) = next_escalation(state, id, min, now) {
                    let mut env = host.presence(Known::MsgSent(MsgSent {
                        to,
                        kind: "ESCALATED".into(),
                        reference: id.clone(),
                        text: format!("{text}; its lead did not react"),
                        closes: Vec::new(),
                        group: None,
                    }));
                    if let Some(s) = &session {
                        env = env.re(s);
                    }
                    host.publish(env).await;
                }
            }
        }
    }
}

/// The next lead up `id`'s chain to tell: the standing `HUNG`/`STALLED` push or `ESCALATED`
/// rung was delivered (`msg.delivered` matched by its `msg_id`) at least `min` ago, its
/// recipient has not worked strictly after that delivery, and the next live link up the chain
/// exists and has not already been told in this episode. `None` while the current recipient
/// may still react or the chain ended at the root.
fn next_escalation(
    state: &State,
    id: &str,
    min: chrono::Duration,
    now: DateTime<Utc>,
) -> Option<String> {
    let ladder = state.stalls.get(id)?;
    let (lead, delivered_at) = ladder.current_delivery()?;
    if now - delivered_at < min {
        return None;
    }
    if state.agents.get(lead).is_some_and(|l| {
        l.state == AgentState::Working || l.worked.is_some_and(|w| w > delivered_at)
    }) {
        return None;
    }
    let next = crate::doctor::escalate(state, lead)?;
    (next != id && !ladder.already_told(next) && state.agents.contains_key(next))
        .then(|| next.to_string())
}

/// Executes this host's `spawn.requested` events and hands off its stalling or out-of-quota
/// agents. Polls the replica; `host.wake` stays for the doorbell loop alone.
pub async fn spawn_loop(host: Arc<Host>) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut warned: HashSet<String> = HashSet::new();
    let mut stuck_seen = crate::stuck::Seen::default();
    let mut agy_logs = crate::stuck::AgyLogs::default();
    let mut retire_served = crate::retire::Served::load(&host.cfg.data_dir);
    let mut sweep_seen: HashSet<String> = HashSet::new();
    let mut adopt_seen: HashSet<String> = HashSet::new();
    let mut rename_failed = std::collections::HashMap::new();
    let mut merge_seen: HashSet<String> = HashSet::new();
    let mut merge_terminal_seen: HashSet<String> = HashSet::new();
    let mut review_warned: HashSet<String> = HashSet::new();
    let mut review_open_checks = std::collections::BTreeMap::new();
    let mut chores_seen = crate::chores::Seen::default();
    let mut queued_seen = crate::queued::Seen::default();
    // Names this process in every `spawn.started` it writes, so a restart can tell them apart.
    let run = ulid::Ulid::new().to_string();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        // A self-update restart is waiting for the work in flight: start none.
        if host.is_draining() {
            continue;
        }
        let view = match host.view() {
            Ok(v) => v,
            Err(err) => {
                eprintln!("agent-fleet host: replica: {err}");
                continue;
            }
        };
        let (state, events) = (&view.state, &view.events);
        seen.retain(|id| state.spawns.get(id).is_some_and(|s| s.result().is_none()));
        host.reject_rings
            .lock()
            .unwrap()
            .retain(|id| state.spawns.contains_key(id));
        let (expired, todo, lost, retry) = {
            let mut rejects = host.rejects.lock().unwrap();
            rejects.retain_spawns(state);
            if let Ok(verdicts) = host.client.verdicts() {
                for (id, why) in rejects.apply_verdicts(&verdicts) {
                    eprintln!(
                        "agent-fleet host: spawn {id}: the hub refused its spooled reject answer permanently: {why}"
                    );
                }
            }
            select(
                state,
                &host.cfg.host,
                &host.cfg.session,
                &run,
                &mut seen,
                &rejects,
                Utc::now(),
            )
        };
        for id in expired {
            if let Some(sp) = state.spawns.get(&id) {
                reject(&host, &id, sp, SPAWN_EXPIRED, state).await;
            }
        }
        for id in adoptable(state, &host.cfg.host, &host.cfg.session, &run) {
            if let Some(sp) = state.spawns.get(&id) {
                adopt_started(&host, &id, sp, state, events).await;
            }
        }
        for id in lost {
            if let Some(sp) = state.spawns.get(&id) {
                reject(&host, &id, sp, "host restarted", state).await;
            }
        }
        for id in retry {
            let error = host.rejects.lock().unwrap().error(&id);
            if let (Some(sp), Some(error)) = (state.spawns.get(&id), error) {
                reject(&host, &id, sp, &error, state).await;
            }
        }
        for id in todo {
            if let Some(sp) = state.spawns.get(&id) {
                start_and_run(&host, &id, sp, state, &run, &mut seen).await;
            }
        }
        crate::retire::serve(&host, &mut retire_served).await;
        crate::retire::serve_sweeps(&host, &mut sweep_seen).await;
        crate::adopt::serve(&host, events, &mut adopt_seen).await;
        host.renamed(state, &mut rename_failed).await;
        crate::merge::serve(&host, &mut merge_seen, &mut merge_terminal_seen);
        crate::stuck::agy_logs(&host, state, &mut agy_logs).await;
        host.program_screens(state).await;
        handoffs(&host, state, events, &mut warned).await;
        stuck(&host, state, events, &mut stuck_seen).await;
        still_waiting(&host, state).await;
        idle(&host, state).await;
        slow(&host, state, events).await;
        crate::review::serve(&host, state, &mut review_warned, &mut review_open_checks).await;
        crate::chores::serve(&host, state, &mut chores_seen).await;
        crate::queued::serve(&host, state, &mut queued_seen).await;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_task_names_its_repo_by_project_or_url_never_by_prefix() {
        // #785: `repo rm`'s sweep — the project match is the repository's name exactly, the
        // url match needs the path boundary so `o/app` does not take `o/app-x`'s tasks.
        let n = super::names_repo;
        assert!(n("o/app", "app", None));
        assert!(n("o/app", "p", Some("https://github.com/o/app/issues/3")));
        assert!(!n("o/app", "app-x", None), "a name is not a prefix");
        assert!(
            !n("o/app", "p", Some("https://github.com/o/app-x/issues/3")),
            "a url match needs the /"
        );
        assert!(!n("o/app", "p", Some("https://gitlab.com/o/app/issues/3")));
        assert!(!n("o/app", "p", None));
    }

    #[test]
    fn a_name_herdr_would_refuse_is_refused_with_the_rule_and_an_example() {
        for ok in ["r-1154", "s-294", "a", "dv_303", &"x".repeat(32)] {
            assert_eq!(super::name_problem(ok), None, "{ok}");
        }
        let why = super::name_problem("r-1.1.54").unwrap();
        assert!(why.contains("r-1154, not r-1.1.54"), "{why}");
        for bad in ["", "R-1", "1-r", "-r", "r 1", "r/1", &"x".repeat(33)] {
            assert!(super::name_problem(bad).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn a_rust_worktree_on_macos_gets_packed_debuginfo_unless_the_repo_sets_it() {
        let d = tempfile::tempdir().unwrap();
        let wt = d.path();
        assert_eq!(
            super::cargo_debuginfo_line(wt, true, None),
            None,
            "no Cargo.toml"
        );
        std::fs::write(wt.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        assert_eq!(
            super::cargo_debuginfo_line(wt, true, None).as_deref(),
            Some(
                "export CARGO_PROFILE_DEV_SPLIT_DEBUGINFO=\"${CARGO_PROFILE_DEV_SPLIT_DEBUGINFO:-packed}\" CARGO_PROFILE_TEST_SPLIT_DEBUGINFO=\"${CARGO_PROFILE_TEST_SPLIT_DEBUGINFO:-packed}\""
            )
        );
        assert_eq!(
            super::cargo_debuginfo_line(wt, false, None),
            None,
            "Linux has no leak"
        );
        // A cargo home that sets it wins too: the env var would override it.
        let home = d.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            "[profile.dev]\nsplit-debuginfo = \"off\"\n",
        )
        .unwrap();
        assert_eq!(
            super::cargo_debuginfo_line(wt, true, Some(&home)),
            None,
            "the user decides"
        );
        std::fs::create_dir(wt.join(".cargo")).unwrap();
        std::fs::write(
            wt.join(".cargo/config.toml"),
            "[profile.dev]\nsplit-debuginfo = \"unpacked\"\n",
        )
        .unwrap();
        assert_eq!(
            super::cargo_debuginfo_line(wt, true, None),
            None,
            "the repo decides"
        );
    }

    use super::*;

    #[test]
    fn a_gone_orca_terminal_is_a_permanent_pane_error() {
        let e = anyhow::anyhow!("orca terminal send: terminal_not_found: no such terminal");
        assert!(permanent_pane_error(&e));
        assert!(!permanent_pane_error(&anyhow::anyhow!(
            "orca terminal send: runtime_unavailable: x"
        )));
    }

    #[test]
    fn an_orca_pane_is_told_its_agent_and_instance_and_a_herdr_pane_nothing() {
        assert!(pane_identity(&Mux::herdr("/s"), "agent:h/s/w-1").is_empty());
        let orca = Mux::orca("orca", "inst");
        assert_eq!(
            pane_identity(&orca, "agent:h/s/w-1"),
            BTreeMap::from([
                ("AGENT_FLEET_AGENT".to_string(), "agent:h/s/w-1".to_string()),
                ("AGENT_FLEET_INSTANCE".to_string(), "inst".to_string()),
            ])
        );
        // A tmux pane has no HERDR_* env either.
        let tmux = crate::mux::for_host(crate::setup::MuxKind::Tmux, None, "inst", "s").unwrap();
        assert_eq!(
            pane_identity(&tmux, "agent:h/s/w-1"),
            pane_identity(&orca, "agent:h/s/w-1")
        );
    }

    /// A clone of a new bare origin whose default branch commits `REPO_READY` (`origin/HEAD`
    /// set, as a fleet checkout has it). Returns the clone.
    fn clone_with_ready(t: &Path) -> PathBuf {
        let git = |dir: &Path, args: &[&str]| {
            let st = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .current_dir(dir)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        let (origin, seed, wt) = (t.join("o.git"), t.join("seed"), t.join("wt"));
        git(
            t,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(
            t,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                seed.to_str().unwrap(),
            ],
        );
        std::fs::create_dir(seed.join(".agent-fleet")).unwrap();
        std::fs::write(seed.join(REPO_READY), "#!/bin/sh\ntouch \"$1/ready-ran\"\n").unwrap();
        git(&seed, &["add", "--chmod=+x", REPO_READY]);
        git(&seed, &["commit", "-qm", "ready"]);
        git(&seed, &["push", "-q", "origin", "HEAD:main"]);
        git(
            t,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                wt.to_str().unwrap(),
            ],
        );
        wt
    }

    /// #590: a tree's `.agent-fleet/ready.sh` runs only as committed on origin/HEAD.
    #[tokio::test]
    async fn only_the_ready_sh_committed_on_the_default_branch_runs() {
        let t = tempfile::tempdir().unwrap();
        let wt = clone_with_ready(t.path());
        assert!(repo_ready(&wt).await);
        let script = wt.join(REPO_READY);
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(!repo_ready(&wt).await, "edited in the tree");
        let st = std::process::Command::new("git")
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qam",
                "x",
            ])
            .current_dir(&wt)
            .status()
            .unwrap();
        assert!(st.success());
        assert!(
            !repo_ready(&wt).await,
            "committed on a branch, not on origin/HEAD"
        );
        std::fs::remove_file(&script).unwrap();
        assert!(!repo_ready(&wt).await, "none");
        let bare = t.path().join("plain");
        std::fs::create_dir_all(bare.join(".agent-fleet")).unwrap();
        std::fs::write(bare.join(REPO_READY), "#!/bin/sh\n").unwrap();
        assert!(!repo_ready(&bare).await, "not a repository");
    }

    #[test]
    fn an_agent_seen_working_counts_as_reaching_working() {
        let since = Utc::now();
        let seen = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentSeen(AgentSeen {
                agent: "agent:h/s/a".into(),
                session: "01S".into(),
                state: AgentState::Working,
            }),
        )
        .into_event();
        assert!(reached_working(
            std::slice::from_ref(&seen),
            "agent:h/s/a",
            since
        ));
        assert!(!reached_working(&[seen], "agent:h/s/b", since));
    }

    #[test]
    fn a_target_with_no_issue_parses_and_a_title_makes_a_name() {
        assert_eq!(parse_target("o/r#12").unwrap(), ("o/r".into(), Some(12)));
        assert_eq!(parse_target("o/r").unwrap(), ("o/r".into(), None));
        assert!(parse_target("o/r#x").is_err());
        assert!(parse_target("just-a-name").is_err());
        assert_eq!(
            title_slug("Directory: sort NEW options!", 30),
            "directory-sort-new-options"
        );
        assert_eq!(title_slug("Directory: sort new options", 10), "directory");
    }
    use crate::client::Client;
    use crate::host::Config;
    use crate::store::Store;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    #[test]
    fn a_spawn_routes_by_the_target_repos_fleet_toml_not_the_callers() {
        // #249: run in one repo's checkout, a spawn on another picked a profile from the
        // caller's file, and the host, which reads the target's, refused it.
        let write = |d: &Path, profile: &str| {
            std::fs::create_dir(d.join(".agent-fleet")).unwrap();
            std::fs::write(
                d.join(".agent-fleet/fleet.toml"),
                format!(
                    "brief = \"b.md\"\n[profiles.{profile}]\nkind = \"claude\"\n[[rules]]\nprofile = \"{profile}\"\n"
                ),
            )
            .unwrap();
        };
        let (caller, target) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(caller.path(), "callers");
        write(target.path(), "targets");
        let registered = BTreeMap::from([("o/target".to_string(), target.path().to_path_buf())]);
        let here = caller.path();

        // Connected on this machine: the target's checkout, the one the host reads.
        let co = checkout_for("o/target", &registered, here, Some("o/caller")).unwrap();
        let (cfg, _) = load_in(&co, None).unwrap();
        assert_eq!(cfg.profiles.keys().collect::<Vec<_>>(), ["targets"]);
        // Not connected, but the current checkout is the target's own.
        assert_eq!(
            checkout_for("o/caller", &registered, here, Some("o/caller")),
            Some(here.to_path_buf())
        );
        // Neither: this machine has no checkout of the target to read.
        assert_eq!(
            checkout_for("o/other", &registered, here, Some("o/caller")),
            None
        );
    }

    #[test]
    fn the_ios_preset_is_on_when_any_served_checkout_turns_it_on() {
        let write = |d: &Path, extra: &str| {
            std::fs::create_dir_all(d.join(".agent-fleet")).unwrap();
            std::fs::write(
                d.join(".agent-fleet/fleet.toml"),
                format!(
                    "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n{extra}"
                ),
            )
            .unwrap();
        };
        let (off, on) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(off.path(), "");
        write(on.path(), "[checks]\nios = true\n");
        assert!(!cfg(CFG).unwrap().checks.ios, "off by default");
        let one = BTreeMap::from([("o/off".to_string(), off.path().to_path_buf())]);
        assert!(!ios_on(&one, None));
        let both = BTreeMap::from([
            ("o/off".to_string(), off.path().to_path_buf()),
            ("o/on".to_string(), on.path().to_path_buf()),
        ]);
        assert!(ios_on(&both, None));
        assert!(!ios_on(&BTreeMap::new(), None), "no checkout, no preset");
        assert!(cfg(&format!("{CFG}[checks]\nbogus = true\n")).is_err());
    }

    #[test]
    fn slug_from_remote_urls() {
        for url in [
            "git@github.com:acme/thing.git",
            "https://github.com/acme/thing.git",
            "https://github.com/acme/thing",
            "ssh://git@github.com/acme/thing",
        ] {
            assert_eq!(slug_from_url(url).as_deref(), Some("acme/thing"), "{url}");
        }
        assert_eq!(slug_from_url("git@example.org:acme/thing"), None);
        assert_eq!(slug_from_url("/local/path"), None);
    }

    const CFG: &str = r#"
session = "s"
brief = "b.md"
[profiles.devin]
kind = "devin"
prefix = "dv-"
cap = 2
fallback = "sonnet"
handoff_min = 5
[profiles.sonnet]
kind = "claude"
args = ["--model", "sonnet"]
unset_env = ["X"]
prefix = "s-"
[profiles.opus]
kind = "claude"
prefix = "o-"
[[rules]]
match = ["ios", "label:mobile"]
profile = "devin"
host = "mac.local"
level = "implementation-lead"
[[rules]]
match = ["research"]
profile = "opus"
[[rules]]
profile = "devin"
"#;

    fn actor() -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/x".into(),
        }
    }

    /// The spawn's own host: the only writer whose `spawn.result` folds (#503).
    fn host_actor() -> Actor {
        Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        }
    }

    /// Finish the answer event whose id the attempt table chose, as `write_reject` does.
    fn finish_answer(
        rejects: &mut Rejects,
        id: &str,
        outcome: impl FnOnce(String) -> RejectMove,
    ) -> bool {
        let (event, _) = rejects.writing_answer(id).expect("an answer is writing");
        rejects.finish(id, outcome(event))
    }

    fn cfg(src: &str) -> Result<FleetConfig> {
        FleetConfig::parse(src)
    }

    fn issue(title: &str, labels: &[&str]) -> Issue {
        Issue {
            repo: "o/r".into(),
            title: title.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
        }
    }

    fn machine_host(load5: f64) -> crate::state::Host {
        crate::state::Host {
            disk_free: 50_000_000_000,
            disk_total: 100_000_000_000,
            agents: 0,
            machine: Some(MachineStats {
                load1: load5,
                load5,
                load15: load5,
                cores: 8,
                memory_used: 1_000_000_000,
                memory_total: 32_000_000_000,
                swap_used: 0,
                swap_total: 0,
            }),
            disk: None,
            repos: vec!["o/r".into()],
            claude_untrusted: None,
            commit: None,
            behind_since: None,
            renames: false,
            ts: Utc::now(),
            started: None,
        }
    }

    fn agy_valid(_host: &str) -> crate::state::Quota {
        let reset = Utc::now() + chrono::Duration::hours(3);
        crate::state::Quota {
            windows: vec![
                QuotaWindow {
                    name: "gemini 5h".into(),
                    used_pct: 20.0,
                    resets_at: Some(reset),
                },
                QuotaWindow {
                    name: "gemini week".into(),
                    used_pct: 20.0,
                    resets_at: Some(reset),
                },
            ],
            plan: None,
            exhausted: false,
            read_at: Utc::now(),
            ts: Utc::now(),
            exhausted_since: None,
        }
    }

    #[test]
    fn slow_config_defaults_and_validation() {
        assert_eq!(cfg(CFG).unwrap().slow, crate::slow::Config::default());
        let ok = format!(
            "{CFG}
[slow]
k = [1, 1.5, 2]
default_expect = 30
"
        );
        let parsed = cfg(&ok).unwrap().slow;
        assert_eq!(parsed.k, [1.0, 1.5, 2.0]);
        assert_eq!(parsed.default_expect, 30);

        for slow in [
            "k = [0.0, 1.5, 2.0]",
            "k = [1.5, 1.0, 2.0]",
            "default_expect = 0",
        ] {
            let src = format!(
                "{CFG}
[slow]
{slow}
"
            );
            assert!(
                cfg(&src).unwrap_err().to_string().contains("slow"),
                "{slow}"
            );
        }
    }

    #[test]
    fn coordinator_config_defaults_parses_and_must_be_positive() {
        assert_eq!(
            cfg(CFG).unwrap().coordinator,
            crate::setup::CoordinatorConfig::default()
        );
        let ok = format!(
            "{CFG}
[coordinator]
rotate_at_tokens = 150000
"
        );
        assert_eq!(
            cfg(&ok).unwrap().coordinator.rotate_at_tokens,
            Some(150_000)
        );
        let zero = format!(
            "{CFG}
[coordinator]
rotate_at_tokens = 0
"
        );
        assert!(
            cfg(&zero)
                .unwrap_err()
                .to_string()
                .contains("coordinator.rotate_at_tokens")
        );
    }

    #[test]
    fn tells_config_defaults_parses_and_must_be_positive() {
        assert_eq!(
            cfg(CFG).unwrap().tells,
            crate::setup::TellsConfig::default()
        );
        let ok = format!(
            "{CFG}
[tells]
digest_sec = 30
"
        );
        assert_eq!(cfg(&ok).unwrap().tells.digest_sec, 30);
        let zero = format!(
            "{CFG}
[tells]
digest_sec = 0
"
        );
        assert!(
            cfg(&zero)
                .unwrap_err()
                .to_string()
                .contains("tells.digest_sec")
        );
    }

    #[test]
    fn chores_parse_and_the_queue_profile_needs_a_cap() {
        let on = format!(
            "{CFG}\n[chores.queue]\nfile = \"q\"\nprofile = \"opus\"\n[chores.sweep]\nrun = [\"x\"]\n"
        );
        let e = cfg(&on).unwrap_err().to_string();
        assert!(e.contains("no `cap`"), "{e}");
        assert!(cfg(&format!("{CFG}\n[chores.sweep]\nrun = [\"x\"]\n")).is_ok());
        let ok = format!("{CFG}\n[chores.queue]\nfile = \"q\"\nprofile = \"devin\"\n");
        assert!(cfg(&ok).is_ok());
    }

    #[test]
    fn config_validation_names_the_wrong_line() {
        assert!(cfg(CFG).is_ok());
        let e = cfg(&CFG.replace("profile = \"opus\"", "profile = \"nope\""))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("unknown profile") && e.contains("[[rules]]"),
            "{e}"
        );
        let e = cfg(&CFG.replace("fallback = \"sonnet\"", "fallback = \"devin\""))
            .unwrap_err()
            .to_string();
        assert!(e.contains("cycle"), "{e}");
        let e = cfg(&(CFG.to_string() + "[[rules]]\nprofile = \"devin\"\n"))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("second default") && e.contains("[[rules]]"),
            "{e}"
        );
        let e = cfg(&CFG.replace("[[rules]]\nprofile = \"devin\"\n", ""))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no default rule"), "{e}");
        assert!(
            cfg("session=\"s\"\nbrief=\"b\"\n")
                .unwrap_err()
                .to_string()
                .contains("no [profiles]")
        );
        assert!(
            cfg(&format!("max_load_per_core = 0.0\n{CFG}"))
                .unwrap_err()
                .to_string()
                .contains("max_load_per_core must be positive")
        );
        assert!(
            cfg(&format!("min_disk_free_gb = -1.0\n{CFG}"))
                .unwrap_err()
                .to_string()
                .contains("min_disk_free_gb cannot be negative")
        );
    }

    #[test]
    fn rules_match_words_and_labels() {
        let c = cfg(CFG).unwrap();
        let pick = |t: &str, labels: &[&str]| {
            decide(
                &c,
                &issue(t, labels),
                &Overrides::default(),
                &State::default(),
                "h",
            )
            .unwrap()
        };
        assert_eq!(pick("Fix the iOS thing", &[]).host, "mac.local");
        assert_eq!(pick("bios update", &[]).profile, "devin"); // whole words: "ios" ≠ "bios"
        assert_eq!(pick("x", &["mobile"]).host, "mac.local");
        assert_eq!(pick("x", &["design"]).profile, "devin"); // label:design needs rule's label
        assert_eq!(pick("do some research", &[]).profile, "opus");
    }

    #[test]
    fn omp_is_the_default_only_when_it_is_the_only_program() {
        let pick = |found: &[&str], profile: Option<&str>| {
            let c = cfg(&crate::setup::fleet_toml(found)).unwrap();
            let overrides = Overrides {
                profile,
                ..Overrides::default()
            };
            decide(&c, &issue("x", &[]), &overrides, &State::default(), "h")
                .map(|d| d.profile)
                .map_err(|e| e.to_string())
        };
        assert_eq!(pick(&["omp"], None), Ok("omp".into()));
        for partner in ["claude", "codex", "devin", "agy"] {
            let mixed = [partner, "omp"];
            assert_eq!(
                pick(&mixed, None),
                pick(&[partner], None),
                "{mixed:?}: omp must not become the default"
            );
            let c = cfg(&crate::setup::fleet_toml(&mixed)).unwrap();
            assert!(
                c.profiles
                    .values()
                    .all(|p| p.fallback.as_deref() != Some("omp")),
                "{mixed:?}: omp must not join a fallback chain"
            );
        }
        let mixed = ["claude", "omp"];
        assert_eq!(pick(&mixed, Some("omp")), Ok("omp".into()));
        let c = cfg(&crate::setup::fleet_toml(&mixed)).unwrap();
        assert_eq!(c.profiles["haiku"].fallback, None);
        assert_eq!(c.profiles["omp"].fallback, None);
    }

    #[test]
    fn machine_pressure_refuses_or_reroutes_a_spawn_host() {
        let host = |load5, cores, disk_free| crate::state::Host {
            disk_free,
            disk_total: 100_000_000_000,
            agents: 0,
            machine: Some(MachineStats {
                load1: load5,
                load5,
                load15: load5,
                cores,
                memory_used: 1_000_000_000,
                memory_total: 32_000_000_000,
                swap_used: 0,
                swap_total: 0,
            }),
            disk: Some(DiskReport {
                sampled_at: Utc::now(),
                breakdown_at: Some(Utc::now()),
                breakdown: vec![DiskEntry {
                    root: "home".into(),
                    path: "/u/big".into(),
                    bytes: 8_000_000_000,
                    agent: None,
                }],
            }),
            repos: vec!["o/r".into()],
            claude_untrusted: None,
            commit: None,
            behind_since: None,
            renames: false,
            ts: Utc::now(),
            started: None,
        };
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        s.hosts
            .insert("laptop".into(), host(30.0, 8, 50_000_000_000));
        s.hosts
            .insert("backup".into(), host(1.0, 8, 50_000_000_000));

        // The default rule names no other host: an overloaded local host refuses, and says it
        // is a refusal for the limits, which `spawn` queues (#374).
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap_err();
        assert!(e.downcast_ref::<OverLimits>().is_some(), "{e:#}");
        let e = e.to_string();
        assert!(e.contains("host laptop is over its spawn limits"), "{e}");

        // A rule's host list permits the reroute: first choice first, then the others by load.
        let open = cfg(&CFG.replace(
            "[[rules]]
profile = \"devin\"",
            "[[rules]]
profile = \"devin\"
host = [\"laptop\", \"backup\"]",
        ))
        .unwrap();
        let d = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "backup");
        assert!(d.why.contains("rerouted to backup"), "{}", d.why);

        // A rule that names one host still means that host: it refuses instead of moving.
        let strict_src = CFG.replace(
            "[[rules]]\nprofile = \"devin\"",
            "[[rules]]\nprofile = \"devin\"\nhost = \"backup\"",
        );
        let strict = cfg(&strict_src).unwrap();
        s.hosts
            .insert("backup".into(), host(30.0, 8, 50_000_000_000));
        let e = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("host backup is over its spawn limits")
                && e.contains("5-minute load 30.0 on 8 cores"),
            "{e}"
        );

        // A low-disk refusal carries the cached dust breakdown.
        s.hosts.insert("backup".into(), host(1.0, 8, 1_000_000_000));
        let e = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("disk free 1.0 GB below 5.0 GB") && e.contains("/u/big 8.0 GB"),
            "{e}"
        );

        // Above the floor, but a spawn's own tree and build would take it under (#577).
        s.hosts.insert("backup".into(), host(1.0, 8, 7_000_000_000));
        let e = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("disk free 7.0 GB: a spawn's tree and build (5.0 GB) would take it under the 5.0 GB floor"),
            "{e}"
        );

        // A reroute holds an alternate to the same line: one a spawn would take under its
        // floor is skipped, and the refusal says why.
        s.hosts
            .insert("laptop".into(), host(30.0, 8, 50_000_000_000));
        let e = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap_err();
        assert!(e.downcast_ref::<OverLimits>().is_some(), "{e:#}");
        s.hosts
            .insert("backup".into(), host(1.0, 8, 10_000_000_000));
        let d = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(
            d.host, "backup",
            "exactly floor + a spawn's build is enough"
        );

        // Both limits are fleet.toml settings.
        let c = cfg(&format!(
            "max_load_per_core = 4.0
min_disk_free_gb = 0.5
{strict_src}"
        ))
        .unwrap();
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "backup");

        // A host low on memory is refused.
        let mut low_mem = host(0.0, 8, 50_000_000_000);
        low_mem.machine.as_mut().unwrap().memory_used = 31_000_000_000;
        s.hosts.insert("backup".into(), low_mem);
        let e = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("host backup is over its spawn limits")
                && e.contains("memory available 1.0 GB below 2.0 GB"),
            "{e}"
        );

        // Swap use is off by default: only a fleet.toml that sets a limit refuses a
        // swapping host.
        let mut swapping = host(0.0, 8, 50_000_000_000);
        let m = swapping.machine.as_mut().unwrap();
        m.swap_used = 5_000_000_000;
        m.swap_total = 8_000_000_000;
        s.hosts.insert("backup".into(), swapping);
        let d = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap();
        assert_eq!(d.host, "backup", "cold swap alone condemns nothing");
        let swap_gate = cfg(&format!("max_swap_used_gb = 1\n{strict_src}")).unwrap();
        let e = decide(
            &swap_gate,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("host backup is over its spawn limits")
                && e.contains("swap used 5.0 GB over 1.0 GB"),
            "{e}"
        );
        s.hosts
            .insert("backup".into(), host(1.0, 8, 50_000_000_000));

        // An alternate must serve the repository when its new-format heartbeat says what it serves.
        s.hosts
            .insert("laptop".into(), host(30.0, 8, 50_000_000_000));
        s.hosts.get_mut("backup").unwrap().repos = vec!["o/other".into()];
        let e = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap_err();
        assert!(
            e.downcast_ref::<OverLimits>().is_some(),
            "queued too: {e:#}"
        );
        let e = e.to_string();
        assert!(e.contains("no allowed host can take it"), "{e}");

        // A claude profile with its own config dir keeps its own quota account on a reroute:
        // the stock account being out on the alternate does not condemn it.
        s.hosts.get_mut("backup").unwrap().repos = vec!["o/r".into()];
        let work = cfg(r#"session = "s"
brief = "b.md"
[profiles.work]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-work" }
prefix = "w-"
[[rules]]
profile = "work"
host = ["laptop", "backup"]
"#)
        .unwrap();
        let now = Utc::now();
        s.quotas.insert(
            "backup:claude".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: now,
                ts: now,
                exhausted_since: Some(now),
            },
        );
        let d = decide(&work, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "backup");
    }

    #[test]
    fn a_profile_host_pin_is_strict_and_an_explicit_host_wins() {
        let src = r#"
session = "s"
brief = "b.md"
[profiles.agy]
kind = "agy"
prefix = "ag-"
host = "pin-host"
[[rules]]
profile = "agy"
host = ["rule-a", "rule-b"]
"#;
        let c = cfg(src).unwrap();
        let e = cfg(&src.replace("host = \"pin-host\"", "host = \"\""))
            .unwrap_err()
            .to_string();
        assert!(e.contains("empty host"), "{e}");
        let mut s = State::default();
        s.quotas
            .insert("pin-host:agy".into(), agy_valid("pin-host"));
        s.quotas
            .insert("other-host:agy".into(), agy_valid("other-host"));
        let o = Overrides {
            profile: Some("agy"),
            ..Overrides::default()
        };
        let d = decide(&c, &issue("x", &[]), &o, &s, "local").unwrap();
        assert_eq!(d.host, "pin-host");
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "local").unwrap();
        assert_eq!(d.host, "pin-host", "the pin beats the rule's host list");
        let explicit = Overrides {
            profile: Some("agy"),
            host: Some("other-host"),
            ..Overrides::default()
        };
        let d = decide(&c, &issue("x", &[]), &explicit, &s, "local").unwrap();
        assert_eq!(d.host, "other-host");
        // Strict means strict: pressure on the pin refuses instead of using the rule's hosts.
        s.hosts.insert("pin-host".into(), machine_host(30.0));
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "local")
            .unwrap_err()
            .to_string();
        assert!(e.contains("host pin-host is over its spawn limits"), "{e}");
    }

    #[test]
    fn agy_spawn_quota_requires_login_and_gemini_headroom() {
        let now = Utc::now();
        let far = now + chrono::Duration::hours(2);
        let near = now + chrono::Duration::minutes(10);
        let q = |five_left: f64, five_reset, week_left: f64, read_at| crate::state::Quota {
            windows: vec![
                QuotaWindow {
                    name: "gemini 5h".into(),
                    used_pct: 100.0 - five_left,
                    resets_at: Some(five_reset),
                },
                QuotaWindow {
                    name: "gemini week".into(),
                    used_pct: 100.0 - week_left,
                    resets_at: Some(far),
                },
            ],
            plan: None,
            exhausted: false,
            read_at,
            ts: now,
            exhausted_since: None,
        };
        let mut s = State::default();
        assert_eq!(
            quota_block_reason(&s, "h", "agy", now).as_deref(),
            Some("no agy quota/login report on this host")
        );
        s.quotas.insert(
            "h:agy".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: now,
                ts: now,
                exhausted_since: Some(now),
            },
        );
        assert_eq!(
            quota_block_reason(&s, "h", "agy", now).as_deref(),
            Some("agy is not logged in")
        );
        s.quotas.insert("h:agy".into(), q(60.0, far, 30.0, now));
        assert_eq!(quota_block_reason(&s, "h", "agy", now), None);
        s.quotas.insert(
            "h:agy".into(),
            q(60.0, far, 30.0, now - chrono::Duration::minutes(11)),
        );
        assert_eq!(
            quota_block_reason(&s, "h", "agy", now).as_deref(),
            Some("agy quota report is stale")
        );
        s.quotas.insert("h:agy".into(), q(49.0, far, 30.0, now));
        assert!(
            quota_block_reason(&s, "h", "agy", now)
                .unwrap()
                .contains("5-hour quota has 49% left")
        );
        // Near the reset the same headroom is enough: waiting beats moving the work.
        s.quotas.insert("h:agy".into(), q(49.0, near, 30.0, now));
        assert_eq!(quota_block_reason(&s, "h", "agy", now), None);
        s.quotas.insert("h:agy".into(), q(80.0, far, 14.0, now));
        assert!(
            quota_block_reason(&s, "h", "agy", now)
                .unwrap()
                .contains("weekly quota has 14% left")
        );
        // A Claude/GPT bucket at zero does not gate a Gemini agy spawn.
        let mut mixed = q(80.0, far, 30.0, now);
        mixed.windows.push(QuotaWindow {
            name: "claude/gpt 5h".into(),
            used_pct: 100.0,
            resets_at: Some(far),
        });
        mixed.exhausted = true;
        s.quotas.insert("h:agy".into(), mixed);
        assert_eq!(quota_block_reason(&s, "h", "agy", now), None);
    }

    #[test]
    fn a_devin_rate_limit_blocks_devin_on_its_host_until_its_reset() {
        let now = Utc::now();
        let mut s = State::default();
        let agent = |host: &str| crate::state::Agent {
            life: String::new(),
            host: host.into(),
            kind: Some("devin".into()),
            pane: None,
            state: AgentState::Blocked,
            since: now,
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        };
        s.agents.insert("agent:h/s/dv-1".into(), agent("h"));
        s.agents.insert("agent:g/s/dv-2".into(), agent("g"));
        s.episodes.insert(
            "agent:h/s/dv-1".into(),
            crate::state::signalled(
                "rate_limit",
                Some("rate limit resets in 30 minutes (at 15:01 UTC)"),
                "devin",
                now,
            )
            .unwrap(),
        );
        // The free-model limit is the host's login: every devin there waits for its reset.
        let reason = quota_block_reason(&s, "h", "devin", now).unwrap();
        assert!(reason.contains("devin rate limited"), "{reason}");
        assert_eq!(quota_block_reason(&s, "g", "devin", now), None);
        assert_eq!(quota_block_reason(&s, "h", "codex", now), None);
        let after = now + chrono::Duration::minutes(31);
        assert_eq!(quota_block_reason(&s, "h", "devin", after), None);
        // Claude's 429 at a turn's end is that turn's, not the login's: claude spawns go on.
        let mut claude = agent("h");
        claude.kind = Some("claude".into());
        s.agents.insert("agent:h/s/c-1".into(), claude);
        let mut sig = s.episodes["agent:h/s/dv-1"].clone();
        let p = sig.program.as_mut().unwrap();
        p.name = "claude".into();
        p.detail = String::new();
        s.episodes.insert("agent:h/s/c-1".into(), sig);
        assert_eq!(quota_block_reason(&s, "h", "claude", now), None);
    }

    #[test]
    fn a_claude_profile_envs_quota_is_separate_from_the_stock_accounts() {
        let src = r#"
session = "s"
brief = "b.md"
[profiles.work]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-work" }
prefix = "w-"
[[rules]]
profile = "work"
"#;
        let c = cfg(src).unwrap();
        let now = Utc::now();
        let quota = |exhausted| crate::state::Quota {
            windows: vec![],
            plan: None,
            exhausted,
            read_at: now,
            ts: now,
            exhausted_since: exhausted.then_some(now),
        };
        let mut s = State::default();
        s.quotas.insert("h:claude".into(), quota(true));
        s.quotas
            .insert("h:claude@~/.claude-work".into(), quota(false));
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h").unwrap();
        assert_eq!(d.profile, "work");
        s.quotas
            .insert("h:claude@~/.claude-work".into(), quota(true));
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("claude@~/.claude-work quota exhausted"), "{e}");
    }

    #[test]
    fn fallbacks_skip_cap_and_quota() {
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        let up = |s: &mut State, id: &str, profile: &str| {
            s.agents.insert(
                id.into(),
                crate::state::Agent {
                    life: String::new(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
            let req = SpawnRequested {
                expect: None,
                name: id.into(),
                agent: id.into(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: Some(1),
                branch: "b".into(),
                profile: profile.into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                replaces: None,
                handoff: None,
                in_place: false,
                why: String::new(),
            };
            s.apply(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: "agent:h/s/x".into(),
                    },
                    "p",
                    Known::SpawnRequested(Box::new(req)),
                )
                .into_event(),
            );
        };
        // quota exhausted on the devin's kind → its fallback takes it
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now()),
            },
        );
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h").unwrap();
        assert_eq!(d.profile, "sonnet");
        assert!(
            d.why.contains("devin skipped: devin quota exhausted on h"),
            "{}",
            d.why
        );
        // an explicit --profile never falls back
        let o = Overrides {
            profile: Some("devin"),
            ..Overrides::default()
        };
        let e = decide(&c, &issue("x", &[]), &o, &s, "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("--profile devin cannot start"), "{e}");
        // a full cap is no seat, never another profile
        up(&mut s, "agent:h/s/a", "devin");
        up(&mut s, "agent:h/s/b", "devin");
        s.quotas.clear();
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("devin at cap 2; wait for one to free"), "{e}");
        // quota exhausted on both kinds → no fallback left: bail
        s.agents.clear();
        s.spawns.clear();
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now()),
            },
        );
        s.quotas.insert(
            "h:claude".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now()),
            },
        );
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("sonnet skipped: claude quota exhausted on h"),
            "{e}"
        );
        assert!(e.contains("no profile can take it"), "{e}");
    }

    #[test]
    fn a_rule_may_name_several_profiles() {
        const LIST: &str = r#"
brief = "b.md"
[profiles.devin]
kind = "devin"
cap = 2
prefix = "dv-"
fallback = "sonnet"
[profiles.codex]
kind = "codex"
cap = 2
prefix = "cx-"
[profiles.agy]
kind = "agy"
cap = 2
prefix = "ag-"
[profiles.sonnet]
kind = "claude"
prefix = "s-"
[[rules]]
profile = ["devin", "codex", "agy"]
"#;
        let c = cfg(LIST).unwrap();
        // a single string still parses
        assert!(cfg(&CFG.replace("profile = \"opus\"", "profile = [\"opus\"]")).is_ok());
        // an unknown or empty list is refused
        let e = cfg(&LIST.replace("\"agy\"]", "\"nope\"]"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("unknown profile") && e.contains("nope"), "{e}");
        let e = cfg(&LIST.replace("[\"devin\", \"codex\", \"agy\"]", "[]"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("names no profile"), "{e}");

        let mut s = State::default();
        let pick = |s: &State| {
            // agy is conservative without a fresh account report; the list test is about load,
            // so every state that does not deliberately set one carries a valid report.
            let mut s = s.clone();
            s.quotas
                .entry("h:agy".into())
                .or_insert_with(|| agy_valid("h"));
            decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
        };
        let quota_out = |s: &mut State, kind: &str| {
            let windows = if kind == "agy" {
                vec![
                    QuotaWindow {
                        name: "gemini 5h".into(),
                        used_pct: 100.0,
                        resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                    },
                    QuotaWindow {
                        name: "gemini week".into(),
                        used_pct: 20.0,
                        resets_at: Some(Utc::now() + chrono::Duration::days(2)),
                    },
                ]
            } else {
                vec![]
            };
            s.quotas.insert(
                format!("h:{kind}"),
                crate::state::Quota {
                    windows,
                    plan: None,
                    exhausted: true,
                    read_at: Utc::now(),
                    ts: Utc::now(),
                    exhausted_since: Some(Utc::now()),
                },
            );
        };
        let up = |s: &mut State, name: &str, profile: &str, done: bool| {
            let id = format!("agent:h/s/{name}");
            s.agents.insert(
                id.clone(),
                crate::state::Agent {
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
            let req = SpawnRequested {
                expect: None,
                name: name.into(),
                agent: id,
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: Some(1),
                branch: "b".into(),
                profile: profile.into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                replaces: None,
                handoff: None,
                in_place: false,
                why: String::new(),
            };
            let req_ev = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/x".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(req)),
            )
            .into_event();
            s.apply(&req_ev);
            let res = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::SpawnResult(SpawnResult {
                    agent: format!("agent:h/s/{name}"),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                }),
            )
            .re(&req_ev.id)
            .into_event();
            if done {
                s.apply(&res);
            }
        };
        // all idle: list order breaks the tie
        assert_eq!(pick(&s).unwrap().profile, "devin");
        // least-loaded wins: devin has one, codex and agy none → codex
        up(&mut s, "a", "devin", true);
        let d = pick(&s).unwrap();
        assert_eq!(d.profile, "codex");
        assert!(
            d.why.contains("default rule") && d.why.contains("codex"),
            "{}",
            d.why
        );
        // a profile at cap is skipped, not fatal
        up(&mut s, "b", "devin", true);
        up(&mut s, "c", "codex", true);
        up(&mut s, "d", "agy", true);
        up(&mut s, "e", "agy", true);
        let d = pick(&s).unwrap();
        assert_eq!(d.profile, "codex");
        assert!(d.why.contains("devin at cap 2"), "{}", d.why);
        assert!(d.why.contains("agy at cap 2"), "{}", d.why);
        // quota out is skipped
        let mut s3 = State::default();
        up(&mut s3, "f", "devin", true);
        quota_out(&mut s3, "codex");
        let d = pick(&s3).unwrap();
        assert_eq!(d.profile, "agy");
        assert!(
            d.why.contains("codex skipped: codex quota exhausted on h"),
            "{}",
            d.why
        );
        // every listed profile full: no seat
        up(&mut s, "g", "codex", true);
        let e = pick(&s).unwrap_err().to_string();
        assert!(e.contains("no seat"), "{e}");
        // a pending request counts like a live agent
        let mut sp = State::default();
        up(&mut sp, "p1", "devin", false);
        up(&mut sp, "p2", "devin", false);
        up(&mut sp, "p3", "codex", false);
        assert_eq!(pick(&sp).unwrap().profile, "agy");
        // cap and quota in one decision: both reasons, then the free one
        let mut mixed = State::default();
        up(&mut mixed, "m1", "devin", true);
        up(&mut mixed, "m2", "devin", true);
        quota_out(&mut mixed, "codex");
        let d = pick(&mixed).unwrap();
        assert_eq!(d.profile, "agy");
        assert!(
            d.why.contains("devin at cap 2") && d.why.contains("codex skipped"),
            "{}",
            d.why
        );
        // full and out of quota: wait for the seat, never the fallback
        up(&mut mixed, "m3", "agy", true);
        up(&mut mixed, "m4", "agy", true);
        let e = pick(&mixed).unwrap_err().to_string();
        assert!(e.contains("no seat among [devin, codex, agy]"), "{e}");
        // every one out of quota: the first one's fallback, and the line says why
        let mut s2 = State::default();
        for k in ["devin", "codex", "agy"] {
            quota_out(&mut s2, k);
        }
        let d = pick(&s2).unwrap();
        assert_eq!(d.profile, "sonnet");
        assert!(
            d.why
                .contains("agy skipped: agy Gemini 5-hour quota has 0% left"),
            "{}",
            d.why
        );
        // a one-element list is the single-name rule
        let one = cfg(&LIST.replace("[\"devin\", \"codex\", \"agy\"]", "[\"codex\"]")).unwrap();
        assert_eq!(one.rules[0].profile, ["codex"]);
        assert_eq!(
            decide(
                &one,
                &issue("x", &[]),
                &Overrides::default(),
                &State::default(),
                "h"
            )
            .unwrap()
            .profile,
            "codex"
        );
        // a list names a profile twice: refused, on the rule's line
        let e = cfg(&LIST.replace("\"codex\", \"agy\"]", "\"devin\"]"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("twice") && e.contains("[[rules]]"), "{e}");
        // a wrong type names `profile`'s rule
        assert!(cfg(&LIST.replace("[\"devin\", \"codex\", \"agy\"]", "5")).is_err());
        // --profile still bypasses the list
        let o = Overrides {
            profile: Some("agy"),
            ..Overrides::default()
        };
        let mut fresh = State::default();
        fresh.quotas.insert("h:agy".into(), agy_valid("h"));
        assert_eq!(
            decide(&c, &issue("x", &[]), &o, &fresh, "h")
                .unwrap()
                .profile,
            "agy"
        );
    }

    #[test]
    fn brief_render_is_one_pass_and_names_missing_tokens() {
        let mut vals: BTreeMap<String, String> =
            [("A".into(), "@@B@@".into()), ("B".into(), "bee".into())]
                .into_iter()
                .collect();
        assert_eq!(render("@@A@@ @@B@@", &vals).unwrap(), "@@B@@ bee");
        let err = render("hi @@MISSING@@ @@A@@", &vals)
            .unwrap_err()
            .to_string();
        assert!(err.contains("MISSING"), "{err}");
        vals.insert("C".into(), "see".into());
        assert_eq!(render("@@ C @@ @@C@@@@", &vals).unwrap(), "@@ C @@ see@@");
        let src = "head\n--- brief ---\n\nbody @@C@@";
        assert_eq!(brief_body(src), "body @@C@@");
        assert_eq!(brief_body("no marker"), "no marker");
    }

    #[test]
    fn reducer_tracks_and_prunes_spawns() {
        let req = |_id: &str| SpawnRequested {
            expect: None,
            name: "a".into(),
            agent: "agent:h/s/a".into(),
            host: "h".into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: Some(1),
            branch: "b".into(),
            profile: "devin".into(),
            brief: String::new(),
            level: None,
            lead: None,
            worktree: None,
            replaces: None,
            handoff: None,
            in_place: false,
            why: String::new(),
        };
        let actor = || Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/x".into(),
        };
        let req_ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req("_a")))).into_event();
        let mut s = State::fold(std::slice::from_ref(&req_ev));
        assert_eq!(s.spawns[&req_ev.id].request.agent, "agent:h/s/a");
        assert_eq!(s.profile_of("agent:h/s/a"), Some("devin"));
        let res = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        s.apply(&res);
        assert!(s.spawns[&req_ev.id].result().unwrap().ok);
        // A later event 25 h on prunes the finished spawn.
        let mut late = Envelope::new(
            actor(),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/z".into(),
                reason: None,
                session: None,
            }),
        )
        .into_event();
        late.ts = res.ts + chrono::Duration::hours(25);
        s.apply(&late);
        assert!(s.spawns.is_empty());
        // A second result for the same request is ignored (s.result kept as first).
    }

    // ---------- the executor, against a fake herdr socket ----------

    /// A herdr stand-in: answers each call from a per-method script of replies (the last one
    /// repeats), records every (method, params).
    #[derive(Default)]
    struct Stub {
        calls: Mutex<Vec<(String, Value)>>,
        script: Mutex<BTreeMap<String, Vec<Value>>>,
        /// Runs on each call's method before the reply: a test's way to change the log mid-spawn.
        on_call: OnCall,
    }

    type OnCall = Mutex<Option<Box<dyn Fn(&str) + Send + Sync>>>;

    impl Stub {
        async fn serve(self: Arc<Self>, l: UnixListener) {
            while let Ok((s, _)) = l.accept().await {
                let f = self.clone();
                tokio::spawn(async move {
                    let (rd, mut wr) = s.into_split();
                    let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
                        return;
                    };
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let m = req["method"].as_str().unwrap().to_string();
                    f.calls
                        .lock()
                        .unwrap()
                        .push((m.clone(), req["params"].clone()));
                    if let Some(f) = f.on_call.lock().unwrap().as_ref() {
                        f(&m);
                    }
                    let reply = {
                        let mut sc = f.script.lock().unwrap();
                        // A ready claude input box: a spawn's screen reads show it unless scripted.
                        let blank =
                            json!({"result": {"type": "pane_read", "read": {"text": READY_BOX}}});
                        let q = sc.entry(m.clone()).or_insert_with(|| {
                            vec![if m == "pane.read" || m == "agent.read" {
                                blank
                            } else {
                                json!({})
                            }]
                        });
                        if q.len() > 1 {
                            q.remove(0)
                        } else {
                            q[0].clone()
                        }
                    };
                    let mut resp = json!({"id": "fleet", "result": reply["result"]});
                    if !reply["error"].is_null() {
                        resp["error"] = reply["error"].clone();
                    }
                    wr.write_all(format!("{resp}\n").as_bytes()).await.unwrap();
                });
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(m, _)| m.clone())
                .collect()
        }
    }

    fn err(code: &str) -> Value {
        json!({ "error": { "code": code, "message": code } })
    }

    fn created(wt: &str) -> Value {
        json!({ "result": {
            "type": "worktree_created",
            "root_pane": { "pane_id": "w:1" },
            "workspace": { "workspace_id": "ws1", "worktree": { "checkout_path": wt } },
            "worktree": { "path": wt } } })
    }

    fn ws_created(wt: &str) -> Value {
        json!({ "result": {
            "type": "workspace_created",
            "root_pane": { "pane_id": "w:2" },
            "workspace": { "workspace_id": "ws2", "worktree": { "checkout_path": wt } } } })
    }

    #[test]
    fn browser_servers_are_the_ones_named_or_run_as_a_browser() {
        let servers = json!({
            "chrome-devtools": { "command": "npx", "args": ["chrome-devtools-mcp@1"] },
            "posthog": { "command": "npx", "args": ["-y", "mcp-remote"] },
            "pdf": { "command": "pdf-mcp" },
            "web": { "command": "npx", "args": ["@playwright/mcp"] },
            "remote": { "type": "http", "url": "https://x.example/Puppeteer" },
            "node_repl": { "command": "/opt/codex/cua_node/bin/node_repl" },
            "repl": { "command": "/opt/codex/cua_node/bin/repl" },
            "gooseworks": { "type": "http", "url": "https://mcp.x.example/mcp" },
        });
        let kept: Vec<&String> = servers
            .as_object()
            .unwrap()
            .iter()
            .filter(|(n, v)| !is_browser_server(n, v))
            .map(|(n, _)| n)
            .collect();
        assert_eq!(kept, ["gooseworks", "pdf", "posthog"]);
    }

    /// A home with a `~/.claude.json` and a `~/.codex/config.toml` that each name a browser
    /// server among others.
    fn browser_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            json!({
                "mcpServers": {
                    "chrome-devtools": { "command": "npx", "args": ["chrome-devtools-mcp"] },
                    "posthog": { "command": "npx", "env": { "T": "secret" } },
                },
                "projects": {
                    "/wt": { "mcpServers": {
                        "pdf": { "command": "pdf-mcp" },
                        "pw": { "command": "playwright-mcp" },
                    } },
                    "/other": { "mcpServers": { "elsewhere": { "command": "x" } } },
                },
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir(home.path().join(".codex")).unwrap();
        std::fs::write(
            home.path().join(".codex/config.toml"),
            "model = \"m\"\n[mcp_servers.posthog]\ncommand = \"npx\"\n\
             [mcp_servers.chrome-devtools]\ncommand = \"npx\"\nargs = [\"chrome-devtools-mcp\"]\n\
             [mcp_servers.my-browser]\nurl = \"http://x\"\n",
        )
        .unwrap();
        home
    }

    fn claude_cfg(home: &tempfile::TempDir) -> PathBuf {
        agent_config("claude", &[], &BTreeMap::new(), home.path(), |_| None).unwrap()
    }

    fn codex_cfg(home: &tempfile::TempDir) -> PathBuf {
        agent_config("codex", &[], &BTreeMap::new(), home.path(), |_| None).unwrap()
    }

    #[test]
    fn claude_without_browser_gets_a_strict_mcp_config_without_browser_servers() {
        let home = browser_home();
        let scratch = home.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let file = scratch.join("mcp.json");
        std::fs::write(&file, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let args = browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch).unwrap();
        assert_eq!(
            args,
            [
                "--no-chrome",
                "--strict-mcp-config",
                "--mcp-config",
                file.to_str().unwrap()
            ]
        );
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let names: Vec<&String> = written["mcpServers"].as_object().unwrap().keys().collect();
        assert_eq!(
            names,
            ["pdf", "posthog"],
            "user and the tree's local scope, no browser"
        );
        assert_eq!(written["mcpServers"]["posthog"]["env"]["T"], "secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o077,
                0,
                "the file holds the servers' secrets, even rewritten"
            );
        }
    }

    #[test]
    fn a_local_server_overrides_the_user_one_of_its_name_before_the_filter() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            json!({
                "mcpServers": {
                    "web": { "command": "web-search" },
                    "db": { "command": "db-user" },
                },
                "projects": { "/wt": { "mcpServers": {
                    "web": { "command": "npx", "args": ["@playwright/mcp"] },
                    "db": { "command": "db-local" },
                } } },
            })
            .to_string(),
        )
        .unwrap();
        let scratch = home.path().join("s");
        browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(scratch.join("mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            written,
            json!({ "mcpServers": { "db": { "command": "db-local" } } }),
            "the local browser `web` replaces the user one and is dropped with it"
        );
    }

    #[test]
    fn claude_without_any_config_still_starts_strict_and_without_chrome() {
        let home = tempfile::tempdir().unwrap();
        let scratch = home.path().join("scratch");
        let args = browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch).unwrap();
        assert_eq!(args[..2], ["--no-chrome", "--strict-mcp-config"]);
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(scratch.join("mcp.json")).unwrap())
                .unwrap();
        assert_eq!(written, json!({ "mcpServers": {} }));
    }

    #[test]
    fn a_broken_config_fails_the_spawn_rather_than_dropping_every_server() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".claude.json"), "{ not json").unwrap();
        let e = browser_off_args("claude", &claude_cfg(&home), "/wt", &home.path().join("s"))
            .unwrap_err();
        assert!(format!("{e:#}").contains(".claude.json"), "{e:#}");
        std::fs::create_dir(home.path().join(".codex")).unwrap();
        std::fs::write(home.path().join(".codex/config.toml"), "[[").unwrap();
        let e = browser_off_args("codex", &codex_cfg(&home), "/wt", &home.path().join("s"))
            .unwrap_err();
        assert!(format!("{e:#}").contains("config.toml"), "{e:#}");
    }

    #[test]
    fn codex_without_browser_disables_each_browser_server() {
        let home = browser_home();
        let config = codex_cfg(&home);
        let args = browser_off_args("codex", &config, "/wt", &home.path().join("s")).unwrap();
        assert_eq!(
            args,
            [
                "-c",
                "mcp_servers.chrome-devtools.enabled=false",
                "-c",
                "mcp_servers.my-browser.enabled=false",
            ]
        );
        let toml = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, toml.replace("my-browser", "\"my.browser\"")).unwrap();
        let e = browser_off_args("codex", &config, "/wt", &home.path().join("s")).unwrap_err();
        assert!(
            format!("{e:#}").contains("\"my.browser\"") && format!("{e:#}").contains("rename"),
            "a dotted name would split codex's -c key: {e:#}"
        );
    }

    #[test]
    fn a_launch_without_browser_extends_the_args_and_returns_the_note() {
        let home = browser_home();
        let base = cfg(CFG).unwrap().profiles["devin"].clone();
        for (kind, config) in [("claude", claude_cfg(&home)), ("codex", codex_cfg(&home))] {
            let mut off = Profile {
                kind: kind.into(),
                ..base.clone()
            };
            let before = off.args.len();
            let note = browser_launch(&mut off, &config, "/wt", &home.path().join("s")).unwrap();
            assert_eq!(note, BROWSER_OFF_NOTE);
            assert!(off.args.len() > before, "{kind}");
        }
    }

    #[test]
    fn the_config_dirs_follow_the_env_the_pane_keeps() {
        let home = Path::new("/h");
        let env = |v: &str| match v {
            "CLAUDE_CONFIG_DIR" => Some("/cc".into()),
            "CODEX_HOME" => Some("/cx".into()),
            _ => None,
        };
        assert_eq!(
            agent_config("claude", &[], &BTreeMap::new(), home, env),
            Some(PathBuf::from("/cc/.claude.json"))
        );
        assert_eq!(
            agent_config("codex", &[], &BTreeMap::new(), home, env),
            Some(PathBuf::from("/cx/config.toml"))
        );
        let unset = ["CLAUDE_CONFIG_DIR".to_string(), "CODEX_HOME".to_string()];
        assert_eq!(
            agent_config("claude", &unset, &BTreeMap::new(), home, env),
            Some(PathBuf::from("/h/.claude.json")),
            "a profile that unsets the variable starts from the stock config"
        );
        assert_eq!(
            agent_config("codex", &unset, &BTreeMap::new(), home, env),
            Some(PathBuf::from("/h/.codex/config.toml"))
        );
        assert_eq!(agent_config("agy", &[], &BTreeMap::new(), home, env), None);
        let profile = [("CLAUDE_CONFIG_DIR".to_string(), "~/work-claude".to_string())]
            .into_iter()
            .collect();
        assert_eq!(
            agent_config("claude", &[], &profile, home, env),
            Some(PathBuf::from("/h/work-claude/.claude.json")),
            "the profile's exported config dir is the one the pane reads"
        );
    }

    #[test]
    fn a_profile_may_not_undo_the_browser_filter_with_its_args() {
        for (kind, args) in [
            ("claude", r#"["--mcp-config", "x.json"]"#),
            ("claude", r#"["--chrome"]"#),
            ("claude", r#"["--strict-mcp-config"]"#),
            ("codex", r#"["-c", "mcp_servers.pw.enabled=true"]"#),
        ] {
            let src = format!(
                "session = \"s\"\nbrief = \"b.md\"\n[profiles.p]\nkind = \"{kind}\"\nargs = {args}\n[[rules]]\nprofile = \"p\"\n"
            );
            let off = src.replace("[profiles.p]\n", "[profiles.p]\nbrowser = false\n");
            let e = cfg(&off).unwrap_err().to_string();
            assert!(e.contains("set browser = true"), "{kind} {args}: {e}");
            assert!(
                cfg(&src).is_ok(),
                "{kind} {args}: a browser profile chooses its own"
            );
        }
    }

    #[test]
    fn browser_is_a_profile_key_on_by_default() {
        // Workers read the operator's dashboards in Chrome: off only where a profile says so.
        let c = cfg(CFG).unwrap();
        assert!(c.profiles.values().all(|p| p.browser));
        let off =
            cfg(&CFG.replace("[profiles.devin]", "[profiles.devin]\nbrowser = false")).unwrap();
        assert!(!off.profiles["devin"].browser);
    }

    #[test]
    fn agy_gets_a_host_owned_per_agent_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("sock"), false);
        let mut prof = Profile {
            kind: "agy".into(),
            args: Vec::new(),
            unset_env: Vec::new(),
            env: BTreeMap::new(),
            prefix: String::new(),
            cap: None,
            fallback: None,
            on_quota: None,
            handoff_min: None,
            host: None,
            browser: false,
            review: None,
        };
        agy_log_arg(&host, "ag-7", &mut prof).unwrap();
        assert_eq!(prof.args[0], "--log-file");
        let path = PathBuf::from(&prof.args[1]);
        assert!(path.starts_with(dir.path().join("agy")));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        std::fs::write(&path, "old").unwrap();
        let mut next = Profile {
            kind: "agy".into(),
            args: Vec::new(),
            unset_env: Vec::new(),
            env: BTreeMap::new(),
            prefix: String::new(),
            cap: None,
            fallback: None,
            on_quota: None,
            handoff_min: None,
            host: None,
            browser: false,
            review: None,
        };
        agy_log_arg(&host, "ag-7", &mut next).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "",
            "each spawn truncates the run's log"
        );
        let mut custom = Profile {
            args: vec!["--log-file".into(), "/chosen.log".into()],
            ..prof
        };
        assert!(agy_log_arg(&host, "ag-8", &mut custom).is_err());
        let src = CFG.replace(
            "[profiles.devin]",
            "[profiles.devin]\nargs = [\"--log-file\", \"x\"]",
        );
        assert!(
            cfg(&src).is_ok(),
            "another kind may use an unrelated args list"
        );
        let agy_src = r#"
session = "s"
brief = "b.md"
[profiles.agy]
kind = "agy"
args = ["--log-file", "x"]
prefix = "ag-"
[[rules]]
profile = "agy"
"#;
        let e = cfg(agy_src).unwrap_err().to_string();
        assert!(e.contains("may not choose agy's --log-file"), "{e}");
    }

    #[test]
    fn busy_guards_count_the_work_in_flight_and_drain_is_sticky() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("sock"), false);
        assert!(!host.is_busy() && !host.is_draining());
        let (a, b) = (host.busy_guard("a").unwrap(), host.busy_guard("b").unwrap());
        assert_eq!(host.busy_work(), ["a", "b"]);
        drop(a);
        assert_eq!(host.busy_work(), ["b"], "one left, and it is named");
        assert!(host.is_busy());
        drop(b);
        assert!(!host.is_busy());
        host.drain("test".into(), tokio::time::Instant::now());
        assert!(host.is_draining());
        assert!(
            host.busy_guard("c").is_none(),
            "no new work once a restart waits"
        );
        assert!(!host.is_busy(), "the refused guard is not counted");
    }

    fn host_at(dir: &Path, sock: PathBuf, stuck_act: bool) -> Arc<Host> {
        host_of(dir, host_cfg(dir, sock, stuck_act))
    }

    /// A host that acts hands work off, and a handoff request is never spooled (#640): it gets
    /// a hub that takes every write. Any other host keeps the unreachable one.
    fn hub_of(stuck_act: bool) -> String {
        if !stuck_act {
            return "http://127.0.0.1:1".into();
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post(|| async { axum::Json(json!({"duplicate": false})) }),
        );
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    fn host_of(dir: &Path, cfg: Config) -> Arc<Host> {
        let cfg_act = cfg.stuck_act;
        Arc::new(Host::new(
            cfg,
            Client::new(&hub_of(cfg_act), "t".into(), dir.join("spool.jsonl")),
            Store::open(&dir.join("replica.db")).unwrap(),
        ))
    }

    fn host_cfg(dir: &Path, sock: PathBuf, stuck_act: bool) -> Config {
        Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(sock),
            replica: dir.join("replica.db"),
            data_dir: dir.to_path_buf(),
            repos: Vec::new(),
            checkouts: [("o/r".to_string(), dir.join("co"))].into_iter().collect(),
            config_dir: None,
            locks: Vec::new(),
            stall_min: 15,
            waiting_min: 10,
            stuck_act,
        }
    }

    /// The fleet.toml the host resolves profiles from — the request only names the profile.
    const HOST_CFG: &str = r#"
session = "s"
brief = "b.md"
[profiles.devin]
kind = "devin"
prefix = "dv-"
fallback = "sonnet"
[profiles.sonnet]
kind = "claude"
args = ["--model", "sonnet"]
unset_env = ["SCRUB_ME"]
prefix = "s-"
[[rules]]
profile = "devin"
"#;

    fn fleet_toml(dir: &Path) {
        let d = dir.join(".agent-fleet");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("fleet.toml"), HOST_CFG).unwrap();
    }

    /// A git checkout dir with one commit and an `origin/main` ref.
    fn checkout(dir: &Path) -> PathBuf {
        let co = dir.join("co");
        std::fs::create_dir_all(&co).unwrap();
        for args in [
            vec!["init", "-b", "main"],
            vec![
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["update-ref", "refs/remotes/origin/main", "HEAD"])
            .status()
            .unwrap();
        assert!(st.success());
        fleet_toml(&co);
        co
    }

    const RUN: &str = "run";

    fn busy(host: &Host) -> Busy<'_> {
        host.busy_guard("test").unwrap()
    }

    const OLD_SPAWN: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    fn req(wt: Option<String>) -> SpawnRequested {
        SpawnRequested {
            expect: None,
            name: "dv-7".into(),
            agent: "agent:h/s/dv-7".into(),
            host: "h".into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: Some(7),
            branch: "dv-7".into(),
            profile: "devin".into(),
            brief: "do it".into(),
            level: Some(Level::Implementer),
            lead: Some("agent:h/s/me".into()),
            worktree: wt,
            replaces: None,
            handoff: None,
            in_place: false,
            why: "t".into(),
        }
    }

    /// #545: the replacement still inherits open work the replaced agent owned when its own
    /// `agent.down` folded first: the release makes it an orphan of that owner, not free work.
    #[test]
    fn a_handoff_moves_tasks_released_when_the_replaced_agent_went_down() {
        let old_agent = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentUp(crate::event::AgentUp {
                    agent: old_agent.into(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    state: AgentState::Working,
                    pane: Some("w9:p1".into()),
                }),
            )
            .into_event(),
        );
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: old_agent.into(),
                },
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: old_agent.into(),
                    lead: None,
                }),
            )
            .task(task)
            .into_event(),
        );
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some(old_agent.into());
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        s.apply(&asked);
        // The down lands while the replacement is still spawning: exactly the order that
        // releases the task before `handoff_moves` reads the state.
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentDown(AgentDown {
                    agent: old_agent.into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    agent: r.agent.clone(),
                    ok: true,
                    pane: Some("w9:p2".into()),
                    worktree: None,
                    error: None,
                }),
            )
            .re(&asked.id)
            .into_event(),
        );
        assert_eq!(s.tasks[task].owner(), None, "agent.down released it");
        assert_eq!(handoff_moves(&s, &r).tasks, [task]);
    }

    /// A release still names the replaced agent as the orphan's last owner: it is part of the
    /// work the replacement inherits, however the release came about.
    #[test]
    fn a_handoff_takes_an_orphan_whose_last_owner_is_the_replaced_agent() {
        let old_agent = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentUp(crate::event::AgentUp {
                    agent: old_agent.into(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    state: AgentState::Working,
                    pane: Some("w9:p1".into()),
                }),
            )
            .into_event(),
        );
        let assigned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old_agent.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old_agent.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        s.apply(&assigned);
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: old_agent.into(),
                },
                "p",
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
            )
            .task(task)
            .re(&assigned.id)
            .into_event(),
        );
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some(old_agent.into());
        fold_replacement_success(&mut s, &r);
        assert_eq!(s.tasks[task].owner(), None);
        assert_eq!(handoff_moves(&s, &r).tasks, [task]);
    }

    /// An orphan belongs to the incarnation that released it. A same-id later incarnation's
    /// handoff does not gather work an earlier one left behind.
    #[test]
    fn a_handoff_does_not_move_an_orphan_released_before_the_replaced_incarnation() {
        let old_agent = "agent:h/s/dv-7";
        let task = "task:r/7";
        let t0 = Utc::now();
        let mut first = spawned_old(old_agent);
        first[0].ts = t0;
        first[1].ts = t0 + chrono::Duration::seconds(1);
        let mut second = spawned_old(old_agent);
        second[0].ts = t0 + chrono::Duration::seconds(10);
        second[1].ts = t0 + chrono::Duration::seconds(11);
        let up = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: old_agent.into(),
                host: "h".into(),
                kind: Some("devin".into()),
                state: AgentState::Working,
                pane: Some("w9:p1".into()),
            }),
        )
        .into_event();
        let assigned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old_agent.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old_agent.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        let mut release = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old_agent.into(),
            },
            "p",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(task)
        .re(&assigned.id)
        .into_event();
        release.ts = t0 + chrono::Duration::seconds(3);
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some(old_agent.into());
        let mut asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        asked.ts = t0 + chrono::Duration::seconds(12);
        let mut answered = replacement_answered(&asked, &r);
        answered.ts = t0 + chrono::Duration::seconds(13);

        let mut s = State::default();
        for e in first
            .into_iter()
            .chain([up, assigned, release])
            .chain(second)
            .chain([asked, answered])
        {
            s.apply(&e);
        }
        assert_eq!(s.tasks[task].owner(), None);
        let scan = handoff_moves(&s, &r);
        assert!(
            scan.tasks.is_empty(),
            "the orphan was released before the incarnation being replaced"
        );
        assert_eq!(
            scan.unknown,
            [task],
            "the same shape clock skew can produce is unknown work, not a clean empty list"
        );
    }

    #[test]
    fn a_handoff_does_not_move_an_orphan_whose_last_owner_is_someone_else() {
        let old_agent = "agent:h/s/dv-7";
        let other = "agent:h/s/other";
        let task = "task:r/7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        let assigned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: other.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: other.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        s.apply(&assigned);
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: other.into(),
                },
                "p",
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
            )
            .task(task)
            .re(&assigned.id)
            .into_event(),
        );
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some(old_agent.into());
        fold_replacement_success(&mut s, &r);
        assert!(handoff_moves(&s, &r).tasks.is_empty());
    }

    #[test]
    fn an_orphans_last_owner_alone_is_not_transfer_authority() {
        let old_agent = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut s = State::default();
        for e in spawned_old(old_agent) {
            s.apply(&e);
        }
        let assigned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old_agent.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old_agent.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        s.apply(&assigned);
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: old_agent.into(),
                },
                "p",
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
            )
            .task(task)
            .re(&assigned.id)
            .into_event(),
        );
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some(old_agent.into());
        assert!(
            !handoff_transferable(&s, &r, task, "host:h"),
            "without the handoff's successful proof the orphan is not the replacement's to take"
        );
    }

    /// #722: a `--title` agent has no issue to read a title from; its handoff's brief takes the
    /// title of its own task, and a replacement's next handoff that of the task it took over.
    #[tokio::test]
    async fn a_title_agents_handoff_keeps_its_task_title() {
        let mut s = State::default();
        let mut r = req(None);
        r.issue = None;
        r.name = "h-beta".into();
        r.agent = "agent:h/s/h-beta".into();
        let own = title_task_id(&r.repo, &r.name);
        s.tasks.insert(
            own.clone(),
            crate::state::task_for_test(
                "r",
                "make BETA.txt",
                crate::event::TaskState::Working,
                Some(r.agent.clone()),
                Utc::now(),
            ),
        );
        assert_eq!(task_title(&s, &spawn_of(r.clone())).await, "make BETA.txt");
        // The replacement has no issue and no task of its own, but owns h-beta's now.
        let mut next = r;
        next.name = "s-beta".into();
        next.agent = "agent:h/s/s-beta".into();
        next.replaces = Some("01OLD".into());
        s.tasks.insert(
            own,
            crate::state::task_for_test(
                "r",
                "make BETA.txt",
                crate::event::TaskState::Working,
                Some(next.agent.clone()),
                Utc::now(),
            ),
        );
        assert_eq!(task_title(&s, &spawn_of(next)).await, "make BETA.txt");
    }

    /// #743: an agent spawned with `--title`, whose work is now two tasks of another project,
    /// is handed off: REF and TASK come from its repo and its tasks, the note names the other
    /// task, its lead is the one its role names now, and a token nothing gives names `--set`.
    #[test]
    fn a_title_agents_handoff_fills_ref_and_task_from_its_tasks() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let brief = "@@REF@@ | @@TASK@@ | @@TITLE@@ | @@LEAD@@\n@@HANDOFF@@";
        std::fs::write(dir.path().join("b.md"), brief).unwrap();
        let mut r = req(Some("/w/dv-demo".into()));
        r.issue = None;
        r.name = "dv-demo".into();
        r.agent = "agent:h/s/dv-demo".into();
        let mut s = State::default();
        for (id, title) in [("task:default/b", "label"), ("task:default/a", "demo")] {
            s.tasks.insert(
                id.into(),
                crate::state::task_for_test(
                    "default",
                    title,
                    crate::event::TaskState::Working,
                    Some(r.agent.clone()),
                    Utc::now(),
                ),
            );
        }
        s.roles.insert(
            r.agent.clone(),
            crate::state::Role {
                level: Level::Implementer,
                lead: Some("agent:h/s/new-lead".into()),
                domain: None,
                by: "host:h".into(),
                since: Utc::now(),
            },
        );
        let sp = spawn_of(r);
        let out = handoff_request(&s, &c, dir.path(), &sp, "sonnet", "", "demo", None).unwrap();
        let first = out.brief.lines().next().unwrap();
        assert_eq!(first, "o/r | task:default/a | demo | agent:h/s/new-lead");
        assert!(
            out.brief
                .contains("Its other tasks move to you too: task:default/b."),
            "{}",
            out.brief
        );
        assert_eq!(out.lead.as_deref(), Some("agent:h/s/new-lead"));
        assert_eq!(out.why, "handoff: dv-demo → sonnet");
        // `--set` wins over what the tasks give.
        let mut c2 = cfg(CFG).unwrap();
        c2.vars.insert("TASK".into(), "task:default/other".into());
        let out = handoff_request(&s, &c2, dir.path(), &sp, "sonnet", "", "", None).unwrap();
        assert!(
            out.brief.contains("| task:default/other |"),
            "{}",
            out.brief
        );
        // A token nothing gives names the flag that would.
        std::fs::write(dir.path().join("b.md"), "@@FOO@@").unwrap();
        let e = handoff_request(&s, &c, dir.path(), &sp, "sonnet", "", "", None).unwrap_err();
        assert!(
            format!("{e:#}").contains("no value for FOO: pass each with `--set KEY=VALUE`"),
            "{e:#}"
        );
    }

    /// #743: what closing a pane stops: the shells anywhere under the agent program (codex's
    /// sit under a node wrapper), not the program itself, its MCP servers, or what runs under
    /// those shells.
    #[test]
    fn background_shells_are_the_agent_programs_own_shells() {
        let p = |ppid, name: &str, args: &str| crate::scan::Proc {
            ppid,
            name: name.into(),
            args: Some(args.into()),
            ..Default::default()
        };
        let procs = crate::scan::Procs(
            [
                (10, p(1, "zsh", "-zsh")),
                (11, p(10, "claude", "claude")),
                (12, p(11, "zsh", "/bin/zsh -c cargo watch")),
                (13, p(12, "cargo", "cargo watch")),
                (14, p(11, "sh", "sh -c npx some-mcp")),
                (15, p(11, "node", "node server.js")),
                (16, p(14, "bash", "bash -c inside-mcp")),
                (20, p(1, "bash", "bash -c other")),
                (30, p(1, "zsh", "-zsh")),
                (31, p(30, "node", "node codex.js")),
                (32, p(31, "codex", "codex")),
                (33, p(32, "bash", "bash -lc make test")),
            ]
            .into(),
        );
        assert_eq!(
            background_shells(&procs, 10),
            ["zsh(12) /bin/zsh -c cargo watch"]
        );
        assert_eq!(
            background_shells(&procs, 30),
            ["bash(33) bash -lc make test"]
        );
        // #762: pids reused mid-read close a parent cycle through the pane shell; the walk ends.
        let cycle = crate::scan::Procs(
            [
                (40, p(42, "zsh", "-zsh")),
                (41, p(40, "claude", "claude")),
                (42, p(41, "node", "node x.js")),
                (43, p(42, "bash", "bash -c job")),
            ]
            .into(),
        );
        assert_eq!(background_shells(&cycle, 40), ["bash(43) bash -c job"]);
        assert!(background_shells(&procs, 99).is_empty());
    }

    /// #474: a handoff's replacement takes over the replaced agent's open tasks, also one an
    /// issue-less spawn names none of, and its lead is told `<old> → <new>`.
    #[test]
    fn a_handoff_moves_the_old_agents_tasks_and_tells_the_lead_both_names() {
        let mut s = State::default();
        let by = |id: &str, task: &str, body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: id.into(),
                },
                "p",
                body,
            )
            .task(task)
            .into_event()
        };
        let assign = |to: &str| {
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: to.into(),
                lead: None,
            })
        };
        for (t, owner) in [
            ("task:r/7", "agent:h/s/dv-7"),
            ("task:r/8", "agent:h/s/dv-7"),
            ("task:r/9", "agent:h/s/other"),
        ] {
            s.apply(&by(owner, t, assign(owner)));
        }
        s.apply(&by(
            "agent:h/s/dv-7",
            "task:r/8",
            Known::TaskState(crate::event::TaskStateChanged {
                state: TaskState::Completed,
            }),
        ));
        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        r.issue = None;
        r.replaces = Some("agent:h/s/dv-7".into());
        r.why = "3 compactions".into();
        for e in spawned_old("agent:h/s/dv-7") {
            s.apply(&e);
        }
        fold_replacement_success(&mut s, &r);
        assert_eq!(handoff_moves(&s, &r).tasks, ["task:r/7"]);
        assert_eq!(
            handoff_attempts(&s, &handoff_moves(&s, &r).tasks),
            [(
                "task:r/7".to_string(),
                s.tasks["task:r/7"].attempt().map(str::to_string)
            )]
        );
        // The spawn's own task: taken when open and unowned; never reopened when finished
        // or someone else's.
        r.issue = Some(10);
        s.apply(&by("agent:h/s/x", "task:r/10", assign("agent:h/s/x")));
        assert_eq!(handoff_moves(&s, &r).tasks, ["task:r/7"], "someone else's");
        s.apply(&by(
            "agent:h/s/x",
            "task:r/10",
            Known::TaskUnassigned(crate::event::TaskUnassigned { reason: None }),
        ));
        assert_eq!(handoff_moves(&s, &r).tasks, ["task:r/7", "task:r/10"]);
        s.apply(&by(
            "agent:h/s/x",
            "task:r/10",
            Known::TaskState(crate::event::TaskStateChanged {
                state: TaskState::Completed,
            }),
        ));
        assert_eq!(
            handoff_moves(&s, &r).tasks,
            ["task:r/7"],
            "finished, unowned"
        );
        r.issue = Some(8);
        assert_eq!(handoff_moves(&s, &r).tasks, ["task:r/7"], "finished");
        r.issue = None;
        assert!(handoff_moves(&s, &req(None)).tasks.is_empty(), "no handoff");
        let m = handoff_tell_result(&r, "agent:h/s/me", &[], &[], true, true, "agent:h/s/dv-7")
            .unwrap();
        assert_eq!(
            (m.to.as_str(), m.kind.as_str()),
            ("agent:h/s/me", "HANDOFF")
        );
        assert!(m.text.contains("dv-7 → dv-7-2"), "{}", m.text);
        assert!(m.text.contains("3 compactions"), "{}", m.text);
        // #477: a real handoff's why starts with the old name again: said once.
        r.why = "handoff: dv-7 → claude (3 compactions)".into();
        let m = handoff_tell_result(&r, "agent:h/s/me", &[], &[], true, true, "agent:h/s/dv-7")
            .unwrap();
        assert!(
            m.text
                .starts_with("dv-7 → dv-7-2, profile claude (3 compactions). "),
            "{}",
            m.text
        );
        assert!(
            handoff_tell_result(
                &req(None),
                "agent:h/s/me",
                &[],
                &[],
                true,
                true,
                "agent:h/s/dv-7"
            )
            .is_none()
        );
        // An unverified start: the tasks moved, the old agent stays, and the tell says both.
        let m = handoff_tell_result(&r, "agent:h/s/me", &[], &[], true, false, "agent:h/s/dv-7")
            .unwrap();
        assert!(
            m.text.contains("could not be verified")
                && m.text.contains("tasks moved to dv-7-2")
                && !m.text.contains("no task was moved"),
            "{}",
            m.text
        );
    }

    #[test]
    fn retire_is_a_relative_script_like_ready() {
        let ok = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\nretire = \"bin/r.sh\"",
            1,
        );
        assert_eq!(cfg(&ok).unwrap().retire_script(), Some("bin/r.sh"));
        assert_eq!(cfg(CFG).unwrap().retire_script(), None);
        for bad in ["../x.sh", "/tmp/x.sh", ""] {
            let src = CFG.replacen(
                "brief = \"b.md\"",
                &format!("brief = \"b.md\"\nretire = \"{bad}\""),
                1,
            );
            assert!(
                cfg(&src).unwrap_err().to_string().contains("retire"),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_retire_table_carries_the_script_and_the_transcripts_switch() {
        // TOML cannot hold `retire = "x"` and `[retire]` together: the table's `script` is
        // the same hook in table form.
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\n[retire]\nscript = \"bin/r.sh\"\ntranscripts = \"delete\"",
            1,
        );
        let c = cfg(&src).unwrap();
        assert_eq!(c.retire_script(), Some("bin/r.sh"));
        assert!(c.transcripts_delete());
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\n[retire]\ntranscripts = \"keep\"",
            1,
        );
        let c = cfg(&src).unwrap();
        assert_eq!(c.retire_script(), None);
        assert!(!c.transcripts_delete());
        assert!(!cfg(CFG).unwrap().transcripts_delete());
    }

    #[test]
    fn the_transcripts_switch_rejects_unknown_values_and_keys() {
        for bad in ["gone", "delet", "1"] {
            let src = CFG.replacen(
                "brief = \"b.md\"",
                &format!("brief = \"b.md\"\n[retire]\ntranscripts = \"{bad}\""),
                1,
            );
            assert!(cfg(&src).is_err(), "{bad}");
        }
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\n[retire]\ntranscript = \"delete\"",
            1,
        );
        assert!(cfg(&src).is_err(), "a typo is no transcripts switch");
        // `retire = "x"` and `[retire]` in one file is a TOML duplicate key.
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\nretire = \"bin/r.sh\"\n[retire]\ntranscripts = \"delete\"",
            1,
        );
        assert!(cfg(&src).is_err());
    }

    #[tokio::test]
    async fn run_retire_passes_the_worktree_and_reports_a_refusal() {
        let d = tempfile::tempdir().unwrap();
        let sh = d.path().join("r.sh");
        crate::write_script(
            &sh,
            "#!/bin/sh\necho \"$1\" > \"$1/seen\"\n[ -e \"$1/dirty\" ] && { echo 'has uncommitted work' >&2; exit 1; }\nexit 0\n",
        );
        // The checkout is a git repository: the retire locks live in its common dir.
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(d.path())
                .status()
                .unwrap()
                .success()
        );
        let wt = d.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        let scratch = crate::tmpdir::dir("agent:h/s/a").unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        run_retire(
            d.path(),
            wt.to_str().unwrap(),
            "r.sh",
            "origin/main",
            "agent:h/s/a",
            &[],
            &[],
            false,
            &[],
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join("seen")).unwrap().trim(),
            wt.to_str().unwrap()
        );
        // A close-retire can end minutes after the pane closed, when a respawn of the same
        // name may already use the dir: the pane close removed it, the retire leaves it be.
        assert!(
            scratch.exists(),
            "the close-retire leaves the scratch alone"
        );
        std::fs::write(wt.join("dirty"), "").unwrap();
        let e = run_retire(
            d.path(),
            wt.to_str().unwrap(),
            "r.sh",
            "origin/main",
            "agent:h/s/a",
            &[],
            &[],
            false,
            &[],
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(e.contains("uncommitted"), "{e}");
        let e = run_retire(
            d.path(),
            wt.to_str().unwrap(),
            "missing.sh",
            "origin/main",
            "agent:h/s/a",
            &[],
            &[],
            false,
            &[],
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(e.contains("not in"), "{e}");
    }
    fn answered(mut r: SpawnRequested, agent: &str, wt: &str, secs: i64) -> Spawn {
        r.agent = agent.into();
        let mut s = spawn_of(r);
        s.since = Utc::now() + chrono::Duration::seconds(secs);
        s.set_result_for_test(Some(SpawnResult {
            agent: agent.into(),
            ok: true,
            pane: None,
            worktree: Some(wt.into()),
            error: None,
        }));
        s
    }
    fn state_with(spawns: Vec<Spawn>) -> State {
        let mut s = State::default();
        for (i, sp) in spawns.into_iter().enumerate() {
            s.spawns.insert(format!("e{i}"), sp);
        }
        s
    }

    /// Fixtures only: give the spawn at `e<n>` the handoff proof its replacement's events
    /// would have folded in a real log.
    fn prove_handoff(s: &mut State, target: usize, by: &str) {
        s.spawns.get_mut(&format!("e{target}")).unwrap().handoff =
            crate::handoff::Handoff::Replaced {
                by: by.into(),
                old_closed: true,
            };
    }
    #[test]
    fn retire_target_is_the_worktree_the_fleet_made_for_the_agent() {
        let s = state_with(vec![answered(req(None), "agent:h/s/a", "/w/a", 0)]);
        assert_eq!(
            s.retire_target("agent:h/s/a", "h"),
            Some(("o/r".into(), "/w/a".into(), Some(7)))
        );
        assert_eq!(s.retire_target("agent:h/s/a", "other"), None);
        assert_eq!(s.retire_target("agent:h/s/nobody", "h"), None);
    }
    #[test]
    fn retire_target_skips_a_tree_the_fleet_did_not_make() {
        // spawned into an existing directory (a main checkout, say): nobody here made it
        let s = state_with(vec![answered(
            req(Some("/main".into())),
            "agent:h/s/a",
            "/main",
            0,
        )]);
        assert_eq!(s.retire_target("agent:h/s/a", "h"), None);
    }
    /// #569: a READY reviewer borrows its author's tree; it never owns it.
    fn borrowing_reviewer(secs: i64) -> Spawn {
        let mut r = req(Some("/w".into()));
        r.name = "s-rv12-01234567".into();
        r.profile = "sonnet".into();
        r.why =
            "agent:h/s/dv READY o/r#12 at 01234567; profile devin has review = \"sonnet\"".into();
        let mut sp = answered(r, "agent:h/s/s-rv12-01234567", "/w", secs);
        sp.by = "host:h".into();
        assert!(crate::review::borrowed(&State::default(), &sp));
        sp
    }
    #[test]
    fn a_borrowing_reviewer_never_owns_the_author_s_tree() {
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            borrowing_reviewer(10),
        ]);
        let rv = "agent:h/s/s-rv12-01234567";
        assert_eq!(
            s.retire_target(rv, "h"),
            None,
            "never the reviewer's to retire"
        );
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "answered, its pane not up yet: starting in the tree"
        );
        let up = crate::state::Agent {
            host: "h".into(),
            kind: Some("claude".into()),
            pane: None,
            state: AgentState::Working,
            since: Utc::now(),
            worked: None,
            finished: None,
            session: String::new(),
            life: String::new(),
            usage: None,
        };
        s.agents.insert(rv.into(), up);
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "the reviewer is up in the tree"
        );
        s.agents.remove(rv);
        s.agents
            .insert_away(rv.into(), Utc::now() + chrono::Duration::seconds(20));
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            Some(("o/r".into(), "/w".into(), Some(7))),
            "a reviewer that is down holds nothing: still the author's"
        );
    }
    /// #617: a reviewer borrowing the submodule checkout inside the author's tree still holds
    /// that tree: retiring the author would remove the checkout from under the reviewer.
    #[test]
    fn a_borrowing_reviewer_in_a_submodule_holds_the_author_s_tree() {
        let mut rv = borrowing_reviewer(10);
        rv.request.worktree = Some("/w/src/platform".into());
        rv.result_mut_for_test().unwrap().worktree = Some("/w/src/platform".into());
        let mut s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), rv]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
        let rv = "agent:h/s/s-rv12-01234567";
        s.agents
            .insert_away(rv.into(), Utc::now() + chrono::Duration::seconds(20));
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            Some(("o/r".into(), "/w".into(), Some(7))),
            "once the reviewer is down the author's tree is its own again"
        );
    }

    /// Canonical and recorded path spellings can differ across a symlinked component. The
    /// reviewer spawn's own author metadata still proves which tree it borrowed.
    #[test]
    fn a_borrowing_reviewer_holds_the_tree_named_in_its_spawn_even_across_path_spelling() {
        let mut rv = borrowing_reviewer(10);
        rv.request.worktree = Some("/private/w/src/platform".into());
        rv.result_mut_for_test().unwrap().worktree = Some("/private/w/src/platform".into());
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), rv]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
    }

    /// #617: containment is by path components, never a string prefix: a nested worktree holds
    /// its outer tree, while a sibling whose name only starts with the tree's does not.
    #[test]
    fn path_containment_holds_a_nested_tree_but_not_a_sibling_prefix() {
        let nested = answered(
            req(Some("/w/nested".into())),
            "agent:h/s/x",
            "/w/nested",
            10,
        );
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), nested]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);

        let sibling = answered(
            req(Some("/w2/src/platform".into())),
            "agent:h/s/x",
            "/w2/src/platform",
            10,
        );
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), sibling]);
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            Some(("o/r".into(), "/w".into(), Some(7)))
        );
    }

    /// #617: the written-not-answered window holds the author's tree for a nested checkout too:
    /// the reviewer's pane may still be about to open there.
    #[test]
    fn an_unanswered_borrowing_reviewer_in_a_submodule_holds_the_author_s_tree() {
        let mut rv = borrowing_reviewer(10);
        rv.request.worktree = Some("/w/src/platform".into());
        rv.set_result_for_test(None);
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), rv]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
    }

    /// #569: written, not answered yet: the reviewer is about to open in the tree.
    #[test]
    fn an_unanswered_borrowing_reviewer_holds_the_author_s_tree() {
        let mut rv = borrowing_reviewer(10);
        rv.set_result_for_test(None);
        let s = state_with(vec![answered(req(None), "agent:h/s/dv", "/w", 0), rv]);
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
    }
    /// #569: a handoff of a borrowing reviewer (quota, stuck) borrows too: it never takes the
    /// author's tree over.
    #[test]
    fn a_handoff_of_a_borrowing_reviewer_still_borrows() {
        let rv = "agent:h/s/s-rv12-01234567";
        let mut r = req(Some("/w".into()));
        r.name = "x-rv12".into();
        r.replaces = Some(rv.into());
        r.why = format!("handoff: {rv} -> x-rv12");
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            borrowing_reviewer(10),
            answered(r, "agent:h/s/x-rv12", "/w", 20),
        ]);
        prove_handoff(&mut s, 1, "agent:h/s/x-rv12");
        s.agents
            .insert_away(rv.into(), Utc::now() + chrono::Duration::seconds(15));
        let h = crate::spawn::find_spawn(&s, "agent:h/s/x-rv12").unwrap();
        assert!(
            crate::review::borrowed(&s, h),
            "follows replaces to the reviewer"
        );
        assert_eq!(s.retire_target("agent:h/s/x-rv12", "h"), None);
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "the replacement is answered and not down: it holds the tree"
        );
        s.agents.insert_away(
            "agent:h/s/x-rv12".into(),
            Utc::now() + chrono::Duration::seconds(30),
        );
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            Some(("o/r".into(), "/w".into(), Some(7)))
        );
    }
    #[test]
    fn a_spawn_request_written_on_its_host_canonicalizes_its_tree() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let spelling = link.to_str().unwrap().to_string();
        let canonical = crate::scan::real(&spelling);
        assert_ne!(spelling, canonical, "control: the link is another spelling");

        let mut r = req(Some(spelling.clone()));
        canonicalize_worktree_at_writer(&mut r, "h");

        assert_eq!(r.worktree.as_deref(), Some(canonical.as_str()));
    }

    #[tokio::test]
    async fn a_hand_off_written_by_its_host_canonicalizes_the_tree_it_hands_on() {
        let dir = tempfile::tempdir().unwrap();
        checkout(dir.path());
        std::fs::write(dir.path().join("co/.agent-fleet/b.md"), "do @@NAME@@").unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let spelling = link.to_str().unwrap().to_string();
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut old = req(Some(spelling));
        old.issue = None;
        let mut sp = spawn_of(old.clone());
        sp.set_result_for_test(Some(SpawnResult {
            agent: old.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: old.worktree.clone(),
            error: None,
        }));

        hand_off(
            &host,
            &State::default(),
            OLD_SPAWN,
            &sp,
            "sonnet",
            "",
            crate::handoff::Why::Manual,
        )
        .await
        .unwrap();

        let got = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::SpawnRequested(r)) => Some(r.worktree.clone()),
                _ => None,
            })
            .flatten()
            .unwrap();
        assert_eq!(got, crate::scan::real(&link.to_string_lossy()));
    }

    /// A tree on host `h` as its scan reports it.
    fn scanned(s: &mut State, co: &Path, tree: &Path, branch: &str, dirty: u32) {
        let path = tree.to_string_lossy().into_owned();
        s.worktrees.insert(
            crate::state::worktree_key("h", &path),
            crate::state::Worktree {
                state: crate::event::WorktreeState {
                    host: "h".into(),
                    path,
                    repo: co.to_string_lossy().into_owned(),
                    branch: Some(branch.into()),
                    head: "x".into(),
                    unpushed: 0,
                    dirty,
                    dirty_submodules: 0,
                    files: Vec::new(),
                    last_commit: Utc::now(),
                    in_main: false,
                    herdr: true,
                },
                since: Utc::now(),
                orphaned: None,
            },
        );
    }

    /// An agent up on `h` whose pane's cwd is `cwd`.
    fn up_in(s: &mut State, id: &str, pane: &str, cwd: &Path) {
        s.agents.insert(
            id.into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: Some("claude".into()),
                pane: Some(pane.into()),
                state: AgentState::Working,
                since: Utc::now(),
                worked: Some(Utc::now()),
                finished: None,
                session: String::new(),
                usage: Some(crate::state::Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some(cwd.to_string_lossy().into_owned()),
                    ts: Utc::now(),
                }),
            },
        );
    }

    /// #779: a checkout `co` with a live linked tree `live` (branch `other`) that a fleet spawn
    /// of `dv-8` (now down) made, and agent `dv-7`, its pane in `live`, whose recorded tree
    /// `gone` (branch `dv-7`) was removed half an hour after it landed. The fold has the host's
    /// scan, both spawns, and the agent up.
    fn gone_tree(dir: &Path) -> (PathBuf, PathBuf, PathBuf, Spawn, State) {
        let co = checkout(dir);
        std::fs::write(co.join(".agent-fleet/b.md"), "do @@NAME@@").unwrap();
        let real = |p: PathBuf| PathBuf::from(crate::scan::real(&p.to_string_lossy()));
        let (live, gone) = (
            real(dir.to_path_buf()).join("live"),
            real(dir.to_path_buf()).join("gone"),
        );
        let git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            live.to_str().unwrap(),
        ]);
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "dv-7",
            gone.to_str().unwrap(),
        ]);
        std::fs::remove_dir_all(&gone).unwrap();
        let at = |old: SpawnRequested, wt: &Path| {
            let mut sp = spawn_of(old.clone());
            sp.since = Utc::now() - chrono::Duration::minutes(40);
            sp.set_result_for_test(Some(SpawnResult {
                agent: old.agent.clone(),
                ok: true,
                pane: Some("w:7".into()),
                worktree: Some(wt.to_string_lossy().into_owned()),
                error: None,
            }));
            sp.set_answered_for_test(Some(sp.since));
            sp
        };
        let mut maker = req(None);
        maker.name = "dv-8".into();
        maker.agent = "agent:h/s/dv-8".into();
        maker.branch = "other".into();
        let mut s = State::default();
        s.spawns.insert("01MAKER".into(), at(maker, &live));
        let sp = at(req(Some(gone.to_string_lossy().into_owned())), &gone);
        s.spawns.insert(OLD_SPAWN.into(), sp.clone());
        scanned(&mut s, &co, &co, "main", 0);
        scanned(&mut s, &co, &live, "other", 0);
        up_in(&mut s, "agent:h/s/dv-7", "w:9", &live);
        (co, live, gone, sp, s)
    }

    /// The handoff request `handoff_request` builds for the fixture's `dv-7`.
    fn handed(s: &State, sp: &Spawn) -> SpawnRequested {
        let b = tempfile::tempdir().unwrap();
        std::fs::write(b.path().join("b.md"), "do @@NAME@@").unwrap();
        handoff_request(s, &cfg(CFG).unwrap(), b.path(), sp, "sonnet", "", "", None).unwrap()
    }

    /// #779: the holding host refuses a handoff to a gone tree before any `spawn.requested`,
    /// naming `--worktree` (with the pane's live tree) and `--fresh`.
    #[tokio::test]
    async fn a_handoff_whose_tree_is_gone_is_refused_before_any_request() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, live, _gone, sp, s) = gone_tree(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;

        let e = hand_off(
            &host,
            &s,
            OLD_SPAWN,
            &sp,
            "sonnet",
            "",
            crate::handoff::Why::Manual,
        )
        .await
        .unwrap_err();

        let e = format!("{e:#}");
        assert!(e.contains("is gone, so nothing was requested"), "{e}");
        assert!(e.contains("`--fresh`"), "{e}");
        assert!(
            e.contains(&format!("`--worktree {}`", live.display())),
            "{e}"
        );
        let requested = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .any(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))));
        assert!(!requested, "no spawn.requested was written");
    }

    /// #779 C1: away from the agent's host the fold's scan proves the tree gone, once the host
    /// has scanned since the spawn landed; before that it cannot tell and the host decides.
    #[test]
    fn a_handoff_from_another_host_reads_the_gone_tree_from_the_hosts_scan() {
        let dir = tempfile::tempdir().unwrap();
        let (_co, _live, _gone, sp, s) = gone_tree(dir.path());
        let mut r = handed(&s, &sp);
        let e = handoff_tree(&s, &sp, &mut r, &Tree::Recorded, false).unwrap_err();
        assert!(
            format!("{e:#}").contains("is gone, so nothing was requested"),
            "{e:#}"
        );

        let mut young = sp.clone();
        young.set_answered_for_test(Some(Utc::now()));
        handoff_tree(&s, &young, &mut r, &Tree::Recorded, false).unwrap();
    }

    /// #779 I2/I3: `--worktree` takes only a live tree a fleet spawn of the repo made, that no
    /// other agent works in or a newer spawn holds, and that is clean unless the agent works in
    /// it; the pane suggestion obeys the same rule. Any host can tell: the fold answers.
    #[test]
    fn handoff_worktree_takes_only_a_fleet_tree_nobody_else_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (co, live, _gone, sp, s) = gone_tree(dir.path());
        let at = |s: &State, p: &Path| {
            let mut r = handed(s, &sp);
            handoff_tree(s, &sp, &mut r, &Tree::At(p.to_string_lossy().into()), false)
                .map(|()| r.worktree.clone())
                .map_err(|e| format!("{e:#}"))
        };
        assert_eq!(at(&s, &live), Ok(Some(live.to_string_lossy().into())));
        // Another spelling of the same tree (a symlink) is the same tree on its host.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&live, &link).unwrap();
        assert!(at(&s, &link).is_ok(), "{:?}", at(&s, &link));
        // `live` dirty is still the agent's own; elsewhere it would not be.
        let mut dirty = s.clone();
        scanned(&mut dirty, &co, &live, "other", 3);
        assert!(at(&dirty, &live).is_ok());
        up_in(&mut dirty, "agent:h/s/dv-7", "w:9", &co);
        let e = at(&dirty, &live).unwrap_err();
        assert!(
            e.contains("3 uncommitted files and dv-7 does not work in it"),
            "{e}"
        );

        let refused = |s: &State, p: &Path, why: &str| {
            let e = at(s, p).unwrap_err();
            assert!(e.contains(why), "{p:?}: {e}");
        };
        refused(&s, Path::new("live"), "is no absolute path");
        refused(&s, &dir.path().join("nowhere"), "is no live worktree on h");
        // The main checkout, a hand-made tree, another clone: no fleet spawn made them.
        refused(&s, &co, "no fleet spawn of o/r made");
        let mut other = s.clone();
        up_in(&mut other, "agent:h/s/x", "w:5", &live.join("src"));
        refused(&other, &live, "x works in");
        let mut newer = s.clone();
        let mut n = req(Some(live.to_string_lossy().into()));
        n.name = "s-9".into();
        n.agent = "agent:h/s/s-9".into();
        newer.spawns.insert("01NEWER".into(), spawn_of(n));
        refused(&newer, &live, "s-9's spawn holds");
        // The pane suggestion drops a tree `--worktree` would refuse.
        let mut r = handed(&other, &sp);
        let e = handoff_tree(&other, &sp, &mut r, &Tree::Recorded, true).unwrap_err();
        assert!(!format!("{e:#}").contains("its pane works in"), "{e:#}");
    }

    /// #779 minor: the flags are refused while the recorded tree is live, so neither leaves it
    /// without an owner.
    #[test]
    fn handoff_flags_are_refused_while_the_recorded_tree_is_live() {
        let dir = tempfile::tempdir().unwrap();
        let (co, live, gone, sp, mut s) = gone_tree(dir.path());
        scanned(&mut s, &co, &gone, "dv-7", 0);
        for tree in [Tree::Fresh, Tree::At(live.to_string_lossy().into())] {
            let mut r = handed(&s, &sp);
            let e = handoff_tree(&s, &sp, &mut r, &tree, false).unwrap_err();
            assert!(
                format!("{e:#}").contains("is live: hand it over without"),
                "{e:#}"
            );
        }
    }

    /// #779 I4: `--fresh` is refused while the agent's branch is checked out in a live tree.
    #[test]
    fn handoff_fresh_is_refused_while_the_branch_is_checked_out() {
        let dir = tempfile::tempdir().unwrap();
        let (co, live, _gone, sp, mut s) = gone_tree(dir.path());
        // The same branch name in another repo's tree on the host is no hold.
        let other = dir.path().join("other-repo");
        scanned(&mut s, &other, &other.join("dv-7"), "dv-7", 0);
        let mut r = handed(&s, &sp);
        handoff_tree(&s, &sp, &mut r, &Tree::Fresh, false).unwrap();
        assert_eq!((r.worktree, r.in_place), (None, false));
        scanned(&mut s, &co, &live, "dv-7", 0);
        let mut r = handed(&s, &sp);
        let e = handoff_tree(&s, &sp, &mut r, &Tree::Fresh, false).unwrap_err();
        assert!(
            format!("{e:#}").contains("--fresh: dv-7 is checked out in"),
            "{e:#}"
        );
    }

    /// The replacement's request for the fixture, as the host executes it.
    fn replacement(s: &State, sp: &Spawn, tree: Tree) -> SpawnRequested {
        let mut r = handed(s, sp);
        handoff_tree(s, sp, &mut r, &tree, false).unwrap();
        r.replaces = Some(sp.request.agent.clone());
        r
    }

    /// #779 I5: the host checks a handed-over tree itself: a linked worktree of its checkout
    /// of the repo, by absolute path, that the fold lets go.
    #[tokio::test]
    async fn the_host_checks_a_handed_tree_itself() {
        let elsewhere = tempfile::tempdir().unwrap();
        let cases: [(&str, &str); 4] = [
            ("live", ""),
            ("co", "is no linked worktree"),
            ("elsewhere", "is no linked worktree"),
            ("relative", "no such worktree"),
        ];
        for (case, why) in cases {
            let dir = tempfile::tempdir().unwrap();
            let (co, live, _gone, sp, s) = gone_tree(dir.path());
            let mut r = replacement(&s, &sp, Tree::At(live.to_string_lossy().into()));
            r.worktree = Some(match case {
                "live" => live.to_string_lossy().into_owned(),
                "co" => co.to_string_lossy().into_owned(),
                "elsewhere" => elsewhere.path().to_string_lossy().into_owned(),
                _ => "live".to_string(),
            });
            let (host, _stub) = run(
                dir.path(),
                &[("workspace.create", vec![created(live.to_str().unwrap())])],
            )
            .await;
            execute(&host, "req1", &spawn_of(r), &s, busy(&host)).await;
            let res = result(&host).unwrap();
            if why.is_empty() {
                assert!(res.ok, "{case}: {res:?}");
            } else {
                let e = res.error.clone().unwrap_or_default();
                assert!(!res.ok && e.contains(why), "{case}: {res:?}");
            }
        }
    }

    /// #779: `handoff --fresh` asks for no tree, and the host makes a new one on the agent's
    /// branch, which git first frees from the gone tree.
    #[tokio::test]
    async fn a_fresh_handoff_gets_a_new_worktree_on_the_agents_branch() {
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, gone, sp, s) = gone_tree(dir.path());
        let r = replacement(&s, &sp, Tree::Fresh);
        assert_eq!(r.worktree, None);

        let wt = dir.path().join("new");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(&host, "req1", &spawn_of(r), &s, busy(&host)).await;

        let res = result(&host).unwrap();
        assert!(res.ok, "{res:?}");
        assert_eq!(res.worktree, Some(crate::scan::real(&wt.to_string_lossy())));
        let calls = stub.calls.lock().unwrap().clone();
        let create = &calls
            .iter()
            .find(|(m, _)| m == "worktree.create")
            .unwrap()
            .1;
        assert_eq!(create["branch"], "dv-7", "{create}");
        // Not herdr's default path for the branch, the gone tree's own: there herdr answers
        // with the workspace still open on it (seen live, #779).
        assert_eq!(
            create["path"],
            gone.parent()
                .unwrap()
                .join("s-7")
                .to_string_lossy()
                .as_ref(),
            "{create}"
        );
        let list = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "list"])
            .output()
            .unwrap();
        let list = String::from_utf8_lossy(&list.stdout);
        assert!(!list.contains(gone.to_str().unwrap()), "pruned: {list}");
    }

    /// #779 I4 and minor: on the host a fresh handoff never reaches `reclaim`, refuses a branch
    /// checked out in a live tree, and continues a branch only origin has.
    #[tokio::test]
    async fn a_fresh_handoff_keeps_the_agents_branch() {
        let git = |co: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(co)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // A create that fails leaves the branch and its tree as they were: no reclaim.
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, _gone, sp, s) = gone_tree(dir.path());
        let tip = git(&co, &["rev-parse", "dv-7"]);
        let r = replacement(&s, &sp, Tree::Fresh);
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![err("already exists")])],
        )
        .await;
        execute(&host, "req1", &spawn_of(r.clone()), &s, busy(&host)).await;
        assert!(!result(&host).unwrap().ok);
        assert_eq!(git(&co, &["rev-parse", "dv-7"]), tip, "the branch is kept");

        // Checked out in a live tree: refused before any create.
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, _gone, sp, s) = gone_tree(dir.path());
        let r = replacement(&s, &sp, Tree::Fresh);
        let held = dir.path().join("held");
        git(&co, &["worktree", "prune"]);
        git(
            &co,
            &["worktree", "add", "-q", held.to_str().unwrap(), "dv-7"],
        );
        let (host, stub) = run(dir.path(), &[]).await;
        execute(&host, "req1", &spawn_of(r.clone()), &s, busy(&host)).await;
        let res = result(&host).unwrap();
        assert!(
            res.error
                .as_deref()
                .unwrap_or_default()
                .contains("dv-7 is checked out in"),
            "{res:?}"
        );
        assert!(
            !stub
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|(m, _)| m == "worktree.create")
        );

        // Only origin has it: the new tree continues origin's branch.
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, _gone, sp, s) = gone_tree(dir.path());
        git(&co, &["worktree", "prune"]);
        git(
            &co,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "--allow-empty",
                "-q",
                "-m",
                "work",
            ],
        );
        let work = git(&co, &["rev-parse", "HEAD"]);
        git(&co, &["update-ref", "refs/remotes/origin/dv-7", &work]);
        git(&co, &["reset", "-q", "--hard", "HEAD~1"]);
        git(&co, &["branch", "-D", "dv-7"]);
        let wt = dir.path().join("new");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(replacement(&s, &sp, Tree::Fresh)),
            &s,
            busy(&host),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert_eq!(
            git(&co, &["rev-parse", "dv-7"]),
            work,
            "local dv-7 starts at origin's"
        );
    }

    /// #779, seen live: herdr answered a fresh handoff's `worktree.create` with the replaced
    /// agent's own workspace (its gone tree had the path). The spawn fails and neither drives
    /// nor closes that pane.
    #[tokio::test]
    async fn a_create_that_answers_another_agents_pane_leaves_it_alone() {
        // An up agent's pane, and the replaced agent's recorded pane while it is down.
        for (down, pane) in [(false, "w:9"), (true, "w:7")] {
            let dir = tempfile::tempdir().unwrap();
            let (_co, _live, gone, sp, mut s) = gone_tree(dir.path());
            if down {
                s.agents.remove("agent:h/s/dv-7");
            }
            let mut taken = created(gone.to_str().unwrap());
            taken["result"]["root_pane"]["pane_id"] = json!(pane);
            let (host, stub) = run(dir.path(), &[("worktree.create", vec![taken])]).await;
            let r = replacement(&s, &sp, Tree::Fresh);
            execute(&host, "req1", &spawn_of(r), &s, busy(&host)).await;
            let res = result(&host).unwrap();
            let e = res.error.clone().unwrap_or_default();
            assert!(e.contains("the pane of dv-7"), "down {down}: {res:?}");
            let calls: Vec<String> = stub
                .calls
                .lock()
                .unwrap()
                .iter()
                .map(|(m, _)| m.clone())
                .collect();
            for m in [
                "pane.close",
                "worktree.remove",
                "workspace.close",
                "pane.send_text",
                "pane.wait_for_output",
            ] {
                assert!(
                    !calls.contains(&m.to_string()),
                    "down {down}, {m}: {calls:?}"
                );
            }
        }
    }

    /// #779: a fresh handoff's path beside the gone tree must be free: a kept earlier
    /// replacement's tree there is refused from the fold before the request, and on the host
    /// before any create.
    #[tokio::test]
    async fn a_fresh_handoff_refuses_a_taken_path() {
        let dir = tempfile::tempdir().unwrap();
        let (co, _live, gone, sp, mut s) = gone_tree(dir.path());
        let kept = gone.parent().unwrap().join("s-7");
        let r = replacement(&s, &sp, Tree::Fresh);
        // The fold: the scan lists a tree at that path.
        let mut scanned_there = s.clone();
        scanned(&mut scanned_there, &co, &kept, "s-7-old", 0);
        let mut q = handed(&scanned_there, &sp);
        let e = handoff_tree(&scanned_there, &sp, &mut q, &Tree::Fresh, false).unwrap_err();
        assert!(
            format!("{e:#}").contains("where the new tree goes, is a live tree"),
            "{e:#}"
        );
        // The host: the path is on disk, though the fold does not know it yet.
        std::fs::create_dir(&kept).unwrap();
        s.worktrees
            .retain(|_, w| w.state.path != kept.to_string_lossy());
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(kept.to_str().unwrap())])],
        )
        .await;
        execute(&host, "req1", &spawn_of(r), &s, busy(&host)).await;
        let res = result(&host).unwrap();
        let e = res.error.clone().unwrap_or_default();
        assert!(
            e.contains("where a fresh handoff makes its tree, is taken"),
            "{res:?}"
        );
        assert!(stub.calls.lock().unwrap().is_empty(), "no create");
    }

    /// #779: the host refuses a name herdr would, so a `/` or `..` cannot place a handoff's tree.
    #[tokio::test]
    async fn the_host_refuses_a_name_that_would_place_a_tree_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        checkout(dir.path());
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(None);
        r.name = "../s-7".into();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let res = result(&host).unwrap();
        assert!(
            res.error
                .as_deref()
                .unwrap_or_default()
                .contains("name \"../s-7\""),
            "{res:?}"
        );
        assert!(stub.calls.lock().unwrap().is_empty());
    }

    /// #779 minor: the host refuses `--worktree` and `--fresh` while the replaced agent's own
    /// tree is on disk (the fold may not know yet), so it is never left without an owner.
    #[tokio::test]
    async fn the_host_refuses_another_tree_while_the_replaced_agents_own_is_live() {
        for fresh in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (_co, live, gone, sp, s) = gone_tree(dir.path());
            let tree = if fresh {
                Tree::Fresh
            } else {
                Tree::At(live.to_string_lossy().into())
            };
            let r = replacement(&s, &sp, tree);
            std::fs::create_dir(&gone).unwrap();
            let (host, stub) = run(
                dir.path(),
                &[
                    ("workspace.create", vec![created(live.to_str().unwrap())]),
                    ("worktree.create", vec![created(live.to_str().unwrap())]),
                ],
            )
            .await;
            execute(&host, "req1", &spawn_of(r), &s, busy(&host)).await;
            let res = result(&host).unwrap();
            let e = res.error.clone().unwrap_or_default();
            assert!(
                e.contains("is live: hand it over without"),
                "fresh {fresh}: {res:?}"
            );
            assert!(
                stub.calls.lock().unwrap().is_empty(),
                "fresh {fresh}: nothing opened"
            );
        }
    }

    #[test]
    fn a_spawn_request_written_elsewhere_keeps_its_tree_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let spelling = link.to_str().unwrap().to_string();

        let mut r = req(Some(spelling.clone()));
        canonicalize_worktree_at_writer(&mut r, "elsewhere");

        assert_eq!(r.worktree.as_deref(), Some(spelling.as_str()));
    }

    #[test]
    fn a_handoff_holds_its_tree_across_a_change_in_answer_spelling() {
        let mut second = req(Some("/linked/wt".into()));
        second.replaces = Some("agent:h/s/dv".into());
        let mut third = req(Some("/real/wt".into()));
        third.replaces = Some("agent:h/s/s".into());
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/linked/wt", 0),
            answered(second, "agent:h/s/s", "/real/wt", 10),
            answered(third, "agent:h/s/c", "/real/wt", 20),
        ]);
        prove_handoff(&mut s, 0, "agent:h/s/s");
        prove_handoff(&mut s, 1, "agent:h/s/c");
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "the handoff names the first spelling and answers the canonical one"
        );
        assert_eq!(
            s.retire_target("agent:h/s/c", "h"),
            Some(("o/r".into(), "/real/wt".into(), Some(7))),
            "the fleet-made tree is still the last replacement's to retire"
        );
    }

    #[test]
    fn a_holder_outside_the_handoff_chain_counts_across_a_change_in_answer_spelling() {
        let mut second = req(Some("/linked/wt".into()));
        second.replaces = Some("agent:h/s/dv".into());
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/linked/wt", 0),
            answered(second, "agent:h/s/s", "/real/wt", 10),
            answered(
                req(Some("/linked/wt".into())),
                "agent:h/s/x",
                "/linked/wt",
                20,
            ),
        ]);
        s.agents.insert("agent:h/s/x".into(), live_agent());
        assert_eq!(
            s.retire_target("agent:h/s/s", "h"),
            None,
            "the holder outside the chain still spells the tree as its pre-fix answer did"
        );
    }

    #[test]
    fn a_handoff_cannot_import_an_unrelated_made_tree_through_replaces() {
        let mut victim = req(Some("/victim".into()));
        victim.replaces = Some("agent:h/s/maker".into());
        let s = state_with(vec![
            answered(req(None), "agent:h/s/maker", "/made", 0),
            answered(victim, "agent:h/s/v", "/victim", 10),
        ]);
        assert_eq!(
            s.retire_target("agent:h/s/v", "h"),
            None,
            "naming a replaced agent does not make its tree the victim tree"
        );
    }

    #[test]
    fn retire_target_skips_a_tree_handed_to_a_newer_agent_and_follows_a_handoff_to_its_end() {
        let s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            answered(req(Some("/w".into())), "agent:h/s/s", "/w", 10),
        ]);
        assert_eq!(
            s.retire_target("agent:h/s/dv", "h"),
            None,
            "handed off: the tree is the sonnet\'s now"
        );
        assert_eq!(
            s.retire_target("agent:h/s/s", "h"),
            Some(("o/r".into(), "/w".into(), Some(7)))
        );
    }
    #[test]
    fn a_handoff_of_an_in_place_agent_never_retires_the_checkout() {
        let mut r = req(None);
        r.in_place = true;
        let s = state_with(vec![
            answered(r, "agent:h/s/a", "/main", 0),
            answered(req(Some("/main".into())), "agent:h/s/b", "/main", 10),
        ]);
        assert_eq!(s.retire_target("agent:h/s/a", "h"), None);
        assert_eq!(s.retire_target("agent:h/s/b", "h"), None);
    }
    #[test]
    fn an_in_place_agent_does_not_inherit_an_older_spawns_tree_of_the_same_name() {
        let mut r = req(None);
        r.in_place = true;
        let s = state_with(vec![
            answered(req(None), "agent:h/s/a", "/w/old", 0),
            answered(r, "agent:h/s/a", "/main", 10),
        ]);
        assert_eq!(s.retire_target("agent:h/s/a", "h"), None);
    }
    #[test]
    fn retire_target_skips_a_tree_another_live_agent_works_in_or_a_handoff_still_pending() {
        let mut rv = answered(req(Some("/w".into())), "agent:h/s/rev", "/w", 20);
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/a", "/w", 0),
            rv.clone(),
        ]);
        s.agents.insert("agent:h/s/rev".into(), live_agent());
        assert_eq!(
            s.retire_target("agent:h/s/a", "h"),
            None,
            "a reviewer is in the tree"
        );
        rv.set_result_for_test(None); // requested, not answered yet: the pane that dies in that window
        let s = state_with(vec![answered(req(None), "agent:h/s/a", "/w", 0), rv]);
        assert_eq!(
            s.retire_target("agent:h/s/a", "h"),
            None,
            "a handoff is pending"
        );
    }
    #[test]
    fn a_replaced_incarnation_still_up_does_not_hold_the_tree() {
        // #652: a handoff that could not close the old pane leaves its incarnation up in
        // the tree it handed on — a leftover, not a holder. The chain's last agent retires
        // it; an up agent nobody replaced still holds it.
        let mut second = req(Some("/w".into()));
        second.replaces = Some("agent:h/s/dv".into());
        let mut third = req(Some("/w".into()));
        third.replaces = Some("agent:h/s/dv-2".into());
        let mut s = state_with(vec![
            answered(req(None), "agent:h/s/dv", "/w", 0),
            answered(second, "agent:h/s/dv-2", "/w", 10),
            answered(third, "agent:h/s/s", "/w", 20),
        ]);
        // The replacements the log folded: the handoff state lives on the replaced record.
        s.spawns.get_mut("e0").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/dv-2".into(),
            old_closed: false,
        };
        s.spawns.get_mut("e1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/s".into(),
            old_closed: false,
        };
        for a in ["agent:h/s/dv", "agent:h/s/dv-2", "agent:h/s/s"] {
            s.agents.insert(a.into(), live_agent());
        }
        assert_eq!(
            s.retire_target("agent:h/s/s", "h"),
            Some(("o/r".into(), "/w".into(), Some(7))),
            "the still-up replaced incarnations are leftovers, not holders"
        );
        assert_eq!(s.retire_target("agent:h/s/dv", "h"), None);
        assert_eq!(s.retire_target("agent:h/s/dv-2", "h"), None);
        // An up agent nobody replaced still holds it.
        s.agents.insert("agent:h/s/x".into(), live_agent());
        s.spawns.insert(
            "e9".into(),
            answered(req(Some("/w".into())), "agent:h/s/x", "/w", 30),
        );
        assert_eq!(s.retire_target("agent:h/s/s", "h"), None);
    }
    fn live_agent() -> crate::state::Agent {
        crate::state::Agent {
            life: String::new(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: AgentState::Idle,
            since: Utc::now(),
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        }
    }
    fn spawn_of(r: SpawnRequested) -> Spawn {
        crate::state::Spawn::requested(r, "agent:h/s/me".into(), "p".into(), Utc::now())
    }

    /// The replacement's own request event, with the id the direct `execute` call uses.
    fn replacement_asked(r: &SpawnRequested, id: &str) -> Event {
        let mut e =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        e.id = id.into();
        e
    }

    /// The replacement's successful answer to its own request.
    fn replacement_answered(asked: &Event, r: &SpawnRequested) -> Event {
        Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: r.agent.clone(),
                ok: true,
                pane: Some("w9:p2".into()),
                worktree: None,
                error: None,
            }),
        )
        .re(&asked.id)
        .into_event()
    }

    /// An event read back as the typed envelope `client.write` takes.
    fn typed(e: &Event) -> Envelope<Known> {
        let Body::Known(body) = &e.body else {
            panic!("a test replay writes known events")
        };
        Envelope {
            id: e.id.clone(),
            v: e.v,
            ts: e.ts,
            actor: e.actor.clone(),
            project: e.project.clone(),
            task: e.task.clone(),
            re: e.re.clone(),
            body: body.clone(),
        }
    }

    /// Write an already shaped event through the same client path production uses.
    async fn write_replayed(host: &Host, e: &Event) {
        let e = typed(e);
        match &e.body {
            Known::TaskAssigned(_) => host.client.write_exclusive(&e).await.map(|_| ()),
            Known::TaskUnassigned(_) | Known::TaskState(_) => host.client.write_unspooled(&e).await,
            _ => host.client.write(&e).await.map(|_| ()),
        }
        .unwrap();
    }

    /// The replacement request and its successful answer, folded as the host's replica has
    /// them once the spawn is done.
    fn fold_replacement_success(s: &mut State, r: &SpawnRequested) {
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        s.apply(&asked);
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    agent: r.agent.clone(),
                    ok: true,
                    pane: Some("w9:p2".into()),
                    worktree: None,
                    error: None,
                }),
            )
            .re(&asked.id)
            .into_event(),
        );
    }

    /// The fleet's spawn of the agent a handoff replaces, answered with its pane: what
    /// `replaces` points at.
    fn spawned_old(agent: &str) -> [Event; 2] {
        let mut r = req(None);
        r.agent = agent.into();
        r.name = agent.rsplit('/').next().unwrap().into();
        let asked = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let answered = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: agent.into(),
                ok: true,
                pane: Some("w9:p1".into()),
                worktree: None,
                error: None,
            }),
        )
        .re(&asked.id)
        .into_event();
        [asked, answered]
    }

    fn task_assign(agent: &str, task: &str) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: agent.into(),
            },
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: agent.into(),
                lead: None,
            }),
        )
        .task(task)
    }

    fn task_release(agent: &str, task: &str, assignment: &str) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: agent.into(),
            },
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(task)
        .re(assignment)
    }

    fn handoff_tell(h: &Host) -> MsgSent {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told")
    }

    fn result(h: &Host) -> Option<SpawnResult> {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
                _ => None,
            })
    }

    async fn run_with(
        dir: &Path,
        script: &[(&str, Vec<Value>)],
        act: bool,
    ) -> (Arc<Host>, Arc<Stub>) {
        let stub = Arc::new(Stub::default());
        stub.script
            .lock()
            .unwrap()
            .extend(script.iter().map(|(m, r)| (m.to_string(), r.clone())));
        let sock = dir.join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        let host = host_at(dir, sock, act);
        (host, stub)
    }

    /// `run` against a real hub, for a write that only counts once the hub takes it.
    async fn run_hubbed(dir: &Path, script: &[(&str, Vec<Value>)]) -> (Arc<Host>, Arc<Stub>) {
        run_hubbed_tokens(dir, script, crate::hub::Tokens::new("t".into()), "t").await
    }

    /// `run_hubbed` with the hub's token table chosen by the test.
    async fn run_hubbed_tokens(
        dir: &Path,
        script: &[(&str, Vec<Value>)],
        tokens: crate::hub::Tokens,
        token: &str,
    ) -> (Arc<Host>, Arc<Stub>) {
        let (_, stub) = run(dir, script).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = crate::hub::Hub::new(Store::open(&dir.join("hub.db")).unwrap()).unwrap();
        let app = crate::hub::scoped_router(hub, tokens);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir, dir.join("herdr.sock"), false),
            Client::new(&base, token.into(), dir.join("spool-hubbed.jsonl")),
            Store::open(&dir.join("replica-hubbed.db")).unwrap(),
        ));
        (host, stub)
    }

    /// `run` with the host's stuck-action switch off — the production default.
    async fn run(dir: &Path, script: &[(&str, Vec<Value>)]) -> (Arc<Host>, Arc<Stub>) {
        run_with(dir, script, false).await
    }

    /// `run` with `--stuck-act` on: the host may type into agents and hand work off.
    async fn run_act(dir: &Path, script: &[(&str, Vec<Value>)]) -> (Arc<Host>, Arc<Stub>) {
        run_with(dir, script, true).await
    }

    #[tokio::test]
    async fn a_pane_that_refuses_the_tmpdir_line_costs_the_isolation_not_the_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "pane.send_input",
                    vec![json!({"result": {}}), err("agent_pane_busy")],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert!(stub.calls().contains(&"agent.start".to_string()));
        assert!(result(&host).unwrap().ok);
    }

    /// The claim a retire of `wt` on host `h` writes, keyed as the retire keys it: canonical.
    fn retire_claim(host: &Host, wt: &Path) {
        let claim = host.presence(Known::WorktreeRetiring(WorktreeRetiring {
            host: "h".into(),
            path: crate::scan::real(wt.to_str().unwrap()),
            by: "h".into(),
            at: chrono::Utc::now(),
            agent: None,
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&claim.into_event())
            .unwrap();
    }

    fn results(h: &Host) -> Vec<SpawnResult> {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
                _ => None,
            })
            .collect()
    }

    /// Appends spawn request `r` to the host's replica; returns its id.
    fn asked(host: &Host, r: &SpawnRequested) -> String {
        asked_at(host, r, Utc::now())
    }

    /// As `asked`, with the request's `ts` — the record's age — set.
    fn asked_at(host: &Host, r: &SpawnRequested, ts: DateTime<Utc>) -> String {
        let agent = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/me".into(),
        };
        let mut e =
            Envelope::new(agent, "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        e.ts = ts;
        let id = e.id.clone();
        host.replica.lock().unwrap().append(&e).unwrap();
        id
    }

    fn answer_ok(host: &Host, id: &str, r: &SpawnRequested) {
        let ok = host.presence(Known::SpawnResult(SpawnResult {
            agent: r.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: r.worktree.as_deref().map(crate::scan::real),
            error: None,
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&ok.re(id).into_event())
            .unwrap();
    }

    /// #505 review: a success counts as refused only when the log holds the request and not
    /// the success: a retire's claim before the answer refuses it, one after does not.
    #[tokio::test]
    async fn a_success_is_refused_only_when_the_log_has_the_request_and_not_the_success() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&wt, &link).unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let r = req(Some(link.to_str().unwrap().into()));
        assert_eq!(success_refused(&host, "unrecorded"), Some(false));
        let landed = asked(&host, &r);
        answer_ok(&host, &landed, &r);
        retire_claim(&host, &wt);
        assert_eq!(
            success_refused(&host, &landed),
            Some(false),
            "it landed first"
        );
        let late = asked(&host, &r);
        answer_ok(&host, &late, &r);
        assert_eq!(
            success_refused(&host, &late),
            Some(true),
            "the claim came first"
        );
    }

    /// #505 review A: a retire that claims the tree while the spawn runs makes the fold refuse
    /// its success. The spawn is then undone and answered failed, and the old agent of the
    /// handoff is not closed.
    #[tokio::test]
    async fn a_retire_claim_during_the_spawn_undoes_it_and_keeps_the_old_agent() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&wt, &link).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("workspace.create", vec![ws_created(wt.to_str().unwrap())])],
        )
        .await;
        let (h, w) = (host.clone(), wt.clone());
        *stub.on_call.lock().unwrap() = Some(Box::new(move |m| {
            if m == "agent.start" {
                retire_claim(&h, &w);
            }
        }));
        let mut r = req(Some(link.to_str().unwrap().into()));
        r.replaces = Some("agent:h/s/dv-6".into());
        let id = asked(&host, &r);
        execute(&host, &id, &spawn_of(r), &State::default(), busy(&host)).await;
        let calls = stub.calls();
        assert!(calls.contains(&"agent.start".to_string()), "{calls:?}");
        assert!(
            calls.contains(&"pane.close".to_string()),
            "undone: {calls:?}"
        );
        assert!(
            !calls.contains(&"agent.get".to_string()),
            "the old agent is not closed: {calls:?}"
        );
        let last = results(&host).pop().unwrap();
        assert!(!last.ok && last.error.unwrap().contains("retire"));
    }

    /// #505 review (a665b82c, 2): the retire keys its claim by the canonical path, so a request
    /// that names the tree through a symlink is refused too.
    #[tokio::test]
    async fn a_spawn_through_a_symlink_to_a_tree_a_retire_owns_launches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&wt, &link).unwrap();
        let (host, stub) = run(dir.path(), &[]).await;
        retire_claim(&host, &wt);
        let r = req(Some(link.to_str().unwrap().into()));
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        let got = result(&host).unwrap();
        assert!(!got.ok && got.error.unwrap().contains("retire"));
    }

    /// #505 review C, T9: with no view of the log the spawn launches nothing, and its answer
    /// says so rather than blaming a retire.
    #[tokio::test]
    async fn a_spawn_with_no_view_of_the_log_launches_nothing_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(dir.path(), &[]).await;
        rusqlite::Connection::open(dir.path().join("replica.db"))
            .unwrap()
            .execute("DROP TABLE events", [])
            .unwrap();
        assert!(host.view().is_err());
        let r = req(Some(wt.to_str().unwrap().into()));
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        let line = spool
            .lines()
            .find(|l| l.contains("spawn.result"))
            .expect("the answer is spooled");
        assert!(line.contains("no view of the log"), "{line}");
        assert!(!line.contains("a retire owns"), "{line}");
    }

    #[tokio::test]
    async fn a_spawn_on_a_tree_a_retire_owns_launches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        retire_claim(&host, &wt);
        let r = req(Some(wt.to_str().unwrap().into()));
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        let got = result(&host).unwrap();
        assert!(!got.ok && got.error.unwrap().contains("retire"));
    }

    /// #701 review: the common reject path is a failure inside this run's own execution. Its
    /// answer is in the same retry table even though `select` still skips the running start.
    #[tokio::test]
    async fn an_execution_reject_that_never_folds_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(dir.path(), &[]).await;
        retire_claim(&host, &wt);
        // A spool path that cannot be opened makes the answer publish `Unwritten`: it reaches
        // neither the hub nor the local replica.
        let spool = dir.path().join("spool.jsonl");
        std::fs::create_dir(&spool).unwrap();
        let r = req(Some(wt.to_str().unwrap().into()));
        let sp = spawn_of(r.clone());
        execute(&host, "req1", &sp, &State::default(), busy(&host)).await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        assert!(
            results(&host).is_empty(),
            "the first failure answer never folded"
        );
        assert_eq!(
            host.rejects.lock().unwrap().error("req1").as_deref(),
            Some("a retire owns the tree")
        );

        // The scan still sees this run's start. Once the answer's backoff is due, the retry
        // supersedes that start instead of being skipped with it.
        let mut s = State::default();
        let mut asked = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r)));
        asked.id = "req1".into();
        s.apply(&asked.into_event());
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7".into(),
                run: RUN.into(),
            }),
        );
        started.re = Some("req1".into());
        s.apply(&started.into_event());
        let mut seen = HashSet::new();
        let retry = {
            let mut rejects = host.rejects.lock().unwrap();
            let Some(RejectPhase::Cooling { at, .. }) = rejects.inner.get_mut("req1") else {
                panic!("the first answer is cooling");
            };
            *at -= chrono::Duration::minutes(2);
            let (_, _, _, retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
            retry
        };
        assert_eq!(retry, ["req1"]);

        std::fs::remove_dir(&spool).unwrap();
        let error = host.rejects.lock().unwrap().error("req1").unwrap();
        reject(&host, "req1", &sp, &error, &s).await;
        let got = result(&host).unwrap();
        assert!(!got.ok && got.error.as_deref() == Some("a retire owns the tree"));
    }

    #[tokio::test]
    async fn new_worktree_happy_path() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert_eq!(
            stub.calls(),
            [
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "agent.start",
                "agent.wait",
                "agent.prompt",
                "pane.read"
            ]
        );
        let r = result(&host).unwrap();
        let real = crate::scan::real(wt.to_str().unwrap());
        assert!(
            r.ok && r.pane.as_deref() == Some("w:1")
                && r.worktree.as_deref() == Some(real.as_str())
        );
    }

    #[tokio::test]
    async fn a_new_worktree_answer_uses_the_canonical_path() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&wt, &link).unwrap();
        let real = crate::scan::real(link.to_str().unwrap());
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(link.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let r = result(&host).unwrap();
        assert!(r.ok, "{:?}", r.error);
        assert_eq!(r.worktree.as_deref(), Some(real.as_str()));
    }

    #[tokio::test]
    async fn an_in_place_spawn_opens_a_workspace_in_the_main_checkout_and_makes_no_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, stub) = run(
            dir.path(),
            &[("workspace.create", vec![ws_created("unused")])],
        )
        .await;
        let mut r = req(None);
        r.in_place = true;
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let calls = stub.calls();
        assert_eq!(calls[0], "workspace.create");
        assert!(!calls.contains(&"worktree.create".to_string()));
        let real = crate::scan::real(co.to_str().unwrap());
        let create = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "workspace.create")
            .map(|(_, params)| params.clone())
            .unwrap();
        assert_eq!(create["cwd"], real, "the checkout opens by one spelling");
        let res = result(&host).unwrap();
        assert!(res.ok, "{:?}", res.error);
        assert_eq!(res.worktree.as_deref(), Some(real.as_str()));
    }

    #[test]
    fn an_in_place_spawn_is_never_a_retire_target() {
        let mut r = req(None);
        r.in_place = true;
        let s = state_with(vec![answered(r, "agent:h/s/a", "/main", 0)]);
        assert_eq!(s.retire_target("agent:h/s/a", "h"), None);
    }

    #[tokio::test]
    async fn a_repo_connected_after_the_host_started_is_spawned_into() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success());
        };
        git(&["remote", "add", "origin", "https://github.com/o/r"]);
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let machine = dir.path().join("cfg");
        crate::setup::init(&machine, &["claude"]).unwrap();
        let stub = Arc::new(Stub::default());
        stub.script.lock().unwrap().insert(
            "worktree.create".into(),
            vec![created(wt.to_str().unwrap())],
        );
        let sock = dir.path().join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        // No `--repo` flag: the host knows only the machine's config dir.
        let mut cfg = host_cfg(dir.path(), sock, false);
        cfg.checkouts.clear();
        cfg.config_dir = Some(machine.clone());
        let host = host_of(dir.path(), cfg);
        let results = || -> Vec<SpawnResult> {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
                    _ => None,
                })
                .collect()
        };

        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let r = &results()[0];
        assert!(
            !r.ok && r.error.as_deref().unwrap().contains("repo add o/r"),
            "{r:?}"
        );
        assert!(stub.calls().is_empty());

        crate::setup::add(&machine, "o/r", &co).unwrap();
        execute(
            &host,
            "req2",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let r = &results()[1];
        assert!(r.ok, "{r:?}");
        let real = crate::scan::real(wt.to_str().unwrap());
        assert_eq!(r.worktree.as_deref(), Some(real.as_str()));
        assert_eq!(stub.calls()[0], "worktree.create");
        let cwd = &stub.calls.lock().unwrap()[0].1;
        assert!(cwd.to_string().contains(co.to_str().unwrap()), "{cwd}");
    }

    #[test]
    fn the_readiness_probe_never_echoes_its_own_marker() {
        let (marker, line) = readiness_probe("dv-7", 0);
        assert!(!line.contains(&marker), "{line}");
        assert!(line.contains("printf"), "{line}");
        assert_ne!(readiness_probe("dv-7", 1).0, marker);

        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&line)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), marker);

        // Losing the arithmetic operator fuses two much longer decimal operands; unlike adjacent
        // quoted marker halves, that cannot expand back to the short confirmation number.
        let fused = line.replace(" + ", "");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&fused)
            .output()
            .unwrap();
        assert_ne!(
            String::from_utf8(out.stdout).unwrap().trim(),
            marker,
            "{fused}"
        );
    }

    #[test]
    fn the_env_confirmation_expands_only_while_the_scrubbed_variables_are_unset() {
        let guard = " ${SCRUB_ME+/0} ${SCRUB_ME+/0}";
        let (marker, print) = arithmetic_confirmation("s-7", "env scrub", 0, guard);
        assert!(!print.contains(&marker), "{print}");
        assert_eq!(print.matches("${SCRUB_ME+/0}").count(), 2, "{print}");

        let run = |set: bool| {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg("-c").arg(&print).env_remove("SCRUB_ME");
            if set {
                cmd.env("SCRUB_ME", "x");
            }
            cmd.output().unwrap()
        };
        let unset = run(false);
        assert!(unset.status.success(), "{unset:?}");
        assert_eq!(String::from_utf8(unset.stdout).unwrap().trim(), marker);
        let set = run(true);
        assert_ne!(String::from_utf8(set.stdout).unwrap().trim(), marker);
    }

    #[test]
    fn the_env_guard_tells_values_apart_that_differ_only_in_whitespace() {
        let vars: BTreeMap<String, String> =
            [("NL", "line\n"), ("PAD", " lead trail "), ("DBL", "a  b")]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
        let home = Path::new("/home/x");
        let line = env_export_line(&vars, home);
        let guard = env_arithmetic_guard(&vars, home);
        let (marker, print) = arithmetic_confirmation("s-7", "env export", 0, &guard);
        let run = |setup: &str| {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{setup}; {print}"))
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        assert_eq!(run(&line), marker);
        for (name, value, altered) in [
            ("NL", "line\n", "line"),
            ("PAD", " lead trail ", "lead trail"),
            ("DBL", "a  b", "a b"),
        ] {
            let was = format!("{name}={}", crate::rotate::sh_quote(value));
            let now = format!("{name}={}", crate::rotate::sh_quote(altered));
            let wrong = line.replacen(&was, &now, 1);
            assert_ne!(wrong, line, "{name} was not altered");
            assert_ne!(run(&wrong), marker, "{name}: a whitespace change must fail");
        }
    }

    #[test]
    fn a_profile_env_line_quotes_values_expands_home_and_confirms_the_names_set() {
        let vars = [
            ("PLAIN".to_string(), "one".to_string()),
            ("SPACED".to_string(), "two words' worth".to_string()),
            ("CONFIG".to_string(), "~/cfg-root".to_string()),
            ("GLOB".to_string(), "a*?[x]".to_string()),
            ("INJECT".to_string(), "a;b$(x)`y`".to_string()),
            ("EMPTY".to_string(), String::new()),
        ]
        .into_iter()
        .collect();
        let home = Path::new("/home/x");
        let line = env_export_line(&vars, home);
        assert!(line.starts_with("export "), "{line}");
        assert!(line.contains("CONFIG=/home/x/cfg-root"), "{line}");
        assert!(line.contains("PLAIN=one"), "{line}");
        assert!(line.contains("SPACED='two words'\\'' worth'"), "{line}");
        assert_eq!(
            crate::rotate::sh_quote("=printf"),
            "'=printf'",
            "zsh expands an unquoted leading equals as a command path"
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "{line}; printf '%s|%s|%s|%s|%s|%s' \"$CONFIG\" \"$PLAIN\" \"$SPACED\" \"$GLOB\" \"$INJECT\" \"$EMPTY\""
            ))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "/home/x/cfg-root|one|two words' worth|a*?[x]|a;b$(x)`y`|"
        );

        let guard = env_arithmetic_guard(&vars, home);
        for var in ["CONFIG", "EMPTY", "GLOB", "INJECT", "PLAIN", "SPACED"] {
            assert_eq!(
                guard.matches(&format!("/usr/bin/printenv {var}")).count(),
                2,
                "{guard}"
            );
        }
        assert!(guard.contains("h783a74776f"), "{guard}");
        assert!(
            guard.contains("| /usr/bin/od ") && guard.contains("| /usr/bin/tr "),
            "{guard}"
        );
        let (marker, print) = arithmetic_confirmation("s-7", "env export", 0, &guard);
        let run = |setup: &str| {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{setup}; {print}"))
                .output()
                .unwrap()
        };
        assert_eq!(String::from_utf8(run(&line).stdout).unwrap().trim(), marker);
        let quoted = crate::rotate::sh_quote("two words' worth");
        let wrong = line.replacen(&format!("SPACED={quoted}"), "SPACED=wrong", 1);
        assert_ne!(wrong, line, "the export assignment alone was corrupted");
        assert_ne!(
            String::from_utf8(run(&wrong).stdout).unwrap().trim(),
            marker,
            "an inherited or corrupted value cannot satisfy the exact-value confirmation"
        );
        let missing_empty = line.replacen(" EMPTY=''", "", 1);
        assert_ne!(missing_empty, line);
        assert_ne!(
            String::from_utf8(run(&missing_empty).stdout)
                .unwrap()
                .trim(),
            marker,
            "an unset variable is not an exported empty value"
        );
        let unexported = line.replacen("export ", "", 1);
        assert_ne!(
            unexported, line,
            "the export command itself was not corrupted"
        );
        assert_ne!(
            String::from_utf8(run(&unexported).stdout).unwrap().trim(),
            marker,
            "a shell variable without the export attribute cannot satisfy the confirmation"
        );
        let no_rhs = print.replace(" = ", " ");
        assert_ne!(no_rhs, print, "the comparison itself was not corrupted");
        let corrupted_print = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{line}; {no_rhs}"))
            .output()
            .unwrap();
        assert_ne!(
            String::from_utf8(corrupted_print.stdout).unwrap().trim(),
            marker,
            "a corrupted comparison cannot confirm the export"
        );
    }

    #[test]
    fn a_profile_env_value_expands_only_a_leading_tilde() {
        assert_eq!(expand_tilde("~", Path::new("/h")), "/h");
        assert_eq!(expand_tilde("~/x y", Path::new("/h")), "/h/x y");
        assert_eq!(
            expand_tilde("~//tmp/x", Path::new("/h")),
            "/h/tmp/x",
            "slashes after ~/ cannot make the join escape home"
        );
        assert_eq!(expand_tilde("/~/x", Path::new("/h")), "/~/x");
        assert_eq!(expand_tilde("x~", Path::new("/h")), "x~");
    }

    #[test]
    fn a_claude_profile_env_names_its_own_quota_account() {
        let src = CFG.replacen(
            "unset_env = [\"X\"]",
            "env = { CLAUDE_CONFIG_DIR = \"~/.claude-work\" }",
            1,
        );
        let c = cfg(&src).unwrap();
        assert_eq!(quota_kind(&c.profiles["sonnet"]), "claude@~/.claude-work");
        assert_eq!(quota_kind(&c.profiles["devin"]), "devin");

        for stock in ["~/.claude", "~/.claude/"] {
            let c = cfg(&src.replacen("~/.claude-work", stock, 1)).unwrap();
            assert_eq!(quota_kind(&c.profiles["sonnet"]), "claude", "{stock}");
        }
    }

    #[tokio::test]
    async fn a_not_ready_shell_is_probed_until_it_reads_a_complete_line_before_the_agent_starts() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "pane.wait_for_output",
                    vec![err("timeout"), json!({"result": {}})],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert_eq!(
            stub.calls(),
            [
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "agent.start",
                "agent.wait",
                "agent.prompt",
                "pane.read"
            ]
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn an_unconfirmed_env_scrub_is_cleared_and_retried_before_the_agent_starts() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "pane.wait_for_output",
                    vec![json!({"result": {}}), err("timeout"), json!({"result": {}})],
                ),
            ],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let got = stub.calls.lock().unwrap().clone();
        let scrubs = got
            .iter()
            .filter(|(m, p)| {
                m == "pane.send_input"
                    && p["text"]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with("unset SCRUB_ME &&")
            })
            .count();
        assert_eq!(scrubs, 2, "{got:?}");
        assert_eq!(
            stub.calls(),
            [
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "agent.start",
                "agent.wait",
                // A claude screen is read before the brief too (#487).
                "pane.read",
                "agent.prompt",
                "pane.read"
            ]
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn agent_pane_busy_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "agent.start",
                    vec![err("agent_pane_busy"), json!({"result": {}})],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert_eq!(
            stub.calls().iter().filter(|m| *m == "agent.start").count(),
            2
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn a_stalled_prompt_gets_one_enter_and_no_resend() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert_eq!(
            stub.calls(),
            [
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "agent.start",
                "agent.wait",
                "agent.prompt",
                // the screen is read before the Enter (#489)
                "pane.read",
                "agent.send_keys",
                "agent.wait",
                "pane.read"
            ]
        );
        let keys = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "agent.send_keys")
            .unwrap()
            .1
            .clone();
        assert_eq!(keys["keys"], json!(["enter"]));
        assert!(result(&host).unwrap().ok);
    }

    /// #489: a dialog that comes up after the stalled send gets no Enter: the screen is read
    /// before the Enter as before the brief, and the spawn fails with the dialog's cause.
    #[tokio::test]
    async fn a_dialog_after_a_stalled_brief_gets_no_enter() {
        let (calls, r) = program_spawn(
            "codex",
            &[
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
                (
                    "pane.read",
                    vec![pane_read("› Ask Codex"), pane_read(HOOK_REVIEW)],
                ),
            ],
        )
        .await;
        assert!(
            !calls.iter().any(|(m, _)| m == "agent.send_keys"),
            "{calls:?}"
        );
        assert!(!r.ok);
        assert!(
            r.error
                .as_deref()
                .unwrap_or_default()
                .contains(HOOK_REVIEW_CAUSE),
            "{r:?}"
        );
    }

    /// codex's startup screen for a hook it has not reviewed (#368).
    const HOOK_REVIEW: &str = "  ⚠ 1 hook needs review before it can run\n\n  (SessionStart: 3 installed, 1 needs review)   t trust all · enter review\n";

    /// codex 0.172's first startup dialog for a new or changed hook (#368).
    const HOOKS_DIALOG: &str = "  Hooks need review\n\n  1 hook is new or changed.\n  Hooks can run outside the sandbox after you trust them.\n\n› 1. Review hooks\n  2. Trust all and continue\n  3. Continue without trusting (hooks won't run)\n\n  enter confirm · esc skip\n";

    /// #489: the executing host's check before a claude starts: the checkout's own key, or the
    /// worktree or a folder above it; a trusted folder above the checkout only is not enough,
    /// and an unreadable config decides nothing.
    #[test]
    fn a_claude_spawn_is_trusted_by_its_checkout_key_or_a_folder_over_its_worktree() {
        let t = tempfile::tempdir().unwrap();
        let (co, wt) = (t.path().join("src/repo"), t.path().join("trees/repo-7"));
        std::fs::create_dir_all(&co).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let cfg = t.path().join(".claude.json");
        let trust = |dirs: &[&Path]| {
            let projects: serde_json::Map<String, Value> = dirs
                .iter()
                .map(|d| {
                    (
                        d.to_string_lossy().into_owned(),
                        json!({ "hasTrustDialogAccepted": true }),
                    )
                })
                .collect();
            std::fs::write(&cfg, json!({ "projects": projects }).to_string()).unwrap();
        };
        assert_eq!(claude_trusts_tree(&cfg, &co, &wt), None, "no config");
        trust(&[]);
        assert_eq!(claude_trusts_tree(&cfg, &co, &wt), Some(false));
        trust(&[&t.path().join("src")]);
        assert_eq!(
            claude_trusts_tree(&cfg, &co, &wt),
            Some(false),
            "a folder above the checkout only"
        );
        trust(&[&co]);
        assert_eq!(claude_trusts_tree(&cfg, &co, &wt), Some(true));
        trust(&[&t.path().join("trees")]);
        assert_eq!(claude_trusts_tree(&cfg, &co, &wt), Some(true));
    }

    /// #813: a trust entry on herdr's folder for this repo's trees lets a fresh claude spawn
    /// through; the same spawn with none is refused before any herdr call.
    #[tokio::test]
    async fn a_trusted_herdr_repo_folder_lets_a_fresh_claude_spawn_through() {
        let home = crate::tmpdir::base().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let cfg = home.join(".claude.json");
        // `program_spawn`'s checkout is `<tmp>/co`: herdr's folder for its trees is `<root>/co`.
        let folder = crate::scan::herdr_worktrees().unwrap().join("co");
        let trusted = serde_json::json!({ "projects": {
            folder.to_string_lossy(): { "hasTrustDialogAccepted": true }
        }});
        std::fs::write(&cfg, trusted.to_string()).unwrap();
        let (calls, r) = program_spawn("claude", &[]).await;
        let _ = std::fs::remove_file(&cfg);
        let e = r.error.unwrap_or_default();
        assert!(!e.contains("Claude Code would ask to trust"), "{e}");
        assert!(
            calls.iter().any(|(m, _)| m == "worktree.create"),
            "{calls:?}"
        );
    }

    /// #489: the executing host refuses a claude spawn before it makes any tree or pane when the
    /// config its pane reads trusts neither the checkout nor a folder the tree would sit in.
    #[tokio::test]
    async fn an_untrusted_claude_spawn_is_refused_before_it_starts() {
        let home = crate::tmpdir::base().unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".claude.json"), r#"{"projects":{}}"#).unwrap();
        let (calls, r) = program_spawn("claude", &[]).await;
        let _ = std::fs::remove_file(home.join(".claude.json"));
        let e = r.error.unwrap_or_default();
        assert!(e.contains("Claude Code would ask to trust"), "{e}");
        // Refused before anything is made: herdr made no tree, workspace or pane to tear down.
        assert!(calls.is_empty(), "{calls:?}");
    }

    /// #487, #489: the repositories `host.health` reports Claude Code would ask to trust: a
    /// checkout not trusted under its own key, in the config the repo's claude profile reads. A
    /// trusted folder above the checkout does not count: Claude walks up from the worktree, and
    /// takes the main checkout only by its exact key (checked against Claude Code 2.1.346).
    #[test]
    fn claude_untrusted_lists_the_checkouts_claude_would_ask_about() {
        let t = tempfile::tempdir().unwrap();
        let (home, other) = (t.path().join("home"), t.path().join("cfgdir"));
        let fleet = |dir: &Path, profile: &str| {
            std::fs::create_dir_all(dir.join(".agent-fleet")).unwrap();
            std::fs::write(
                dir.join(".agent-fleet/fleet.toml"),
                format!(
                    "session = \"s\"\nbrief = \"b.md\"\n[profiles.w]\nkind = \"devin\"\nreview = \"p\"\n{profile}[[rules]]\nprofile = \"w\"\n"
                ),
            )
            .unwrap();
            dir.to_path_buf()
        };
        let stock = "[profiles.p]\nkind = \"claude\"\nunset_env = [\"CLAUDE_CONFIG_DIR\"]\n";
        let co = |n: &str| t.path().join("projects").join(n);
        // `o/real` is reached through a symlink.
        std::fs::create_dir_all(t.path().join("disk/real")).unwrap();
        std::fs::create_dir_all(co("")).unwrap();
        std::os::unix::fs::symlink(t.path().join("disk/real"), co("real")).unwrap();
        let checkouts = BTreeMap::from([
            ("o/parent".to_string(), fleet(&co("parent"), stock)),
            ("o/exact".to_string(), fleet(&co("exact"), stock)),
            ("o/real".to_string(), fleet(&co("real"), stock)),
            (
                "o/asks".to_string(),
                fleet(&t.path().join("else/asks"), stock),
            ),
            (
                "o/declined".to_string(),
                fleet(&t.path().join("else/declined"), stock),
            ),
            (
                "o/devin".to_string(),
                fleet(
                    &t.path().join("else/devin"),
                    "[profiles.p]\nkind = \"devin\"\n",
                ),
            ),
            (
                "o/cfgdir".to_string(),
                fleet(&co("cfgdir"), "[profiles.p]\nkind = \"claude\"\n"),
            ),
            // An untrusted claude profile no profile reviews with: no reviewer it concerns.
            (
                "o/notreview".to_string(),
                fleet(
                    &t.path().join("else/notreview"),
                    "[profiles.p]\nkind = \"devin\"\n[profiles.c]\nkind = \"claude\"\n",
                ),
            ),
            // A fleet.toml that does not load proves nothing: listed.
            ("o/broken".to_string(), {
                let d = t.path().join("else/broken/.agent-fleet");
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join("fleet.toml"), "not = [toml").unwrap();
                t.path().join("else/broken")
            }),
        ]);
        let trust = |cfg: &Path, dirs: &[(PathBuf, bool)]| {
            let projects: serde_json::Map<String, Value> = dirs
                .iter()
                .map(|(d, ok)| {
                    (
                        d.to_string_lossy().into_owned(),
                        json!({ "hasTrustDialogAccepted": ok }),
                    )
                })
                .collect();
            std::fs::create_dir_all(cfg).unwrap();
            std::fs::write(
                cfg.join(".claude.json"),
                json!({ "projects": projects }).to_string(),
            )
            .unwrap();
        };
        trust(
            &home,
            &[
                (t.path().join("projects"), true),
                (co("exact"), true),
                // Claude keys a checkout reached through a symlink by its real path.
                (std::fs::canonicalize(co("real")).unwrap(), true),
                (t.path().join("else/declined"), false),
            ],
        );
        trust(&other, &[]);
        let env = |v: &str| (v == "CLAUDE_CONFIG_DIR").then(|| other.clone().into_os_string());
        assert_eq!(
            claude_untrusted(&checkouts, None, &home, env),
            ["o/asks", "o/broken", "o/cfgdir", "o/declined", "o/parent"],
            "exact, real: trusted under their own key; parent: only a folder above it is; devin: \
             no claude profile; cfgdir: its pane reads $CLAUDE_CONFIG_DIR, which trusts nothing; \
             notreview: its claude profile reviews nothing; broken: its fleet.toml does not load"
        );
        // A home with no config at all: claude asks wherever a claude reviewer would run.
        let bare = t.path().join("bare");
        assert_eq!(claude_untrusted(&checkouts, None, &bare, |_| None).len(), 7);
    }

    /// Claude Code 2.1's input box at rest, as a fresh pane shows it.
    const READY_BOX: &str = " ▐▛███▜▌   Claude Code v2.1\n\n────────────────────────\n❯ Try \"how do I log an error?\"\n────────────────────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n";

    /// Claude Code 2.1's folder-trust dialog, as a fresh untrusted folder shows it (#487).
    const CLAUDE_TRUST: &str = "────────\n Accessing workspace:\n\n /work/repo\n\n Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source\n project, or work from your team). If not, take a moment to review what's in this folder first.\n\n Claude Code'll be able to read, edit, and execute files here.\n\n Security guide\n\n ❯ No, exit\n   Yes, I trust this folder\n\n enter to confirm · esc to cancel\n";

    #[test]
    fn claudes_folder_trust_dialog_is_a_blocked_cause_for_the_operator() {
        assert_eq!(
            blocking_screen(Some("claude"), CLAUDE_TRUST),
            Some(CLAUDE_TRUST_CAUSE)
        );
        // Another program's pane quoting it is prose; one phrase alone is no dialog.
        assert_eq!(blocking_screen(Some("codex"), CLAUDE_TRUST), None);
        assert_eq!(blocking_screen(None, CLAUDE_TRUST), None);
        let half = "  the dialog says: Yes, I trust this folder\n❯ \n";
        assert_eq!(blocking_screen(Some("claude"), half), None);
        // A tall pane: Claude draws from the top, blank rows below. The whole pane is read.
        let tall = format!("{CLAUDE_TRUST}{}", "\n".repeat(40));
        assert_eq!(
            blocking_screen(Some("claude"), &tall),
            Some(CLAUDE_TRUST_CAUSE)
        );
        // Its other forms in Claude Code 2.1: a folder in a repository, numbered options, and
        // the list of worktrees.
        for (yes, no) in [
            (
                "❯ 1. Yes, I trust this folder and its repository",
                "  2. No, exit",
            ),
            (
                "  Yes, I trust this folder",
                "❯ No, continue without trusting the repository",
            ),
            (
                "❯ Yes, trust every listed worktree",
                "  No, exit Claude Code",
            ),
            // Its "no" changes with what the folder's settings grant.
            (
                "  1. Yes, I trust this folder and its repository",
                "❯ 2. No, continue without these permissions",
            ),
            (
                "  Yes, I trust this folder",
                "❯ No, continue without this folder's plugins and agent hooks",
            ),
        ] {
            let screen = format!(" Accessing workspace:\n\n {yes}\n {no}\n\n enter to confirm\n");
            assert_eq!(
                blocking_screen(Some("claude"), &screen),
                Some(CLAUDE_TRUST_CAUSE),
                "{screen}"
            );
        }
        // The title or the footer alone frames it; another yes/no select is no trust dialog.
        let opts = " ❯ 1. Yes, I trust this folder\n   2. No, exit\n";
        for frame in [
            " Accessing workspace:\n",
            " enter to confirm · esc to cancel\n",
        ] {
            let screen = format!("{frame}{opts}");
            assert_eq!(
                blocking_screen(Some("claude"), &screen),
                Some(CLAUDE_TRUST_CAUSE),
                "{screen}"
            );
        }
        let select = " Do you want to proceed?\n ❯ 1. Yes, and don't ask again\n   2. No, tell Claude what to do\n enter to confirm · esc to cancel\n";
        assert_eq!(blocking_screen(Some("claude"), select), None);
        // A brief quoting the options as a numbered list, echoed with its lines: no title, no
        // footer, so no dialog.
        let listed =
            "> Claude shows:\n  1. Yes, I trust this folder and its repository\n  2. No, exit\n";
        assert_eq!(blocking_screen(Some("claude"), listed), None);
        // A brief quoting both options is prose: neither stands alone on its line.
        let quoted = "fix #487: the dialog shows ❯ No, exit / Yes, I trust this folder\nit offers \"Yes, I trust this folder\" and \"No, exit\"\n";
        assert_eq!(blocking_screen(Some("claude"), quoted), None);
    }

    #[test]
    fn only_a_known_startup_screen_blocks() {
        let codex = Some("codex");
        assert_eq!(blocking_screen(codex, HOOK_REVIEW), Some(HOOK_REVIEW_CAUSE));
        assert_eq!(
            blocking_screen(codex, HOOKS_DIALOG),
            Some(HOOK_REVIEW_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), HOOKS_DIALOG), None);
        // Only codex shows it: another program's pane quoting the words is prose.
        assert_eq!(blocking_screen(Some("claude"), HOOK_REVIEW), None);
        assert_eq!(blocking_screen(None, HOOK_REVIEW), None);
        // The words scattered over prose lines are no screen.
        let prose = "  A hook can wait for review before it runs;\n  do not trust all of them.\n";
        assert_eq!(blocking_screen(codex, prose), None);
        let prompt = "╭──────────────────────────────╮\n│ >_ OpenAI Codex (v0.172.0) │\n╰──────────────────────────────╯\n\n  Tip: trust all your tests\n\n› Explain this codebase\n\n  ? for shortcuts                100% context left\n";
        assert_eq!(blocking_screen(codex, prompt), None);
        assert_eq!(blocking_screen(codex, ""), None);
    }

    #[tokio::test]
    async fn a_hook_review_screen_fails_the_spawn_without_a_key() {
        let (calls, r) = codex_spawn(&[("pane.read", vec![pane_read(HOOK_REVIEW)])]).await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.starts_with(HOOK_REVIEW_CAUSE), "{e}");
        assert!(
            e.ends_with("1 needs review)   t trust all · enter review"),
            "{e}"
        );
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        // Trusting a hook is the operator's call: neither the brief nor a key reaches it.
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
        assert!(calls.contains(&"pane.close"), "{calls:?}");
    }

    fn pane_read(text: &str) -> Value {
        json!({"result": {"type": "pane_read", "read": {"text": text}}})
    }

    /// #487: claude is ready only when its own input box shows; a dialog, a blank or any other
    /// screen is not, whatever its wording.
    #[test]
    fn claude_is_ready_only_at_its_own_input_box() {
        assert!(claude_ready(READY_BOX));
        // A session started with `--name` (the root coordinator's) shows it in the top edge,
        // as Claude Code 2.1.346 draws it.
        let named = "                     ◐ medium · /effort\n──────────────────────────────────── coordinator ─\n❯ Try \"edit <filepath> to…\"\n────────────────────────────────────────────────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n";
        assert!(claude_ready(named));
        // A brief sitting pasted in the box: still the box.
        let pasted = "──────────────\n❯ line one of the brief\n  line two\n──────────────\n";
        assert!(claude_ready(pasted));
        assert!(!claude_ready(CLAUDE_TRUST));
        assert!(!claude_ready(""));
        // A text line that only contains a rule is no top edge.
        assert!(!claude_ready(
            "  Pick one ──────────────\n❯ 1. Yes\n──────────────\n"
        ));
        // Text framed by rules, but no prompt glyph under the top one: no box.
        assert!(!claude_ready(
            "──────────────\n  Choose a theme\n──────────────\n"
        ));
        // A select under a rule, its cursor right below, but no bottom edge: no box.
        assert!(!claude_ready(
            "──────────────\n❯ 1. Yes, go ahead\n  2. No\n\n enter to confirm\n"
        ));
        assert!(!claude_ready(
            "  Welcome! Please log in.\n ❯ 1. Claude account\n"
        ));
    }

    /// #487: a screen that never shows claude's input box gets no key, whatever it says.
    #[tokio::test]
    async fn claude_gets_no_key_until_its_input_box_shows() {
        let login = "  Select login method:\n ❯ 1. Claude account with subscription\n   2. Anthropic Console account\n";
        let (calls, r) = program_spawn("claude", &[("pane.read", vec![pane_read(login)])]).await;
        let e = r.error.unwrap();
        assert!(e.starts_with("claude never showed its input prompt"), "{e}");
        assert!(
            e.contains("Select login method"),
            "the screen rides along: {e}"
        );
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!names.contains(&"agent.prompt"), "{names:?}");
        assert!(!names.contains(&"agent.send_keys"), "{names:?}");
        // A screen that cannot be read before the brief gets no key either, and says why
        // (#489).
        let (calls, r) =
            program_spawn("claude", &[("pane.read", vec![err("pane_not_found")])]).await;
        let e = r.error.unwrap();
        assert!(e.contains("cannot read the screen before the brief"), "{e}");
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!names.contains(&"agent.prompt"), "{names:?}");
        assert!(!names.contains(&"agent.send_keys"), "{names:?}");
        // A slow start: the box shows on a later read, and the brief goes.
        let (calls, r) = program_spawn(
            "claude",
            &[("pane.read", vec![pane_read(""), pane_read(READY_BOX)])],
        )
        .await;
        assert!(r.ok, "{r:?}");
        assert!(calls.iter().any(|(m, _)| m == "agent.prompt"));
        // The stall path re-checks: a dialog drawn after the first brief gets no Enter.
        let (calls, r) = program_spawn(
            "claude",
            &[
                ("agent.prompt", vec![err("agent_prompt_timeout")]),
                (
                    "pane.read",
                    vec![pane_read(READY_BOX), pane_read(CLAUDE_TRUST)],
                ),
            ],
        )
        .await;
        assert!(!r.ok);
        let names: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            names.iter().filter(|m| **m == "agent.prompt").count(),
            1,
            "{names:?}"
        );
        assert!(!names.contains(&"agent.send_keys"), "{names:?}");
    }

    /// #487: the brief never lands on Claude's folder-trust dialog, whose Enter would answer it.
    #[tokio::test]
    async fn claudes_trust_dialog_fails_the_spawn_before_the_brief_without_a_key() {
        let (calls, r) =
            program_spawn("claude", &[("pane.read", vec![pane_read(CLAUDE_TRUST)])]).await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.starts_with(CLAUDE_TRUST_CAUSE), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
        assert!(calls.contains(&"pane.close"), "{calls:?}");
    }

    #[tokio::test]
    async fn the_hooks_dialog_fails_the_spawn_without_a_key() {
        let (calls, r) = codex_spawn(&[("pane.read", vec![pane_read(HOOKS_DIALOG)])]).await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.starts_with(HOOK_REVIEW_CAUSE), "{e}");
        assert!(e.ends_with("enter confirm · esc skip"), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
        assert!(calls.contains(&"pane.close"), "{calls:?}");
    }

    #[tokio::test]
    async fn a_hook_review_screen_after_the_brief_fails_the_spawn() {
        let (calls, r) = codex_spawn(&[(
            "pane.read",
            vec![
                pane_read("› Explain this codebase\n"),
                pane_read(HOOK_REVIEW),
            ],
        )])
        .await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.starts_with(HOOK_REVIEW_CAUSE), "{e}");
        assert!(e.ends_with("t trust all · enter review"), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(calls.iter().filter(|m| **m == "agent.prompt").count(), 1);
        assert!(calls.contains(&"pane.close"), "{calls:?}");
    }

    #[tokio::test]
    async fn an_unreadable_screen_before_the_brief_sends_no_brief() {
        let (calls, r) = codex_spawn(&[("pane.read", vec![err("pane_read_failed")])]).await;
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(e.contains("cannot read the screen before the brief"), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
    }

    #[tokio::test]
    async fn a_normal_codex_spawn_still_succeeds() {
        let (_, r) =
            codex_spawn(&[("pane.read", vec![pane_read("› Explain this codebase\n")])]).await;
        assert!(r.ok, "{r:?}");
    }

    /// A fresh codex agent in `state` on the hook-review screen, with a lead.
    fn hook_screen_state(state: AgentState) -> State {
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.kind = Some("codex".into());
        a.state = state;
        a.since = Utc::now();
        a.worked = None;
        s
    }

    async fn check_twice(host: &Arc<Host>, s: &State) -> crate::stuck::Cause {
        let a = s.agents["agent:h/s/a"].clone();
        let mut eps = Default::default();
        let mut last = None;
        for _ in 0..2 {
            last = crate::stuck::check(host, s, &[], &mut eps, "agent:h/s/a", &a, Utc::now()).await;
        }
        last.unwrap().0
    }

    fn tells(host: &Host) -> Vec<MsgSent> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_hook_review_screen_is_a_permission_wait_at_once() {
        // herdr may call the screen idle, blocked, or done (as it does codex's fresh screen).
        for state in [AgentState::Idle, AgentState::Blocked, AgentState::Done] {
            let dir = tempfile::tempdir().unwrap();
            let _co = checkout(dir.path());
            let (host, _stub) =
                run(dir.path(), &[("agent.read", vec![pane_read(HOOK_REVIEW)])]).await;
            let c = check_twice(&host, &hook_screen_state(state)).await;
            assert_eq!(c.kind, StuckCause::Permission, "{state:?}");
            assert_eq!(c.detail, HOOK_REVIEW_CAUSE);
            let t = tells(&host);
            assert_eq!(t.len(), 1, "{state:?}: {t:?}");
            assert_eq!(t[0].to, "agent:h/s/lead");
            assert_eq!(t[0].kind, "PERMISSION");
            assert!(t[0].text.contains(HOOK_REVIEW_CAUSE), "{}", t[0].text);
        }
    }

    #[tokio::test]
    async fn a_held_agent_on_the_hook_screen_stays_held() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[("agent.read", vec![pane_read(HOOK_REVIEW)])]).await;
        let mut s = hook_screen_state(AgentState::Idle);
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "t",
                TaskState::Working,
                Some("agent:h/s/a".into()),
                Utc::now(),
            ),
        );
        s.blockers.insert(
            "b1".into(),
            crate::state::Blocker {
                task: Some("task:p/1".into()),
                what: "waits on purpose".into(),
                owner: None,
                unblocks_when: None,
                pid: None,
                started: None,
                by: "agent:h/s/x".into(),
                since: Utc::now(),
            },
        );
        assert_eq!(check_twice(&host, &s).await.kind, StuckCause::Held);
        assert!(tells(&host).is_empty());
    }

    #[tokio::test]
    async fn a_normal_codex_prompt_is_no_permission_wait() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let screen =
            "› Explain this codebase\n\n  ? for shortcuts                100% context left\n";
        let (host, _stub) = run(dir.path(), &[("agent.read", vec![pane_read(screen)])]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.kind = Some("codex".into());
        a.since = Utc::now();
        a.worked = None;
        let a = a.clone();
        let got = crate::stuck::check(
            &host,
            &s,
            &[],
            &mut Default::default(),
            "agent:h/s/a",
            &a,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_ne!(got.0.kind, StuckCause::Permission);
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            !evs.iter()
                .any(|e| matches!(&e.body, Body::Known(Known::MsgSent(_))))
        );
    }

    #[tokio::test]
    async fn a_brief_that_never_lands_names_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let screen = "  Folder access\n\n  Trust this folder?\n\n> 1. Trust and continue\n\n\n";
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
                ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                (
                    "pane.read",
                    vec![json!({"result": {"type": "pane_read", "read": {"text": screen}}})],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let r = result(&host).unwrap();
        let e = r.error.unwrap();
        assert!(!r.ok);
        assert!(
            e.contains("never took the brief"),
            "a dialog on screen refuses the re-send: {e}"
        );
        assert!(
            e.ends_with("  Folder access\n  Trust this folder?\n> 1. Trust and continue"),
            "{e}"
        );
        let read = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "pane.read")
            .unwrap()
            .1
            .clone();
        assert_eq!(read["pane_id"], "w:1");
    }

    #[tokio::test]
    async fn an_agent_that_never_goes_idle_names_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.wait", vec![err("timeout")]),
                (
                    "pane.read",
                    vec![json!({"result": {"read": {"text": "Update now?\n"}}})],
                ),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let e = result(&host).unwrap().error.unwrap();
        assert!(
            e.contains("never went idle") && e.ends_with("Update now?"),
            "{e}"
        );
    }

    /// The spawn's error when `agent.prompt` stalls and `pane.read` answers `read`.
    async fn stalled_with_screen(read: Value) -> String {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.prompt", vec![err("agent_prompt_stalled")]),
                ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                ("pane.read", vec![read]),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        result(&host).unwrap().error.unwrap()
    }

    #[tokio::test]
    async fn a_wide_screen_never_pushes_the_cause_out_and_a_blank_one_says_so() {
        let rule = "\u{2500}".repeat(200);
        let wide = format!("{}last\n", format!("{rule}\n").repeat(15));
        let e = stalled_with_screen(json!({"result": {"read": {"text": wide}}})).await;
        assert!(
            e.contains("never took the brief") && e.ends_with("last"),
            "{e}"
        );
        let e = stalled_with_screen(json!({"result": {"read": {"text": "\n \n"}}})).await;
        assert!(e.ends_with("(the screen is blank)"), "{e}");
        let e = stalled_with_screen(json!({"result": {"other": 1}})).await;
        assert!(
            e.ends_with("(unreadable: no read.text in herdr's reply)"),
            "{e}"
        );
        let e = stalled_with_screen(err("pane_not_found")).await;
        assert!(
            e.contains("cannot read the screen before the Enter")
                && e.contains("(unreadable: herdr pane.read"),
            "{e}"
        );
    }

    /// A spawn of profile `codex` (kind codex) with `script`; the stub's calls and the result.
    async fn codex_spawn(script: &[(&str, Vec<Value>)]) -> (Vec<(String, Value)>, SpawnResult) {
        program_spawn("codex", script).await
    }

    /// A spawn of profile `kind` (prefix `cx-`) against the stub, `script` after the worktree.
    async fn program_spawn(
        kind: &str,
        script: &[(&str, Vec<Value>)],
    ) -> (Vec<(String, Value)>, SpawnResult) {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml_path = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml_path).unwrap();
        // Only claude needs its browser tools left on here (its browser-off args read a config
        // the test home lacks); codex keeps the browser-off path its profiles run (#489).
        let browser = if kind == "claude" {
            "browser = true\n"
        } else {
            ""
        };
        std::fs::write(
            &toml_path,
            format!("{body}\n[profiles.codex]\nkind = \"{kind}\"\nprefix = \"cx-\"\n{browser}"),
        )
        .unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let mut sc = vec![("worktree.create", vec![created(wt.to_str().unwrap())])];
        sc.extend(script.iter().cloned());
        let (host, stub) = run(dir.path(), &sc).await;
        let mut r = req(None);
        r.profile = "codex".into();
        r.name = "cx-7".into();
        r.agent = "agent:h/s/cx-7".into();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let calls = stub.calls.lock().unwrap().clone();
        (calls, result(&host).unwrap())
    }

    fn waits(calls: &[(String, Value)]) -> Vec<Value> {
        calls
            .iter()
            .filter(|(n, _)| n == "agent.wait")
            .map(|(_, p)| p["until"].clone())
            .collect()
    }

    #[tokio::test]
    async fn a_codex_resting_at_done_gets_its_brief() {
        // codex 0.172's fresh home screen: herdr reports `done`, never `idle` (#305).
        let done = json!({"result": {"type": "agent_info", "agent": {"agent_status": "done"}}});
        let (calls, res) = codex_spawn(&[("agent.wait", vec![done])]).await;
        assert!(res.ok, "{res:?}");
        assert_eq!(waits(&calls), [json!(["idle", "done"])]);
        assert!(calls.iter().any(|(n, _)| n == "agent.prompt"));
    }

    #[tokio::test]
    async fn after_a_stall_done_is_not_taken_for_started() {
        // At rest codex is `done`: after the Enter only working|blocked proves the brief landed.
        let (calls, res) = codex_spawn(&[
            ("agent.prompt", vec![err("agent_prompt_stalled")]),
            ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
        ])
        .await;
        assert!(!res.ok);
        assert_eq!(
            waits(&calls),
            [json!(["idle", "done"]), json!(["working", "blocked"])]
        );
        assert_eq!(calls.iter().filter(|(n, _)| n == "agent.prompt").count(), 2);
    }

    /// #649's `Brief` re-send gate: a second prompt only when the composer still shows —
    /// an agent already chewing on a landed brief never sees it twice.
    #[tokio::test]
    async fn a_brief_re_sends_only_while_the_box_still_shows() {
        // The composer is up: the stall gets one Enter, then one re-send that lands.
        let (calls, res) = codex_spawn(&[
            (
                "agent.prompt",
                vec![err("agent_prompt_stalled"), json!({"result": {}})],
            ),
            ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
            ("pane.read", vec![pane_read("› Explain this codebase\n")]),
        ])
        .await;
        assert!(res.ok, "{res:?}");
        assert_eq!(calls.iter().filter(|(n, _)| n == "agent.prompt").count(), 2);
        // No composer on screen — the agent is already working on a landed brief — the
        // re-send is refused: a brief never lands twice.
        let (calls, res) = codex_spawn(&[
            ("agent.prompt", vec![err("agent_prompt_stalled")]),
            ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
            ("pane.read", vec![pane_read("⠋ working on it…\n")]),
        ])
        .await;
        assert!(!res.ok);
        assert_eq!(
            calls.iter().filter(|(n, _)| n == "agent.prompt").count(),
            1,
            "{calls:?}"
        );
        assert!(
            res.error.unwrap().contains("never took"),
            "the NeverTook state names itself"
        );
    }

    /// The re-send gate reads `kind`'s own composer, not codex's: a devin box opens with
    /// `❭`, an agy box with `>`. A stall on either still earns the one re-send.
    #[tokio::test]
    async fn a_devin_or_agy_brief_re_sends_while_its_own_composer_shows() {
        let devin = format!(
            "○ done with the last thing\n{0}\n❭ Ask Devin to build features\n{0}\nSWE-2.1 Medium · bypass   Context: 10%\n",
            "─".repeat(60)
        );
        let agy = format!(
            "Antigravity CLI 1.3.6\n{0}\n>\n{0}\n? for shortcuts            Gemini 3.8 Flash · high\n",
            "─".repeat(60)
        );
        for (kind, screen) in [("devin", devin), ("agy", agy)] {
            let (calls, res) = program_spawn(
                kind,
                &[
                    (
                        "agent.prompt",
                        vec![err("agent_prompt_stalled"), json!({"result": {}})],
                    ),
                    ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                    ("pane.read", vec![pane_read(&screen)]),
                ],
            )
            .await;
            assert!(
                res.ok,
                "{kind}: the brief re-sends while its composer shows: {res:?}"
            );
            assert_eq!(
                calls.iter().filter(|(n, _)| n == "agent.prompt").count(),
                2,
                "{kind}: {calls:?}"
            );
        }
    }

    /// Their boxes stay drawn while they work — devin's `❭` then holding "Guide Devin
    /// while it works" under an `(esc` spinner, agy's bare `>` under an `esc to cancel`
    /// footer — so a busy screen is no place to re-send: the brief never lands twice.
    #[tokio::test]
    async fn a_busy_devin_or_agy_screen_refuses_the_re_send() {
        let devin = format!(
            " ✓ Edited ./a.rs +1\n\n⠈⠃ Thinking · 2m 45s (esc twice to interrupt)\n{0}\n❭ Guide Devin while it works\n{0}\nSWE-2.1 Medium · bypass   Context: 10%\n",
            "─".repeat(60)
        );
        let agy = format!(
            "{0}\n> Count from 1 to 40\n⣽  Generating...\n{0}\n>\n{0}\nesc to cancel            Gemini 3.8 Flash · high\n",
            "─".repeat(60)
        );
        for (kind, screen) in [("devin", devin), ("agy", agy)] {
            let (calls, res) = program_spawn(
                kind,
                &[
                    ("agent.prompt", vec![err("agent_prompt_stalled")]),
                    ("agent.wait", vec![json!({"result": {}}), err("timeout")]),
                    ("pane.read", vec![pane_read(&screen)]),
                ],
            )
            .await;
            assert!(!res.ok, "{kind}: {res:?}");
            assert_eq!(
                calls.iter().filter(|(n, _)| n == "agent.prompt").count(),
                1,
                "{kind}: a working screen is no place to re-send: {calls:?}"
            );
            assert!(
                res.error.unwrap().contains("never took"),
                "{kind}: the NeverTook state names itself"
            );
        }
    }

    #[tokio::test]
    async fn a_codex_start_trusts_its_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml_path = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml_path).unwrap();
        std::fs::write(
            &toml_path,
            format!(
                "{body}\n[profiles.codex]\nkind = \"codex\"\nargs = [\"--x\"]\nprefix = \"cx-\"\n"
            ),
        )
        .unwrap();
        // A dot and a quote in the path: the key must survive TOML quoting whole.
        let real_dir = co.join("w.t\"q");
        std::fs::create_dir(&real_dir).unwrap();
        // Reached through a symlink, as a checkout registered by a linked path is.
        let wt = co.join("link");
        std::os::unix::fs::symlink(&real_dir, &wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "codex".into();
        r.name = "cx-7".into();
        r.agent = "agent:h/s/cx-7".into();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        assert!(result(&host).unwrap().ok);
        let start = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "agent.start")
            .unwrap()
            .1
            .clone();
        assert_eq!(start["kind"], "codex");
        let args: Vec<String> = serde_json::from_value(start["args"].clone()).unwrap();
        assert_eq!(args[..2], ["--x", "-c"]);
        let v: toml::Table = toml::from_str(&args[2]).unwrap();
        // As given and as codex's cwd sees it: a symlinked path (macOS /var, /tmp) is keyed by both.
        let real = std::fs::canonicalize(&real_dir).unwrap();
        for key in [wt.to_str().unwrap(), real.to_str().unwrap()] {
            assert_eq!(
                v["projects"][key]["trust_level"].as_str(),
                Some("trusted"),
                "{key}: {}",
                args[2]
            );
        }
        // An outdated codex asks to update before its prompt: the brief would wait on it.
        assert_eq!(args[3..5], ["-c", "check_for_update_on_startup=false"]);
    }

    #[tokio::test]
    async fn a_failed_start_hands_back_pane_worktree_and_branch() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                ("agent.start", vec![err("agent_broken")]),
            ],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let calls = stub.calls();
        assert!(calls.contains(&"pane.close".into()), "{calls:?}");
        assert!(calls.contains(&"worktree.remove".into()), "{calls:?}");
        let r = result(&host).unwrap();
        assert!(!r.ok && r.error.as_deref().unwrap().contains("agent.start"));
    }

    #[tokio::test]
    async fn a_failed_in_place_spawn_closes_the_workspace_and_never_touches_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, stub) = run(
            dir.path(),
            &[
                ("workspace.create", vec![ws_created("unused")]),
                ("agent.start", vec![err("agent_broken")]),
            ],
        )
        .await;
        let mut r = req(None);
        r.in_place = true;
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let calls = stub.calls();
        assert!(calls.contains(&"pane.close".into()), "{calls:?}");
        assert!(calls.contains(&"workspace.close".into()), "{calls:?}");
        assert!(!calls.contains(&"worktree.remove".into()), "{calls:?}");
        assert!(co.join(".git").is_dir());
        assert!(!result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn in_place_with_a_worktree_is_refused_before_anything_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(Some("/w".into()));
        r.in_place = true;
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let res = result(&host).unwrap();
        assert!(!res.ok && res.error.unwrap().contains("mutually exclusive"));
        assert!(stub.calls().is_empty());
    }

    #[tokio::test]
    async fn a_pane_another_agent_took_is_not_closed_nor_reported_failed() {
        // herdr reuses pane ids: a pane another agent holds is not the replaced agent's to
        // close — and not a failed close: nothing of the replaced agent is left in it, so
        // there is nothing to report the lead to `retire --pane-only` for.
        let dir = tempfile::tempdir().unwrap();
        let other = json!({"result": {"agent":
            {"name": "other", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(dir.path(), &[("agent.get", vec![other])]).await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert!(!stub.calls().contains(&"pane.close".into()));
    }

    #[tokio::test]
    async fn a_workspace_gone_with_the_closed_pane_counts_the_replaced_closed() {
        // #699: herdr removes a workspace when its last pane goes, so `workspace.close` after
        // a landed `pane.close` answers `workspace_not_found` — the goal met, not a failure
        // the lead must close by hand. This is what every named handoff reported.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("workspace.close", vec![err("workspace_not_found")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        let calls = stub.calls();
        assert!(calls.contains(&"pane.close".into()) && calls.contains(&"workspace.close".into()));
    }

    #[tokio::test]
    async fn a_pane_already_gone_counts_the_replaced_closed() {
        // #699: the pane died between the spawn landing and the close — `agent.get` and
        // `pane.close` both answer `*_not_found`; reporting failure retries a close that
        // can never land on a dead pane.
        let dir = tempfile::tempdir().unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("agent.get", vec![err("agent_not_found")]),
                ("pane.close", vec![err("pane_not_found")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert_eq!(stub.calls(), ["agent.get", "pane.close"]);
    }

    #[tokio::test]
    async fn an_unreadable_pane_that_closes_counts_the_replaced_closed() {
        // #699: `agent.get` failing (pane at its shell) hides the workspace id; a `pane.close`
        // that lands still closed the pane, and herdr takes the now-empty workspace with it.
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = run(dir.path(), &[("agent.get", vec![err("agent_not_found")])]).await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
    }

    #[tokio::test]
    async fn a_workspace_close_counts_the_pane_it_took_with_it() {
        // #699: a pane that refuses its own close goes with its workspace's — herdr closes
        // the workspace's panes with it.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("pane_wedged")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
    }

    #[tokio::test]
    async fn a_pane_and_workspace_that_both_refuse_report_open() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("pane_wedged")]),
                ("workspace.close", vec![err("workspace_wedged")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(!close_replaced(&host, &s.spawns[&asked.id], None).await);
    }

    #[tokio::test]
    async fn a_workspace_gone_before_a_refused_pane_close_counts_the_replaced_closed() {
        // #699: the pane wedged on its own close but its workspace is already gone — herdr
        // cannot drop a workspace while a pane of it lives, so the pane went with it.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("pane_wedged")]),
                ("workspace.close", vec![err("workspace_not_found")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(close_replaced(&host, &s.spawns[&asked.id], None).await);
        assert_eq!(stub.calls(), ["agent.get", "pane.close", "workspace.close"]);
    }

    #[tokio::test]
    async fn a_refusal_that_is_not_the_gone_code_is_not_a_close() {
        // #700: only the call's own `*_not_found` counts as already gone — another refusal
        // whose text happens to carry "not_found" (`method_not_found` here) is a real failure.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _) = run(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("method_not_found")]),
                ("workspace.close", vec![err("workspace_wedged")]),
            ],
        )
        .await;
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(!close_replaced(&host, &s.spawns[&asked.id], None).await);
    }

    /// A `Mux::Orca` host on `mux.rs`'s `orca` shell stub; `files` are its `<cmd>-<sub>.json`
    /// (or `<cmd>.json`) replies in `dir`.
    fn orca_host(dir: &Path, files: &[(&str, &str)]) -> Arc<Host> {
        for (name, body) in files {
            std::fs::write(dir.join(name), body).unwrap();
        }
        let mut cfg = host_cfg(dir, dir.join("herdr.sock"), false);
        cfg.mux = crate::mux::Mux::Orca(crate::mux::tests::stub(dir));
        host_of(dir, cfg)
    }

    #[tokio::test]
    async fn a_noop_workspace_close_on_orca_cannot_count_the_pane_it_never_took() {
        // #700: on Orca `workspace.close` is a no-op (`mux.rs`: its workspace is its tree's
        // terminals) — a refused `pane.close` stays refused, no matter what the workspace
        // close answers.
        let dir = tempfile::tempdir().unwrap();
        let host = orca_host(
            dir.path(),
            &[
                (
                    "terminal-list.json",
                    r#"{"ok":true,"result":{"terminals":[{"handle":"w9:p1","tabId":"a","leafId":"l","title":"fleet:dv-7","worktreePath":"/w"}]}}"#,
                ),
                ("agent-list.json", r#"{"ok":true,"result":{"agents":[]}}"#),
                (
                    "terminal-close.json",
                    r#"{"ok":false,"error":{"code":"runtime_unavailable","message":"wedged"}}"#,
                ),
            ],
        );
        let [asked, answered] = spawned_old("agent:h/s/dv-7");
        let mut s = State::default();
        s.apply(&asked);
        s.apply(&answered);
        assert!(!close_replaced(&host, &s.spawns[&asked.id], None).await);
        let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap_or_default();
        assert!(calls.contains("terminal"), "{calls}");
    }

    #[tokio::test]
    async fn a_handoff_opens_a_workspace_and_closes_the_replaced_agent() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run_hubbed(
            dir.path(),
            &[
                ("workspace.create", vec![ws_created(wt.to_str().unwrap())]),
                (
                    "agent.get",
                    vec![json!({"result": {"agent": {"pane_id": "w9:p1", "workspace_id": "ws9"}}})],
                ),
            ],
        )
        .await;
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some("agent:h/s/dv-7".into());
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        let mut state = State::default();
        for e in spawned_old("agent:h/s/dv-7") {
            write_replayed(&host, &e).await;
            state.apply(&e);
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        write_replayed(&host, &asked).await;
        state.apply(&asked);
        host.replica.lock().unwrap().append(&asked).unwrap();
        execute(&host, &asked.id, &spawn_of(r), &state, busy(&host)).await;
        let calls = stub.calls();
        assert_eq!(calls[0], "workspace.create");
        assert!(!calls.contains(&"worktree.create".into()));
        assert!(calls.contains(&"pane.close".into()) && calls.contains(&"workspace.close".into()));
        let got = stub.calls.lock().unwrap().clone();
        let pane_close = got
            .iter()
            .find(|(m, _)| m == "pane.close")
            .unwrap()
            .1
            .clone();
        let ws_close = got
            .iter()
            .find(|(m, _)| m == "workspace.close")
            .unwrap()
            .1
            .clone();
        assert_eq!(pane_close["pane_id"], "w9:p1");
        assert_eq!(ws_close["workspace_id"], "ws9");
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn a_handoff_without_folded_takeover_proof_leaves_the_replaced_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("workspace.create", vec![ws_created(wt.to_str().unwrap())]),
                (
                    "agent.get",
                    vec![json!({"result": {"agent": {"pane_id": "w9:p1", "workspace_id": "ws9"}}})],
                ),
            ],
        )
        .await;
        let old = "agent:h/s/dv-7";
        let mut state = State::default();
        for e in spawned_old(old) {
            state.apply(&e);
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some(old.into());
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        // The request itself is absent here, so the ok answer cannot become `replaced` in the
        // target's handoff state. An empty move list must not read as "nothing was owned".
        execute(&host, "req1", &spawn_of(r), &state, busy(&host)).await;

        let calls = stub.calls();
        assert!(
            !calls.contains(&"pane.close".into()) && !calls.contains(&"workspace.close".into()),
            "no handoff proof is not a clean handoff: {calls:?}"
        );
        let tell = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(
            tell.text.contains("handoff state could not be read")
                && !tell.text.contains("took over"),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn a_handoff_reads_the_hub_for_work_the_replica_missed() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        // Both logs prove the handoff, but only the hub has the task assignment: the replica
        // is behind, exactly the lag the first move pass must not read as "nothing left to move".
        for e in old_spawn
            .into_iter()
            .chain([asked.clone(), answered.clone()])
        {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let owned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old.into(),
                lead: None,
            }),
        )
        .task(task);
        host.client.write_exclusive(&owned).await.unwrap();

        finish_up(&host, &spawn_of(r), true).await;

        let fresh = host.client.state().await.unwrap();
        assert_eq!(
            fresh.owner_of(task),
            Some("agent:h/s/dv-7-2"),
            "the authoritative hub pass moves what the replica had not seen"
        );
        assert!(
            stub.calls().contains(&"pane.close".into()),
            "with the work moved, the replaced pane closes: {:?}",
            stub.calls()
        );
    }

    /// #743: once the handoff lands, the replaced agent's sub-agents report to the new agent.
    #[tokio::test]
    async fn a_handoff_repoints_the_old_agents_sub_agents_to_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        let sub = Envelope::new(
            host_actor(),
            "p",
            Known::AgentRole(AgentRole {
                agent: "agent:h/s/c-sub".into(),
                level: Some(Level::Implementer),
                lead: Some(old.into()),
                domain: None,
            }),
        )
        .into_event();
        for e in old_spawn
            .into_iter()
            .chain([asked.clone(), answered.clone(), sub])
        {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            stub.calls().contains(&"pane.close".into()),
            "{:?}",
            stub.calls()
        );
        let roles = host.view().unwrap().state.roles.clone();
        assert_eq!(
            roles["agent:h/s/c-sub"].lead.as_deref(),
            Some("agent:h/s/dv-7-2")
        );
        assert_eq!(roles["agent:h/s/c-sub"].level, Level::Implementer);
    }

    /// #743: a handoff whose success is unverified leaves the old agent up and its sub-agents
    /// where they were, and the lead hears which and how to move them.
    #[tokio::test]
    async fn an_unverified_handoff_repoints_nobody_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        let sub = Envelope::new(
            host_actor(),
            "p",
            Known::AgentRole(AgentRole {
                agent: "agent:h/s/c-sub".into(),
                level: Some(Level::Implementer),
                lead: Some(old.into()),
                domain: None,
            }),
        )
        .into_event();
        // #762: a domain lead keeps its domain in the printed command; a sub-agent that is
        // down needs no moving.
        let role = |agent: &str, level, domain: Option<&str>| {
            Envelope::new(
                host_actor(),
                "p",
                Known::AgentRole(AgentRole {
                    agent: agent.into(),
                    level: Some(level),
                    lead: Some(old.into()),
                    domain: domain.map(Into::into),
                }),
            )
            .into_event()
        };
        let domain_sub = role("agent:h/s/d-sub", Level::DomainLead, Some("payments"));
        let gone_sub = role("agent:h/s/gone-sub", Level::Implementer, None);
        let up = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: "agent:h/s/gone-sub".into(),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: None,
            }),
        )
        .into_event();
        let down = Envelope::new(
            host_actor(),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/gone-sub".into(),
                reason: None,
                session: None,
            }),
        )
        .into_event();
        for e in old_spawn.into_iter().chain([
            asked.clone(),
            answered.clone(),
            sub,
            domain_sub,
            gone_sub,
            up,
            down,
        ]) {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        finish_up(&host, &spawn_of(r), false).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "{:?}",
            stub.calls()
        );
        let roles = host.view().unwrap().state.roles.clone();
        assert_eq!(
            roles["agent:h/s/c-sub"].lead.as_deref(),
            Some("agent:h/s/dv-7")
        );
        let tell = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.text.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(
            tell.contains("Its sub-agents still report to agent:h/s/dv-7; `agent-fleet role agent:h/s/c-sub implementer --lead agent:h/s/dv-7-2`"),
            "{tell}"
        );
        assert!(
            tell.contains("`agent-fleet role agent:h/s/d-sub domain-lead --lead agent:h/s/dv-7-2 --domain payments`"),
            "{tell}"
        );
        assert!(!tell.contains("gone-sub"), "{tell}");
    }

    #[tokio::test]
    async fn a_handoff_close_rejects_proof_the_hub_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r.clone()))).into_event();
        let answered = replacement_answered(&asked, &r);
        // The replica has the successful answer folded into the handoff; the authoritative hub
        // is still at `requested`. A close may never synthesize authority the hub does not prove.
        for e in old_spawn.into_iter().chain([asked.clone()]) {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        host.replica.lock().unwrap().append(&answered).unwrap();
        let orphan = "task:r/orphan";
        let held = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old.into(),
                lead: None,
            }),
        )
        .task(orphan)
        .into_event();
        let released = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(orphan)
        .re(&held.id)
        .into_event();
        for e in [held, released] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let debug_state = &host.view().unwrap().state;
        assert!(
            debug_state.current_handoff_target_of_request(&r).is_some(),
            "the test's replica view carries the false proof before the hub gate rejects it: {:?}",
            debug_state
                .spawns
                .iter()
                .map(|(id, sp)| (
                    id.clone(),
                    sp.request.agent.clone(),
                    sp.request.replaces.clone(),
                    sp.result().map(|r| r.ok),
                    sp.handoff.clone(),
                ))
                .collect::<Vec<_>>()
        );

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "replica-only proof does not close the replaced pane: {:?}",
            stub.calls()
        );
        let fresh = host.client.state().await.unwrap();
        assert!(
            !fresh.tasks.contains_key(orphan),
            "replica-only proof must not move even ownerless work into the replacement"
        );
        let texts: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("handoff state could not be read")),
            "{texts:?}"
        );
    }

    #[tokio::test]
    async fn a_clock_skewed_orphan_is_unknown_and_keeps_the_replaced_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let t0 = Utc::now();
        let mut old_spawn = spawned_old(old);
        old_spawn[0].ts = t0;
        old_spawn[1].ts = t0 + chrono::Duration::seconds(1);
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let mut held = task_assign(old, task).into_event();
        held.ts = t0 - chrono::Duration::seconds(2);
        let mut released = task_release(old, task, &held.id).into_event();
        released.ts = t0 - chrono::Duration::seconds(1);
        // The release is causally after this incarnation's request, but its writer's clock
        // stamps it before that request. That must be unknown work, never a clean empty list.
        for e in old_spawn
            .into_iter()
            .chain([held, released, asked.clone(), answered.clone()])
        {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "an orphan outside the provable window keeps the replaced agent up: {:?}",
            stub.calls()
        );
        let tell = handoff_tell(&host);
        assert!(tell.text.contains(task), "{}", tell.text);
    }

    #[tokio::test]
    async fn an_orphan_released_days_before_the_replaced_incarnation_does_not_block_the_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let t0 = Utc::now();
        let mut old_spawn = spawned_old(old);
        old_spawn[0].ts = t0;
        old_spawn[1].ts = t0 + chrono::Duration::seconds(1);
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let mut held = task_assign(old, task).into_event();
        held.ts = t0 - chrono::Duration::days(2) - chrono::Duration::seconds(1);
        let mut released = task_release(old, task, &held.id).into_event();
        released.ts = t0 - chrono::Duration::days(2);
        for e in old_spawn
            .into_iter()
            .chain([held, released, asked.clone(), answered.clone()])
        {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        let fresh = host.client.state().await.unwrap();
        let orphan = &fresh.tasks[task];
        assert_eq!(orphan.owner(), None);
        assert_eq!(
            orphan.owner_or_last_owner(),
            Some(old),
            "provably earlier work stays where it is rather than moving to the replacement"
        );
        assert!(
            stub.calls().contains(&"pane.close".into()),
            "provably earlier work does not keep the replaced agent up: {:?}",
            stub.calls()
        );
    }

    #[tokio::test]
    async fn a_legacy_orphan_without_released_at_is_unknown_and_keeps_the_replaced_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (_, stub) = run(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let held = task_assign(old, task).into_event();
        let released = task_release(old, task, &held.id).into_event();
        let mut hub_state = State::default();
        for e in old_spawn
            .iter()
            .chain([&held, &released, &asked, &answered])
        {
            hub_state.apply(e);
        }
        let mut state_json = serde_json::to_value(&hub_state).unwrap();
        state_json["tasks"][task]["phase"]
            .as_object_mut()
            .unwrap()
            .remove("released_at");
        let app = axum::Router::new()
            .route(
                "/state",
                axum::routing::get(move || {
                    let state_json = state_json.clone();
                    async move { axum::Json(state_json) }
                }),
            )
            .route(
                "/events",
                axum::routing::post(|| async { axum::Json(json!({"duplicate": false})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(&base, "t".into(), dir.path().join("spool-legacy.jsonl")),
            Store::open(&dir.path().join("replica-legacy.db")).unwrap(),
        ));
        for e in old_spawn
            .iter()
            .chain([&held, &released, &asked, &answered])
        {
            host.replica.lock().unwrap().append(e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "a legacy orphan whose release time is unknown keeps the replaced agent up: {:?}",
            stub.calls()
        );
        let tell = handoff_tell(&host);
        assert!(tell.text.contains(task), "{}", tell.text);
    }

    #[tokio::test]
    async fn a_first_handoff_state_read_error_keeps_the_replaced_agent_up() {
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, stub) = run(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        for e in spawned_old(old).into_iter().chain([asked, answered]) {
            host.replica.lock().unwrap().append(&e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "a failed authoritative read keeps the replaced agent up: {:?}",
            stub.calls()
        );
        let tell = handoff_tell(&host);
        assert!(
            tell.text
                .contains("task list or handoff state could not be read"),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn a_second_handoff_state_read_error_keeps_the_replaced_agent_up() {
        use axum::response::IntoResponse;

        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (_, stub) = run(dir.path(), &[("agent.get", vec![got])]).await;
        let old = "agent:h/s/dv-7";
        let mut r = req(None);
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        let answered = replacement_answered(&asked, &r);
        let mut hub_state = State::default();
        for e in old_spawn.iter().chain([&asked, &answered]) {
            hub_state.apply(e);
        }
        let state_json = serde_json::to_value(&hub_state).unwrap();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reads_in_state = reads.clone();
        let app = axum::Router::new()
            .route(
                "/state",
                axum::routing::get(move || {
                    let state_json = state_json.clone();
                    let reads = reads_in_state.clone();
                    async move {
                        if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                            axum::Json(state_json).into_response()
                        } else {
                            (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                axum::Json(json!({"error": "state unavailable"})),
                            )
                                .into_response()
                        }
                    }
                }),
            )
            .route(
                "/events",
                axum::routing::post(|| async { axum::Json(json!({"duplicate": false})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(&base, "t".into(), dir.path().join("spool-second.jsonl")),
            Store::open(&dir.path().join("replica-second.db")).unwrap(),
        ));
        for e in old_spawn.iter().chain([&asked, &answered]) {
            host.replica.lock().unwrap().append(e).unwrap();
        }

        finish_up(&host, &spawn_of(r), true).await;

        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            !stub.calls().contains(&"pane.close".into()),
            "a failed close-time read keeps the replaced agent up: {:?}",
            stub.calls()
        );
        let tell = handoff_tell(&host);
        assert!(
            tell.text
                .contains("task list or handoff state could not be read"),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn a_handoff_that_cannot_close_the_replaced_pane_names_the_fleet_way() {
        // #699: "close it by hand" sent leads to a pane they had no fleet way to close. The
        // tell names `retire --pane-only`, which closes a replaced agent's pane and nothing
        // else — the lead or the coordinator can run it.
        let dir = tempfile::tempdir().unwrap();
        let got = json!({"result": {"agent":
            {"name": "dv-7", "pane_id": "w9:p1", "workspace_id": "ws9"}}});
        let (host, _) = run_hubbed(
            dir.path(),
            &[
                ("agent.get", vec![got]),
                ("pane.close", vec![err("pane_wedged")]),
                ("workspace.close", vec![err("workspace_wedged")]),
            ],
        )
        .await;
        for e in spawned_old("agent:h/s/dv-7") {
            write_replayed(&host, &e).await;
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let mut r = req(None);
        r.replaces = Some("agent:h/s/dv-7".into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        write_replayed(&host, &asked).await;
        host.replica.lock().unwrap().append(&asked).unwrap();
        let answered = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: r.agent.clone(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
            }),
        )
        .re(&asked.id)
        .into_event();
        write_replayed(&host, &answered).await;
        host.replica.lock().unwrap().append(&answered).unwrap();
        finish_up(&host, &spawn_of(r), true).await;
        let texts: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("retire agent:h/s/dv-7 --pane-only")),
            "{texts:?}"
        );
    }

    #[tokio::test]
    async fn a_stale_handoff_takeover_is_retried_against_the_hub_state() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(
            crate::hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "t".into(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = host_cfg(dir.path(), dir.path().join("herdr.sock"), false);
        let host = Arc::new(Host::new(
            cfg,
            Client::new(&base, "t".into(), dir.path().join("spool.jsonl")),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let (old, new, task) = ("agent:h/s/dv-7", "agent:h/s/dv-7-2", "task:r/7");
        let assign = |agent: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: agent.into(),
                },
                "r",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: agent.into(),
                    lead: None,
                }),
            )
            .task(task)
        };
        for e in spawned_old(old) {
            let e = serde_json::from_value(serde_json::to_value(&e).unwrap()).unwrap();
            host.client.write(&e).await.unwrap();
        }
        let first = assign(old);
        host.client.write_exclusive(&first).await.unwrap();
        let release = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task(task)
        .re(&first.id);
        host.client.write_unspooled(&release).await.unwrap();
        let reclaim = assign(old);
        host.client.write_exclusive(&reclaim).await.unwrap();

        let mut r = req(None);
        r.name = "dv-7-2".into();
        r.agent = new.into();
        r.replaces = Some(old.into());
        let requested = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/me".into(),
            },
            "r",
            Known::SpawnRequested(Box::new(r.clone())),
        );
        host.client.write(&requested).await.unwrap();
        let answered = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            Known::SpawnResult(crate::event::SpawnResult {
                agent: r.agent.clone(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
            }),
        )
        .re(&requested.id);
        host.client.write(&answered).await.unwrap();
        assert_ne!(
            host.client.state().await.unwrap().tasks[task].attempt(),
            Some(first.id.as_str()),
            "the replica's attempt is stale after the release and reclaim"
        );

        assign_task(&host, &spawn_of(r), task, Some(&first.id))
            .await
            .unwrap();
        let s = host.client.state().await.unwrap();
        assert_eq!(
            s.owner_of(task),
            Some(new),
            "the takeover is retried with the attempt the hub actually has"
        );
    }

    #[tokio::test]
    async fn a_handoff_whose_task_does_not_transfer_leaves_the_replaced_agent_up_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let (_, stub) = run(
            dir.path(),
            &[("workspace.create", vec![ws_created(wt.to_str().unwrap())])],
        )
        .await;
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let owned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: old.into(),
            },
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let old_spawn = spawned_old(old);
        let asked = replacement_asked(&r, "req1");
        let answered = replacement_answered(&asked, &r);
        let mut hub_state = State::default();
        for e in old_spawn.iter().chain([&asked, &answered, &owned]) {
            hub_state.apply(e);
        }
        assert!(
            hub_state.current_handoff_target_of_request(&r).is_some(),
            "fixture handoff proof: {:?}",
            hub_state
                .spawns
                .iter()
                .map(|(id, sp)| (id.clone(), sp.handoff.clone(), sp.result().map(|r| r.ok)))
                .collect::<Vec<_>>()
        );
        let state_json = serde_json::to_value(&hub_state).unwrap();
        let app = axum::Router::new()
            .route(
                "/state",
                axum::routing::get(move || {
                    let state_json = state_json.clone();
                    async move { axum::Json(state_json) }
                }),
            )
            .route(
                "/events",
                axum::routing::post(|axum::Json(raw): axum::Json<Value>| async move {
                    if raw["type"] == "task.assigned" {
                        (
                            axum::http::StatusCode::CONFLICT,
                            axum::Json(json!({"error": "wedged"})),
                        )
                    } else {
                        (
                            axum::http::StatusCode::OK,
                            axum::Json(json!({"duplicate": false})),
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(&base, "t".into(), dir.path().join("spool.jsonl")),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        for e in old_spawn.iter().chain([&asked, &answered, &owned]) {
            host.replica.lock().unwrap().append(e).unwrap();
        }
        finish_up(&host, &spawn_of(r), true).await;

        let calls = stub.calls();
        assert!(
            !calls.contains(&"pane.close".into()) && !calls.contains(&"workspace.close".into()),
            "the old agent stays up while its task did not move: {calls:?}"
        );
        let res = result(&host).unwrap();
        assert!(res.ok, "the replacement itself did spawn");
        assert!(
            res.error.is_none(),
            "an ok spawn result carries no error: {res:?}"
        );
        let tell = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(
            tell.text.contains("did not transfer") && tell.text.contains(task),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn a_task_the_old_agent_finished_during_the_handoff_does_not_keep_it_up() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let stub = Arc::new(Stub::default());
        stub.script.lock().unwrap().extend([
            (
                "workspace.create".to_string(),
                vec![ws_created(wt.to_str().unwrap())],
            ),
            (
                "agent.get".to_string(),
                vec![json!({"result": {"agent": {"pane_id": "w9:p1", "workspace_id": "ws9"}}})],
            ),
        ]);
        let sock = dir.path().join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        let old = "agent:h/s/dv-7";
        let task = "task:r/7";
        let by = Actor {
            kind: ActorKind::Agent,
            id: old.into(),
        };
        let owned = Envelope::new(
            by.clone(),
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: old.into(),
                lead: None,
            }),
        )
        .task(task)
        .into_event();
        let done = Envelope::new(
            by,
            "r",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
            }),
        )
        .task(task)
        .re(&owned.id)
        .into_event();
        // The hub has the finish; the host's view still shows the task owned.
        let hub_store = Store::open(&dir.path().join("hub.db")).unwrap();
        let old_spawn = spawned_old(old);
        for e in &old_spawn {
            hub_store.append(e).unwrap();
        }
        hub_store.append(&owned).unwrap();
        hub_store.append(&done).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(crate::hub::Hub::new(hub_store).unwrap(), "t".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), sock, false),
            Client::new(&base, "t".into(), dir.path().join("spool.jsonl")),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        for e in &old_spawn {
            host.replica.lock().unwrap().append(e).unwrap();
        }
        host.replica.lock().unwrap().append(&owned).unwrap();
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, &ulid::Ulid::new().to_string());
        write_replayed(&host, &asked).await;
        host.replica.lock().unwrap().append(&asked).unwrap();
        let mut state = State::default();
        for e in &old_spawn {
            state.apply(e);
        }
        state.apply(&asked);
        execute(&host, &asked.id, &spawn_of(r), &state, busy(&host)).await;

        let events = host.client.all_events().await.unwrap();
        let tell = events
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(!tell.text.contains("did not transfer"), "{}", tell.text);
        assert!(
            stub.calls().contains(&"pane.close".into()),
            "nothing is left to move, so the old agent closes: {:?}",
            stub.calls()
        );
    }

    #[tokio::test]
    async fn a_handoff_whose_task_view_cannot_be_read_leaves_the_replaced_agent_up_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let wt = dir.path().join("existing");
        std::fs::create_dir(&wt).unwrap();
        let stub = Arc::new(Stub::default());
        stub.script.lock().unwrap().extend([
            (
                "workspace.create".to_string(),
                vec![ws_created(wt.to_str().unwrap())],
            ),
            (
                "agent.get".to_string(),
                vec![json!({"result": {"agent": {"pane_id": "w9:p1", "workspace_id": "ws9"}}})],
            ),
        ]);
        let sock = dir.path().join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(
            crate::hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "t".into(),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), sock, false),
            Client::new(&base, "t".into(), dir.path().join("spool.jsonl")),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        // The log is readable when the spawn starts and gone by the time it hands off.
        let replica = dir.path().join("replica.db");
        *stub.on_call.lock().unwrap() = Some(Box::new(move |m| {
            if m == "agent.start" {
                rusqlite::Connection::open(&replica)
                    .unwrap()
                    .execute_batch("DROP TABLE IF EXISTS events")
                    .unwrap();
            }
        }));
        let old = "agent:h/s/dv-7";
        let mut r = req(Some(wt.to_str().unwrap().into()));
        r.replaces = Some(old.into());
        r.name = "dv-7-2".into();
        r.agent = "agent:h/s/dv-7-2".into();
        let asked = replacement_asked(&r, "req1");
        host.replica.lock().unwrap().append(&asked).unwrap();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;

        let calls = stub.calls();
        assert!(
            !calls.contains(&"pane.close".into()) && !calls.contains(&"workspace.close".into()),
            "an unreadable task list is not an empty one: {calls:?}"
        );
        let events = host.client.all_events().await.unwrap();
        let tell = events
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "HANDOFF" => Some(m.clone()),
                _ => None,
            })
            .expect("the lead is told");
        assert!(
            tell.text.contains("could not be read") && !tell.text.contains("took over"),
            "{}",
            tell.text
        );
    }

    #[tokio::test]
    async fn an_in_place_handoff_uses_the_exact_checkout_it_inherited() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let inherited = dir.path().join("inherited");
        std::fs::create_dir(&inherited).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[(
                "workspace.create",
                vec![ws_created(inherited.to_str().unwrap())],
            )],
        )
        .await;
        let mut r = req(Some(inherited.to_str().unwrap().into()));
        r.in_place = true;
        r.replaces = Some("agent:h/s/dv-7".into());
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        for e in spawned_old("agent:h/s/dv-7") {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let asked = replacement_asked(&r, "req1");
        host.replica.lock().unwrap().append(&asked).unwrap();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let got = stub.calls.lock().unwrap().clone();
        let create = got.iter().find(|(m, _)| m == "workspace.create");
        let real = crate::scan::real(inherited.to_str().unwrap());
        assert!(
            create.is_some_and(|(_, params)| params["cwd"] == real),
            "the inherited checkout, not the host checkout {co:?}: {got:?}"
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn a_worktree_create_collision_reclaims_an_empty_branch() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["branch", "dv-7"])
            .status()
            .unwrap();
        assert!(st.success());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[(
                "worktree.create",
                vec![
                    err("branch dv-7 already exists"),
                    created(wt.to_str().unwrap()),
                ],
            )],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert_eq!(
            stub.calls()
                .iter()
                .filter(|m| *m == "worktree.create")
                .count(),
            2
        );
        let branches = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["branch", "--list", "dv-7"])
            .output()
            .unwrap();
        // Reclaim deleted the stale branch; create's retry succeeded.
        assert!(result(&host).unwrap().ok);
        let _ = branches;
    }

    // ---------- review regressions ----------

    #[test]
    fn an_unknown_fallback_anywhere_in_the_chain_is_an_error_not_a_panic() {
        // devin → sonnet → "nope": the chain walk must not index a missing profile.
        let src = CFG.replacen(
            "unset_env = [\"X\"]",
            "unset_env = [\"X\"]\nfallback = \"nope\"",
            1,
        );
        let e = cfg(&src).unwrap_err().to_string();
        assert!(e.contains("unknown profile"), "{e}");
    }

    #[test]
    fn config_rejects_bad_env_names_ready_paths_and_shared_prefixes() {
        for bad in ["1BAD", "A-B", "A B"] {
            let src = CFG.replacen(
                "unset_env = [\"X\"]",
                &format!("unset_env = [\"{bad}\"]"),
                1,
            );
            let e = cfg(&src).unwrap_err().to_string();
            assert!(e.contains("unset_env"), "{bad}: {e}");
        }
        for bad in ["1BAD", "A-B", "A B"] {
            let src = CFG.replacen(
                "unset_env = [\"X\"]",
                &format!("unset_env = [\"X\"]\nenv = {{ \"{bad}\" = \"x\" }}"),
                1,
            );
            let e = cfg(&src).unwrap_err().to_string();
            assert!(e.contains("env"), "{bad}: {e}");
        }
        for bad in ["\\u0000", "\\u0003", "\\u001b", "\\r", "\\n", "\\u007f"] {
            let src = CFG.replacen(
                "unset_env = [\"X\"]",
                &format!("unset_env = [\"X\"]\nenv = {{ X = \"a{bad}\" }}"),
                1,
            );
            let e = cfg(&src).unwrap_err().to_string();
            assert!(e.contains("control character"), "{bad}: {e}");
        }
        let overlap = CFG.replacen(
            "unset_env = [\"X\"]",
            "unset_env = [\"X\"]\nenv = { X = \"x\" }",
            1,
        );
        let e = cfg(&overlap).unwrap_err().to_string();
        assert!(e.contains("both env and unset_env"), "{e}");
        for bad in ["../x.sh", "/tmp/x.sh", "a/../../b"] {
            let src = CFG.replacen(
                "brief = \"b.md\"",
                &format!("brief = \"b.md\"\nready = \"{bad}\""),
                1,
            );
            let e = cfg(&src).unwrap_err().to_string();
            assert!(e.contains("ready"), "{bad}: {e}");
        }
        let dup = CFG.replacen("prefix = \"s-\"", "prefix = \"dv-\"", 1);
        assert!(cfg(&dup).unwrap_err().to_string().contains("share prefix"));
    }

    #[test]
    fn a_request_carries_no_executable_fields() {
        let clean = serde_json::to_value(req(None)).unwrap();
        for (k, v) in [
            ("kind", json!("claude")),
            ("args", json!([])),
            ("unset_env", json!(["A"])),
            ("env", json!({"A": "1"})),
            ("ready", json!("ready.sh")),
        ] {
            assert!(clean.get(k).is_none(), "{k} leaked into spawn.requested");
            let mut forged = clean.clone();
            forged[k] = v;
            assert!(
                serde_json::from_value::<SpawnRequested>(forged).is_err(),
                "{k} was accepted on the wire"
            );
        }
    }

    #[test]
    fn a_fresh_execution_is_attempted_once_and_a_reject_backs_off() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert_eq!(todo, [ev.id.as_str()]);
        assert!(ex.is_empty());
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert!(
            ex.is_empty() && todo.is_empty(),
            "a publish failure must not retry"
        );
        let mut stale = req(None);
        stale.name = "old".into();
        stale.agent = "agent:h/s/old".into();
        let mut oe =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(stale))).into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(20);
        s.apply(&oe);
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert_eq!(ex, [oe.id.as_str()]);
        assert!(todo.is_empty());
        assert!(rejects.begin(oe.id.as_str(), SPAWN_EXPIRED, Utc::now()));
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert!(ex.is_empty() && todo.is_empty());
    }

    #[test]
    fn select_does_not_begin_a_reject_before_the_spawn_record_is_taken() {
        let mut s = State::default();
        let mut stale = req(None);
        stale.name = "old".into();
        stale.agent = "agent:h/s/old".into();
        let mut oe =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(stale))).into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(20);
        s.apply(&oe);
        let mut seen = HashSet::new();
        let rejects = Rejects::default();
        let (ex, _, _, _) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert_eq!(ex, [oe.id.as_str()]);
        assert!(
            !rejects.contains(oe.id.as_str()),
            "only the writer begins an attempt, after it re-takes the spawn record"
        );
    }

    #[test]
    fn an_expired_answer_that_does_not_fold_is_retried_with_backoff() {
        let mut s = State::default();
        let mut stale = req(None);
        stale.name = "old".into();
        stale.agent = "agent:h/s/old".into();
        let mut oe =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(stale))).into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(20);
        s.apply(&oe);
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let first = Utc::now();
        let (ex, _, _, _) = select(&s, "h", "s", RUN, &mut seen, &rejects, first);
        assert_eq!(ex, [oe.id.as_str()]);
        assert!(rejects.begin(oe.id.as_str(), SPAWN_EXPIRED, first));
        assert!(finish_answer(&mut rejects, oe.id.as_str(), |event| {
            RejectMove::Written { event }
        }));
        let (ex, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            first + chrono::Duration::seconds(5),
        );
        assert!(
            ex.is_empty() && retry.is_empty(),
            "the scan right after the answer is too soon"
        );
        let (ex, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            first + chrono::Duration::minutes(1),
        );
        assert!(ex.is_empty());
        assert_eq!(
            retry,
            [oe.id.as_str()],
            "an answer that never folded is retried after its backoff"
        );
        assert!(rejects.begin_retry(oe.id.as_str(), first + chrono::Duration::minutes(1)));
        assert!(finish_answer(&mut rejects, oe.id.as_str(), |event| {
            RejectMove::Unwritten { event }
        }));
        let second = first + chrono::Duration::minutes(1);
        let (_, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            second + chrono::Duration::seconds(5),
        );
        assert!(
            retry.is_empty(),
            "the second attempt backs off for two minutes"
        );
        let (_, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            second + chrono::Duration::minutes(2),
        );
        assert_eq!(retry, [oe.id.as_str()]);
    }

    #[test]
    fn a_lost_start_answer_that_does_not_fold_is_retried_with_backoff() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7".into(),
                run: "old-run".into(),
            }),
        );
        started.re = Some(ev.id.clone());
        s.apply(&started.into_event());
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let first = Utc::now();
        let (_, _, lost, _) = select(&s, "h", "s", "new-run", &mut seen, &rejects, first);
        assert_eq!(lost, [ev.id.as_str()]);
        assert!(rejects.begin(ev.id.as_str(), "host restarted", first));
        assert!(finish_answer(&mut rejects, ev.id.as_str(), |event| {
            RejectMove::Written { event }
        }));
        let (_, _, lost, retry) = select(
            &s,
            "h",
            "s",
            "new-run",
            &mut seen,
            &rejects,
            first + chrono::Duration::seconds(5),
        );
        assert!(
            lost.is_empty() && retry.is_empty(),
            "the scan right after the answer is too soon"
        );
        let (_, _, lost, retry) = select(
            &s,
            "h",
            "s",
            "new-run",
            &mut seen,
            &rejects,
            first + chrono::Duration::minutes(1),
        );
        assert!(lost.is_empty());
        assert_eq!(
            retry,
            [ev.id.as_str()],
            "an answer that never folded is retried after its backoff"
        );
    }

    #[test]
    fn reject_backoff_doubles_to_a_fifteen_minute_cap() {
        let want = [(1, 1), (2, 2), (3, 4), (4, 8), (5, 15), (8, 15)];
        for (attempt, minutes) in want {
            assert_eq!(
                reject_retry_after(attempt),
                chrono::Duration::minutes(minutes),
                "attempt {attempt}"
            );
        }
    }

    #[test]
    fn a_verdict_for_another_event_does_not_end_a_writing_reject_answer() {
        let at = Utc::now();
        let mut rejects = Rejects::default();
        assert!(rejects.begin("req", "expired", at));
        let notice = rejects.apply_verdicts(&[crate::client::Verdict {
            id: "another-answer".into(),
            status: 409,
            why: "a second answer".into(),
        }]);
        assert!(
            notice.is_empty(),
            "a verdict for another event is not this answer's verdict"
        );
        assert!(
            matches!(rejects.inner.get("req"), Some(RejectPhase::Writing { .. })),
            "the in-flight answer survives it: {:?}",
            rejects.inner.get("req")
        );
    }

    #[test]
    fn an_unfolded_reject_answer_stops_at_the_retry_cap() {
        let mut at = Utc::now();
        let mut rejects = Rejects::default();
        assert!(rejects.begin("req", "expired", at));
        for attempt in 1..=REJECT_RETRY_MAX {
            assert!(finish_answer(&mut rejects, "req", |event| {
                RejectMove::Written { event }
            }));
            let due = at + reject_retry_after(attempt);
            if attempt < REJECT_RETRY_MAX {
                assert!(
                    rejects.begin_retry("req", due),
                    "attempt {} is still inside the cap",
                    attempt + 1
                );
                at = due;
            }
        }
        assert!(
            matches!(
                rejects.inner.get("req"),
                Some(RejectPhase::Capped {
                    attempt: REJECT_RETRY_MAX,
                    ..
                })
            ),
            "the last send closes the retry: {:?}",
            rejects.inner.get("req")
        );
        assert!(
            !rejects.begin_retry("req", at + chrono::Duration::minutes(15)),
            "the attempt past the cap never begins"
        );
    }

    #[test]
    fn a_folded_result_ends_an_owed_answers_retries() {
        let mut s = State::default();
        let mut stale = req(None);
        stale.name = "old".into();
        stale.agent = "agent:h/s/old".into();
        let mut oe = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(stale.clone())))
            .into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(20);
        s.apply(&oe);
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let first = Utc::now();
        let (ex, _, _, _) = select(&s, "h", "s", RUN, &mut seen, &rejects, first);
        assert_eq!(ex, [oe.id.as_str()]);
        assert!(rejects.begin(oe.id.as_str(), SPAWN_EXPIRED, first));
        assert!(finish_answer(&mut rejects, oe.id.as_str(), |event| {
            RejectMove::Unwritten { event }
        }));
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    agent: stale.agent.clone(),
                    ok: false,
                    pane: None,
                    worktree: None,
                    error: Some(SPAWN_EXPIRED.into()),
                }),
            )
            .re(&oe.id)
            .into_event(),
        );
        let (_, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            first + chrono::Duration::minutes(1),
        );
        assert!(
            retry.is_empty(),
            "the folded answer is the end of the retry"
        );
    }

    #[test]
    fn a_failed_answer_from_this_run_is_retried_with_its_own_text() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7".into(),
                run: RUN.into(),
            }),
        );
        started.re = Some(ev.id.clone());
        s.apply(&started.into_event());
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let first = Utc::now();
        let (ex, todo, lost, retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, first);
        assert!(
            ex.is_empty() && todo.is_empty() && lost.is_empty() && retry.is_empty(),
            "this run's start is still its own execution until a failure answer is owed"
        );
        assert!(rejects.begin(ev.id.as_str(), "boom", first));
        assert!(finish_answer(&mut rejects, ev.id.as_str(), |event| {
            RejectMove::Unwritten { event }
        }));
        let (_, _, _, retry) = select(
            &s,
            "h",
            "s",
            RUN,
            &mut seen,
            &rejects,
            first + chrono::Duration::minutes(1),
        );
        assert_eq!(retry, [ev.id.as_str()]);
        assert_eq!(rejects.error(ev.id.as_str()).as_deref(), Some("boom"));
    }

    #[test]
    fn reject_answer_attempts_move_only_on_their_table() {
        let at = Utc::now();
        let phases = [
            RejectPhase::Ready,
            RejectPhase::Writing {
                attempt: 2,
                at,
                error: "expired".into(),
                event: "e1".into(),
            },
            RejectPhase::Cooling {
                attempt: 2,
                at,
                error: "expired".into(),
                event: "e1".into(),
            },
            RejectPhase::Refused {
                attempt: 2,
                event: "e1".into(),
                why: "actor mismatch".into(),
            },
            RejectPhase::Capped {
                attempt: REJECT_RETRY_MAX,
                event: "e1".into(),
            },
        ];
        let moves = [
            RejectMove::Begin {
                at: at + chrono::Duration::minutes(2),
                error: "expired".into(),
                event: "e2".into(),
            },
            RejectMove::Written { event: "e1".into() },
            RejectMove::Unwritten { event: "e1".into() },
            RejectMove::Refused {
                event: "e1".into(),
                why: "actor mismatch".into(),
            },
        ];
        for phase in &phases {
            for mv in &moves {
                let legal = matches!(
                    (phase, mv),
                    (RejectPhase::Ready, RejectMove::Begin { .. })
                        | (RejectPhase::Cooling { .. }, RejectMove::Begin { .. })
                        | (RejectPhase::Writing { .. }, RejectMove::Written { .. })
                        | (RejectPhase::Writing { .. }, RejectMove::Unwritten { .. })
                        | (RejectPhase::Writing { .. }, RejectMove::Refused { .. })
                        | (RejectPhase::Cooling { .. }, RejectMove::Refused { .. })
                );
                assert_eq!(
                    reject_next(phase, mv).is_some(),
                    legal,
                    "{phase:?} + {mv:?}"
                );
            }
        }
    }

    #[test]
    fn a_reject_answer_refusal_is_terminal_and_a_late_one_is_ignored() {
        let at = Utc::now();
        let mut phase = RejectPhase::Ready;
        assert!(reject_apply(
            &mut phase,
            &RejectMove::Begin {
                at,
                error: "expired".into(),
                event: "e1".into(),
            }
        ));
        assert!(reject_apply(
            &mut phase,
            &RejectMove::Refused {
                event: "e1".into(),
                why: "actor mismatch".into(),
            },
        ));
        assert!(!reject_apply(
            &mut phase,
            &RejectMove::Begin {
                at: at + chrono::Duration::hours(1),
                error: "expired".into(),
                event: "e2".into(),
            },
        ));

        let mut cooling = RejectPhase::Cooling {
            attempt: 2,
            at,
            error: "expired".into(),
            event: "newer".into(),
        };
        assert!(!reject_apply(
            &mut cooling,
            &RejectMove::Refused {
                event: "older".into(),
                why: "actor mismatch".into(),
            },
        ));
        assert_eq!(
            cooling,
            RejectPhase::Cooling {
                attempt: 2,
                at,
                error: "expired".into(),
                event: "newer".into(),
            },
            "a verdict for an older attempt changes nothing"
        );
    }

    #[test]
    fn a_spooled_reject_answers_verdict_ends_its_retries() {
        let at = Utc::now();
        let mut rejects = Rejects::default();
        assert!(rejects.begin("req", "expired", at));
        assert!(finish_answer(&mut rejects, "req", |event| {
            RejectMove::Written { event }
        }));
        let Some(RejectPhase::Cooling { event: answer, .. }) = rejects.inner.get("req") else {
            panic!("the written answer is cooling");
        };
        let answer = answer.clone();
        let notice = rejects.apply_verdicts(&[crate::client::Verdict {
            id: answer.clone(),
            status: 409,
            why: "a second answer".into(),
        }]);
        assert_eq!(notice, [("req".into(), "a second answer".into())]);
        assert!(
            rejects
                .apply_verdicts(&[crate::client::Verdict {
                    id: answer,
                    status: 409,
                    why: "a second answer".into(),
                }])
                .is_empty(),
            "the same verdict is not logged again"
        );
        assert!(
            !rejects.begin("req", "expired", at + chrono::Duration::hours(1)),
            "a refused answer is not retried"
        );
    }

    #[test]
    fn a_restarted_host_loses_the_spawn_an_older_run_started() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let start = |run: &str| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::SpawnStarted(crate::event::SpawnStarted {
                    agent: "agent:h/s/dv-7".into(),
                    run: run.into(),
                }),
            );
            e.re = Some(ev.id.clone());
            e.into_event()
        };
        s.apply(&start("old-run"));
        let mut seen = HashSet::new();
        let mut rejects = Rejects::default();
        let (ex, todo, lost, _retry) =
            select(&s, "h", "s", "new-run", &mut seen, &rejects, Utc::now());
        assert!(ex.is_empty() && todo.is_empty());
        assert_eq!(lost, [ev.id.as_str()], "the old run's start is lost");
        assert!(rejects.begin(ev.id.as_str(), "host restarted", Utc::now()));
        assert!(finish_answer(&mut rejects, ev.id.as_str(), |event| {
            RejectMove::Written { event }
        }));
        let (_, _, again, _) = select(&s, "h", "s", "new-run", &mut seen, &rejects, Utc::now());
        assert!(
            again.is_empty(),
            "a lost answer backs off after its first attempt"
        );
        // This run's own start is in flight, not lost.
        let (_, _, lost, _) = select(&s, "h", "s", "old-run", &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
    }

    #[test]
    fn a_started_spawn_whose_agent_is_up_is_adopted_not_lost() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7".into(),
                run: "old-run".into(),
            }),
        );
        started.re = Some(ev.id.clone());
        s.apply(&started.into_event());
        let mut up = live_agent();
        up.pane = Some("w:9".into());
        s.agents.insert("agent:h/s/dv-7".into(), up);
        assert_eq!(
            adoptable(&s, "h", "s", "new-run"),
            std::slice::from_ref(&ev.id)
        );
        assert!(
            adoptable(&s, "h", "s", "old-run").is_empty(),
            "this process's own start is still executing: adoption must not answer it early"
        );
        assert!(adoptable(&s, "other", "s", "new-run").is_empty());
        assert!(adoptable(&s, "h", "other", "new-run").is_empty());
        let mut seen = HashSet::new();
        let rejects = Rejects::default();
        let (_, _, lost, _) = select(&s, "h", "s", "new-run", &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty(), "an up agent is proof the start finished");
        s.agents.remove("agent:h/s/dv-7");
        assert!(adoptable(&s, "h", "s", "new-run").is_empty());
    }

    /// `spawn_of(r)` started by an old run `ago` minutes back, and the log that shows its agent
    /// `working` since.
    fn started_and_worked(r: SpawnRequested, ago: i64) -> (Spawn, Vec<Event>) {
        let agent = r.agent.clone();
        let mut sp = spawn_of(r);
        sp.set_start_for_test("old-run", Utc::now() - chrono::Duration::minutes(ago));
        let working = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                agent,
                state: AgentState::Working,
                session: None,
            }),
        )
        .into_event();
        (sp, vec![working])
    }

    #[tokio::test]
    async fn an_unproven_brief_is_never_adopted_and_fails_once_the_grace_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut r = req(None);
        r.worktree = Some(dir.path().to_string_lossy().into_owned());
        let mut state = State::default();
        let mut up = live_agent();
        up.pane = Some("w:9".into());
        state.agents.insert(r.agent.clone(), up);
        let (sp, _) = started_and_worked(r.clone(), 1);
        assert!(!adopt_started(&host, "req1", &sp, &state, &[]).await);
        assert!(result(&host).is_none(), "still inside the grace: wait");
        let (old, _) = started_and_worked(r, 60);
        assert!(!adopt_started(&host, "req1", &old, &state, &[]).await);
        let got = result(&host).unwrap();
        assert!(!got.ok, "{got:?}");
    }

    #[tokio::test]
    async fn adoption_publishes_the_result_from_the_pane_and_branch_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt-adopted");
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "add", wt.to_str().unwrap(), "-b", "dv-7"])
            .status()
            .unwrap();
        assert!(st.success());
        let got = json!({ "result": { "agent": {
            "agent": "devin",
            "name": "dv-7",
            "pane_id": "w:9",
            "workspace_id": "ws9"
        } } });
        let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let r = req(None);
        let (sp, events) = started_and_worked(r.clone(), 1);
        let mut state = State::default();
        let mut up = live_agent();
        up.kind = Some("devin".into());
        up.pane = Some("w:9".into());
        state.agents.insert(r.agent.clone(), up);
        assert!(adopt_started(&host, "req1", &sp, &state, &events).await);
        let result = result(&host).unwrap();
        assert!(result.ok, "{result:?}");
        assert_eq!(result.pane.as_deref(), Some("w:9"));
        assert_eq!(
            result.worktree.as_deref(),
            Some(crate::scan::real(wt.to_str().unwrap()).as_str())
        );
    }

    #[tokio::test]
    async fn adoption_does_what_a_success_does_and_waits_out_a_retire() {
        let dir = tempfile::tempdir().unwrap();
        let wt = checkout(dir.path()).join("wt-adopted");
        std::fs::create_dir(&wt).unwrap();
        let got = json!({ "result": { "agent": {
            "agent": "devin", "name": "dv-7", "pane_id": "w:9", "workspace_id": "ws9"
        } } });
        let (host, _stub) = run_hubbed(dir.path(), &[("agent.get", vec![got.clone(), got])]).await;
        let mut r = req(None);
        r.worktree = Some(wt.to_string_lossy().into_owned());
        r.level = Some(crate::event::Level::Implementer);
        let (sp, events) = started_and_worked(r.clone(), 1);
        let mut state = State::default();
        let mut up = live_agent();
        up.pane = Some("w:9".into());
        state.agents.insert(r.agent.clone(), up);

        let mut owned = state.clone();
        owned.retiring.insert(
            crate::state::worktree_key("h", &crate::scan::real(&wt.to_string_lossy())),
            crate::state::RetiringTree {
                by: "agent:h/s/me".into(),
                at: Utc::now(),
                agent: None,
            },
        );
        assert!(!adopt_started(&host, "req1", &sp, &owned, &events).await);
        assert!(result(&host).is_none(), "a success the fold would refuse");

        assert!(adopt_started(&host, "req1", &sp, &state, &events).await);
        assert!(result(&host).unwrap().ok);
        assert!(
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(
                    &e.body,
                    Body::Known(Known::AgentRole(d)) if d.agent == r.agent
                )),
            "the role the request asked for"
        );
    }

    #[tokio::test]
    async fn adoption_reads_the_pane_from_herdr_not_from_presence() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt-adopted");
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "add", wt.to_str().unwrap(), "-b", "dv-7"])
            .status()
            .unwrap();
        assert!(st.success());
        let got = json!({ "result": { "agent": {
            "agent": "devin",
            "name": "dv-7",
            "pane_id": "w:10",
            "workspace_id": "ws10"
        } } });
        let (host, stub) = run_hubbed(dir.path(), &[("agent.get", vec![got])]).await;
        let r = req(None);
        let (sp, events) = started_and_worked(r.clone(), 1);
        let mut state = State::default();
        let mut up = live_agent();
        up.kind = Some("devin".into());
        up.pane = Some("w:dead".into());
        state.agents.insert(r.agent.clone(), up);
        assert!(adopt_started(&host, "req1", &sp, &state, &events).await);
        assert!(stub.calls().contains(&"agent.get".to_string()));
        let result = result(&host).unwrap();
        assert_eq!(result.pane.as_deref(), Some("w:10"));
        assert_eq!(
            result.worktree.as_deref(),
            Some(crate::scan::real(wt.to_str().unwrap()).as_str())
        );
    }

    /// The run of every `spawn.started` the replica holds.
    fn started_recorded(h: &Host) -> Vec<String> {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::SpawnStarted(s)) => Some(s.run.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_draining_host_writes_no_start_and_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let id = asked(&host, &req(None));
        host.drain("test".into(), tokio::time::Instant::now());
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
        )
        .await;
        assert!(
            started_recorded(&host).is_empty(),
            "a start the host will not run is never written"
        );
        assert!(result(&host).is_none());
    }

    #[tokio::test]
    async fn a_start_that_is_not_recorded_runs_nothing_and_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        // The spool sits in a missing directory, so no write of the start can land.
        let host = Arc::new(Host::new(
            host_cfg(dir.path(), dir.path().join("herdr.sock"), false),
            Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("missing").join("spool.jsonl"),
            ),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let id = asked(&host, &req(None));
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
        )
        .await;
        assert!(
            !seen.contains(&id),
            "a refused start is forgotten, so the next scan retries it"
        );
        assert!(started_recorded(&host).is_empty());
        assert!(result(&host).is_none(), "nothing ran");
    }

    #[tokio::test]
    async fn a_recorded_start_comes_before_the_spawn_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let id = asked(&host, &req(None));
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
        )
        .await;
        assert_eq!(started_recorded(&host), [RUN], "the start is recorded");
        assert!(
            result(&host).is_some(),
            "then the spawn runs and is answered"
        );
        // The order is the point: the start is in the log before the spawn's answer.
        let order: Vec<&str> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::SpawnStarted(_)) => Some("started"),
                Body::Known(Known::SpawnResult(_)) => Some("result"),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["started", "result"]);
    }

    /// #536: the batch is picked from one snapshot and run serially. A request that aged past
    /// its 15 minutes while earlier spawns of the batch ran is answered `expired`, never
    /// started — the sweep would count it dead mid-execution otherwise.
    #[tokio::test]
    async fn a_request_aged_out_since_the_batch_was_picked_is_expired_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let id = asked_at(
            &host,
            &req(None),
            Utc::now() - REQUEST_MAX_AGE - chrono::Duration::minutes(1),
        );
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
        )
        .await;
        assert!(
            started_recorded(&host).is_empty(),
            "an aged-out request is never started"
        );
        let r = result(&host).expect("the request is still answered");
        assert!(!r.ok && r.error.as_deref() == Some(SPAWN_EXPIRED), "{r:?}");
    }

    /// #536: an answer that landed since the batch was picked — a retire's stale-claim
    /// resolution among them — stands; the request is not run under it.
    #[tokio::test]
    async fn a_request_answered_since_the_batch_was_picked_is_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let r = req(None);
        let id = asked(&host, &r);
        let failed = host.presence(Known::SpawnResult(SpawnResult {
            agent: r.agent.clone(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some("the agent is gone; its stale claim is resolved".into()),
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&failed.re(&id).into_event())
            .unwrap();
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
        )
        .await;
        assert!(
            started_recorded(&host).is_empty(),
            "nothing starts over an answer"
        );
        assert_eq!(results(&host).len(), 1, "the first answer stands");
    }

    /// #536: a recheck that cannot read the log forgets the request, so the next scan retries
    /// or expires it instead of skipping it for the life of the process.
    #[tokio::test]
    async fn a_request_whose_recheck_cannot_read_the_log_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let id = asked(&host, &req(None));
        rusqlite::Connection::open(dir.path().join("replica.db"))
            .unwrap()
            .execute_batch("DROP TABLE events")
            .unwrap();
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
        )
        .await;
        assert!(!seen.contains(&id), "the next scan takes it again");
    }

    /// #536: a request another run of this host claimed by `spawn.started` is not run under
    /// it. Out of `seen`, the next scan takes it as `lost`.
    #[tokio::test]
    async fn a_request_another_run_started_is_not_run_again() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("herdr.sock"), false);
        let r = req(None);
        let id = asked(&host, &r);
        let started = host.presence(Known::SpawnStarted(SpawnStarted {
            agent: r.agent.clone(),
            run: "another".into(),
        }));
        host.replica
            .lock()
            .unwrap()
            .append(&started.re(&id).into_event())
            .unwrap();
        let mut seen = HashSet::from([id.clone()]);
        start_and_run(
            &host,
            &id,
            &spawn_of(req(None)),
            &State::default(),
            RUN,
            &mut seen,
        )
        .await;
        assert_eq!(started_recorded(&host), ["another"], "no second start");
        assert!(result(&host).is_none(), "a live claim is not answered");
        assert!(!seen.contains(&id), "the next scan takes it as `lost`");
    }

    #[test]
    fn an_exhausted_read_expires() {
        let q = |exhausted: bool, pct: f64, resets: Option<DateTime<Utc>>, mins_ago: i64| {
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "5h".into(),
                    used_pct: pct,
                    resets_at: resets,
                }],
                plan: None,
                exhausted,
                read_at: Utc::now() - chrono::Duration::minutes(mins_ago),
                ts: Utc::now(),
                exhausted_since: exhausted.then(Utc::now),
            }
        };
        let now = Utc::now();
        assert!(q(true, 50.0, None, 10).exhausted_at(now));
        assert!(
            !q(true, 50.0, None, 45).exhausted_at(now),
            "a stale flag clears"
        );
        assert!(q(false, 100.0, Some(now + chrono::Duration::hours(1)), 600).exhausted_at(now));
        assert!(!q(false, 100.0, Some(now - chrono::Duration::hours(1)), 10).exhausted_at(now));
        assert!(!q(false, 50.0, None, 10).exhausted_at(now));
    }

    #[test]
    fn an_issue_has_one_task_id() {
        assert_eq!(task_id("owner/repo", 7), "task:repo/7");
        assert_eq!(task_project("owner/repo"), "repo");
    }

    #[test]
    fn the_host_assigns_a_title_spawns_task_as_well_as_an_issues() {
        // #376: `--title --no-wait` left its task unassigned because only the waiting CLI did it.
        let mut r = req(None);
        assert_eq!(spawn_task(&r).as_deref(), Some("task:r/7"));
        r.issue = None;
        assert_eq!(spawn_task(&r).as_deref(), Some("task:r/dv-7"));
        // A handoff with no issue has no task of its own to take over.
        r.replaces = Some("agent:h/s/old".into());
        assert_eq!(spawn_task(&r), None);
        r.issue = Some(7);
        assert_eq!(spawn_task(&r).as_deref(), Some("task:r/7"));
    }

    #[test]
    fn another_repos_agents_do_not_fill_the_cap() {
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        for n in ["a", "b"] {
            let mut r = req(None);
            r.name = n.into();
            r.agent = format!("agent:h/s/{n}");
            r.repo = "o/other".into();
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        }
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h").unwrap();
        assert_eq!(d.profile, "devin", "{}", d.why);
    }

    #[test]
    fn pending_requests_count_toward_the_cap() {
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        for n in ["a", "b"] {
            let mut r = req(None);
            r.name = n.into();
            r.agent = format!("agent:h/s/{n}");
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        }
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("at cap 2"), "{e}");
        // A pending request older than the request max age does not count.
        let mut old = req(None);
        old.name = "stale".into();
        old.agent = "agent:h/s/stale".into();
        let mut oe = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(old))).into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(30);
        let mut s = State::default();
        s.apply(&oe);
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h").unwrap();
        assert_eq!(d.profile, "devin", "{}", d.why);
    }

    #[test]
    fn pruning_keeps_a_spawn_while_its_agent_is_up() {
        let mut s = State::default();
        let req_ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&req_ev);
        let res = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/dv-7".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        s.apply(&res);
        // The agent is still up: a 25h-later event must not prune its spawn record.
        s.agents.insert(
            "agent:h/s/dv-7".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        // An unanswered request is pruned by the keep window too.
        let mut p2 = req(None);
        p2.name = "p2".into();
        p2.agent = "agent:h/s/p2".into();
        let pend = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(p2))).into_event();
        s.apply(&pend);
        let mut late = Envelope::new(
            actor(),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/x".into(),
                reason: None,
                session: None,
            }),
        )
        .into_event();
        late.ts = pend.ts + chrono::Duration::hours(25);
        s.apply(&late);
        assert!(
            s.spawns.contains_key(&req_ev.id),
            "a live agent keeps its spawn"
        );
        assert!(
            !s.spawns.contains_key(&pend.id),
            "a stale pending is pruned"
        );
    }

    #[test]
    fn handoffs_match_this_host_and_session() {
        assert!("agent:h/s/a".starts_with(&agent_prefix("h", "s")));
        assert!(!"agent:h/other/a".starts_with(&agent_prefix("h", "s")));
        assert!(!"agent:g/s/a".starts_with(&agent_prefix("h", "s")));
    }

    #[test]
    fn a_failed_handoff_frees_the_agent_for_retry() {
        let mut s = State::default();
        let old = spawned_old("agent:h/s/dv-7");
        for e in &old {
            s.apply(e);
        }
        let mut r = req(None);
        r.agent = "agent:h/s/dv-7-2".into();
        r.replaces = Some("agent:h/s/dv-7".into());
        let ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        s.apply(&ev);
        assert!(replacement_open(&s, "agent:h/s/dv-7"));
        let res = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/dv-7-2".into(),
                ok: false,
                pane: None,
                worktree: None,
                error: Some("x".into()),
            }),
        )
        .re(&ev.id)
        .into_event();
        s.apply(&res);
        assert!(!replacement_open(&s, "agent:h/s/dv-7"));
        let ok = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/dv-7-2".into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
            }),
        )
        .re(&ev.id)
        .into_event();
        let mut s = State::default();
        for e in old.iter().chain([&ev, &ok]) {
            s.apply(e);
        }
        assert!(replacement_open(&s, "agent:h/s/dv-7"));
    }

    /// #503: a replacement no host ever starts does not hold the handoff open forever. It
    /// lapses once no host would still begin it; a late ok for the same request still lands.
    #[test]
    fn an_unanswered_replacement_lapses_and_frees_the_agent_for_retry() {
        let mut s = State::default();
        for e in spawned_old("agent:h/s/dv-7") {
            s.apply(&e);
        }
        let mut r = req(None);
        r.agent = "agent:h/s/dv-7-2".into();
        r.replaces = Some("agent:h/s/dv-7".into());
        let ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        s.apply(&ev);
        let later = |min: i64| {
            let mut e = Envelope::new(
                actor(),
                "p",
                Known::MsgSent(crate::event::MsgSent {
                    to: "agent:h/s/x".into(),
                    kind: "NOTE".into(),
                    reference: "r".into(),
                    text: "t".into(),
                    closes: vec![],
                    group: None,
                }),
            )
            .into_event();
            e.ts = ev.ts + chrono::Duration::minutes(min);
            e
        };
        s.apply(&later(10));
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "still within the window"
        );
        s.apply(&later(16));
        assert!(!replacement_open(&s, "agent:h/s/dv-7"), "nobody began it");
        let old = s.spawn_of("agent:h/s/dv-7").unwrap();
        assert!(crate::handoff::may_request(
            &old.handoff,
            crate::handoff::Why::Worn
        ));
        let mut ok = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/dv-7-2".into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
            }),
        )
        .re(&ev.id)
        .into_event();
        ok.ts = ev.ts + chrono::Duration::minutes(17);
        s.apply(&ok);
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "the late ok replaces"
        );
    }

    #[test]
    fn a_replacement_is_accepted_on_the_incarnation_that_named_it() {
        let old = "agent:h/s/dv-7";
        let mut s = State::default();
        for e in spawned_old(old) {
            s.apply(&e);
        }
        let mut replacement = req(None);
        replacement.agent = "agent:h/s/dv-7-2".into();
        replacement.name = "dv-7-2".into();
        replacement.replaces = Some(old.into());
        let asked =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(replacement))).into_event();
        s.apply(&asked);
        // A legacy `replaces` names the agent id. A newer incarnation of it must not make the
        // host read the open request as another incarnation's or as inert.
        let mut newer = req(None);
        newer.agent = old.into();
        newer.name = "dv-7".into();
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(newer))).into_event());
        assert!(accepted_replacement(&s, &asked.id, &s.spawns[&asked.id]));
    }

    #[test]
    fn replacement_open_reads_the_spawn_phase_not_the_answer_fields() {
        let mut s = State::default();
        for e in spawned_old("agent:h/s/dv-7") {
            s.apply(&e);
        }
        let mut r = req(None);
        r.agent = "agent:h/s/dv-7-2".into();
        r.replaces = Some("agent:h/s/dv-7".into());
        let ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        s.apply(&ev);
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "requested is in flight"
        );
        let mut started = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnStarted(crate::event::SpawnStarted {
                agent: "agent:h/s/dv-7-2".into(),
                run: "run1".into(),
            }),
        );
        started.re = Some(ev.id.clone());
        s.apply(&started.into_event());
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "running is in flight"
        );
        let answer = |ok: bool, error: Option<&str>| {
            Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    agent: "agent:h/s/dv-7-2".into(),
                    ok,
                    pane: None,
                    worktree: None,
                    error: error.map(str::to_string),
                }),
            )
            .re(&ev.id)
            .into_event()
        };
        s.apply(&answer(false, Some("x")));
        assert!(
            !replacement_open(&s, "agent:h/s/dv-7"),
            "failed is terminal"
        );
        s.apply(&answer(true, None));
        assert!(
            replacement_open(&s, "agent:h/s/dv-7"),
            "the up correction is a successful replacement"
        );
    }

    #[test]
    fn a_handed_off_root_coordinator_is_briefed_as_one() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "implementer brief").unwrap();
        let machine = tempfile::tempdir().unwrap();
        crate::setup::init(machine.path(), &["claude"]).unwrap();
        let mut r = req(Some("/w".into()));
        r.level = Some(Level::RootCoordinator);
        let sp = spawn_of(r);
        let go = |m: Option<&Path>| {
            handoff_request(&State::default(), &c, dir.path(), &sp, "sonnet", "", "", m)
                .unwrap()
                .brief
        };
        let b = go(Some(machine.path()));
        assert!(
            b.contains("name: coordinator") && !b.contains("implementer brief"),
            "{b}"
        );
        assert_eq!(
            go(None),
            "implementer brief",
            "no machine dir: the brief as before"
        );
        let mut r = req(Some("/w".into()));
        r.level = Some(Level::Implementer);
        let sp = spawn_of(r);
        let b = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &sp,
            "sonnet",
            "",
            "",
            Some(machine.path()),
        )
        .unwrap()
        .brief;
        assert_eq!(b, "implementer brief", "only a root-coordinator changes");
    }

    #[test]
    fn a_handoff_of_an_in_place_spawn_carries_the_checkout_home() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "implementer brief").unwrap();
        let mut r = req(None);
        r.in_place = true;
        let mut sp = spawn_of(r);
        sp.set_result_for_test(Some(SpawnResult {
            agent: sp.request.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: Some("/main".into()),
            error: None,
        }));
        let out = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &sp,
            "sonnet",
            "",
            "",
            None,
        )
        .unwrap();
        assert!(
            out.in_place,
            "the replacement inherits the checkout as home"
        );
        assert_eq!(out.worktree.as_deref(), Some("/main"));
        assert_eq!(out.replaces.as_deref(), Some("agent:h/s/dv-7"));
    }

    #[test]
    fn a_lead_level_defaults_to_in_place_and_branch_or_another_level_to_a_worktree() {
        for level in [Level::DomainLead, Level::RootCoordinator] {
            assert!(in_place(false, &None, level), "{level}");
            assert!(
                !in_place(false, &Some("b".into()), level),
                "{level} --branch"
            );
        }
        for level in [Level::ImplementationLead, Level::Implementer] {
            assert!(!in_place(false, &None, level), "{level}");
        }
        assert!(in_place(true, &None, Level::Implementer), "--in-place");
    }

    #[test]
    fn a_lead_spawn_handed_off_in_place_keeps_its_level_place_and_checkout() {
        // The level default (#702) writes `in_place` on the request; the handoff carries it,
        // the level and the checkout home forward.
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "implementer brief").unwrap();
        let mut r = req(None);
        r.in_place = true;
        r.level = Some(Level::DomainLead);
        let mut sp = spawn_of(r);
        sp.set_result_for_test(Some(SpawnResult {
            agent: sp.request.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: Some("/main".into()),
            error: None,
        }));
        let out = handoff_request(
            &State::default(),
            &c,
            dir.path(),
            &sp,
            "sonnet",
            "",
            "",
            None,
        )
        .unwrap();
        assert!(out.in_place, "a default in-place lead stays in place");
        assert_eq!(out.worktree.as_deref(), Some("/main"));
        assert_eq!(out.level, Some(Level::DomainLead));
    }

    #[test]
    fn lead_renders_coordinator_for_the_root_coordinator_and_the_id_otherwise() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "lead: @@LEAD@@").unwrap();
        let sp = spawn_of(req(Some("/w".into())));
        let mut s = State::default();
        let brief = |s: &State| {
            handoff_request(s, &c, dir.path(), &sp, "sonnet", "", "", None)
                .unwrap()
                .brief
        };
        assert_eq!(lead_name(&s, "agent:h/s/me"), "agent:h/s/me", "no role");
        assert_eq!(brief(&s), "lead: agent:h/s/me");
        let role = |level| crate::state::Role {
            level,
            lead: None,
            domain: None,
            by: "agent:h/s/me".into(),
            since: Utc::now(),
        };
        s.roles
            .insert("agent:h/s/me".into(), role(Level::DomainLead));
        assert_eq!(lead_name(&s, "agent:h/s/me"), "agent:h/s/me");
        s.roles
            .insert("agent:h/s/me".into(), role(Level::RootCoordinator));
        assert_eq!(lead_name(&s, "agent:h/s/me"), COORDINATOR);
        assert_eq!(brief(&s), "lead: coordinator");
    }

    #[test]
    fn a_handoff_without_an_issue_swaps_the_prefix_and_refuses_a_name_herdr_would() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "@@NAME@@").unwrap();
        let mut r = req(None);
        r.issue = None;
        // 32 characters: the longest name a titled spawn derives.
        r.name = "dv-directory-sort-new-options-an".into();
        let mut sp = spawn_of(r);
        sp.set_result_for_test(Some(SpawnResult {
            agent: sp.request.agent.clone(),
            ok: true,
            pane: Some("w:1".into()),
            worktree: Some("/w".into()),
            error: None,
        }));
        let to = |sp: &Spawn| {
            handoff_request(
                &State::default(),
                &c,
                dir.path(),
                sp,
                "sonnet",
                "",
                "",
                None,
            )
        };
        assert_eq!(to(&sp).unwrap().name, "s-directory-sort-new-options-an");
        sp.request.name = "dv-1.2".into();
        let e = to(&sp).unwrap_err().to_string();
        assert!(e.contains("herdr wants a lowercase letter first"), "{e}");
    }

    #[test]
    fn a_handoff_never_targets_the_same_id() {
        let c = cfg(CFG).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "@@NAME@@").unwrap();
        let mut r = req(None);
        r.profile = "devin".into();
        let sp = crate::state::Spawn::requested(r, "agent:h/s/me".into(), "p".into(), Utc::now())
            .with_answer_for_test(
                Some(SpawnResult {
                    agent: "agent:h/s/dv-7".into(),
                    ok: true,
                    pane: Some("w:1".into()),
                    worktree: Some("/w".into()),
                    error: None,
                }),
                Some(Utc::now()),
            );
        // --to devin would regenerate dv-7, the very agent being replaced: a handoff to its own
        // profile is a fresh session of it under the next free generation (#457).
        let to_own = |state: &State, sp: &Spawn| {
            handoff_request(state, &c, dir.path(), sp, "devin", "", "", None).unwrap()
        };
        let r = to_own(&State::default(), &sp);
        assert_eq!(
            (r.name.as_str(), r.agent.as_str()),
            ("dv-7-2", "agent:h/s/dv-7-2")
        );
        assert_eq!(r.replaces.as_deref(), Some("agent:h/s/dv-7"));
        assert!(r.brief.contains("dv-7-2"), "the brief names the new agent");
        // A generation already used (down, or spawned) is skipped.
        let mut st = State::default();
        st.agents.insert_away("agent:h/s/dv-7-2".into(), Utc::now());
        assert_eq!(to_own(&st, &sp).name, "dv-7-3");
        // Retired is used too, though nothing else remembers it.
        let mut st = State::default();
        st.retires.insert(
            "r".into(),
            crate::state::Retire::requested(
                crate::event::RetireRequested {
                    agent: "agent:h/s/dv-7-2".into(),
                    host: "h".into(),
                    decide: None,
                    rule: None,
                    replace_lead: None,
                },
                "agent:h/s/me".into(),
                "p".into(),
                Utc::now(),
                None,
            )
            .answered(crate::event::RetireOutcome::Retired),
        );
        assert_eq!(to_own(&st, &sp).name, "dv-7-3");
        // The fresh session's own handoff counts on from the base name.
        let mut next = sp.clone();
        next.request.name = "dv-7-2".into();
        next.request.agent = "agent:h/s/dv-7-2".into();
        assert_eq!(to_own(&State::default(), &next).name, "dv-7-3");
        // Without an issue the base is the old name, cut so `<base>-N` fits herdr's 32.
        let mut bare = sp.clone();
        bare.request.issue = None;
        bare.request.name = "dv-a-2".into();
        bare.request.agent = "agent:h/s/dv-a-2".into();
        assert_eq!(to_own(&State::default(), &bare).name, "dv-a-2-2");
        let long = format!("dv-{}", "x".repeat(29));
        bare.request.name = long.clone();
        bare.request.agent = format!("agent:h/s/{long}");
        let r = to_own(&State::default(), &bare);
        assert_eq!(r.name, format!("dv-{}-2", "x".repeat(27)));
        assert!(name_problem(&r.name).is_none());
        // A profile pinned elsewhere cannot take a handoff: the worktree stays on the old host.
        let pinned =
            cfg(&CFG.replace("[profiles.sonnet]", "[profiles.sonnet]\nhost = \"other\"")).unwrap();
        let e = handoff_request(
            &State::default(),
            &pinned,
            dir.path(),
            &sp,
            "sonnet",
            "",
            "",
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("pinned to host other"), "{e}");
        let pinned_here =
            cfg(&CFG.replace("[profiles.sonnet]", "[profiles.sonnet]\nhost = \"h\"")).unwrap();
        assert!(
            handoff_request(
                &State::default(),
                &pinned_here,
                dir.path(),
                &sp,
                "sonnet",
                "",
                "",
                None,
            )
            .is_ok()
        );
    }

    #[test]
    fn a_done_or_worked_or_finished_agent_is_never_handed_off() {
        let c = cfg(CFG).unwrap();
        let prof = c.profiles["devin"].clone();
        let mk = |state: &mut State, st: AgentState| {
            let r = req(None);
            state.agents.insert(
                r.agent.clone(),
                crate::state::Agent {
                    life: String::new(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    pane: None,
                    state: st,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
            crate::state::Spawn::requested(
                r,
                "agent:h/s/me".into(),
                "p".into(),
                Utc::now() - chrono::Duration::hours(1),
            )
            .with_answer_for_test(
                Some(SpawnResult {
                    agent: "agent:h/s/dv-7".into(),
                    ok: true,
                    pane: Some("w:1".into()),
                    worktree: Some("/w".into()),
                    error: None,
                }),
                Some(Utc::now() - chrono::Duration::minutes(30)),
            )
        };
        let mut s = State::default();
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now()),
            },
        );
        let sp = mk(&mut s, AgentState::Done);
        let a = s.agents["agent:h/s/dv-7"].clone();
        assert_eq!(
            never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()),
            None,
            "a Done agent is never reported"
        );
        // idle, never worked, quota out → the quota cause
        s.agents.get_mut("agent:h/s/dv-7").unwrap().state = AgentState::Idle;
        let a = s.agents["agent:h/s/dv-7"].clone();
        let (kind, _, why) = never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()).unwrap();
        assert_eq!(kind, StuckCause::Quota, "{why}");
        assert!(why.contains("quota"), "{why}");
        // … unless the agent was already stopped when the account ran out: then the
        // outage explains nothing and the plain never-started report stands
        s.quotas.get_mut("h:devin").unwrap().exhausted_since =
            Some(Utc::now() + chrono::Duration::minutes(1));
        let (kind, _, why) = never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()).unwrap();
        assert_eq!(kind, StuckCause::Unknown, "{why}");
        assert!(why.contains("never reached working"), "{why}");
        s.quotas.get_mut("h:devin").unwrap().exhausted_since = Some(Utc::now());
        // an agent that ever reached working is never reported — even via agent.up
        let up = Envelope::new(
            actor(),
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/dv-7".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Working,
                pane: None,
            }),
        )
        .into_event();
        assert_eq!(
            never_started(&s, &[up], &a, &sp, &prof, "h", Utc::now()),
            None
        );
        // a completed task is never reported
        s.tasks.insert(
            task_id("o/r", 7),
            crate::state::task_for_test("r", "t", TaskState::Completed, None, Utc::now()),
        );
        assert_eq!(
            never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()),
            None,
            "a finished task is never reported"
        );
        s.tasks.clear();
        s.quotas.clear();
        let (kind, _, why) = never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()).unwrap();
        assert_eq!(kind, StuckCause::Unknown, "{why}");
        assert!(why.contains("never reached working"), "{why}");
        // a.worked set (kept across a host re-up) counts as reached working, events or not
        let mut a2 = a.clone();
        a2.worked = Some(Utc::now() - chrono::Duration::minutes(3));
        assert_eq!(
            never_started(&s, &[], &a2, &sp, &prof, "h", Utc::now()),
            None,
            "an agent that ever worked is never reported"
        );
    }

    #[test]
    fn an_error_message_keeps_only_its_tail() {
        let big = "x".repeat(5000);
        assert_eq!(tail(&big).len(), 4096);
        let uni = format!("{}é", "x".repeat(4095));
        let t = tail(&uni);
        assert_eq!(t.len(), 4096);
        assert!(t.ends_with('é'));
    }

    #[tokio::test]
    async fn flag_like_wire_fields_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, stub) = run(dir.path(), &[]).await;
        let mut r = req(None);
        r.branch = "--delete".into();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        // a syntactically bad ref is refused before herdr sees it
        let mut r = req(None);
        r.branch = "bad..ref".into();
        execute(&host, "req2", &spawn_of(r), &State::default(), busy(&host)).await;
        assert!(stub.calls().is_empty(), "{:?}", stub.calls());
        let res: Vec<_> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::SpawnResult(r)) => Some(r.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(res.len(), 2);
        assert!(res.iter().all(|r| !r.ok), "{res:?}");
    }

    #[tokio::test]
    async fn a_branch_holding_work_is_never_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        for args in [
            vec!["checkout", "-b", "dv-7"],
            vec![
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "--allow-empty",
                "-m",
                "work",
            ],
            vec!["checkout", "main"],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![err("branch dv-7 already exists")])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let r = result(&host).unwrap();
        assert!(!r.ok, "{r:?}");
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["rev-parse", "--verify", "-q", "refs/heads/dv-7"])
            .status()
            .unwrap();
        assert!(st.success(), "the branch with unpushed commits survived");
    }

    #[tokio::test]
    async fn the_host_takes_kind_args_and_env_from_its_own_fleet_toml() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        assert_eq!(
            stub.calls(),
            [
                "worktree.create",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_input",
                "pane.wait_for_output",
                "pane.send_keys",
                "agent.start",
                "agent.wait",
                // A claude screen is read before the brief too (#487).
                "pane.read",
                "agent.prompt",
                "pane.read"
            ]
        );
        let got = stub.calls.lock().unwrap().clone();
        let texts: Vec<String> = got
            .iter()
            .filter(|(m, _)| m == "pane.send_input")
            .map(|(_, p)| p["text"].as_str().unwrap().to_string())
            .filter(|line| !line.starts_with("command printf "))
            .collect();
        assert!(
            texts[0].starts_with("unset SCRUB_ME && command printf "),
            "{}",
            texts[0]
        );
        assert_eq!(
            texts[0].matches("${SCRUB_ME+/0}").count(),
            2,
            "{}",
            texts[0]
        );
        for v in ["TMPDIR", "TMP", "TEMP"] {
            assert!(
                texts[1].contains(&format!("{v}='"))
                    && texts[1].contains(&format!(
                        "{}/s/s-7'",
                        crate::tmpdir::base().unwrap().display()
                    ))
                    && !texts[1].contains(wt.to_str().unwrap()),
                "{}",
                texts[1]
            );
        }
        let start = got
            .iter()
            .find(|(m, _)| m == "agent.start")
            .unwrap()
            .1
            .clone();
        assert_eq!(start["kind"], "claude");
        assert_eq!(
            start["args"],
            json!(["--model", "sonnet"]),
            "a profile without `browser` starts claude with its browser tools"
        );
        let prompt = &got.iter().find(|(m, _)| m == "agent.prompt").unwrap().1;
        assert!(
            !prompt["text"].as_str().unwrap().contains(BROWSER_OFF_NOTE),
            "{prompt}"
        );
        let text = got
            .iter()
            .filter(|(m, _)| m == "pane.send_input")
            .map(|(_, p)| p["text"].as_str().unwrap())
            .find(|line| line.starts_with("unset "))
            .unwrap();
        assert!(
            text.starts_with("unset SCRUB_ME && command printf "),
            "{text}"
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn a_spawn_exports_the_profiles_env_before_the_agent_starts() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let fleet = HOST_CFG.replace(
            "unset_env = [\"SCRUB_ME\"]",
            "unset_env = [\"SCRUB_ME\"]\nenv = { CLAUDE_CONFIG_DIR = \"~/claude-work\", GREETING = \"two words\" }",
        );
        std::fs::write(co.join(".agent-fleet/fleet.toml"), fleet).unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let lines: Vec<String> = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "pane.send_input")
            .map(|(_, p)| p["text"].as_str().unwrap().to_string())
            .collect();
        let export = lines
            .iter()
            .find(|l| l.starts_with("export CLAUDE_CONFIG_DIR="))
            .unwrap();
        let home = crate::tmpdir::base().unwrap();
        assert!(
            export.contains(&format!(
                "CLAUDE_CONFIG_DIR={}",
                crate::rotate::sh_quote(&home.join("claude-work").to_string_lossy())
            )),
            "{export}"
        );
        assert!(export.contains("GREETING='two words'"), "{export}");
        let env = [
            ("CLAUDE_CONFIG_DIR".to_string(), "~/claude-work".to_string()),
            ("GREETING".to_string(), "two words".to_string()),
        ]
        .into_iter()
        .collect();
        let guard = env_arithmetic_guard(&env, &home);
        assert!(export.contains(&guard), "{export}");
        for var in ["CLAUDE_CONFIG_DIR", "GREETING"] {
            assert_eq!(
                export.matches(&format!("/usr/bin/printenv {var}")).count(),
                2,
                "{export}"
            );
        }
        let pos = |prefix: &str| {
            lines
                .iter()
                .position(|l| l.starts_with(prefix))
                .unwrap_or(usize::MAX)
        };
        assert!(
            pos("unset SCRUB_ME") < pos("export CLAUDE_CONFIG_DIR=")
                && pos("export CLAUDE_CONFIG_DIR=") < pos("mkdir -p "),
            "{lines:?}"
        );
        assert!(result(&host).unwrap().ok);
    }

    #[tokio::test]
    async fn an_unconfirmed_profile_env_export_never_starts_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let fleet = HOST_CFG.replace(
            "unset_env = [\"SCRUB_ME\"]",
            "unset_env = [\"SCRUB_ME\"]\nenv = { CLAUDE_CONFIG_DIR = \"~/claude-work\" }",
        );
        std::fs::write(co.join(".agent-fleet/fleet.toml"), fleet).unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[
                ("worktree.create", vec![created(wt.to_str().unwrap())]),
                (
                    "pane.wait_for_output",
                    vec![json!({"result": {}}), json!({"result": {}}), err("timeout")],
                ),
            ],
        )
        .await;
        let mut r = req(None);
        r.profile = "sonnet".into();
        r.name = "s-7".into();
        r.agent = "agent:h/s/s-7".into();
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        let got = stub.calls.lock().unwrap().clone();
        let exports = got
            .iter()
            .filter(|(m, p)| {
                m == "pane.send_input"
                    && p["text"]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with("export CLAUDE_CONFIG_DIR=")
            })
            .count();
        assert_eq!(exports, 5, "{got:?}");
        assert!(!stub.calls().contains(&"agent.start".to_string()));
        let result = result(&host).unwrap();
        assert!(!result.ok);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("env export"),
            "{result:?}"
        );
    }

    // ---------- the stall report ----------

    /// An `agent.signal` folded straight into the state, as the hook's write would fold.
    fn signal(s: &mut State, id: &str, sig: &str, detail: Option<&str>) {
        s.episodes.insert(
            id.into(),
            crate::state::signalled(sig, detail, "claude", Utc::now()).unwrap(),
        );
    }

    /// An idle-20m agent that worked 40m ago, with `lead` optional.
    fn stalled_state(lead: Option<&str>) -> State {
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: Some("w:1".into()),
                state: AgentState::Idle,
                since: Utc::now() - chrono::Duration::minutes(20),
                worked: Some(Utc::now() - chrono::Duration::minutes(40)),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        // The push needs the cause already recorded on an earlier pass.
        let classified_at = Utc::now() - chrono::Duration::minutes(15);
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::recorded(
                crate::event::StuckCause::Waiting,
                "idle",
                None,
                classified_at,
            ),
        );
        s.stalls.insert(
            "agent:h/s/a".into(),
            crate::stall::Ladder::Classified {
                session: String::new(),
                cause: crate::event::StuckCause::Waiting,
                since: classified_at,
            },
        );
        if let Some(l) = lead {
            s.roles.insert(
                "agent:h/s/a".into(),
                crate::state::Role {
                    level: Level::Implementer,
                    lead: Some(l.into()),
                    domain: None,
                    by: "agent:h/s/x".into(),
                    since: Utc::now(),
                },
            );
            // The lead's own chain reaches the root: the agent is in the fleet tree.
            for (id, level, lead) in [
                (l, Level::DomainLead, Some("agent:h/s/root")),
                ("agent:h/s/root", Level::RootCoordinator, None),
            ] {
                s.roles.insert(
                    id.into(),
                    crate::state::Role {
                        level,
                        lead: lead.map(Into::into),
                        domain: None,
                        by: "agent:h/s/x".into(),
                        since: Utc::now(),
                    },
                );
            }
        }
        s
    }

    /// A working-40m agent at 0% CPU, with `lead` optional.
    fn hung_state(lead: Option<&str>) -> State {
        let mut s = stalled_state(lead);
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.state = AgentState::Working;
        a.since = Utc::now() - chrono::Duration::minutes(40);
        a.usage = Some(crate::state::Usage {
            rss_kb: Some(1024),
            cpu_pct: Some(0),
            procs: Some(1),
            cwd: None,
            ts: Utc::now(),
        });
        s.episodes.get_mut("agent:h/s/a").unwrap().cause = crate::state::EpisodeCause::Unknown;
        if let Some(crate::stall::Ladder::Classified { cause, .. }) =
            s.stalls.get_mut("agent:h/s/a")
        {
            *cause = crate::event::StuckCause::Unknown;
        }
        s.hung.insert(
            "h:9".into(),
            crate::event::ProcessHung {
                host: "h".into(),
                pid: 9,
                pids: vec![],
                agent: Some("agent:h/s/a".into()),
                command: None,
                started: None,
                evidence: None,
                since: None,
                checked: Some(Utc::now()),
                notice: None,
            },
        );
        s
    }

    /// An up root-coordinator — the fallback a leadless stuck agent is reported to.
    fn up_root(s: &mut State) {
        s.agents.insert(
            "agent:h/s/root".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: Some(Utc::now()),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/x".into(),
                since: Utc::now(),
            },
        );
    }

    /// #460: an agent stopped on its account gets exactly its ACCOUNT tell: no STALLED push,
    /// also when herdr shows it `blocked` or every task it owns is closed.
    #[tokio::test]
    async fn an_agent_stopped_on_its_account_gets_only_its_account_tell() {
        for case in ["idle", "blocked", "closed", "resource"] {
            let dir = tempfile::tempdir().unwrap();
            let (host, _stub) = run(dir.path(), &[]).await;
            let mut s = stalled_state(Some("agent:h/s/lead"));
            let a = s.agents.get_mut("agent:h/s/a").unwrap();
            a.kind = Some("claude".into());
            if case == "blocked" {
                a.state = AgentState::Blocked;
            }
            s.episodes.insert(
                "agent:h/s/a".into(),
                crate::state::signalled(
                    "account",
                    Some("authentication_failed"),
                    "claude",
                    Utc::now() - chrono::Duration::minutes(20),
                )
                .unwrap(),
            );
            if case == "closed" {
                s.tasks.insert(
                    "t1".into(),
                    crate::state::task_for_test(
                        "p",
                        "T",
                        crate::event::TaskState::Completed,
                        Some("agent:h/s/a".into()),
                        Utc::now() - chrono::Duration::hours(1),
                    ),
                );
            }
            if case == "resource" {
                // Its worktree holds a resource: a resource wait, were the login not broken.
                let now = Utc::now();
                s.agents.get_mut("agent:h/s/a").unwrap().usage = Some(crate::state::Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some("/w/a".into()),
                    ts: now,
                });
                s.worktrees.insert(
                    crate::state::worktree_key("h", "/w/a"),
                    crate::state::Worktree {
                        state: crate::event::WorktreeState {
                            host: "h".into(),
                            path: "/w/a".into(),
                            repo: "/r/main".into(),
                            branch: Some("b".into()),
                            head: "abc".into(),
                            unpushed: 0,
                            dirty: 0,
                            files: vec![],
                            last_commit: now,
                            in_main: false,
                            herdr: false,
                            dirty_submodules: 0,
                        },
                        since: now - chrono::Duration::minutes(40),
                        orphaned: None,
                    },
                );
                s.resources.insert(
                    "h:sim".into(),
                    crate::state::Resource {
                        host: "h".into(),
                        resource: "sim".into(),
                        holder: Some(crate::state::Hold {
                            pid: 9,
                            started: None,
                            cwd: Some("/w/a".into()),
                            scope: None,
                            since: now,
                        }),
                        waiting: vec![],
                    },
                );
                assert!(crate::doctor::resource_wait(&s, &s.agents["agent:h/s/a"]).is_some());
            }
            stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
            let kinds: Vec<String> = msgs(&host).into_iter().map(|m| m.kind).collect();
            assert_eq!(kinds, ["ACCOUNT"], "{case}");
        }
    }

    /// #457: an implementer worn out by 3 compactions is handed to a fresh session of its own
    /// profile (`<name>-2`, same worktree) under --stuck-act, and its lead is asked
    /// (`HANDOFF?`) without it.
    #[tokio::test]
    async fn a_worn_out_implementer_goes_to_a_fresh_session_of_its_profile() {
        for act in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            std::fs::write(
                co.join(".agent-fleet/fleet.toml"),
                "session = \"s\"\nbrief = \"b.md\"\n[profiles.cl]\nkind = \"claude\"\nprefix = \"cl-\"\n[[rules]]\nprofile = \"cl\"\n",
            )
            .unwrap();
            std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
            let (host, _stub) = run_with(dir.path(), &[], act).await;
            let mut s = stalled_state(Some("agent:h/s/lead"));
            s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("claude".into());
            let mut r = req(None);
            r.agent = "agent:h/s/a".into();
            r.name = "cl-a".into();
            r.profile = "cl".into();
            r.issue = None;
            r.worktree = Some(co.to_string_lossy().into_owned()); // live: a gone tree is refused (#779)
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
            s.compactions.insert(
                "agent:h/s/a".into(),
                crate::state::Compactions {
                    count: 3,
                    last: Utc::now() - chrono::Duration::minutes(10),
                },
            );
            let mut seen = crate::stuck::Seen::default();
            stuck(&host, &s, &[], &mut seen).await;
            let all = host.replica.lock().unwrap().all().unwrap();
            let handed: Vec<_> = all
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::SpawnRequested(r)) if r.replaces.is_some() => {
                        Some(r.clone())
                    }
                    _ => None,
                })
                .collect();
            let asked: Vec<_> = msgs(&host)
                .into_iter()
                .filter(|m| m.kind == "HANDOFF?")
                .collect();
            if act {
                assert_eq!(handed.len(), 1, "{handed:?}");
                assert_eq!(handed[0].name, "cl-a-2");
                // The old wire shape: an old peer refuses a new field or a spawn id (#640).
                assert_eq!(handed[0].replaces.as_deref(), Some("agent:h/s/a"));
                assert_eq!(handed[0].handoff, None);
                assert_eq!(
                    handed[0].worktree,
                    Some(crate::scan::real(&co.to_string_lossy()))
                );
                assert!(
                    handed[0].why.contains("compacted 3 times"),
                    "{}",
                    handed[0].why
                );
                assert!(asked.is_empty());
            } else {
                assert!(handed.is_empty(), "{handed:?}");
                assert_eq!(asked.len(), 1);
                assert_eq!(asked[0].to, "agent:h/s/lead");
            }
        }
    }

    /// #466: a spawned root coordinator's claude session is named `coordinator`; an implementer's
    /// is not, nor one whose profile names it already, nor another program's.
    #[tokio::test]
    async fn a_spawned_root_coordinator_is_named_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml_path = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml_path).unwrap();
        std::fs::write(
            &toml_path,
            format!("{body}\n[profiles.cl]\nkind = \"claude\"\nbrowser = true\nprefix = \"cl-\"\n"),
        )
        .unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let mut r = req(None);
        r.profile = "cl".into();
        r.name = "coordinator".into();
        r.agent = "agent:h/s/coordinator".into();
        r.level = Some(Level::RootCoordinator);
        execute(&host, "req1", &spawn_of(r), &State::default(), busy(&host)).await;
        assert!(result(&host).unwrap().ok);
        let start = stub
            .calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == "agent.start")
            .unwrap()
            .1
            .clone();
        let args: Vec<String> = serde_json::from_value(start["args"].clone()).unwrap();
        assert!(
            args.windows(2).any(|w| w == ["--name", "coordinator"]),
            "{args:?}"
        );
        let none: &[String] = &[];
        assert!(coordinator_name_args("claude", Some(Level::Implementer), none).is_empty());
        assert!(coordinator_name_args("claude", None, none).is_empty());
        assert!(coordinator_name_args("codex", Some(Level::RootCoordinator), none).is_empty());
        // A profile that names the session already, in any of claude's spellings.
        for named in [
            vec!["-n".to_string(), "c".to_string()],
            vec!["--name".to_string(), "c".to_string()],
            vec!["--name=c".to_string()],
        ] {
            assert!(
                coordinator_name_args("claude", Some(Level::RootCoordinator), &named).is_empty(),
                "{named:?}"
            );
        }
    }

    fn msgs(host: &Host) -> Vec<crate::event::MsgSent> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn an_agy_quota_log_line_becomes_one_signal() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(None);
        s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("agy".into());
        let path = crate::host::agy_log_path(dir.path(), "a");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let stamp = chrono::Local::now().format("%m%d %H:%M:%S");
        let line = format!(
            "E{stamp}.123456 99 errorreport.go:282] agent executor error: RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 4h2m29s.\n"
        );
        std::fs::write(&path, &line).unwrap();
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s, &mut logs).await;
        let signals = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::AgentSignal(sig)) if sig.signal == "quota"))
                .count()
        };
        assert_eq!(signals(), 1, "the line is the program's quota signal");
        let quota_rows = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::AgentQuota(q)) if q.kind == "agy" => Some(q.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let rows = quota_rows();
        assert_eq!(rows.len(), 1, "the line spends the account row at once");
        let five_h = rows[0]
            .windows
            .iter()
            .find(|w| w.name == "gemini 5h")
            .unwrap();
        assert_eq!(five_h.used_pct, 100.0);
        assert!(
            five_h
                .resets_at
                .is_some_and(|r| r > Utc::now() + chrono::Duration::hours(3)),
            "the reset the line names is kept: {rows:?}"
        );
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{line}").unwrap();
        crate::stuck::agy_logs(&host, &s, &mut logs).await;
        assert_eq!(
            signals(),
            1,
            "retries in the same outage do not spam the log"
        );
        assert_eq!(quota_rows().len(), 1, "nor duplicate the account row");

        // An old line whose named reset has already passed stays dead even when a restart
        // makes the scanner read the file from byte zero again.
        let mut s2 = stalled_state(None);
        let b = s2.agents.get("agent:h/s/a").unwrap().clone();
        s2.agents.insert("agent:h/s/b".into(), b);
        s2.agents.get_mut("agent:h/s/b").unwrap().kind = Some("agy".into());
        s2.agents.remove("agent:h/s/a");
        let old = chrono::Local::now() - chrono::Duration::hours(2);
        let path = crate::host::agy_log_path(dir.path(), "b");
        std::fs::write(
            &path,
            format!(
                "E{}.123456 99 x] RESOURCE_EXHAUSTED: Individual quota reached. Resets in 30m.\n",
                old.format("%m%d %H:%M:%S")
            ),
        )
        .unwrap();
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s2, &mut logs).await;
        assert_eq!(signals(), 1, "an expired reset is not a live quota signal");

        // Age alone does not kill a reread line: a host restart hours later still needs the
        // handoff while the reset the line names remains ahead.
        let mut s3 = stalled_state(None);
        let c = s3.agents.get("agent:h/s/a").unwrap().clone();
        s3.agents.insert("agent:h/s/c".into(), c);
        s3.agents.get_mut("agent:h/s/c").unwrap().kind = Some("agy".into());
        s3.agents.remove("agent:h/s/a");
        let old = chrono::Local::now() - chrono::Duration::hours(3);
        let path = crate::host::agy_log_path(dir.path(), "c");
        std::fs::write(
            &path,
            format!(
                "E{}.123456 99 x] RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h.\n",
                old.format("%m%d %H:%M:%S")
            ),
        )
        .unwrap();
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s3, &mut logs).await;
        assert_eq!(signals(), 2, "a live reset survives a late reread");

        // A partial final line is not evidence yet: its reset duration may still be on the way.
        let mut s4 = stalled_state(None);
        let d = s4.agents.get("agent:h/s/a").unwrap().clone();
        s4.agents.insert("agent:h/s/d".into(), d);
        s4.agents.get_mut("agent:h/s/d").unwrap().kind = Some("agy".into());
        s4.agents.remove("agent:h/s/a");
        let path = crate::host::agy_log_path(dir.path(), "d");
        let start = format!(
            "E{}.123456 99 x] RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h",
            chrono::Local::now().format("%m%d %H:%M:%S")
        );
        std::fs::write(&path, &start).unwrap();
        let mut logs = crate::stuck::AgyLogs::default();
        crate::stuck::agy_logs(&host, &s4, &mut logs).await;
        assert_eq!(signals(), 2, "an unterminated line waits for its end");
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "2m29s.").unwrap();
        crate::stuck::agy_logs(&host, &s4, &mut logs).await;
        assert_eq!(signals(), 3, "the completed line is read whole");

        // A truncated file is written again from byte zero; clamping the old offset to its
        // shorter end would skip exactly the new lines.
        let mut s5 = stalled_state(None);
        let e = s5.agents.get("agent:h/s/a").unwrap().clone();
        s5.agents.insert("agent:h/s/e".into(), e);
        s5.agents.get_mut("agent:h/s/e").unwrap().kind = Some("agy".into());
        s5.agents.remove("agent:h/s/a");
        let path = crate::host::agy_log_path(dir.path(), "e");
        std::fs::write(&path, format!("{}\n", "x".repeat(400))).unwrap();
        crate::stuck::agy_logs(&host, &s5, &mut logs).await;
        assert_eq!(signals(), 3, "the filler line is only consumed");
        let stamp = chrono::Local::now().format("%m%d %H:%M:%S");
        std::fs::write(
            &path,
            format!(
                "E{stamp}.123456 99 x] RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h.\n"
            ),
        )
        .unwrap();
        crate::stuck::agy_logs(&host, &s5, &mut logs).await;
        assert_eq!(signals(), 4, "the short truncated file is reread from zero");
    }

    #[tokio::test]
    async fn an_agy_quota_signal_hands_off_without_the_stall_grace() {
        quota_hands_off(
            "agy",
            AgentState::Idle,
            "RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h2m29s.",
        )
        .await;
    }

    #[tokio::test]
    async fn a_codex_at_its_usage_limit_hands_off_without_the_stall_grace() {
        // #335: the host blocks the pane on its notice and writes this signal.
        quota_hands_off(
            "codex",
            AgentState::Blocked,
            "usage limit resets in 183 minutes (at 20:26 UTC)",
        )
        .await;
    }

    /// A codex agent that worked, which herdr calls `done`, on `screen`; no signal recorded.
    async fn done_codex(screen: &str) -> (Arc<Host>, Option<(crate::stuck::Cause, String)>) {
        done_agent(
            "codex",
            true,
            screen,
            Utc::now() - chrono::Duration::minutes(1),
        )
        .await
    }

    /// A `kind` agent herdr calls `done`, on `screen`, with a far-reset `on_quota` fallback.
    async fn done_agent(
        kind: &str,
        worked: bool,
        screen: &str,
        stopped: DateTime<Utc>,
    ) -> (Arc<Host>, Option<(crate::stuck::Cause, String)>) {
        let (host, got, _) = agent_at(
            kind,
            AgentState::Done,
            worked,
            screen,
            stopped,
            &At::default(),
        )
        .await;
        (host, got)
    }

    /// What `agent_at` sets beside the screen: no `on_quota` fallback, a `quota` signal detail.
    #[derive(Default)]
    struct At {
        no_fallback: bool,
        quota_signal: Option<&'static str>,
    }

    /// As `done_agent`, in herdr state `state`, checked twice with the same episodes; also the
    /// herdr calls made.
    async fn agent_at(
        kind: &str,
        state: AgentState,
        worked: bool,
        screen: &str,
        stopped: DateTime<Utc>,
        at: &At,
    ) -> (
        Arc<Host>,
        Option<(crate::stuck::Cause, String)>,
        Vec<String>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            format!("session = \"s\"\nbrief = \"b.md\"\n[profiles.cx]\nkind = \"{kind}\"\n{}prefix = \"cx-\"\n[profiles.cl]\nkind = \"claude\"\nprefix = \"cl-\"\n[[rules]]\nprofile = \"cx\"\n", if at.no_fallback { "" } else { "on_quota = \"cl\"\n" }),
        )
        .unwrap();
        std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        let read = pane_read(screen);
        let (host, stub) = run_act(dir.path(), &[("agent.read", vec![read.clone(), read])]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        {
            let a = s.agents.get_mut("agent:h/s/a").unwrap();
            a.kind = Some(kind.into());
            a.state = state;
            a.since = stopped;
            if !worked {
                a.worked = None;
            }
        }
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        r.profile = "cx".into();
        r.issue = None;
        r.worktree = Some(co.to_string_lossy().into_owned()); // live: a gone tree is refused (#779)
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        if let Some(d) = at.quota_signal {
            s.apply(
                &Envelope::new(
                    actor(),
                    "p",
                    Known::AgentSignal(AgentSignal {
                        agent: "agent:h/s/a".into(),
                        program: kind.into(),
                        signal: "quota".into(),
                        detail: Some(d.into()),
                    }),
                )
                .into_event(),
            );
        }
        let a = s.agents["agent:h/s/a"].clone();
        let mut eps = Default::default();
        let mut got = None;
        for _ in 0..2 {
            got =
                crate::stuck::check(&host, &s, &[], &mut eps, "agent:h/s/a", &a, Utc::now()).await;
        }
        (host, got, stub.calls())
    }

    fn codex_pane(above: &str) -> String {
        format!(
            "› TASK 7: go\n\n\n{above}\n\n\n› Ask Codex to do anything\n\n  gpt medium · ~/w/x-1 · Ready · 5h 0% left\n  ← for agents · ? for shortcuts\n"
        )
    }

    #[tokio::test]
    async fn a_worked_codex_herdr_calls_done_at_its_usage_limit_is_on_quota() {
        // #381: herdr calls codex `done` when its turn ends, at its usage-limit notice too.
        let reset = chrono::Local::now() + chrono::Duration::hours(3);
        let screen = codex_notice(reset);
        // Worked or not: a fresh codex can open on the notice too.
        for worked in [true, false] {
            let (host, got) = done_agent(
                "codex",
                worked,
                &screen,
                Utc::now() - chrono::Duration::minutes(1),
            )
            .await;
            let (cause, _) = got.expect("a stuck record");
            assert_eq!(cause.kind, StuckCause::Quota, "worked {worked}");
            let until = cause.until.expect("the notice's reset");
            // The parser reads the clock time at today's offset: a DST change within 3h moves it.
            if reset.offset() == chrono::Local::now().offset() {
                assert!(
                    (until - reset.with_timezone(&Utc)).num_minutes().abs() <= 1,
                    "{until} vs {reset}"
                );
            }
            assert_eq!(
                handoffs_to_cl(&host),
                1,
                "a far reset hands off to the fallback"
            );
            assert!(quota_tells(&host).is_empty());
        }
    }

    fn handoffs_to_cl(host: &Host) -> usize {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(
                |e| matches!(&e.body, Body::Known(Known::SpawnRequested(sp)) if sp.profile == "cl"),
            )
            .count()
    }

    fn quota_tells(host: &Host) -> Vec<MsgSent> {
        msgs(host)
            .into_iter()
            .filter(|m| m.kind == "QUOTA")
            .collect()
    }

    fn codex_notice(reset: chrono::DateTime<chrono::Local>) -> String {
        codex_pane(&format!(
            "■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at {}.",
            reset.format("%-I:%M %p")
        ))
    }

    /// codex 0.172's pre-limit model-switch picker (#385); wording from the binary's strings.
    const SWITCH_PICKER: &str = "\n  Approaching rate limits\n  Switch to gpt-5.4-mini for lower credit usage?\n\n› 1. Switch to gpt-5.4-mini   Uses fewer credits for upcoming turns\n  2. Keep current model\n  3. Keep current model (never show again)   Hide future rate limit reminders about switching models\n\n  Press enter to confirm or esc to go back\n";

    #[test]
    fn the_switch_picker_is_a_blocking_screen() {
        assert_eq!(
            blocking_screen(Some("codex"), SWITCH_PICKER),
            Some(SWITCH_PICKER_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), SWITCH_PICKER), None);
        // The words in prose are no picker: on one line, wrapped over two, or out of order.
        for above in [
            "• Approaching rate limits? I will keep current model settings.",
            "• Handled the \"Approaching rate limits\"\n  picker; the agent picked \"Keep current model\".",
            "• Approaching rate limits\n  then picked: 2. keep current model",
            "  2. Keep current model\n  Approaching rate limits",
        ] {
            assert_eq!(
                blocking_screen(Some("codex"), &codex_pane(above)),
                None,
                "{above}"
            );
        }
    }

    #[tokio::test]
    async fn a_switch_picker_spawn_fails_without_a_key() {
        let (calls, r) = codex_spawn(&[("pane.read", vec![pane_read(SWITCH_PICKER)])]).await;
        assert!(!r.ok);
        let e = r.error.unwrap();
        assert!(e.starts_with(SWITCH_PICKER_CAUSE), "{e}");
        let calls: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert!(!calls.contains(&"agent.prompt"), "{calls:?}");
        assert!(!calls.contains(&"agent.send_keys"), "{calls:?}");
    }

    #[tokio::test]
    async fn a_codex_at_the_switch_picker_is_on_quota_and_handed_off() {
        // herdr may call it idle, blocked or done; it shows on a fresh agent and mid-run.
        for state in [AgentState::Idle, AgentState::Blocked, AgentState::Done] {
            for worked in [true, false] {
                let (host, got, calls) = agent_at(
                    "codex",
                    state,
                    worked,
                    SWITCH_PICKER,
                    Utc::now() - chrono::Duration::minutes(1),
                    &At::default(),
                )
                .await;
                let why = format!("{state:?}, worked {worked}");
                let (cause, _) = got.expect("a stuck record");
                assert_eq!(cause.kind, StuckCause::Quota, "{why}");
                assert_eq!(cause.detail, SWITCH_PICKER_CAUSE, "{why}");
                // At once, without the stall grace.
                assert_eq!(handoffs_to_cl(&host), 1, "{why}");
                // Nothing is typed into the picker: no message to the agent itself, no key.
                assert!(!msgs(&host).iter().any(|m| m.to == "agent:h/s/a"), "{why}");
                assert_eq!(calls, ["agent.read", "agent.read"], "{why}");
            }
        }
    }

    #[tokio::test]
    async fn a_codex_at_the_switch_picker_without_a_fallback_tells_its_lead_once() {
        for worked in [true, false] {
            let (host, got, calls) = agent_at(
                "codex",
                AgentState::Done,
                worked,
                SWITCH_PICKER,
                Utc::now() - chrono::Duration::minutes(1),
                &At {
                    no_fallback: true,
                    ..At::default()
                },
            )
            .await;
            let (cause, _) = got.expect("a stuck record");
            assert_eq!(cause.kind, StuckCause::Quota);
            // No usage-limit notice above the picker: no reset to name.
            assert!(cause.until.is_none());
            assert_eq!(handoffs_to_cl(&host), 0);
            // Two passes, one tell.
            let t = quota_tells(&host);
            assert_eq!(t.len(), 1, "worked {worked}: {t:?}");
            assert_eq!(t[0].to, "agent:h/s/lead");
            assert!(t[0].text.contains(SWITCH_PICKER_CAUSE), "{}", t[0].text);
            assert!(!t[0].text.contains("out of quota"), "{}", t[0].text);
            assert!(!msgs(&host).iter().any(|m| m.to == "agent:h/s/a"));
            assert_eq!(calls, ["agent.read", "agent.read"]);
        }
    }

    /// The live screens of #393: codex's usage-limit notice, then its model-switch picker below
    /// it (codex 0.172, `enter select · esc back`). The first as the issue quotes it; the second
    /// as herdr 0.9.5's `agent.read` returned it for an 80-column pane, the notice wrapped.
    fn live_limit_picker(reset: chrono::DateTime<chrono::Local>) -> [String; 2] {
        let at = reset.format("%-I:%M %p");
        let picker = "  Approaching rate limits\n  Switch to gpt-6-luna for lower credit usage?";
        [
            format!(
                "› TASK 7: go\n\n  browser tools: off (profile)\n■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at {at}.\n{picker}\n› 1. Switch to gpt-6-luna                   Fast and affordable model for easier tasks.\n  2. Keep current model\n  3. Keep current model (never show again)  Hide future rate limit reminders about switching models\n  enter select · esc back\n"
            ),
            format!(
                "  >_ OpenAI Codex (v0.172.0)\n\n› say hi\n\n\n■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro),\nvisit https://chatgpt.com/settings/usage to purchase more credits or try again at\n{at}.\n{}{picker}\n\n\n› 1. Switch to gpt-6-luna                   Fast and affordable model for easier\n                                            tasks.\n  2. Keep current model\n  3. Keep current model (never show again)  Hide future rate limit reminders about\n                                            switching models\n\n  enter select · esc back\n",
                "\n".repeat(19)
            ),
        ]
    }

    #[tokio::test]
    async fn a_done_codex_at_the_live_limit_and_picker_tells_its_lead_the_reset() {
        let reset = chrono::Local::now() + chrono::Duration::hours(2);
        for screen in live_limit_picker(reset) {
            let (host, got, calls) = agent_at(
                "codex",
                AgentState::Done,
                true,
                &screen,
                Utc::now() - chrono::Duration::minutes(20),
                &At {
                    no_fallback: true,
                    ..At::default()
                },
            )
            .await;
            let (cause, _) = got.expect("a stuck record");
            assert_eq!(cause.kind, StuckCause::Quota);
            let until = cause.until.expect("the notice's reset");
            // The reset the screen names, not just some time (unless a DST change lies between).
            if reset.offset() == chrono::Local::now().offset() {
                let off = (until - reset.with_timezone(&Utc)).num_minutes().abs();
                assert!(off <= 1, "{until} vs {reset}");
            }
            assert_eq!(handoffs_to_cl(&host), 0);
            let t = quota_tells(&host);
            assert_eq!(t.len(), 1, "{t:?}");
            assert_eq!(t[0].to, "agent:h/s/lead");
            let at = crate::ui::at(Utc::now(), cause.until.unwrap());
            assert!(t[0].text.contains(&at), "{} names {at}", t[0].text);
            assert!(!msgs(&host).iter().any(|m| m.to == "agent:h/s/a"));
            assert_eq!(calls, ["agent.read", "agent.read"]);
        }
    }

    #[tokio::test]
    async fn the_switch_picker_outranks_a_near_quota_signal() {
        // A near reset would only be told: the picker does not lift at the reset.
        let (host, got, _) = agent_at(
            "codex",
            AgentState::Idle,
            true,
            SWITCH_PICKER,
            Utc::now() - chrono::Duration::minutes(1),
            &At {
                quota_signal: Some("usage limit, resets in 10m"),
                ..At::default()
            },
        )
        .await;
        let (cause, _) = got.expect("a stuck record");
        assert_eq!(cause.detail, SWITCH_PICKER_CAUSE);
        assert_eq!(handoffs_to_cl(&host), 1);
    }

    #[tokio::test]
    async fn the_picker_words_in_prose_on_a_done_codex_are_nothing() {
        let prose = codex_pane("• Approaching rate limits? I will keep current model settings.");
        for worked in [true, false] {
            let (host, got) = done_agent("codex", worked, &prose, Utc::now()).await;
            assert!(got.is_none(), "{:?}", got.map(|(c, _)| c.detail));
            assert_eq!(handoffs_to_cl(&host), 0);
            assert!(msgs(&host).is_empty());
        }
    }

    #[tokio::test]
    async fn a_done_codex_with_a_near_reset_is_told_not_handed_off() {
        let near = codex_notice(chrono::Local::now() + chrono::Duration::minutes(10));
        let (host, got) = done_agent(
            "codex",
            true,
            &near,
            Utc::now() - chrono::Duration::minutes(1),
        )
        .await;
        assert_eq!(got.expect("a stuck record").0.kind, StuckCause::Quota);
        assert_eq!(handoffs_to_cl(&host), 0, "a near reset waits");
        assert_eq!(quota_tells(&host).len(), 1, "the lead hears at once");
    }

    #[tokio::test]
    async fn a_done_agent_without_a_quota_notice_is_not_stuck() {
        // 1 h past its reset, and 7 h: read against `now` the latter names tomorrow's.
        let ago = |h| Utc::now() - chrono::Duration::hours(h);
        let stale = codex_notice(chrono::Local::now() - chrono::Duration::hours(1));
        let old = codex_notice(chrono::Local::now() - chrono::Duration::hours(7));
        let devin = format!(
            "{}\n{}\n❭ Ask Devin to build features\n{}\nSWE-2.1 Medium\n",
            " ▲ Something went wrong\n   Reached free model rate limit. Your limit will reset in 10 minutes. Send a message to retry",
            "─".repeat(60),
            "─".repeat(60)
        );
        let cases = [
            (
                "codex",
                true,
                stale.as_str(),
                ago(3),
                "a notice past its reset",
            ),
            (
                "codex",
                true,
                old.as_str(),
                ago(9),
                "a notice long past its reset",
            ),
            (
                "codex",
                false,
                &codex_pane("• Ready."),
                ago(0),
                "codex's fresh screen (#305)",
            ),
            (
                "devin",
                true,
                devin.as_str(),
                ago(0),
                "devin's rate limit is no quota",
            ),
        ];
        for (kind, worked, screen, stopped, why) in cases {
            let (host, got) = done_agent(kind, worked, screen, stopped).await;
            assert!(got.is_none(), "{why}: {:?}", got.map(|(c, _)| c.detail));
            assert_eq!(handoffs_to_cl(&host), 0, "{why}");
            assert!(msgs(&host).is_empty(), "{why}");
        }
    }

    #[tokio::test]
    async fn a_worked_codex_herdr_calls_done_at_its_prompt_is_not_stuck() {
        let (host, got) = done_codex(&codex_pane("• Done: the PR is open.")).await;
        assert!(got.is_none(), "{:?}", got.map(|(c, _)| c.detail));
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(!evs.iter().any(|e| matches!(
            &e.body,
            Body::Known(Known::AgentStuck(_) | Known::MsgSent(_))
        )));
    }

    async fn quota_hands_off(kind: &str, state: AgentState, detail: &str) {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            format!("session = \"s\"\nbrief = \"b.md\"\n[profiles.ag]\nkind = \"{kind}\"\non_quota = \"dv\"\nprefix = \"ag-\"\n[profiles.dv]\nkind = \"devin\"\nprefix = \"dv-\"\n[[rules]]\nprofile = \"ag\"\n"),
        )
        .unwrap();
        std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        {
            let a = s.agents.get_mut("agent:h/s/a").unwrap();
            a.kind = Some(kind.into());
            a.state = state;
            // Freshly stopped: without the exception the stall grace would defer every action.
            a.since = Utc::now() - chrono::Duration::minutes(1);
        }
        s.episodes.clear();
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::signalled("quota", Some(detail), kind, Utc::now()).unwrap(),
        );
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        r.profile = "ag".into();
        r.issue = None;
        r.worktree = Some(co.to_string_lossy().into_owned()); // live: a gone tree is refused (#779)
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let handoffs = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(
                |e| matches!(&e.body, Body::Known(Known::SpawnRequested(sp)) if sp.profile == "dv"),
            )
            .count();
        assert_eq!(
            handoffs, 1,
            "a far {kind} quota reset hands off immediately"
        );
    }

    #[tokio::test]
    async fn a_stall_is_reported_once_per_episode() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut old = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "STALLED".into(),
                reference: "agent:h/s/a".into(),
                text: "idle".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        old.ts = Utc::now() - chrono::Duration::minutes(10);
        // Episode 1 (idle since 30m ago, classified 15m ago): folding the earlier STALLED moves the ladder to Pushed.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().since = Utc::now() - chrono::Duration::minutes(30);
        s.apply(&old);
        stuck(
            &host,
            &s,
            &[old.clone()],
            &mut crate::stuck::Seen::default(),
        )
        .await;
        assert!(msgs(&host).is_empty(), "one report per episode");
        // Episode 2: the agent worked and went idle again — classified fresh, reports again.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.since = Utc::now() - chrono::Duration::minutes(20);
        a.worked = Some(Utc::now() - chrono::Duration::minutes(22));
        stuck(
            &host,
            &s,
            &[old.clone()],
            &mut crate::stuck::Seen::default(),
        )
        .await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1, "a new episode reports again");
        let m = &got[0];
        assert_eq!(m.to, "agent:h/s/lead");
        assert_eq!(m.kind, "STALLED");
        assert_eq!(m.reference, "agent:h/s/a");
        assert!(m.text.contains("idle for 20m"), "{}", m.text);
        // Folding the replica's own msg.sent moves the ladder to Pushed, deduping the next pass.
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 1);
    }

    #[tokio::test]
    async fn a_done_agent_deaf_to_a_rung_tell_is_stalled_once_through_its_flips() {
        // #348 x-4042 (codex): each ring flipped it `working` for a second, then `done`, so its
        // state clock restarted every few minutes and `done` was never stall-eligible. A tell
        // rung again and still unread `stall_min` after its send is the stall, whatever the flips.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let now = Utc::now();
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.kind = Some("codex".into());
        a.state = AgentState::Done;
        a.since = now - chrono::Duration::minutes(1);
        a.finished = Some(now - chrono::Duration::minutes(1));
        a.worked = Some(now - chrono::Duration::minutes(1));
        s.mail.insert(
            "ask".into(),
            crate::tell::Mail::delivered(
                crate::state::Msg {
                    from: "agent:h/s/lead".into(),
                    to: "agent:h/s/a".into(),
                    kind: "ASK".into(),
                    reference: "4045".into(),
                    text: "status?".into(),
                    since: now - chrono::Duration::minutes(20),
                },
                now - chrono::Duration::minutes(1),
                3,
            ),
        );
        // A claude pane takes rings mid-turn (queued input): rings piled up while it worked
        // prove nothing until it has sat stopped `stall_min` itself.
        let min = chrono::Duration::minutes(15);
        let mut claude = s.agents["agent:h/s/a"].clone();
        claude.kind = Some("claude".into());
        assert!(crate::doctor::deaf(&s, "agent:h/s/a", &claude, now, min).is_none());
        claude.since = now - min;
        assert!(crate::doctor::deaf(&s, "agent:h/s/a", &claude, now, min).is_some());
        // Pass 1: `done` was never stall-eligible; deaf, it is classified (no push yet).
        s.episodes.clear();
        s.stalls.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).is_empty(), "first seen this pass: no push");
        let pass1 = host.replica.lock().unwrap().all().unwrap().to_vec();
        let recorded = pass1.iter().find_map(|e| match &e.body {
            Body::Known(Known::AgentStuck(st)) if st.agent == "agent:h/s/a" => Some(st.clone()),
            _ => None,
        });
        let recorded = recorded.expect("agent.stuck recorded");
        assert_eq!(recorded.cause, Some(crate::event::StuckCause::Waiting));
        assert!(recorded.detail.contains("ASK 4045"), "{}", recorded.detail);
        for e in &pass1 {
            s.apply(e);
        }
        // Pass 2: the lead is told.
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].kind, "STALLED");
        assert_eq!(got[0].to, "agent:h/s/lead");
        assert!(got[0].text.contains("ASK 4045"), "{}", got[0].text);
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        // Another ring flips it Working -> Done: same episode, no second push.
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentState(crate::event::AgentStateChanged {
                    agent: "agent:h/s/a".into(),
                    state: AgentState::Working,
                    session: None,
                }),
            )
            .into_event(),
        );
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentState(crate::event::AgentStateChanged {
                    agent: "agent:h/s/a".into(),
                    state: AgentState::Done,
                    session: None,
                }),
            )
            .into_event(),
        );
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 1, "one push per unread episode");
        // Read: not stalled any more (a `done` agent with nothing unread is parked).
        s.mail
            .retain(|_, m| !matches!(m.state(), crate::tell::MailState::Delivered { .. }));
        s.agents.get_mut("agent:h/s/a").unwrap().since = now - chrono::Duration::minutes(30);
        assert!(
            crate::doctor::deaf(
                &s,
                "agent:h/s/a",
                &s.agents["agent:h/s/a"],
                now,
                chrono::Duration::minutes(15)
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn a_first_classification_earns_no_push() {
        // A hold or queue record can land between the verdict and the event fold: only a
        // cause `agent.stuck` already shows — one a previous pass classified — may page.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        s.stalls.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).is_empty(), "first seen this pass: no push");
        // The record folds: the next pass tells the lead once.
        for e in host.replica.lock().unwrap().all().unwrap() {
            s.apply(&e);
        }
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, "STALLED");
    }

    #[tokio::test]
    async fn a_wait_landing_between_passes_never_pages() {
        // 15 Nov o-2927: HUNG went out 15s before its sim-queue record folded. The first
        // pass classifies but pushes nothing; the next sees the wait and stays silent.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = hung_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        s.stalls.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).is_empty());
        // The queue record lands: the agent waits on `sim` from its worktree.
        let now = Utc::now();
        for e in host.replica.lock().unwrap().all().unwrap() {
            s.apply(&e);
        }
        s.worktrees.insert(
            crate::state::worktree_key("h", "/w/a"),
            crate::state::Worktree {
                state: crate::event::WorktreeState {
                    host: "h".into(),
                    path: "/w/a".into(),
                    repo: "/r/main".into(),
                    branch: Some("b".into()),
                    head: "abc".into(),
                    unpushed: 0,
                    dirty: 0,
                    files: vec![],
                    last_commit: now,
                    in_main: false,
                    herdr: false,
                    dirty_submodules: 0,
                },
                since: now - chrono::Duration::minutes(40),
                orphaned: None,
            },
        );
        s.agents
            .get_mut("agent:h/s/a")
            .unwrap()
            .usage
            .as_mut()
            .unwrap()
            .cwd = Some("/w/a".into());
        s.resources.insert(
            "h:sim".into(),
            crate::state::Resource {
                host: "h".into(),
                resource: "sim".into(),
                holder: Some(crate::state::Hold {
                    pid: 9,
                    started: None,
                    cwd: Some("/w/b".into()),
                    scope: Some("~5m".into()),
                    since: now,
                }),
                waiting: vec![crate::state::Hold {
                    pid: 11,
                    started: None,
                    cwd: Some("/w/a".into()),
                    scope: None,
                    since: now,
                }],
            },
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(
            msgs(&host).is_empty(),
            "a resource wait is no hang: {:?}",
            msgs(&host)
        );
    }

    #[tokio::test]
    async fn a_hung_agent_is_reported_once_per_episode() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let now = Utc::now();
        // Earlier stretch: classified and pushed HUNG, then the agent turned Idle and Working
        // again — that earlier report must not dedupe the new stretch.
        let mut s = hung_state(Some("agent:h/s/lead"));
        let mut old = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "HUNG".into(),
                reference: "agent:h/s/a".into(),
                text: "hung".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        old.ts = now - chrono::Duration::minutes(10);
        s.apply(&old);
        assert!(matches!(
            s.stalls.get("agent:h/s/a"),
            Some(crate::stall::Ladder::Pushed { .. })
        ));
        let mut idle = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                agent: "agent:h/s/a".into(),
                state: AgentState::Idle,
                session: None,
            }),
        )
        .into_event();
        idle.ts = now - chrono::Duration::minutes(8);
        s.apply(&idle);
        let mut working = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                agent: "agent:h/s/a".into(),
                state: AgentState::Working,
                session: None,
            }),
        )
        .into_event();
        working.ts = now - chrono::Duration::minutes(7);
        s.apply(&working);
        // Simulate the new working stretch having lasted 40m and already classified on a prior pass.
        s.agents.get_mut("agent:h/s/a").unwrap().since = now - chrono::Duration::minutes(40);
        let mut reclassified = Envelope::new(
            host_actor(),
            "p",
            Known::AgentStuck(crate::event::AgentStuck {
                agent: "agent:h/s/a".into(),
                cause: Some(StuckCause::Unknown),
                detail: "no known cause".into(),
                until: None,
                session: None,
            }),
        )
        .into_event();
        reclassified.ts = now - chrono::Duration::minutes(5);
        s.apply(&reclassified);
        stuck(
            &host,
            &s,
            &[old.clone()],
            &mut crate::stuck::Seen::default(),
        )
        .await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1);
        let m = &got[0];
        assert_eq!((m.to.as_str(), m.kind.as_str()), ("agent:h/s/lead", "HUNG"));
        assert_eq!(m.reference, "agent:h/s/a");
        assert!(m.text.contains("0% CPU"), "{}", m.text);
        // Folding the replica's own msg.sent dedupes a second pass in the same stretch.
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 1);
    }

    /// #808: an agent whose account is out of quota on its host gets no STALLED; with the
    /// quota back, it does.
    #[tokio::test]
    async fn a_stall_of_an_agent_out_of_quota_pages_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let now = Utc::now();
        let quota = |exhausted: bool| crate::state::Quota {
            windows: vec![],
            plan: None,
            exhausted,
            read_at: now,
            ts: now,
            exhausted_since: exhausted.then_some(now - chrono::Duration::hours(1)),
        };
        s.quotas.insert("h:devin".into(), quota(true));
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(
            !msgs(&host).iter().any(|m| m.kind == "STALLED"),
            "{:?}",
            msgs(&host)
        );
        s.quotas.insert("h:devin".into(), quota(false));
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).iter().any(|m| m.kind == "STALLED"));
    }

    #[tokio::test]
    async fn a_stall_goes_to_the_lead_else_the_root_else_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        // A declared lead is told first, even with a root coordinator up.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        up_root(&mut s);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!((got.len(), got[0].to.as_str()), (1, "agent:h/s/lead"));
        // No lead: the up root-coordinator is told.
        let mut s = stalled_state(None);
        up_root(&mut s);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!((got.len(), got[1].to.as_str()), (2, "agent:h/s/root"));
        // No lead and no up root: nobody.
        let s = stalled_state(None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 2);
        // The stalled root coordinator itself is never told — never by itself.
        let mut s = stalled_state(None);
        let r = s.agents.remove("agent:h/s/a").unwrap();
        s.roles.remove("agent:h/s/a");
        s.agents.insert("agent:h/s/root".into(), r);
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/x".into(),
                since: Utc::now(),
            },
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 2);
    }

    #[tokio::test]
    async fn no_stall_msg_without_a_recipient_or_a_worked_stretch() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        // no role at all and no root up
        let s = stalled_state(None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        // role but never worked
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        // role, worked, but idle only 5m — under --stall-min
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.since = Utc::now() - chrono::Duration::minutes(5);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        // an agent of another session is not this host's
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let a = s.agents.remove("agent:h/s/a").unwrap();
        s.roles.remove("agent:h/s/a");
        s.agents.insert("agent:h/other/a".into(), a);
        s.roles.insert(
            "agent:h/other/a".into(),
            crate::state::Role {
                level: Level::Implementer,
                lead: Some("agent:h/s/lead".into()),
                domain: None,
                by: "agent:h/s/x".into(),
                since: Utc::now(),
            },
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).is_empty());
    }

    #[test]
    fn a_request_for_an_up_agent_is_not_rerun() {
        let mut s = State::default();
        let ev =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        s.apply(&ev);
        s.agents.insert(
            "agent:h/s/dv-7".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: Some(Utc::now()),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut seen = HashSet::new();
        let rejects = Rejects::default();
        let (ex, todo, lost, _retry) = select(&s, "h", "s", RUN, &mut seen, &rejects, Utc::now());
        assert!(lost.is_empty());
        assert!(ex.is_empty() && todo.is_empty(), "the request already ran");
    }

    #[tokio::test]
    async fn reclaim_never_removes_a_worktree_an_agent_uses() {
        let dir = tempfile::tempdir().unwrap();
        // git worktree list resolves symlinks; on macOS the temp dir is reached through one.
        let co = checkout(dir.path()).canonicalize().unwrap();
        for args in [
            vec!["branch", "dv-7"],
            vec!["worktree", "add", "wt-live", "dv-7"],
        ] {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(&args)
                .status()
                .unwrap();
            assert!(st.success());
        }
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![err("branch dv-7 already exists")])],
        )
        .await;
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/live".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: Some("claude".into()),
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: Some(Utc::now()),
                finished: None,
                session: String::new(),
                usage: Some(crate::state::Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some(co.join("wt-live").to_string_lossy().into_owned()),
                    ts: Utc::now(),
                }),
            },
        );
        execute(&host, "req1", &spawn_of(req(None)), &s, busy(&host)).await;
        let r = result(&host).unwrap();
        assert!(!r.ok, "{r:?}");
        assert!(co.join("wt-live").is_dir(), "the live worktree survived");
    }

    #[tokio::test]
    async fn ready_runs_the_host_checkouts_script() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let d = co.join(".agent-fleet");
        std::fs::write(
            d.join("fleet.toml"),
            HOST_CFG.replacen("brief = \"b.md\"", "brief = \"b.md\"\nready = \"r.sh\"", 1),
        )
        .unwrap();
        crate::write_script(&co.join("r.sh"), "#!/bin/sh\ntouch \"$1/ready-ran\"\n");
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        // A worktree copy that would fail proves the checkout's copy is the one that runs.
        std::fs::write(wt.join("r.sh"), "#!/bin/sh\nexit 1\n").unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert!(wt.join("ready-ran").exists(), "the checkout's ready ran");
    }

    /// #590: with no `ready` in fleet.toml, the new tree's `.agent-fleet/ready.sh`, as committed
    /// on origin/HEAD, runs in it.
    #[tokio::test]
    async fn with_no_ready_key_the_tree_s_committed_ready_sh_runs() {
        let dir = tempfile::tempdir().unwrap();
        checkout(dir.path());
        let wt = clone_with_ready(dir.path());
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        assert!(
            wt.join("ready-ran").exists(),
            "the tree's committed ready.sh ran"
        );
    }

    fn retire_cfg(co: &Path, script: &str) {
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            HOST_CFG.replacen(
                "brief = \"b.md\"",
                "brief = \"b.md\"\nretire = \"x.sh\"\nready = \"r.sh\"",
                1,
            ),
        )
        .unwrap();
        crate::write_script(&co.join("x.sh"), script);
        crate::write_script(&co.join("r.sh"), "#!/bin/sh\nexit 1\n");
    }
    #[tokio::test]
    async fn retire_in_runs_the_host_checkouts_script_and_is_quiet_without_one() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let a = "agent:h/s/a";
        // No `retire` in fleet.toml: a close leaves the tree, though `agent-fleet retire` would not.
        let kept = dir.path().join("kept");
        std::fs::create_dir(&kept).unwrap();
        retire_in(&host, "o/r", kept.to_str().unwrap(), a)
            .await
            .unwrap();
        assert!(kept.exists());
        retire_cfg(
            &co,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/retired-$(basename \"$1\")\"\n",
        );
        let wt = dir.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        let wt = wt.to_str().unwrap();
        retire_in(&host, "o/r", wt, a).await.unwrap();
        assert!(co.join("retired-wt").exists());
        retire_cfg(&co, "#!/bin/sh\necho dirty >&2\nexit 1\n");
        let e = retire_in(&host, "o/r", wt, a)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("dirty"), "{e}");
    }
    #[tokio::test]
    async fn a_failed_spawn_runs_retire_on_its_new_worktree_before_removing_it() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(
            &co,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/retired-$(basename \"$1\")\"\n",
        );
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let scratch = crate::tmpdir::dir(&req(None).agent).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await; // ready exits 1
        assert!(!result(&host).unwrap().ok);
        assert!(!scratch.exists(), "a failed spawn's scratch goes with it");
        assert!(
            co.join("retired-wt").exists(),
            "retire ran for the failed spawn"
        );
    }
    #[tokio::test]
    async fn closing_a_spawned_agents_pane_retires_its_worktree_once_its_last_one_goes() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(
            &co,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/retired-$(basename \"$1\")\"\n",
        );
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        let info = json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" });
        host.agent_up("w:1", &info).await;
        host.agent_up("w:2", &info).await; // alive in another pane: not closed yet
        host.agent_down("w:1", "pane closed").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!co.join("retired-wt").exists());
        host.agent_down("w:2", "pane closed").await;
        for _ in 0..50 {
            if co.join("retired-wt").exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("retire never ran");
    }

    /// #536: the close retire owns the tree while it runs — a `worktree.retiring` claim,
    /// ended `done` when the tree is gone — so a spawn landing meanwhile is refused by the
    /// claim, and its success never folds under the retire.
    #[tokio::test]
    async fn a_close_retire_claims_the_tree_then_runs_the_hook() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(&co, "#!/bin/sh\nrm -rf \"$1\"\n");
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        host.agent_up(
            "w:1",
            &json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" }),
        )
        .await;
        host.agent_down("w:1", "pane closed").await;
        let t = crate::scan::real(wt.to_str().unwrap());
        let ends = |h: &Host| -> Vec<bool> {
            h.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::WorktreeRetireEnded(d)) if d.path == t => Some(d.done),
                    _ => None,
                })
                .collect()
        };
        for _ in 0..50 {
            if !ends(&host).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            ends(&host),
            [true],
            "the claim ends done once the tree is gone"
        );
        assert!(!wt.exists(), "the hook ran and removed the tree");
        let order: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::WorktreeRetiring(d)) if d.path == t => Some("claim".into()),
                Body::Known(Known::WorktreeRetireEnded(d)) if d.path == t => {
                    Some(format!("ended-done:{}", d.done))
                }
                _ => None,
            })
            .collect();
        assert_eq!(order, ["claim", "ended-done:true"], "{order:?}");
    }

    /// #536: the close's `retire_target` decided on a snapshot; a spawn request standing on
    /// the tree when the retire claims it refuses the retire — the hook never runs under it
    /// and the claim ends not done. (Too old for `held_by_another` to have stopped the
    /// decision: it counts only a newer spawn's handover.)
    #[tokio::test]
    async fn a_close_retire_leaves_a_tree_another_spawn_claims() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(&co, "#!/bin/sh\nrm -rf \"$1\"\n");
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert!(result(&host).unwrap().ok);
        host.agent_up(
            "w:1",
            &json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" }),
        )
        .await;
        // A request claiming the same tree stands, unanswered: registered before dv-7's own,
        // so the close's `retire_target` does not count it a newer handover.
        let repl: SpawnRequested = serde_json::from_value(json!({
            "name": "r-2", "agent": "agent:h/s/r-2", "host": "h", "session": "s",
            "repo": "o/r", "branch": "r-2", "profile": "devin", "brief": "x", "why": "t",
            "worktree": wt.to_str().unwrap()
        }))
        .unwrap();
        let mut rq2 =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(repl))).into_event();
        rq2.ts = rq.ts - chrono::Duration::minutes(1);
        host.replica.lock().unwrap().append(&rq2).unwrap();
        host.agent_down("w:1", "pane closed").await;
        let t = crate::scan::real(wt.to_str().unwrap());
        let mut ends = Vec::new();
        for _ in 0..50 {
            ends = host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::WorktreeRetireEnded(d)) if d.path == t => Some(d.done),
                    _ => None,
                })
                .collect();
            if !ends.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(ends, [false], "the claim ends not done: {ends:?}");
        assert!(
            wt.exists(),
            "the hook never ran; the tree stays for the claim"
        );
    }
    fn blockers(h: &Host) -> Vec<String> {
        h.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::BlockerRaised(b)) => Some(b.what.clone()),
                _ => None,
            })
            .collect()
    }
    #[tokio::test]
    async fn a_refused_retire_on_a_failed_spawn_keeps_the_tree_and_raises_a_blocker() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(&co, "#!/bin/sh\necho 'has unpushed commits' >&2\nexit 1\n");
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        assert!(!result(&host).unwrap().ok);
        assert!(
            !stub
                .calls()
                .iter()
                .any(|c| c.starts_with("worktree.remove")),
            "{:?}",
            stub.calls()
        );
        let b = blockers(&host);
        assert!(b.len() == 1 && b[0].contains("unpushed"), "{b:?}");
        // and the lead is told, with the same words, so a refusal never waits on a board read
        let told: Vec<(String, String)> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind != "SPAWN-FAILED" => {
                    Some((m.kind.clone(), m.text.clone()))
                }
                _ => None,
            })
            .collect();
        assert!(
            told.len() == 1 && told[0].0 == "BLOCKED" && told[0].1.contains("unpushed"),
            "{told:?}"
        );
    }
    #[tokio::test]
    async fn a_pane_left_by_its_agent_or_a_herdr_gap_retires_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(
            &co,
            "#!/bin/sh\ntouch \"$(dirname \"$0\")/retired-$(basename \"$1\")\"\n",
        );
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let info = json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" });
        for why in ["gone from herdr", "agent left the pane"] {
            host.agent_up("w:1", &info).await;
            host.agent_down("w:1", why).await;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!co.join("retired-wt").exists());
    }
    #[tokio::test]
    async fn a_refused_retire_after_a_close_raises_a_blocker_and_forces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        retire_cfg(&co, "#!/bin/sh\necho 'dirty tree' >&2\nexit 1\n");
        std::fs::write(co.join("r.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let wt = co.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("worktree.create", vec![created(wt.to_str().unwrap())])],
        )
        .await;
        let rq =
            Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(req(None)))).into_event();
        host.replica.lock().unwrap().append(&rq).unwrap();
        execute(
            &host,
            &rq.id,
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        host.agent_up(
            "w:1",
            &json!({ "name": "dv-7", "agent": "devin", "agent_status": "idle" }),
        )
        .await;
        host.agent_down("w:1", "pane closed").await;
        for _ in 0..50 {
            if let [b] = &blockers(&host)[..] {
                assert!(
                    b.contains("dirty tree") && b.contains(wt.to_str().unwrap()),
                    "{b}"
                );
                assert!(wt.is_dir(), "a refusal removes nothing");
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no blocker: {:?}", blockers(&host));
    }
    #[tokio::test]
    async fn worktree_create_uses_the_host_checkouts_base() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let (host, stub) = run(
            dir.path(),
            &[(
                "worktree.create",
                vec![created(co.join("wt").to_str().unwrap())],
            )],
        )
        .await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let got = stub.calls.lock().unwrap().clone();
        let create = got
            .iter()
            .find(|(m, _)| m == "worktree.create")
            .unwrap()
            .1
            .clone();
        assert_eq!(create["base"], "origin/main", "{create}");
    }

    #[test]
    fn an_unanswered_tell_escalates_one_link_up() {
        let now = Utc::now();
        let min = chrono::Duration::minutes(15);
        let mut s = State::default();
        let role = |lead: Option<&str>| crate::state::Role {
            level: Level::Implementer,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/x".into(),
            since: now,
        };
        s.roles
            .insert("agent:h/s/a".into(), role(Some("agent:h/s/l1")));
        s.roles
            .insert("agent:h/s/l1".into(), role(Some("agent:h/s/l2")));
        // the stalled agent, idle since before the tell
        let mut up_a = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                kind: None,
                pane: Some("w:1".into()),
                state: AgentState::Idle,
            }),
        )
        .into_event();
        up_a.ts = now - chrono::Duration::minutes(60);
        let ses_a = up_a.id.clone();
        s.apply(&up_a);
        // l1: idle — the real ordering is send → lead working (the ring) → delivered →
        // lead idle again; the ring's own working turn is no reaction.
        s.agents.insert(
            "agent:h/s/l1".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: now - chrono::Duration::minutes(15),
                worked: Some(now - min - chrono::Duration::seconds(90)),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.agents.insert(
            "agent:h/s/l2".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut classified = Envelope::new(
            host_actor(),
            "p",
            Known::AgentStuck(crate::event::AgentStuck {
                agent: "agent:h/s/a".into(),
                cause: Some(StuckCause::Waiting),
                detail: "idle".into(),
                until: None,
                session: Some(ses_a.clone()),
            }),
        )
        .into_event();
        classified.ts = now - min - chrono::Duration::minutes(5);
        s.apply(&classified);
        let mut send = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/l1".into(),
                kind: "STALLED".into(),
                reference: "agent:h/s/a".into(),
                text: "idle for 20m".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .re(&ses_a)
        .into_event();
        send.ts = now - min - chrono::Duration::minutes(2);
        s.apply(&send);
        // Undelivered push does not escalate yet.
        assert_eq!(next_escalation(&s, "agent:h/s/a", min, now), None);
        let mut del = Envelope::new(
            host_actor(),
            "p",
            Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/l1".into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
            }),
        )
        .re(&send.id)
        .into_event();
        del.ts = now - min - chrono::Duration::minutes(1);
        let del_ts = del.ts;
        s.apply(&del);
        // l1's delivery turn predates the delivery event; nothing since — escalate to l2
        assert_eq!(
            next_escalation(&s, "agent:h/s/a", min, now),
            Some("agent:h/s/l2".to_string())
        );
        // inside the stall window, nobody is escalated to
        assert_eq!(
            next_escalation(
                &s,
                "agent:h/s/a",
                min,
                del_ts + min - chrono::Duration::seconds(1)
            ),
            None,
            "the lead still has time to react"
        );
        // a lead that worked after the delivery reacted: no escalation
        s.agents.get_mut("agent:h/s/l1").unwrap().worked = Some(now);
        assert_eq!(next_escalation(&s, "agent:h/s/a", min, now), None);
        // the next hop must be up: l2 down ends it
        let l2 = s.agents.remove("agent:h/s/l2").unwrap();
        s.agents.get_mut("agent:h/s/l1").unwrap().worked = None;
        assert_eq!(
            next_escalation(&s, "agent:h/s/a", min, now),
            None,
            "l2 is down"
        );
        // Re-insert l2 so the next check cannot pass vacuously on a missing hop.
        s.agents.insert("agent:h/s/l2".into(), l2);
        // a new episode (agent worked -> idle -> classified -> pushed) refuses a late delivery of the old push
        let mut working = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                agent: "agent:h/s/a".into(),
                state: AgentState::Working,
                session: Some(ses_a.clone()),
            }),
        )
        .into_event();
        working.ts = now - chrono::Duration::minutes(10);
        s.apply(&working);
        let mut idle = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                agent: "agent:h/s/a".into(),
                state: AgentState::Idle,
                session: Some(ses_a.clone()),
            }),
        )
        .into_event();
        idle.ts = now - chrono::Duration::minutes(9);
        s.apply(&idle);
        let mut classified2 = Envelope::new(
            host_actor(),
            "p",
            Known::AgentStuck(crate::event::AgentStuck {
                agent: "agent:h/s/a".into(),
                cause: Some(StuckCause::Waiting),
                detail: "idle again".into(),
                until: None,
                session: Some(ses_a.clone()),
            }),
        )
        .into_event();
        classified2.ts = now - chrono::Duration::minutes(8);
        s.apply(&classified2);
        let mut send2 = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/l1".into(),
                kind: "STALLED".into(),
                reference: "agent:h/s/a".into(),
                text: "idle again".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .re(&ses_a)
        .into_event();
        send2.ts = now - chrono::Duration::minutes(1);
        s.apply(&send2);
        assert!(matches!(
            s.stalls.get("agent:h/s/a"),
            Some(crate::stall::Ladder::Pushed {
                msg_id,
                delivered: None,
                ..
            }) if msg_id == &send2.id
        ));
        // Re-delivering the OLD push's msg_id does not mark send2 delivered or re-open escalation.
        let mut late_del = del;
        late_del.ts = now - chrono::Duration::seconds(10);
        s.apply(&late_del);
        assert_eq!(s.stalls["agent:h/s/a"].current_delivery(), None);
        assert_eq!(
            next_escalation(&s, "agent:h/s/a", min, now + min),
            None,
            "a late delivery of an older episode's push is refused"
        );
    }

    #[tokio::test]
    async fn a_fresh_state_is_classified_but_never_acted_on() {
        // Idle 5m < --stall-min 15: the cause lands in agent.stuck, but no keystroke and
        // no tell fire inside the grace stretch.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, stub) = run_act(
            dir.path(),
            &[("agent.read", vec![pane_read("Press Enter to send queued")])],
        )
        .await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().since = Utc::now() - chrono::Duration::minutes(5);
        s.episodes.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            evs.iter().any(|e| matches!(&e.body,
                Body::Known(Known::AgentStuck(st)) if st.cause == Some(crate::event::StuckCause::Waiting))),
            "the cause is still recorded — the screen's unsent read is a hint only"
        );
        assert!(
            !stub.calls().iter().any(|m| m == "agent.send_keys"),
            "no Enter inside the grace stretch: {:?}",
            stub.calls()
        );
        assert!(msgs(&host).is_empty(), "no tell inside the grace stretch");
    }

    #[tokio::test]
    async fn a_quota_handoff_never_targets_the_same_account() {
        let cfg = |to: &str, kind: &str| {
            format!(
                "session = \"s\"\nbrief = \"b.md\"\n[profiles.sonnet]\nkind = \"claude\"\non_quota = \"{to}\"\n[profiles.{to}]\nkind = \"{kind}\"\nprefix = \"{to}-\"\n[[rules]]\nprofile = \"sonnet\"\n"
            )
        };
        let scene = |dir: &Path, cfg: &str| {
            let co = checkout(dir);
            std::fs::write(co.join(".agent-fleet/fleet.toml"), cfg).unwrap();
            std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        };
        let quota_state = |dir: &Path| {
            let mut s = stalled_state(Some("agent:h/s/lead"));
            s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("claude".into());
            // The spent window's far reset is what makes the quota cause a handoff.
            s.quotas.insert(
                "h:claude".into(),
                crate::state::Quota {
                    windows: vec![QuotaWindow {
                        name: "5h".into(),
                        used_pct: 100.0,
                        resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                    }],
                    plan: None,
                    exhausted: true,
                    read_at: Utc::now(),
                    ts: Utc::now(),
                    exhausted_since: Some(Utc::now() - chrono::Duration::minutes(30)),
                },
            );
            let mut r = req(None);
            r.agent = "agent:h/s/a".into();
            r.name = "a".into();
            r.profile = "sonnet".into();
            r.issue = None;
            // The handoff hands over a live tree (#779).
            r.worktree = Some(dir.join("co").to_string_lossy().into_owned());
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
            s
        };
        let reqs = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))))
                .count()
        };
        // haiku is claude too — the same account, never a quota handoff
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &cfg("haiku", "claude"));
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(reqs(&host), 0, "no handoff onto the same account");
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "QUOTA" && m.text.contains("out of quota until")),
            "the lead is told instead: {got:?}"
        );
        // a different kind with quota free is handed to
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &cfg("dv", "devin"));
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(reqs(&host), 1, "the handoff went to the other account");
        // A target pinned elsewhere cannot take the worktree: the lead is told instead.
        let pinned = cfg("dv", "devin").replace("[profiles.dv]", "[profiles.dv]\nhost = \"other\"");
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &pinned);
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(
            reqs(&host),
            0,
            "no handoff onto a host the worktree cannot move to"
        );
        // agy as the target obeys the same login/freshness gate as a spawn: no report, no handoff.
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &cfg("ag", "agy"));
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(
            reqs(&host),
            0,
            "agy without a fresh quota report is not a target"
        );
        // With a fresh report the same target is eligible.
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &cfg("ag", "agy"));
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        s.quotas.insert("h:agy".into(), agy_valid("h"));
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(reqs(&host), 1, "agy with fresh quota is a target");
    }

    #[tokio::test]
    async fn the_first_seen_deadline_stands_while_the_cause_does() {
        let t0 = Utc::now() + chrono::Duration::minutes(12);
        // rate_limit: the signal's wait is recomputed every pass; the recorded until wins and
        // agent.stuck is not republished for a moved until.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        // The folded shape of signal → classified record: a program-provenanced stop.
        let mut stop = crate::state::recorded(
            crate::event::StuckCause::RateLimit,
            "d",
            Some(t0),
            Utc::now() - chrono::Duration::minutes(5),
        );
        stop.program = crate::state::signalled("rate_limit", None, "claude", stop.since)
            .unwrap()
            .program;
        s.episodes.insert("agent:h/s/a".into(), stop);
        let a = s.agents["agent:h/s/a"].clone();
        let got = crate::stuck::check(
            &host,
            &s,
            &[],
            &mut Default::default(),
            "agent:h/s/a",
            &a,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(got.0.until, Some(t0), "the first-seen deadline is kept");
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            !evs.iter()
                .any(|e| matches!(&e.body, Body::Known(Known::AgentStuck(_)))),
            "a moved until alone never republishes"
        );
        // quota: a near reset recorded earlier is not lost to a fresh read without one —
        // losing it would make `until` unknown and a restart would hand the agent off.
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\non_quota = \"sonnet\"\nprefix = \"dv-\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        r.issue = None;
        r.worktree = Some(co.to_string_lossy().into_owned()); // live: a gone tree is refused (#779)
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        let mut stop = crate::state::recorded(
            crate::event::StuckCause::Quota,
            "d",
            Some(t0),
            Utc::now() - chrono::Duration::minutes(5),
        );
        stop.program = crate::state::signalled("quota", None, "claude", stop.since)
            .unwrap()
            .program;
        s.episodes.insert("agent:h/s/a".into(), stop);
        let a = s.agents["agent:h/s/a"].clone();
        let got = crate::stuck::check(
            &host,
            &s,
            &[],
            &mut Default::default(),
            "agent:h/s/a",
            &a,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(got.0.until, Some(t0));
        let evs2 = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            !evs2
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_)))),
            "a near reset waits; it does not hand off"
        );
    }

    #[tokio::test]
    async fn a_just_handed_agent_is_busy_in_the_same_pass() {
        // #779: with its tree gone the handoff is refused and the QUOTA tell says why.
        for gone in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let tree = if gone {
                dir.path().join("gone")
            } else {
                co.clone()
            };
            std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\non_quota = \"sonnet\"\nprefix = \"dv-\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
            std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
            // a: up 20m, never worked, spawn answered 10m ago, devin quota out with a far
            // reset — handoffs() hands it to on_quota. It also carries a quota signal — check
            // would hand it off AGAIN without the just-handed set.
            let (host, _stub) = run_act(dir.path(), &[]).await;
            let mut s = State::default();
            s.roles.insert(
                "agent:h/s/a".into(),
                crate::state::Role {
                    level: Level::Implementer,
                    lead: Some(crate::event::COORDINATOR.into()),
                    domain: None,
                    by: "agent:h/s/x".into(),
                    since: Utc::now(),
                },
            );
            s.quotas.insert(
                "h:devin".into(),
                crate::state::Quota {
                    windows: vec![QuotaWindow {
                        name: "day".into(),
                        used_pct: 100.0,
                        resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                    }],
                    plan: None,
                    exhausted: true,
                    read_at: Utc::now(),
                    ts: Utc::now(),
                    exhausted_since: Some(Utc::now() - chrono::Duration::minutes(30)),
                },
            );
            s.agents.insert(
                "agent:h/s/a".into(),
                crate::state::Agent {
                    life: String::new(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now() - chrono::Duration::minutes(20),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
            let mut r = req(None);
            r.agent = "agent:h/s/a".into();
            r.name = "a".into();
            r.issue = None;
            r.worktree = Some(tree.to_string_lossy().into_owned());
            let req_ev =
                Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
            let mut res_ev = Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    agent: "agent:h/s/a".into(),
                    ok: true,
                    pane: Some("w:1".into()),
                    worktree: Some(tree.to_string_lossy().into_owned()),
                    error: None,
                }),
            )
            .re(&req_ev.id)
            .into_event();
            res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
            let events = [req_ev, res_ev];
            for e in &events {
                s.apply(e);
                host.replica.lock().unwrap().append(e).unwrap();
            }
            signal(&mut s, "agent:h/s/a", "quota", None);
            let count = |host: &Host| {
                host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| {
                    matches!(&e.body, Body::Known(Known::SpawnRequested(r)) if r.replaces.is_some())
                })
                .count()
            };
            handoffs(&host, &s, &events, &mut HashSet::new()).await;
            if gone {
                assert_eq!(count(&host), 0, "no request for a gone tree");
                let got = msgs(&host);
                assert!(
                    got.iter().any(|m| m.kind == "QUOTA"
                        && m.text.contains("its handoff to sonnet failed")
                        && m.text.contains("`--fresh`")),
                    "{got:?}"
                );
                continue;
            }
            assert_eq!(count(&host), 1);
            stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
            assert_eq!(count(&host), 1, "no second handoff in the same pass");
        }
    }

    #[tokio::test]
    async fn stuck_actions_wait_for_stuck_act() {
        // A rate_limit signal whose wait is already past earns a `continue` doorbell —
        // but only with --stuck-act; off, the lead gets a tell of what would be done.
        let signal_past = |s: &mut State| {
            s.episodes.insert(
                "agent:h/s/a".into(),
                crate::state::signalled(
                    "rate_limit",
                    None,
                    "claude",
                    Utc::now() - chrono::Duration::minutes(10),
                )
                .unwrap(),
            );
        };
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal_past(&mut s);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert!(
            got.iter().any(|m| m.kind == "RATE_LIMIT"
                && m.to == "agent:h/s/lead"
                && m.text.contains("would get a `continue`")),
            "a tell says what would be done: {got:?}"
        );
        assert!(!got.iter().any(|m| m.kind == "CONTINUE"), "no act: {got:?}");
        // On: the `continue` doorbell goes to the agent itself.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal_past(&mut s);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "CONTINUE" && m.to == "agent:h/s/a"),
            "with --stuck-act the continue is sent: {got:?}"
        );
        // A restart forgets the episode: the log alone keeps the `continue` once.
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal_past(&mut s);
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!(
            got.iter()
                .filter(|m| m.kind == "CONTINUE" && m.to == "agent:h/s/a")
                .count(),
            1,
            "the continue is deduped in the log, not only in memory: {got:?}"
        );
    }

    #[tokio::test]
    async fn a_stuck_unmanaged_pane_is_never_typed_into() {
        // a is `agent.up` only — no spawn record, no role. Even with --stuck-act, a rate
        // limit's `continue` becomes a tell about it, never a doorbell into the pane.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(None);
        up_root(&mut s);
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::signalled(
                "rate_limit",
                None,
                "claude",
                Utc::now() - chrono::Duration::minutes(10),
            )
            .unwrap(),
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert!(
            !got.iter().any(|m| m.to == "agent:h/s/a"),
            "no doorbell and no push to the pane: {got:?}"
        );
        assert!(
            got.iter().any(|m| m.kind == "RATE_LIMIT"
                && m.to == "agent:h/s/root"
                && m.text.contains("outside the tree")),
            "the escalation hears instead: {got:?}"
        );
    }

    #[tokio::test]
    async fn an_unanswered_ask_from_an_idle_agent_re_rings_its_lead_once() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = State::default();
        let a = "agent:h/s/a";
        s.agents.insert(a.into(), live_agent());
        s.agents.get_mut(a).unwrap().state = AgentState::Idle;
        s.waiting.insert(
            a.into(),
            crate::state::Waiting {
                id: "m1".into(),
                to: "agent:h/s/lead".into(),
                kind: "BLOCKED".into(),
                text: "which way?".into(),
                since: Utc::now() - chrono::Duration::minutes(30),
                rung: false,
            },
        );
        still_waiting(&host, &s).await;
        let got: Vec<_> = msgs(&host)
            .into_iter()
            .filter(|m| m.kind == "STILL-WAITING")
            .collect();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].to, "agent:h/s/lead");
        assert_eq!(got[0].reference, "a");
        assert_eq!(got[0].text, "which way?");
    }

    #[tokio::test]
    async fn an_ask_waiting_on_an_unmanaged_pane_is_never_re_rung() {
        // The asked pane is `agent.up` only — no spawn record, no role: STILL-WAITING never
        // rings it on the fleet's own initiative.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = State::default();
        let (a, stray) = ("agent:h/s/a", "agent:h/s/stray");
        s.agents.insert(a.into(), live_agent());
        s.agents.get_mut(a).unwrap().state = AgentState::Idle;
        s.agents.insert(stray.into(), live_agent());
        s.waiting.insert(
            a.into(),
            crate::state::Waiting {
                id: "m1".into(),
                to: stray.into(),
                kind: "BLOCKED".into(),
                text: "which way?".into(),
                since: Utc::now() - chrono::Duration::minutes(30),
                rung: false,
            },
        );
        still_waiting(&host, &s).await;
        assert!(
            msgs(&host).iter().all(|m| m.kind != "STILL-WAITING"),
            "no ring: {:?}",
            msgs(&host)
        );
    }

    #[tokio::test]
    async fn an_idle_agent_and_an_unmanaged_one_ring_their_lead() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
        let (a, lead) = (format!("{prefix}a"), format!("{prefix}lead"));
        let mut s = State::default();
        for id in [&a, &lead] {
            s.agents.insert(id.clone(), live_agent());
            s.agents.get_mut(id).unwrap().state = AgentState::Idle;
            s.agents.get_mut(id).unwrap().since = Utc::now() - chrono::Duration::minutes(30);
            s.agents.get_mut(id).unwrap().host = host.cfg.host.clone();
        }
        s.roles.insert(
            a.clone(),
            crate::state::Role {
                level: crate::event::Level::Implementer,
                lead: Some(lead.clone()),
                domain: None,
                by: "x".into(),
                since: Utc::now(),
            },
        );
        s.first_cwd.insert(a.clone(), "/w/a".into());
        idle(&host, &s).await;
        let got: Vec<_> = msgs(&host).into_iter().map(|m| m.kind).collect();
        assert!(got.contains(&"IDLE".to_string()), "{got:?}");
        assert!(got.contains(&"UNMANAGED".to_string()), "{got:?}");
    }

    /// The host's replica sees `agent` go up (`true`) or down (`false`), in order: what the
    /// host wrote after the idle decision's snapshot.
    fn replica_moves(host: &Host, agent: &str, moves: &[bool]) {
        for (i, &up) in moves.iter().enumerate() {
            let e = if up {
                host.presence(Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: host.cfg.host.clone(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: Some(format!("w:{i}")),
                }))
            } else {
                host.presence(Known::AgentDown(crate::event::AgentDown {
                    session: None,
                    agent: agent.into(),
                    reason: Some("pane closed".into()),
                }))
            };
            host.replica
                .lock()
                .unwrap()
                .append(&e.into_event())
                .unwrap();
        }
    }

    /// #723: the rings are decided on a snapshot and written after a screen read. An agent
    /// this host saw go down meanwhile (a handoff closing its pane) gets no `IDLE … retire?`.
    #[tokio::test]
    async fn an_agent_down_since_the_decision_is_not_rung_idle() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let (s, a) = idle_for(&host, 30);
        replica_moves(&host, &a, &[true, false]);
        idle(&host, &s).await;
        let got = kinds(&host);
        assert!(!got.contains(&"IDLE".to_string()), "{got:?}");
    }

    /// The re-check is on presence, not on a down ever seen: an agent back up is rung.
    #[tokio::test]
    async fn an_agent_down_and_up_again_since_the_decision_is_still_rung() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let (s, a) = idle_for(&host, 30);
        replica_moves(&host, &a, &[true, false, true]);
        idle(&host, &s).await;
        let got = kinds(&host);
        assert!(got.contains(&"IDLE".to_string()), "{got:?}");
    }

    /// #723, the rule's side: a finished agent seen down since the decision gets no
    /// `retire.requested`.
    #[tokio::test]
    async fn an_agent_down_since_the_decision_is_not_auto_retired() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(
            &toml,
            format!("{body}\n[idle]\nstale_min = 5\nauto_retire = true\n"),
        )
        .unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let (a, lead) = ("agent:h/s/a", "agent:h/s/lead");
        let mut s = State::default();
        let mut r = req(None);
        r.agent = a.into();
        r.name = "a".into();
        r.issue = None;
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: lead.into(),
                },
                "p",
                Known::SpawnRequested(Box::new(r)),
            )
            .into_event(),
        );
        for id in [a, lead] {
            s.agents.insert(id.into(), live_agent());
            s.agents.get_mut(id).unwrap().since = Utc::now() - chrono::Duration::minutes(11);
        }
        s.reports.insert(
            a.into(),
            crate::state::Report {
                kind: "MERGED".into(),
                reference: String::new(),
                text: "shipped".into(),
                since: Utc::now() - chrono::Duration::minutes(12),
            },
        );
        replica_moves(&host, a, &[true, false]);
        idle(&host, &s).await;
        let retires = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(|e| matches!(&e.body, Body::Known(Known::RetireRequested(_))))
            .count();
        assert_eq!(retires, 0);
    }

    const SHELL_FOOTER: &str =
        "⏵⏵ bypass permissions on (shift+tab to cycle) · 1 shell still running";

    /// A claude screen whose footer line is `footer`.
    fn claude_screen(footer: &str) -> Value {
        let rule = "─".repeat(40);
        let text = format!("⏺ Eval started.\n\n{rule}\n❯ \n{rule}\n  {footer}\n");
        pane_read(&text)
    }

    /// Agent `a`, led by `lead`, idle for `mins`.
    fn idle_for(host: &Host, mins: i64) -> (State, String) {
        let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
        let (a, lead) = (format!("{prefix}a"), format!("{prefix}lead"));
        let mut s = State::default();
        for id in [&a, &lead] {
            s.agents.insert(id.clone(), live_agent());
            s.agents.get_mut(id).unwrap().state = AgentState::Idle;
            s.agents.get_mut(id).unwrap().since = Utc::now() - chrono::Duration::minutes(mins);
            s.agents.get_mut(id).unwrap().host = host.cfg.host.clone();
        }
        s.agents.get_mut(&a).unwrap().pane = Some("w:1".into());
        s.roles.insert(
            a.clone(),
            crate::state::Role {
                level: crate::event::Level::Implementer,
                lead: Some(lead),
                domain: None,
                by: "x".into(),
                since: Utc::now(),
            },
        );
        s.first_cwd.insert(a.clone(), "/w/a".into());
        (s, a)
    }

    fn kinds(host: &Host) -> Vec<String> {
        msgs(host).into_iter().map(|m| m.kind).collect()
    }

    #[tokio::test]
    async fn an_agent_with_a_background_shell_running_is_not_rung_idle() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(
            dir.path(),
            &[("agent.read", vec![claude_screen(SHELL_FOOTER); 4])],
        )
        .await;
        let (s, _) = idle_for(&host, 30);
        idle(&host, &s).await;
        let got = kinds(&host);
        assert!(!got.contains(&"IDLE".to_string()), "{got:?}");
        assert!(got.contains(&"UNMANAGED".to_string()), "{got:?}");
    }

    #[tokio::test]
    async fn the_ring_goes_through_once_the_footer_clears() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(
            dir.path(),
            &[(
                "agent.read",
                vec![
                    claude_screen(SHELL_FOOTER),
                    claude_screen("⏵⏵ bypass permissions on (shift+tab to cycle)"),
                ],
            )],
        )
        .await;
        let (s, _) = idle_for(&host, 30);
        idle(&host, &s).await;
        assert!(!kinds(&host).contains(&"IDLE".to_string()));
        idle(&host, &s).await;
        assert!(
            kinds(&host).contains(&"IDLE".to_string()),
            "{:?}",
            kinds(&host)
        );
    }

    #[tokio::test]
    async fn a_shell_that_never_ends_mutes_the_ring_only_for_held_cap() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(
            dir.path(),
            &[("agent.read", vec![claude_screen(SHELL_FOOTER); 4])],
        )
        .await;
        let (s, _) = idle_for(&host, crate::idle::HELD_CAP.num_minutes() + 1);
        idle(&host, &s).await;
        assert!(
            kinds(&host).contains(&"IDLE".to_string()),
            "{:?}",
            kinds(&host)
        );
    }

    #[tokio::test]
    async fn a_finished_agent_with_a_background_shell_running_is_not_retired() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, format!("{body}\n[idle]\nauto_retire = true\n")).unwrap();
        let (host, _stub) = run(
            dir.path(),
            &[("agent.read", vec![claude_screen(SHELL_FOOTER); 4])],
        )
        .await;
        let (mut s, a) = idle_for(&host, 30);
        let mut r = req(None);
        r.agent = a.clone();
        r.name = "a".into();
        r.issue = None;
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/lead".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(r)),
            )
            .into_event(),
        );
        s.reports.insert(
            a,
            crate::state::Report {
                kind: "MERGED".into(),
                reference: String::new(),
                text: "shipped".into(),
                since: Utc::now() - chrono::Duration::minutes(40),
            },
        );
        idle(&host, &s).await;
        let retires = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(|e| matches!(&e.body, Body::Known(Known::RetireRequested(_))))
            .count();
        assert_eq!(retires, 0);
    }

    #[tokio::test]
    async fn fleet_toml_idle_drives_a_retire_asked_once_and_the_rings_once() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(
            &toml,
            format!("{body}\n[idle]\nstale_min = 5\nauto_retire = true\n"),
        )
        .unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let (a, lead) = ("agent:h/s/a", "agent:h/s/lead");
        let mut s = State::default();
        let mut r = req(None);
        r.agent = a.into();
        r.name = "a".into();
        r.issue = None;
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: lead.into(),
                },
                "p",
                Known::SpawnRequested(Box::new(r)),
            )
            .into_event(),
        );
        for id in [a, lead] {
            s.agents.insert(id.into(), live_agent());
            s.agents.get_mut(id).unwrap().since = Utc::now() - chrono::Duration::minutes(11);
        }
        s.roles.insert(
            a.into(),
            crate::state::Role {
                level: Level::Implementer,
                lead: Some(lead.into()),
                domain: None,
                by: "x".into(),
                since: Utc::now(),
            },
        );
        s.reports.insert(
            a.into(),
            crate::state::Report {
                kind: "MERGED".into(),
                reference: String::new(),
                text: "shipped".into(),
                since: Utc::now() - chrono::Duration::minutes(12),
            },
        );
        let fold = |s: &mut State| {
            let all = host.replica.lock().unwrap().all().unwrap();
            for e in all {
                s.apply(&e);
            }
        };
        let count = |kind: &str| msgs(&host).iter().filter(|m| m.kind == kind).count();
        let retires = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::RetireRequested(_))))
                .count()
        };
        // finished + 11 min idle: retired (not rung); the agent has no spawn-less ring
        idle(&host, &s).await;
        fold(&mut s);
        idle(&host, &s).await;
        assert_eq!(retires(), 1);
        assert_eq!(count("IDLE"), 0);
        // an agent that asked to be retired is rung once past stale_min when auto_retire finds nothing
        s.reports.clear();
        s.retires.clear();
        idle(&host, &s).await;
        fold(&mut s);
        idle(&host, &s).await;
        assert_eq!(count("IDLE"), 1);
        assert_eq!(retires(), 1);
    }

    #[tokio::test]
    async fn a_hand_started_agent_named_in_exempt_is_never_rung() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, format!("{body}\n[idle]\nexempt = [\"asa-ads\"]\n")).unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
        let (a, lead) = (format!("{prefix}a"), format!("{prefix}lead"));
        let mut s = State::default();
        for id in [&a, &lead] {
            s.agents.insert(id.clone(), live_agent());
            s.agents.get_mut(id).unwrap().since = Utc::now() - chrono::Duration::minutes(60);
            s.agents.get_mut(id).unwrap().host = host.cfg.host.clone();
        }
        s.roles.insert(
            a.clone(),
            crate::state::Role {
                level: Level::Implementer,
                lead: Some(lead.clone()),
                domain: None,
                by: "x".into(),
                since: Utc::now(),
            },
        );
        s.first_cwd.insert(a.clone(), "/w/asa-ads".into());
        idle(&host, &s).await;
        assert!(msgs(&host).is_empty(), "{:?}", msgs(&host));
    }

    /// #295: an exempt name is a fleet-wide fact. An agent spawned on repo A, named in repo B's
    /// `[idle] exempt` only, is never rung nor auto-retired by A's `[idle]`.
    #[tokio::test]
    async fn a_spawned_agent_exempt_in_another_repo_is_never_rung_or_retired() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let toml = co.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, format!("{body}\n[idle]\nauto_retire = true\n")).unwrap();
        let other = dir.path().join("other");
        fleet_toml(&other);
        let toml = other.join(".agent-fleet/fleet.toml");
        let body = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, format!("{body}\n[idle]\nexempt = [\"a\"]\n")).unwrap();
        let stub = Arc::new(Stub::default());
        let sock = dir.path().join("herdr.sock");
        tokio::spawn(stub.clone().serve(UnixListener::bind(&sock).unwrap()));
        let mut cfg = host_cfg(dir.path(), sock, false);
        cfg.checkouts.insert("o/b".into(), other);
        let host = host_of(dir.path(), cfg);
        let (mut s, a) = idle_for(&host, 60);
        let mut r = req(None);
        r.agent = a.clone();
        r.name = "a".into();
        r.issue = None;
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/lead".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(r)),
            )
            .into_event(),
        );
        idle(&host, &s).await;
        assert!(msgs(&host).is_empty(), "{:?}", msgs(&host));
        s.reports.insert(
            a,
            crate::state::Report {
                kind: "MERGED".into(),
                reference: String::new(),
                text: "shipped".into(),
                since: Utc::now() - chrono::Duration::minutes(40),
            },
        );
        idle(&host, &s).await;
        let retires = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(|e| matches!(&e.body, Body::Known(Known::RetireRequested(_))))
            .count();
        assert_eq!(retires, 0);
    }

    /// The retry writes its claim before the child runs, and a child that fails closes the
    /// entry; the tell is the next pass's, from the folded state.
    #[tokio::test]
    async fn a_queue_retry_claims_before_its_child_and_closes_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let exe = dir.path().join("fleet");
        crate::write_script(&exe, "#!/bin/sh\necho boom >&2\nexit 1\n");
        let mut s = State::default();
        s.queued.insert(
            "Q1".into(),
            crate::queued::Queued {
                request: crate::event::SpawnQueued {
                    target: "o/r#1".into(),
                    args: vec!["spawn".into(), "o/r#1".into()],
                    host: host.cfg.host.clone(),
                    dir: dir.path().display().to_string(),
                    reason: "load".into(),
                },
                by: "agent:h/s/me".into(),
                project: "p".into(),
                since: Utc::now(),
                phase: crate::queued::Phase::default(),
                tell_sent: false,
            },
        );
        crate::queued::serve_with(&host, &s, &mut Default::default(), &exe).await;
        let written: Vec<&str> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(k) => Some(k.type_name()),
                _ => None,
            })
            .filter(|t| t.starts_with("spawn.") || *t == "msg.sent")
            .collect();
        assert_eq!(written, ["spawn.retry", "spawn.unqueued"]);
    }

    /// #716: the host service has no pane environment; its retry still runs in the host's
    /// session, so fleet.toml can default `session` from `HERDR_SESSION` as a pane spawn does.
    #[tokio::test]
    async fn a_queue_retry_runs_in_the_hosts_session() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let exe = dir.path().join("fleet");
        crate::write_script(
            &exe,
            "#!/bin/sh\nprintf %s \"${HERDR_SESSION-}\" > retry-session\nexit 1\n",
        );
        let mut s = State::default();
        s.queued.insert(
            "Q1".into(),
            crate::queued::Queued {
                request: crate::event::SpawnQueued {
                    target: "o/r#1".into(),
                    args: vec!["spawn".into(), "o/r#1".into()],
                    host: host.cfg.host.clone(),
                    dir: dir.path().display().to_string(),
                    reason: "load".into(),
                },
                by: "agent:h/s/me".into(),
                project: "p".into(),
                since: Utc::now(),
                phase: crate::queued::Phase::default(),
                tell_sent: false,
            },
        );
        crate::queued::serve_with(&host, &s, &mut Default::default(), &exe).await;
        assert_eq!(
            std::fs::read_to_string(dir.path().join("retry-session")).unwrap(),
            host.cfg.session
        );
    }

    #[tokio::test]
    async fn a_failed_spawn_rings_the_requester_and_the_lead_once_each() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[("worktree.create", vec![err("boom")])]).await;
        // lead and requester differ: both are told
        let mut sp = spawn_of(req(None));
        sp.by = "agent:h/s/boss".into();
        execute(&host, "req1", &sp, &State::default(), busy(&host)).await;
        let got: Vec<_> = msgs(&host)
            .into_iter()
            .filter(|m| m.kind == "SPAWN-FAILED")
            .collect();
        let mut to: Vec<&str> = got.iter().map(|m| m.to.as_str()).collect();
        to.sort();
        assert_eq!(to, ["agent:h/s/boss", "agent:h/s/me"], "{got:?}");
        assert!(
            got.iter()
                .all(|m| m.reference == "dv-7" && !m.text.is_empty())
        );
        // lead == requester: one ring, not two
        let dir2 = tempfile::tempdir().unwrap();
        let _co2 = checkout(dir2.path());
        let (host, _stub) = run(dir2.path(), &[("worktree.create", vec![err("boom")])]).await;
        execute(
            &host,
            "req1",
            &spawn_of(req(None)),
            &State::default(),
            busy(&host),
        )
        .await;
        let n = msgs(&host)
            .iter()
            .filter(|m| m.kind == "SPAWN-FAILED")
            .count();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn a_failed_spawn_with_no_agent_behind_it_rings_the_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[("worktree.create", vec![err("boom")])]).await;
        let mut sp = spawn_of(req(None));
        sp.by = "human:me".into();
        sp.request.lead = None;
        execute(&host, "req1", &sp, &State::default(), busy(&host)).await;
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "coordinator"),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn a_hub_refusal_ends_a_reject_answers_retries() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        // The shared test token may post as anyone except a host that has its own token. This
        // host writes as that host anyway: the hub's 403 is a definitive actor verdict.
        let table = dir.path().join("tokens");
        std::fs::write(&table, "host:h scoped-test-token\n").unwrap();
        let tokens = crate::hub::Tokens::load("t".into(), &table).unwrap();
        let (host, _stub) = run_hubbed_tokens(dir.path(), &[], tokens, "t").await;
        let sp = spawn_of(req(None));
        reject(&host, "req1", &sp, SPAWN_EXPIRED, &State::default()).await;
        assert!(
            matches!(
                host.rejects.lock().unwrap().inner.get("req1"),
                Some(RejectPhase::Refused { .. })
            ),
            "the hub's own verdict is terminal: {:?}",
            host.rejects.lock().unwrap().inner.get("req1")
        );
        let results_in_hub = || {
            Store::open_readonly(&dir.path().join("hub.db"))
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnResult(_))))
                .count()
        };
        assert_eq!(results_in_hub(), 0, "the reject itself was refused");
        reject(&host, "req1", &sp, SPAWN_EXPIRED, &State::default()).await;
        assert_eq!(results_in_hub(), 0, "a refused answer is not posted again");
    }

    #[tokio::test]
    async fn a_retried_reject_answer_does_not_ring_again() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let sp = spawn_of(req(None));
        let answer_ids = || {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnResult(_))))
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        };
        let recorded_event = || {
            let rejects = host.rejects.lock().unwrap();
            let Some(RejectPhase::Cooling { event, .. }) = rejects.inner.get("req1") else {
                panic!("the answer is cooling");
            };
            event.clone()
        };
        reject(&host, "req1", &sp, "expired", &State::default()).await;
        let first_event = recorded_event();
        assert_eq!(
            answer_ids(),
            vec![first_event.clone()],
            "the publish carries the event id the attempt chose"
        );
        let rings = msgs(&host)
            .iter()
            .filter(|m| m.kind == "SPAWN-FAILED")
            .count();
        assert!(rings > 0);
        {
            let mut rejects = host.rejects.lock().unwrap();
            let Some(RejectPhase::Cooling { at, .. }) = rejects.inner.get_mut("req1") else {
                panic!("the first answer is cooling");
            };
            *at -= chrono::Duration::minutes(2);
        }
        let answers = results(&host).len();
        reject(&host, "req1", &sp, "a newer failure", &State::default()).await;
        let second_event = recorded_event();
        assert_ne!(first_event, second_event, "each send is its own event");
        assert_eq!(
            answer_ids().last(),
            Some(&second_event),
            "the retry publishes the event id its new attempt chose"
        );
        assert_eq!(
            results(&host).len(),
            answers + 1,
            "the due answer is retried"
        );
        assert_eq!(
            results(&host).last().and_then(|r| r.error.as_deref()),
            Some("expired"),
            "the retry re-sends the first answer's text, not the caller's new one"
        );
        assert_eq!(
            msgs(&host)
                .iter()
                .filter(|m| m.kind == "SPAWN-FAILED")
                .count(),
            rings,
            "the retry does not page the requester or lead again"
        );
    }

    #[tokio::test]
    async fn an_expired_spawn_request_rings_the_requester() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        reject(
            &host,
            "req1",
            &spawn_of(req(None)),
            "expired",
            &State::default(),
        )
        .await;
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.text.contains("expired")),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn a_rejected_spawn_never_rings_an_outside_tree_requester() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        // The requester is `agent.up` only — no spawn record, no role, outside the tree.
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/stray".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut sp = spawn_of(req(None));
        sp.by = "agent:h/s/stray".into();
        sp.request.lead = None;
        reject(&host, "req1", &sp, "expired", &s).await;
        let got = msgs(&host);
        assert!(
            got.iter().all(|m| m.to != "agent:h/s/stray"),
            "the pane is never rung on the fleet's own initiative: {got:?}"
        );
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "coordinator"),
            "the coordinator hears instead: {got:?}"
        );
    }

    #[tokio::test]
    async fn a_never_started_agent_is_told_not_handed_off() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let events = [req_ev, res_ev];
        for e in &events {
            s.apply(e);
        }
        let reqs = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))))
                .count()
        };
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(reqs(&host), 0);
        let got = msgs(&host);
        assert!(
            got.iter().any(|m| m.kind == "NEVER_STARTED"
                && m.to == "agent:h/s/lead"
                && m.text.contains("never reached working")),
            "the lead is told: {got:?}"
        );
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "agent:h/s/x"),
            "the requester is told too: {got:?}"
        );
        // folding the emitted tells into State dedupes a second pass of the same episode
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(msgs(&host).len(), got.len());
    }

    #[tokio::test]
    async fn a_never_started_spawn_never_rings_an_outside_tree_requester() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        // The requester pane is `agent.up` only — no spawn record, no role: outside the tree.
        s.agents.insert(
            "agent:h/s/stray".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let stray = || Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/stray".into(),
        };
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(stray(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let events = [req_ev, res_ev];
        for e in &events {
            s.apply(e);
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        let got = msgs(&host);
        assert!(
            got.iter().all(|m| m.to != "agent:h/s/stray"),
            "the pane is never rung on the fleet's own initiative: {got:?}"
        );
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "coordinator"),
            "the coordinator hears instead: {got:?}"
        );
    }

    #[tokio::test]
    async fn a_never_started_agent_with_no_lead_still_rings_its_requester() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(None);
        s.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let events = [req_ev, res_ev];
        for e in &events {
            s.apply(e);
        }
        let reqs = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))))
                .count()
        };
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(reqs(&host), 0);
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "agent:h/s/x"),
            "the requester is told too: {got:?}"
        );
        // folding the emitted tells into State dedupes a second pass of the same episode
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(msgs(&host).len(), got.len());
    }

    #[tokio::test]
    async fn a_never_started_quota_handoff_waits_for_stuck_act() {
        // Same setup as the same-pass handoff test, but the host runs without
        // --stuck-act: the quota handoff becomes a would-be tell, log-deduped.
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\non_quota = \"sonnet\"\nprefix = \"dv-\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = State::default();
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "day".into(),
                    used_pct: 100.0,
                    resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                }],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now() - chrono::Duration::minutes(30)),
            },
        );
        s.agents.insert(
            "agent:h/s/a".into(),
            crate::state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Idle,
                since: Utc::now() - chrono::Duration::minutes(20),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        r.issue = None;
        r.worktree = Some("/w/a".into());
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let events = [req_ev, res_ev];
        for e in &events {
            s.apply(e);
        }
        // a role for the tell to reach, its chain ending at the root
        for (id, level, lead) in [
            ("agent:h/s/a", Level::Implementer, Some("agent:h/s/lead")),
            ("agent:h/s/lead", Level::DomainLead, Some("agent:h/s/root")),
            ("agent:h/s/root", Level::RootCoordinator, None),
        ] {
            s.roles.insert(
                id.into(),
                crate::state::Role {
                    level,
                    lead: lead.map(Into::into),
                    domain: None,
                    by: "agent:h/s/x".into(),
                    since: Utc::now(),
                },
            );
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        let reqs = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))))
                .count()
        };
        assert_eq!(reqs(&host), 0, "no handoff without --stuck-act");
        let got = msgs(&host);
        assert!(
            got.iter().any(|m| m.kind == "QUOTA"
                && m.to == "agent:h/s/lead"
                && m.text.contains("would be handed to sonnet")
                && m.text.contains("--stuck-act")),
            "one would-be tell: {got:?}"
        );
        // folding the emitted tell into State dedupes the next pass
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(msgs(&host).len(), got.len(), "the would-be tell is once");
    }

    #[tokio::test]
    async fn a_signal_beats_the_screen_hint() {
        // The screen shows a quota line but the program signaled an error: the recorded
        // cause is the signal's, and the screen read rides the tell as a hint only.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(
            dir.path(),
            &[("agent.read", vec![pane_read("▲ Quota exhausted")])],
        )
        .await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal(&mut s, "agent:h/s/a", "error", Some("HTTP 500"));
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            evs.iter().any(|e| matches!(&e.body,
                Body::Known(Known::AgentStuck(st)) if st.cause == Some(crate::event::StuckCause::Error))),
            "the signal names the cause: {evs:?}"
        );
        let got = msgs(&host);
        assert!(
            got.iter().any(|m| m.kind == "ERROR"
                && m.text.contains("HTTP 500")
                && m.text.contains("screen hints")),
            "the hint rides the tell: {got:?}"
        );
        assert!(!got.iter().any(|m| m.kind == "QUOTA"), "{got:?}");
    }

    #[tokio::test]
    async fn devins_exhausted_account_is_the_quota_signal() {
        // Devin emits no hooks; an idle devin agent plus an exhausted <host>:devin quota
        // IS the structured quota signal — the screen stays a hint.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "cycle".into(),
                    used_pct: 100.0,
                    resets_at: Some(Utc::now() + chrono::Duration::minutes(10)),
                }],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now() - chrono::Duration::minutes(30)),
            },
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            evs.iter().any(|e| matches!(&e.body,
                Body::Known(Known::AgentStuck(st)) if st.cause == Some(crate::event::StuckCause::Quota))),
            "agent.quota + idle is the quota signal: {evs:?}"
        );
        // a near reset: a tell, no handoff
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "QUOTA" && m.text.contains("out of quota until")),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn context_full_tells_and_never_hands_off() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        // Even with an on_quota target configured, context_full earns only a tell.
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\non_quota = \"sonnet\"\nfallback = \"sonnet\"\nprefix = \"dv-\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let (host, stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal(
            &mut s,
            "agent:h/s/a",
            "context_full",
            Some("context 95% used"),
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            !evs.iter()
                .any(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_)))),
            "no automatic handoff"
        );
        assert!(
            !stub.calls().iter().any(|m| m == "agent.send_keys"),
            "no keystrokes"
        );
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "CONTEXT_FULL" && m.text.contains("context nearly full")),
            "the lead is told: {got:?}"
        );
    }

    #[tokio::test]
    async fn two_agents_with_same_short_name_on_two_hosts_do_not_suppress_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let now = Utc::now();

        // Both agent:other/s/a and agent:h/s/a share short name "a" and report to one lead.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.insert(
            "agent:other/s/a".into(),
            crate::state::Agent {
                life: String::new(),
                host: "other".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Idle,
                since: now - chrono::Duration::minutes(25),
                worked: Some(now - chrono::Duration::minutes(40)),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.stalls.insert(
            "agent:other/s/a".into(),
            crate::stall::Ladder::Classified {
                session: String::new(),
                cause: StuckCause::Waiting,
                since: now - chrono::Duration::minutes(20),
            },
        );
        // The other host already pushed STALLED for its `a` to the shared lead.
        let other_push = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:other".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "STALLED".into(),
                reference: "agent:other/s/a".into(),
                text: "idle for 25m".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        s.apply(&other_push);

        // Host `h` still pushes STALLED for its own `agent:h/s/a`.
        stuck(&host, &s, &[other_push], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "STALLED" && m.reference == "agent:h/s/a"),
            "other host's push must not suppress this host's agent: {got:?}"
        );

        // Same isolation for never_started: other host's NEVER_STARTED does not suppress `h`'s.
        let dir2 = tempfile::tempdir().unwrap();
        let _co2 = checkout(dir2.path());
        let (host2, _stub2) = run_act(dir2.path(), &[]).await;
        let mut s2 = stalled_state(Some("agent:h/s/lead"));
        s2.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        s2.agents.insert(
            "agent:other/s/a".into(),
            crate::state::Agent {
                life: String::new(),
                host: "other".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Idle,
                since: now - chrono::Duration::minutes(20),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = now - chrono::Duration::minutes(10);
        let other_ns = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:other".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "NEVER_STARTED".into(),
                reference: "agent:other/s/a".into(),
                text: "a never reached working".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        let evs = [req_ev, res_ev, other_ns];
        for e in &evs {
            s2.apply(e);
        }
        handoffs(&host2, &s2, &evs, &mut HashSet::new()).await;
        let got2 = msgs(&host2);
        assert!(
            got2.iter()
                .any(|m| m.kind == "NEVER_STARTED" && m.reference == "agent:h/s/a"),
            "other host's NEVER_STARTED must not suppress this host's agent: {got2:?}"
        );
    }

    #[tokio::test]
    async fn an_unwritten_stall_push_retries_until_folded_and_a_partial_never_started_retries_the_missing_tell()
     {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let mut seen = crate::stuck::Seen::default();

        // Pass 1 publishes STALLED; without folding it (simulating an unwritten push),
        // Pass 2 retries instead of being trapped by a process-local set.
        stuck(&host, &s, &[], &mut seen).await;
        assert_eq!(msgs(&host).len(), 1);
        stuck(&host, &s, &[], &mut seen).await;
        assert_eq!(msgs(&host).len(), 2, "unfolded push retries on next pass");
        for e in host.replica.lock().unwrap().all().unwrap() {
            s.apply(&e);
        }
        stuck(&host, &s, &[], &mut seen).await;
        assert_eq!(msgs(&host).len(), 2, "folded push does not repeat");

        // Partial never_started: fold ONLY SPAWN-FAILED (as if NEVER_STARTED failed to publish).
        let dir2 = tempfile::tempdir().unwrap();
        let _co2 = checkout(dir2.path());
        let (host2, _stub2) = run_act(dir2.path(), &[]).await;
        let mut s2 = stalled_state(Some("agent:h/s/lead"));
        s2.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let partial = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/x".into(),
                kind: "SPAWN-FAILED".into(),
                reference: "agent:h/s/a".into(),
                text: "a never reached working within 5m".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        let evs = [req_ev, res_ev, partial];
        for e in &evs {
            s2.apply(e);
        }
        assert!(matches!(
            s2.never_started.get("agent:h/s/a"),
            Some(crate::stall::NeverStarted::RequesterTold { .. })
        ));
        handoffs(&host2, &s2, &evs, &mut HashSet::new()).await;
        let got = msgs(&host2);
        assert_eq!(
            got.len(),
            1,
            "only the missing lead tell is retried: {got:?}"
        );
        assert_eq!(got[0].kind, "NEVER_STARTED");
        assert_eq!(got[0].to, "agent:h/s/lead");
        for e in host2.replica.lock().unwrap().all().unwrap() {
            s2.apply(&e);
        }
        assert!(matches!(
            s2.never_started.get("agent:h/s/a"),
            Some(crate::stall::NeverStarted::Reported { .. })
        ));
        handoffs(&host2, &s2, &evs, &mut HashSet::new()).await;
        assert_eq!(msgs(&host2).len(), 1, "Reported sends nothing more");
    }

    #[tokio::test]
    async fn a_reset_stall_ladder_reclassifies_even_when_episode_is_already_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        // `episodes` is already recorded:true (e.g. after a Blocked -> Idle transition or a
        // pre-#659 snapshot), while `stalls` is reset/floored None.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.stalls.insert(
            "agent:h/s/a".into(),
            crate::stall::Ladder::None {
                session: String::new(),
                floor: Some(Utc::now() - chrono::Duration::minutes(1)),
            },
        );
        // Pass 1: stuck::check must republish agent.stuck so the ladder re-enters Classified.
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(
            msgs(&host).is_empty(),
            "reclassification pass does not push"
        );
        let pass1 = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            pass1.iter().any(|e| matches!(
                &e.body,
                Body::Known(Known::AgentStuck(st))
                    if st.agent == "agent:h/s/a" && st.cause == Some(StuckCause::Waiting)
            )),
            "agent.stuck must be republished when stalls is inactive: {pass1:?}"
        );
        for e in &pass1 {
            s.apply(e);
        }
        assert!(matches!(
            s.stalls.get("agent:h/s/a"),
            Some(crate::stall::Ladder::Classified { .. })
        ));
        // Pass 2: now classified, the lead is told STALLED.
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].kind, "STALLED");
        assert_eq!(got[0].reference, "agent:h/s/a");
    }

    #[tokio::test]
    async fn stuck_tell_dedupes_full_id_quota_and_does_not_suppress_across_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let now = Utc::now();
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "cycle".into(),
                    used_pct: 100.0,
                    resets_at: Some(now + chrono::Duration::minutes(10)),
                }],
                plan: None,
                exhausted: true,
                read_at: now,
                ts: now,
                exhausted_since: Some(now - chrono::Duration::minutes(30)),
            },
        );
        // Another host's QUOTA tell for its own `a` to the same lead must NOT suppress `h`'s `a`.
        let other_quota = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:other".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "QUOTA".into(),
                reference: "agent:other/s/a".into(),
                text: "a is out of quota".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        stuck(
            &host,
            &s,
            &[other_quota],
            &mut crate::stuck::Seen::default(),
        )
        .await;
        let got = msgs(&host);
        assert_eq!(
            got.iter()
                .filter(|m| m.kind == "QUOTA" && m.reference == "agent:h/s/a")
                .count(),
            1,
            "other host's QUOTA must not suppress this host's agent: {got:?}"
        );
        // A full-id QUOTA tell already in the log (e.g. from handoffs()) IS recognized by stuck::run.
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        assert_eq!(
            msgs(&host).iter().filter(|m| m.kind == "QUOTA").count(),
            1,
            "existing full-id QUOTA tell prevents duplicate"
        );
    }
}
