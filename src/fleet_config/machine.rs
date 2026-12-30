//! What only the machine's own fleet.toml sets: its sections, and a reader for each. A missing
//! file is the defaults; one that cannot be read, or does not parse, is an error.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::event::HeldRelease;

use super::{IdleConfig, IdleRepos, LeadDecl, LeadLimits, WatchPrs};

/// `[tells]` in the machine's fleet.toml: host-wide doorbell delivery. The coordinator digest
/// is fleet-wide, not per project, so only the machine's file sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TellsConfig {
    /// Seconds between coordinator digest wakes; what `State::digest_bypass` names goes direct:
    /// BLOCKED, ASK, STOP, HOLD, a human's tell, a task from a chat and its result, and others.
    #[serde(default = "default_tell_digest_sec")]
    pub digest_sec: u64,
    /// A lead is not woken by `INFO`, `FYI`, `NOTE` or `ACK`: they wait and ring together,
    /// 15 minutes after the oldest at the latest (#2823). Off unless set.
    #[serde(default)]
    pub quiet_to_leads: bool,
}

/// The coordinator tell digest window when `[tells]` is absent.
pub const DEFAULT_TELL_DIGEST_SEC: u64 = 300;

fn default_tell_digest_sec() -> u64 {
    DEFAULT_TELL_DIGEST_SEC
}

impl Default for TellsConfig {
    fn default() -> Self {
        Self {
            digest_sec: default_tell_digest_sec(),
            quiet_to_leads: false,
        }
    }
}

impl TellsConfig {
    pub fn check(&self) -> Result<()> {
        if self.digest_sec == 0 {
            bail!("tells.digest_sec must be positive");
        }
        Ok(())
    }
}

/// `[hub]` in the machine's fleet.toml: what the hub on this machine does beyond serving the log.
/// Only the machine's file sets it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubConfig {
    /// Open the board's Inbox in this machine's browser when an ask lands there (#761).
    #[serde(default)]
    pub open_asks: bool,
    /// The message field under a terminal of the board's Panes tab on a computer (#2093). A phone,
    /// and a touch screen without a mouse, have it either way.
    #[serde(default)]
    // lint-allow(wire): a key a person writes into the machine's file; GUIDE says to remove it before a rollback.
    pub pane_message_field: bool,
}

fn file(dir: &Path) -> PathBuf {
    dir.join("fleet.toml")
}

/// The machine's fleet.toml in `dir`; `None` when there is none.
fn machine(dir: &Path) -> Result<Option<Machine>> {
    let p = file(dir);
    match std::fs::read_to_string(&p) {
        Ok(src) => toml::from_str(&src)
            .map(Some)
            .with_context(|| p.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

/// The machine's `fleet.toml` in `dir` as a reader that keeps what it read asks it: its time
/// and size. `None`: no file.
pub(crate) fn machine_stamp(dir: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(file(dir)).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The machine's `[doctor]`, or its defaults when there is no fleet.toml.
pub(crate) fn doctor_config(dir: &Path) -> Result<DoctorConfig> {
    let c = machine(dir)?.map(|m| m.doctor).unwrap_or_default();
    c.check()?;
    Ok(c)
}

/// `[log]` in the machine's fleet.toml: the hub's and the host's own log file (#2272).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogConfig {
    /// Write `log/<hub|host>.log` in the data dir. Off by default.
    // lint-allow(wire): a key a person writes into the machine's file; GUIDE says to remove it before a rollback.
    pub file: bool,
    /// A part is renamed once it is this large; one old part is kept.
    pub max_mb: u64,
    /// Neither part is kept longer than this.
    pub keep_days: u64,
}

impl Default for LogConfig {
    fn default() -> Self {
        LogConfig {
            file: false,
            max_mb: 10,
            keep_days: 7,
        }
    }
}

/// The machine's `[log]`, or its defaults when there is no fleet.toml.
pub(crate) fn log_config(dir: &Path) -> Result<LogConfig> {
    Ok(machine(dir)?.map(|m| m.log).unwrap_or_default())
}

/// The machine's `[hub]`, or its defaults when there is no fleet.toml.
pub fn hub_config(dir: &Path) -> Result<HubConfig> {
    Ok(machine(dir)?.map(|m| m.hub).unwrap_or_default())
}

/// `[phones]` in the machine's fleet.toml: the hub's port for paired phones (#1853). Only the
/// machine's file sets it, and without it the hub opens none.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhonesConfig {
    /// The address the hub listens on: one of this machine's, never every one.
    pub listen: std::net::SocketAddr,
    /// What a pairing code names instead, when phones reach the hub at another address.
    #[serde(default)]
    pub address: Option<String>,
    /// What the app calls this hub; the machine's host name when absent.
    #[serde(default)]
    pub name: Option<String>,
}

/// The most a hub's name in a pairing link has.
pub(crate) const MAX_HUB_NAME: usize = 32;

/// What a hub's name is made of: what goes into a link as it is, and what the app accepts.
pub(crate) fn in_hub_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || "._-".contains(c)
}

/// The machine's `[phones]`; `None` when there is no fleet.toml or no section.
pub fn phones_config(dir: &Path) -> Result<Option<PhonesConfig>> {
    let Some(section) = machine(dir)?.and_then(|m| m.phones) else {
        return Ok(None);
    };
    let c = PhonesConfig::deserialize(section)
        .with_context(|| format!("{}: phones", file(dir).display()))?;
    let ip = c.listen.ip().to_canonical();
    if ip.is_unspecified() || ip.is_multicast() || c.listen.port() == 0 {
        bail!(
            "phones.listen = \"{}\": name one address of this machine and a port",
            c.listen
        );
    }
    if let Some(a) = &c.address {
        // It goes into a link as it is.
        let plain = |ch: char| ch.is_ascii_alphanumeric() || ".-:[]".contains(ch);
        let port = a.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok());
        if !a.chars().all(plain) || !port.is_some_and(|p| p != 0) {
            bail!("phones.address = {a:?}: a host or an address, a colon and a port");
        }
    }
    if let Some(n) = &c.name
        && (n.is_empty() || n.len() > MAX_HUB_NAME || !n.chars().all(in_hub_name))
    {
        bail!("phones.name = {n:?}: 1 to {MAX_HUB_NAME} letters, digits, `.`, `_` or `-`");
    }
    Ok(Some(c))
}

/// `[sweep]` in the machine's fleet.toml: when the host drops stale standing cargo target caches
/// under `~/.cache` (#428). Only the machine's file sets it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweepConfig {
    /// Caches go only while the host's free disk is under this many GB.
    #[serde(default = "default_target_cache_free_gb")]
    pub target_cache_free_gb: f64,
    /// A cache goes only when nothing in it is newer than this: `<n>d` or `<n>h`.
    #[serde(default = "default_target_cache_max_age")]
    pub target_cache_max_age: String,
    /// Directory names under the cache root that may go; `*` matches any run of characters.
    #[serde(default = "default_target_cache_globs")]
    pub target_cache_globs: Vec<String>,
    /// A connected repo's own cleanup: the argv the disk sweep runs in the checkout under
    /// disk pressure (#430). Honored only from a checkout's committed
    /// `.agent-fleet/fleet.toml`; in the machine file it is parsed but never run.
    #[serde(default)]
    pub clean: Vec<String>,
    /// How long a fleet-made worktree's agent must be down before the disk sweep may retire
    /// the tree (#438): `<n>d` or `<n>h`, at least 1h.
    #[serde(default = "default_dead_tree_after")]
    pub dead_tree_after: String,
    /// Directory names of detached check trees the orphan sweep may take outside the scratch
    /// and temp roots (#226), e.g. `merge-gate.*`; `*` matches any run of characters.
    #[serde(default)]
    pub detached_tree_globs: Vec<String>,
    /// Prune Docker's stopped containers and unused images, over a day old, when the disk under
    /// its data root is short (#515). Off unless set: it is machine-wide, and a locally built
    /// image is gone for good.
    #[serde(default)]
    pub docker_prune: bool,
    /// Remove the untagged images a build left, each on its own proof (#2473). Off unless set:
    /// without it the sweep only says how many would go. An older binary refuses the key: set
    /// it once every binary on the machine knows it.
    #[serde(default)]
    pub docker_untagged: bool,
    /// Remove the scratch folders of agents that are not up, which the host otherwise only
    /// lists (`leftover-scratch.tsv` in its data dir, #2288). Off unless set. An older binary
    /// refuses the key: set it once every binary on the machine knows it.
    #[serde(default)]
    pub remove_leftover_scratch: bool,
    /// How often the regular disk sweep runs (#226): `<n>d` or `<n>h`, at least 1h. Every
    /// removal is proved however often it runs; the cost is a sweep's reads and its GitHub
    /// lookups, one per proven detached tree whose HEAD no remote branch holds.
    #[serde(default = "default_every")]
    pub every: String,
}

fn default_every() -> String {
    "3h".into()
}

fn default_target_cache_free_gb() -> f64 {
    15.0
}

fn default_target_cache_max_age() -> String {
    "2d".into()
}

fn default_target_cache_globs() -> Vec<String> {
    vec!["*-target".into()]
}

fn default_dead_tree_after() -> String {
    "6h".into()
}

impl Default for SweepConfig {
    fn default() -> Self {
        Self {
            target_cache_free_gb: default_target_cache_free_gb(),
            target_cache_max_age: default_target_cache_max_age(),
            target_cache_globs: default_target_cache_globs(),
            clean: Vec::new(),
            dead_tree_after: default_dead_tree_after(),
            detached_tree_globs: Vec::new(),
            docker_prune: false,
            docker_untagged: false,
            remove_leftover_scratch: false,
            every: default_every(),
        }
    }
}

impl SweepConfig {
    pub fn check(&self) -> Result<()> {
        if !self.target_cache_free_gb.is_finite() || self.target_cache_free_gb < 0.0 {
            bail!("sweep.target_cache_free_gb cannot be negative");
        }
        self.max_age()?;
        for g in &self.target_cache_globs {
            // A glob of only `*` would name every cache there is, `/` a path outside the root.
            if g.contains('/') || g.chars().all(|c| c == '*') {
                bail!("sweep.target_cache_globs {g:?}: a name with some literal text, no `/`");
            }
        }
        for g in &self.detached_tree_globs {
            if g.contains('/') || g.chars().all(|c| c == '*') {
                bail!("sweep.detached_tree_globs {g:?}: a name with some literal text, no `/`");
            }
        }
        if self.clean.iter().any(|w| w.is_empty()) {
            bail!("sweep.clean: no empty words");
        }
        self.dead_tree_after()?;
        self.every()?;
        Ok(())
    }

    /// A `<n>d`/`<n>h` string as a duration, with `what` naming the key in the error.
    fn age_of(what: &str, a: &str) -> Result<std::time::Duration> {
        let a = a.trim();
        let bad = || anyhow::anyhow!("sweep.{what} {a:?}: use <n>d or <n>h");
        let (n, secs) = match (a.strip_suffix('d'), a.strip_suffix('h')) {
            (Some(n), _) => (n, 86_400),
            (_, Some(n)) => (n, 3_600),
            _ => return Err(bad()),
        };
        let n: u64 = n.parse().map_err(|_| bad())?;
        let age = std::time::Duration::from_secs(n.saturating_mul(secs));
        if age < std::time::Duration::from_secs(3_600) {
            bail!("sweep.{what} {a:?}: at least 1h");
        }
        Ok(age)
    }

    /// How long a dead agent's worktree must stand before the sweep may take it.
    pub fn dead_tree_after(&self) -> Result<std::time::Duration> {
        Self::age_of("dead_tree_after", &self.dead_tree_after)
    }

    /// The settings an asked sweep (`agent-fleet sweep`, #226) uses: stale target caches go
    /// however much room the disk has; their age and in-use proofs stand.
    pub fn asked(&self) -> Self {
        Self {
            target_cache_free_gb: f64::INFINITY,
            ..self.clone()
        }
    }

    /// The regular disk sweep's interval.
    pub fn every(&self) -> Result<std::time::Duration> {
        Self::age_of("every", &self.every)
    }

    pub fn max_age(&self) -> Result<std::time::Duration> {
        // The floor: an hour-old cache may still be a build in the making.
        Self::age_of("target_cache_max_age", &self.target_cache_max_age)
    }

    /// Whether a host with `free` of `total` bytes is short enough for a target-cache sweep.
    pub fn short_on_disk(&self, free: u64, total: u64) -> bool {
        total > 0 && (free as f64) < self.target_cache_free_gb * 1e9
    }
}

/// `[coordinator]` in the machine's fleet.toml: the root coordinator's own upkeep. A repository's
/// file sets only `rotate_at_tokens`, for its leads (`repo_rotate_at_tokens`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct CoordinatorConfig {
    /// Context tokens at which the host tells the coordinator and the domain-leads to rotate.
    /// Absent: `DEFAULT_ROTATE_AT_TOKENS` (#1168).
    #[serde(default)]
    pub rotate_at_tokens: Option<u64>,
    /// A lead that read the ask to hand itself over, did not, and sits at rest is handed over by
    /// its host (#2506), where nothing of it would be lost. Off unless set.
    #[serde(default)]
    pub force_lead_handover: bool,
    /// The model every Claude coordinator starts on (`--model`), by hand or by a rotation.
    /// Absent: the program's own default, which the operator's settings may set to another.
    #[serde(default)]
    pub model: Option<String>,
    /// User-scope MCP servers (from the claude config) the root keeps, by exact name; the lean
    /// start drops all others. Only the root and a rotation, never a spawned agent (#1162).
    #[serde(default)]
    pub mcp: Vec<String>,
    /// Keep the claude.ai account connectors and the built-in servers (`--strict-mcp-config`
    /// is left off). Root and rotation only.
    #[serde(default)]
    pub connectors: bool,
    /// A file name in the config dir whose text is appended to the root's prompt.
    #[serde(default)]
    pub rules: Option<String>,
    /// The folder both coordinator starts put the session in (#1828): the one above the
    /// repositories it serves, say. Absent: where the pane's shell stands.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
}

impl CoordinatorConfig {
    pub fn check(&self) -> Result<()> {
        if self.rotate_at_tokens == Some(0) {
            bail!("coordinator.rotate_at_tokens must be positive");
        }
        // herdr refuses an empty model or one with a line break.
        if let Some(m) = &self.model
            && (m.trim().is_empty() || m.chars().any(char::is_control))
        {
            bail!("coordinator.model must be a non-empty single line");
        }
        if let Some(n) = self.mcp.iter().find(|n| n.trim().is_empty()) {
            bail!("coordinator.mcp: `{n}` is not a server name");
        }
        if let Some(r) = &self.rules
            && (r.is_empty() || r == "." || r == ".." || r.contains(['/', '\\', '\0']))
        {
            bail!("coordinator.rules must be a file name in the config dir, not `{r}`");
        }
        // It is typed into a shell, so one line and no control characters.
        if let Some(c) = &self.cwd
            && (!c.is_absolute() || c.to_string_lossy().chars().any(char::is_control))
        {
            bail!("coordinator.cwd must be an absolute path on one line");
        }
        Ok(())
    }
}

/// `[doctor]` in the machine's fleet.toml: where `doctor` calls an agent or a stray process group
/// `heavy`. Unset keys keep the built-in limits (4 GB, 200% CPU).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct DoctorConfig {
    #[serde(default)]
    pub heavy_rss_gb: Option<f64>,
    #[serde(default)]
    pub heavy_cpu_pct: Option<u32>,
    /// Smallest temp folder `doctor` lists, in MB (default 500).
    #[serde(default)]
    pub temp_min_mb: Option<u64>,
    /// Swap in use, in GB, past which `doctor` reports the host (`swap`). Off when absent.
    #[serde(default)]
    pub swap_used_gb: Option<f64>,
}

impl DoctorConfig {
    pub fn check(&self) -> Result<()> {
        if let Some(g) = self.heavy_rss_gb
            && !(g.is_finite() && g > 0.0)
        {
            bail!("doctor.heavy_rss_gb must be positive");
        }
        if let Some(g) = self.swap_used_gb
            && !(g.is_finite() && g >= 0.0)
        {
            bail!("doctor.swap_used_gb cannot be negative");
        }
        if self.heavy_cpu_pct == Some(0) {
            bail!("doctor.heavy_cpu_pct must be positive");
        }
        Ok(())
    }
}

/// `[coordinator_tick]` in the machine's fleet.toml: the cheap scheduled probe. `prs` asks
/// GitHub about open PRs in every connected repository; each probe is a shell command whose
/// output is part of the state diff. Project-specific checks belong here, never in the binary.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TickConfig {
    #[serde(default = "default_tick_prs")]
    pub prs: bool,
    #[serde(default)]
    pub probes: BTreeMap<String, String>,
}

fn default_tick_prs() -> bool {
    true
}

impl Default for TickConfig {
    fn default() -> Self {
        Self {
            prs: default_tick_prs(),
            probes: BTreeMap::new(),
        }
    }
}

impl TickConfig {
    pub fn check(&self) -> Result<()> {
        for (name, command) in &self.probes {
            if name.trim().is_empty() {
                bail!("coordinator_tick probes need non-empty names");
            }
            if name.chars().any(|c| c.is_whitespace() || c == '.') {
                bail!("coordinator_tick probe name {name:?}: no whitespace or dots");
            }
            if command.trim().is_empty() {
                bail!("coordinator_tick probe {name}: empty command");
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Machine {
    /// Raw, as in `FleetConfig` (`comeback_start`).
    #[serde(default)]
    comeback: Option<toml::Value>,
    /// Raw for the same reason as `watch_prs` (`prices_override`).
    #[serde(default)]
    prices: Option<toml::Value>,
    #[serde(default)]
    repos: BTreeMap<String, PathBuf>,
    #[serde(default)]
    hub: HubConfig,
    #[serde(default)]
    log: LogConfig,
    #[serde(default)]
    tells: TellsConfig,
    #[serde(default)]
    coordinator: CoordinatorConfig,
    #[serde(default)]
    coordinator_tick: TickConfig,
    #[serde(default)]
    doctor: DoctorConfig,
    #[serde(default)]
    sweep: SweepConfig,
    #[serde(default)]
    heavy: Option<HeavyConfig>,
    /// Raw for the same reason as `watch_prs` (`lower_priority`).
    #[serde(default)]
    priority: Option<toml::Value>,
    #[serde(default)]
    locks: Vec<LockEntry>,
    #[serde(default)]
    leads: BTreeMap<String, LeadDecl>,
    /// Raw for the same reason as `watch_prs` (`lead_limits`).
    #[serde(default)]
    lead_limits: Option<toml::Value>,
    /// `retire` as a raw value: the scalar hook path or the `[retire]` table. Kept loose so a
    /// shape `FleetConfig` would reject does not break the machine-only readers.
    #[serde(default)]
    retire: Option<toml::Value>,
    /// Raw for the same reason: a bad value fails the readers of the setting (`watch_prs`),
    /// not the host's `[repos]`.
    #[serde(default)]
    watch_prs: Option<toml::Value>,
    /// Raw for the same reason (`idle_repos`).
    #[serde(default)]
    idle: Option<toml::Value>,
    /// Raw for the same reason (`forge_kinds`).
    #[serde(default)]
    forge: Option<toml::Value>,
    /// Raw for the same reason (`phones_config`).
    #[serde(default)]
    phones: Option<toml::Value>,
    /// Raw for the same reason (`host_tick`).
    #[serde(default)]
    vars: Option<toml::Value>,
}

impl Machine {
    /// The machine file's `[retire] transcripts` switch: `true` only for `"delete"`, an error
    /// for a present but unknown value; the scalar `retire` form and an absent key keep.
    fn transcripts_delete(&self) -> Result<bool> {
        let Some(toml::Value::Table(t)) = &self.retire else {
            return Ok(false);
        };
        match t.get("transcripts") {
            None => Ok(false),
            Some(toml::Value::String(s)) if s == "keep" => Ok(false),
            Some(toml::Value::String(s)) if s == "delete" => Ok(true),
            Some(v) => {
                bail!("fleet.toml: retire.transcripts must be \"keep\" or \"delete\", got {v}")
            }
        }
    }
}

/// `[retire] transcripts = "delete"` in the machine's fleet.toml: whether the disk sweep takes
/// claude transcript leftovers. Default keep; a bad file or value is an error, as for
/// `sweep_config`.
pub fn retire_transcripts_delete(dir: &Path) -> Result<bool> {
    machine(dir)?.map_or(Ok(false), |m| m.transcripts_delete())
}

/// A `[[locks]]` entry: `notify` lists who hears when the host grants the lock called `name`.
#[derive(Deserialize)]
struct LockEntry {
    name: String,
    #[serde(default)]
    notify: Vec<String>,
}

/// The `notify` list of each `[[locks]]` entry of the machine's `fleet.toml` in `dir`, by lock
/// name. No file, no entry or no `notify`: no broadcast.
pub fn lock_notify(dir: &Path) -> Result<BTreeMap<String, Vec<String>>> {
    Ok(machine(dir)?
        .map(|m| m.locks)
        .unwrap_or_default()
        .into_iter()
        .filter(|l| !l.notify.is_empty())
        .map(|l| (l.name, l.notify))
        .collect())
}

/// The context size past which the coordinator is asked to rotate when the machine's fleet.toml
/// sets none (#1168: about 80% of a long session's cost is re-reading it; #2506: 400k was never
/// met, sessions compact before it).
pub const DEFAULT_ROTATE_AT_TOKENS: u64 = 150_000;

/// The same for a domain-lead: a lead stands at 93k to 147k after a compaction, so 150k would ask
/// it again within the hour (#2506).
pub const DEFAULT_LEAD_ROTATE_AT_TOKENS: u64 = 250_000;

/// The coordinator's threshold in context tokens: `[coordinator] rotate_at_tokens`, else
/// `DEFAULT_ROTATE_AT_TOKENS`.
pub fn coordinator_rotate_at_tokens(dir: &Path) -> Result<Option<u64>> {
    Ok(Some(
        coordinator_config(dir)?
            .rotate_at_tokens
            .unwrap_or(DEFAULT_ROTATE_AT_TOKENS),
    ))
}

/// The machine's threshold for domain-leads: the same key, else `DEFAULT_LEAD_ROTATE_AT_TOKENS`.
/// Implementers are never capped (`rotate::lead_rotations`).
pub fn lead_rotate_at_tokens(dir: &Path) -> Result<u64> {
    Ok(coordinator_config(dir)?
        .rotate_at_tokens
        .unwrap_or(DEFAULT_LEAD_ROTATE_AT_TOKENS))
}

/// What the repository checked out at `checkout` sets for its own leads, over the machine's:
/// `[coordinator] rotate_at_tokens` of its `.agent-fleet/fleet.toml`.
pub fn repo_rotate_at_tokens(checkout: &Path) -> Option<u64> {
    let src = std::fs::read_to_string(checkout.join(".agent-fleet/fleet.toml")).ok()?;
    let table: toml::Table = src.parse().ok()?;
    let set = table.get("coordinator")?.get("rotate_at_tokens")?;
    u64::try_from(set.as_integer()?).ok().filter(|n| *n > 0)
}

/// The machine's `[coordinator] model`, or none when unset or there is no fleet.toml.
pub fn coordinator_model(dir: &Path) -> Result<Option<String>> {
    Ok(coordinator_config(dir)?.model)
}

/// The text of `[coordinator] rules`, to append to the root's prompt; a missing file is an error.
pub fn coordinator_rules(dir: &Path) -> Result<Option<String>> {
    let Some(name) = coordinator_config(dir)?.rules else {
        return Ok(None);
    };
    let p = dir.join(&name);
    std::fs::read_to_string(&p)
        .map(Some)
        .with_context(|| format!("coordinator.rules: read {}", p.display()))
}

/// The machine's `[coordinator]`, or its defaults when there is no fleet.toml.
pub(crate) fn coordinator_config(dir: &Path) -> Result<CoordinatorConfig> {
    let c = machine(dir)?.map(|m| m.coordinator).unwrap_or_default();
    c.check()?;
    Ok(c)
}

/// The standing leads the machine's `[leads]` declares (#1265), none when there is no fleet.toml.
pub fn leads(dir: &Path) -> Result<BTreeMap<String, LeadDecl>> {
    Ok(machine(dir)?.map(|m| m.leads).unwrap_or_default())
}

/// The machine's `[lead_limits]`, none when there is no fleet.toml.
pub fn lead_limits(dir: &Path) -> Result<BTreeMap<String, LeadLimits>> {
    match machine(dir)?.and_then(|m| m.lead_limits) {
        Some(v) => v.try_into().context("lead_limits"),
        None => Ok(BTreeMap::new()),
    }
}

/// The smallest temp folder `doctor` lists, in bytes: `[doctor] temp_min_mb`, else the default.
pub fn temp_min_bytes(dir: &Path) -> Result<u64> {
    Ok(machine(dir)?
        .and_then(|m| m.doctor.temp_min_mb)
        .map_or(crate::tempscan::TEMP_MIN, |mb| mb << 20))
}

/// The machine's coordinator tick configuration, or its default when there is no fleet.toml.
pub fn tick_config(dir: &Path) -> Result<TickConfig> {
    let c = machine(dir)?
        .map(|m| m.coordinator_tick)
        .unwrap_or_default();
    c.check()?;
    Ok(c)
}

/// What `[update] follow` names: the commits this machine's self-update takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Follows {
    /// `origin/main` (on macOS, its newest published build).
    #[default]
    Main,
    /// The newest release tag.
    Releases,
}

/// The machine's `[update]` table.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpdateConfig {
    pub follow: Follows,
    /// `false`: no program made on GitHub is downloaded (#2374); the host builds. A release that
    /// does not know the key takes nothing, so it is written only once every host runs one that
    /// does.
    pub download: Option<bool>,
    /// The one release this machine takes, whatever `follow` says, an older one too (#2003).
    /// Written by hand until a command writes it. A release that does not know the key refuses
    /// the table and so takes nothing: an older program holds too.
    /// `hold = { release = "0.1.5", commit = "<40 hex>", since = "<RFC 3339>" }`.
    pub hold: Option<HeldRelease>,
}

/// The machine's `[update]`, `follow = "main"` when there is no fleet.toml or no table. Only this
/// table is read: a mistake in another, or a key a newer version knows, must not keep a host from
/// updating. An unknown value here, or a file that is no TOML, is an error: taking `main` for it
/// would move a machine past every release, for good.
pub fn update_config(dir: &Path) -> Result<UpdateConfig> {
    let p = file(dir);
    let src = match std::fs::read_to_string(&p) {
        Ok(src) => src,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e).with_context(|| format!("read {}", p.display())),
    };
    let mut table: toml::Table = toml::from_str(&src).with_context(|| p.display().to_string())?;
    let Some(update) = table.remove("update") else {
        return Ok(Default::default());
    };
    let update: UpdateConfig = update
        .try_into()
        .with_context(|| format!("{}: [update]", p.display()))?;
    if let Some(hold) = &update.hold {
        let full =
            |c: &str| c.len() == 40 && c.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if crate::version::triple(&hold.release).is_none() || !full(&hold.commit) {
            bail!(
                "{}: [update] hold wants a release like \"0.1.5\" and its full commit, not {:?} and {:?}",
                p.display(),
                hold.release,
                hold.commit
            );
        }
    }
    Ok(update)
}

/// The machine's `[watch_prs]`: which open PRs of each repository the fleet watches. No file or
/// no table, only ours.
pub fn watch_prs(dir: &Path) -> Result<WatchPrs> {
    match machine(dir)?.and_then(|m| m.watch_prs) {
        None => Ok(Default::default()),
        Some(v) => v
            .try_into()
            .with_context(|| file(dir).display().to_string()),
    }
}

/// The machine's `[prices]`: its own rows of the price table (`prices::Table::load`).
pub fn prices_override(dir: &Path) -> Result<Option<toml::Value>> {
    Ok(machine(dir)?.and_then(|m| m.prices))
}

/// The `kind` of each `[forge."owner/repo"]` of the machine's file. A key of one kind alone is read
/// by [`forge_entries`], so that a wrong one does not take the other entries with it.
pub fn forge_kinds(dir: &Path) -> Result<BTreeMap<String, String>> {
    #[derive(Deserialize)]
    struct Entry {
        kind: String,
    }
    let Some(v) = machine(dir)?.and_then(|m| m.forge) else {
        return Ok(Default::default());
    };
    let entries: BTreeMap<String, Entry> = v
        .try_into()
        .with_context(|| file(dir).display().to_string())?;
    Ok(entries.into_iter().map(|(n, e)| (n, e.kind)).collect())
}

/// Where a server's entry of `[forge]` says it is, each key as written.
#[derive(Debug, Clone, Deserialize)]
pub struct ForgeServer {
    pub kind: String,
    pub url: Option<String>,
    pub token_file: Option<String>,
    /// The jobs a merge wants a green build of; with none named nothing is merged.
    // lint-allow(wire): a key a person writes into the machine's file; an older binary ignores it and merges nothing there.
    pub required_jobs: Option<Vec<String>>,
}

/// The `[forge."owner/repo"]` entries of `kind`, a kind of server.
pub fn forge_entries(dir: &Path, kind: &str) -> Result<BTreeMap<String, ForgeServer>> {
    let Some(v) = machine(dir)?.and_then(|m| m.forge) else {
        return Ok(Default::default());
    };
    let entries: BTreeMap<String, ForgeServer> = v
        .try_into()
        .with_context(|| file(dir).display().to_string())?;
    Ok(entries
        .into_iter()
        .filter(|(_, e)| e.kind == kind)
        .collect())
}

/// The machine's `[idle.repos]`, none when there is no fleet.toml or no table. All of `[idle]`
/// is checked, so a misspelled `repos` is an error too and not an absent table.
pub fn idle_repos(dir: &Path) -> Result<IdleRepos> {
    match machine(dir)?.and_then(|m| m.idle) {
        None => Ok(Default::default()),
        Some(v) => v
            .try_into()
            .map(|idle: IdleConfig| idle.repos)
            .with_context(|| file(dir).display().to_string()),
    }
}

/// Whether this machine's host runs `coordinator tick` (#2233): yes, unless `[vars] host_tick` is
/// `"off"`. In `[vars]` because every other table refuses a key an older binary does not know.
pub fn host_tick(dir: &Path) -> Result<bool> {
    let vars = machine(dir)?.and_then(|m| m.vars);
    match vars.as_ref().and_then(|v| v.get("host_tick")) {
        None => Ok(true),
        Some(v) if v.as_str() == Some("on") => Ok(true),
        Some(v) if v.as_str() == Some("off") => Ok(false),
        Some(v) => bail!(
            "{}: [vars] host_tick is {v}: it takes \"on\" or \"off\"",
            file(dir).display()
        ),
    }
}

/// The machine's coordinator tell digest window, or its default when there is no fleet.toml.
pub fn tell_digest_sec(dir: &Path) -> Result<u64> {
    let c = machine(dir)?.map(|m| m.tells).unwrap_or_default();
    c.check()?;
    Ok(c.digest_sec)
}

/// Whether the machine's `[tells] quiet_to_leads` is on; a file that cannot be read says no.
pub fn tells_quiet(dir: Option<&Path>) -> bool {
    dir.and_then(|d| machine(d).ok().flatten())
        .is_some_and(|m| m.tells.quiet_to_leads)
}

/// The machine's `[sweep]`, or its defaults when there is no fleet.toml.
pub fn sweep_config(dir: &Path) -> Result<SweepConfig> {
    let c = machine(dir)?.map(|m| m.sweep).unwrap_or_default();
    c.check()?;
    Ok(c)
}

/// Whether agents' programs and heavy jobs run below the person's own programs (#2367): yes,
/// unless the machine's fleet.toml says `[priority] lower = false`. A file that cannot be read,
/// and any other value, leave it on.
pub fn lower_priority(dir: &Path) -> bool {
    let off = machine(dir)
        .ok()
        .flatten()
        .and_then(|m| m.priority)
        .and_then(|p| p.get("lower")?.as_bool())
        == Some(false);
    !off
}

/// [`lower_priority`] of this machine: one switch for every instance on it, as `[heavy]`.
pub fn lowers() -> bool {
    crate::fleet_config::machine_dir(crate::client::DEFAULT_INSTANCE)
        .is_none_or(|d| lower_priority(&d))
}

/// `[heavy]`. In the machine's fleet.toml (`fleet_config::heavy_config`) the section is the queue's
/// switch — absent, `run --heavy` runs at once and nothing queues. In a repository's it lists the
/// commands of that repository that are heavy.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeavyConfig {
    /// Admit a job beyond the first only while the 1-minute load per online core stays under
    /// this. Default 0.0: no load is under it, so a bare `[heavy]` runs one job at a time; a
    /// machine that wants jobs to overlap names a positive ceiling.
    #[serde(default = "default_heavy_load_per_core")]
    pub max_load_per_core: f64,
    /// Commands counted as heavy, which `hook bash` refuses outside the queue: the machine's
    /// (`heavy_commands`) and the repository's (`repo_heavy_commands`), both (`kill::queue` holds
    /// the pattern syntax). A binary from before this key refuses the whole file.
    #[serde(default)]
    pub commands: Vec<String>,
    /// On battery under this charge, in percent, no job of the queue starts (#2472); 0: never
    /// held. Default 30. A binary from before this key refuses the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_battery_percent: Option<u8>,
    /// A self-update waits behind every job and gives way when memory runs short, as on a
    /// machine with no load ceiling. A binary from before this key refuses the whole file.
    #[serde(default)]
    pub update_last: bool,
}

/// The default ceiling: none. A load ceiling cannot keep bursty jobs apart — on a 16-core host
/// one `cargo test` read 0.69/core 60 s in and fell to ~0.4/core between its phases, so a
/// ceiling of 1.0 admitted two more jobs a minute apart and the load peaked at 16.9 (#847).
pub const DEFAULT_HEAVY_LOAD_PER_CORE: f64 = 0.0;

pub const DEFAULT_MIN_BATTERY: u8 = 30;

fn default_heavy_load_per_core() -> f64 {
    DEFAULT_HEAVY_LOAD_PER_CORE
}

impl HeavyConfig {
    pub fn check(&self) -> Result<()> {
        if !self.max_load_per_core.is_finite() || self.max_load_per_core < 0.0 {
            bail!("heavy.max_load_per_core must be 0 or more");
        }
        if self.min_battery_percent.is_some_and(|p| p > 100) {
            bail!("heavy.min_battery_percent must be 100 or less");
        }
        Ok(())
    }
}

/// The machine's `[heavy]` as the queue's admission rule — `run --heavy` and the host's lock
/// report read it — or `None` when the section is absent: no switch, no queue, `--heavy` runs
/// at once. The memory floor is the machine report's (`Limits::default`), not a setting here.
pub fn heavy_config(dir: &Path) -> Result<Option<crate::heavy::Rule>> {
    machine(dir)?
        .and_then(|m| m.heavy)
        .map(|h| {
            h.check()?;
            Ok(crate::heavy::Rule {
                update_last: h.update_last,
                max_load_per_core: h.max_load_per_core,
                min_battery: h.min_battery_percent.unwrap_or(DEFAULT_MIN_BATTERY),
                min_memory_free: crate::state::Limits::default().min_memory_free,
            })
        })
        .transpose()
}

/// `[comeback] start`: whether the host starts the agents of the list itself after a crash
/// (#2215). Off unless the machine's file says `true`.
pub fn comeback_start(dir: &Path) -> bool {
    let table = machine(dir).ok().flatten().and_then(|m| m.comeback);
    table.and_then(|t| t.get("start")?.as_bool()) == Some(true)
}

/// The machine's `[heavy] commands`: none without the section or with a file that does not load.
pub fn heavy_commands(dir: &Path) -> Vec<String> {
    let heavy = machine(dir).ok().flatten().and_then(|m| m.heavy);
    heavy.map(|h| h.commands).unwrap_or_default()
}

/// `[heavy] commands` of the repository `cwd` is in: the nearest `.agent-fleet/fleet.toml` at or
/// above it. Only that key is read, so a file this binary would refuse for another one still
/// names its commands; none when there is no file or the key cannot be read.
pub fn repo_heavy_commands(cwd: &Path) -> Vec<String> {
    #[derive(Default, Deserialize)]
    struct Heavy {
        #[serde(default)]
        commands: Vec<String>,
    }
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        heavy: Heavy,
    }
    cwd.ancestors()
        .find_map(|d| std::fs::read_to_string(d.join(".agent-fleet/fleet.toml")).ok())
        .and_then(|src| toml::from_str::<File>(&src).ok())
        .map(|f| f.heavy.commands)
        .unwrap_or_default()
}

/// The `[repos]` of the fleet.toml text `src`.
pub(crate) fn repos_of(src: &str) -> Result<BTreeMap<String, PathBuf>> {
    Ok(toml::from_str::<Machine>(src)?.repos)
}

/// The `[repos]` of the machine's `fleet.toml` in `dir`: `owner/repo` → checkout. No file, none.
pub fn registered(dir: &Path) -> Result<BTreeMap<String, PathBuf>> {
    Ok(machine(dir)?.map(|m| m.repos).unwrap_or_default())
}

/// The host's `--repo` flags in its data dir, for a command that must serve a repository where
/// the host does: the flags are known to no other process.
const SERVED: &str = "served-repos.json";

/// Written at each start of the host, with no flags too: an older start's must not stay. Only
/// the host that holds the lock writes, for as long as it keeps what this returns: a second
/// host of the instance must not put its flags over the first one's. A write that fails leaves
/// the lock held: it says that the host runs.
pub(crate) async fn note_flags(
    data_dir: &Path,
    flags: &BTreeMap<String, PathBuf>,
) -> Result<crate::lock::Held> {
    std::fs::create_dir_all(data_dir)?;
    // Waited for a moment: at a self-update a child forked just before may hold it still.
    let lock = data_dir.join("served-repos.lock");
    let wait = std::time::Duration::from_secs(5);
    let held = crate::lock::lock_file(&lock, wait, "another host of this instance").await?;
    let noted = serde_json::to_vec(flags)
        .map_err(anyhow::Error::from)
        .and_then(|b| Ok(crate::files::write_private(data_dir, SERVED, &b)?));
    if let Err(e) = noted {
        flags_not_noted(&e);
    }
    Ok(held)
}

fn flags_not_noted(e: &anyhow::Error) {
    eprintln!(
        "agent-fleet host: --repo flags not noted, `merge --batch` reads those noted before: {e:#}"
    );
}

/// Who the host of this instance is, for a hub on the same data dir (#2500): a machine that
/// changed its name, or a host given one, is still the hub's own. Keys are typed on the
/// strength of it, so it is believed only while the very process that wrote it runs.
const HERE: &str = "host-here.json";

#[derive(Debug, PartialEq, serde::Serialize, Deserialize)]
struct Here {
    name: String,
    pid: u32,
    started: chrono::DateTime<chrono::Utc>,
    /// When [`SERVED`] beside it was written. A host from before this file, rolled back to by
    /// an exec, keeps pid and start and writes only that one.
    noted: (i64, i64),
    /// The hub it took as it started, one URL or a list, with no user or password (#2780). A
    /// host from before this field writes none, which says nothing of its hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hub: Option<String>,
}

/// `hub`, one URL or a list, as it may be written to a file.
pub(crate) fn no_login(hub: &str) -> String {
    let one = |u: &str| match reqwest::Url::parse(u.trim()) {
        Ok(mut u) if !u.username().is_empty() || u.password().is_some() => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        }
        _ => u.trim().to_string(),
    };
    hub.split(',').map(one).collect::<Vec<_>>().join(",")
}

fn served_written(data_dir: &Path) -> Option<(i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(data_dir.join(SERVED)).ok()?;
    Some((m.mtime(), m.mtime_nsec()))
}

/// Only for the host that holds the lock, after [`note_flags`]. Written only when it changes:
/// Linux reads a start off the boot time, which a stepped clock moves.
pub(crate) fn note_here(data_dir: &Path, name: &str, hub: &str) -> Result<()> {
    let pid = std::process::id();
    let here = Here {
        name: name.into(),
        pid,
        started: crate::platform::started_exact(pid).context("no start time of this process")?,
        noted: served_written(data_dir).context("its repositories are not noted")?,
        hub: Some(no_login(hub)),
    };
    let bytes = serde_json::to_vec(&here)?;
    if std::fs::read(data_dir.join(HERE)).ok().as_ref() != Some(&bytes) {
        crate::files::write_private(data_dir, HERE, &bytes)?;
    }
    Ok(())
}

/// The name of the host that provably runs on this computer on this data dir; `None` on any
/// doubt.
pub(crate) fn host_here(data_dir: &Path) -> Option<String> {
    running_here(data_dir).map(|here| here.name)
}

/// The hub of the host that [`host_here`] names, as that host wrote it.
pub(crate) fn host_hub(data_dir: &Path) -> Option<String> {
    running_here(data_dir)?.hub
}

fn running_here(data_dir: &Path) -> Option<Here> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let mut file = std::fs::File::open(data_dir.join(HERE)).ok()?;
    // SAFETY: geteuid only reads.
    if file.metadata().ok()?.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let here: Here = serde_json::from_slice(&bytes).ok()?;
    let is = served_written(data_dir) == Some(here.noted)
        && host_runs(data_dir).ok()?
        && crate::platform::started_exact(here.pid) == Some(here.started);
    is.then_some(here)
}

/// [`note_flags`], and the lock kept for as long as the process runs. A host that could not take
/// it asks again `every` so often: without it `setup` may take this host for gone and start a
/// second. With the lock it says `name`, for [`host_here`].
pub(crate) async fn hold_flags(
    data_dir: &Path,
    flags: &BTreeMap<String, PathBuf>,
    name: &str,
    hub: &str,
    every: std::time::Duration,
) {
    let say = |data_dir: &Path, name: &str, hub: &str| {
        if let Err(e) = note_here(data_dir, name, hub) {
            eprintln!("agent-fleet host: its name not noted for the hub's panes: {e:#}");
        }
    };
    let first = note_flags(data_dir, flags).await;
    if let Err(e) = &first {
        flags_not_noted(e);
    }
    if first.is_ok() {
        say(data_dir, name, hub);
    }
    let (data_dir, flags) = (data_dir.to_owned(), flags.clone());
    let (name, hub) = (name.to_owned(), hub.to_owned());
    tokio::spawn(async move {
        let mut held = first.ok();
        loop {
            tokio::time::sleep(every).await;
            if held.is_none() {
                held = note_flags(&data_dir, &flags).await.ok();
            }
            if held.is_some() {
                say(&data_dir, &name, &hub);
            }
        }
    });
}

/// Whether a host of this instance is proved to run on this computer: it holds the lock of its
/// flags for as long as it runs. A free lock alone proves nothing: a host of 0.1.2 takes none.
pub(crate) fn host_runs(data_dir: &Path) -> Result<bool> {
    let lock = data_dir.join("served-repos.lock");
    Ok(lock.exists() && crate::lock::try_lock(&lock)?.is_none())
}

/// Whether the lock's file is there and nobody holds it for the whole of `over`: of a host
/// that takes it, none runs. One look proves nothing: a host that restarts lets the lock go
/// until its new start takes it, so `over` must be longer than that.
pub(crate) async fn host_lock_stays_free(
    data_dir: &Path,
    over: std::time::Duration,
) -> Result<bool> {
    let lock = data_dir.join("served-repos.lock");
    let until = tokio::time::Instant::now() + over;
    loop {
        if !lock.exists() || crate::lock::try_lock(&lock)?.is_none() {
            return Ok(false);
        }
        if tokio::time::Instant::now() >= until {
            return Ok(true);
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

/// The checkouts the host of this instance serves, as another process reads them: `[repos]`
/// under the flags it noted, as `host::Config::checkouts_now` has them.
pub(crate) fn served(
    data_dir: &Path,
    config_dir: Option<&Path>,
) -> Result<BTreeMap<String, PathBuf>> {
    let mut all = match config_dir {
        Some(d) => registered(d)?,
        None => BTreeMap::new(),
    };
    let file = data_dir.join(SERVED);
    let bad = || format!("read {}", file.display());
    match std::fs::read(&file) {
        Ok(b) => {
            all.extend(serde_json::from_slice::<BTreeMap<String, PathBuf>>(&b).with_context(bad)?)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(bad),
    }
    Ok(all)
}

/// The repositories `coordinator tick` reads CI of: `served`, or `[repos]` alone when the note
/// of the host's flags cannot be read, which is said. A damaged note must not stop the tick, the
/// fleet's alarm path (#2012).
pub(crate) fn ci_repos(data_dir: &Path, config_dir: &Path) -> Result<BTreeMap<String, PathBuf>> {
    served(data_dir, Some(config_dir)).or_else(|e| {
        eprintln!("agent-fleet: tick: the host's repositories unknown: {e:#}");
        registered(config_dir)
    })
}

/// The multiplexer this machine's host runs its agents in: its fleet.toml's `mux`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MuxKind {
    #[default]
    Herdr,
    Orca,
    Tmux,
    #[serde(rename = "t3code")]
    T3Code,
}

/// `[t3code]` in the machine's fleet.toml: where T3 Code's MCP endpoint is, the file holding its
/// bearer token, and the T3 Code project (one repository) the fleet's threads live in.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct T3Config {
    pub url: String,
    pub token_file: PathBuf,
    pub project: String,
}

/// The machine's `[t3code]` section, when it has one and the file parses.
pub fn t3code_config(dir: &Path) -> Result<Option<T3Config>> {
    let p = dir.join("fleet.toml");
    let Ok(s) = std::fs::read_to_string(&p) else {
        return Ok(None);
    };
    let table: toml::Table = s.parse().with_context(|| format!("{}", p.display()))?;
    table
        .get("t3code")
        .map(|v| {
            T3Config::deserialize(v.clone()).with_context(|| format!("{}: t3code", p.display()))
        })
        .transpose()
}

/// `mux` in the machine's `fleet.toml` in `dir`: herdr when there is no file, no key, or a file
/// that does not parse (the host started on such a file before `mux` existed; the file's other
/// readers report it). Only a `mux` that names no multiplexer is refused.
pub fn mux_kind(dir: &Path) -> Result<MuxKind> {
    let p = dir.join("fleet.toml");
    let table = match std::fs::read_to_string(&p).map(|s| s.parse::<toml::Table>()) {
        Ok(Ok(t)) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(MuxKind::Herdr),
        Err(e) => {
            eprintln!("agent-fleet: read {}: {e}; mux is herdr", p.display());
            return Ok(MuxKind::Herdr);
        }
        Ok(Err(e)) => {
            eprintln!("agent-fleet: {}: {e}; mux is herdr", p.display());
            return Ok(MuxKind::Herdr);
        }
    };
    match table.get("mux") {
        None => Ok(MuxKind::Herdr),
        Some(v) => MuxKind::deserialize(v.clone()).with_context(|| format!("{}: mux", p.display())),
    }
}

#[cfg(test)]
mod served_tests {
    use super::*;

    /// A host that says it runs is never taken for gone: not when its flags cannot be written,
    /// and not when another held the lock as it started.
    #[tokio::test]
    async fn a_host_holds_its_lock_whatever_its_flags_file_does() {
        let dir = tempfile::tempdir().unwrap();
        let flags = BTreeMap::new();
        std::fs::create_dir(dir.path().join(SERVED)).unwrap();
        let held = note_flags(dir.path(), &flags).await.unwrap();
        assert!(host_runs(dir.path()).unwrap());

        let soon = std::time::Duration::from_millis(20);
        // Let go only after the second host's first wait for it is over.
        let second = async {
            tokio::time::sleep(std::time::Duration::from_secs(6)).await;
            drop(held);
        };
        tokio::join!(
            hold_flags(dir.path(), &flags, "box", "http://127.0.0.1:1", soon),
            second
        );
        for _ in 0..500 {
            if host_runs(dir.path()).unwrap() {
                return;
            }
            tokio::time::sleep(soon).await;
        }
        panic!("the second host never took the lock");
    }

    /// Keys are typed on the strength of it: each doubt is another computer (#2500).
    #[tokio::test]
    async fn a_host_is_here_only_while_the_process_that_said_so_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (at, flags) = (dir.path(), BTreeMap::new());
        let held = note_flags(at, &flags).await.unwrap();
        assert_eq!(host_here(at), None);
        note_here(at, "box", "http://u:pw@h:1, http://127.0.0.1:2").unwrap();
        assert_eq!(host_here(at).as_deref(), Some("box"));
        assert_eq!(
            host_hub(at).as_deref(),
            Some("http://h:1/,http://127.0.0.1:2")
        );
        // As a host from before the field wrote it: still this computer's host, of no known hub.
        let file = at.join(HERE);
        let new = std::fs::read(&file).unwrap();
        let mut old: serde_json::Value = serde_json::from_slice(&new).unwrap();
        old.as_object_mut().unwrap().remove("hub").unwrap();
        std::fs::write(&file, old.to_string()).unwrap();
        assert_eq!(host_here(at).as_deref(), Some("box"));
        assert_eq!(host_hub(at), None);
        std::fs::write(&file, new).unwrap();

        let said = std::fs::read(at.join(HERE)).unwrap();
        for (key, other) in [
            ("started", serde_json::json!("2020-01-01T00:00:00Z")),
            ("pid", serde_json::json!(u32::MAX / 2)),
        ] {
            let mut v: serde_json::Value = serde_json::from_slice(&said).unwrap();
            v[key] = other;
            std::fs::write(at.join(HERE), v.to_string()).unwrap();
            assert_eq!(host_here(at), None, "{key}");
        }
        std::fs::write(at.join(HERE), &said).unwrap();
        // The lock free: the file alone says nothing.
        drop(held);
        assert_eq!(host_here(at), None);
        // A host from before the file holds the lock, in this very process after an exec.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let _old = note_flags(at, &flags).await.unwrap();
        assert_eq!(host_here(at), None);
    }

    /// A host that execs itself lets the lock go and takes it again: that is no host gone.
    #[tokio::test]
    async fn a_lock_taken_again_within_the_time_is_no_host_gone() {
        let dir = tempfile::tempdir().unwrap();
        let ms = std::time::Duration::from_millis;
        assert!(!host_lock_stays_free(dir.path(), ms(0)).await.unwrap());
        drop(note_flags(dir.path(), &BTreeMap::new()).await.unwrap());
        assert!(host_lock_stays_free(dir.path(), ms(300)).await.unwrap());

        let again = async {
            tokio::time::sleep(ms(300)).await;
            note_flags(dir.path(), &BTreeMap::new()).await.unwrap()
        };
        let (free, _held) = tokio::join!(host_lock_stays_free(dir.path(), ms(5000)), again);
        assert!(!free.unwrap());
    }

    /// A flag wins over `[repos]`, and a start without flags takes the older ones back.
    #[tokio::test]
    async fn what_a_host_notes_of_its_flags_is_served_over_repos() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[repos]\n\"o/r\" = \"/from-toml\"\n\"o/t\" = \"/t\"\n",
        )
        .unwrap();
        let read = || served(dir.path(), Some(dir.path())).unwrap();
        let flags = [("o/r".to_string(), PathBuf::from("/flag"))].into();
        let first = note_flags(dir.path(), &flags).await.unwrap();
        assert_eq!(read()["o/r"], PathBuf::from("/flag"));
        let second = note_flags(dir.path(), &BTreeMap::new()).await;
        assert!(second.is_err(), "the first host still holds it");
        assert_eq!(read()["o/r"], PathBuf::from("/flag"));
        drop(first);
        assert_eq!(read()["o/t"], PathBuf::from("/t"));
        note_flags(dir.path(), &BTreeMap::new()).await.unwrap();
        assert_eq!(read()["o/r"], PathBuf::from("/from-toml"));
    }
}
