//! #2288: the scratch folders of agents that are not up, which no other pass takes. A folder goes
//! only when every condition holds; anything that cannot be read is "not known" and keeps it.
//! One that holds files of its own goes too, `OWN_KEPT` after its last write (#2443).
//! Every run writes the list of the folders with what keeps each, and changes nothing: they are
//! removed only where the machine's `[sweep] remove_leftover_scratch` says so.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

use super::Prober;
use super::scratchpad::{Found, walk};
use crate::event::{Body, Event, Known, Level};
use crate::state::State;

/// Nothing in the folder was written for this long.
const IDLE: Duration = Duration::from_secs(4 * 24 * 3600);

/// Nothing in a folder that holds files of its own was written for this long (#2443, the
/// operator's decision).
const OWN_KEPT: Duration = Duration::from_secs(30 * 24 * 3600);

/// The list, in the host's data dir: names and paths of this machine, for its owner only.
pub(crate) const LIST: &str = "leftover-scratch.tsv";

/// The list's word for a folder nothing keeps.
pub(crate) const WOULD_GO: &str = "would go";

/// Whether only a tool or a test makes a folder of this name: the one list of them. A name
/// that is not here keeps what holds it, so add one only when no person or agent would choose it.
fn a_tools_folder(name: &str) -> bool {
    const NAMES: [&str; 9] = [
        "node_modules",
        "site-packages",
        "__pycache__",
        ".venv",
        ".git",
        "node-compile-cache",
        "data-gym-cache",
        "remember-detect-tools-cache",
        "jest_rt",
    ];
    const PATTERNS: [&str; 6] = [
        "v8-compile-cache-*",
        "remember-config-cache-v*",
        "pytest-of-*",
        "sandbox-blocked-dir.*",
        "af-sweep-*",
        "agent-fleet-test-*",
    ];
    // `tsx-<uid>` and `yarn--<time>-<random>`.
    let numbered = ["tsx-", "yarn--"].iter().any(|p| {
        let rest = name.strip_prefix(p).unwrap_or_default();
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
    });
    numbered
        || a_tempfile_name(name)
        || NAMES.contains(&name)
        || PATTERNS.iter().any(|p| super::glob_match(p, name))
}

/// `tempfile`'s default: `.tmp` and six letters or digits.
fn a_tempfile_name(name: &str) -> bool {
    name.strip_prefix(".tmp")
        .is_some_and(|r| r.len() == 6 && r.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// How many files under `dir` are the agent's own, and their bytes: every one outside
/// `a_tools_folder`, and every one in a `scratchpad`, whatever holds it there. No file is opened
/// and no link followed. `None`: not all of it could be read.
fn own_files(dir: &Path, in_scratchpad: bool) -> Option<(u64, u64)> {
    let mut sum = (0, 0);
    for e in std::fs::read_dir(dir).ok()? {
        let e = e.ok()?;
        let meta = e.metadata().ok()?;
        if !meta.is_dir() {
            sum = (sum.0 + 1, sum.1 + meta.len());
            continue;
        }
        let name = e.file_name();
        let name = name.to_string_lossy();
        if in_scratchpad || !a_tools_folder(&name) {
            let below = own_files(&e.path(), in_scratchpad || name == "scratchpad")?;
            sum = (sum.0 + below.0, sum.1 + below.1);
        }
    }
    Some(sum)
}

/// The newest mtime or ctime of `dir` and of everything in it, links not followed: a file
/// copied or unpacked yesterday may carry an old mtime, and ctime cannot be set back. `None`:
/// not all of it could be read. `pad_kept` is set where a scratchpad in it is kept by name, by
/// the scratchpad pass's own rule.
fn newest_write(dir: &Path, pad_kept: &mut bool) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::symlink_metadata(dir).ok()?;
    let ctime = SystemTime::UNIX_EPOCH
        + Duration::new(
            u64::try_from(meta.ctime()).ok()?,
            u32::try_from(meta.ctime_nsec()).ok()?,
        );
    let mut newest = meta.modified().ok()?.max(ctime);
    if meta.is_dir() {
        *pad_kept |= dir.file_name().is_some_and(|n| n == "scratchpad") && super::kept_by_name(dir);
        for e in std::fs::read_dir(dir).ok()? {
            newest = newest.max(newest_write(&e.ok()?.path(), pad_kept)?);
        }
    }
    Some(newest)
}

fn day(t: SystemTime) -> String {
    DateTime::<Utc>::from(t).format("%Y-%m-%d").to_string()
}

/// The events `history` reads.
pub(crate) const TYPES: [&str; 6] = [
    "agent.up",
    "agent.down",
    "agent.role",
    "agent.renamed",
    "spawn.requested",
    "spawn.result",
];

/// What the log ever said of one agent id. The folded state forgets an agent; the log does not.
#[derive(Debug, Default)]
pub(crate) struct Named {
    /// How its last down said it went.
    went: Option<String>,
    level: Option<Level>,
    /// Every worktree a spawn under the id ever asked for or got.
    trees: BTreeSet<String>,
    /// The ids a rename ties to it.
    renamed: BTreeSet<String>,
    /// An event of it that this binary cannot read: what it said is not known.
    unread: bool,
}

pub(crate) fn history<'a>(events: impl IntoIterator<Item = &'a Event>) -> BTreeMap<String, Named> {
    let mut all: BTreeMap<String, Named> = BTreeMap::new();
    for e in events {
        let known = match &e.body {
            Body::Known(known) => known,
            Body::Unknown(v) => {
                if let Some(agent) = v.pointer("/data/agent").and_then(|a| a.as_str()) {
                    all.entry(agent.to_string()).or_default().unread = true;
                }
                continue;
            }
        };
        match known {
            Known::AgentUp(d) => {
                all.entry(d.agent.clone()).or_default();
            }
            Known::AgentDown(d) => {
                let why = d.reason.clone().unwrap_or_else(|| "no reason said".into());
                all.entry(d.agent.clone()).or_default().went = Some(why);
            }
            Known::AgentRole(d) => {
                if let Some(level) = d.level {
                    all.entry(d.agent.clone()).or_default().level = Some(level);
                }
            }
            Known::AgentRenamed(d) => {
                for old in d.from.iter().chain(&d.prev) {
                    let new = &d.agent;
                    all.entry(new.clone())
                        .or_default()
                        .renamed
                        .insert(old.clone());
                    all.entry(old.clone())
                        .or_default()
                        .renamed
                        .insert(new.clone());
                }
            }
            Known::SpawnRequested(d) => {
                let n = all.entry(d.agent.clone()).or_default();
                n.trees.extend(d.worktree.clone());
            }
            Known::SpawnResult(d) => {
                let n = all.entry(d.agent.clone()).or_default();
                n.trees.extend(d.worktree.clone());
            }
            _ => {}
        }
    }
    all
}

/// `id` and every id renames tie to it: a folder of an old name belongs to the living one.
fn kin<'a>(history: &'a BTreeMap<String, Named>, id: &'a str) -> BTreeSet<&'a str> {
    let mut all = BTreeSet::from([id]);
    let mut todo = vec![id];
    while let Some(next) = todo.pop() {
        for other in history.get(next).into_iter().flat_map(|n| &n.renamed) {
            if all.insert(other) {
                todo.push(other);
            }
        }
    }
    all
}

/// What a pass reads besides the state.
pub(crate) struct Ground<'a> {
    pub(crate) host: &'a str,
    pub(crate) session: &'a str,
    pub(crate) data_dir: &'a Path,
    pub(crate) history: &'a BTreeMap<String, Named>,
    pub(crate) probe: Prober,
    /// The connected checkouts, what a repository in a folder is proved against (#2567).
    pub(crate) checkouts: &'a [PathBuf],
    pub(crate) pr_head: super::PrHead,
    /// The wall clock, asked again for each folder judged.
    pub(crate) clock: fn() -> SystemTime,
    /// The last pass may be at most this old for a pass to remove: else the clock may have
    /// jumped, and everything only looks old.
    pub(crate) gap: Duration,
}

/// What the log and the state hold against removing `dir`, the folder of `id`; `None` for
/// nothing. Reads no file of the folder.
fn owned(g: &Ground<'_>, s: &State, dir: &Path, id: &str, now: DateTime<Utc>) -> Option<String> {
    if !g.history.contains_key(id) {
        return Some("the log does not know the name".into());
    }
    let ids = kin(g.history, id);
    let mut trees = BTreeSet::new();
    for &a in &ids {
        if g.history.get(a).is_some_and(|n| n.unread) {
            return Some("not known: an event of it cannot be read".into());
        }
        if s.agents.contains_key(a) {
            return Some("it is up".into());
        }
        if s.agents.lost_kept(a, now) {
            return Some("lost with its multiplexer, it may return".into());
        }
        let standing = |l: &Level| matches!(l, Level::DomainLead | Level::RootCoordinator);
        if s.roles.get(a).is_some_and(|r| standing(&r.level))
            || g.history
                .get(a)
                .and_then(|n| n.level.as_ref())
                .is_some_and(standing)
        {
            return Some("a standing agent".into());
        }
        if crate::starts::read(g.data_dir, a) != crate::starts::Read::Missing {
            return Some("a start record: it may be started again".into());
        }
        if crate::cache::in_use(s, a) {
            return Some("a spawn under the name is open".into());
        }
        if s.tasks.values().any(|t| t.left_open_by(a)) {
            return Some("it owns an open task".into());
        }
        trees.extend(g.history.get(a).into_iter().flat_map(|n| &n.trees));
    }
    if trees
        .iter()
        .any(|t| !matches!(Path::new(t).try_exists(), Ok(false)))
    {
        return Some("a worktree of the name is still there".into());
    }
    if crate::tmpdir::held_over(dir, trees.iter().map(|t| t.as_str())) {
        return Some("a retire holds it".into());
    }
    let path = dir.to_string_lossy();
    let named = s.asks.values().filter_map(|a| a.open()).any(|a| {
        // ponytail: the whole question as text, so no field that may hold a path is missed.
        serde_json::to_string(a).map_or(true, |text| text.contains(path.as_ref()))
    });
    named.then(|| "an open question names a path in it".into())
}

/// Why the repository or worktree at `repo`, inside `dir`, holds work or cannot be said not to.
async fn work(repo: &Path, dir: &Path) -> Option<&'static str> {
    // No optional locks: a status must not rewrite the index.
    let ask = async |args: &[&str]| {
        let mut all = vec!["--no-optional-locks"];
        all.extend(args);
        super::git(repo, &all).await.ok()
    };
    let Some(status) = ask(&["status", "--porcelain", "--untracked-files=normal"]).await else {
        return Some("a repository git cannot read");
    };
    if !status.trim().is_empty() {
        return Some("uncommitted changes");
    }
    // `--all` holds the stash too.
    let ahead = [
        "rev-list",
        "--count",
        "--all",
        "--reflog",
        "--not",
        "--remotes",
    ];
    match ask(&ahead).await {
        None => return Some("a repository git cannot read"),
        Some(n) if n.trim() != "0" => return Some("a stash or commits on no remote"),
        Some(_) => {}
    }
    let Some(trees) = ask(&["worktree", "list", "--porcelain"]).await else {
        return Some("a repository git cannot read");
    };
    // Its own main checkout, or a worktree of it, outside the folder would lose what it needs.
    let outside = trees
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .any(|w| !Path::new(w).starts_with(dir));
    outside.then_some("a worktree of it, or its repository, is outside the folder")
}

async fn unproven(g: &Ground<'_>, dir: &Path, repos: &[&PathBuf]) -> Option<String> {
    let temp = crate::tmpdir::repos::temp_roots(dir);
    let all: Vec<PathBuf> = repos.iter().map(|r| (*r).clone()).collect();
    let lent = match super::proof::lent_among(&all) {
        Ok(lent) => lent,
        Err(why) => return Some(format!("not known: {why}")),
    };
    let mut prover = super::proof::Prover::new(g.checkouts, g.pr_head);
    for repo in repos {
        if !crate::tmpdir::repos::could_be_work(repo, &temp)
            || super::proof::a_tests(repo, dir, g.checkouts)
        {
            continue;
        }
        let verdict = prover.judge(repo, &lent).await;
        if verdict.fails.is_some() {
            return Some(format!(
                "holds work: {}: {}",
                repo.display(),
                verdict.line()
            ));
        }
    }
    None
}

/// Whether one of our tests gives a repository at `repo` under `dir` this name.
pub(super) fn a_tests_name(repo: &Path, dir: &Path) -> bool {
    repo.strip_prefix(dir)
        .unwrap_or(repo)
        .components()
        .any(|c| {
            let c = c.as_os_str().to_string_lossy();
            c.starts_with("af-sweep-") || a_tempfile_name(&c)
        })
}

#[derive(Debug)]
pub(crate) struct Row {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) bytes: u64,
    /// `None`: not the whole folder could be read.
    pub(crate) last_write: Option<SystemTime>,
    pub(crate) went: String,
    /// `None`: nothing keeps it.
    pub(crate) kept: Option<String>,
    /// When the files of its own stop keeping it, if that is what keeps it.
    pub(crate) goes_on: Option<SystemTime>,
    /// `own_files`: how many and their bytes.
    pub(crate) own: Option<(u64, u64)>,
    pub(crate) repos: usize,
    /// Of `repos`, those with a name our tests give.
    pub(crate) test_repos: usize,
}

/// Every condition of `dir`, read now. Nothing in it is changed, not even rights.
pub(crate) async fn judge(g: &Ground<'_>, s: &State, dir: &Path, id: &str) -> Row {
    let now = Utc::now();
    // A big folder takes seconds: off the runtime the host's other loops run on.
    let at = dir.to_path_buf();
    let walked = tokio::task::spawn_blocking(move || {
        // SAFETY: no arguments, never fails.
        let mut found = Found::new(unsafe { libc::geteuid() });
        let read = walk(&at, &mut found);
        let own = own_files(&at, false);
        let mut pad_kept = false;
        let newest = newest_write(&at, &mut pad_kept);
        (found, read, own, newest, pad_kept)
    });
    let (found, read, own, newest, pad_kept) = walked.await.expect("walk panicked");
    let repos: Vec<&PathBuf> = found.clones.iter().chain(&found.trees).collect();
    let mut kept = owned(g, s, dir, id, now);
    let held = dir.join(super::scratchpad::KEEP).try_exists();
    if kept.is_none() && !matches!(held, Ok(false)) {
        kept = Some("a person keeps it: it holds a `keep`".into());
    }
    if kept.is_none() && pad_kept {
        kept = Some("a person keeps it: a scratchpad in it holds a `keep`".into());
    }
    let time = (g.clock)();
    if kept.is_none() {
        kept = match &read {
            Err((at, why)) => Some(format!("not known: {}: {why}", at.display())),
            Ok(()) if found.foreign => Some("not known: another's file or a socket".into()),
            Ok(()) => match newest.map(|t| time.duration_since(t)) {
                None => Some("not known: not all of it could be read".into()),
                Some(Err(_)) => Some("a write in it is in the future".into()),
                Some(Ok(age)) => (age < IDLE).then(|| "written in the last 4 days".into()),
            },
        };
    }
    if kept.is_none() {
        for repo in &repos {
            if let Some(why) = work(repo, dir).await {
                kept = Some(format!("holds work: {}: {why}", repo.display()));
                break;
            }
        }
    }
    // #2567: what `work` cannot see: ignored files, and settings, that exist nowhere else.
    if kept.is_none() {
        kept = unproven(g, dir, &repos).await;
    }
    let mut goes_on = None;
    if kept.is_none() {
        kept = match (own, newest) {
            (None, _) | (_, None) => Some("not known: not all of it could be read".into()),
            (Some((0, _)), _) => None,
            (Some((n, bytes)), Some(newest)) => {
                let on = newest + OWN_KEPT;
                (time < on).then(|| {
                    goes_on = Some(on);
                    format!(
                        "holds {n} file{} of its own ({:.1} MB), until {}",
                        if n == 1 { "" } else { "s" },
                        bytes as f64 / 1e6,
                        day(on)
                    )
                })
            }
        };
    }
    if kept.is_none() {
        kept = match (g.probe)(dir).await {
            Err(e) => Some(format!("not known: {e}")),
            Ok(p) if !p.holders.is_empty() => Some("a process is in it".into()),
            Ok(_) => None,
        };
    }
    Row {
        name: crate::agent_id::short(id).to_string(),
        path: dir.to_path_buf(),
        bytes: super::measured_sizes(dir).await.disk,
        last_write: read.is_ok().then_some(newest).flatten(),
        went: g
            .history
            .get(id)
            .and_then(|n| n.went.clone())
            .unwrap_or_else(|| "no down on record".into()),
        kept,
        goes_on,
        own,
        test_repos: repos.iter().filter(|r| a_tests_name(r, dir)).count(),
        repos: repos.len(),
    }
}

/// The folders under `base/<session>` of agents that are not up, each with its agent id.
fn candidates(base: &Path, g: &Ground<'_>, s: &State) -> Vec<(PathBuf, String)> {
    let mut all: Vec<_> = std::fs::read_dir(base.join(g.session))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id = format!("agent:{}/{}/{name}", g.host, g.session);
            (!s.agents.contains_key(&id)).then(|| (e.path(), id))
        })
        .collect();
    all.sort();
    all
}

fn line(r: &Row) -> String {
    let clean = |t: &str| t.replace(['\t', '\n', '\r'], " ");
    let written = r.last_write.map_or_else(
        || "unknown".into(),
        |t| {
            DateTime::<Utc>::from(t)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        },
    );
    [
        clean(&r.name),
        r.bytes.to_string(),
        written,
        clean(&r.went),
        clean(r.kept.as_deref().unwrap_or(WOULD_GO)),
        r.own.map_or_else(|| "unknown".into(), |o| o.0.to_string()),
        r.own.map_or_else(|| "unknown".into(), |o| o.1.to_string()),
        clean(&r.path.to_string_lossy()),
    ]
    .join("\t")
}

/// What keeps a folder, without what names a path or a number.
fn reason(kept: &str) -> &str {
    if kept.starts_with("not known") {
        "not known"
    } else if kept.starts_with("holds work") {
        "holds work"
    } else if kept.starts_with("holds ") {
        "files of its own"
    } else {
        kept
    }
}

/// The pass in one line, no folder named: what would go, and how many stay for each reason.
fn summary(rows: &[Row]) -> String {
    let go: Vec<&Row> = rows.iter().filter(|r| r.kept.is_none()).collect();
    let sum = |memory: bool| {
        let of = go
            .iter()
            .filter(|r| super::lies_in_memory(&r.path) == memory);
        of.map(|r| r.bytes).sum::<u64>() as f64 / 1e9
    };
    let mut line = format!(
        "leftover scratch: {} folders would go, {:.1} GB",
        go.len(),
        sum(false)
    );
    if sum(true) > 0.0 {
        line += &format!(" and {:.1} GB of memory", sum(true));
    }
    let writes = || go.iter().filter_map(|r| r.last_write);
    if let (Some(oldest), Some(newest)) = (writes().min(), writes().max()) {
        line += &format!(", last written {} to {}", day(oldest), day(newest));
    }
    if let Some(on) = rows.iter().filter_map(|r| r.goes_on).min() {
        line += &format!("; the next goes on {}", day(on));
    }
    let mut stay: BTreeMap<&str, usize> = BTreeMap::new();
    for why in rows.iter().filter_map(|r| r.kept.as_deref()) {
        *stay.entry(reason(why)).or_default() += 1;
    }
    let stay: Vec<String> = stay.iter().map(|(why, n)| format!("{n} {why}")).collect();
    if !stay.is_empty() {
        line += &format!("; stay: {}", stay.join(", "));
    }
    line
}

/// What the list's lines that are no folder begin with.
const PASSED: &str = "# pass at ";
const SUMMED: &str = "# leftover scratch: ";

/// The line of the last pass's sums, for `doctor`.
pub(crate) fn summed(data_dir: &Path) -> Option<String> {
    let list = std::fs::read_to_string(data_dir.join(LIST)).ok()?;
    let line = list.lines().find(|l| l.starts_with(SUMMED))?;
    Some(line["# ".len()..].to_string())
}

/// When the last pass wrote its list.
fn passed(data_dir: &Path) -> Option<SystemTime> {
    let list = std::fs::read_to_string(data_dir.join(LIST)).ok()?;
    let secs = list.lines().find_map(|l| l.strip_prefix(PASSED))?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs.parse().ok()?))
}

/// Writes `rows` to the list, readable by this user only, replacing the last one.
fn write(data_dir: &Path, rows: &[Row], at: SystemTime) -> std::io::Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(data_dir)?;
    writeln!(
        f,
        "name\tbytes\tlast write (UTC)\thow it went\twhat keeps it\t\
         files of its own\ttheir bytes\tpath"
    )?;
    for r in rows {
        writeln!(f, "{}", line(r))?;
    }
    let secs = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    writeln!(f, "{PASSED}{}", secs.as_secs())?;
    // No folder, no line: `doctor` would show it for ever.
    if !rows.is_empty() {
        writeln!(f, "# {}", summary(rows))?;
    }
    let with: Vec<_> = rows.iter().filter(|r| r.repos > 0).collect();
    writeln!(
        f,
        "# {} folders hold repositories: {} of {} repositories have a name our tests give",
        with.len(),
        with.iter().map(|r| r.test_repos).sum::<usize>(),
        with.iter().map(|r| r.repos).sum::<usize>(),
    )?;
    f.persist(data_dir.join(LIST))?;
    Ok(())
}

/// What the list says keeps each folder, by path: what `doctor` adds to its line.
pub(crate) fn listed(data_dir: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(data_dir.join(LIST))
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            let (kept, path) = (cols.get(4)?, cols.last()?);
            Some((path.to_string(), kept.to_string()))
        })
        .collect()
}

/// One pass: judges every folder, writes the list, and where `remove` says so takes those nothing
/// keeps, each judged again right before. `state` is asked again for that.
pub(crate) async fn sweep_leftover_scratch(
    base: &Path,
    g: &Ground<'_>,
    state: impl Fn() -> Option<State>,
    remove: bool,
    rep: &mut super::Report,
) -> std::io::Result<()> {
    let Some(s) = state() else { return Ok(()) };
    let mut rows = Vec::new();
    for (dir, id) in candidates(base, g, &s) {
        rows.push(judge(g, &s, &dir, &id).await);
    }
    let now = (g.clock)();
    let steady = passed(g.data_dir)
        .is_some_and(|last| now.duration_since(last).is_ok_and(|ago| ago <= g.gap));
    write(g.data_dir, &rows, now)?;
    eprintln!("agent-fleet host: {}", summary(&rows));
    if !remove {
        return Ok(());
    }
    if !steady {
        eprintln!(
            "agent-fleet host: leftover scratch: nothing removed by this pass: the last one is \
             not recent, so the clock may have jumped"
        );
        return Ok(());
    }
    for r in rows.iter().filter(|r| r.kept.is_none()) {
        let id = format!("agent:{}/{}/{}", g.host, g.session, r.name);
        let Some(s) = state() else { break };
        let again = judge(g, &s, &r.path, &id).await;
        if again.kept.is_some() {
            continue;
        }
        match crate::tmpdir::remove(&r.path) {
            Ok(()) => {
                if rep.took(&r.path, again.bytes) {
                    rep.cleared
                        .add(None, crate::cleared::TEMPORARY, again.bytes);
                }
                let at = r.path.display().to_string();
                eprintln!("agent-fleet host: removed {at} ({} bytes)", again.bytes);
                rep.removed.push(format!(
                    "{at} ({}, last written {})",
                    super::size_said(&at, again.bytes),
                    again.last_write.map_or_else(|| "unknown".into(), day)
                ));
            }
            Err(e) => rep.keep(
                r.path.display().to_string(),
                again.bytes,
                super::Keep::plain(format!("remove failed: {e}")),
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope};
    use crate::scan::Probe;
    use serde_json::{Value, json};

    /// An event of `kind` as the log holds it.
    fn event(kind: &str, task: Option<&str>, data: Value) -> Event {
        let actor = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let body: Known = serde_json::from_value(json!({ "type": kind, "data": data })).unwrap();
        let mut e = Envelope::new(actor, "p", body);
        e.task = task.map(str::to_string);
        e.into_event()
    }

    fn id(name: &str) -> String {
        format!("agent:h/s/{name}")
    }

    fn up(name: &str) -> Event {
        let data = json!({ "agent": id(name), "host": "h", "state": "idle" });
        event("agent.up", None, data)
    }

    fn down(name: &str, why: &str) -> Event {
        event(
            "agent.down",
            None,
            json!({ "agent": id(name), "reason": why }),
        )
    }

    fn spawn(name: &str, tree: Option<&Path>) -> Event {
        let data = json!({
            "name": name, "agent": id(name), "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t", "worktree": tree
        });
        event("spawn.requested", None, data)
    }

    /// Makes everything under `p` as old as the pass wants it.
    fn age(p: &Path) {
        let meta = std::fs::symlink_metadata(p).unwrap();
        if meta.is_dir() {
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                age(&e.path());
            }
        }
        let openable = meta.is_file() || (meta.is_dir() && std::fs::read_dir(p).is_ok());
        if openable {
            let old = SystemTime::now() - IDLE * 2;
            std::fs::File::open(p).unwrap().set_modified(old).unwrap();
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    }

    /// A clone whose one commit is on a remote branch when `pushed`.
    fn repo(at: &Path, pushed: bool) {
        std::fs::create_dir_all(at).unwrap();
        git(at, &["init", "-q", "-b", "main"]);
        git(at, &["commit", "-q", "--allow-empty", "-m", "c"]);
        if pushed {
            git(at, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        }
    }

    fn put(dir: &Path, file: &str) {
        let at = dir.join(file);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, "x").unwrap();
    }

    fn idle() -> Prober {
        |_| Box::pin(async { Ok(Probe::default()) })
    }

    fn busy() -> Prober {
        |_| {
            Box::pin(async {
                Ok(Probe {
                    holders: vec![1],
                    unseen: vec![],
                })
            })
        }
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        base: PathBuf,
        data: PathBuf,
        /// A worktree that is still there.
        standing_tree: PathBuf,
        events: Vec<Event>,
        clock: fn() -> SystemTime,
        gap: Duration,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let (base, data) = (root.join("tmp"), root.join("data"));
            let standing_tree = root.join("tree");
            for d in [&base.join("s"), &data, &standing_tree] {
                std::fs::create_dir_all(d).unwrap();
            }
            Fixture {
                _tmp: tmp,
                base,
                data,
                standing_tree,
                events: Vec::new(),
                // Past `IDLE` and under `OWN_KEPT`: ctime cannot be set back, so the pass
                // is told a later time.
                clock: || SystemTime::now() + IDLE * 2,
                gap: Duration::from_secs(3600),
            }
        }

        /// An agent that was up and closed, with a scratch folder holding one file.
        fn closed(&mut self, name: &str) -> PathBuf {
            let dir = self.folder(name);
            self.events.push(up(name));
            self.events.push(down(name, "pane closed"));
            dir
        }

        fn folder(&self, name: &str) -> PathBuf {
            let dir = self.base.join("s").join(name);
            put(&dir, "node-compile-cache/blob");
            dir
        }

        async fn run(&self, probe: Prober, remove: bool) -> BTreeMap<String, String> {
            let history = history(&self.events);
            let ground = Ground {
                host: "h",
                session: "s",
                data_dir: &self.data,
                history: &history,
                probe,
                checkouts: &[],
                pr_head: crate::sweep::real_pr_head,
                clock: self.clock,
                gap: self.gap,
            };
            let state = || Some(State::fold(&self.events));
            let mut rep = super::super::Report::default();
            sweep_leftover_scratch(&self.base, &ground, state, remove, &mut rep)
                .await
                .unwrap();
            listed(&self.data)
                .into_iter()
                .map(|(path, kept)| {
                    let name = path.rsplit('/').next().unwrap().to_string();
                    (name, kept)
                })
                .collect()
        }
    }

    /// Makes `file`, its mtime `after` from the real now: under a test's later clock, that
    /// long less than the clock's distance ago.
    fn written(file: &Path, after: Duration) {
        std::fs::write(file, "x").unwrap();
        let at = SystemTime::now() + after;
        let open = std::fs::File::options().write(true).open(file).unwrap();
        open.set_modified(at).unwrap();
    }

    const DAY: Duration = Duration::from_secs(24 * 3600);

    #[tokio::test]
    async fn every_condition_keeps_its_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let mut f = Fixture::new();
        f.closed("free");
        f.folder("unknown");
        f.folder("live");
        f.events.push(up("live"));
        f.folder("lost");
        f.events
            .extend([up("lost"), down("lost", "gone from herdr")]);
        f.closed("lead");
        let role = json!({ "agent": id("lead"), "level": "domain-lead" });
        f.events.push(event("agent.role", None, role));
        f.closed("record");
        std::fs::create_dir_all(f.data.join("starts/s")).unwrap();
        std::fs::write(f.data.join("starts/s/record.json"), "{}").unwrap();
        f.closed("spawning");
        f.events.push(spawn("spawning", None));
        f.closed("tree");
        let tree = f.standing_tree.clone();
        let asked_for = spawn("tree", Some(&tree));
        let answer = json!({ "agent": id("tree"), "ok": true, "worktree": tree });
        let mut answer = event("spawn.result", None, answer);
        answer.re = Some(asked_for.id.clone());
        f.events.extend([asked_for, answer]);
        let held = f.closed("held");
        std::fs::write(held.join(".retire-hold"), tree.to_str().unwrap()).unwrap();
        let asked = f.closed("asked");
        let question = json!({ "question": format!("see {}/file", asked.display()) });
        f.events.push(event("ask.raised", None, question));
        f.closed("tasked");
        f.events
            .push(event("task.created", Some("t1"), json!({ "title": "t" })));
        let assigned = json!({ "agent": id("tasked") });
        f.events.push(event("task.assigned", Some("t1"), assigned));
        f.closed("old-name");
        f.folder("renamed");
        f.events.push(up("renamed"));
        let renamed =
            json!({ "agent": id("renamed"), "pane": "w:1", "from": id("old-name"), "rule": "r" });
        f.events.push(event("agent.renamed", None, renamed));
        let dirty = f.closed("dirty");
        repo(&dirty.join("af-sweep-x"), true);
        std::fs::write(dirty.join("af-sweep-x/new"), "x").unwrap();
        let ahead = f.closed("ahead");
        repo(&ahead.join("clone"), false);
        let pushed = f.closed("pushed");
        repo(&pushed.join("clone"), true);
        let locked = f.closed("locked").join("shut");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o0)).unwrap();
        f.closed("newer");
        let odd = json!({ "type": "agent.down", "data": { "agent": id("newer"), "later": 1 } });
        let mut down = up("newer");
        down.body = Body::Unknown(odd);
        f.events.push(down);
        let pad = "claude-1001/s/x/scratchpad";
        put(&f.closed("photo"), &format!("{pad}/photo.jpg"));
        put(&f.closed("cloned"), &format!("{pad}/node_modules/dep"));
        put(&f.closed("note"), "notes");
        age(&f.base);
        let fresh = f.closed("fresh");
        written(&fresh.join("now"), IDLE * 2 - Duration::from_secs(3600));

        let kept = f.run(idle(), false).await;
        let mode = std::fs::metadata(&locked).unwrap().permissions().mode() & 0o777;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();

        let want = [
            ("free", "would go"),
            ("photo", "holds 1 file of its own"),
            ("cloned", "holds 1 file of its own"),
            ("note", "holds 1 file of its own"),
            ("newer", "cannot be read"),
            ("unknown", "does not know"),
            ("lost", "lost with"),
            ("lead", "standing"),
            ("record", "start record"),
            ("spawning", "spawn under the name"),
            ("tree", "worktree of the name"),
            ("held", "retire holds"),
            ("asked", "open question"),
            ("tasked", "open task"),
            ("old-name", "it is up"),
            ("dirty", "uncommitted"),
            ("ahead", "commits on no remote"),
            ("pushed", "would go"),
            ("locked", "not known"),
            ("fresh", "last 4 days"),
        ];
        for (name, why) in want {
            let said = kept.get(name).map(String::as_str).unwrap_or("not listed");
            assert!(said.contains(why), "{name}: {said}");
        }
        assert!(!kept.contains_key("live") && !kept.contains_key("renamed"));
        let list = std::fs::read_to_string(f.data.join(LIST)).unwrap();
        let free = list.lines().find(|l| l.starts_with("free\t")).unwrap();
        // Only a tool's files.
        assert!(free.contains("\twould go\t0\t0\t"), "{free}");
        // Listing changes nothing, not even rights.
        assert_eq!(mode, 0);
        assert!(f.base.join("s/free/node-compile-cache/blob").exists());
        let list = std::fs::read_to_string(f.data.join(LIST)).unwrap();
        assert!(
            list.ends_with(
                "# 3 folders hold repositories: 1 of 3 repositories have a name our tests give\n"
            ),
            "{list}"
        );
        let mode = std::fs::metadata(f.data.join(LIST)).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
    }

    #[test]
    fn a_name_a_person_could_choose_is_no_tools() {
        let tools = ["node_modules", ".tmpAb12Cd", "tsx-1001", "yarn--1766-0.5"];
        for name in tools {
            assert!(a_tools_folder(name), "{name}");
        }
        let anyones = ["cache", "uv-x", "tsx-refactor", ".tmpnotes", "scratchpad"];
        for name in anyones {
            assert!(!a_tools_folder(name), "{name}");
        }
    }

    #[tokio::test]
    async fn only_the_setting_removes_and_only_what_nothing_keeps() {
        let mut f = Fixture::new();
        let free = f.closed("free");
        let unknown = f.folder("unknown");
        age(&f.base);
        f.run(busy(), true).await;
        assert!(free.exists(), "a process is in it");
        f.run(idle(), false).await;
        assert!(free.exists(), "listing only");
        f.run(idle(), true).await;
        assert!(!free.exists() && unknown.exists());
    }

    fn at_29_days() -> SystemTime {
        SystemTime::now() + DAY * 29
    }

    fn at_31_days() -> SystemTime {
        SystemTime::now() + DAY * 31
    }

    #[tokio::test]
    async fn own_files_keep_a_folder_for_30_days_after_the_last_write_anywhere() {
        let mut f = Fixture::new();
        let note = f.closed("note");
        put(&note, "notes");
        // An old mtime with a ctime of now, as of a file unpacked today.
        age(&f.base);
        let deep = f.closed("deep");
        std::fs::create_dir_all(deep.join("a/b")).unwrap();
        written(&deep.join("a/b/late"), DAY * 30);
        let ahead = f.closed("ahead");
        written(&ahead.join("later"), DAY * 40);
        f.clock = at_29_days;
        let kept = f.run(idle(), true).await;
        assert!(kept["note"].contains("until "), "{kept:?}");
        f.clock = at_31_days;
        let kept = f.run(idle(), false).await;
        assert_eq!(kept["note"], WOULD_GO);
        assert!(kept["deep"].contains("last 4 days"), "{kept:?}");
        assert!(kept["ahead"].contains("in the future"), "{kept:?}");
        assert!(note.exists(), "the switch is off");
        let sums = summed(&f.data).unwrap();
        assert!(sums.contains("1 folders would go"), "{sums}");
        assert!(sums.contains("1 a write in it is in the future"), "{sums}");
        assert!(!sums.contains("note"), "{sums}");
        f.run(idle(), true).await;
        assert!(!note.exists() && deep.exists() && ahead.exists());
    }

    #[tokio::test]
    async fn what_is_never_taken_stays_at_31_days() {
        let mut f = Fixture::new();
        f.clock = at_31_days;
        let held = f.closed("kept");
        std::fs::write(held.join("keep"), "").unwrap();
        let pad = "claude-1001/s/x/scratchpad";
        put(&f.closed("pad-kept"), &format!("{pad}/keep"));
        // No keep by the scratchpad pass's rule either: these go.
        put(&f.closed("deeper"), &format!("{pad}/sub/keep"));
        put(&f.closed("longer"), &format!("{pad}/keep.txt"));
        put(&f.closed("inner"), "sub/keep");
        f.folder("live");
        f.events.push(up("live"));
        f.folder("lost");
        f.events
            .extend([up("lost"), down("lost", "gone from herdr")]);
        f.closed("lead");
        let role = json!({ "agent": id("lead"), "level": "domain-lead" });
        f.events.push(event("agent.role", None, role));
        f.closed("record");
        std::fs::create_dir_all(f.data.join("starts/s")).unwrap();
        std::fs::write(f.data.join("starts/s/record.json"), "{}").unwrap();
        f.closed("spawning");
        f.events.push(spawn("spawning", None));
        f.closed("tree");
        let tree = f.standing_tree.clone();
        f.events.push(spawn("tree", Some(&tree)));
        f.closed("tasked");
        f.events
            .push(event("task.created", Some("t1"), json!({ "title": "t" })));
        let assigned = json!({ "agent": id("tasked") });
        f.events.push(event("task.assigned", Some("t1"), assigned));
        repo(&f.closed("ahead").join("clone"), false);
        let socket = f.closed("socket").join("s");
        let _listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        put(&f.closed("note"), "notes");
        let kept = f.run(idle(), false).await;
        let names = [
            "kept", "pad-kept", "lost", "lead", "record", "spawning", "tree", "tasked", "ahead",
            "socket",
        ];
        for name in names {
            assert_ne!(kept[name], WOULD_GO, "{name}");
        }
        assert!(kept["kept"].contains("it holds a `keep`"), "{kept:?}");
        assert!(kept["pad-kept"].contains("a scratchpad in it"), "{kept:?}");
        f.run(idle(), true).await;
        for name in names.into_iter().chain(["live"]) {
            assert!(f.base.join("s").join(name).exists(), "{name}");
        }
        for name in ["note", "deeper", "longer", "inner"] {
            assert!(!f.base.join("s").join(name).exists(), "{name}");
        }
    }

    #[tokio::test]
    async fn a_pass_that_found_no_folder_has_no_sums_for_doctor() {
        let mut f = Fixture::new();
        f.run(idle(), false).await;
        assert!(f.data.join(LIST).exists());
        assert_eq!(summed(&f.data), None);
        f.closed("free");
        f.run(idle(), false).await;
        assert!(summed(&f.data).is_some());
    }

    #[tokio::test]
    async fn a_pass_after_a_gap_removes_nothing() {
        let mut f = Fixture::new();
        let free = f.closed("free");
        f.run(idle(), true).await;
        assert!(free.exists(), "no pass before it");
        f.clock = at_31_days;
        f.run(idle(), true).await;
        assert!(free.exists(), "the clock jumped");
        f.run(idle(), true).await;
        assert!(!free.exists());
    }

    /// #2567: a folder is a test's by its name only as `tempfile` makes it.
    #[test]
    fn a_folder_that_only_begins_like_a_temp_one_is_no_tests() {
        let root = Path::new("/s");
        assert!(a_tests_name(&root.join(".tmpAb12Cd/co"), root));
        for not in [".tmpnotes/co", ".tmp/co", ".tmpAbc/co"] {
            assert!(!a_tests_name(&root.join(not), root), "{not}");
        }
    }
}
