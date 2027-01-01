//! The host's disk: the breakdown (the roots it measures, worktrees and declared caches, never
//! the rest of home; `dust` over them within one budget; the split of cache use into each
//! agent's own dirs), and the disk sweep (`sweep_once` and the job it runs off the scan loop).

use super::*;
use crate::cleared::Cleared;
use crate::held_checkout::{Look, Record, holds};
use crate::sweep::Keep;

/// The expensive disk-use breakdown (`dust`, never du) is refreshed at most this often.
pub(super) const DUST_EVERY: Duration = Duration::from_secs(30 * 60);

/// The report whose breakdown the hub has: it accepted that `host.health` itself (#1526).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Listed {
    /// The list's `breakdown_at`.
    measured: DateTime<Utc>,
    /// The `Host::stream` it was sent under.
    stream: Instant,
    at: Instant,
}

/// One `host.health` about to go out: what decides whether it repeats the breakdown.
#[derive(Debug, Clone, Copy)]
pub(super) struct Listing {
    pub measured: Option<DateTime<Utc>>,
    pub stream: Option<Instant>,
    pub at: Instant,
}

impl Listing {
    /// Whether this report may leave the list out: the hub accepted the same one, and its event
    /// stream has not ended since, so it is the same hub with the same log. In doubt the list
    /// goes in, and at least every `DUST_EVERY` whatever this host believes.
    pub(super) fn leaves_out(&self, listed: Option<Listed>) -> bool {
        listed.is_some_and(|l| {
            self.measured == Some(l.measured)
                && self.stream == Some(l.stream)
                && self.at.duration_since(l.at) < DUST_EVERY
        })
    }

    /// What the hub has after this report. One it did not accept (spooled, refused, lost) leaves
    /// that in doubt.
    pub(super) fn sent(&self, listed: Option<Listed>, accepted: bool) -> Option<Listed> {
        if !accepted {
            None
        } else if self.leaves_out(listed) {
            listed
        } else {
            Some(Listed {
                measured: self.measured?,
                stream: self.stream?,
                at: self.at,
            })
        }
    }
}

/// One whole breakdown's budget (#248): roots it has not reached when this runs out keep the
/// size they last measured, and are tried first next time.
const DUST_TIMEOUT: Duration = Duration::from_secs(10);

/// The build and download caches every toolchain fills, relative to home (#248). With herdr's
/// worktrees and `IOS_CACHE_ROOTS` these are everything the breakdown measures: no other path
/// in home is ever opened, so no TCC folder or network volume can make macOS ask the user for
/// access.
const CACHE_ROOTS: [&str; 5] = [
    ".cache",
    ".npm",
    ".bun/install/cache",
    ".cargo/registry",
    "Library/Caches/agent-fleet",
];

/// The caches the `ios` check preset adds (`[checks] ios = true`, #255): Xcode's builds and
/// simulators, Maestro, Playwright's browsers and agents' headless Chrome profiles.
const IOS_CACHE_ROOTS: [&str; 5] = [
    ".maestro",
    "Library/Caches/ms-playwright",
    "Library/Developer/Xcode/DerivedData",
    "Library/Developer/CoreSimulator/Devices",
    "Library/Application Support/Google/Chrome-headless",
];

/// What one breakdown measures: each `<repo>/<name>` worktree under `worktrees` (or a worktree
/// made straight in it, which has its own `.git`), each served checkout's `.claude/worktrees`
/// (Claude Code's subagent worktrees), and the
/// `CACHE_ROOTS` present under `home`, with `IOS_CACHE_ROOTS` when `ios`. A symlink is never a
/// root (dust follows one handed to it), and nothing on a mount home is not on is (#240).
fn disk_roots(
    home: &Path,
    worktrees: &Path,
    checkouts: &[PathBuf],
    mounts: &HashSet<PathBuf>,
    ios: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let real_dir = |p: &Path| {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) && !foreign(p, home, mounts)
    };
    let dirs = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| real_dir(p))
            .collect()
    };
    let mut trees: Vec<PathBuf> = if real_dir(worktrees) {
        dirs(worktrees)
            .into_iter()
            .flat_map(|r| {
                if r.join(".git").exists() {
                    vec![r]
                } else {
                    dirs(&r)
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    trees.extend(
        checkouts
            .iter()
            .map(|c| c.join(".claude").join("worktrees"))
            .filter(|p| real_dir(p)),
    );
    trees.sort();
    let ios_roots: &[&str] = if ios { &IOS_CACHE_ROOTS } else { &[] };
    let mut caches: Vec<PathBuf> = CACHE_ROOTS
        .iter()
        .chain(ios_roots)
        .map(|c| home.join(c))
        .filter(|p| real_dir(p))
        .collect();
    caches.sort();
    (trees, caches)
}

/// `p` sits on a mount that `home` is not on: a network volume such as ~/OrbStack's NFS, or
/// any other disk. Decided from the mount table alone — a `stat` of the mount would itself be
/// the access macOS asks the user about (#240).
fn foreign(p: &Path, home: &Path, mounts: &HashSet<PathBuf>) -> bool {
    mounts
        .iter()
        .any(|m| p.starts_with(m) && !home.starts_with(m))
}

/// The `dust` argv for one scan: a JSON byte report of each root at `depth`, capped at `lines`
/// entries. No path ever appears in a filter — only `disk_roots`' do.
/// Roots go as `OsString`s: a non-UTF-8 name survives to dust unmangled.
fn dust_args(roots: &[PathBuf], lines: usize, depth: usize) -> Vec<std::ffi::OsString> {
    // `-x`: a mount nested deeper inside a root is never descended (#240).
    let mut args: Vec<std::ffi::OsString> = ["-j", "-x", "-o", "b", "-P", "-d"]
        .map(std::ffi::OsString::from)
        .into();
    args.push(depth.to_string().into());
    args.push("-n".into());
    args.push(lines.to_string().into());
    args.extend(roots.iter().map(|r| r.as_os_str().to_os_string()));
    args
}

/// One `dust` run's stdout, niced and bounded at `limit`; `None` when it cannot run or fails.
async fn dust_output(
    roots: &[PathBuf],
    lines: usize,
    depth: usize,
    limit: Duration,
) -> Option<String> {
    if roots.is_empty() {
        return None;
    }
    let mut run = tokio::process::Command::new("nice");
    run.args(["-n", "10", "dust"])
        .args(dust_args(roots, lines, depth));
    let out = crate::kill::limited(run, limit).await.ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn dust_scan(
    roots: &[PathBuf],
    label: &str,
    lines: usize,
    limit: Duration,
) -> Vec<DiskEntry> {
    let Some(s) = dust_output(roots, lines, 0, limit).await else {
        return Vec::new();
    };
    let mut entries = crate::stats::parse_dust_json(label, &s);
    if entries.is_empty() && roots.len() == 1 {
        // One root at depth 0: dust drops the "(total)" wrapper; the top node is the root.
        entries = crate::stats::parse_dust_self(label, &s);
    }
    entries
}

/// A cache root measured one directory deep, split into provably agent-owned directories and
/// the rest. Direct children only: attribution is by the directory's name, never by guessing at
/// what a nested path belongs to.
async fn cache_dust_scan(
    root: &Path,
    agents: &BTreeMap<String, Option<String>>,
    limit: Duration,
) -> Vec<DiskEntry> {
    let roots = [root.to_path_buf()];
    let Some(s) = dust_output(&roots, 4096, 1, limit).await else {
        return Vec::new();
    };
    split_cache_dust(root, &s, agents)
}

/// `measured` plus the swap files' size and `other`: whatever of `used` nothing measured
/// accounts for. Neither is a walk. Zero lines are left out; clones counted twice can make
/// `measured` exceed `used`, and then there is no `other`.
fn with_swap_and_other(mut measured: Vec<DiskEntry>, swap: u64, used: u64) -> Vec<DiskEntry> {
    let sum: u64 = measured.iter().map(|e| e.bytes).sum::<u64>() + swap;
    for (name, bytes) in [("swap", swap), ("other", used.saturating_sub(sum))] {
        if bytes > 0 {
            measured.push(DiskEntry {
                root: name.into(),
                path: name.into(),
                bytes,
                agent: None,
            });
        }
    }
    measured
}

/// Split one `.cache` depth-1 dust report into the agent-owned direct children it can prove
/// through spawn records, plus the unowned remainder as the root's entry. Attributed bytes are
/// subtracted once, so the breakdown never double-counts them.
fn split_cache_dust(
    root: &Path,
    json: &str,
    agents: &BTreeMap<String, Option<String>>,
) -> Vec<DiskEntry> {
    let Some(total) = crate::stats::parse_dust_self("cache", json).pop() else {
        return Vec::new();
    };
    let mut owned = Vec::new();
    let mut owned_bytes = 0u64;
    for mut e in crate::stats::parse_dust_json("cache", json) {
        let Some(dir) = Path::new(&e.path).file_name().map(|n| n.to_string_lossy()) else {
            continue;
        };
        let Some(name) = crate::cache::owner_name(&dir, agents.keys().map(String::as_str)) else {
            continue;
        };
        let Some(agent) = agents[name].clone() else {
            continue;
        };
        owned_bytes = owned_bytes.saturating_add(e.bytes);
        e.agent = Some(agent);
        owned.push(e);
    }
    let mut out = Vec::new();
    let rest = total.bytes.saturating_sub(owned_bytes);
    if rest > 0 {
        out.push(DiskEntry {
            root: "cache".into(),
            path: root.to_string_lossy().into_owned(),
            bytes: rest,
            agent: None,
        });
    }
    out.extend(owned);
    out
}

/// What the breakdown knows of one root, kept between breakdowns so a root this one's budget
/// did not reach still reports the size it last measured.
#[derive(Default)]
pub(super) struct RootSize {
    entries: Vec<DiskEntry>,
    /// When `entries` was measured.
    at: Option<Instant>,
    /// It ran out of time with the whole budget to itself: too big to measure in one.
    gave_up: bool,
}

pub(super) type Sizes = HashMap<PathBuf, RootSize>;

/// The order one breakdown measures `roots` in: never measured first, then least recently
/// measured, and a root that gave up last — it can never starve the rest. A root cut off by
/// leftover time stays at the front, so next time it gets the whole budget.
fn scan_order(
    mut roots: Vec<(PathBuf, &'static str)>,
    sizes: &Sizes,
) -> Vec<(PathBuf, &'static str)> {
    roots.sort_by_key(|(p, _)| sizes.get(p).map_or((false, None), |k| (k.gave_up, k.at)));
    roots
}

/// The cached answer to "what uses the disk" on `volume`: each herdr worktree, the subagent
/// worktrees in `checkouts`, the declared caches, swap, and `other`. Roots are measured one at a
/// time — parallel walks only fight over the same kernel metadata work — until `DUST_TIMEOUT`.
/// Empty when `dust` is absent or nothing was ever measured; free space itself is statvfs and
/// does not depend on this.
pub(super) async fn dust_breakdown(
    volume: PathBuf,
    checkouts: Vec<PathBuf>,
    ios: bool,
    cache_agents: &BTreeMap<String, Option<String>>,
    sizes: &mut Sizes,
) -> Vec<DiskEntry> {
    if !on_path("dust") {
        return Vec::new();
    }
    let Some(base) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    let home = base.home_dir();
    let worktrees =
        crate::scan::herdr_worktrees().unwrap_or_else(|| home.join(".herdr").join("worktrees"));
    let (trees, caches) = disk_roots(
        home,
        &worktrees,
        &checkouts,
        &crate::platform::mounts(),
        ios,
    );
    let roots: Vec<(PathBuf, &str)> = trees
        .into_iter()
        .map(|p| (p, "worktrees"))
        .chain(caches.into_iter().map(|p| (p, "cache")))
        .collect();
    sizes.retain(|p, _| roots.iter().any(|(r, _)| r == p));
    let deadline = Instant::now() + DUST_TIMEOUT;
    for (i, (root, label)) in scan_order(roots, sizes).into_iter().enumerate() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let got = if label == "cache" && root.file_name().is_some_and(|n| n == ".cache") {
            cache_dust_scan(&root, cache_agents, left).await
        } else {
            dust_scan(std::slice::from_ref(&root), label, 1, left).await
        };
        let known = sizes.entry(root).or_default();
        if got.is_empty() {
            // The first root had the whole budget.
            known.gave_up |= i == 0;
        } else {
            *known = RootSize {
                entries: got,
                at: Some(Instant::now()),
                gave_up: false,
            }
        }
    }
    let out: Vec<DiskEntry> = sizes.values().flat_map(|k| k.entries.clone()).collect();
    if out.is_empty() {
        return Vec::new();
    }
    let used = rustix::fs::statvfs(&volume)
        .map(|s| (s.f_blocks - s.f_bavail) * s.f_frsize)
        .unwrap_or(0);
    let swap = crate::stats::machine_usage().swap_total;
    crate::stats::fit_disk_entries(with_swap_and_other(out, swap, used), 6 * 1024)
}

/// What the disk sweep remembers between scans (#424).
pub(super) struct Sweeps {
    attr: crate::sweep::Attribution,
    schedule: crate::sweep::Schedule,
    /// Kept trees and sweep problems already told, so one is not told every scan
    /// or again after a host restart.
    told: HashSet<String>,
    /// `attr` changed and is not saved yet.
    dirty: bool,
    /// The running removal task, at most one.
    job: Job<SweepDone>,
    /// The running repo-clean task, at most one and never inside `job` (#430).
    clean_job: Job<CleanDone>,
    /// `sweep.requested` ids this process answered, ahead of the hub's state (#226).
    sent: HashSet<String>,
}

/// Whether the `/tmp` pass runs (#1477): under the floor, or with a temp dir in memory filling.
/// `Some` is what it then passes over: the home, the checkouts, every spawn's tree, herdr's
/// worktree dir and the fleet's own dirs.
#[allow(clippy::too_many_arguments)]
fn tmp_pass(
    memory_full: bool,
    floor_short: &[String],
    repos: &[String],
    spawn_trees: &HashSet<String>,
    herdr_root: Option<&str>,
    data_dir: &Path,
    config_dir: Option<&Path>,
    kept: &crate::worktree::Kept,
) -> Option<Vec<PathBuf>> {
    if !memory_full && floor_short.is_empty() {
        return None;
    }
    // Unread, any folder there may hold a tree a person keeps (#3301).
    let Ok(kept) = kept else {
        eprintln!("agent-fleet host: temporary folders not swept: what a person keeps is unread");
        return None;
    };
    let held = repos
        .iter()
        .map(String::as_str)
        .chain(spawn_trees.iter().map(String::as_str))
        .chain(herdr_root)
        .chain(kept.iter().map(String::as_str))
        .map(PathBuf::from);
    let mut protected: Vec<PathBuf> = held
        .chain(crate::tmpdir::home())
        .chain(crate::cache::root())
        .chain(crate::tmpdir::base())
        .chain(config_dir.map(Path::to_path_buf))
        .chain([
            data_dir.to_path_buf(),
            crate::transcripts::scratch_root(),
            std::env::temp_dir(),
        ])
        .collect();
    protected.sort();
    protected.dedup();
    Some(protected)
}

/// What `run_sweep` is given: a snapshot, so the task never touches the scan's state.
struct SweepJob {
    attr: crate::sweep::Attribution,
    told: HashSet<String>,
    gone: BTreeSet<String>,
    leads: BTreeMap<String, String>,
    live: BTreeSet<String>,
    live_names: BTreeSet<String>,
    repos: Vec<String>,
    scratch: PathBuf,
    why: Option<&'static str>,
    target_cfg: Result<crate::fleet_config::SweepConfig, String>,
    /// The claude `projects` dirs the transcript sweep scans (#443): the default's plus each
    /// claude profile's resolved config dir across the served checkouts.
    transcript_dirs: Vec<PathBuf>,
    /// The config dirs whose sessions may own a scratchpad, or why they are unproven (#1402).
    claude_configs: Result<Vec<PathBuf>, String>,
    /// Roots beyond the fleet roots where fleet worktrees grew (#443): herdr's
    /// worktree dir and the parents of every recorded spawn tree.
    transcript_roots: Vec<PathBuf>,
    /// Folder names a live agent's tree still claims — never leftovers (#443).
    transcript_claimed: HashSet<String>,
    /// The fleet's filesystems under the floor when the sweep was claimed (#515).
    short: Vec<String>,
    /// The fleet's filesystems under `sweep::floor_line` (#577): the floor pass runs.
    floor_short: Vec<String>,
    /// A temp dir in memory is over half full (#1477).
    memory_full: bool,
    /// The scratch dirs of this host's retired agents: the floor pass takes them (#577).
    retired_tmp: Vec<PathBuf>,
    /// herdr's worktree dir: no tree under it is an orphan (#226).
    not_orphans: Option<String>,
    /// Every spawn's tree, requested or made, canonical: never an orphan (#226).
    spawn_trees: HashSet<String>,
    /// The `sweep.requested` ids this sweep answers (#226), and the fleet's filesystems' free
    /// space before it, by root, to say what it freed on each.
    asked: Vec<String>,
    roots: Vec<PathBuf>,
    free_before: Vec<(PathBuf, u64, u64)>,
}

/// What the machine watch (#3161) knows of the sweep of a full disk. That nothing more can be
/// freed is the sweep's card to say, with the list of what it kept: a ring only refers to it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Freeing {
    /// Since when this host frees space on the worktrees' disk, without having had room since.
    pub began: Option<chrono::DateTime<Utc>>,
    /// What it freed since then.
    pub freed: u64,
    /// When it last found nothing more that it may delete, the disk still short.
    pub done: Option<chrono::DateTime<Utc>>,
    /// When the sweep's card said so.
    pub said: Option<chrono::DateTime<Utc>>,
}

impl Freeing {
    /// `short`: the worktrees' disk is under the sweep's line, and a sweep begins at `now`.
    fn sweep(&mut self, short: bool, now: chrono::DateTime<Utc>) {
        if short {
            self.began.get_or_insert(now);
        } else {
            *self = Self::default();
        }
    }
}

impl Host {
    pub(crate) fn freeing(&self) -> Freeing {
        *self.freeing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The one card of filesystems that are `still` short (#577): the key it was sent under.
    /// The machine watch (#3161) hears of it: a ring that comes later does not repeat it.
    async fn tell_floor(
        &self,
        still: &[String],
        kept: &[(String, u64, crate::sweep::Keep)],
        told: &HashSet<String>,
    ) -> Option<String> {
        let card = crate::sweep::floor_card(still, kept)?;
        let roots: Vec<&str> = still
            .iter()
            .map(|s| s.rsplit_once(": ").map_or(s.as_str(), |(r, _)| r))
            .collect();
        let day = Utc::now().format("%Y-%m-%d");
        let key = format!("floor card {day} {}", roots.join(" "));
        let here = roots.iter().any(|r| self.is_watched_disk(r));
        if here {
            self.freeing.lock().unwrap_or_else(|e| e.into_inner()).done = Some(Utc::now());
        }
        if told.contains(&key) {
            return None;
        }
        let to = crate::event::COORDINATOR.into();
        if !self.tell(to, "BLOCKED", card).await {
            return None;
        }
        if here {
            self.freeing.lock().unwrap_or_else(|e| e.into_inner()).said = Some(Utc::now());
        }
        Some(key)
    }

    /// Whether `root` is on the filesystem the machine watch looks at.
    fn is_watched_disk(&self, root: &str) -> bool {
        let of = |p: &Path| (self.fs)(p).map(|(device, ..)| device);
        let watched = of(&self.worktree_volume());
        watched.is_some() && of(Path::new(root)) == watched
    }
}

/// Persist a sent key once and suppress it for the rest of this sweep run too.
fn remember_told(sent: Vec<String>, done: &mut SweepDone, run_told: &mut HashSet<String>) {
    done.told.extend(sent.iter().cloned());
    run_told.extend(sent);
}

/// The report the host stores and the floor decision reads: the coordinator's share plus
/// every lead's full share. The tell selection still uses only the coordinator's share.
fn full_sweep_report(
    rep: &crate::sweep::Report,
    dead_lead_full: &crate::sweep::Report,
) -> crate::sweep::Report {
    let mut full = rep.clone();
    full.absorb(dead_lead_full.clone());
    full
}

/// What a sweep task found, applied by the next scan.
#[derive(Default)]
struct SweepDone {
    /// The sweep ran to its end, so its claim stands.
    ran: bool,
    /// Per reaped agent, the trees still kept.
    reaped: Vec<(String, BTreeSet<String>)>,
    /// Keys of kept lines and asks whose tells were sent.
    told: Vec<String>,
    /// The retired agents' full reap reports, joined into `reap_report` when the task ends.
    reap_reports: Vec<String>,
    /// Retired-agent reap detail, kept beside the due sweep report in `sweep-last.json`.
    reap_report: Option<String>,
    /// The sweep's full report, kept in `sweep-last.json`.
    report: Option<String>,
    /// The asks it answers and their answer: the report and the free space per filesystem.
    asked: Vec<String>,
    answer: String,
    /// What the due sweep kept (`(path, bytes, why)`): one `sweep.kept` event each (#619), of what
    /// `sweep::gathered` makes of it.
    kept: Vec<(String, u64, crate::sweep::Keep)>,
    /// The trees a due sweep kept for files it could not read; `None` when none ran.
    unreadable: Option<BTreeSet<String>>,
}

/// What a repo-clean task found, applied by the next scan.
#[derive(Default, Debug)]
struct CleanDone {
    /// The cleans ran to their end, so the daily claims stand.
    ran: bool,
    /// What the daily run saw, one entry a repository (#1891).
    seen: Vec<crate::cleanup_watch::Seen>,
    /// The full clean report, kept in `sweep-last.json`.
    report: Option<String>,
    /// Keys of clean failures whose BLOCKED tells were sent.
    told: Vec<String>,
}

impl Sweeps {
    pub(super) fn load(dir: &Path) -> Self {
        let schedule = crate::sweep::Schedule::resume(dir);
        let told = schedule.told().iter().cloned().collect();
        Self {
            attr: crate::sweep::load(dir),
            schedule,
            told,
            dirty: false,
            job: Job::default(),
            clean_job: Job::default(),
            sent: HashSet::new(),
        }
    }

    /// Drop what a reap took from the attribution and remember what was told.
    fn apply(&mut self, done: SweepDone, dir: &Path) {
        self.schedule.note_told(&done.told, dir);
        self.told = self.schedule.told().iter().cloned().collect();
        if let Some(r) = done.reap_report {
            self.schedule.note_reap(r, dir);
        }
        if let Some(r) = done.report {
            self.schedule.note(r, dir);
        }
        for (agent, kept) in done.reaped {
            if let Some(trees) = self.attr.get_mut(&agent) {
                trees.retain(|t| Path::new(t).exists() && kept.contains(t));
                if trees.is_empty() {
                    self.attr.remove(&agent);
                }
                self.dirty = true;
            }
        }
    }
}

impl Host {
    async fn tell(&self, to: String, kind: &str, text: String) -> bool {
        self.tell_ref(to, kind, "disk-sweep", text).await
    }

    /// `tell`, and when the text is a sweep's notice of space freed, its detail by repository
    /// and kind: one `disk.freed` a repository, naming the notice.
    async fn tell_cleared(&self, to: String, kind: &str, text: String, cleared: &Cleared) -> bool {
        let said = crate::freed::said_by_notice(&text);
        let m = Known::MsgSent(crate::event::MsgSent {
            to,
            kind: kind.into(),
            reference: "disk-sweep".into(),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let notice = self.presence(m);
        let id = notice.id.clone();
        if !self.publish(notice).await {
            eprintln!("agent-fleet host: the disk-sweep {kind} tell was not sent");
            return false;
        }
        for record in cleared.records(&self.cfg.host, said.unwrap_or(0)) {
            if !self
                .publish(self.presence(Known::DiskFreed(record)).re(&id))
                .await
            {
                eprintln!("agent-fleet host: disk.freed: not published");
            }
        }
        true
    }

    /// Attribute extra trees to agents (inline: in memory plus one git call per cwd), then hand
    /// the removals to a spawned task, so `lsof`, git and `uv cache prune` never block the scan
    /// loop. At most one task runs at a time; its result is applied by a later scan.
    pub(super) async fn sweep_once(
        self: &Arc<Self>,
        sw: &mut Sweeps,
        tops: &BTreeMap<String, BTreeSet<String>>,
        repos: &[String],
        named: &BTreeMap<String, Option<String>>,
        state: &crate::state::State,
    ) {
        // A scratch host sweeps nothing (#1559): an asked sweep is answered with why.
        if self.cfg.scratch.is_some() {
            let asked = crate::sweep::asked_of(state, &self.cfg.host, Utc::now(), &sw.sent);
            for id in asked {
                let body = Known::SweepResult(crate::event::SweepResult {
                    host: self.cfg.host.clone(),
                    report: "scratch host: nothing swept".into(),
                });
                if self.publish(self.presence(body).re(&id)).await {
                    sw.sent.insert(id);
                }
            }
            return;
        }
        if let Some(res) = sw.job.take_finished().await {
            match res {
                Ok(mut done) => {
                    // One event per kept item, as measured by the sweep: no new walk. An item
                    // already written in the last 24 h for the same reason is not written
                    // again (the told keys expire after a day). A lost one is not resent; the
                    // report in sweep-last.json still names it.
                    let mut wrote = Vec::new();
                    for (path, bytes, why) in crate::sweep::gathered(&done.kept) {
                        if wrote.len() >= crate::sweep::KEPT_EVENTS_MAX {
                            break;
                        }
                        let reason = crate::sweep::kept_code(&why);
                        let key = format!("sweep.kept {path} {reason}");
                        if sw.told.contains(&key) || wrote.contains(&key) {
                            continue;
                        }
                        let body = Known::SweepKept(crate::event::SweepKept {
                            host: self.cfg.host.clone(),
                            reason,
                            path,
                            bytes: Some(bytes),
                            regenerable: None,
                        });
                        if self.publish(self.presence(body)).await {
                            wrote.push(key);
                        } else {
                            eprintln!("agent-fleet host: sweep.kept: not published");
                        }
                    }
                    sw.schedule.note_told(&wrote, &self.cfg.data_dir);
                    sw.told.extend(wrote);
                    for id in std::mem::take(&mut done.asked) {
                        let body = Known::SweepResult(crate::event::SweepResult {
                            host: self.cfg.host.clone(),
                            report: done.answer.clone(),
                        });
                        // ponytail: a lost answer is not resent; the asker times out and the
                        // report stands in sweep-last.json. Resend if that bites.
                        if !self.publish(self.presence(body).re(&id)).await {
                            eprintln!("agent-fleet host: sweep.result {id}: not published");
                        }
                        sw.sent.insert(id);
                    }
                    if let Some(trees) = done.unreadable.take() {
                        sw.schedule.note_unreadable(trees, &self.cfg.data_dir);
                    }
                    let is_run = done.ran;
                    sw.apply(done, &self.cfg.data_dir);
                    if is_run {
                        sw.schedule.swept(&self.cfg.data_dir);
                    }
                }
                Err(e) => eprintln!("agent-fleet host: disk sweep task: {e}"),
            }
        }
        if let Some(res) = sw.clean_job.take_finished().await {
            match res {
                Ok(done) => {
                    sw.schedule.note_told(&done.told, &self.cfg.data_dir);
                    sw.told.extend(done.told);
                    if let Some(r) = done.report {
                        sw.schedule.note_clean(r, &self.cfg.data_dir)
                    }
                    self.offer_cleanups(state, &mut sw.schedule, done.seen)
                        .await;
                    if done.ran {
                        sw.schedule.cleaned(&self.cfg.data_dir);
                    }
                }
                Err(e) => eprintln!("agent-fleet host: repo clean task: {e}"),
            }
        }
        let herdr_root = scan::herdr_worktrees().map(|r| scan::real(&r.to_string_lossy()));
        let spawned_trees: HashSet<String> = state
            .spawns
            .values()
            .filter_map(|s| s.result()?.worktree.as_deref().map(scan::real))
            .collect();
        let now = Utc::now();
        let ground = self.ground(state);
        for (agent, tops) in tops {
            let own = crate::state::find_spawn(state, agent)
                .and_then(|s| s.result()?.worktree.as_deref().map(scan::real));
            // Another agent's herdr worktree, or any tree under herdr's directory, is never an
            // agent's "extra": only scratch trees and other checkouts' worktrees are.
            let tops: Vec<String> = tops
                .iter()
                .filter(|t| !is_herdr_tree(t, herdr_root.as_deref(), &spawned_trees))
                .cloned()
                .collect();
            sw.dirty |= crate::sweep::record(&mut sw.attr, agent, own.as_deref(), &tops);
            // A sighting alone never writes the marker — a worker may only have `cd`'d in:
            // it lands when the tree was provably made while this agent was up, never for a
            // lead. The record above stands either way.
            for t in &tops {
                if scan::marked_agent(t).is_none()
                    && sw.attr.get(agent).is_some_and(|s| s.contains(t))
                    && crate::sweep::markable(state, agent, t, now)
                    && ground.keeps(t).is_none()
                {
                    crate::sweep::mark(t, agent);
                }
            }
        }
        // The other attribution of #442: a linked worktree of a scanned repo with no fleet
        // marker, whose directory or branch names exactly one of this host's agents and whose
        // gitdir was made while it was up, is that agent's extra tree — recorded like a cwd
        // sighting and marked so every later path treats it as fleet-made. A herdr worktree
        // or a spawn's is nobody's extra, as the cwd sighting above filters them.
        for (t, branch) in named {
            if is_herdr_tree(t, herdr_root.as_deref(), &spawned_trees)
                || sw.attr.values().any(|s| s.contains(t))
                || scan::marked_agent(t).is_some()
                || ground.keeps(t).is_some()
            {
                continue;
            }
            if let Some(agent) =
                crate::sweep::claim(state, &self.cfg.host, t, branch.as_deref(), now)
            {
                sw.dirty |=
                    crate::sweep::record(&mut sw.attr, &agent, None, std::slice::from_ref(t));
                crate::sweep::mark(t, &agent);
            }
        }
        // Dirty until a save lands, so a failed one is retried on the next scan.
        if sw.dirty {
            match crate::sweep::save(&self.cfg.data_dir, &sw.attr) {
                Ok(()) => sw.dirty = false,
                Err(e) => eprintln!("agent-fleet host: agent-trees.json: {e:#}"),
            }
        }
        if sw.job.running() {
            return;
        }
        let live: BTreeSet<String> = sw
            .attr
            .keys()
            .chain(state.agents.keys())
            .chain(state.spawns.values().map(|s| &s.request.agent))
            .filter(|a| crate::cache::in_use(state, a))
            .cloned()
            .collect();
        let live_names: BTreeSet<String> = live
            .iter()
            .filter_map(|a| crate::cache::name_of(a).map(str::to_string))
            .collect();
        // Retired agents with attributed trees, and those a retire answered here (their cargo
        // target needs no attribution).
        let gone: BTreeSet<String> = sw
            .attr
            .keys()
            .chain(state.retires_on(&self.cfg.host).map(|r| &r.request.agent))
            .filter(|a| crate::sweep::retired(state, a))
            .cloned()
            .collect();
        // A broken [sweep] never falls back to the defaults, which are the most eager settings:
        // the target-cache sweep is skipped and the notice says so.
        let target_cfg = match self.cfg.config_dir.as_deref() {
            None => Ok(crate::fleet_config::SweepConfig::default()),
            Some(d) => crate::fleet_config::sweep_config(d).map_err(|e| format!("{e:#}")),
        };
        // Short on disk by the host's floor, or under the target caches' own, larger limit.
        let disk = state.hosts.get(&self.cfg.host).is_some_and(|h| {
            h.pressure(&crate::state::Limits::default())
                .iter()
                .any(|r| r.starts_with("disk free"))
                || target_cfg
                    .as_ref()
                    .is_ok_and(|c| c.short_on_disk(h.disk_free, h.disk_total))
        });
        // Every filesystem the fleet writes to, not only the one the host reports (#515): a
        // full `/` under /tmp and /var/tmp starts a sweep though home has room.
        let fleet_roots: Vec<PathBuf> = crate::tmpdir::home()
            .into_iter()
            .chain(crate::cache::root())
            .chain([
                std::env::temp_dir(),
                PathBuf::from("/tmp"),
                PathBuf::from("/var/tmp"),
                self.cfg.data_dir.clone(),
            ])
            .chain(repos.iter().map(PathBuf::from).filter(|r| ground.serves(r)))
            .chain(herdr_root.iter().map(PathBuf::from))
            .collect();
        let short = crate::sweep::short_filesystems(
            &fleet_roots,
            crate::state::Limits::default().min_disk_free,
            self.fs,
        );
        // Only the host's own figure runs the repos' `[sweep] clean`: a short `/` or `/tmp`
        // is not the checkouts' to free.
        let home_disk = disk;
        // The floor pass runs while a spawn would be refused for disk (#577): under the floor
        // plus one spawn's tree and build.
        let floor_short =
            crate::sweep::short_filesystems(&fleet_roots, crate::sweep::floor_line(), self.fs);
        let memory_full =
            crate::sweep::memory_full(&crate::sweep::tmp_roots(), self.fs, crate::sweep::in_memory);
        let disk = disk || !short.is_empty() || !floor_short.is_empty() || memory_full;
        let now = Utc::now().timestamp();
        sw.schedule.prune_told(now, &self.cfg.data_dir);
        sw.told = sw.schedule.told().iter().cloned().collect();
        // The newest retire this host answered: its leftovers are swept soon, not next day.
        let retired = state
            .retires_on(&self.cfg.host)
            .filter(|r| r.removed())
            .map(|r| r.since.timestamp())
            .max();
        // `agent-fleet sweep` asks: run now, whatever the timers say (#226).
        let asked = crate::sweep::asked_of(state, &self.cfg.host, Utc::now(), &sw.sent);
        // A broken [sweep] keeps the slowest interval, as it keeps no eager default.
        let every = target_cfg
            .as_ref()
            .ok()
            .and_then(|c| c.every().ok())
            .unwrap_or(crate::sweep::DAILY);
        // `due` and `clean_due` save their claims: a claim for a job the drain refuses would
        // make the restarted host wait out the interval.
        if self.is_draining() {
            return;
        }
        let why = sw.schedule.due(
            disk,
            retired,
            !asked.is_empty(),
            every,
            now,
            &self.cfg.data_dir,
        );
        let registered = self.cfg.checkouts_now();
        let checkouts: Vec<(String, PathBuf)> = registered
            .as_ref()
            .map(|c| c.iter().map(|(r, p)| (r.clone(), p.clone())).collect())
            .unwrap_or_else(|e| {
                eprintln!("agent-fleet host: disk sweep: connected repos: {e:#}");
                Vec::new()
            });
        // The repos' own `[sweep] clean` joins a due sweep under pressure, at most once an
        // interval (#430), and runs once a day with room on the disk too, with `left` (#1891).
        // Nobody to run it, or a clean still running, spends no claim. It goes on its own task:
        // 15 minutes of it must not hold the reaping below.
        let idle = !checkouts.is_empty() && !sw.clean_job.running();
        let pressure =
            why.is_some() && idle && sw.schedule.clean_due(home_disk, now, &self.cfg.data_dir);
        // Not while an agent is being started here: a cleanup must not race its setup.
        let is_spawning = state
            .spawns
            .values()
            .any(|s| s.request.host == self.cfg.host && state.spawn_pending(s, Utc::now()));
        let daily = if idle && !is_spawning {
            let repos = checkouts.iter().map(|(r, _)| r.as_str());
            (sw.schedule).daily_due(repos, &self.cfg.host, now, &self.cfg.data_dir)
        } else {
            BTreeSet::new()
        };
        if pressure || !daily.is_empty() {
            let dirs: Vec<(String, PathBuf)> = checkouts
                .iter()
                .filter(|(r, _)| pressure || daily.contains(r))
                .cloned()
                .collect();
            let told = sw.told.clone();
            let trees = sw.schedule.unreadable().clone();
            let w = if pressure { "disk pressure" } else { "daily" };
            let host = self.clone();
            sw.clean_job.start(async move {
                let Some(_busy) = host.busy_guard("repo cleans") else {
                    eprintln!(
                        "agent-fleet host: draining: repo cleans left for the restarted host"
                    );
                    return CleanDone::default();
                };
                host.run_repo_cleans(dirs, w, told, daily, trees).await
            });
        }
        let watched_short = crate::sweep::short_here(self.fs, &self.worktree_volume());
        if !watched_short || why.is_some() {
            let mut freeing = self.freeing.lock().unwrap_or_else(|e| e.into_inner());
            freeing.sweep(watched_short, Utc::now());
        }
        if gone.is_empty() && why.is_none() {
            return;
        }
        let claude_configs = crate::transcripts::config_dirs_here(
            registered
                .as_ref()
                .map(|c| c.values().cloned().collect())
                .map_err(|e| format!("connected repos: {e:#}")),
            self.cfg.config_dir.as_deref(),
        );
        let scratch = crate::transcripts::scratch_root();
        let leads: BTreeMap<String, String> = gone
            .iter()
            .map(|a| {
                let lead = crate::state::find_spawn(state, a).map_or_else(
                    || crate::event::COORDINATOR.into(),
                    |sp| crate::state::lead_now(state, sp),
                );
                (a.clone(), lead)
            })
            .collect();
        // Leftover transcripts sit under the roots the fleet's trees grow in (#443): the
        // fleet roots, the scratch root, herdr's worktree dir and every parent a recorded
        // spawn created — or was asked to create — its tree in: the backlog dead folders
        // gather under.
        let mut transcript_roots: Vec<PathBuf> = spawned_trees
            .iter()
            .map(String::as_str)
            .chain(
                state
                    .spawns
                    .values()
                    .filter_map(|s| s.request.worktree.as_deref()),
            )
            .filter_map(|t| Path::new(t).parent().map(Path::to_path_buf))
            .collect();
        transcript_roots.extend(herdr_root.iter().map(PathBuf::from));
        transcript_roots.sort();
        transcript_roots.dedup();
        // And a folder name a live agent's tree still claims is never a leftover: its
        // recorded and attributed trees, in whatever spelling they were made.
        let transcript_claimed: HashSet<String> = state
            .spawns
            .values()
            .filter(|s| live.contains(&s.request.agent))
            .filter_map(|s| {
                s.result()
                    .and_then(|r| r.worktree.as_deref())
                    .or(s.request.worktree.as_deref())
            })
            .flat_map(|w| {
                [
                    crate::transcripts::encode(w),
                    crate::transcripts::encode(&scan::real(w)),
                ]
            })
            .chain(
                sw.attr
                    .iter()
                    .filter(|(a, _)| live.contains(*a))
                    .flat_map(|(_, ts)| ts.iter().map(|t| crate::transcripts::encode(t))),
            )
            .collect();
        let retired_tmp = crate::sweep::retired_tmp_dirs(state, &self.cfg.host);
        let job = SweepJob {
            attr: sw.attr.clone(),
            told: sw.told.clone(),
            gone,
            leads,
            live,
            live_names,
            repos: repos.to_vec(),
            scratch,
            why,
            target_cfg,
            transcript_dirs: crate::transcripts::project_dirs_here(
                checkouts.iter().map(|(_, c)| c),
                self.cfg.config_dir.as_deref(),
            ),
            transcript_roots,
            transcript_claimed,
            claude_configs,
            short,
            floor_short,
            memory_full,
            retired_tmp,
            asked,
            free_before: crate::sweep::free_by_fs(&fleet_roots, self.fs),
            roots: fleet_roots,
            // herdr's and every spawn's trees are never orphans, however their HEAD stands:
            // a lead's tree may be detached (#226).
            not_orphans: herdr_root,
            spawn_trees: spawned_trees
                .iter()
                .cloned()
                .chain(
                    state
                        .spawns
                        .values()
                        .filter_map(|s| s.request.worktree.as_deref().map(scan::real)),
                )
                .collect(),
        };
        let host = self.clone();
        sw.job.start(async move {
            let Some(_busy) = host.busy_guard("disk sweep") else {
                eprintln!("agent-fleet host: draining: the sweep is left for the restarted host");
                return SweepDone::default();
            };
            host.run_sweep(job).await
        });
    }

    /// The scratch folders no other pass takes (#2288): listed, and removed only where the
    /// machine's `[sweep]` says so. An unreadable `[sweep]` or log removes nothing.
    async fn leftover_scratch(
        &self,
        cfg: &Result<crate::fleet_config::SweepConfig, String>,
        probe: crate::sweep::Prober,
        rep: &mut crate::sweep::Report,
    ) {
        use crate::sweep::leftover;
        let Some(base) = crate::tmpdir::base() else {
            return;
        };
        let events = self
            .replica
            .lock()
            .unwrap()
            .of_types(&leftover::TYPES, 0, "", usize::MAX);
        let history = match events {
            Ok(e) => leftover::history(e.iter().map(|(_, e)| e)),
            Err(e) => {
                eprintln!("agent-fleet host: leftover scratch not looked at: {e:#}");
                return;
            }
        };
        let checkouts: Vec<PathBuf> = match self.cfg.checkouts_now() {
            Ok(c) => c.into_values().collect(),
            Err(e) => {
                eprintln!("agent-fleet host: leftover scratch not looked at: {e:#}");
                return;
            }
        };
        let ground = leftover::Ground {
            host: &self.cfg.host,
            session: &self.cfg.session,
            data_dir: &self.cfg.data_dir,
            history: &history,
            checkouts: &checkouts,
            pr_head: crate::sweep::real_pr_head,
            probe,
            clock: std::time::SystemTime::now,
            // Two sweeps apart at most, and no less than a day.
            gap: cfg
                .as_ref()
                .ok()
                .and_then(|c| c.every().ok())
                .map_or(Duration::ZERO, |every| every * 2)
                .max(Duration::from_secs(24 * 3600)),
        };
        let state = || self.view().ok().map(|v| v.state.clone());
        let remove = cfg.as_ref().is_ok_and(|c| c.remove_leftover_scratch);
        if let Err(e) = leftover::sweep_leftover_scratch(&base, &ground, state, remove, rep).await {
            eprintln!("agent-fleet host: leftover scratch list not written: {e}");
        }
    }

    /// The removals (see `sweep_once`): reap each retired agent, then sweep orphans when due.
    async fn run_sweep(&self, job: SweepJob) -> SweepDone {
        let cache = crate::cache::root();
        let probe = self.probe;
        let mut done = SweepDone::default();
        // A tree can surface in more than one part of one sweep — first as a retired
        // agent's attributed extra, then among the orphans or dead worktrees. What this
        // run already told suppresses the second tell at once, not only from the next
        // sweep on (#456).
        let mut run_told = job.told.clone();
        for agent in &job.gone {
            // Its attributed extra trees retire under its own tree's guards (#442), its
            // cargo target as before; both land in the one report.
            let mut rep = crate::sweep::Report::default();
            self.reap_extras(&mut rep, &job.attr, &job.live, agent)
                .await;
            let trep =
                crate::sweep::reap_retired(agent, &job.live_names, cache.as_deref(), probe).await;
            rep.freed += trep.freed;
            rep.memory += trep.memory;
            rep.measured += trep.measured;
            rep.cleared.absorb(&trep.cleared);
            rep.removed.extend(trep.removed);
            rep.kept.extend(trep.kept);
            done.reaped.push((
                agent.clone(),
                rep.kept.iter().map(|(p, ..)| p.clone()).collect(),
            ));
            let why_retired = format!("{agent} retired");
            let cleared = &rep.cleared;
            let to = job.leads[agent].clone();
            // ponytail: a lost INFO is not retried; the removal is in the host log.
            // The agent's own lead hears of its sweep, the coordinator only without one (#456).
            let sent = crate::sweep::send_selected(&rep, &why_retired, &run_told, |kind, text| {
                let host = self;
                let to = to.clone();
                async move { host.tell_cleared(to, &kind, text, cleared).await }
            })
            .await;
            remember_told(sent, &mut done, &mut run_told);
            if !rep.empty() {
                done.reap_reports.push(rep.text(&why_retired));
            }
        }
        // The due sweep's report, as an asker gets it.
        let mut due = None;
        if let Some(why) = job.why {
            crate::sweep::gone::prune(&self.cfg.data_dir, Utc::now());
            // Ended sessions' scratchpads go first (#1402): the largest thing under the floor,
            // and what they free may spare the caches below.
            let mut pads = crate::sweep::Report::default();
            let kept = self.kept_by_person(&job.attr).await;
            // Before them, under the floor or with `/tmp` filling memory: what ended agents
            // left directly under it (#1477).
            if let Some(protected) = tmp_pass(
                job.memory_full,
                &job.floor_short,
                &job.repos,
                &job.spawn_trees,
                job.not_orphans.as_deref(),
                &self.cfg.data_dir,
                self.cfg.config_dir.as_deref(),
                &kept,
            ) {
                let repos: Vec<PathBuf> = job.repos.iter().map(PathBuf::from).collect();
                // SAFETY: getuid only reads the process's real user id.
                let uid = unsafe { libc::getuid() };
                crate::sweep::sweep_tmp(
                    &crate::sweep::tmp_roots(),
                    &crate::sweep::Around {
                        uid,
                        protected: &protected,
                        others: &repos,
                        data_dir: &self.cfg.data_dir,
                    },
                    probe,
                    crate::sweep::real_pr_head,
                    &mut pads,
                )
                .await;
            }
            match &job.claude_configs {
                Ok(configs) => {
                    crate::sweep::sweep_scratchpads(
                        &crate::transcripts::scratch_root(),
                        configs,
                        &job.repos.iter().map(PathBuf::from).collect::<Vec<_>>(),
                        &kept,
                        probe,
                        crate::sweep::real_pr_head,
                        &mut pads,
                    )
                    .await;
                }
                Err(e) => pads.keep("scratchpads", 0, Keep::problem(format!("unproven: {e}"))),
            }
            self.settle_held(true, &mut pads).await;
            // A tree removed by whatever road leaves its dev slot claimed; one with a service
            // still up is kept and named.
            match crate::dev::prune_gone() {
                Ok(claims) => {
                    for (root, gone) in claims {
                        match gone {
                            crate::dev::Gone::Freed(line) => eprintln!("agent-fleet host: {line}"),
                            crate::dev::Gone::Kept(line) => pads.keep(root, 0, Keep::plain(line)),
                        }
                    }
                }
                Err(e) => eprintln!("agent-fleet host: dev slots not pruned: {e:#}"),
            }
            let mut trees = Vec::new();
            let mut made = Vec::new();
            for repo in &job.repos {
                for t in crate::sweep::linked_trees(repo).await {
                    trees.push(t.clone());
                    made.push((t, repo.clone()));
                }
            }
            // Temp roots, canonical: a detached checkout there is disposable (#226).
            let temp: Vec<PathBuf> = [
                std::env::temp_dir(),
                PathBuf::from("/tmp"),
                PathBuf::from("/var/tmp"),
            ]
            .into_iter()
            .chain(cache.clone())
            .map(|r| PathBuf::from(scan::real(&r.to_string_lossy())))
            .collect();
            let globs = job
                .target_cfg
                .as_ref()
                .map(|c| c.detached_tree_globs.clone())
                .unwrap_or_default();
            let trees = crate::sweep::orphan_candidates(
                &trees,
                Path::new(&scan::real(&job.scratch.to_string_lossy())),
                &temp,
                &globs,
                job.not_orphans.as_deref(),
                &job.spawn_trees,
            );
            let trees: Vec<PathBuf> = (trees.into_iter())
                .filter(|t| self.not_ours(&t.to_string_lossy()).is_none())
                .collect();
            let mut rep = self.sweep_unkept(&trees, &job, cache.as_deref()).await;
            rep.short = job.short.clone();
            let mut trep = crate::sweep::Report::default();
            if let Some(cache) = cache.as_deref() {
                crate::sweep::sweep_chrome_scoped(cache, probe, &mut trep).await;
            }
            // Old untagged images a build left, on every host with Docker (#2473).
            let on = job.target_cfg.as_ref().is_ok_and(|c| c.docker_untagged);
            crate::sweep::images::sweep(&self.cfg.data_dir, on, &mut trep).await;
            match (&job.target_cfg, cache.as_deref()) {
                (Ok(c), Some(cache)) => {
                    // Asked: no free-space limit on the caches (#226); Docker keeps its own.
                    let asked = c.asked();
                    let own = c;
                    let c = if why == "asked" { &asked } else { c };
                    // Opt-in, and only for a short Docker disk; its kept lines are told
                    // once, like the caches' (#515).
                    if c.docker_prune {
                        let floor = crate::state::Limits::default().min_disk_free;
                        crate::sweep::docker_prune(&mut trep, floor).await;
                    }
                    crate::sweep::sweep_target_caches(cache, c, probe, &mut trep).await;
                    // Reviewers' private targets in their Claude scratchpads (#484). An ask does
                    // not lift their free-space gate: a live reviewer idle an hour would lose
                    // its build target with room on the disk (#527).
                    crate::sweep::sweep_scratch_targets(
                        &crate::transcripts::scratch_root(),
                        own,
                        probe,
                        &mut trep,
                    )
                    .await;
                }
                (Err(e), _) => {
                    eprintln!("agent-fleet host: [sweep]: {e}");
                    let why = format!("skipped, [sweep] config: {e}");
                    trep.keep("target caches", 0, Keep::problem(why));
                }
                _ => {}
            }
            // Reviewers' full clones in their scratchpads (#511): idle clones with nothing
            // unpushed go whatever the free space.
            crate::sweep::sweep_scratch_clones(
                &crate::transcripts::scratch_root(),
                &job.repos.iter().map(PathBuf::from).collect::<Vec<_>>(),
                probe,
                crate::sweep::real_pr_head,
                &mut trep,
            )
            .await;
            // What a cut-off fetch left in a connected repository's pack folder (#2650).
            let now = std::time::SystemTime::now();
            let connected: Vec<String> = match self.view() {
                Ok(view) => {
                    let ground = self.ground(&view.state);
                    let repos = job.repos.iter().cloned();
                    repos.filter(|r| ground.serves(Path::new(r))).collect()
                }
                Err(_) => Vec::new(),
            };
            crate::sweep::fetch_left::sweep(&connected, probe, now, &mut trep).await;
            if let Some(cli) = crate::devin::cli_dir() {
                let short = !job.floor_short.is_empty();
                crate::devin::sweep_sessions(&cli, short, &mut trep).await;
                crate::devin::sweep_versions(&cli, std::time::SystemTime::now(), &mut trep).await;
            }
            // Under the floor (#577): every regenerable thing goes, oldest first, no age or
            // grace waited for, until the disk is back above it.
            let floor = !job.floor_short.is_empty();
            if floor {
                let base = crate::tmpdir::base();
                // It walks what is held and asks git there: off the runtime.
                let (at, retired) = (cache.clone(), job.retired_tmp.clone());
                let cands = tokio::task::spawn_blocking(move || {
                    crate::sweep::floor_candidates(
                        at.as_deref(),
                        base.as_deref(),
                        &retired,
                        &crate::sweep::build_caches(),
                    )
                })
                .await
                .unwrap_or_default();
                // A filesystem under twice the line is never short (`short_filesystems`): no
                // sweep could lift it, so nothing on it goes.
                let fs = |p: &Path| {
                    (self.fs)(p).map(|(_, f, t)| {
                        if t < crate::sweep::floor_line().saturating_mul(2) {
                            u64::MAX
                        } else {
                            f
                        }
                    })
                };
                // A retired agent's dir goes only if it is still retired now: the job's
                // snapshot may be minutes old, and a respawn of the same id reuses the dir.
                let host = self.cfg.host.clone();
                // The keeps as they are now; with no state they are unknown: nobody stops.
                let stop = |pids: Vec<u32>, since| {
                    let (view, host) = (self.view().ok(), host.clone());
                    async move {
                        let Some(view) = view else { return };
                        let kept = |procs: &crate::scan::Procs, pid: u32| {
                            let now = chrono::Utc::now();
                            crate::scan::keep_covers_for_automation(
                                &view.state,
                                procs,
                                &host,
                                pid,
                                now,
                            )
                        };
                        crate::sweep::stop_leaked(pids, since, &kept).await
                    }
                };
                let retired_since = |p: &Path| {
                    self.view().ok().and_then(|v| {
                        crate::sweep::retired_tmp_since(&v.state, &host)
                            .into_iter()
                            .find(|d| d.0 == p)
                            .map(|d| d.1)
                    })
                };
                crate::sweep::relieve(
                    cands,
                    crate::sweep::floor_line(),
                    fs,
                    probe,
                    &stop,
                    retired_since,
                    &mut trep,
                )
                .await;
                // Tool caches after all that, so what runs now is asked just before they go.
                let apple = crate::platform::apple_running(&crate::platform::processes());
                crate::sweep::relieve(
                    crate::sweep::cache_candidates(&crate::sweep::tool_caches(), apple),
                    crate::sweep::floor_line(),
                    fs,
                    probe,
                    &stop,
                    retired_since,
                    &mut trep,
                )
                .await;
            }
            rep.freed += pads.freed + trep.freed;
            rep.memory += pads.memory + trep.memory;
            rep.measured += pads.measured + trep.measured;
            rep.cleared.absorb(&pads.cleared);
            rep.cleared.absorb(&trep.cleared);
            rep.removed.extend(pads.removed);
            rep.removed.extend(trep.removed);
            // The clone pass below may name a repository the scratchpad pass already kept.
            let named: BTreeSet<String> = pads.kept.iter().map(|k| k.0.clone()).collect();
            trep.kept.retain(|k| !named.contains(&k.0));
            rep.kept.extend(pads.kept);
            rep.kept.extend(trep.kept);
            let mut dead_lead_full = crate::sweep::Report::default();
            self.containers.begin();
            // Dead agents' own worktrees the fleet made (#438): the same due sweep retires
            // each one proved safe, a `removed`/`kept` line apiece in this report — a kept
            // one once, like the target caches'. A broken `[sweep]` is said by the "target
            // caches" line above.
            if let Ok(c) = &job.target_cfg {
                match c.dead_tree_after() {
                    Ok(after) => {
                        // Each dead agent's trees are its lead's to hear about (#456); the
                        // coordinator's share (no lead) joins the host-wide report.
                        let mut by_lead = BTreeMap::new();
                        self.retire_dead(&mut by_lead, &made, after, floor, crate::retire::gh_prs)
                            .await;
                        let split = split_dead(by_lead);
                        rep.absorb(split.own);
                        // Every lead's full lines stay in the stored report, though only
                        // the coordinator's share shapes the coordinator's own notice.
                        dead_lead_full = split.lead_full;
                        let by_lead: BTreeMap<String, Cleared> = split
                            .leads
                            .iter()
                            .map(|(lead, r)| (lead.clone(), r.cleared.clone()))
                            .collect();
                        let sent = tell_leads(split.leads, why, &run_told, |l, k, t| {
                            let host = self;
                            let cleared = by_lead.get(&l).cloned().unwrap_or_default();
                            async move { host.tell_cleared(l, &k, t, &cleared).await }
                        })
                        .await;
                        remember_told(sent, &mut done, &mut run_told);
                    }
                    Err(e) => {
                        let why = format!("skipped, [sweep] dead_tree_after: {e:#}");
                        rep.keep("dead worktrees", 0, Keep::problem(why));
                    }
                }
            }
            // Every other linked tree of a connected repo, however it was made (#1229):
            // after the retires above, so only what they left is looked at.
            let listed: HashSet<String> = rep
                .kept
                .iter()
                .chain(&dead_lead_full.kept)
                .map(|(p, ..)| p.clone())
                .chain(trees.iter().map(|t| t.display().to_string()))
                .collect();
            self.reap_idle_trees(&made, &listed, &job.attr, &mut rep)
                .await;
            // Claude Code transcript leftovers (#443): only when the machine's fleet.toml
            // sets `[retire] transcripts = "delete"`; a bad `[retire]` is said by a kept
            // line, like a broken `[sweep]` above.
            let tdel = self.cfg.config_dir.as_deref().map_or(Ok(false), |d| {
                crate::fleet_config::retire_transcripts_delete(d).map_err(|e| format!("{e:#}"))
            });
            match tdel {
                Ok(true) => {
                    // Under-root is checked on the name's decode too: the fleet roots in
                    // raw and canonical spellings (macOS links /tmp), the scratch root,
                    // and the parents the fleet's recorded trees grew in.
                    let mut roots = agent_tree_roots();
                    roots.push(crate::transcripts::scratch_root());
                    for r in roots.clone() {
                        if let Ok(c) = std::fs::canonicalize(&r)
                            && c != r
                        {
                            roots.push(c);
                        }
                    }
                    roots.extend(job.transcript_roots.iter().cloned());
                    roots.sort();
                    roots.dedup();
                    // The scratch root is a scan dir as well: its per-worktree dirs are
                    // leftovers under the same naming.
                    let mut tdirs = job.transcript_dirs.clone();
                    tdirs.push(job.scratch.clone());
                    let got = crate::transcripts::sweep(&tdirs, &roots, &job.transcript_claimed);
                    rep.freed += got.bytes;
                    rep.measured += got.measured;
                    rep.cleared
                        .add(None, crate::cleared::TRANSCRIPTS, got.bytes);
                    rep.transcripts = got;
                }
                Ok(false) => {}
                Err(e) => rep.keep(
                    "transcripts",
                    0,
                    Keep::problem(format!("skipped, [retire]: {e}")),
                ),
            }
            // Last, after everything that frees: looking at every folder takes minutes.
            self.leftover_scratch(&job.target_cfg, probe, &mut rep)
                .await;
            // The whole report goes to sweep-last.json (an empty one clearing the last) and to
            // an ask's answer; selection shapes the one-line INFO and its asks (#456). The
            // floor decision reads the same full report, so a lead-owned tree is never
            // invisible to it.
            let full = full_sweep_report(&rep, &dead_lead_full);
            // Still under the floor with nothing regenerable left (#577): one decision card,
            // never a question per path; once a day per short filesystem.
            if floor {
                self.freeing.lock().unwrap_or_else(|e| e.into_inner()).freed += rep.freed;
                let still = crate::sweep::short_filesystems(
                    &job.roots,
                    crate::sweep::floor_line(),
                    self.fs,
                );
                if let Some(key) = self.tell_floor(&still, &full.kept, &run_told).await {
                    remember_told(vec![key], &mut done, &mut run_told);
                }
            }
            done.report = Some(full.text(why));
            due = Some(full.text_sent(why));
            done.kept = full.kept.clone();
            done.unreadable = Some(
                full.kept
                    .iter()
                    .filter(|(.., why)| why.class() == crate::sweep::Class::Unreadable)
                    .map(|(p, ..)| p.clone())
                    .collect(),
            );
            let cleared = &rep.cleared;
            let sent = crate::sweep::send_selected(&rep, why, &run_told, |kind, text| {
                let host = self;
                async move {
                    host.tell_cleared(crate::event::COORDINATOR.into(), &kind, text, cleared)
                        .await
                }
            })
            .await;
            remember_told(sent, &mut done, &mut run_told);
        }
        let reap_reports = std::mem::take(&mut done.reap_reports);
        if !reap_reports.is_empty() {
            done.reap_report = Some(reap_reports.join("\n"));
        }
        if !job.asked.is_empty() {
            let after = crate::sweep::free_by_fs(&job.roots, self.fs);
            let mut answer = done.reap_report.clone().unwrap_or_default();
            if let Some(due) = &due {
                if !answer.is_empty() {
                    answer.push('\n');
                }
                answer.push_str(due);
            }
            for l in crate::sweep::free_lines(&job.free_before, &after) {
                answer.push('\n');
                answer.push_str(&l);
            }
            done.answer = answer;
            done.asked = job.asked;
        }
        done.ran = true;
        done
    }

    /// The idle-tree pass (#1229): `worktree::reap_idle` over every linked tree in `made` not
    /// already `listed`. A tree with an owner is left unsaid; every other one that stays is
    /// named in the report with its size and reason.
    async fn reap_idle_trees(
        &self,
        made: &[(PathBuf, String)],
        listed: &HashSet<String>,
        seen_here: &crate::sweep::Attribution,
        rep: &mut crate::sweep::Report,
    ) {
        use crate::worktree::Idle;
        let mut seen = HashSet::new();
        // Repositories whose script ran past its limit: their other trees wait for the next pass.
        let mut hung: HashSet<PathBuf> = HashSet::new();
        for (tree, repo) in made {
            let path = tree.display().to_string();
            // A tree the passes above removed or reported is done with.
            if !seen.insert(path.clone()) || listed.contains(&path) || !tree.exists() {
                continue;
            }
            // Somebody else's: nobody hears of it.
            if self.not_ours(&path).is_some() {
                continue;
            }
            // Judged first, so only a tree with no owner is measured; a ready one is judged
            // again, on a fresh read, once its size is known.
            let Some(own) = self.ownership(seen_here).await else {
                return;
            };
            let (repo, at) = (Path::new(repo), &path);
            let (host, probe) = (&self.cfg.host, self.probe);
            let pr_head = crate::sweep::real_pr_head;
            let got = crate::worktree::idle_tree(repo, at, &own, host, Utc::now(), probe, pr_head);
            let (got, size) = match got.await {
                Idle::Owned(_) => continue,
                Idle::Ready { .. } if hung.contains(Path::new(repo)) => continue,
                Idle::Ready { .. } => {
                    let size = crate::sweep::measured_sizes(tree).await;
                    let Some(own) = self.ownership(seen_here).await else {
                        return;
                    };
                    let now = Utc::now();
                    let machine = self.cfg.config_dir.as_deref();
                    let reaped = crate::worktree::reap_idle(
                        repo,
                        at,
                        &own,
                        host,
                        now,
                        probe,
                        pr_head,
                        machine,
                        &self.containers,
                    );
                    (reaped.await, size)
                }
                kept => (Err(kept), crate::sweep::measured_sizes(tree).await),
            };
            let why = match got {
                Ok((unseen, note)) => {
                    let mut unseen = if unseen.is_empty() {
                        String::new()
                    } else {
                        format!("; processes nothing could be read of: {unseen:?}")
                    };
                    if let Some(note) = note {
                        unseen += &format!("; {note}");
                    }
                    let bytes = size.disk;
                    eprintln!("agent-fleet host: removed idle tree {path} ({bytes} bytes){unseen}");
                    if rep.took(Path::new(&path), bytes) {
                        rep.measured += size.measured();
                        let repo = repo.file_name().and_then(|n| n.to_str());
                        rep.cleared.tree_freed(repo, &size);
                    }
                    let said = crate::sweep::size_said(&path, bytes);
                    rep.removed.push(format!("{path} ({said}){unseen}"));
                    continue;
                }
                Err(Idle::Owned(_) | Idle::Ready { .. }) => continue,
                Err(Idle::Waits { until }) => Keep::quiet(format!(
                    "{}: goes at {}",
                    crate::sweep::Phrase::NotIdle,
                    until.format("%Y-%m-%d %H:%M UTC")
                )),
                Err(Idle::Keep(why)) => why,
                Err(Idle::RanPast(why)) => {
                    hung.insert(repo.to_path_buf());
                    why.then("; this repository's other trees wait for the next pass")
                }
            };
            rep.keep(path, size.held, why);
        }
    }

    /// The trees a person answered "keep" for, read now (#3301).
    async fn kept_by_person(&self, seen: &crate::sweep::Attribution) -> crate::worktree::Kept {
        match self.ownership(seen).await {
            Some(own) => own.kept,
            None => Err(anyhow::anyhow!("no view of the fleet")),
        }
    }

    /// `sweep_orphans` over those of `trees` no person keeps; the others are in its report.
    async fn sweep_unkept(
        &self,
        trees: &[PathBuf],
        job: &SweepJob,
        cache: Option<&Path>,
    ) -> crate::sweep::Report {
        let answers = self.kept_by_person(&job.attr).await;
        let (mut free, mut kept) = (Vec::new(), Vec::new());
        for tree in trees {
            let path = scan::real(&tree.to_string_lossy());
            match crate::worktree::kept_by_answer(&answers, &path) {
                Ok(()) => free.push(tree.clone()),
                Err(why) => kept.push((path, why)),
            }
        }
        let (live, names, probe) = (&job.live, &job.live_names, self.probe);
        let pr_head = crate::sweep::real_pr_head;
        let mut rep =
            crate::sweep::sweep_orphans(&free, &job.attr, live, names, cache, probe, pr_head).await;
        for (path, why) in kept {
            let size = crate::sweep::measured_sizes(Path::new(&path)).await.held;
            rep.keep(path, size, why);
        }
        rep
    }

    /// Who owns what, read now: this instance's view, the others' and the attributed trees,
    /// with those `seen_here` that may not be saved yet. `None` when there is no view.
    pub(crate) async fn ownership(
        &self,
        seen_here: &crate::sweep::Attribution,
    ) -> Option<crate::worktree::Ownership> {
        let state = match self.view() {
            Ok(v) => v.state.clone(),
            Err(e) => {
                eprintln!("agent-fleet host: idle trees skipped, no view: {e:#}");
                return None;
            }
        };
        let (others, attribution, connected) = (self.others)(self.cfg.data_dir.clone()).await;
        // And this host's own: its `[repos]` and `--repo` flags.
        let checkouts = self.cfg.checkouts_now().and_then(|own| {
            let mut all = connected?;
            all.extend(own.into_values());
            Ok(all)
        });
        let attribution = attribution.map(|mut all| {
            for (agent, trees) in seen_here {
                all.entry(agent.clone())
                    .or_default()
                    .extend(trees.iter().cloned());
            }
            all
        });
        let cfg = &self.cfg;
        let kept = crate::leftovers::kept(&cfg.data_dir, &state, &others, &cfg.host);
        Some(crate::worktree::Ownership::new(
            state,
            others,
            attribution,
            checkouts,
            kept,
        ))
    }

    /// `git::catch_up` for one connected checkout (#2011). A pull is logged; a checkout held
    /// behind is told to the repository's lead once a head.
    async fn catch_up(&self, repo: &str, dir: &Path) {
        let root = scan::real(&dir.to_string_lossy());
        let mut record = Record::load(&self.cfg.data_dir);
        // Two looks: before the fetch, and right before the merge, as an agent may start during
        // the fetches. A shell is idle only when both say so.
        let before = Look::now(&root).await;
        let busy = || async { holds(before.as_ref(), Look::now(&root).await.as_ref()) };
        let (cause, why) = match crate::git::catch_up(dir, busy).await {
            crate::git::CaughtUp::Not => return record.free(&root),
            // It may be held as before: what is recorded stands.
            crate::git::CaughtUp::Unknown => return,
            crate::git::CaughtUp::Moved { from, to } => {
                eprintln!("agent-fleet host: {repo}: fast-forwarded {root} from {from} to {to}");
                return record.free(&root);
            }
            crate::git::CaughtUp::Held { cause, why } => (cause, why),
        };
        let Some(who_clears) = record.held(&root, cause, &why, Utc::now()) else {
            return;
        };
        let lead = self.view().ok().and_then(|v| {
            v.state
                .repo_lead(crate::state::task_project(repo), Utc::now())
        });
        let text = format!(
            "{repo}: the checkout {root} on host {} is behind its default branch and was not \
             pulled: {why}. Until it is, scripts merged since run nowhere there. {who_clears}",
            self.cfg.host
        );
        let to = lead.unwrap_or_else(|| crate::event::COORDINATOR.into());
        if self.tell(to, "INFO", text).await {
            record.told(&root, cause, Utc::now());
        }
    }

    /// The connected repos' own `[sweep] clean` commands (#430), on their own task so a long
    /// one never holds the sweep job. Returns the full report for `sweep-last.json` and the
    /// failure keys whose tells went out; empty when nothing ran.
    async fn run_repo_cleans(
        &self,
        checkouts: Vec<(String, PathBuf)>,
        why: &'static str,
        told: HashSet<String>,
        daily: BTreeSet<String>,
        unreadable: BTreeSet<String>,
    ) -> CleanDone {
        use crate::cleanup_watch::{Clean, Left, Seen};
        let pass = if why == "daily" { "daily" } else { "pressure" };
        let mut looked = Vec::new();
        let mut rep = crate::sweep::Report::default();
        let mut seen = BTreeSet::new();
        for (repo, dir) in &checkouts {
            // Each repo once: two slugs may name one checkout.
            if !seen.insert(scan::real(&dir.to_string_lossy())) {
                continue;
            }
            // Before its scripts: a checkout not pulled since one was merged runs none.
            self.catch_up(repo, dir).await;
            let clean = match crate::sweep::repo_clean(dir).await {
                Ok(Some(argv)) => {
                    crate::sweep::run_repo_clean(repo, dir, &argv, pass, &mut rep).await
                }
                Ok(None) => Clean::None,
                Err(e) => {
                    rep.keep(format!("clean {repo}"), 0, e);
                    Clean::Unknown
                }
            };
            if !daily.contains(repo) {
                continue;
            }
            // After `clean`, so it lists only what that leaves.
            let left = match crate::sweep::repo_left(dir).await {
                Ok(Some(argv)) => crate::sweep::run_repo_left(repo, dir, &argv, &mut rep).await,
                Ok(None) => Left::None,
                Err(e) => {
                    rep.keep(format!("left {repo}"), 0, e);
                    Left::Unknown
                }
            };
            let cfg = crate::fleet_config::load_in(dir, self.cfg.config_dir.as_deref()).ok();
            let main = scan::real(&dir.to_string_lossy());
            looked.push(Seen {
                repo: repo.clone(),
                clean,
                left,
                has_retire: crate::retire::script_of(cfg.as_ref().map(|c| &c.0), dir).is_some(),
                unreadable: unreadable
                    .iter()
                    .filter(|t| {
                        crate::retire::main_of(Path::new(t))
                            .is_some_and(|m| scan::real(&m.to_string_lossy()) == main)
                    })
                    .cloned()
                    .collect(),
            });
        }
        if rep.empty() {
            return CleanDone {
                ran: true,
                seen: looked,
                ..CleanDone::default()
            };
        }
        let text = rep.text(why);
        // ponytail: a lost tell is not retried; the report lands in sweep-last.json anyway.
        let sent = crate::sweep::send_selected(&rep, why, &told, |kind, text| {
            let host = self;
            async move {
                host.tell(crate::event::COORDINATOR.into(), &kind, text)
                    .await
            }
        })
        .await;
        CleanDone {
            ran: true,
            seen: looked,
            report: Some(text),
            told: sent,
        }
    }

    /// Moves each repository's offers by what the daily run saw, raising or withdrawing the card.
    /// A card the hub did not take leaves its offer where it was, for the next day.
    async fn offer_cleanups(
        &self,
        state: &State,
        schedule: &mut crate::sweep::Schedule,
        seen: Vec<crate::cleanup_watch::Seen>,
    ) {
        use crate::cleanup_watch::{Act, Reason, about, card, cause, next, verdict};
        use crate::state::AskState;
        let host = &self.cfg.host;
        let open = || {
            state.asks.iter().filter_map(|(id, a)| {
                // Passed on or with an answer on its way is still a card before the operator.
                let a = match a {
                    AskState::Open(a) => a,
                    AskState::Passed(p) => &p.ask,
                    AskState::Pending(p) => &p.ask,
                    AskState::Answered(_) | AskState::Withdrawn(_) => return None,
                };
                Some((id, a.cause.as_deref()?))
            })
        };
        for seen in seen {
            // One card of a repository at a time, the one raised just now counted.
            let mut is_asked = open()
                .any(|(_, c)| c.starts_with("cleanup:") && c.ends_with(&about(&seen.repo, host)));
            for reason in Reason::ALL {
                let cause = cause(reason, &seen.repo, host);
                let (to, act) = next(schedule.offer(&cause), verdict(reason, &seen));
                let is_done = match act {
                    // Another reason's card is open: this one waits as a suspect for its turn.
                    Some(Act::Raise) if is_asked => false,
                    Some(Act::Raise) => {
                        let card = card(reason, &seen, host);
                        is_asked = self
                            .publish(self.presence(Known::AskRaised(crate::event::AskRaised {
                                addressee: None,
                                passes: vec![],
                                merge_yes: None,
                                builds: None,
                                note_options: vec![],
                                not_urgent: true,
                                rule: Some("only a person decides to add a cleanup".into()),
                                why: Some(card.why),
                                lead: None,
                                reference: None,
                                question: card.question,
                                options: vec![crate::cleanup_watch::WRITE.into(), "No".into()],
                                recommendation: Some(crate::cleanup_watch::WRITE.into()),
                                context: Some(card.context),
                                cause: Some(cause.clone()),
                            })))
                            .await;
                        is_asked
                    }
                    Some(Act::Withdraw) => {
                        let mut is_all = true;
                        for (id, _) in open().filter(|(_, c)| *c == cause) {
                            let body = Known::AskWithdrawn(crate::event::AskWithdrawn {
                                answer: None,
                                reason: "the repository's cleanup has been good for a week".into(),
                                standing: None,
                            });
                            is_all &= self.publish(self.presence(body).re(id)).await;
                        }
                        is_all
                    }
                    _ => true,
                };
                if is_done {
                    schedule.set_offer(&cause, to, &self.cfg.data_dir);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{fake_host_cfg, host_on_fake, repo_tree};

    /// An origin whose second commit brings `clean.sh`, and its clone from before that.
    fn behind_checkout(root: &Path) -> (PathBuf, PathBuf) {
        let (origin, co) = (root.join("origin"), root.join("co"));
        std::fs::create_dir_all(origin.join(".agent-fleet")).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        git_in(&origin, &["config", "maintenance.auto", "false"]);
        std::fs::write(origin.join(".agent-fleet/a"), "a").unwrap();
        push_one(&origin);
        git_in(root, &["clone", "-q", "origin", "co"]);
        // No upkeep of the test's own: what a pull's merge starts may not be over by the next look.
        git_in(&co, &["config", "maintenance.auto", "false"]);
        crate::write_script(&origin.join(".agent-fleet/clean.sh"), "#!/bin/sh\n");
        push_one(&origin);
        (origin, co)
    }

    /// Gives the checkout `co` an upkeep that is due and takes 3 s, and leaves `mark` as it runs.
    fn slow_upkeep(co: &Path, mark: &Path) {
        git_in(co, &["config", "maintenance.auto", "true"]);
        git_in(co, &["config", "maintenance.strategy", "gc"]);
        git_in(co, &["config", "gc.autoPackLimit", "1"]);
        let hook = format!("sh -c 'echo ran >> \"{}\"; sleep 3'", mark.display());
        git_in(co, &["config", "gc.recentObjectsHook", &hook]);
        let loose = |text: &str| {
            std::fs::write(co.join(".git/x"), text).unwrap();
            let out = crate::git::command(co, &["hash-object", "-w", ".git/x"]).output();
            String::from_utf8(out.unwrap().stdout).unwrap()
        };
        // Two packs make it due; an old object nothing names makes git ask the hook.
        for text in ["one", "two"] {
            let id = loose(text);
            let pack = crate::git::command(co, &["pack-objects", "-q", ".git/objects/pack/pack"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn();
            let mut pack = pack.unwrap();
            std::io::Write::write_all(&mut pack.stdin.take().unwrap(), id.as_bytes()).unwrap();
            assert!(pack.wait().unwrap().success());
        }
        let id = loose("old");
        let (head, tail) = id.trim().split_at(2);
        let object = co.join(".git/objects").join(head).join(tail);
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(40 * 24 * 3600);
        let object = std::fs::File::open(object).unwrap();
        object.set_modified(long_ago).unwrap();
    }

    /// #3159: the upkeep the host starts is not in the checkout at the look before its own merge,
    /// and runs all the same, also where nothing is merged.
    #[tokio::test]
    async fn the_hosts_own_upkeep_holds_no_pull_and_runs() {
        for case in ["behind", "up to date", "no scripts"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (host, _fake, _) = fake_host_cfg(&root, "idle", "claude", ("", false), None).await;
            let (origin, co) = behind_checkout(&root);
            match case {
                "up to date" => git_in(&co, &["pull", "-q"]),
                "no scripts" => {
                    git_in(&origin, &["rm", "-rq", ".agent-fleet"]);
                    git_in(&origin, &["commit", "-qm", "none"]);
                }
                _ => {}
            }
            let mark = root.join("upkeep-ran");
            slow_upkeep(&co, &mark);
            host.catch_up("o/r", &co).await;
            if case == "behind" {
                let record = std::fs::read_to_string(host.cfg.data_dir.join("checkouts-held.json"));
                assert!(co.join(".agent-fleet/clean.sh").exists(), "{record:?}");
            }
            let lock = co.join(".git/objects/maintenance.lock");
            let over = async || mark.exists() && !lock.exists();
            for _ in 0..600 {
                if over().await {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(over().await, "{case}: the upkeep did not run to its end");
        }
    }

    fn git_in(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    }

    fn push_one(origin: &Path) {
        git_in(origin, &["add", "-A"]);
        git_in(origin, &["commit", "-qm", "c"]);
    }

    /// #2011: the pull comes before the script, which then runs.
    #[tokio::test]
    async fn a_checkout_behind_is_pulled_and_its_clean_script_runs() {
        use crate::cleanup_watch::Clean;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = fake_host_cfg(&root, "idle", "claude", ("", false), None).await;
        let (_origin, co) = behind_checkout(&root);
        let done = host
            .run_repo_cleans(
                vec![("o/r".to_string(), co.clone())],
                "daily",
                HashSet::new(),
                BTreeSet::from(["o/r".to_string()]),
                BTreeSet::new(),
            )
            .await;
        assert_eq!(done.seen[0].clean, Clean::Ok, "{:?}", done.report);
        assert!(co.join(".agent-fleet/clean.sh").exists());
    }

    /// #2011: a process working in the checkout holds it, and the coordinator is told, with no
    /// lead, once a cause (#3062).
    #[tokio::test]
    async fn a_held_checkout_is_told_once_a_cause() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = fake_host_cfg(&root, "idle", "claude", ("", false), None).await;
        let (origin, co) = behind_checkout(&root);
        let mut inside = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(&co)
            .spawn()
            .unwrap();
        let told = || -> Vec<(String, String)> {
            let all = host.replica.lock().unwrap().all().unwrap();
            all.iter()
                .filter_map(|e| match &e.body {
                    crate::event::Body::Known(Known::MsgSent(m)) => {
                        Some((m.to.clone(), m.text.clone()))
                    }
                    _ => None,
                })
                .collect()
        };
        host.catch_up("o/r", &co).await;
        host.catch_up("o/r", &co).await;
        let first = told();
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0].0, crate::event::COORDINATOR);
        assert!(first[0].1.contains("works in it"), "{}", first[0].1);
        assert!(!co.join(".agent-fleet/clean.sh").exists(), "not pulled");
        assert!(first[0].1.contains("Whoever runs it"), "{}", first[0].1);
        // With a lead of the repository up, another cause is told to it, and a new head is not.
        const LEAD: &str = "agent:h/s/r-lead";
        let up = Known::AgentUp(crate::event::AgentUp {
            agent: LEAD.into(),
            host: "h".into(),
            kind: None,
            state: crate::event::AgentState::Working,
            pane: None,
        });
        let role = Known::AgentRole(crate::event::AgentRole {
            agent: LEAD.into(),
            level: Some(crate::event::Level::DomainLead),
            lead: None,
            domain: Some("o/r".into()),
        });
        for body in [up, role] {
            let event = host.presence(body).into_event();
            host.replica.lock().unwrap().append(&event).unwrap();
        }
        std::fs::write(origin.join("new"), "n").unwrap();
        push_one(&origin);
        host.catch_up("o/r", &co).await;
        assert_eq!(told().len(), 1, "a new head is no new cause");
        std::fs::write(co.join("mine"), "m").unwrap();
        host.catch_up("o/r", &co).await;
        let second = told();
        assert_eq!(second.len(), 2, "{second:?}");
        assert!(second.iter().any(|(to, _)| to == LEAD), "{second:?}");
        inside.kill().unwrap();
        inside.wait().unwrap();
        // git fails to answer: the hold and its time stand.
        let record = || std::fs::read_to_string(host.cfg.data_dir.join("checkouts-held.json"));
        let before = record().unwrap();
        assert!(before.contains("since"), "{before}");
        git_in(&co, &["remote", "set-url", "origin", "/nowhere"]);
        git_in(&co, &["update-ref", "-d", "refs/remotes/origin/main"]);
        host.catch_up("o/r", &co).await;
        assert_eq!(record().unwrap(), before);
    }

    /// #3062: a shell somebody left open does not hold the pull, one that runs something does.
    #[tokio::test]
    async fn a_checkout_with_only_an_idle_shell_in_it_is_pulled() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = fake_host_cfg(&root, "idle", "claude", ("", false), None).await;
        let (_origin, co) = behind_checkout(&root);
        let moved = || co.join(".agent-fleet/clean.sh").exists();
        let mut pty = crate::platform::pty::Pty::open();
        let mut shell = std::process::Command::new("bash")
            .current_dir(&co)
            .env("HOME", &root)
            .stdin(pty.side())
            .stdout(pty.side())
            .stderr(pty.side())
            .spawn()
            .unwrap();
        let (pid, ran) = (shell.id(), root.join("ran"));
        let children = || {
            let procs = scan::table().unwrap();
            procs.0.values().filter(|p| p.ppid == pid).count()
        };
        // The child stands elsewhere: the shell alone is in the checkout.
        pty.type_in(&format!(
            "(cd / && exec sleep 60) & touch '{}'\n",
            ran.display()
        ));
        for _ in 0..500 {
            if ran.exists() && children() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        host.catch_up("o/r", &co).await;
        let pulled_over_a_child = moved();
        pty.type_in("kill %1; wait\n");
        // At rest: two looks agree, as `catch_up` asks. Its prompt is drawn after its child is gone.
        let at = scan::real(&co.to_string_lossy());
        let mut before = Look::now(&at).await;
        let mut held = None;
        for _ in 0..200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let now = Look::now(&at).await;
            held = holds(before.as_ref(), now.as_ref());
            if held.is_none() {
                break;
            }
            before = now;
        }
        // What the second says, not the first.
        let _ = std::fs::remove_file(host.cfg.data_dir.join("checkouts-held.json"));
        host.catch_up("o/r", &co).await;
        let pulled = moved();
        let record = std::fs::read_to_string(host.cfg.data_dir.join("checkouts-held.json"));
        shell.kill().unwrap();
        shell.wait().unwrap();
        assert!(!pulled_over_a_child, "a shell with a child holds it");
        assert_eq!(held, None, "the shell came to no rest");
        assert!(pulled, "an idle shell does not: {record:?}");
    }

    /// #2011: the processes are read after the fetch, so one that started during it holds the
    /// pull, and so does a merge gate that runs from the checkout.
    #[tokio::test]
    async fn what_starts_during_the_fetch_or_gates_from_the_checkout_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = fake_host_cfg(&root, "idle", "claude", ("", false), None).await;
        let (_origin, co) = behind_checkout(&root);
        let held = || std::fs::read_to_string(host.cfg.data_dir.join("checkouts-held.json"));
        let moved = || co.join(".agent-fleet/clean.sh").exists();

        let gate = crate::lock::try_lock(&co.join(".git").join(crate::git::GATE_LOCK))
            .unwrap()
            .unwrap();
        host.catch_up("o/r", &co).await;
        assert!(!moved() && held().is_ok(), "a running gate holds it");
        drop(gate);

        // The far end of the fetch starts a process in the checkout.
        let (upload, pid) = (root.join("upload-pack"), root.join("pid"));
        crate::write_script(
            &upload,
            &format!(
                "#!/bin/sh\ncd '{}' && {{ sleep 60 >/dev/null 2>&1 </dev/null & echo $! >'{}'; }}\n\
                 cd /\nexec git upload-pack \"$@\"\n",
                co.display(),
                pid.display()
            ),
        );
        let set = [
            "config",
            "remote.origin.uploadpack",
            upload.to_str().unwrap(),
        ];
        let ok = crate::git::command(&co, &set).status().unwrap().success();
        assert!(ok);
        host.catch_up("o/r", &co).await;
        let pid = std::fs::read_to_string(&pid).unwrap();
        let pulled = moved();
        let _ = std::process::Command::new("kill").arg(pid.trim()).status();
        assert!(!pulled, "a process started during the fetch holds it");
    }

    #[test]
    fn a_told_key_is_remembered_across_a_host_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut sw = Sweeps::load(dir.path());
        sw.apply(
            SweepDone {
                told: vec!["kept /t/a dirty".to_string()],
                ..SweepDone::default()
            },
            dir.path(),
        );
        assert!(sw.told.contains("kept /t/a dirty"));
        let sw = Sweeps::load(dir.path());
        assert!(
            sw.told.contains("kept /t/a dirty"),
            "the restarted host does not tell it again"
        );
    }

    #[tokio::test]
    async fn the_idle_pass_removes_an_old_unowned_tree_and_names_one_it_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let root = dir.path().canonicalize().unwrap();
        let (old_co, old) = repo_tree(&root, "old");
        let (new_co, new) = repo_tree(&root, "new");
        let gitdir = crate::scan::worktree_gitdir(&old.to_string_lossy()).unwrap();
        // A checkout at its creation, ten days ago: no reflog entry is newer.
        std::fs::write(gitdir.join("logs/HEAD"), "").unwrap();
        let then = std::time::SystemTime::now() - Duration::from_secs(10 * 86400);
        for file in [gitdir.join("commondir"), gitdir.join("HEAD"), old.clone()] {
            let file = std::fs::File::open(file).unwrap();
            file.set_modified(then).unwrap();
        }
        let made: Vec<(PathBuf, String)> = [(&old, &old_co), (&new, &new_co)]
            .map(|(t, co)| (t.clone(), co.display().to_string()))
            .into();
        let mut rep = crate::sweep::Report::default();
        host.reap_idle_trees(&made, &HashSet::new(), &Default::default(), &mut rep)
            .await;
        assert!(!old.exists() && new.exists(), "{rep:?}");
        assert_eq!(rep.removed.len(), 1, "{rep:?}");
        let [(path, _, why)] = &rep.kept[..] else {
            panic!("{rep:?}");
        };
        assert_eq!(path, &new.display().to_string());
        assert!(why.class() == crate::sweep::Class::Quiet, "{why}");
    }

    /// The clean, pushed tree of a new repository, with a `.env` git ignores, idle for 4 days:
    /// (checkout, tree).
    fn a_persons_tree(root: &Path, name: &str) -> (PathBuf, PathBuf) {
        let (co, tree) = repo_tree(root, name);
        std::fs::write(co.join(".git/info/exclude"), ".env\n").unwrap();
        std::fs::write(tree.join(".env"), "KEY=1").unwrap();
        let gitdir = scan::worktree_gitdir(&tree.to_string_lossy()).unwrap();
        std::fs::write(gitdir.join("logs/HEAD"), "").unwrap();
        let then = std::time::SystemTime::now() - Duration::from_secs(4 * 86400);
        for file in [gitdir.join("commondir"), gitdir.join("HEAD"), tree.clone()] {
            let file = std::fs::File::open(file).unwrap();
            file.set_modified(then).unwrap();
        }
        (co, tree)
    }

    /// #3060: an agent only stood in the one, the other was taken away with `repo rm`.
    #[tokio::test]
    async fn the_idle_pass_takes_a_tree_of_a_connected_repository_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let config = root.join("config");
        std::fs::create_dir(&config).unwrap();
        let made: Vec<(PathBuf, String)> = ["never", "marked", "taken-away", "born", "connected"]
            .map(|name| {
                let (co, tree) = a_persons_tree(&root, name);
                (tree, co.display().to_string())
            })
            .into();
        let [never, marked, away, born, connected] = [0, 1, 2, 3, 4].map(|i| made[i].0.clone());
        // Written by guess, for an agent nobody knows any more.
        crate::sweep::mark(&marked.to_string_lossy(), "agent:h/s/gone");
        let gitdir = scan::worktree_gitdir(&born.to_string_lossy()).unwrap();
        std::fs::write(
            gitdir.join("agent-fleet-birth"),
            json!({ "path": born, "agent": "agent:h/s/gone", "at": Utc::now() }).to_string(),
        )
        .unwrap();
        let toml = |repos: &[usize]| {
            let line = |i: &usize| format!("\"o/r{i}\" = \"{}\"\n", made[*i].1);
            let lines: String = repos.iter().map(line).collect();
            std::fs::write(config.join("fleet.toml"), format!("[repos]\n{lines}")).unwrap();
        };
        let _list = crate::connected::tests::pretend(Ok(vec![]));
        toml(&[2, 3, 4]);
        let (host, _fake, _) =
            fake_host_cfg(&root, "idle", "claude", ("", false), Some(config.clone())).await;
        crate::setup::rm(&config, "o/r2").unwrap();
        crate::setup::rm(&config, "o/r3").unwrap();
        let sweep = async || {
            let mut rep = crate::sweep::Report::default();
            host.reap_idle_trees(&made, &HashSet::new(), &Default::default(), &mut rep)
                .await;
            rep
        };
        let rep = sweep().await;
        for tree in [&never, &marked, &away] {
            assert!(tree.join(".env").exists(), "{tree:?}: {rep:?}");
        }
        assert!(!born.exists() && !connected.exists(), "{rep:?}");
        assert!(rep.kept.is_empty(), "nobody hears of them: {rep:?}");
        // Connected again it is as before.
        toml(&[2]);
        sweep().await;
        assert!(never.exists() && marked.exists() && !away.exists());
    }

    /// Who is connected cannot be told: not even what the fleet made goes.
    #[tokio::test]
    async fn no_pass_removes_a_tree_while_the_connected_repositories_are_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = fake_host_cfg(&root, "idle", "claude", ("", false), None).await;
        let (co, tree) = a_persons_tree(&root, "a");
        let made = vec![(tree.clone(), co.display().to_string())];
        let _list = crate::connected::tests::pretend(Err("torn".into()));
        let mut rep = crate::sweep::Report::default();
        host.reap_idle_trees(&made, &HashSet::new(), &Default::default(), &mut rep)
            .await;
        assert!(tree.exists(), "{rep:?}");
    }

    /// #2034: a hook past its limit is not met again on the next tree of its repository.
    #[tokio::test]
    async fn the_idle_pass_leaves_a_repositorys_other_trees_after_a_hook_that_hung() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let root = dir.path().canonicalize().unwrap();
        let (co, first) = repo_tree(&root, "r");
        let second = root.join("second");
        let added = std::process::Command::new("git")
            .arg("-C")
            .arg(&co)
            .args(["worktree", "add", "-q", "--detach"])
            .arg(&second)
            .status()
            .unwrap();
        assert!(added.success());
        let then = std::time::SystemTime::now() - Duration::from_secs(10 * 86400);
        for tree in [&first, &second] {
            let gitdir = crate::scan::worktree_gitdir(&tree.to_string_lossy()).unwrap();
            std::fs::create_dir_all(gitdir.join("logs")).unwrap();
            std::fs::write(gitdir.join("logs/HEAD"), "").unwrap();
            for file in [gitdir.join("commondir"), gitdir.join("HEAD"), tree.clone()] {
                let file = std::fs::File::open(file).unwrap();
                file.set_modified(then).unwrap();
            }
        }
        let log = root.join("ran");
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        crate::write_script(
            &co.join(".agent-fleet/hook"),
            &format!("#!/bin/sh\necho x >> '{}'\nexec sleep 300\n", log.display()),
        );
        let made: Vec<(PathBuf, String)> = [&first, &second]
            .map(|t| (t.clone(), co.display().to_string()))
            .into();
        let mut rep = crate::sweep::Report::default();
        crate::retire::SCRIPT_LIMIT_HERE.set(Some(Duration::from_secs(3)));
        host.reap_idle_trees(&made, &HashSet::new(), &Default::default(), &mut rep)
            .await;
        crate::retire::SCRIPT_LIMIT_HERE.set(None);
        assert_eq!(std::fs::read_to_string(log).unwrap(), "x\n", "{rep:?}");
        assert!(first.exists() && second.exists(), "{rep:?}");
        assert_eq!(rep.kept.len(), 1, "{rep:?}");
        assert!(rep.kept[0].2.contains("wait for the next pass"), "{rep:?}");
    }

    #[tokio::test]
    async fn the_idle_pass_keeps_a_connected_linked_checkout_and_a_tree_over_another() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (co, linked) = repo_tree(&root, "r");
        let outer = root.join("outer");
        let inner = outer.join("in/x");
        std::fs::write(co.join(".git/info/exclude"), "in/\n").unwrap();
        for tree in [&outer, &inner] {
            let added = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(["worktree", "add", "-q", "--detach"])
                .arg(tree)
                .status()
                .unwrap();
            assert!(added.success());
        }
        let config = root.join("config");
        std::fs::create_dir(&config).unwrap();
        let repos = format!("[repos]\n\"o/r\" = \"{}\"\n", linked.display());
        std::fs::write(config.join("fleet.toml"), repos).unwrap();
        let (host, _fake, _) =
            fake_host_cfg(&root, "idle", "claude", ("", false), Some(config)).await;
        let made: Vec<(PathBuf, String)> = [&linked, &outer]
            .map(|t| (t.clone(), co.display().to_string()))
            .into();
        let mut rep = crate::sweep::Report::default();
        host.reap_idle_trees(&made, &HashSet::new(), &Default::default(), &mut rep)
            .await;
        assert!(linked.exists() && inner.exists(), "{rep:?}");
        let why: Vec<&str> = rep.kept.iter().map(|(.., why)| &**why).collect();
        assert!(
            why[0].contains("connected repository's checkout"),
            "{why:?}"
        );
        assert!(why[1].ends_with("lies below it"), "{why:?}");
    }

    /// #1715: a sweep's notice is followed by its detail, one `disk.freed` a repository, which
    /// names the notice and never says more than it.
    #[tokio::test]
    async fn a_sweep_notice_is_followed_by_what_it_freed_by_kind() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let mut cleared = Cleared::default();
        cleared.tree(Some("app"), 200_000_000, 150_000_000, 0);
        cleared.add(None, crate::cleared::TEMPORARY, 100_000_000);
        let text = "disk sweep (daily): freed 0.2 GB unshared".to_string();
        assert!(
            host.tell_cleared(crate::event::COORDINATOR.into(), "INFO", text, &cleared)
                .await
        );
        assert!(
            host.tell_cleared(
                crate::event::COORDINATOR.into(),
                "BLOCKED",
                "a card".into(),
                &cleared
            )
            .await
        );
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        let events: Vec<crate::event::Event> = spool
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| serde_json::from_value(v.get("event").cloned().unwrap_or(v)).ok())
            .collect();
        let mut tally = crate::freed::Tally::default();
        events.iter().for_each(|e| tally.add(e));
        let report = tally.report(Utc::now());
        assert_eq!(report.total, 200_000_000, "{spool}");
        let named: u64 = report
            .cuts
            .iter()
            .flat_map(|c| c.kinds.values())
            .map(|k| k.bytes)
            .sum();
        assert_eq!(named, 200_000_000, "{spool}");
        // The second tell is no notice; the first is detailed once a repository.
        assert_eq!(spool.matches("\"disk.freed\"").count(), 2, "{spool}");
    }

    /// #3161: the loop reads this very machine and notes what it read, with no heavy queue set up.
    #[tokio::test]
    async fn the_machine_watch_looks_at_once_and_with_no_setting() {
        let dir = tempfile::tempdir().unwrap();
        // A look saves its states last, on a thread that `abort` does not stop, and only when one
        // changed. Out of this one every look goes, whatever it reads, so the save shows that the
        // look is over and nothing writes any more once the folder is gone.
        let saved = dir.path().join("machine-watch.json");
        let since = Utc::now() - chrono::Duration::days(1);
        let easing = json!({"disk": {"easing": {"since": since, "told": "nothing"}}}).to_string();
        std::fs::write(&saved, &easing).unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        assert!(host.cfg.heavy_root.is_none());
        let watch = tokio::spawn(crate::machine_watch::watch_loop(host.clone()));
        let mut over = false;
        for _ in 0..300 {
            over = std::fs::read_to_string(&saved).unwrap() != easing;
            if over {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(over, "no look came to its end");
        assert!(!watch.is_finished());
        watch.abort();
        let line = std::fs::read_to_string(dir.path().join("machine-watch.log")).unwrap();
        let numbers: Vec<f64> = line
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect();
        assert_eq!(numbers.len(), 7, "{line}");
        assert!(
            numbers[1] > 0.0 && numbers[4] > 0.0,
            "memory and disk: {line}"
        );
    }

    /// #3161: with no hub and no coordinator the ring is kept, and the leads of this machine
    /// have theirs beside it.
    #[tokio::test]
    async fn the_machine_watch_rings_while_the_hub_is_away() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let state = host.view().unwrap();
        assert!(crate::machine_watch::ring_for_test(&host, &state.state).await);
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        assert_eq!(
            spool.matches("MACHINE CRITICAL on h: memory").count(),
            1,
            "{spool}"
        );
        assert!(
            spool.contains("HIGH-LOAD") && spool.contains("machine:memory"),
            "{spool}"
        );
        assert!(spool.contains("Biggest programs"), "{spool}");
    }

    /// #3161, #577: the card with what was kept goes out whether or not the watch rang before,
    /// and the watch hears of the one about its own disk.
    #[tokio::test]
    async fn the_sweeps_card_goes_out_and_the_machine_watch_hears_of_its_own_disk() {
        fn two_disks(p: &Path) -> Option<(u64, u64, u64)> {
            let other = p.starts_with("/elsewhere");
            Some((1 + u64::from(other), 1_000_000_000, 500_000_000_000))
        }
        let dir = tempfile::tempdir().unwrap();
        let nobody = ("", false);
        let (host, _fake, _) =
            crate::host::tests::fake_host_fs(dir.path(), "idle", "claude", nobody, None, two_disks)
                .await;
        let cards = || {
            let spool = std::fs::read_to_string(dir.path().join("spool.jsonl"));
            spool
                .unwrap_or_default()
                .matches("DECIDE disk floor")
                .count()
        };
        let (here, there) = (
            ["/w: 1.0 GB free".into()],
            ["/elsewhere: 1.0 GB free".into()],
        );
        let nothing = HashSet::new();
        assert!(host.tell_floor(&there, &[], &nothing).await.is_some());
        let f = host.freeing();
        assert_eq!((cards(), f.done, f.said), (1, None, None), "another disk");
        let key = host.tell_floor(&here, &[], &nothing).await.unwrap();
        assert_eq!(cards(), 2);
        assert!(host.freeing().said.is_some());
        // Once a day; that nothing more can be freed is still known.
        *host.freeing.lock().unwrap() = Freeing::default();
        let told = HashSet::from([key]);
        assert_eq!(host.tell_floor(&here, &[], &told).await, None);
        let f = host.freeing();
        assert_eq!((cards(), f.said), (2, None));
        assert!(f.done.is_some());

        // Room again: the next shortage is a new one.
        let mut f = host.freeing();
        f.sweep(true, Utc::now());
        let began = f.began;
        f.sweep(true, Utc::now() + chrono::Duration::minutes(30));
        assert!(
            began.is_some() && f.began == began,
            "the first sweep counts"
        );
        f.sweep(false, Utc::now());
        assert_eq!((f.began, f.said, f.done), (None, None, None));
    }

    #[tokio::test]
    async fn a_retired_agents_reap_report_is_kept_even_without_a_due_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let extra = dir.path().join("extra");
        std::fs::create_dir(&extra).unwrap();
        let agent = "agent:h/s/old";
        let mut attr = crate::sweep::Attribution::new();
        attr.insert(
            agent.into(),
            BTreeSet::from([extra.to_string_lossy().into_owned()]),
        );
        let job = SweepJob {
            attr,
            gone: BTreeSet::from([agent.into()]),
            leads: BTreeMap::from([(agent.into(), crate::event::COORDINATOR.into())]),
            ..a_job(dir.path())
        };
        let done = host.run_sweep(job).await;
        let report = done
            .reap_report
            .expect("the reap's detail is kept beside the sweep report");
        assert!(
            report.contains("disk sweep (agent:h/s/old retired)")
                && report.contains("extra")
                && report.contains("unproven:"),
            "{report}"
        );
        assert!(
            done.report.is_none(),
            "no due sweep ran, so its stored report is not replaced"
        );
    }

    #[test]
    fn the_floor_card_reads_the_same_full_report_as_the_stored_sweep() {
        let mut rep = crate::sweep::Report::default();
        rep.kept.push((
            "/w/coordinator".into(),
            2_000_000_000,
            Keep::work("2 commits on no remote"),
        ));
        let mut lead_full = crate::sweep::Report::default();
        lead_full.kept.push((
            "/w/lead-owned".into(),
            3_000_000_000,
            Keep::quiet("down only 4m"),
        ));
        let full = full_sweep_report(&rep, &lead_full);
        let card = crate::sweep::floor_card(&["/home: 1.2 GB free".into()], &full.kept)
            .expect("kept trees make a decision card");
        assert!(card.contains("/w/lead-owned"), "{card}");
        assert!(
            !card.contains("nothing the fleet tracks is left"),
            "a lead-owned tree is still the fleet's leftover: {card}"
        );
    }

    #[test]
    fn a_reap_report_does_not_replace_the_due_sweep_report_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut sw = Sweeps::load(dir.path());
        sw.schedule.note("due report".into(), dir.path());
        sw.apply(
            SweepDone {
                reap_report: Some("reap report".into()),
                ..SweepDone::default()
            },
            dir.path(),
        );
        let stored: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("sweep-last.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(stored["report"], "due report");
        assert_eq!(stored["reap_report"], "reap report");
    }

    #[tokio::test]
    async fn two_bad_days_of_a_repository_raise_one_card() {
        use crate::cleanup_watch::{Clean, Left, Offer};
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        let script = |name: &str, body: &str| {
            crate::write_script(&repo.join(".agent-fleet").join(name), body);
        };
        script(
            "clean.sh",
            "#!/bin/sh\n[ \"$AGENT_FLEET_CLEAN\" = daily ]\n",
        );
        script("left.sh", "#!/bin/sh\necho '- db_of_a_gone_tree'\n");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "maintenance.auto", "false"],
            &["add", "-A"],
            &["commit", "-q", "-m", "c"],
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        ] {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        }
        let done = host
            .run_repo_cleans(
                vec![("o/r".to_string(), repo)],
                "daily",
                HashSet::new(),
                BTreeSet::from(["o/r".to_string()]),
                BTreeSet::new(),
            )
            .await;
        assert!(done.ran, "a finished run keeps its claim");
        let seen = done.seen.clone();
        assert_eq!(seen[0].clean, Clean::Ok, "{:?}", done.report);
        assert_eq!(
            seen[0].left,
            Left::Listed(vec!["- db_of_a_gone_tree".into()])
        );
        let mut schedule = crate::sweep::Schedule::default();
        let state = State::default();
        let cause = "cleanup:leftovers:o/r@h";
        host.offer_cleanups(&state, &mut schedule, seen.clone())
            .await;
        assert_eq!(schedule.offer(cause), Some(Offer::Suspect));
        host.offer_cleanups(&state, &mut schedule, seen).await;
        assert_eq!(schedule.offer(cause), Some(Offer::Asked { good: 0 }));
        let cards: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                crate::event::Body::Known(Known::AskRaised(a)) => a.cause.clone(),
                _ => None,
            })
            .collect();
        assert_eq!(cards, [cause]);
        // With that card open, a second reason waits and raises nothing.
        let mut open = State::default();
        for e in &host.replica.lock().unwrap().all().unwrap() {
            open.apply(e);
        }
        let mut failing = done.seen.clone();
        failing[0].clean = Clean::Failed("exit 1".into());
        for _ in 0..2 {
            host.offer_cleanups(&open, &mut schedule, failing.clone())
                .await;
        }
        assert_eq!(schedule.offer("cleanup:fails:o/r@h"), Some(Offer::Suspect));
    }

    #[tokio::test]
    async fn a_retire_and_left_without_clean_is_told_on_the_second_bad_day() {
        use crate::cleanup_watch::{Clean, Left, Offer};
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        crate::write_script(
            &repo.join(".agent-fleet").join("retire.sh"),
            "#!/bin/sh\nexit 0\n",
        );
        crate::write_script(
            &repo.join(".agent-fleet").join("left.sh"),
            "#!/bin/sh\necho '- db_of_a_gone_tree'\n",
        );
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "maintenance.auto", "false"],
            &["add", "-A"],
            &["commit", "-q", "-m", "c"],
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        ] {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        }
        let cause = "cleanup:leftovers:o/r@h";
        let mut schedule = crate::sweep::Schedule::default();
        let state = State::default();
        async fn day(
            host: &crate::host::Host,
            repo: &Path,
            state: &State,
            schedule: &mut crate::sweep::Schedule,
        ) {
            let done = host
                .run_repo_cleans(
                    vec![("o/r".to_string(), repo.to_path_buf())],
                    "daily",
                    HashSet::new(),
                    BTreeSet::from(["o/r".to_string()]),
                    BTreeSet::new(),
                )
                .await;
            assert!(done.ran, "a finished run keeps its claim");
            let seen = done.seen.clone();
            assert_eq!(seen[0].clean, Clean::None, "{:?}", done.report);
            assert!(seen[0].has_retire, "a retire script is there");
            assert_eq!(
                seen[0].left,
                Left::Listed(vec!["- db_of_a_gone_tree".into()])
            );
            host.offer_cleanups(state, schedule, seen).await;
        }
        day(&host, &repo, &state, &mut schedule).await;
        assert_eq!(schedule.offer(cause), Some(Offer::Suspect));
        let cards = |host: &crate::host::Host| -> Vec<(String, String, String)> {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter_map(|e| match &e.body {
                    crate::event::Body::Known(Known::AskRaised(a)) => Some((
                        a.cause.clone()?,
                        a.question.clone(),
                        a.context.clone().unwrap_or_default(),
                    )),
                    _ => None,
                })
                .collect()
        };
        assert!(cards(&host).is_empty(), "one bad day is not news");
        day(&host, &repo, &state, &mut schedule).await;
        assert_eq!(schedule.offer(cause), Some(Offer::Asked { good: 0 }));
        let raised = cards(&host);
        assert_eq!(raised.len(), 1, "{raised:?}");
        assert_eq!(raised[0].0, cause);
        assert!(
            raised[0]
                .1
                .starts_with("o/r on h: things stay there that belong to no worktree."),
            "{}",
            raised[0].1
        );
        assert!(
            raised[0].2.contains("left: - db_of_a_gone_tree"),
            "the card names what stays: {}",
            raised[0].2
        );
    }

    #[tokio::test]
    async fn a_repo_clean_failure_is_told_once_by_the_clean_task() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        let script = repo.join("clean.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 3\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            repo.join(".agent-fleet/fleet.toml"),
            "[sweep]\nclean = [\"./clean.sh\"]\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "maintenance.auto", "false"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "c"]);
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ]);

        let checkouts = vec![("owner/repo".to_string(), repo)];
        let first = host
            .run_repo_cleans(
                checkouts.clone(),
                "daily",
                HashSet::new(),
                BTreeSet::new(),
                BTreeSet::new(),
            )
            .await;
        assert_eq!(first.told.len(), 1, "one failure tell: {first:?}");
        assert!(
            first
                .report
                .as_deref()
                .is_some_and(|r| r.contains("clean owner/repo") && r.contains("exit 3")),
            "{:?}",
            first.report
        );
        let again = host
            .run_repo_cleans(
                checkouts,
                "daily",
                first.told.iter().cloned().collect::<HashSet<_>>(),
                BTreeSet::new(),
                BTreeSet::new(),
            )
            .await;
        assert!(
            again.told.is_empty(),
            "the same failure is not told again: {again:?}"
        );
    }

    #[test]
    fn the_breakdown_opens_only_worktrees_and_declared_caches() {
        // #248: walking home made macOS ask for TCC folders (#235) and network volumes (#240).
        // Only herdr's worktrees and the declared caches are ever handed to dust.
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let mk = |p: &str| std::fs::create_dir_all(home.join(p)).unwrap();
        for d in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Movies",
            "Music",
            "Library/Mail",
            "Library/Containers",
            "OrbStack",
            "code",
            ".cache",
            ".npm",
            "Library/Developer/Xcode/DerivedData",
            ".herdr/worktrees/repo/w1",
            ".herdr/worktrees/repo/w2",
            ".herdr/worktrees/flat/src",
            "Library/Application Support/Google/Chrome-headless",
            "Library/Application Support/AddressBook",
            "code/app/.claude/worktrees/sub",
            "code/bare",
            "code/linked/.claude",
        ] {
            mk(d);
        }
        let wt = home.join(".herdr/worktrees");
        std::fs::write(wt.join("loose.txt"), b"x").unwrap();
        std::fs::write(wt.join("repo/stray.txt"), b"x").unwrap();
        // A worktree made straight in the worktrees dir is one root, not one per folder.
        std::fs::write(wt.join("flat/.git"), b"gitdir: x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(home.join("Music"), wt.join("repo/tunes")).unwrap();
            std::os::unix::fs::symlink(home.join("Documents"), home.join(".maestro")).unwrap();
        }
        // ~/.npm sits on a mount home is not on: never scanned, like ~/OrbStack.
        let mounts: HashSet<PathBuf> = [home.join("OrbStack"), home.join(".npm")].into();
        // The checkouts the host serves: Claude Code's subagent worktrees inside each are
        // measured; a checkout without them, or with them behind a symlink, adds nothing.
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            home.join("code/app/.claude/worktrees"),
            home.join("code/linked/.claude/worktrees"),
        )
        .unwrap();
        let checkouts = ["app", "bare", "linked", "gone"].map(|c| home.join("code").join(c));

        // The `ios` preset off (the default): only the generic caches are measured.
        let (_, caches) = disk_roots(home, &wt, &checkouts, &mounts, false);
        assert_eq!(caches, vec![home.join(".cache")]);
        let (trees, caches) = disk_roots(home, &wt, &checkouts, &mounts, true);
        assert_eq!(
            trees,
            vec![
                wt.join("flat"),
                wt.join("repo/w1"),
                wt.join("repo/w2"),
                home.join("code/app/.claude/worktrees"),
            ]
        );
        assert_eq!(
            caches,
            vec![
                home.join(".cache"),
                home.join("Library/Application Support/Google/Chrome-headless"),
                home.join("Library/Developer/Xcode/DerivedData")
            ]
        );
        // The generic list names no iOS cache; the preset adds exactly today's five.
        assert_eq!(
            CACHE_ROOTS,
            [
                ".cache",
                ".npm",
                ".bun/install/cache",
                ".cargo/registry",
                "Library/Caches/agent-fleet"
            ]
        );
        assert_eq!(IOS_CACHE_ROOTS.len(), 5);
        // The declared lists themselves name no TCC folder.
        for c in CACHE_ROOTS.iter().chain(&IOS_CACHE_ROOTS) {
            assert!(
                [
                    "Desktop",
                    "Documents",
                    "Downloads",
                    "Pictures",
                    "Movies",
                    "Music"
                ]
                .iter()
                .all(|d| !Path::new(c).starts_with(d)),
                "{c}"
            );
            assert!(
                !c.starts_with("Library/")
                    || c.starts_with("Library/Caches/")
                    || c.starts_with("Library/Developer/")
                    || c.starts_with("Library/Application Support/Google/"),
                "{c}"
            );
        }
        // A worktrees dir on a mount home is not on is not scanned at all.
        let off: HashSet<PathBuf> = [wt.clone()].into();
        assert!(disk_roots(home, &wt, &[], &off, true).0.is_empty());
        // A mount that holds home itself (the root fs, a data volume) is not foreign.
        let up: HashSet<PathBuf> = [home.parent().unwrap().to_path_buf()].into();
        assert_eq!(disk_roots(home, &wt, &[], &up, true).0.len(), 3);
        // No home at all: nothing.
        let gone = home.join("gone");
        assert_eq!(
            disk_roots(&gone, &gone.join("wt"), &[], &HashSet::new(), true),
            (vec![], vec![])
        );
        // dust never crosses into a mount nested deeper in a root, and takes no path filter.
        let args = dust_args(&trees, 12, 0);
        assert!(args.contains(&"-x".into()));
        assert!(!args.contains(&"-X".into()));

        assert_eq!(
            crate::platform::procfs::parse_mounts(
                "auto_home /System/Volumes/Data/home autofs rw 0 0\nOrbStack:/OrbStack /home/k/Orb\\040Stack nfs rw 0 0\n/dev/sda1 / ext4 rw 0 0\n"
            ),
            HashSet::from([
                PathBuf::from("/System/Volumes/Data/home"),
                PathBuf::from("/home/k/Orb Stack")
            ])
        );
    }

    /// This machine's real breakdown and its time (#248: under 10 s on the Mac). Ignored: it
    /// reads the live worktrees and caches. `CHECKOUTS=a:b cargo test real_breakdown -- --ignored
    /// --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn real_breakdown_meets_its_budget() {
        let checkouts: Vec<PathBuf> = std::env::var_os("CHECKOUTS")
            .map(|v| std::env::split_paths(&v).collect())
            .unwrap_or_default();
        // Three breakdowns sharing one memory, as three of the host's 30-minute runs would.
        let mut sizes = Sizes::new();
        for run in 1..=3 {
            let t = Instant::now();
            let entries = dust_breakdown(
                std::env::temp_dir(),
                checkouts.clone(),
                true,
                &BTreeMap::new(),
                &mut sizes,
            )
            .await;
            let took = t.elapsed();
            if run == 3 {
                for e in &entries {
                    println!("{:>9} {:>6.1} GB  {}", e.root, e.bytes as f64 / 1e9, e.path);
                }
            }
            println!("run {run}: {} entries in {took:.1?}", entries.len());
            assert!(took < DUST_TIMEOUT + Duration::from_secs(1), "{took:?}");
        }
    }

    /// #1526: the hub's fold has this host's list after every report it accepts, whatever
    /// happened to the ones before; only a change of hub under a report already on its way
    /// hides it, until the next one.
    #[test]
    fn a_host_leaves_the_breakdown_out_only_while_the_hub_has_it() {
        let (start, day) = (Instant::now(), Utc::now());
        let mut listed = None;
        let mut hub = State::default();
        // The report of minute `min`: sent under `stream`, its list measured at minute `m`.
        // Whether the list went in, and whether the hub's fold has it.
        let mut report = |hub: &mut State, min: u64, m: i64, stream: Option<u64>, ok: bool| {
            let secs = |m: u64| start + Duration::from_secs(m * 60);
            let ts = day + chrono::Duration::minutes(min as i64);
            let one = Listing {
                measured: Some(day + chrono::Duration::minutes(m)),
                stream: stream.map(secs),
                at: secs(min),
            };
            let list = vec![DiskEntry {
                root: "cache".into(),
                path: format!("/measured/{m}"),
                bytes: 1,
                agent: None,
            }];
            let left_out = one.leaves_out(listed);
            listed = one.sent(listed, ok);
            if ok {
                let health: HostHealth = serde_json::from_value(json!({
                    "host": "h", "disk_free": 1, "disk_total": 2, "agents": 0,
                    "disk": DiskReport {
                        sampled_at: ts,
                        breakdown_at: one.measured,
                        breakdown: if left_out { Vec::new() } else { list.clone() },
                    },
                }))
                .unwrap();
                let actor = Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                };
                let health = Known::HostHealth(Box::new(health));
                let mut e = Envelope::new(actor, "p", health).into_event();
                e.ts = ts;
                hub.apply(&e);
            }
            let has = hub.hosts.get("h").and_then(|h| h.disk.as_ref());
            (!left_out, has.is_some_and(|d| d.breakdown == list))
        };
        let (sent, left_out) = ((true, true), (false, true));
        assert_eq!(report(&mut hub, 1, 0, None, true), sent, "no stream yet");
        assert_eq!(report(&mut hub, 2, 0, Some(1), true), sent, "a new stream");
        assert_eq!(report(&mut hub, 3, 0, Some(1), true), left_out);
        assert_eq!(report(&mut hub, 4, 0, Some(1), true), left_out);
        assert_eq!(report(&mut hub, 5, 5, Some(1), true), sent, "measured anew");
        assert_eq!(report(&mut hub, 6, 5, Some(1), true), left_out);
        // Spooled or refused: in doubt until the hub has accepted the list again.
        assert!(!report(&mut hub, 7, 5, Some(1), false).0);
        assert!(report(&mut hub, 8, 5, Some(1), false).0);
        assert_eq!(report(&mut hub, 9, 5, Some(1), true), sent);
        assert_eq!(report(&mut hub, 10, 5, Some(1), true), left_out);
        // The hub is replaced by one from an older copy: the stream ended.
        hub = State::default();
        assert_eq!(report(&mut hub, 11, 5, None, true), sent);
        assert_eq!(
            report(&mut hub, 12, 5, None, true),
            sent,
            "not followed yet"
        );
        assert_eq!(report(&mut hub, 13, 5, Some(12), true), sent);
        assert_eq!(report(&mut hub, 14, 5, Some(12), true), left_out);
        // Replaced with the stream's end not seen: hidden, but for no longer than a refresh.
        hub = State::default();
        for min in 15..43 {
            assert_eq!(report(&mut hub, min, 5, Some(12), true), (false, false));
        }
        assert_eq!(report(&mut hub, 43, 5, Some(12), true), sent, "30 min on");
    }

    #[test]
    fn a_breakdown_measures_the_never_measured_first_and_a_hopeless_root_last() {
        let [a, b, c, d] = ["/a", "/b", "/c", "/d"].map(PathBuf::from);
        let t = Instant::now();
        let at = |s| RootSize {
            at: Some(t + Duration::from_secs(s)),
            ..RootSize::default()
        };
        // /a measured last, /b before it; /c timed out on leftover time and was never measured;
        // /d timed out with the whole budget to itself, so it goes behind everything.
        let gave_up = RootSize {
            gave_up: true,
            ..RootSize::default()
        };
        let sizes: Sizes = [
            (a.clone(), at(2)),
            (b.clone(), at(1)),
            (c.clone(), RootSize::default()),
            (d.clone(), gave_up),
        ]
        .into();
        let roots = [&d, &a, &b, &c].map(|p| (p.clone(), "cache")).to_vec();
        let order: Vec<PathBuf> = scan_order(roots, &sizes).into_iter().map(|r| r.0).collect();
        assert_eq!(order, vec![c, b, a, d]);
    }

    #[test]
    fn cache_dust_is_split_into_agent_owned_dirs_and_the_unowned_remainder() {
        let agents = BTreeMap::from([("dv-1".to_string(), Some("agent:h/s/dv-1".to_string()))]);
        let json = r#"{"size":"100B","name":"/h/.cache","children":[
            {"size":"40B","name":"/h/.cache/dv-1-shots","children":[]},
            {"size":"30B","name":"/h/.cache/other","children":[]},
            {"size":"10B","name":"/h/.cache/dv-10","children":[]}
        ]}"#;
        let got = split_cache_dust(Path::new("/h/.cache"), json, &agents);
        let owned = got
            .iter()
            .find(|e| e.path == "/h/.cache/dv-1-shots")
            .expect("attributed dir");
        assert_eq!(owned.bytes, 40);
        assert_eq!(owned.agent.as_deref(), Some("agent:h/s/dv-1"));
        let rest = got
            .iter()
            .find(|e| e.path == "/h/.cache")
            .expect("unowned remainder");
        assert_eq!(rest.bytes, 60, "the owned child leaves the total");
        assert_eq!(rest.agent, None);
        assert!(!got.iter().any(|e| e.path == "/h/.cache/dv-10"));
    }

    #[test]
    fn swap_and_other_complete_the_breakdown() {
        let e = |root: &str, path: &str, bytes| DiskEntry {
            root: root.into(),
            path: path.into(),
            bytes,
            agent: None,
        };
        let measured = vec![e("worktrees", "/w/a", 100), e("cache", "/c", 50)];
        assert_eq!(
            with_swap_and_other(measured.clone(), 30, 1000),
            vec![
                e("worktrees", "/w/a", 100),
                e("cache", "/c", 50),
                e("swap", "swap", 30),
                e("other", "other", 820),
            ]
        );
        // No swap is no line; what was measured past `used` (APFS clones) leaves no "other".
        assert_eq!(with_swap_and_other(measured.clone(), 0, 120), measured,);
    }

    /// #226: a `sweep.requested` for this host runs a sweep at once, past the interval, and the
    /// finished sweep answers it with its report and the free space per filesystem, once.
    #[tokio::test]
    async fn a_draining_host_claims_no_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        host.drain("test".into(), tokio::time::Instant::now());
        let mut sw = Sweeps::load(dir.path());
        let none = BTreeMap::new();
        let state = crate::state::State::default();
        host.sweep_once(&mut sw, &none, &[], &BTreeMap::new(), &state)
            .await;
        assert!(!sw.job.running() && !sw.clean_job.running());
        assert!(!dir.path().join("sweep-last.json").exists(), "no claim");
    }

    /// #619: each item the due sweep kept is one `sweep.kept` event, with the sweep's own
    /// bytes and a reason code, and no more than the cap.
    #[tokio::test]
    async fn a_finished_sweep_publishes_one_kept_event_per_kept_item() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        std::fs::write(
            dir.path().join("sweep-last.json"),
            json!({ "daily": Utc::now().timestamp() }).to_string(),
        )
        .unwrap();
        let mut sw = Sweeps::load(dir.path());
        sw.job.start(async {
            SweepDone {
                kept: vec![
                    ("/t/a".into(), 9, Keep::in_use_by(42, "")),
                    ("/t/b".into(), 7, Keep::quiet("agent:h/s/a is up in it")),
                ],
                ..SweepDone::default()
            }
        });
        for _ in 0..6000 {
            if sw.job.finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let state = crate::state::State::default();
        host.sweep_once(&mut sw, &BTreeMap::new(), &[], &BTreeMap::new(), &state)
            .await;
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        let kept: Vec<&str> = spool.lines().filter(|l| l.contains("sweep.kept")).collect();
        assert_eq!(kept.len(), 2, "{spool}");
        assert!(kept[0].contains("\"path\":\"/t/a\"") && kept[0].contains("\"bytes\":9"));
        assert!(
            kept[0].contains("\"reason\":\"in_use_by_pid\""),
            "{}",
            kept[0]
        );
        assert!(!kept[0].contains("regenerable"));
    }

    /// #2882: loose files come first in a sweep's report, and once took all the events it may write.
    #[tokio::test]
    async fn loose_files_push_no_unique_work_out_of_what_a_sweep_publishes() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        std::fs::write(
            dir.path().join("sweep-last.json"),
            json!({ "daily": Utc::now().timestamp() }).to_string(),
        )
        .unwrap();
        let mut sw = Sweeps::load(dir.path());
        sw.job.start(async {
            let most = crate::sweep::KEPT_EVENTS_MAX;
            let small = (0..most).map(|i| (format!("/tmp/f{i}"), 5, Keep::plain("old").loose()));
            // Not small, so each is a line of its own.
            let large = (0..most).map(|i| {
                let bytes = 20_000_000;
                (format!("/tmp/l{i}"), bytes, Keep::plain("old").loose())
            });
            let work = ("/t/unpushed".into(), 1, Keep::work("unpushed"));
            SweepDone {
                kept: small.chain(large).chain([work]).collect(),
                ..SweepDone::default()
            }
        });
        for _ in 0..6000 {
            if sw.job.finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let state = crate::state::State::default();
        host.sweep_once(&mut sw, &BTreeMap::new(), &[], &BTreeMap::new(), &state)
            .await;
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        let kept: Vec<&str> = spool.lines().filter(|l| l.contains("sweep.kept")).collect();
        assert_eq!(kept.len(), crate::sweep::KEPT_EVENTS_MAX);
        assert!(kept[0].contains("\"path\":\"/t/unpushed\""), "{}", kept[0]);
        assert!(!spool.contains("/tmp/f"), "no small one by its name");
    }

    #[tokio::test]
    async fn a_kept_item_is_written_once_a_day_per_path_and_reason() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        std::fs::write(
            dir.path().join("sweep-last.json"),
            json!({ "daily": Utc::now().timestamp() }).to_string(),
        )
        .unwrap();
        let mut sw = Sweeps::load(dir.path());
        let state = crate::state::State::default();
        for why in [
            Keep::in_use_by(42, ""),
            Keep::in_use_by(43, ""),
            Keep::quiet("agent:h/s/a is up in it"),
        ] {
            sw.job.start(async move {
                SweepDone {
                    kept: vec![("/t/a".into(), 7, why)],
                    ..SweepDone::default()
                }
            });
            for _ in 0..6000 {
                if sw.job.finished() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            host.sweep_once(&mut sw, &BTreeMap::new(), &[], &BTreeMap::new(), &state)
                .await;
        }
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        let kept: Vec<&str> = spool.lines().filter(|l| l.contains("sweep.kept")).collect();
        assert_eq!(
            kept.len(),
            2,
            "same path and code once, a new reason again: {spool}"
        );
        assert!(kept[0].contains("in_use_by_pid") && kept[1].contains("is_up_in_it"));
        let sw = Sweeps::load(dir.path());
        assert!(
            sw.told.contains("sweep.kept /t/a in_use_by_pid"),
            "remembered across a restart"
        );
    }

    #[tokio::test]
    async fn a_scratch_host_sweeps_nothing_and_answers_an_ask_with_why() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::spawn::tests::host_cfg(dir.path(), "/nonexistent".into(), false);
        cfg.scratch = Some("/tmp".into());
        let spool = dir.path().join("spool.jsonl");
        let client = crate::client::Client::new("http://127.0.0.1:1", "t".into(), spool);
        let replica = crate::store::Store::open(&cfg.replica).unwrap();
        let host = Arc::new(Host::new(cfg, client, replica));
        let mut sw = Sweeps::load(dir.path());
        let mut state = crate::state::State::default();
        state.disk_sweeps.insert(
            "ask-1".into(),
            crate::state::DiskSweep {
                by: "agent:h/s/a".into(),
                since: Utc::now(),
                host: Some("h".into()),
                results: BTreeMap::new(),
            },
        );
        for _ in 0..2 {
            host.sweep_once(&mut sw, &BTreeMap::new(), &[], &BTreeMap::new(), &state)
                .await;
            assert!(!sw.job.running(), "not even when asked");
        }
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        assert_eq!(spool.matches("scratch host: nothing swept").count(), 1);
    }

    #[tokio::test]
    async fn an_asked_sweep_runs_at_once_and_answers_the_ask_once() {
        let dir = tempfile::tempdir().unwrap();
        // A broken [sweep] skips the cache and scratch sweeps: no repos, nothing real is read.
        let cfg = dir.path().join("cfg");
        std::fs::create_dir(&cfg).unwrap();
        std::fs::write(cfg.join("fleet.toml"), "[sweep]\nevery = \"soon\"\n").unwrap();
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "idle", "claude", ("", false), Some(cfg)).await;
        std::fs::write(
            dir.path().join("sweep-last.json"),
            json!({ "daily": Utc::now().timestamp() }).to_string(),
        )
        .unwrap();
        let none = BTreeMap::new();
        let mut sw = Sweeps::load(dir.path());
        let mut state = crate::state::State::default();
        host.sweep_once(&mut sw, &none, &[], &BTreeMap::new(), &state)
            .await;
        assert!(!sw.job.running(), "nothing due, nobody asked");
        let ask = |h: &str| crate::state::DiskSweep {
            by: "agent:h/s/a".into(),
            since: Utc::now(),
            host: Some(h.into()),
            results: BTreeMap::new(),
        };
        state.disk_sweeps.insert("theirs".into(), ask("other"));
        host.sweep_once(&mut sw, &none, &[], &BTreeMap::new(), &state)
            .await;
        assert!(!sw.job.running(), "another host's ask");
        state.disk_sweeps.insert("ask-1".into(), ask("h"));
        host.sweep_once(&mut sw, &none, &[], &BTreeMap::new(), &state)
            .await;
        assert!(sw.job.running(), "asked: a sweep at once");
        for _ in 0..6000 {
            if sw.job.finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        host.sweep_once(&mut sw, &none, &[], &BTreeMap::new(), &state)
            .await;
        assert!(sw.sent.contains("ask-1"));
        assert!(
            !sw.job.running(),
            "answered here: not run again before the hub says so"
        );
        let spool = std::fs::read_to_string(dir.path().join("spool.jsonl")).unwrap();
        let answers: Vec<&str> = spool
            .lines()
            .filter(|l| l.contains("sweep.result"))
            .collect();
        assert_eq!(answers.len(), 1, "{spool}");
        let a = answers[0];
        assert!(
            a.contains("ask-1") && a.contains("disk sweep (asked)"),
            "{a}"
        );
        assert!(a.contains("free on "), "the free space per filesystem: {a}");
    }

    /// #226: an asked sweep takes a stale target cache though the disk has room; the regular
    /// sweep leaves it while free space is over `target_cache_free_gb`.
    #[tokio::test]
    async fn an_asked_sweep_takes_stale_target_caches_though_the_disk_has_room() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("cfg");
        std::fs::create_dir(&cfg).unwrap();
        std::fs::write(
            cfg.join("fleet.toml"),
            "[sweep]\ntarget_cache_free_gb = 0\n",
        )
        .unwrap();
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "idle", "claude", ("", false), Some(cfg)).await;
        let cache = crate::cache::root().unwrap();
        let stale = cache.join("x-9-target");
        std::fs::create_dir_all(stale.join("debug")).unwrap();
        std::fs::write(stale.join("debug/out"), "x").unwrap();
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(5 * 86_400);
        for p in [stale.join("debug/out"), stale.join("debug"), stale.clone()] {
            std::fs::File::open(&p)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }
        let none = BTreeMap::new();
        let mut state = crate::state::State::default();
        let run = |sw: &mut Sweeps, state: &crate::state::State| {
            let (host, none, state) = (host.clone(), none.clone(), state.clone());
            let mut sw2 = std::mem::replace(sw, Sweeps::load(dir.path()));
            async move {
                host.sweep_once(&mut sw2, &none, &[], &BTreeMap::new(), &state)
                    .await;
                for _ in 0..6000 {
                    if !sw2.job.running() || sw2.job.finished() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                host.sweep_once(&mut sw2, &none, &[], &BTreeMap::new(), &state)
                    .await;
                sw2
            }
        };
        // The first scan's regular sweep (nothing ran yet): room on disk, the cache stays.
        let mut sw = Sweeps::load(dir.path());
        sw = run(&mut sw, &state).await;
        assert!(
            stale.exists(),
            "the regular sweep keeps it while the disk has room"
        );
        state.disk_sweeps.insert(
            "ask-1".into(),
            crate::state::DiskSweep {
                by: "agent:h/s/a".into(),
                since: Utc::now(),
                host: Some("h".into()),
                results: BTreeMap::new(),
            },
        );
        sw = run(&mut sw, &state).await;
        assert!(sw.sent.contains("ask-1"));
        // The open-file probe can fail on a loaded machine (the system table outlasting its
        // bound); the sweep then keeps the cache, fail closed, and tells so (#1121). Only that
        // keep, in the sweep's own words, may leave it.
        if stale.exists() {
            let key = format!("kept {} unproven: open-file probe of ", stale.display());
            assert!(
                sw.told.iter().any(|k| k.starts_with(&key)),
                "asked: the stale cache goes, or the probe's failure keeps it: {:?}",
                sw.told
            );
        }
        let _ = std::fs::remove_dir_all(&cache);
    }

    /// #442, the attribution half: a linked worktree of a connected repo whose directory
    /// names the one up agent here — its gitdir made while the agent was up — joins
    /// `agent-trees.json` with the fleet marker on it, and so does a cwd-sighted tree under
    /// the same proof. One made before the agent came up keeps its record but no marker,
    /// and survives its retire; a lead is never a claimant at all.
    #[tokio::test]
    async fn a_scan_attributes_and_marks_an_agents_own_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (host, _fake, _) = host_on_fake(dir.path(), "working").await;
        let (repo, _unused) = repo_tree(&root, "base");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-C", repo.to_str().unwrap()])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        // `x-1-side` names the agent; `by-cwd` a process cwd attributes to it; `pre-up` was
        // made before the agent sighted to it came up; `lead-1-check` names a lead.
        let wt = root.join("x-1-side");
        let wt2 = root.join("by-cwd");
        let wt3 = root.join("pre-up");
        let wt4 = root.join("lead-1-check");
        git(&[
            "worktree",
            "add",
            "-q",
            wt.to_str().unwrap(),
            "-b",
            "x-1-side",
        ]);
        git(&[
            "worktree",
            "add",
            "-q",
            wt2.to_str().unwrap(),
            "-b",
            "other",
        ]);
        git(&[
            "worktree",
            "add",
            "-q",
            wt3.to_str().unwrap(),
            "-b",
            "pre-up",
        ]);
        git(&[
            "worktree",
            "add",
            "-q",
            wt4.to_str().unwrap(),
            "-b",
            "lead-1-check",
        ]);
        // `sweep-last.json` claims nothing is due, so this pass spawns no removal task.
        std::fs::write(
            dir.path().join("sweep-last.json"),
            json!({ "daily": Utc::now().timestamp() }).to_string(),
        )
        .unwrap();
        let mut state = crate::state::State::default();
        let mut up_an_hour = |id: &str, since: chrono::DateTime<Utc>| {
            state.agents.insert(
                id.into(),
                crate::state::Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: crate::event::AgentState::Working,
                    since,
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        };
        // Up since before the trees above were made: both of x-1's sit inside its stretch.
        up_an_hour("agent:h/s/x-1", Utc::now() - chrono::Duration::hours(1));
        // Up only now: `pre-up`, made before, is outside its stretch — a sighting alone
        // proves nothing.
        up_an_hour("agent:h/s/old", Utc::now());
        // A lead, up as long as x-1: naming it still claims nothing.
        up_an_hour("agent:h/s/lead-1", Utc::now() - chrono::Duration::hours(1));
        state.roles.insert(
            "agent:h/s/lead-1".into(),
            crate::state::Role {
                level: crate::event::Level::DomainLead,
                lead: None,
                domain: None,
                by: "agent:h/s/lead-1".into(),
                since: Utc::now() - chrono::Duration::hours(1),
            },
        );
        let mut sw = Sweeps::load(dir.path());
        let tops: BTreeMap<String, BTreeSet<String>> = [
            (
                "agent:h/s/x-1".to_string(),
                BTreeSet::from([wt2.to_string_lossy().into_owned()]),
            ),
            (
                "agent:h/s/old".to_string(),
                BTreeSet::from([wt3.to_string_lossy().into_owned()]),
            ),
        ]
        .into_iter()
        .collect();
        let repos = vec![repo.to_string_lossy().into_owned()];
        let named: BTreeMap<String, Option<String>> = [
            (
                wt.to_string_lossy().into_owned(),
                Some("x-1-side".to_string()),
            ),
            (
                wt4.to_string_lossy().into_owned(),
                Some("lead-1-check".to_string()),
            ),
        ]
        .into_iter()
        .collect();
        // #3060: no guess is written into a tree of a repository nobody connected.
        let list = crate::connected::tests::pretend(Ok(vec![]));
        host.sweep_once(&mut sw, &tops, &repos, &named, &state)
            .await;
        for t in [&wt, &wt2] {
            assert_eq!(scan::marked_agent(&t.to_string_lossy()), None, "{t:?}");
        }
        drop(list);
        host.sweep_once(&mut sw, &tops, &repos, &named, &state)
            .await;
        for (a, t) in [
            ("agent:h/s/x-1", &wt),
            ("agent:h/s/x-1", &wt2),
            ("agent:h/s/old", &wt3),
        ] {
            assert!(
                sw.attr[a].contains(&t.to_string_lossy().into_owned()),
                "{t:?} is recorded for {a}: {:?}",
                sw.attr
            );
        }
        for t in [&wt, &wt2] {
            assert_eq!(
                scan::marked_agent(&t.to_string_lossy()).as_deref(),
                Some("agent:h/s/x-1"),
                "{t:?} carries the fleet marker"
            );
        }
        assert!(
            scan::marked_agent(&wt3.to_string_lossy()).is_none(),
            "made before the agent was up: no marker"
        );
        assert!(
            scan::marked_agent(&wt4.to_string_lossy()).is_none()
                && !sw
                    .attr
                    .values()
                    .any(|s| s.contains(&wt4.to_string_lossy().into_owned())),
            "a lead claims and marks nothing: {:?}",
            sw.attr
        );
        let saved = crate::sweep::load(dir.path());
        assert!(saved["agent:h/s/x-1"].contains(&wt.to_string_lossy().into_owned()));
        assert!(
            !sw.dirty && !sw.job.running(),
            "attribution saved, nothing due"
        );
        // The unproven record also survives the agent's retire.
        let mut rep = crate::sweep::Report::default();
        host.reap_extras(&mut rep, &sw.attr, &BTreeSet::new(), "agent:h/s/old")
            .await;
        assert!(wt3.exists(), "unproven, so kept: {rep:?}");
        assert!(
            rep.kept
                .iter()
                .any(|(p, _, w)| p.contains("pre-up") && w.contains("not made while it was up")),
            "{rep:?}"
        );
    }

    #[test]
    fn the_tmp_pass_runs_under_the_floor_or_a_full_tmpfs_and_passes_over_what_is_held() {
        let repos = ["/tmp/repo".to_string()];
        let trees = HashSet::from(["/tmp/tree".to_string()]);
        let pass = |memory_full: bool, floor_short: &[String]| {
            tmp_pass(
                memory_full,
                floor_short,
                &repos,
                &trees,
                Some("/tmp/herdr"),
                Path::new("/tmp/data"),
                Some(Path::new("/tmp/config")),
                &Ok(["/tmp/kept/tree".to_string()].into()),
            )
        };
        let torn = Err(anyhow::anyhow!("torn"));
        let none = HashSet::new();
        let data = Path::new("/tmp/data");
        assert_eq!(
            tmp_pass(true, &[], &[], &none, None, data, None, &torn),
            None
        );
        let short = ["/: 1.0 GB free".to_string()];
        assert_eq!(pass(false, &[]), None);
        for protected in [pass(true, &[]), pass(false, &short)] {
            let protected = protected.unwrap();
            for p in ["repo", "tree", "herdr", "data", "config", "kept/tree"] {
                assert!(protected.contains(&Path::new("/tmp").join(p)), "{p}");
            }
            assert!(protected.contains(&crate::transcripts::scratch_root()));
            assert!(protected.contains(&std::env::temp_dir()));
        }
    }

    /// #3100: no card is raised for a tree the default branch has. One that its removal refuses
    /// each time is named with the reason in each report.
    #[tokio::test]
    async fn a_tree_the_default_branch_has_that_cannot_go_is_named_in_every_report() {
        use crate::sweep::deletions::tests::{ago, many, tree_at};
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let (_d, co, tree) = tree_at("t", ago(7200));
        many(&co, &tree, 3);
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        let script = co.join(crate::retire::REPO_RETIRE);
        crate::write_script(&script, "#!/bin/sh\nexit 0\n");
        let gitdir = crate::scan::worktree_gitdir(&tree.to_string_lossy()).unwrap();
        std::fs::write(gitdir.join("logs/HEAD"), "").unwrap();
        let then = std::time::SystemTime::now() - Duration::from_secs(10 * 86400);
        for file in [gitdir.join("commondir"), gitdir.join("HEAD"), tree.clone()] {
            let file = std::fs::File::open(file).unwrap();
            file.set_modified(then).unwrap();
        }
        let made = vec![(tree.clone(), co.display().to_string())];
        for pass in 0..2 {
            let mut rep = crate::sweep::Report::default();
            host.reap_idle_trees(&made, &HashSet::new(), &Default::default(), &mut rep)
                .await;
            let [(path, _, why)] = &rep.kept[..] else {
                panic!("{pass}: {rep:?}");
            };
            assert_eq!(path, &tree.display().to_string());
            assert!(why.contains("retire.sh"), "{pass}: {why}");
            assert!(why.class() != crate::sweep::Class::Quiet, "{pass}: {why}");
        }
        std::fs::remove_file(&script).unwrap();
        let mut rep = crate::sweep::Report::default();
        host.reap_idle_trees(&made, &HashSet::new(), &Default::default(), &mut rep)
            .await;
        assert!(!tree.exists(), "{rep:?}");
        assert!(rep.removed[0].contains("3 changed files"), "{rep:?}");
    }

    /// A sweep with nothing to do.
    fn a_job(dir: &Path) -> SweepJob {
        SweepJob {
            attr: Default::default(),
            told: HashSet::new(),
            gone: BTreeSet::new(),
            leads: BTreeMap::new(),
            live: BTreeSet::new(),
            live_names: BTreeSet::new(),
            repos: Vec::new(),
            scratch: dir.join("scratch"),
            why: None,
            target_cfg: Err("unused".into()),
            transcript_dirs: Vec::new(),
            claude_configs: Ok(Vec::new()),
            transcript_roots: Vec::new(),
            transcript_claimed: HashSet::new(),
            short: Vec::new(),
            floor_short: Vec::new(),
            memory_full: false,
            retired_tmp: Vec::new(),
            not_orphans: None,
            spawn_trees: HashSet::new(),
            asked: Vec::new(),
            roots: Vec::new(),
            free_before: Vec::new(),
        }
    }

    /// #3301: the pass over temporary trees on no branch leaves one a person keeps.
    #[tokio::test]
    async fn a_temporary_tree_a_person_kept_stays_and_goes_without_the_keep() {
        use crate::sweep::deletions::tests::{ago, git_at, tree_at};
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host_cfg(dir.path(), "idle", "claude", ("", false), None).await;
        let (_d, _, tree) = tree_at("t", ago(7200));
        git_at(&tree, ago(7200), &["checkout", "-q", "--detach"]);
        let gitdir = crate::scan::worktree_gitdir(&tree.to_string_lossy()).unwrap();
        let then = std::time::SystemTime::now() - Duration::from_secs(86400);
        let files = ["HEAD", "index", "logs/HEAD", "commondir", "gitdir"].map(|f| gitdir.join(f));
        for file in files.iter().chain([&tree.join(".git"), &tree]) {
            let file = std::fs::File::open(file).unwrap();
            file.set_modified(then).unwrap();
        }
        let ledger = host.cfg.data_dir.join("ownerless.json");
        std::fs::create_dir_all(&host.cfg.data_dir).unwrap();
        let sweep = async |text: String| {
            std::fs::write(&ledger, text).unwrap();
            let trees = [tree.clone()];
            host.sweep_unkept(&trees, &a_job(dir.path()), None).await
        };
        let real = scan::real(&tree.to_string_lossy());
        let with = |path: &str| crate::leftovers::tests::a_ledger_keeping(path);
        let rep = sweep(with(&real)).await;
        assert!(tree.exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, crate::sweep::Phrase::KeptByAnswer.text());
        let rep = sweep("{".into()).await;
        assert!(
            tree.exists() && rep.kept[0].2.contains("unreadable"),
            "{rep:?}"
        );
        let rep = sweep(with("/w/other")).await;
        assert!(!tree.exists(), "{rep:?}");
    }
}
