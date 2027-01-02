//! `agent-fleet dev`: a per-worktree dev environment from the repository's
//! `.agent-fleet/dev.toml`. Each worktree gets a slot (its own ports and values); its services run
//! as process groups whose pids, logs and env live in the data dir; infra runs once for all.
//! `docs/DEV.md` is the reference.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::client;
use crate::scan::Procs;

pub const CONFIG: &str = ".agent-fleet/dev.toml";
/// Where each Unix user publishes the slots they hold, so users on one machine share ports.
const SHARED: &str = "/var/tmp/agent-fleet-dev";
const INFRA_TIMEOUT: Duration = Duration::from_secs(120);
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_GRACE: Duration = Duration::from_secs(10);
// A test that sits this wait out shortens it, for its own thread only: every other test waits
// as the product does, so a slow machine misses no answer (#1563).
#[cfg(test)]
thread_local!(pub(crate) static SHORT_STOP_GRACE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) });
fn stop_grace() -> Duration {
    #[cfg(test)]
    if let Some(short) = SHORT_STOP_GRACE.get() {
        return short;
    }
    STOP_GRACE
}
const LOG_LINES: usize = 20;

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Start the infra, then the named services (`--api` or `api`, `--all` for every one); bare:
    /// the infra only. Refuses a port something else listens on, waits for health (on failure
    /// prints the log's last lines and exits non-zero) and prints the URLs.
    Up {
        #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
        services: Vec<String>,
    },
    /// Stop this worktree's services (the process group: TERM, then KILL), never the infra.
    Down {
        /// Also free the slot and drop this worktree's state and logs.
        #[arg(long)]
        release: bool,
    },
    /// Stop and start the named services; bare: every service `up` ever started here (the set
    /// survives a crash and `down`).
    Restart {
        #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
        services: Vec<String>,
    },
    /// Each service: running, healthy, and whether its env changed since it started.
    Status,
    /// Follow one service's log, or all of them.
    Logs { service: Option<String> },
    /// The [env] values for this worktree, one `KEY=value` per line.
    Env,
    /// Each service's URL.
    Url,
    /// Slot, id, ports, env and services as JSON.
    Info,
    /// Run the repository's `[db]` command with this worktree's env. `reset` and `drop` refuse a
    /// database name another worktree, or another user, also uses; `drop` then stops this
    /// worktree's services and frees its slot, as `down --release`.
    Db {
        #[arg(value_enum)]
        action: DbAction,
    },
    /// Run `[test.<name>]` with this worktree's env; the args go after its `run`.
    Test {
        name: String,
        #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
        args: Vec<String>,
    },
    /// The fleet's agents in this repository: worktree, slot, branch and the PR's health
    /// (checks, mergeable).
    Agents,
    /// Your open PRs across the connected repositories, with their health and the agent on each.
    Prs,
    /// Drop the slots of deleted worktrees whose services no longer run, with their state and
    /// logs. A deleted worktree whose services still run keeps its slot.
    Prune,
    /// Each worktree: branch, PR, commits not in the default branch, uncommitted files, its slot,
    /// ports and running services, and what `clean` would do with it.
    Ls {
        /// Only this `owner/repo`.
        #[arg(long)]
        repo: Option<String>,
    },
    /// Retire the finished worktrees and delete their branches: stop the leftover processes
    /// (TERM, then KILL after 5 s), remove each worktree (by the repository's retire script, the
    /// one `agent-fleet retire` runs; else `.agent-fleet/hook retire`; else `git worktree
    /// remove`) and delete the branches. A tree nobody owns and idle for 3 days goes the same
    /// way. A script that fails, or runs past 5 minutes, keeps its tree. A branch is finished when its tip is the head of one of
    /// your merged or closed PRs, is in the default branch, or is in `origin/<branch>`; one with
    /// an open PR or local-only commits never is. Else only a finished PR retires a worktree, and
    /// never the main checkout, a locked one, the one you are in, one an agent works in, or one
    /// with uncommitted files. Of the trees nobody owns also one whose uncommitted files the
    /// default branch all has goes. None goes that a person answered "keep" for. The processes left in a worktree it retires are stopped first;
    /// a herdr pane, an agent's processes and your own keep the worktree.
    Clean {
        /// Only this `owner/repo`.
        #[arg(long)]
        repo: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum DbAction {
    Setup,
    Reset,
    Drop,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    slots: Slots,
    #[serde(default)]
    env: BTreeMap<String, String>,
    infra: Option<Infra>,
    #[serde(default)]
    services: BTreeMap<String, Service>,
    db: Option<Db>,
    #[serde(default)]
    test: BTreeMap<String, Test>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Db {
    /// The database this worktree uses: what `reset` and `drop` check against other worktrees.
    name: String,
    setup: Option<String>,
    reset: Option<String>,
    drop: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Test {
    dir: Option<String>,
    run: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Slots {
    max: u32,
    step: u32,
    ports: BTreeMap<String, u16>,
}

impl Default for Slots {
    fn default() -> Self {
        Self {
            max: 31,
            step: 10,
            ports: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Infra {
    up: Option<String>,
    #[serde(default)]
    health: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    dir: Option<String>,
    before: Option<String>,
    run: String,
    health: Option<String>,
    #[serde(default = "default_timeout")]
    timeout: u64,
    url: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn default_timeout() -> u64 {
    60
}

impl Service {
    /// Every template of the service, with the key it sits under.
    fn templates(&self) -> Vec<(&'static str, &str)> {
        let mut v = vec![("run", self.run.as_str())];
        for (k, t) in [
            ("dir", &self.dir),
            ("before", &self.before),
            ("health", &self.health),
            ("url", &self.url),
        ] {
            if let Some(t) = t {
                v.push((k, t));
            }
        }
        v.extend(self.env.values().map(|t| ("env", t.as_str())));
        v
    }
}

/// What a template may name: `{slot}`, `{id}`, `{root}`, `{state}`, `{port.<name>}`.
struct Vars {
    slot: u32,
    id: String,
    root: String,
    state: String,
    ports: BTreeMap<String, u16>,
}

impl Vars {
    fn new(cfg: &Config, slot: u32, id: &str, root: &Path, state: &Path) -> Result<Self> {
        let ports = cfg
            .slots
            .ports
            .iter()
            .map(|(name, base)| {
                let p = u64::from(*base) + u64::from(cfg.slots.step) * u64::from(slot);
                let p = u16::try_from(p)
                    .map_err(|_| anyhow!("port {name} is {p} at slot {slot}, past 65535"))?;
                Ok((name.clone(), p))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            slot,
            id: id.to_string(),
            root: root.display().to_string(),
            state: state.display().to_string(),
            ports,
        })
    }
}

/// Fills the placeholders in `s`. Any other `{…}` (a shell's `${VAR}`) stays as it is.
fn render(s: &str, v: &Vars) -> Result<String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find('}') else { break };
        let val = match &rest[1..end] {
            "slot" => Some(v.slot.to_string()),
            "id" => Some(v.id.clone()),
            "root" => Some(v.root.clone()),
            "state" => Some(v.state.clone()),
            key => match key.strip_prefix("port.") {
                Some(name) => Some(
                    v.ports
                        .get(name)
                        .ok_or_else(|| anyhow!("unknown port {name:?}; [slots] ports names it"))?
                        .to_string(),
                ),
                None => None,
            },
        };
        match val {
            Some(val) => {
                out.push_str(&val);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// The port names a template refers to.
fn port_names(s: &str) -> impl Iterator<Item = &str> {
    s.split("{port.")
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
}

pub fn parse(text: &str) -> Result<Config> {
    let cfg: Config = toml::from_str(text).map_err(|e| anyhow!("{CONFIG}: {e}"))?;
    for name in cfg.services.keys() {
        if name == "all"
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        {
            bail!("{CONFIG}: service name {name:?}: letters, digits, - and _, and not \"all\"");
        }
    }
    // Every template must render at every slot: catches a misspelt port and an overflow now.
    let vars = Vars::new(
        &cfg,
        cfg.slots.max,
        "id",
        Path::new("/root"),
        Path::new("/state"),
    )
    .map_err(|e| anyhow!("{CONFIG}: [slots] {e}"))?;
    for (k, t) in &cfg.env {
        render(t, &vars).map_err(|e| anyhow!("{CONFIG}: env.{k}: {e}"))?;
    }
    for (k, t) in cfg.infra.iter().flat_map(|i| {
        i.up.iter()
            .map(|t| ("up", t))
            .chain(i.health.iter().map(|t| ("health", t)))
    }) {
        render(t, &vars).map_err(|e| anyhow!("{CONFIG}: infra.{k}: {e}"))?;
    }
    for (name, s) in &cfg.services {
        for (k, t) in s.templates() {
            render(t, &vars).map_err(|e| anyhow!("{CONFIG}: services.{name}.{k}: {e}"))?;
        }
    }
    if let Some(d) = &cfg.db {
        let all = [
            ("name", Some(&d.name)),
            ("setup", d.setup.as_ref()),
            ("reset", d.reset.as_ref()),
            ("drop", d.drop.as_ref()),
        ];
        for (k, t) in all.into_iter().filter_map(|(k, t)| Some((k, t?))) {
            render(t, &vars).map_err(|e| anyhow!("{CONFIG}: db.{k}: {e}"))?;
        }
    }
    for (name, t) in &cfg.test {
        let all = [("run", Some(&t.run)), ("dir", t.dir.as_ref())]
            .into_iter()
            .filter_map(|(k, t)| Some((k, t?)))
            .chain(t.env.values().map(|t| ("env", t)));
        for (k, t) in all {
            render(t, &vars).map_err(|e| anyhow!("{CONFIG}: test.{name}.{k}: {e}"))?;
        }
    }
    Ok(cfg)
}

/// The services named on the command line (`--api`, `api`, `--all`).
fn pick(args: &[String], cfg: &Config) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for a in args {
        let name = a.trim_start_matches('-');
        if name == "all" {
            out.extend(cfg.services.keys().cloned());
        } else if cfg.services.contains_key(name) {
            out.push(name.to_string());
        } else {
            let known: Vec<&str> = cfg.services.keys().map(String::as_str).collect();
            bail!("no service {a:?} in {CONFIG}; it has: {}", known.join(", "));
        }
    }
    let mut seen = BTreeSet::new();
    out.retain(|n| seen.insert(n.clone()));
    Ok(out)
}

/// What `restart` restarts: the named services, or the recorded set.
fn restart_set(asked: Vec<String>, recorded: &BTreeSet<String>) -> Vec<String> {
    if asked.is_empty() {
        recorded.iter().cloned().collect()
    } else {
        asked
    }
}

/// The lowest slot ≥ 1 that nobody holds.
fn choose(taken: &BTreeSet<u32>, max: u32) -> Option<u32> {
    (1..=max).find(|s| !taken.contains(s))
}

fn read_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).with_context(|| format!("read {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Temp file + rename. In a sticky shared directory the temp file is created anew (no symlink
/// followed), and the rename cannot replace another user's file.
fn write_json(path: &Path, v: &impl Serialize) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(serde_json::to_string_pretty(v)?.as_bytes())?;
    fs::rename(&tmp, path).with_context(|| format!("write {}", path.display()))
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

/// The machine-wide claims directory: created sticky and world-writable when missing; refused
/// when another user (not root) owns it, or anyone may write it without the sticky bit.
fn shared_dir(dir: &Path) -> Result<()> {
    if fs::symlink_metadata(dir).is_err() {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o1777))?;
    }
    let m = fs::symlink_metadata(dir)?;
    let open = m.mode() & 0o022 != 0 && m.mode() & 0o1000 == 0;
    if !m.is_dir() || (m.uid() != 0 && m.uid() != uid()) || open {
        bail!(
            "refusing {}: it must be a directory owned by root or you, sticky if others may \
             write it (sudo install -d -m 1777 {0})",
            dir.display()
        );
    }
    Ok(())
}

/// The slots other users published.
fn others(shared: &Path) -> BTreeSet<u32> {
    let mine = format!("{}.json", uid());
    fs::read_dir(shared)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.ends_with(".json") && !n.ends_with(DBS) && n != mine
        })
        .filter_map(|e| serde_json::from_slice::<Vec<u32>>(&fs::read(e.path()).ok()?).ok())
        .flatten()
        .collect()
}

/// The suffix of the files each user publishes their database names to, next to their slots.
const DBS: &str = ".dbs.json";

/// The users other than you who published `name` as a database they use, as `uid <n>`.
fn others_using(shared: &Path, name: &str) -> Vec<String> {
    let mine = format!("{}{DBS}", uid());
    fs::read_dir(shared)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            let user = n.strip_suffix(DBS).filter(|_| n != mine)?.to_string();
            let names: Vec<String> = serde_json::from_slice(&fs::read(e.path()).ok()?).ok()?;
            names
                .iter()
                .any(|x| x == name)
                .then(|| format!("uid {user}"))
        })
        .collect()
}

/// Where a user's slots live: `slots.json` (worktree path → claim) in their data dir, and the
/// shared directory every user's claims are published to.
struct Registry<'a> {
    dir: &'a Path,
    shared: &'a Path,
}

/// What a worktree holds in `slots.json` (#648): a slot — with the database it
/// uses once a worktree-opening `dev` command ran in a repo with `[db]` — or a
/// database name alone (a main checkout is slot 0 by convention and holds no
/// slot).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Claim {
    Slot {
        slot: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        db: Option<String>,
    },
    Db {
        db: String,
    },
}

impl Claim {
    fn slot(&self) -> Option<u32> {
        match self {
            Claim::Slot { slot, .. } => Some(*slot),
            Claim::Db { .. } => None,
        }
    }

    fn db(&self) -> Option<&str> {
        match self {
            Claim::Slot { db, .. } => db.as_deref(),
            Claim::Db { db } => Some(db),
        }
    }
}

/// A worktree's slot as the registry sees it (#648): `Claim` is the record,
/// `Slot` the state read off it and the disk.
#[derive(Debug, Clone, PartialEq)]
enum Slot {
    /// No claim.
    Free,
    /// A database name only — the main checkout's, which holds no slot.
    Db { db: String },
    /// A held slot, maybe with a database.
    Claimed { slot: u32, db: Option<String> },
    /// Its root is gone from disk; the slot is kept while its services run
    /// (`running` is populated only by `prune`; the other writers never see a
    /// `Gone`, and a release decides on liveness itself).
    Orphaned {
        slot: u32,
        db: Option<String>,
        running: Vec<String>,
    },
}

/// What moves a `Slot`; `slot_state` derives `Claimed`/`Orphaned` from the claim and the disk.
#[derive(Clone)]
enum SlotEvent {
    /// A dev command in a linked worktree asks for a slot.
    Claim { slot: u32 },
    /// A worktree-opening `dev` command ran in a repo with `[db]`: it records
    /// the rendered database name.
    UseDb(String),
    /// `down --release`, `clean`, `db drop` or `prune` frees the claim.
    Release,
    /// `prune` found the root gone, with `running` the services still up.
    Gone { running: Vec<String> },
}

impl Slot {
    /// The transition table; `None`: not a legal move, nothing changes. A
    /// second slot for a root that holds one (`claim` answers its own) is
    /// refused; a `Gone` of a busy orphan is kept `Orphaned`.
    fn next(&self, e: SlotEvent) -> Option<Slot> {
        use Slot as S;
        use SlotEvent as E;
        match (self, e) {
            (S::Free, E::Claim { slot }) => Some(S::Claimed { slot, db: None }),
            (S::Db { db }, E::Claim { slot }) => Some(S::Claimed {
                slot,
                db: Some(db.clone()),
            }),
            (S::Free | S::Db { .. }, E::UseDb(db)) => Some(S::Db { db }),
            (S::Claimed { slot, .. }, E::UseDb(db)) => Some(S::Claimed {
                slot: *slot,
                db: Some(db),
            }),
            (S::Claimed { .. } | S::Db { .. } | S::Orphaned { .. }, E::Release) => Some(S::Free),
            (S::Db { .. }, E::Gone { .. }) => Some(S::Free),
            (S::Claimed { .. } | S::Orphaned { .. }, E::Gone { running }) if running.is_empty() => {
                Some(S::Free)
            }
            (S::Claimed { slot, db } | S::Orphaned { slot, db, .. }, E::Gone { running }) => {
                Some(S::Orphaned {
                    slot: *slot,
                    db: db.clone(),
                    running,
                })
            }
            _ => None,
        }
    }
}

/// `root`'s slot state, read off its claim, whether the root exists, and the
/// services of its state dir still up (`running` is only asked of an orphan).
fn slot_state(claim: Option<&Claim>, root_exists: bool, running: Vec<String>) -> Slot {
    match claim {
        None => Slot::Free,
        Some(Claim::Db { db }) => Slot::Db { db: db.clone() },
        Some(Claim::Slot { slot, db }) if root_exists => Slot::Claimed {
            slot: *slot,
            db: db.clone(),
        },
        Some(Claim::Slot { slot, db }) => Slot::Orphaned {
            slot: *slot,
            db: db.clone(),
            running,
        },
    }
}

/// The claims on file: `slots.json` — today's `root -> claim`, a pre-#648 bare
/// `root -> slot` number — with a leftover `dbs.json` (root → database) folded in.
fn claims_in(dir: &Path) -> Result<BTreeMap<String, Claim>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Wire {
        Claim(Claim),
        Bare(u32),
    }
    let map: BTreeMap<String, Wire> = read_json(&dir.join("slots.json"))?;
    let mut claims: BTreeMap<String, Claim> = map
        .into_iter()
        .map(|(r, w)| {
            let c = match w {
                Wire::Claim(c) => c,
                Wire::Bare(slot) => Claim::Slot { slot, db: None },
            };
            (r, c)
        })
        .collect();
    for (root, db) in read_json::<BTreeMap<String, String>>(&dir.join("dbs.json"))? {
        match claims.get_mut(&root) {
            Some(Claim::Slot { db: d, .. }) => *d = Some(db),
            Some(Claim::Db { db: d }) => *d = db,
            None => {
                claims.insert(root, Claim::Db { db });
            }
        }
    }
    Ok(claims)
}

impl Registry<'_> {
    /// `claims_in` under `slots.lock`: a leftover `dbs.json` is folded into
    /// `slots.json` once, then removed.
    fn claims(&self) -> Result<BTreeMap<String, Claim>> {
        let claims = claims_in(self.dir)?;
        if self.dir.join("dbs.json").exists() {
            write_json(&self.dir.join("slots.json"), &claims)?;
            fs::remove_file(self.dir.join("dbs.json"))?;
        }
        Ok(claims)
    }

    /// The shared files are this user's published view of the claims — other
    /// users read them for their facts; this one derives them again on every
    /// claim and registry write, so a publish a crash interrupted is repaired
    /// by the next one. The caller holds the shared `.lock`.
    fn publish_locked(&self, claims: &BTreeMap<String, Claim>) -> Result<()> {
        let path = self.shared.join(format!("{}.json", uid()));
        let slots: BTreeSet<u32> = claims.values().filter_map(|c| c.slot()).collect();
        if read_json::<BTreeSet<u32>>(&path).unwrap_or_default() != slots {
            write_json(&path, &slots)?;
        }
        // Worktrees that are gone publish no database names.
        let dbs: BTreeSet<String> = claims
            .iter()
            .filter(|(r, _)| Path::new(r).exists())
            .filter_map(|(_, c)| c.db().map(str::to_string))
            .collect();
        let path = self.shared.join(format!("{}{DBS}", uid()));
        if read_json::<BTreeSet<String>>(&path).unwrap_or_default() != dbs {
            write_json(&path, &dbs)?;
        }
        Ok(())
    }

    /// The caller holds both locks: the claims file, then its shared view.
    fn save(&self, claims: &BTreeMap<String, Claim>) -> Result<()> {
        write_json(&self.dir.join("slots.json"), claims)?;
        self.publish_locked(claims)
    }

    /// This worktree's slot: the one it holds, else the lowest free one in every user's claims.
    fn claim(&self, root: &str, max: u32) -> Result<u32> {
        let _l = crate::lock::lock_blocking(&self.dir.join("slots.lock"))?;
        let mut claims = self.claims()?;
        shared_dir(self.shared)?;
        let _m = crate::lock::lock_blocking(&self.shared.join(".lock"))?;
        self.publish_locked(&claims)?;
        if let Some(slot) = claims.get(root).and_then(Claim::slot) {
            return Ok(slot);
        }
        let mut taken: BTreeSet<u32> = claims.values().filter_map(|c| c.slot()).collect();
        taken.extend(others(self.shared));
        let slot = choose(&taken, max)
            .ok_or_else(|| anyhow!("no free slot: all of 1..={max} are taken ([slots] max)"))?;
        let cur = slot_state(claims.get(root), Path::new(root).exists(), Vec::new());
        let Some(Slot::Claimed { db, .. }) = cur.next(SlotEvent::Claim { slot }) else {
            bail!("{root}: a second slot is refused");
        };
        claims.insert(root.to_string(), Claim::Slot { slot, db });
        self.save(&claims)?;
        Ok(slot)
    }

    /// Frees `root`'s slot and forgets its database.
    fn release(&self, root: &str) -> Result<()> {
        let _l = crate::lock::lock_blocking(&self.dir.join("slots.lock"))?;
        let mut claims = self.claims()?;
        let cur = slot_state(claims.get(root), Path::new(root).exists(), Vec::new());
        if cur.next(SlotEvent::Release).is_none() {
            return Ok(());
        }
        claims.remove(root);
        shared_dir(self.shared)?;
        let _m = crate::lock::lock_blocking(&self.shared.join(".lock"))?;
        self.save(&claims)
    }

    /// Removes the fleet's data folder of the instance of `root`, whose slot was freed, when it
    /// holds only a drained spool (#2623) and its agents' notes (#1290). A folder that stays is
    /// named in the answer, and `root` is kept so that `prune` asks again once the worktree is
    /// gone (#1902).
    fn note_released(&self, root: &str) -> Result<Option<String>> {
        let Some(folder) = instance_of(self.dir, root).filter(|d| d.is_dir()) else {
            return Ok(None);
        };
        // Held from the look at the claims to the removal, as `drop_instances` does.
        let _l = crate::lock::lock_blocking(&self.dir.join("slots.lock"))?;
        // Another worktree of the same name has the same instance.
        let id = id_of(Path::new(root));
        let is_claimed = self.claims()?.keys().any(|r| id_of(Path::new(r)) == id);
        if !is_claimed && client::remove_released_instance(&folder) {
            return Ok(None);
        }
        let path = self.dir.join(RELEASED);
        let mut roots: BTreeSet<String> = read_json(&path)?;
        roots.insert(root.to_string());
        write_json(&path, &roots)?;
        Ok(Some(format!(
            "kept {}: it holds more than a drained spool and agents' notes",
            folder.display()
        )))
    }

    /// Removes the data folder of each released worktree that is gone, where no claim has its
    /// name and it holds only a drained spool and agents' notes: with anything else, all stays.
    fn drop_instances(&self) -> Result<()> {
        let _l = crate::lock::lock_blocking(&self.dir.join("slots.lock"))?;
        let path = self.dir.join(RELEASED);
        let mut roots: BTreeSet<String> = read_json(&path)?;
        let claims = self.claims()?;
        let before = roots.len();
        roots.retain(|root| {
            if !matches!(Path::new(root).try_exists(), Ok(false)) {
                return true;
            }
            let id = id_of(Path::new(root));
            let is_claimed = claims.keys().any(|r| id_of(Path::new(r)) == id);
            if !is_claimed && let Some(dir) = instance_of(self.dir, root) {
                client::remove_released_instance(&dir);
            }
            false
        });
        if roots.len() == before {
            return Ok(());
        }
        write_json(&path, &roots)
    }

    /// Records that `root` uses the database `name`, and publishes it for the other users.
    fn use_db(&self, root: &str, name: &str) -> Result<()> {
        let _l = crate::lock::lock_blocking(&self.dir.join("slots.lock"))?;
        let mut claims = self.claims()?;
        if claims.get(root).and_then(Claim::db) == Some(name) {
            return Ok(());
        }
        let cur = slot_state(claims.get(root), Path::new(root).exists(), Vec::new());
        if cur.next(SlotEvent::UseDb(name.to_string())).is_none() {
            bail!("{root}: a worktree gone holds no database");
        }
        match claims.entry(root.to_string()).or_insert_with(|| Claim::Db {
            db: name.to_string(),
        }) {
            Claim::Slot { db, .. } => *db = Some(name.to_string()),
            Claim::Db { db } => *db = name.to_string(),
        }
        shared_dir(self.shared)?;
        let _m = crate::lock::lock_blocking(&self.shared.join(".lock"))?;
        self.save(&claims)
    }

    /// Who else uses the database `name`: your other worktrees that still exist, and other
    /// users.
    fn db_users(&self, root: &str, name: &str) -> Result<Vec<String>> {
        // The same order as `claim`/`release`/`use_db` — the claims file, then
        // its shared view: a snapshot taken before the lock would overwrite a
        // fresher publish.
        let _l = crate::lock::lock_blocking(&self.dir.join("slots.lock"))?;
        let claims = self.claims()?;
        let mut out: Vec<String> = claims
            .iter()
            .filter(|(r, c)| r.as_str() != root && c.db() == Some(name) && Path::new(r).exists())
            .map(|(r, _)| r.clone())
            .collect();
        if !claims.is_empty() || self.shared.exists() {
            shared_dir(self.shared)?;
            let _m = crate::lock::lock_blocking(&self.shared.join(".lock"))?;
            self.publish_locked(&claims)?;
        }
        out.extend(others_using(self.shared, name));
        Ok(out)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Recorded {
    /// Every service `up` started here: what a bare `restart` restarts.
    #[serde(default)]
    set: BTreeSet<String>,
    #[serde(default, deserialize_with = "runs")]
    running: BTreeMap<String, Run>,
}

/// `running` on disk: the `phase`-tagged `Run`, or a pre-#648 flat `pid`,
/// `started`, `env` — read as a running service. One without `started` is
/// dropped: without it the group can never be told from a reuser, and no
/// `Starting`/`Running` record may exist without it.
fn runs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Run>, D::Error> {
    #[derive(Deserialize)]
    struct Flat {
        pid: i32,
        started: Option<DateTime<Utc>>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Run(Run),
        Flat(Flat),
    }
    Ok(BTreeMap::<String, Entry>::deserialize(d)?
        .into_iter()
        .filter_map(|(name, e)| {
            let run = match e {
                Entry::Run(r) => r,
                Entry::Flat(f) => Run::Running(Group {
                    pid: f.pid,
                    started: f.started?,
                    env: f.env,
                }),
            };
            (!matches!(run, Run::Stopped)).then_some((name, run))
        })
        .collect())
}

/// What `state.json` records under `running`: one service's run and where it
/// is (#648). `Stopped` exists for the table; it is never stored — the entry's
/// absence is that state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Run {
    Stopped,
    /// Spawned; its health check has not passed. A `dev up` killed in the wait
    /// leaves this behind, and the group is as live as a `Running` one.
    Starting(Group),
    /// The health check passed, or the service has none.
    Running(Group),
    /// The health wait ended on an exit or a timeout and the group was stopped.
    /// `down` forgets it; a next `up` over it is a fresh attempt, not a refused
    /// one on a running service.
    Failed {
        why: String,
    },
}

/// The process group a `Starting`/`Running` service is: the leader's pid is
/// the group id, and its start time tells this group from a later one reusing
/// it. Never recorded without `started`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Group {
    pid: i32,
    started: DateTime<Utc>,
    env: BTreeMap<String, String>,
}

/// The moves a service's run can take; every writer feeds one to `Run::next`.
#[derive(Clone)]
enum RunEvent {
    /// `up`/`restart` spawned a fresh group.
    Up(Group),
    /// The health check passed, or the service has none.
    Healthy,
    /// The health wait ended: the group exited or the timeout ran out.
    Unhealthy { why: String },
    /// `down`/`restart`/`release`/`db drop` stops it.
    Down,
    /// Its group is dead or no longer provably this one (the read-time check).
    Gone,
}

impl Run {
    /// The transition table; `None`: not a legal move, nothing changes. An
    /// `Up` on a live service is refused — `start_each` prints its
    /// "already running" — as is a `Down` on `Stopped` or a `Gone` on
    /// `Stopped`/`Failed`; a `Down` on `Failed` clears the record.
    fn next(&self, e: RunEvent) -> Option<Run> {
        use Run as R;
        use RunEvent as E;
        match (self, e) {
            (R::Stopped | R::Failed { .. }, E::Up(group)) => Some(R::Starting(group)),
            (R::Starting(group), E::Healthy) => Some(R::Running(group.clone())),
            (R::Starting(_), E::Unhealthy { why }) => Some(R::Failed { why }),
            (R::Starting(_) | R::Running(_) | R::Failed { .. }, E::Down) => Some(R::Stopped),
            (R::Starting(_) | R::Running(_), E::Gone) => Some(R::Stopped),
            _ => None,
        }
    }

    /// The group the run has — `Starting` and `Running` only.
    fn group(&self) -> Option<&Group> {
        match self {
            Run::Starting(g) | Run::Running(g) => Some(g),
            _ => None,
        }
    }
}

fn alive(pgid: i32) -> bool {
    // SAFETY: signal 0 only checks that the group exists.
    pgid > 1 && unsafe { libc::kill(-pgid, 0) } == 0
}

/// The table can prove a group: it was read, and it reports start times. Where
/// either fails, `ours` fails open — "cannot tell" must keep a claim, not free
/// it or call a live group stopped.
fn inspectable(procs: &Procs) -> bool {
    !procs.0.is_empty() && procs.0.values().any(|p| p.started.is_some())
}

/// The group is still the one the service started: its leader runs with the recorded start
/// time, or, the leader gone, every member started after it. Anything else is a reused id.
fn ours(g: &Group, procs: &Procs) -> bool {
    let pgid = g.pid as u32;
    if let Some(leader) = procs.0.get(&pgid) {
        return leader.pgid == Some(pgid) && leader.started == Some(g.started);
    }
    let mut members = procs.0.values().filter(|p| p.pgid == Some(pgid)).peekable();
    members.peek().is_some() && members.all(|p| p.started.is_some_and(|s| s >= g.started))
}

/// TERM to the whole group, then KILL after the grace — signalled only while
/// it is still `g`: a group that exits and whose id is reused during the grace
/// gets nothing. `ours` runs at signal time, not at the caller's read.
fn stop(g: &Group) {
    if !ours(g, &Procs::read()) {
        return;
    }
    // SAFETY: kill only sends a signal; the negative pid is the group `ours` just verified.
    unsafe { libc::kill(-g.pid, libc::SIGTERM) };
    let t = Instant::now();
    while alive(g.pid) && t.elapsed() < stop_grace() {
        std::thread::sleep(Duration::from_millis(100));
    }
    if ours(g, &Procs::read()) {
        // SAFETY: same group, `ours` verified a read ago — alive alone would hit a reused id.
        unsafe { libc::kill(-g.pid, libc::SIGKILL) };
    }
}

/// Something listens on the port, or it cannot be bound.
fn busy(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300))
        .is_ok()
        || std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

fn sh(cmd: &str, dir: &Path, env: &BTreeMap<String, String>) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(cmd).current_dir(dir).envs(env);
    c
}

/// A health check passes: a URL answers 2xx, or a command exits 0.
async fn healthy(check: &str, dir: &Path, env: &BTreeMap<String, String>) -> bool {
    if check.starts_with("http://") || check.starts_with("https://") {
        return reqwest::Client::new()
            .get(check)
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
    }
    let c = tokio::process::Command::from(sh(check, dir, env));
    matches!(
        crate::kill::limited(c, CHECK_TIMEOUT).await,
        Ok(o) if o.status.success()
    )
}

fn tail(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(LOG_LINES);
    format!("--- {} ---\n{}", path.display(), lines[from..].join("\n"))
}

struct Worktree {
    root: PathBuf,
    main: bool,
    id: String,
    slot: u32,
    cfg: Config,
    vars: Vars,
    state: PathBuf,
}

fn git(args: &[&str]) -> Result<String> {
    let out = Command::new("git").args(args).output().context("run git")?;
    if !out.status.success() {
        bail!(
            "not in a git worktree: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A short stable name for the worktree: its directory name, lowercased, `_` for the rest.
/// The worktrees whose slot was freed and whose instance folder is still there.
const RELEASED: &str = "released.json";

/// The data folder of the fleet instance `dev-<id>` of the worktree at `root`, beside the
/// registry's `dir`.
fn instance_of(dir: &Path, root: &str) -> Option<PathBuf> {
    let name = format!("dev-{}", id_of(Path::new(root)));
    Some(client::instance_dir(dir.parent()?, &name))
}

fn id_of(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

impl Worktree {
    fn open(reg: &Registry) -> Result<Self> {
        let root = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?);
        let dirs = git(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ])?;
        let main = dirs.lines().next() == dirs.lines().nth(1);
        let file = root.join(CONFIG);
        let text = fs::read_to_string(&file).with_context(|| {
            format!("read {}; this repository has no dev setup", file.display())
        })?;
        let cfg = parse(&text)?;
        let id = id_of(&root);
        let slot = if main {
            0
        } else {
            reg.claim(&root.display().to_string(), cfg.slots.max)?
        };
        let state = reg.dir.join(format!("{slot}-{id}"));
        fs::create_dir_all(&state)?;
        let vars = Vars::new(&cfg, slot, &id, &root, &state)?;
        if let Some(db) = &cfg.db {
            reg.use_db(&root.display().to_string(), &render(&db.name, &vars)?)?;
        }
        Ok(Self {
            root,
            main,
            id,
            slot,
            cfg,
            vars,
            state,
        })
    }

    /// The state, with every service whose group is gone or no longer ours dropped.
    fn recorded(&self) -> Result<Recorded> {
        let mut rec: Recorded = read_json(&self.state.join("state.json"))?;
        let procs = Procs::read();
        let inspectable = inspectable(&procs);
        // The read-time `Gone`: where the table lists the move (a live run),
        // it applies when the group is dead or no longer provably this run's;
        // `Failed` has no group to check and stands. A table that cannot prove
        // anything drops nothing.
        rec.running.retain(|_, r| match r.next(RunEvent::Gone) {
            Some(_) => !inspectable || r.group().is_none_or(|g| ours(g, &procs)),
            None => true,
        });
        Ok(rec)
    }

    fn save(&self, rec: &Recorded) -> Result<()> {
        write_json(&self.state.join("state.json"), rec)
    }

    fn log(&self, name: &str) -> PathBuf {
        self.state.join(format!("{name}.log"))
    }

    /// [env], then the service's own env on top.
    fn env(&self, service: Option<&str>) -> Result<BTreeMap<String, String>> {
        self.env_with(service.map(|s| &self.cfg.services[s].env))
    }

    /// [env], then `own` on top.
    fn env_with(&self, own: Option<&BTreeMap<String, String>>) -> Result<BTreeMap<String, String>> {
        self.cfg
            .env
            .iter()
            .chain(own.into_iter().flatten())
            .map(|(k, t)| Ok((k.clone(), render(t, &self.vars)?)))
            .collect()
    }

    /// `dir` rendered against the root; the root itself when it is not set.
    fn dir(&self, dir: Option<&String>) -> Result<PathBuf> {
        Ok(match dir {
            Some(d) => self.root.join(render(d, &self.vars)?),
            None => self.root.clone(),
        })
    }

    fn url(&self, name: &str) -> Option<String> {
        let t = self.cfg.services[name].url.as_ref()?;
        render(t, &self.vars).ok()
    }

    /// The ports a service's templates name.
    fn ports_of(&self, name: &str) -> BTreeSet<u16> {
        self.cfg.services[name]
            .templates()
            .into_iter()
            .flat_map(|(_, t)| port_names(t))
            .filter_map(|n| self.vars.ports.get(n).copied())
            .collect()
    }

    fn dir_of(&self, name: &str) -> Result<PathBuf> {
        self.dir(self.cfg.services[name].dir.as_ref())
    }

    async fn infra(&self) -> Result<()> {
        let Some(infra) = &self.cfg.infra else {
            return Ok(());
        };
        let env = self.env(None)?;
        let checks: Vec<String> = infra
            .health
            .iter()
            .map(|t| render(t, &self.vars))
            .collect::<Result<_>>()?;
        let all_ok = || async {
            for c in &checks {
                if !healthy(c, &self.root, &env).await {
                    return Some(c.clone());
                }
            }
            None
        };
        if !checks.is_empty() && all_ok().await.is_none() {
            return Ok(());
        }
        if let Some(up) = &infra.up {
            let up = render(up, &self.vars)?;
            println!("infra: {up}");
            let st = sh(&up, &self.root, &env).stdin(Stdio::null()).status()?;
            if !st.success() {
                bail!("infra: `{up}` failed ({st})");
            }
        }
        let t = Instant::now();
        while let Some(failing) = all_ok().await {
            if t.elapsed() > INFRA_TIMEOUT {
                bail!(
                    "infra not healthy after {}s: {failing}",
                    INFRA_TIMEOUT.as_secs()
                );
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }

    /// Starts one service and waits for its health; on failure stops it again.
    async fn start(&self, name: &str, rec: &mut Recorded) -> Result<()> {
        // The table refuses `Up` on a live run; check before any side effect —
        // `start_each` prints the refusal, so reaching this is a bug, but a
        // bail here must not leave a spawned group behind.
        if matches!(
            rec.running.get(name),
            Some(Run::Starting(_) | Run::Running(_))
        ) {
            bail!("{name}: already running");
        }
        let s = &self.cfg.services[name];
        let env = self.env(Some(name))?;
        // Ports a running service of this worktree names are its own, not a clash.
        let held: BTreeSet<u16> = rec
            .running
            .iter()
            .filter(|(n, r)| {
                *n != name && r.group().is_some() && self.cfg.services.contains_key(*n)
            })
            .flat_map(|(n, _)| self.ports_of(n))
            .collect();
        for port in self.ports_of(name).difference(&held) {
            if busy(*port) {
                bail!("{name}: port {port} is in use by something else; not started");
            }
        }
        let dir = self.dir_of(name)?;
        let path = self.log(name);
        let log = OpenOptions::new().create(true).append(true).open(&path)?;
        if let Some(before) = &s.before {
            let before = render(before, &self.vars)?;
            println!("{name}: {before}");
            let st = sh(&before, &dir, &env)
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log.try_clone()?)
                .status()?;
            if !st.success() {
                bail!("{name}: `{before}` failed ({st})\n{}", tail(&path));
            }
        }
        let mut child = sh(&render(&s.run, &self.vars)?, &dir, &env)
            // A scratch hub or host stays in the scope of the command that started it.
            .env(crate::limits::DEV_SERVICE, "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0)
            .spawn()
            .with_context(|| format!("{name}: start"))?;
        let pid = child.id() as i32;
        // A run is recorded only with its leader's start — it is what tells this
        // group from a later one reusing its id, and `stop` signals nothing
        // without it. Unreadable: the fresh child is stopped, nothing recorded.
        let Some(started) = Procs::read().0.get(&(pid as u32)).and_then(|p| p.started) else {
            if child.try_wait()?.is_none() {
                // SAFETY: kill only sends a signal; the unreaped child still owns this pid.
                unsafe { libc::kill(-pid, libc::SIGTERM) };
                std::thread::spawn(move || child.wait());
            }
            bail!("{name}: its process's start time cannot be read; stopped");
        };
        let group = Group {
            pid,
            started,
            env: env.clone(),
        };
        let cur = rec.running.get(name).cloned().unwrap_or(Run::Stopped);
        let Some(next) = cur.next(RunEvent::Up(group.clone())) else {
            bail!("{name}: already running");
        };
        rec.running.insert(name.to_string(), next);
        self.save(rec)?;
        let Some(check) = &s.health else {
            let cur = rec.running.get(name).cloned().unwrap_or(Run::Stopped);
            if let Some(next) = cur.next(RunEvent::Healthy) {
                rec.running.insert(name.to_string(), next);
                self.save(rec)?;
            }
            println!("{name}: started (pid {pid})");
            return Ok(());
        };
        let check = render(check, &self.vars)?;
        let t = Instant::now();
        let failed = loop {
            if let Some(st) = child.try_wait()? {
                break format!("exited ({st})");
            }
            if healthy(&check, &dir, &env).await {
                let cur = rec.running.get(name).cloned().unwrap_or(Run::Stopped);
                if let Some(next) = cur.next(RunEvent::Healthy) {
                    rec.running.insert(name.to_string(), next);
                    self.save(rec)?;
                }
                println!("{name}: healthy (pid {pid})");
                return Ok(());
            }
            if t.elapsed() > Duration::from_secs(s.timeout) {
                break format!("not healthy after {}s: {check}", s.timeout);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        // Reap the leader as it dies, so the group does not linger as a zombie.
        std::thread::spawn(move || child.wait());
        stop(&group);
        let cur = rec.running.get(name).cloned().unwrap_or(Run::Stopped);
        if let Some(next) = cur.next(RunEvent::Unhealthy {
            why: failed.clone(),
        }) {
            rec.running.insert(name.to_string(), next);
            self.save(rec)?;
        }
        bail!("{name}: {failed}\n{}", tail(&path))
    }

    fn stop_all(&self, rec: &mut Recorded, only: Option<&[String]>) -> bool {
        let names: Vec<String> = rec
            .running
            .keys()
            .filter(|n| only.is_none_or(|o| o.contains(n)))
            .cloned()
            .collect();
        let mut all_stopped = true;
        for n in names {
            let run = rec.running.remove(&n).expect("listed");
            // `down` on the record; a `Failed` one has no group left to signal.
            if run.next(RunEvent::Down).is_none() {
                continue;
            }
            match run.group() {
                Some(g) => {
                    stop(g);
                    if alive(g.pid) {
                        all_stopped = false;
                        println!(
                            "{n}: could not stop the group (id {}); check it by hand",
                            g.pid
                        );
                    } else {
                        println!("{n}: stopped");
                    }
                }
                None => println!("{n}: stopped"),
            }
        }
        all_stopped
    }

    async fn start_each(&self, names: &[String], rec: &mut Recorded) -> Result<()> {
        for name in names {
            rec.set.insert(name.clone());
            // `up` on a live service is refused (the table's `Up` move): a
            // `Failed` one is not live and starts again.
            if matches!(
                rec.running.get(name),
                Some(Run::Starting(_) | Run::Running(_))
            ) {
                println!("{name}: already running");
                continue;
            }
            let r = self.start(name, rec).await;
            self.save(rec)?;
            r?;
        }
        Ok(())
    }

    /// `down --release`: stop every service, delete the state and logs, free the slot.
    fn release(&self, reg: &Registry) -> Result<()> {
        let _l = crate::lock::lock_blocking(&self.state.join("lock"))?;
        let mut rec = self.recorded()?;
        let all_stopped = self.stop_all(&mut rec, None);
        fs::remove_dir_all(&self.state)?;
        reg.release(&self.root.display().to_string())?;
        // A service that still runs may write to the instance: its folder is left alone.
        let kept = match all_stopped {
            true => reg.note_released(&self.root.display().to_string())?,
            false => None,
        };
        println!("released slot {}", self.slot);
        if let Some(kept) = kept {
            println!("{kept}");
        }
        Ok(())
    }

    /// Runs a `[db]` command; `reset` and `drop` first check nobody else uses the database.
    fn db(&self, reg: &Registry, action: DbAction) -> Result<()> {
        let db = self
            .cfg
            .db
            .as_ref()
            .ok_or_else(|| anyhow!("{CONFIG} has no [db]"))?;
        let (key, cmd) = match action {
            DbAction::Setup => ("setup", &db.setup),
            DbAction::Reset => ("reset", &db.reset),
            DbAction::Drop => ("drop", &db.drop),
        };
        let cmd = cmd
            .as_ref()
            .ok_or_else(|| anyhow!("{CONFIG} has no [db] {key}"))?;
        let name = render(&db.name, &self.vars)?;
        if !matches!(action, DbAction::Setup) {
            let users = reg.db_users(&self.root.display().to_string(), &name)?;
            if !users.is_empty() {
                bail!(
                    "refusing to {key} database {name}: also used by {}",
                    users.join(", ")
                );
            }
        }
        let cmd = render(cmd, &self.vars)?;
        println!("db {key}: {cmd}");
        let st = sh(&cmd, &self.root, &self.env(None)?).status()?;
        if !st.success() {
            bail!("db {key}: `{cmd}` failed ({st})");
        }
        if matches!(action, DbAction::Drop) {
            self.release(reg)?;
        }
        Ok(())
    }

    /// Replaces this process with `[test.<name>]`'s `run`, `args` appended.
    fn test(&self, name: &str, args: &[String]) -> Result<()> {
        let Some(t) = self.cfg.test.get(name) else {
            let known: Vec<&str> = self.cfg.test.keys().map(String::as_str).collect();
            bail!("no [test.{name}] in {CONFIG}; it has: {}", known.join(", "));
        };
        let run = render(&t.run, &self.vars)?;
        let mut test = sh(
            &format!("{run} \"$@\""),
            &self.dir(t.dir.as_ref())?,
            &self.env_with(Some(&t.env))?,
        );
        crate::seat::hand_on(&mut test);
        let err = test.arg("sh").args(args).exec();
        bail!("run sh: {err}")
    }

    fn print_urls(&self) {
        println!("slot {} ({})", self.slot, self.id);
        for name in self.cfg.services.keys() {
            if let Some(u) = self.url(name) {
                println!("{name:<12} {u}");
            }
        }
    }
}

/// This user's slot registry (`<data dir>/dev`) and the shared claims directory.
fn dirs() -> Result<(PathBuf, PathBuf)> {
    let dir = client::Paths::from_env(client::DEFAULT_INSTANCE)?
        .dir
        .join("dev");
    fs::create_dir_all(&dir)?;
    let shared = std::env::var_os("AGENT_FLEET_DEV_SHARED").map_or(SHARED.into(), PathBuf::from);
    Ok((dir, shared))
}

/// Worktree path → slot, for every linked worktree that holds one.
pub fn slots() -> Result<BTreeMap<String, u32>> {
    Ok(claims_in(&dirs()?.0)?
        .into_iter()
        .filter_map(|(r, c)| c.slot().map(|s| (r, s)))
        .collect())
}

/// The keys `root` may be registered under: as given, and with its symlinks resolved (what
/// `git rev-parse --show-toplevel` gives `dev up`).
fn keys(root: &Path) -> Vec<String> {
    let mut out = vec![root.display().to_string()];
    if let Ok(r) = fs::canonicalize(root) {
        out.push(r.display().to_string());
    }
    out
}

/// The services of the state dir `state` still running as started; `None` when
/// nothing can be proved either way — never "nothing running".
fn running_in(state: &Path, procs: &Procs) -> Option<Vec<String>> {
    Some(
        running_groups(state, procs)?
            .into_iter()
            .map(|(n, _)| n)
            .collect(),
    )
}

/// `running_in` with each service's group id.
fn running_groups(state: &Path, procs: &Procs) -> Option<Vec<(String, u32)>> {
    if !inspectable(procs) {
        return None;
    }
    let rec: Recorded = read_json(&state.join("state.json")).ok()?;
    Some(
        rec.running
            .iter()
            .filter_map(|(n, r)| {
                r.group()
                    .filter(|g| ours(g, procs))
                    .map(|g| (n.clone(), g.pid as u32))
            })
            .collect(),
    )
}

/// The pids of the services `dev up` runs for the worktree at `root`: members of a recorded
/// group that is still provably the one it started. Empty when nothing can be proved. The host
/// scan uses it only to stay quiet about them — it never makes a process killable.
pub fn service_pids(root: &Path, procs: &Procs) -> HashSet<u32> {
    let Some((dir, _)) = dirs().ok() else {
        return HashSet::new();
    };
    service_pids_in(&dir, root, procs)
}

fn service_pids_in(dir: &Path, root: &Path, procs: &Procs) -> HashSet<u32> {
    let Some(claims) = claims_in(dir).ok() else {
        return HashSet::new();
    };
    let Some((key, slot)) = keys(root)
        .into_iter()
        .find_map(|k| claims.get(&k).and_then(|c| c.slot().map(|s| (k, s))))
    else {
        return HashSet::new();
    };
    let state = dir.join(format!("{slot}-{}", id_of(Path::new(&key))));
    let pgids: HashSet<u32> = running_groups(&state, procs)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, g)| g)
        .collect();
    procs
        .0
        .iter()
        .filter(|(_, p)| p.pgid.is_some_and(|g| pgids.contains(&g)))
        .map(|(&pid, _)| pid)
        .collect()
}

/// A service of one worktree that a retire stops with its tree (#2014): recorded in that
/// tree's own dev state, its leader still running with the recorded start time. Stricter than
/// `down`, which also takes a group whose leader is gone.
pub struct Provable {
    pub name: String,
    /// The members of its process group.
    pub pids: BTreeSet<u32>,
}

/// Where a retire reads the dev claims: the machine's data dir, nothing created. A test names
/// its own, and reads none otherwise, never the claims of whoever runs it.
fn retire_dir() -> Option<PathBuf> {
    #[cfg(test)]
    return TEST_DIR.with_borrow(Clone::clone);
    #[cfg(not(test))]
    client::Paths::resolve(client::DEFAULT_INSTANCE)
        .ok()
        .map(|p| p.dir.join("dev"))
}

#[cfg(test)]
thread_local!(pub(crate) static TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) });

/// The state dir of the slot the worktree at `root` holds, under `dir`.
fn state_of(dir: &Path, root: &Path) -> Option<PathBuf> {
    let claims = claims_in(dir).ok()?;
    let (key, slot) = keys(root)
        .into_iter()
        .find_map(|k| claims.get(&k).and_then(|c| c.slot().map(|s| (k, s))))?;
    Some(dir.join(format!("{slot}-{}", id_of(Path::new(&key)))))
}

/// What `dev up` recorded as running for the worktree at `root`, provable or not.
fn recorded_of(root: &Path) -> Option<(PathBuf, Recorded)> {
    let state = state_of(&retire_dir()?, root)?;
    let rec = read_json(&state.join("state.json")).ok()?;
    Some((state, rec))
}

fn leads(g: &Group, procs: &Procs) -> bool {
    procs.0.contains_key(&(g.pid as u32)) && ours(g, procs)
}

/// Whether the worktree at `root` has `dev up` services on record.
pub fn has_services(root: &Path) -> bool {
    recorded_of(root).is_some_and(|(_, r)| r.running.values().any(|r| r.group().is_some()))
}

/// The services of the worktree at `root` that `procs` proves (`Provable`).
pub fn provable(root: &Path, procs: &Procs) -> Vec<Provable> {
    let Some((_, rec)) = recorded_of(root) else {
        return Vec::new();
    };
    rec.running
        .iter()
        .filter_map(|(name, r)| {
            let g = r.group().filter(|g| leads(g, procs))?;
            let pids = procs
                .0
                .iter()
                .filter(|(_, p)| p.pgid == Some(g.pid as u32))
                .map(|(&pid, _)| pid)
                .collect();
            Some(Provable {
                name: name.clone(),
                pids,
            })
        })
        .collect()
}

/// Stops those of `names` still proven, as `down` does (`stop`), and drops them from the
/// record; the ones that are gone.
pub async fn stop_services(root: &Path, names: Vec<String>) -> Result<Vec<String>> {
    let Some((state, _)) = recorded_of(root) else {
        return Ok(Vec::new());
    };
    tokio::task::spawn_blocking(move || {
        let _l = crate::lock::lock_blocking(&state.join("lock"))?;
        let mut rec: Recorded = read_json(&state.join("state.json"))?;
        let mut stopped = Vec::new();
        for name in names {
            let procs = Procs::read();
            let Some(g) = rec.running.get(&name).and_then(Run::group) else {
                continue;
            };
            if !leads(g, &procs) {
                continue;
            }
            stop(g);
            if !alive(g.pid) {
                rec.running.remove(&name);
                stopped.push(name);
            }
        }
        write_json(&state.join("state.json"), &rec)?;
        Ok(stopped)
    })
    .await?
}

/// The record `up` leaves for a service `name` of the worktree at `root`, under `dir`.
#[cfg(test)]
pub(crate) fn record_for_test(
    dir: &Path,
    slot: u32,
    root: &str,
    name: &str,
    pid: u32,
    started: DateTime<Utc>,
) {
    let mut claims: BTreeMap<String, u32> = read_json(&dir.join("slots.json")).unwrap();
    claims.insert(root.to_string(), slot);
    write_json(&dir.join("slots.json"), &claims).unwrap();
    let state = dir.join(format!("{slot}-{}", id_of(Path::new(root))));
    fs::create_dir_all(&state).unwrap();
    let mut rec = Recorded::default();
    let group = Group {
        pid: pid as i32,
        started,
        env: BTreeMap::new(),
    };
    rec.running.insert(name.to_string(), Run::Running(group));
    write_json(&state.join("state.json"), &rec).unwrap();
}

/// `dev ls`'s line for the worktree at `root` (`main`: the main checkout, slot 0): its slot,
/// ports and running services. `None` when it has no slot.
pub fn line(root: &Path, main: bool, procs: &Procs) -> Option<String> {
    line_in(&dirs().ok()?.0, root, main, procs)
}

fn line_in(dir: &Path, root: &Path, main: bool, procs: &Procs) -> Option<String> {
    let config = fs::read_to_string(root.join(CONFIG)).ok();
    let (key, slot) = if main {
        (root.display().to_string(), config.as_ref().map(|_| 0)?)
    } else {
        let claims = claims_in(dir).ok()?;
        keys(root)
            .into_iter()
            .find_map(|k| claims.get(&k).and_then(|c| c.slot().map(|s| (k, s))))?
    };
    let id = id_of(Path::new(&key));
    let state = dir.join(format!("{slot}-{id}"));
    let mut out = format!("slot {slot} ({id})");
    let cfg = config.as_deref().map(parse);
    match cfg.map(|c| c.and_then(|c| Vars::new(&c, slot, &id, root, &state))) {
        Some(Ok(v)) if !v.ports.is_empty() => {
            let ports: Vec<String> = v.ports.iter().map(|(n, p)| format!("{n} {p}")).collect();
            out += &format!(", ports {}", ports.join(", "));
        }
        Some(Err(e)) => out += &format!(", {CONFIG}: {e:#}"),
        _ => {}
    }
    out += &match running_in(&state, procs) {
        None => ", processes unknown".to_string(),
        Some(running) if running.is_empty() => ", nothing running".to_string(),
        Some(running) => format!(", running {}", running.join(", ")),
    };
    Some(out)
}

/// `dev down --release` for the worktree at `root`, from anywhere: stops its services, drops its
/// state and logs, frees its slot. `None` when it holds no slot.
pub fn release(root: &Path) -> Result<Option<String>> {
    let (dir, shared) = dirs()?;
    release_in(
        &Registry {
            dir: &dir,
            shared: &shared,
        },
        root,
    )
}

fn release_in(reg: &Registry, root: &Path) -> Result<Option<String>> {
    let claims = claims_in(reg.dir)?;
    let Some((key, slot)) = keys(root)
        .into_iter()
        .find_map(|k| claims.get(&k).and_then(|c| c.slot().map(|s| (k, s))))
    else {
        return Ok(None);
    };
    let state = reg.dir.join(format!("{slot}-{}", id_of(Path::new(&key))));
    let mut stopped = Vec::new();
    if state.is_dir() {
        let _l = crate::lock::lock_blocking(&state.join("lock"))?;
        let rec: Recorded = read_json(&state.join("state.json"))?;
        let procs = Procs::read();
        let mut kept = Vec::new();
        for (name, r) in &rec.running {
            let Some(g) = r.group() else { continue };
            let ours = ours(g, &procs);
            if ours {
                stop(g);
            }
            if alive(g.pid) {
                kept.push(name.clone());
            } else if ours {
                stopped.push(name.clone());
            }
        }
        // The claim, state and logs stay while a group — or an id the table
        // could not disprove — still runs: freeing it would orphan them for good.
        if !kept.is_empty() {
            return Ok(Some(format!(
                "kept slot {slot}: {} still running; stop them by hand",
                kept.join(", ")
            )));
        }
    }
    match fs::remove_dir_all(&state) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("remove {}", state.display()));
        }
        _ => {}
    }
    reg.release(&key)?;
    let kept = match reg.note_released(&key)? {
        Some(kept) => format!("; {kept}"),
        None => String::new(),
    };
    let stopped = match stopped.is_empty() {
        true => String::new(),
        false => format!(", stopped {}", stopped.join(", ")),
    };
    Ok(Some(format!("released slot {slot}{stopped}{kept}")))
}

/// What became of the claim of a worktree that is gone from disk.
#[derive(Debug, PartialEq)]
pub enum Gone {
    Freed(String),
    /// A service still runs, or nothing says it does not: the line names why.
    Kept(String),
}

impl Gone {
    fn line(self) -> String {
        match self {
            Gone::Freed(line) | Gone::Kept(line) => line,
        }
    }
}

/// `dev prune`: frees the claim, state and logs of each registered worktree that is gone from
/// disk and runs no service any more; one line per claim it drops or keeps as an orphan.
fn prune(reg: &Registry) -> Result<Vec<(String, Gone)>> {
    let claims = claims_in(reg.dir)?;
    let procs = Procs::read();
    let mut out = Vec::new();
    for (root, claim) in &claims {
        if let Some(gone) = prune_one(reg, root, claim, &procs)? {
            out.push((root.clone(), gone));
        }
    }
    reg.drop_instances()?;
    Ok(out)
}

/// `None` while the tree is there, or cannot be read: only a tree proven gone loses its claim.
fn prune_one(reg: &Registry, root: &str, claim: &Claim, procs: &Procs) -> Result<Option<Gone>> {
    if !matches!(Path::new(root).try_exists(), Ok(false)) {
        return Ok(None);
    }
    let running = match claim {
        Claim::Slot { slot, .. } => {
            let state = reg.dir.join(format!("{slot}-{}", id_of(Path::new(root))));
            running_in(&state, procs)
        }
        Claim::Db { .. } => Some(Vec::new()),
    };
    // The table cannot run on evidence the host could not provide.
    let Some(running) = running else {
        return Ok(Some(Gone::Kept(format!(
            "kept slot {} of {root} (deleted): processes unknown",
            claim.slot().unwrap_or_default()
        ))));
    };
    let cur = slot_state(Some(claim), false, running.clone());
    Ok(match cur.next(SlotEvent::Gone { running }) {
        Some(Slot::Free) => match claim {
            Claim::Slot { slot, .. } => Some(match release_in(reg, Path::new(root))? {
                Some(line) if line.starts_with("kept") => Gone::Kept(line),
                _ => Gone::Freed(format!("dropped slot {slot} of {root} (deleted)")),
            }),
            Claim::Db { .. } => {
                reg.release(root)?;
                Some(Gone::Freed(format!("dropped db claim of {root} (deleted)")))
            }
        },
        Some(Slot::Orphaned { slot, running, .. }) => Some(Gone::Kept(format!(
            "kept slot {slot} of {root} (deleted): {} still running; agent-fleet dev down cannot \
             reach it, stop them by hand",
            running.join(", ")
        ))),
        _ => None,
    })
}

/// `dev prune` for the host's sweep: every claim of this user whose worktree is gone.
pub fn prune_gone() -> Result<Vec<(String, Gone)>> {
    // A test's sweep never reaches the claims of whoever runs the tests.
    if cfg!(test) {
        return Ok(Vec::new());
    }
    let (dir, shared) = dirs()?;
    prune(&Registry {
        dir: &dir,
        shared: &shared,
    })
}

/// The claim of the one worktree at `root`, just removed. `None` when it holds none.
pub fn forget_gone(root: &str) -> Result<Option<Gone>> {
    let (dir, shared) = dirs()?;
    let reg = Registry {
        dir: &dir,
        shared: &shared,
    };
    forget_in(&reg, root)
}

fn forget_in(reg: &Registry, root: &str) -> Result<Option<Gone>> {
    let claims = claims_in(reg.dir)?;
    let Some(claim) = claims.get(root) else {
        return Ok(None);
    };
    prune_one(reg, root, claim, &Procs::read())
}

pub async fn run(cmd: &Cmd) -> Result<()> {
    let (dir, shared) = dirs()?;
    let reg = Registry {
        dir: &dir,
        shared: &shared,
    };
    if let Cmd::Prune = cmd {
        let lines: Vec<String> = prune(&reg)?.into_iter().map(|(_, g)| g.line()).collect();
        if lines.is_empty() {
            println!("nothing to prune");
        }
        for l in lines {
            println!("{l}");
        }
        return Ok(());
    }
    let w = Worktree::open(&reg)?;
    match cmd {
        Cmd::Ls { .. } | Cmd::Clean { .. } | Cmd::Agents | Cmd::Prs => {
            unreachable!("main runs ls, clean, agents and prs")
        }
        Cmd::Prune => unreachable!("handled above"),
        Cmd::Db { action } => w.db(&reg, *action)?,
        Cmd::Test { name, args } => w.test(name, args)?,
        Cmd::Up { services } => {
            let names = pick(services, &w.cfg)?;
            w.infra().await?;
            let _l = crate::lock::lock_blocking(&w.state.join("lock"))?;
            let mut rec = w.recorded()?;
            w.start_each(&names, &mut rec).await?;
            w.print_urls();
        }
        Cmd::Down { release: true } => w.release(&reg)?,
        Cmd::Down { release: false } => {
            let _l = crate::lock::lock_blocking(&w.state.join("lock"))?;
            let mut rec = w.recorded()?;
            w.stop_all(&mut rec, None);
            w.save(&rec)?;
        }
        Cmd::Restart { services } => {
            let asked = pick(services, &w.cfg)?;
            w.infra().await?;
            let _l = crate::lock::lock_blocking(&w.state.join("lock"))?;
            let mut rec = w.recorded()?;
            let names = restart_set(asked, &rec.set);
            w.stop_all(&mut rec, Some(&names));
            w.save(&rec)?;
            w.start_each(&names, &mut rec).await?;
            w.print_urls();
        }
        Cmd::Status => {
            let rec = w.recorded()?;
            println!("slot {} ({}) {}", w.slot, w.id, w.root.display());
            for (name, s) in &w.cfg.services {
                let run = rec.running.get(name);
                let group = run.and_then(Run::group);
                let mut line = match run {
                    Some(Run::Starting(_)) => {
                        format!("{name:<12} starting (pid {})", group.unwrap().pid)
                    }
                    Some(Run::Running(_)) => {
                        format!("{name:<12} running (pid {})", group.unwrap().pid)
                    }
                    Some(Run::Failed { why }) => format!("{name:<12} failed: {why}"),
                    _ => format!("{name:<12} stopped"),
                };
                if let (Some(g), Some(check)) = (group, &s.health) {
                    let ok = healthy(&render(check, &w.vars)?, &w.dir_of(name)?, &g.env).await;
                    line += if ok { ", healthy" } else { ", unhealthy" };
                }
                if group.is_some_and(|g| g.env != w.env(Some(name)).unwrap_or_default()) {
                    line += ", env changed since start";
                }
                println!("{line}");
            }
        }
        Cmd::Logs { service } => {
            let names: Vec<String> = match service {
                Some(s) => pick(std::slice::from_ref(s), &w.cfg)?,
                None => w.cfg.services.keys().cloned().collect(),
            };
            let files: Vec<PathBuf> = names
                .iter()
                .map(|n| w.log(n))
                .filter(|p| p.exists())
                .collect();
            if files.is_empty() {
                bail!("no logs yet; `dev up` writes them");
            }
            let err = Command::new("tail")
                .args(["-n", "50", "-F"])
                .args(&files)
                .exec();
            bail!("run tail: {err}");
        }
        Cmd::Env => {
            for (k, v) in w.env(None)? {
                println!("{k}={v}");
            }
        }
        Cmd::Url => {
            for name in w.cfg.services.keys() {
                if let Some(u) = w.url(name) {
                    println!("{name:<12} {u}");
                }
            }
        }
        Cmd::Info => {
            let rec = w.recorded()?;
            let services: BTreeMap<&String, serde_json::Value> = w
                .cfg
                .services
                .keys()
                .map(|n| {
                    let run = rec.running.get(n);
                    let pid = run.and_then(Run::group).map(|g| g.pid);
                    let phase = match run {
                        Some(Run::Starting(_)) => "starting",
                        Some(Run::Running(_)) => "running",
                        Some(Run::Failed { .. }) => "failed",
                        _ => "stopped",
                    };
                    (
                        n,
                        json!({ "running": pid.is_some(), "pid": pid, "phase": phase,
                                "url": w.url(n), "log": w.log(n) }),
                    )
                })
                .collect();
            let info = json!({
                "slot": w.slot, "id": w.id, "root": w.root, "main": w.main,
                "ports": w.vars.ports, "env": w.env(None)?, "services": services,
                "recorded": rec.set,
            });
            println!("{}", serde_json::to_string_pretty(&info)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Proc;

    const SAMPLE: &str = r#"
[slots]
max = 31
step = 10
ports = { api = 8990, web = 8991 }

[env]
DB_NAME = "app_{id}"
CACHE_DB = "{slot}"

[infra]
up = "docker compose up -d postgres redis"
health = ["pg_isready -h 127.0.0.1 -p 5435"]

[services.api]
dir = "server"
before = "make deps && make migrate"
run = "make serve PORT={port.api}"
health = "http://127.0.0.1:{port.api}/health"
timeout = 120
url = "http://localhost:{port.api}"

[services.web]
dir = "web"
run = "npm start"
env = { PORT = "{port.web}", API = "{port.api}" }
"#;

    #[test]
    fn the_issue_example_parses() {
        let c = parse(SAMPLE).unwrap();
        assert_eq!(c.slots.ports["web"], 8991);
        assert_eq!(c.services["api"].timeout, 120);
        assert_eq!(c.services["web"].timeout, 60);
        assert_eq!(c.infra.unwrap().health.len(), 1);
        // docs/DEV.md's minimal file and its `${VAR}` advice.
        let m = parse(
            "[slots]\nports = { api = 8990 }\n[services.api]\nrun = \"serve --port ${PORT}\"\n\
             env = { PORT = \"{port.api}\" }\n",
        )
        .unwrap();
        let v = Vars::new(&m, 2, "x", Path::new("/r"), Path::new("/s")).unwrap();
        assert_eq!(
            render(&m.services["api"].run, &v).unwrap(),
            "serve --port ${PORT}"
        );
        assert_eq!(render(&m.services["api"].env["PORT"], &v).unwrap(), "9010");
    }

    #[test]
    fn errors_name_the_line_or_the_key() {
        let e = parse("[slots]\nmax = 3\nstpe = 1\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("line 3"), "{e}");
        let e = parse("[services.a]\nrun = 1\n").unwrap_err().to_string();
        assert!(e.contains("line 2"), "{e}");
        let e = parse("[services.a]\nrun = \"x {port.nope}\"\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("services.a.run") && e.contains("nope"), "{e}");
        let e = parse("[slots]\nmax = 10\nstep = 10\nports = { a = 65500 }\n").unwrap_err();
        assert!(e.to_string().contains("65535"), "{e}");
        let e = parse("[services.all]\nrun = \"x\"\n").unwrap_err();
        assert!(e.to_string().contains("all"), "{e}");
    }

    #[test]
    fn templates_fill_known_names_and_leave_shell_braces() {
        let c = parse(SAMPLE).unwrap();
        let v = Vars::new(&c, 3, "c_99", Path::new("/w/c-99"), Path::new("/d/3-c_99")).unwrap();
        assert_eq!(
            render(
                "{root} {id} {slot} {state} {port.api} {port.web} ${HOME} {x",
                &v
            )
            .unwrap(),
            "/w/c-99 c_99 3 /d/3-c_99 9020 9021 ${HOME} {x"
        );
        assert!(render("{port.apx}", &v).is_err());
        assert_eq!(
            port_names("a {port.api} b {port.web}").collect::<Vec<_>>(),
            ["api", "web"]
        );
    }

    #[test]
    fn picks_services_by_flag_or_name() {
        let c = parse(SAMPLE).unwrap();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(pick(&s(&["--web"]), &c).unwrap(), ["web"]);
        assert_eq!(pick(&s(&["api", "--web"]), &c).unwrap(), ["api", "web"]);
        assert_eq!(pick(&s(&["--all"]), &c).unwrap(), ["api", "web"]);
        assert!(pick(&s(&["--db"]), &c).is_err());
    }

    #[test]
    fn restart_takes_the_named_services_or_the_recorded_set() {
        let set: BTreeSet<String> = ["api".into(), "web".into()].into();
        assert_eq!(restart_set(vec![], &set), ["api", "web"]);
        assert_eq!(restart_set(vec!["web".into()], &set), ["web"]);
    }

    #[test]
    fn the_lowest_free_slot_wins() {
        assert_eq!(choose(&[].into(), 3), Some(1));
        assert_eq!(choose(&[1, 3].into(), 3), Some(2));
        assert_eq!(choose(&[1, 2, 3].into(), 3), None);
    }

    #[test]
    fn claims_are_stable_and_skip_other_users() {
        let data = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        // Another user holds slot 1.
        fs::write(shared.path().join("4000000000.json"), "[1]").unwrap();
        let reg = Registry {
            dir: data.path(),
            shared: shared.path(),
        };
        assert_eq!(reg.claim("/w/a", 5).unwrap(), 2);
        assert_eq!(reg.claim("/w/b", 5).unwrap(), 3);
        assert_eq!(reg.claim("/w/a", 5).unwrap(), 2);
        let mine = shared.path().join(format!("{}.json", uid()));
        assert_eq!(
            fs::read_to_string(&mine)
                .unwrap()
                .split_whitespace()
                .collect::<String>(),
            "[2,3]"
        );
        reg.release("/w/a").unwrap();
        assert_eq!(
            fs::read_to_string(&mine)
                .unwrap()
                .split_whitespace()
                .collect::<String>(),
            "[3]"
        );
        assert_eq!(reg.claim("/w/c", 5).unwrap(), 2);
        assert!(reg.claim("/w/d", 3).is_err());
    }

    #[test]
    fn a_shared_dir_anyone_may_write_must_be_sticky() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("shared");
        shared_dir(&p).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().mode() & 0o7777, 0o1777);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(shared_dir(&p).is_err());
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        shared_dir(&p).unwrap();
    }

    #[test]
    fn the_run_table() {
        let t: DateTime<Utc> = "2026-12-15T10:00:00Z".parse().unwrap();
        let g = || Group {
            pid: 7,
            started: t,
            env: BTreeMap::new(),
        };
        let (stopped, starting, running, failed) = (
            Run::Stopped,
            Run::Starting(g()),
            Run::Running(g()),
            Run::Failed { why: "x".into() },
        );
        let states = [
            stopped.clone(),
            starting.clone(),
            running.clone(),
            failed.clone(),
        ];
        let events = [
            RunEvent::Up(g()),
            RunEvent::Healthy,
            RunEvent::Unhealthy { why: "x".into() },
            RunEvent::Down,
            RunEvent::Gone,
        ];
        let got: Vec<Vec<Option<Run>>> = states
            .iter()
            .map(|s| events.iter().map(|e| s.next(e.clone())).collect())
            .collect();
        assert_eq!(
            got,
            [
                // Stopped: up starts; nothing else moves it.
                [Some(starting.clone()), None, None, None, None],
                // Starting: healthy -> running, unhealthy -> failed, down/gone -> stopped.
                [
                    None,
                    Some(running.clone()),
                    Some(failed.clone()),
                    Some(stopped.clone()),
                    Some(stopped.clone())
                ],
                // Running: up is refused ("already running"); down/gone -> stopped.
                [
                    None,
                    None,
                    None,
                    Some(stopped.clone()),
                    Some(stopped.clone())
                ],
                // Failed: a new up is a fresh attempt; down forgets it.
                [
                    Some(starting.clone()),
                    None,
                    None,
                    Some(stopped.clone()),
                    None
                ],
            ]
        );
    }

    #[test]
    fn a_run_without_phase_or_start_is_shaped_or_dropped() {
        let text = r#"{"set": ["app"], "running": {
            "old": {"pid": 5, "started": "2026-12-15T10:00:00Z", "env": {"A": "b"}},
            "starting": {"phase": "starting", "pid": 6,
                         "started": "2026-12-15T10:00:00Z", "env": {}},
            "nostart": {"pid": 7, "started": null, "env": {}},
            "gone": {"phase": "stopped"}
        }}"#;
        let rec: Recorded = serde_json::from_str(text).unwrap();
        assert!(
            matches!(&rec.running["old"], Run::Running(g) if g.pid == 5 && g.env["A"] == "b"),
            "a pre-phase record is a running service"
        );
        assert!(matches!(&rec.running["starting"], Run::Starting(g) if g.pid == 6));
        assert!(
            !rec.running.contains_key("nostart"),
            "no run without a start"
        );
        assert!(!rec.running.contains_key("gone"), "stopped is never stored");
        let v = serde_json::to_value(&rec).unwrap();
        assert_eq!(v["running"]["old"]["phase"], "running");
        assert_eq!(v["running"]["old"]["pid"], 5);
    }

    #[test]
    fn only_the_group_the_service_started_is_ours() {
        let t = |s: i64| DateTime::from_timestamp(1_000_000 + s, 0);
        let p = |pgid: u32, started: i64| Proc {
            start: None,
            ppid: 1,
            cpu_ms: 0,
            rss_kb: 0,
            name: "sh".into(),
            cwd: None,
            deleted: false,
            args: None,
            started: t(started),
            pgid: Some(pgid),
            sid: None,
            zombie: false,
            service: None,
        };
        let run = Group {
            pid: 500,
            started: t(10).unwrap(),
            env: BTreeMap::new(),
        };
        let procs = |v: Vec<(u32, Proc)>| Procs(v.into_iter().collect());
        // The leader runs with the recorded start time.
        assert!(ours(&run, &procs(vec![(500, p(500, 10))])));
        // A new leader reuses the id.
        assert!(!ours(&run, &procs(vec![(500, p(500, 99))])));
        // The leader is gone; its children still run.
        assert!(ours(
            &run,
            &procs(vec![(501, p(500, 11)), (502, p(500, 10))])
        ));
        // The leader is gone, and a member of the group is older than it: another group.
        assert!(!ours(
            &run,
            &procs(vec![(501, p(500, 11)), (400, p(500, 5))])
        ));
        // Nobody is in the group.
        assert!(!ours(&run, &procs(vec![(500, p(7, 10))])));
    }

    #[test]
    fn this_repositorys_own_file_parses() {
        let c = parse(include_str!("../.agent-fleet/dev.toml")).unwrap();
        assert_eq!(c.services.keys().collect::<Vec<_>>(), ["host", "hub"]);
    }

    #[test]
    fn ids_are_short_and_safe() {
        assert_eq!(id_of(Path::new("/w/C-99.x")), "c_99_x");
    }
    /// A registry in temp dirs, and a service group recorded in `slot`'s state for `root`.
    fn served(reg: &Registry, root: &str, slot: u32, service: Option<u32>) {
        let state = reg.dir.join(format!("{slot}-{}", id_of(Path::new(root))));
        fs::create_dir_all(&state).unwrap();
        let mut rec = Recorded::default();
        if let Some(pid) = service {
            let started = Procs::read()
                .0
                .get(&pid)
                .and_then(|p| p.started)
                .expect("this host reports starts");
            rec.running.insert(
                "app".into(),
                Run::Running(Group {
                    pid: pid as i32,
                    started,
                    env: BTreeMap::new(),
                }),
            );
        }
        write_json(&state.join("state.json"), &rec).unwrap();
    }

    #[test]
    fn the_slot_table() {
        let free = Slot::Free;
        let db_only = Slot::Db { db: "x".into() };
        let claimed = |slot: u32, db: Option<&str>| Slot::Claimed {
            slot,
            db: db.map(str::to_string),
        };
        let orphan = |running: &[&str]| Slot::Orphaned {
            slot: 3,
            db: None,
            running: running.iter().map(|s| s.to_string()).collect(),
        };
        let states = [
            free.clone(),
            db_only.clone(),
            claimed(3, None),
            orphan(&[]),
            orphan(&["app"]),
        ];
        let events = [
            SlotEvent::Claim { slot: 4 },
            SlotEvent::UseDb("y".into()),
            SlotEvent::Release,
            SlotEvent::Gone { running: vec![] },
            SlotEvent::Gone {
                running: vec!["app".into()],
            },
        ];
        let got: Vec<Vec<Option<Slot>>> = states
            .iter()
            .map(|s| events.iter().map(|e| s.next(e.clone())).collect())
            .collect();
        assert_eq!(
            got,
            [
                // Free: claim gives a slot, use_db a name; release/gone are refused.
                [
                    Some(claimed(4, None)),
                    Some(Slot::Db { db: "y".into() }),
                    None,
                    None,
                    None
                ],
                // A db-only claim keeps its name into a claim; release/gone free it.
                [
                    Some(claimed(4, Some("x"))),
                    Some(Slot::Db { db: "y".into() }),
                    Some(free.clone()),
                    Some(free.clone()),
                    Some(free.clone())
                ],
                // Claimed: a second claim is refused; gone orphans it while services run.
                [
                    None,
                    Some(claimed(3, Some("y"))),
                    Some(free.clone()),
                    Some(free.clone()),
                    Some(Slot::Orphaned {
                        slot: 3,
                        db: None,
                        running: vec!["app".into()]
                    })
                ],
                // An idle orphan frees on release/gone; a busy one is refused.
                [
                    None,
                    None,
                    Some(free.clone()),
                    Some(free.clone()),
                    Some(orphan(&["app"]))
                ],
                [
                    None,
                    None,
                    Some(free.clone()),
                    Some(free.clone()),
                    Some(orphan(&["app"]))
                ],
            ]
        );
    }

    #[test]
    fn claims_hold_slot_and_db_in_one_file_and_heal_the_shared_view() {
        let data = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let reg = Registry {
            dir: data.path(),
            shared: shared.path(),
        };
        let dir = data.path().join("w");
        fs::create_dir(&dir).unwrap();
        let root = dir.display().to_string();
        let slot = reg.claim(&root, 5).unwrap();
        reg.use_db(&root, "appdb").unwrap();
        // One file holds slot and db; no dbs.json remains.
        let file: BTreeMap<String, serde_json::Value> =
            read_json(&data.path().join("slots.json")).unwrap();
        assert_eq!(file[&root]["slot"], slot);
        assert_eq!(file[&root]["db"], "appdb");
        assert!(!data.path().join("dbs.json").exists());
        // A publish a crash interrupted is repaired by the next read.
        let mine = shared.path().join(format!("{}.json", uid()));
        fs::write(&mine, "[]").unwrap();
        reg.claim(&root, 5).unwrap();
        assert_eq!(read_json::<BTreeSet<u32>>(&mine).unwrap(), [slot].into());
        // And the database names' shared view heals the same way.
        let dbs = shared.path().join(format!("{}{DBS}", uid()));
        fs::write(&dbs, "[]").unwrap();
        reg.claim(&root, 5).unwrap();
        assert_eq!(
            read_json::<BTreeSet<String>>(&dbs).unwrap(),
            ["appdb".to_string()].into()
        );
    }

    #[test]
    fn the_old_two_file_state_is_folded_into_the_claims() {
        let data = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let reg = Registry {
            dir: data.path(),
            shared: shared.path(),
        };
        let dir = data.path().join("w");
        fs::create_dir(&dir).unwrap();
        let root = dir.display().to_string();
        write_json(
            &data.path().join("slots.json"),
            &BTreeMap::from([(root.clone(), 2)]),
        )
        .unwrap();
        write_json(
            &data.path().join("dbs.json"),
            &BTreeMap::from([(root.clone(), "appdb".to_string())]),
        )
        .unwrap();
        assert_eq!(reg.claim(&root, 5).unwrap(), 2, "the held slot stands");
        assert!(!data.path().join("dbs.json").exists());
        let claims = claims_in(data.path()).unwrap();
        assert_eq!(claims[&root].slot(), Some(2));
        assert_eq!(claims[&root].db(), Some("appdb"));
    }

    /// A service's process group, reaped as it dies (as `dev up` does), so `stop` sees it go.
    fn group() -> u32 {
        let mut child = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        std::thread::spawn(move || child.wait());
        pid
    }

    /// #1563: the shipped grace between TERM and KILL.
    #[test]
    fn a_group_has_ten_seconds_between_term_and_kill() {
        assert_eq!(STOP_GRACE, Duration::from_secs(10));
    }

    #[test]
    fn a_group_that_ignores_term_is_killed_after_the_grace() {
        // This group never leaves on TERM: the stop waits the whole grace.
        SHORT_STOP_GRACE.set(Some(Duration::from_secs(2)));
        let mut child = Command::new("sh")
            .args(["-c", "trap '' TERM; echo ready; sleep 60"])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        // Read before the stop: a TERM that comes before the trap is set ends `sh` (#2536).
        let mut ready = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut ready,
        )
        .unwrap();
        assert_eq!(ready, "ready\n");
        std::thread::spawn(move || child.wait());
        let started = Procs::read()
            .0
            .get(&pid)
            .and_then(|p| p.started)
            .expect("this host reports starts");
        let t = Instant::now();
        stop(&Group {
            pid: pid as i32,
            started,
            env: BTreeMap::new(),
        });
        assert!(
            t.elapsed() >= stop_grace(),
            "killed before the grace was over"
        );
        // The reaper thread takes a beat to wait() the dead leader.
        let t = Instant::now();
        while alive(pid as i32) && t.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(pid as i32));
    }

    #[test]
    fn stop_signals_only_while_the_group_is_the_recorded_one() {
        let pid = group();
        // A group whose recorded start is not its leader's is never signalled,
        // however alive the id is.
        stop(&Group {
            pid: pid as i32,
            started: DateTime::from_timestamp(1, 0).unwrap(),
            env: BTreeMap::new(),
        });
        assert!(alive(pid as i32), "not ours: nothing signalled");
        let started = Procs::read()
            .0
            .get(&pid)
            .and_then(|p| p.started)
            .expect("this host reports starts");
        stop(&Group {
            pid: pid as i32,
            started,
            env: BTreeMap::new(),
        });
        let t = Instant::now();
        while alive(pid as i32) && t.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(pid as i32));
        // And once it is gone, stopping it again is a no-op, not a signal.
        stop(&Group {
            pid: pid as i32,
            started,
            env: BTreeMap::new(),
        });
    }

    #[test]
    fn a_released_slots_instance_folder_goes_once_it_holds_only_a_drained_spool() {
        let (data, shared, trees) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let dir = data.path().join("dev");
        fs::create_dir(&dir).unwrap();
        let reg = Registry {
            dir: &dir,
            shared: shared.path(),
        };
        let folder = |name: &str| data.path().join("instances").join(format!("dev-{name}"));
        let release = |name: &str, file: &str, text: &str| {
            let tree = trees.path().join(name);
            fs::create_dir(&tree).unwrap();
            let root = tree.display().to_string();
            let slot = reg.claim(&root, 5).unwrap();
            served(&reg, &root, slot, None);
            fs::create_dir_all(folder(name)).unwrap();
            fs::write(folder(name).join("spool.lock"), "").unwrap();
            fs::write(folder(name).join(file), text).unwrap();
            release_in(&reg, &tree).unwrap().unwrap()
        };
        let said = release("empty", "spool.jsonl", "");
        assert!(
            !folder("empty").exists() && !said.contains("kept"),
            "{said}"
        );
        for (name, file, text) in [("unsent", "spool.jsonl", "{}\n"), ("full", "brief.md", "")] {
            let said = release(name, file, text);
            assert!(folder(name).join(file).exists());
            assert!(said.contains("more than a drained spool"), "{said}");
        }
        // The line was sent since: the folder goes once the tree is gone.
        fs::write(folder("unsent").join("spool.jsonl"), "").unwrap();
        prune(&reg).unwrap();
        assert!(folder("unsent").exists(), "its tree is there");
        for name in ["unsent", "full"] {
            fs::remove_dir(trees.path().join(name)).unwrap();
        }
        prune(&reg).unwrap();
        assert!(!folder("unsent").exists());
        assert!(folder("full").exists(), "it holds more than a spool");
    }

    #[test]
    fn a_released_slots_instance_folder_goes_with_its_agents_notes_and_nothing_else_does() {
        let (data, shared, trees, outside) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let dir = data.path().join("dev");
        fs::create_dir(&dir).unwrap();
        let reg = Registry {
            dir: &dir,
            shared: shared.path(),
        };
        let folder = |name: &str| data.path().join("instances").join(format!("dev-{name}"));
        // A claimed tree whose instance a Claude Code agent wrote its notes in.
        let claimed = |name: &str| {
            let tree = trees.path().join(name);
            fs::create_dir(&tree).unwrap();
            let root = tree.display().to_string();
            let slot = reg.claim(&root, 5).unwrap();
            served(&reg, &root, slot, None);
            let dir = folder(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("spool.lock"), "").unwrap();
            fs::write(dir.join("spool.jsonl"), "").unwrap();
            crate::context_snapshot::store_context(
                &dir,
                "agent:h/s/a",
                &serde_json::json!({"session_id": "x",
                    "context_window": {"current_usage": {"input_tokens": 1}}}),
            );
            let still = crate::signal::still_file(&dir, "agent:h/s/a");
            fs::create_dir_all(still.parent().unwrap()).unwrap();
            fs::write(still, "").unwrap();
            tree
        };
        let notes = |name: &str| {
            let dir = folder(name);
            crate::context_snapshot::context_file(&dir, "agent:h/s/a").is_file()
                && crate::signal::still_file(&dir, "agent:h/s/a").is_file()
        };

        let tree = claimed("done");
        claimed("running");
        let said = release_in(&reg, &tree).unwrap().unwrap();
        assert!(!folder("done").exists() && !said.contains("kept"), "{said}");
        prune(&reg).unwrap();
        assert!(notes("running"), "its slot is claimed");

        for (name, file, text) in [("more", "brief.md", ""), ("unsent", "spool.jsonl", "{}\n")] {
            let tree = claimed(name);
            fs::write(folder(name).join(file), text).unwrap();
            let said = release_in(&reg, &tree).unwrap().unwrap();
            assert!(said.contains("more than a drained spool"), "{said}");
            fs::remove_dir(&tree).unwrap();
            prune(&reg).unwrap();
            assert!(notes(name), "{name}: all stays");
            assert!(folder(name).join("spool.lock").exists());
        }

        // A link of a note folder's name is not that folder.
        let tree = claimed("linked");
        fs::write(outside.path().join("theirs"), "").unwrap();
        fs::remove_dir_all(folder("linked").join("said")).unwrap();
        std::os::unix::fs::symlink(outside.path(), folder("linked").join("said")).unwrap();
        release_in(&reg, &tree).unwrap();
        assert!(folder("linked").join("claude-context").is_dir());
        assert!(outside.path().join("theirs").exists());
    }

    #[test]
    fn prune_drops_deleted_worktrees_whose_services_stopped_and_keeps_the_rest() {
        let (data, shared, live) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let reg = Registry {
            dir: data.path(),
            shared: shared.path(),
        };
        let live = live.path().display().to_string();
        let gone = data.path().join("gone").display().to_string();
        let busy = data.path().join("busy").display().to_string();
        let pid = group();
        for (root, service) in [(&live, None), (&gone, None), (&busy, Some(pid))] {
            let slot = reg.claim(root, 5).unwrap();
            served(&reg, root, slot, service);
        }
        let lines: Vec<String> = (prune(&reg).unwrap().into_iter())
            .map(|(_, g)| g.line())
            .collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("dropped slot 2 of ") && l.contains("gone"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("kept slot 3") && l.contains("app still"))
        );
        let slots = claims_in(data.path()).unwrap();
        let mut kept = vec![&busy, &live];
        kept.sort();
        assert_eq!(slots.keys().collect::<Vec<_>>(), kept);
        assert!(
            !data.path().join("2-gone").exists(),
            "its state and logs go too"
        );
        // Once its service is down, the deleted worktree's slot goes as well.
        assert_eq!(
            release_in(&reg, Path::new(&busy)).unwrap().unwrap(),
            "released slot 3, stopped app"
        );
        assert!(prune(&reg).unwrap().is_empty());
    }

    #[test]
    fn a_removed_tree_loses_its_claim_and_a_running_service_keeps_it() {
        let (data, shared, live) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let reg = Registry {
            dir: data.path(),
            shared: shared.path(),
        };
        let live = live.path().display().to_string();
        let gone = data.path().join("gone").display().to_string();
        let busy = data.path().join("busy").display().to_string();
        let pid = group();
        for (root, service) in [(&live, None), (&gone, None), (&busy, Some(pid))] {
            let slot = reg.claim(root, 5).unwrap();
            served(&reg, root, slot, service);
        }
        assert_eq!(forget_in(&reg, &live).unwrap(), None, "the tree is there");
        assert!(matches!(
            forget_in(&reg, &gone).unwrap(),
            Some(Gone::Freed(_))
        ));
        let kept = forget_in(&reg, &busy).unwrap();
        assert!(
            matches!(&kept, Some(Gone::Kept(l)) if l.contains("app still")),
            "{kept:?}"
        );
        assert_eq!(forget_in(&reg, &gone).unwrap(), None, "no claim left");
        assert_eq!(claims_in(data.path()).unwrap().len(), 2);
        release_in(&reg, Path::new(&busy)).unwrap();
    }

    #[test]
    fn a_running_services_group_members_are_its_worktrees_service_pids() {
        let data = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = tempfile::tempdir().unwrap();
        let reg = Registry {
            dir: data.path(),
            shared: shared.path(),
        };
        let key = root.path().display().to_string();
        let slot = reg.claim(&key, 5).unwrap();
        let state = data
            .path()
            .join(format!("{slot}-{}", id_of(Path::new(&key))));
        fs::create_dir_all(&state).unwrap();
        let pid = group();
        let started = Procs::read().0[&pid].started.unwrap();
        let g = Group {
            pid: pid as i32,
            started,
            env: BTreeMap::new(),
        };
        let mut rec = Recorded::default();
        rec.running.insert("web".into(), Run::Running(g.clone()));
        write_json(&state.join("state.json"), &rec).unwrap();
        let procs = Procs::read();
        assert_eq!(
            service_pids_in(data.path(), root.path(), &procs),
            HashSet::from([pid])
        );
        // A worktree with no slot has none.
        let other = tempfile::tempdir().unwrap();
        assert!(service_pids_in(data.path(), other.path(), &procs).is_empty());
        stop(&g);
    }

    #[test]
    fn prune_drops_a_deleted_worktrees_db_claim_too() {
        let data = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let reg = Registry {
            dir: data.path(),
            shared: shared.path(),
        };
        let gone = data.path().join("main").display().to_string();
        reg.use_db(&gone, "appdb").unwrap();
        let lines: Vec<String> = (prune(&reg).unwrap().into_iter())
            .map(|(_, g)| g.line())
            .collect();
        assert_eq!(lines, [format!("dropped db claim of {gone} (deleted)")]);
        assert!(claims_in(data.path()).unwrap().is_empty());
        // And the published name is unpublished on the next write.
        let dbs = shared.path().join(format!("{}{DBS}", uid()));
        let live = data.path().join("live");
        fs::create_dir(&live).unwrap();
        reg.claim(&live.display().to_string(), 5).unwrap();
        assert_eq!(
            read_json::<BTreeSet<String>>(&dbs).unwrap(),
            BTreeSet::new()
        );
    }

    #[test]
    fn release_stops_a_worktrees_services_and_frees_its_slot_from_anywhere() {
        let (data, shared, root) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        fs::set_permissions(shared.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let reg = Registry {
            dir: data.path(),
            shared: shared.path(),
        };
        let r = root.path().display().to_string();
        let pid = group();
        let slot = reg.claim(&r, 5).unwrap();
        served(&reg, &r, slot, Some(pid));
        fs::create_dir_all(root.path().join(".agent-fleet")).unwrap();
        fs::write(
            root.path().join(CONFIG),
            "[slots]\nstep = 10\nports = { api = 21000 }\n[services.app]\nrun = \"x\"\n",
        )
        .unwrap();
        let line = line_in(data.path(), root.path(), false, &Procs::read()).unwrap();
        assert!(line.ends_with(", ports api 21010, running app"), "{line}");
        assert_eq!(
            release_in(&reg, root.path()).unwrap().unwrap(),
            "released slot 1, stopped app"
        );
        assert!(!alive(pid as i32));
        assert_eq!(
            line_in(data.path(), root.path(), false, &Procs::read()),
            None
        );
        assert_eq!(
            release_in(&reg, root.path()).unwrap(),
            None,
            "no slot: nothing to do"
        );
        let main = line_in(data.path(), root.path(), true, &Procs::read()).unwrap();
        assert!(main.starts_with("slot 0 (") && main.contains("api 21000, nothing running"));
    }
}
