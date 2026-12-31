//! A merge gate run as a process of its own (#1412): `agent-fleet job-run <dir>` runs it and
//! writes its result there, and the host follows the directory, so a restarted host adopts a
//! running gate instead of losing it.

use crate::lock::Held;
use crate::merge::GateStep;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::process::{Child, Command};

/// Longest a host follows one job: the job's own wait for the gate lock, then its gate.
const FOLLOW_MAX: Duration = Duration::from_secs(125 * 60);
/// A directory of a job that no longer runs is removed after this.
const KEPT: Duration = Duration::from_secs(24 * 3600);
/// How long a started job may take to say which process it is, before the next look starts it
/// anew. It decides only how long a caller waits, never whether two gates run (`sign_on`): on a
/// slow machine it costs a start and no safety.
const START_MAX: Duration = Duration::from_secs(30);
/// Longest anyone waits for [`LOCK`]. Its holder does only local file work and one start, so one
/// that keeps it longer is a stopped process.
const LOCK_MAX: Duration = Duration::from_secs(10);

/// Beside the jobs' directories, one for all: held over each look at a directory and what is
/// then done to it, and never over an await. The kernel frees it with its holder.
const LOCK: &str = "jobs.lock";

const SPEC: &str = "spec.json";
const OWNER: &str = "owner.json";
const RESULT: &str = "result.json";
/// How far the gate got (`merge::GateStep`), for the host that follows it.
const STEP: &str = "step.json";
const LOG: &str = "log";
/// How much of a gate's log its merge repeats: less than the answer keeps (`cmdline::tail`), so
/// what the host said before the gate is not cut off by it.
const SAID: usize = 3072;

/// What a job runs, written by the host before it starts it; only `joined` changes after that.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Spec {
    /// The `merge.requested` it was started for.
    pub request: String,
    pub checkout: PathBuf,
    pub repo: String,
    pub pr: u64,
    pub base: String,
    pub gate: String,
    pub head: String,
    #[serde(default)]
    pub allow_pin_rewind: Option<String>,
    /// When the merge was asked for, its place in the line for the gate (`merge::Place`); none
    /// from an older binary, and an older one ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<DateTime<Utc>>,
    /// Whether the job lives on when the host's service stops.
    #[serde(default)]
    pub survives: bool,
    /// The requests that asked for the same gate while it ran: its result answers them too
    /// (#3019). None from an older binary, and an older one ignores it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<Joined>,
    /// When it was started; `run` sets it. None from an older binary, and an older one ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub begun: Option<DateTime<Utc>>,
}

/// A request that a running job answers beside the one it was started for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Joined {
    request: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asked: Option<DateTime<Utc>>,
}

impl Spec {
    /// Whether the job answers `request`.
    fn serves(&self, request: &str) -> bool {
        self.request == request || self.joined.iter().any(|j| j.request == request)
    }

    /// Whether a job of `other` runs what this one would. Repository, PR, head and base are in
    /// the name of its directory.
    fn runs_as(&self, other: &Self) -> bool {
        self.gate == other.gate && self.allow_pin_rewind == other.allow_pin_rewind
    }
}

/// The job's process, written by the job itself. A pid alone proves nothing: a reused one
/// started later.
#[derive(Debug, Serialize, Deserialize)]
struct Owner {
    pid: u32,
    started: DateTime<Utc>,
    /// The start that a stepped clock leaves alone (`scan::boot_identity`); none off Linux, and
    /// none from an older binary. An older one ignores it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    boot: Option<String>,
}

impl Owner {
    fn of(pid: u32) -> Result<Self> {
        let started = crate::scan::started_of(pid).context("this process's start time")?;
        let boot = crate::scan::boot_identity(pid);
        Ok(Self { pid, started, boot })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Done {
    #[serde(default)]
    error: Option<String>,
    /// The `merge::UpdateFirst` lock: no gate ran, a due self-update goes first (#1468).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    update_first: Option<PathBuf>,
    /// The base commit a green gate ran against (#2852); none from an older binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
}

impl Done {
    /// `ran`: the base commit of a green gate.
    fn of(ran: Result<String>) -> Self {
        match ran {
            Ok(base) => Self {
                base: Some(base),
                ..Self::default()
            },
            Err(e) => Self {
                update_first: e
                    .downcast_ref::<crate::merge::UpdateFirst>()
                    .map(|u| u.0.clone()),
                error: Some(format!("{e:#}")),
                base: None,
            },
        }
    }
}

/// Where a job's directory stands.
#[derive(Debug)]
enum Seen {
    /// No job was started here.
    Absent,
    /// Started less than [`START_MAX`] ago, and its process has not said who it is.
    Starting,
    /// So for longer: the start failed, or the host died over it.
    Unstarted,
    Running,
    Done(Done),
    /// Its process is gone and left no result.
    Lost,
}

/// What a caller does about a directory.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Next {
    /// Waits for the result, or takes the one that is there.
    Follow,
    /// So, once its request is noted on the job.
    Join,
    Start,
    /// A job runs that does not answer this caller, and there is one at a time.
    Refuse,
}

impl Seen {
    /// The one table. `mine`: the job answers this request; `same`: it runs what this caller
    /// wants run.
    fn next(&self, mine: bool, same: bool) -> Next {
        match self {
            Self::Starting | Self::Running if mine => Next::Follow,
            // It judges the same head: it answers this one too, and the one it was started for
            // still finds it.
            Self::Starting | Self::Running if same => Next::Join,
            Self::Starting | Self::Running => Next::Refuse,
            // Red stays the answer; green counts only for what ran.
            Self::Done(done) if mine && (same || done.error.is_some()) => Next::Follow,
            Self::Lost if mine => Next::Follow,
            Self::Absent | Self::Unstarted | Self::Done(_) | Self::Lost => Next::Start,
        }
    }
}

/// The lock on the jobs of `data_dir`; `None` when another holds it for [`LOCK_MAX`].
async fn lock_or_none(data_dir: &Path) -> Result<Option<Held>> {
    std::fs::create_dir_all(data_dir)?;
    crate::lock::lock_within(&data_dir.join(LOCK), LOCK_MAX, Duration::from_millis(20)).await
}

/// So, for a caller that does not go on without it.
async fn lock(data_dir: &Path) -> Result<Held> {
    let held = lock_or_none(data_dir).await?;
    held.with_context(|| is_held(data_dir))
}

fn is_held(data_dir: &Path) -> String {
    format!(
        "{} is held by another process for more than {} s: ask again",
        data_dir.join(LOCK).display(),
        LOCK_MAX.as_secs()
    )
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(value)?)
        .and_then(|()| std::fs::rename(&tmp, path))
        .with_context(|| format!("write {}", path.display()))
}

fn alive(o: &Owner) -> bool {
    !crate::scan::gone(o.pid, Some(o.started.timestamp()), o.boot.as_deref())
}

fn look(dir: &Path) -> Seen {
    let result = || read::<Done>(&dir.join(RESULT));
    if let Some(done) = result() {
        return Seen::Done(done);
    }
    match read::<Owner>(&dir.join(OWNER)) {
        None => started(dir),
        Some(o) if alive(&o) => Seen::Running,
        // It may have written its result and ended since the first read.
        Some(_) => result().map_or(Seen::Lost, Seen::Done),
    }
}

/// Where a directory with no owner and no result stands.
fn started(dir: &Path) -> Seen {
    let at = dir.join(SPEC);
    let Some(spec) = read::<Spec>(&at) else {
        return Seen::Absent;
    };
    let written = || Some(std::fs::metadata(&at).ok()?.modified().ok()?.into());
    // A start ahead of the clock, which was put back, has no age: it would hold for good.
    let age = spec
        .begun
        .or_else(written)
        .and_then(|t: DateTime<Utc>| (Utc::now() - t).to_std().ok());
    match age {
        Some(age) if age <= START_MAX => Seen::Starting,
        _ => Seen::Unstarted,
    }
}

/// The directory of the gate of this PR at this head against this base: one job at a time.
pub(crate) fn dir(data_dir: &Path, s: &Spec) -> PathBuf {
    let flat = |v: &str| v.replace(['/', '\\'], "_");
    data_dir.join("jobs").join(format!(
        "{}-{}-{}-{}",
        flat(&s.repo),
        s.pr,
        s.head,
        flat(&s.base)
    ))
}

/// The base of the green result kept for this request, which `run` would take again;
/// `Some(None)` where it names none. None: `run` takes no kept green result.
pub(crate) fn kept_green(data_dir: &Path, spec: &Spec) -> Option<Option<String>> {
    let dir = dir(data_dir, spec);
    let ran = read::<Spec>(&dir.join(SPEC))?;
    if !ran.serves(&spec.request) || !ran.runs_as(spec) {
        return None;
    }
    match look(&dir) {
        Seen::Done(done) if done.error.is_none() => Some(done.base),
        _ => None,
    }
}

/// Removes a job's directory that is not to count any more. Err when it is still there: what it
/// says would be read again.
fn clear(_: &Held, dir: &Path) -> Result<()> {
    // lint-allow(proof): a gate's own directory, judged by the caller under the lock.
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("remove the old merge gate job in {}", dir.display()))
        }
        _ => Ok(()),
    }
}

/// Drop the result [`kept_green`] found, `ran_on` its base, so that `run` starts the gate again.
/// One that another caller's gate wrote since stays.
pub(crate) async fn forget(data_dir: &Path, spec: &Spec, ran_on: Option<&str>) -> Result<()> {
    let held = lock(data_dir).await?;
    if kept_green(data_dir, spec).is_some_and(|base| base.as_deref() == ran_on) {
        clear(&held, &dir(data_dir, spec))?;
    }
    Ok(())
}

fn dirs(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(all) = std::fs::read_dir(data_dir.join("jobs")) else {
        return Vec::new();
    };
    all.flatten().map(|e| e.path()).collect()
}

/// Whether a job was started for `request`: its answer is in a job's directory, or on its way.
pub(crate) fn has(data_dir: &Path, request: &str) -> bool {
    dirs(data_dir)
        .iter()
        .any(|d| read::<Spec>(&d.join(SPEC)).is_some_and(|s| s.serves(request)))
}

/// When the merge of `request` was asked for, as its job's directory says.
pub(crate) fn asked(data_dir: &Path, request: &str) -> Option<DateTime<Utc>> {
    let spec = dirs(data_dir)
        .iter()
        .filter_map(|d| read::<Spec>(&d.join(SPEC)))
        .find(|s| s.serves(request))?;
    if spec.request == request {
        return spec.asked;
    }
    spec.joined.iter().find(|j| j.request == request)?.asked
}

/// The checkouts whose gate is a running job that a restart of the host does not stop.
pub(crate) fn surviving(data_dir: &Path) -> BTreeSet<PathBuf> {
    dirs(data_dir)
        .iter()
        .filter(|d| matches!(look(d), Seen::Running))
        .filter_map(|d| read::<Spec>(&d.join(SPEC)))
        .filter(|s| s.survives)
        .map(|s| s.checkout)
        .collect()
}

fn prune(_: &Held, data_dir: &Path) {
    for d in dirs(data_dir) {
        let old = std::fs::metadata(&d)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| SystemTime::now().duration_since(m).ok())
            .is_some_and(|age| age > KEPT);
        if old && !matches!(look(&d), Seen::Running) {
            // lint-allow(proof): a job's own directory, not running and a day old.
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

fn tail(dir: &Path) -> String {
    let log = std::fs::read(dir.join(LOG)).unwrap_or_default();
    crate::cmdline::tail(String::from_utf8_lossy(&log).trim())
}

/// A job this caller started, and the `begun` it wrote.
struct Mine {
    child: Child,
    begun: Option<DateTime<Utc>>,
}

impl Mine {
    /// Its process ended without saying who it is, and nobody started the job anew since.
    fn failed(&mut self, dir: &Path) -> bool {
        // Asked each time: it reaps a child of this host, which would else stay a zombie and
        // look alive.
        let exited = !matches!(self.child.try_wait(), Ok(None));
        exited
            && matches!(look(dir), Seen::Starting | Seen::Unstarted)
            && read::<Spec>(&dir.join(SPEC)).is_some_and(|s| s.begun == self.begun)
    }
}

/// Does what the table says of the directory as it stands now: `Some` is a job started here.
fn claim(
    held: &Held,
    dir: &Path,
    spec: &Spec,
    start: &(dyn Fn(&Path) -> Result<Child> + Sync),
) -> Result<Option<Mine>> {
    let there = read::<Spec>(&dir.join(SPEC));
    let mine = there.as_ref().is_some_and(|s| s.serves(&spec.request));
    let same = there.as_ref().is_some_and(|s| s.runs_as(spec));
    let seen = look(dir);
    match (seen.next(mine, same), there) {
        (Next::Follow, _) => Ok(None),
        (Next::Join, Some(mut there)) => {
            there.joined.push(Joined {
                request: spec.request.clone(),
                asked: spec.asked,
            });
            write(&dir.join(SPEC), &there)?;
            Ok(None)
        }
        (Next::Refuse, _) => bail!(
            "#{}: a merge gate of this head runs that was asked for with another gate or another --allow-pin-rewind: ask again once it ended",
            spec.pr
        ),
        (Next::Join | Next::Start, there) => {
            clear(held, dir)?;
            // Who waits for a start that never came waits for this one. So does who has not
            // looked yet at the green result that goes: this one answers it, also after a
            // restart of its host. Nobody looks up a request that has its answer.
            let waits = match &seen {
                Seen::Unstarted => true,
                Seen::Done(done) => done.error.is_none(),
                _ => false,
            };
            let mut joined = Vec::new();
            if let (true, true, Some(there)) = (waits, same, there) {
                let (request, asked) = (there.request, there.asked);
                joined.push(Joined { request, asked });
                joined.extend(there.joined);
                joined.retain(|j| j.request != spec.request);
            }
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
            let begun = Some(Utc::now());
            let spec = Spec {
                begun,
                joined,
                ..spec.clone()
            };
            write(&dir.join(SPEC), &spec)?;
            match start(dir) {
                Ok(child) => Ok(Some(Mine { child, begun })),
                Err(e) => {
                    // lint-allow(proof): made a moment ago under this lock, and nothing started.
                    let _ = std::fs::remove_dir_all(dir);
                    Err(e)
                }
            }
        }
    }
}

/// Find the job of `spec`, or start it, and wait for its result: Err is the gate's own
/// refusal, or why there is no result. A job lost under the same request is never run again.
pub(crate) async fn run(
    data_dir: &Path,
    spec: &Spec,
    start: &(dyn Fn(&Path) -> Result<Child> + Sync),
    say: &(dyn Fn(String) + Sync),
    on: &(dyn Fn(GateStep) + Sync),
    poll: Duration,
) -> Result<()> {
    let dir = dir(data_dir, spec);
    let deadline = tokio::time::Instant::now() + FOLLOW_MAX;
    let mut child: Option<Mine> = None;
    let mut starts = 0;
    let mut claims = true;
    loop {
        if claims {
            let held = lock(data_dir).await?;
            prune(&held, data_dir);
            if let Some(started) = claim(&held, &dir, spec, start)? {
                child = Some(started);
                starts += 1;
            }
            claims = false;
        }
        if child.as_mut().is_some_and(|c| c.failed(&dir)) {
            let why = tail(&dir);
            let held = lock(data_dir).await?;
            if child.as_mut().is_some_and(|c| c.failed(&dir)) {
                // lint-allow(proof): this gate's own directory, whose process ended at its start.
                let _ = std::fs::remove_dir_all(&dir);
                bail!("#{}: the merge gate did not start: {why}", spec.pr);
            }
            drop(held);
        }
        let mut seen = look(&dir);
        let (mut ran, mut log) = (None, String::new());
        let mut busy = false;
        if matches!(seen, Seen::Done(_)) {
            // Another request may clear the directory at any moment: the result, what it
            // is of and its log are read together, and one that went meanwhile is not judged.
            match lock_or_none(data_dir).await? {
                Some(_held) => {
                    seen = look(&dir);
                    ran = read::<Spec>(&dir.join(SPEC));
                    log = tail(&dir);
                }
                None => busy = true,
            }
        }
        match seen {
            // Its gate has ended: a lock that is not free is no answer. Asked again.
            Seen::Done(_) if busy => {}
            Seen::Done(done) => {
                if !log.is_empty() {
                    say(crate::cmdline::tail_bytes(&log, SAID));
                }
                if let Some(first) = done.update_first {
                    // Not an answer: the merge asked again starts a job of its own.
                    let held = lock(data_dir).await?;
                    if matches!(look(&dir), Seen::Done(d) if d.update_first.is_some()) {
                        clear(&held, &dir)?;
                    }
                    return Err(crate::merge::UpdateFirst(first).into());
                }
                if let Some(e) = done.error {
                    bail!(e);
                }
                // The gate can be set anew while a job of this request runs.
                if !ran.is_some_and(|s| s.runs_as(spec)) {
                    bail!(
                        "#{}: the merge gate that passed is not the one asked for now: ask again",
                        spec.pr
                    );
                }
                return Ok(());
            }
            Seen::Lost => bail!(
                "#{}: the merge gate's process ended without a result; it is not run again on its own: {}",
                spec.pr,
                tail(&dir)
            ),
            // Once more by the same caller: a start that never comes is not tried for ever.
            Seen::Absent | Seen::Unstarted if starts < 2 => {
                claims = true;
                continue;
            }
            Seen::Absent | Seen::Unstarted => bail!(
                "#{}: the merge gate did not start within {} s, tried twice: ask again: {}",
                spec.pr,
                START_MAX.as_secs(),
                tail(&dir)
            ),
            Seen::Starting | Seen::Running => {
                if let Some(step) = read::<GateStep>(&dir.join(STEP)) {
                    on(step);
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            if busy {
                bail!("#{}: {}", spec.pr, is_held(data_dir));
            }
            bail!(
                "#{}: the merge gate still runs after {} min; ask again to follow it",
                spec.pr,
                FOLLOW_MAX.as_secs() / 60
            );
        }
        tokio::time::sleep(poll).await;
    }
}

/// Whether this machine can start a process that lives on when the host's service stops.
pub(crate) async fn can_survive() -> bool {
    static CAN: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    *CAN.get_or_init(|| async {
        // launchd stops the service's process group; a job has its own.
        if !crate::platform::FACTS.service_stops_all {
            return true;
        }
        // Linux stops the service's whole cgroup, so the job needs a scope of its own.
        let ok = Command::new("systemd-run")
            .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .is_ok_and(|o| o.status.success());
        if !ok {
            eprintln!(
                "agent-fleet host: no `systemd-run --user --scope` here, so a merge gate stops with the host: self-update waits for it"
            );
        }
        ok
    })
    .await
}

/// Start `agent-fleet job-run <dir>` in its own process group and, where the service manager
/// stops a whole cgroup, its own scope. A scope, unlike a service unit, keeps this process's
/// environment without putting it on a command line.
pub(crate) fn start(dir: &Path, survives: bool) -> Result<Child> {
    start_with(&[], dir, survives)
}

/// `start`, with what precedes `job-run` on its command line.
fn start_with(lead: &[&str], dir: &Path, survives: bool) -> Result<Child> {
    // The file at this binary's path, a self-update's new one too. Not `/proc/<pid>/exe`: a
    // host makes itself undumpable, so no child of it may follow that link.
    let exe = crate::cmdline::this_exe().context("the agent-fleet binary")?;
    let mut cmd = if survives && crate::platform::FACTS.service_stops_all {
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--scope", "--quiet", "--collect", "--"]);
        c.arg(&exe);
        c
    } else {
        Command::new(&exe)
    };
    let log = std::fs::File::create(dir.join(LOG)).context("the job's log")?;
    cmd.args(lead)
        .arg("job-run")
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone().context("the job's log")?)
        .stderr(log)
        .process_group(0);
    cmd.spawn().context("the merge gate's job did not start")
}

/// Says that this process is the job of `dir`, and what it is to run. None: it is not, as the job
/// was started anew and that one runs or ended, or nobody asks for it any more. It then leaves
/// nothing in the directory.
async fn sign_on(dir: &Path) -> Result<Option<Spec>> {
    // `<data dir>/jobs/<name>`.
    let data_dir = dir.ancestors().nth(2).context("the data dir of the job")?;
    let _held = lock(data_dir).await?;
    if !matches!(look(dir), Seen::Starting | Seen::Unstarted) {
        return Ok(None);
    }
    let spec = read::<Spec>(&dir.join(SPEC));
    write(&dir.join(OWNER), &Owner::of(std::process::id())?)?;
    Ok(spec)
}

/// The job itself: say which process this is, run the gate, write how it ended.
pub(crate) async fn main(dir: &Path) -> Result<()> {
    let Some(spec) = sign_on(dir).await? else {
        return Ok(());
    };
    // The file says the newest step; a note that cannot be written only leaves the host silent.
    let ran = crate::merge::gate_job(&spec, &|step| {
        let _ = write(&dir.join(STEP), &step);
    })
    .await;
    write(&dir.join(RESULT), &Done::of(ran))
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLL: Duration = Duration::from_millis(20);

    fn spec(request: &str) -> Spec {
        Spec {
            request: request.into(),
            checkout: "/nowhere".into(),
            repo: "o/r".into(),
            pr: 7,
            base: "main".into(),
            gate: "gate.sh".into(),
            head: "abc1234".into(),
            allow_pin_rewind: None,
            asked: None,
            survives: true,
            joined: Vec::new(),
            begun: None,
        }
    }

    /// A stand-in job: `script` runs with the job directory as `$0`.
    fn sh(dir: &Path, script: &str) -> Result<Child> {
        let child = Command::new("sh").args(["-c", script]).arg(dir).spawn()?;
        let pid = child.id().context("pid")?;
        write(&dir.join(OWNER), &Owner::of(pid)?)?;
        Ok(child)
    }

    fn never(_: &Path) -> Result<Child> {
        panic!("the job must not be started again")
    }

    async fn follow(
        data: &Path,
        request: &str,
        start: &(dyn Fn(&Path) -> Result<Child> + Sync),
    ) -> Result<()> {
        run(data, &spec(request), start, &|_| {}, &|_| {}, POLL).await
    }

    /// #2979: the time a merge was asked for goes to its job and back to a restarted host. A
    /// spec without it, and one with a field this binary does not know, still read.
    #[test]
    fn a_jobs_spec_keeps_when_its_merge_was_asked_for() {
        let data = tempfile::tempdir().unwrap();
        let mut s = spec("r1");
        let at = dir(data.path(), &s).join(SPEC);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        write(&at, &s).unwrap();
        assert!(!std::fs::read_to_string(&at).unwrap().contains("asked"));
        assert_eq!(asked(data.path(), "r1"), None);
        s.asked = Some(Utc::now());
        write(&at, &s).unwrap();
        assert_eq!(asked(data.path(), "r1"), s.asked);
        assert_eq!(asked(data.path(), "r2"), None);
        let mut newer = serde_json::to_value(&s).unwrap();
        newer["of_a_later_binary"] = 1.into();
        write(&at, &newer).unwrap();
        assert_eq!(asked(data.path(), "r1"), s.asked);
    }

    /// #2714: a step of the clock moves the start as a time of day; the job still runs.
    #[test]
    fn a_stepped_clock_does_not_lose_a_running_job() {
        let me = std::process::id();
        // No boot identity off Linux: there the time of day is all there is.
        if crate::scan::boot_identity(me).is_none() {
            return;
        }
        let mut owner = Owner::of(me).unwrap();
        owner.started -= chrono::Duration::hours(1);
        assert!(
            alive(&owner),
            "the boot identity says it is the same process"
        );
        owner.boot = Some("another-boot 1".into());
        assert!(!alive(&owner));
        // An older binary's file names no boot: the time of day is all there is.
        owner.boot = None;
        assert!(!alive(&owner));
        let old = serde_json::json!({ "pid": me, "started": crate::scan::started_of(me).unwrap() });
        assert!(alive(&serde_json::from_value(old).unwrap()));
        // A live process whose start cannot be read, or has nothing to compare with, is taken
        // for alive: a running gate is never given up for lost on a doubt.
        assert!(!crate::scan::gone(me, None, None));
    }

    /// What the job's process notes reaches the host that follows it (#1607).
    #[tokio::test]
    async fn the_step_a_job_notes_is_told_to_its_follower() {
        let data = tempfile::tempdir().unwrap();
        let owner = serde_json::json!({ "pid": std::process::id(),
            "started": crate::scan::started_of(std::process::id()).unwrap() });
        let start = |d: &Path| {
            std::fs::write(d.join(OWNER), owner.to_string()).unwrap();
            sh(
                d,
                r#"echo '{"waits":{"kind":"gate","pr":6}}' > "$0/step.json"; sleep 1; echo '{}' > "$0/result.json""#,
            )
        };
        let told = std::sync::Mutex::new(Vec::new());
        let on = |step| told.lock().unwrap().push(step);
        run(data.path(), &spec("req"), &start, &|_| {}, &on, POLL)
            .await
            .unwrap();
        let wait = crate::event::MergeWait::gate(6);
        assert_eq!(told.lock().unwrap().first(), Some(&GateStep::Waits(wait)));
    }

    #[tokio::test]
    async fn a_restarted_host_adopts_a_running_job() {
        let data = tempfile::tempdir().unwrap();
        let start = |d: &Path| {
            sh(
                d,
                r#"sleep 2; echo '{"error":"MERGE GATE FAILED"}' > "$0/result.json""#,
            )
        };
        let first = follow(data.path(), "r1", &start);
        let dropped = tokio::time::timeout(Duration::from_millis(200), first).await;
        assert!(dropped.is_err(), "the job still ran when its host went");
        assert!(has(data.path(), "r1"));
        assert_eq!(
            surviving(data.path()),
            BTreeSet::from([PathBuf::from("/nowhere")])
        );
        let err = follow(data.path(), "r1", &never).await.unwrap_err();
        assert_eq!(err.to_string(), "MERGE GATE FAILED");
        assert!(surviving(data.path()).is_empty());
    }

    #[tokio::test]
    async fn a_job_that_dies_without_a_result_is_lost_and_not_run_again() {
        let data = tempfile::tempdir().unwrap();
        let start = |d: &Path| sh(d, "sleep 0.2");
        for again in [&start as &(dyn Fn(&Path) -> Result<Child> + Sync), &never] {
            let err = follow(data.path(), "r1", again).await.unwrap_err();
            assert!(err.to_string().contains("without a result"), "{err:#}");
        }
        // A new request is a new ask: it runs.
        let ok = |d: &Path| sh(d, r#"echo '{}' > "$0/result.json""#);
        follow(data.path(), "r2", &ok).await.unwrap();
        follow(data.path(), "r2", &never).await.unwrap();
    }

    /// A gate that runs for a second and then says `result`.
    fn slow(result: &'static str) -> impl Fn(&Path) -> Result<Child> + Sync {
        move |d: &Path| {
            sh(
                d,
                &format!(r#"sleep 1; echo '{result}' > "$0/result.json""#),
            )
        }
    }

    /// `s` asks, and its host goes before the gate ends.
    async fn ask_and_go(data: &Path, s: &Spec, start: &(dyn Fn(&Path) -> Result<Child> + Sync)) {
        let asks = run(data, s, start, &|_| {}, &|_| {}, POLL);
        let gone = tokio::time::timeout(Duration::from_millis(200), asks).await;
        assert!(gone.is_err(), "the gate still ran: {gone:?}");
    }

    async fn ended(data: &Path) {
        let dir = dir(data, &spec("r1"));
        while matches!(look(&dir), Seen::Running) {
            tokio::time::sleep(POLL).await;
        }
    }

    /// #3019: a request that joined a running gate took it from the one it was started for,
    /// which then ran the whole gate again.
    #[tokio::test]
    async fn every_request_that_asked_while_the_gate_ran_finds_its_result() {
        for (result, red) in [("{}", None), (r#"{"error":"RED"}"#, Some("RED"))] {
            let data = tempfile::tempdir().unwrap();
            let start = slow(result);
            let at = |m| Some(Utc::now() - chrono::Duration::minutes(m));
            let ask = |request, asked| Spec {
                asked,
                ..spec(request)
            };
            let (r1, r2) = (ask("r1", at(9)), ask("r2", at(5)));
            ask_and_go(data.path(), &r1, &start).await;
            ask_and_go(data.path(), &r2, &never).await;
            // One that comes back while it runs is not noted twice.
            ask_and_go(data.path(), &r2, &never).await;
            let kept: Spec = read(&dir(data.path(), &r1).join(SPEC)).unwrap();
            assert_eq!(kept.joined.len(), 1);
            ended(data.path()).await;
            for r in [&r1, &r2] {
                assert!(has(data.path(), &r.request));
                assert_eq!(asked(data.path(), &r.request), r.asked, "its own time");
                assert_eq!(kept_green(data.path(), r).is_some(), red.is_none());
                let got = follow(data.path(), &r.request, &never).await;
                assert_eq!(got.err().map(|e| e.to_string()).as_deref(), red);
            }
            // One made after the end is a new ask: it runs.
            assert!(!has(data.path(), "r3"));
            assert_eq!(kept_green(data.path(), &spec("r3")), None);
            let ok = |d: &Path| sh(d, r#"echo '{}' > "$0/result.json""#);
            follow(data.path(), "r3", &ok).await.unwrap();
            assert_eq!(has(data.path(), "r1"), red.is_none(), "a green one goes on");
        }
    }

    /// A green gate answers nobody who asked for another one.
    #[tokio::test]
    async fn a_green_result_does_not_count_for_another_gate_or_pin_rule() {
        let data = tempfile::tempdir().unwrap();
        let loose = Spec {
            allow_pin_rewind: Some("why".into()),
            ..spec("r1")
        };
        let strict = spec("r2");
        let other_gate = Spec {
            gate: "strict.sh".into(),
            ..loose.clone()
        };
        let ask = async |s: &Spec, start: &(dyn Fn(&Path) -> Result<Child> + Sync)| {
            let got = run(data.path(), s, start, &|_| {}, &|_| {}, POLL).await;
            got.map_err(|e| e.to_string())
        };
        ask_and_go(data.path(), &loose, &slow("{}")).await;
        let refused = ask(&strict, &never).await.unwrap_err();
        assert!(refused.contains("ask again once it ended"), "{refused}");
        assert!(!has(data.path(), "r2"));
        // The gate was set anew while this request's own job ran.
        let refused = ask(&other_gate, &never).await.unwrap_err();
        assert!(refused.contains("not the one asked for now"), "{refused}");
        // Ended, it runs again for the new gate, and still counts for what it ran.
        assert_eq!(kept_green(data.path(), &other_gate), None);
        assert_eq!(ask(&loose, &never).await, Ok(()));
        let red = |d: &Path| sh(d, r#"echo '{"error":"RED"}' > "$0/result.json""#);
        assert_eq!(ask(&other_gate, &red).await, Err("RED".into()));
        // Red stays the answer, whatever the gate is now.
        assert_eq!(ask(&loose, &never).await, Err("RED".into()));
    }

    /// Both ways of an update: the fields are those of the binary before `joined`.
    #[test]
    fn an_older_binary_reads_a_joined_spec_and_this_one_an_older_spec() {
        #[derive(Serialize, Deserialize)]
        struct Older {
            request: String,
            checkout: PathBuf,
            repo: String,
            pr: u64,
            base: String,
            gate: String,
            head: String,
            #[serde(default)]
            allow_pin_rewind: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            asked: Option<DateTime<Utc>>,
            #[serde(default)]
            survives: bool,
        }
        let mut s = spec("r1");
        assert!(!serde_json::to_string(&s).unwrap().contains("joined"));
        s.joined.push(Joined {
            request: "r2".into(),
            asked: Some(Utc::now()),
        });
        let older: Older = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!((older.request.as_str(), older.survives), ("r1", true));
        let back: Spec = serde_json::from_str(&serde_json::to_string(&older).unwrap()).unwrap();
        assert!(back.serves("r1") && !back.serves("r2"));
        assert_eq!(back.joined, []);
    }

    #[test]
    fn the_directory_table_lists_every_legal_move_and_no_other() {
        use Next::{Follow, Join, Refuse, Start};
        let red = || Done {
            error: Some("RED".into()),
            ..Done::default()
        };
        // For (mine, same): both, mine only, same only, neither.
        for (seen, want) in [
            (Seen::Absent, [Start; 4]),
            (Seen::Starting, [Follow, Follow, Join, Refuse]),
            (Seen::Unstarted, [Start; 4]),
            (Seen::Running, [Follow, Follow, Join, Refuse]),
            (Seen::Done(Done::default()), [Follow, Start, Start, Start]),
            (Seen::Done(red()), [Follow, Follow, Start, Start]),
            (Seen::Lost, [Follow, Follow, Start, Start]),
        ] {
            let of = [(true, true), (true, false), (false, true), (false, false)];
            assert_eq!(of.map(|(m, s)| seen.next(m, s)), want, "{seen:?}");
        }
    }

    /// The directory of `spec("r1")` as a host left it that wrote its spec and no more.
    fn begun(data: &Path, at: Option<DateTime<Utc>>) -> PathBuf {
        let s = Spec {
            begun: at,
            ..spec("r1")
        };
        let dir = dir(data, &s);
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir.join(SPEC), &s).unwrap();
        dir
    }

    fn ago(s: i64) -> Option<DateTime<Utc>> {
        Some(Utc::now() - chrono::Duration::seconds(s))
    }

    #[tokio::test]
    async fn a_start_that_came_to_nothing_holds_for_the_limit_and_not_longer() {
        let max = START_MAX.as_secs() as i64;
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        assert!(matches!(look(&begun(data, ago(0))), Seen::Starting));
        assert!(matches!(look(&begun(data, ago(max + 1))), Seen::Unstarted));
        // A clock put back: such a start has no age.
        assert!(matches!(look(&begun(data, ago(-60))), Seen::Unstarted));
        // An older binary's spec says no time; its file does.
        let dir = begun(data, None);
        assert!(
            !std::fs::read_to_string(dir.join(SPEC))
                .unwrap()
                .contains("begun")
        );
        assert!(matches!(look(&dir), Seen::Starting));
        let file = std::fs::File::options().write(true).open(dir.join(SPEC));
        let old = SystemTime::now() - START_MAX - Duration::from_secs(1);
        file.unwrap().set_modified(old).unwrap();
        assert!(matches!(look(&dir), Seen::Unstarted));
        // The host died over the start: one that waits for it starts it anew, once.
        begun(data, ago(max - 1));
        let starts = std::sync::atomic::AtomicUsize::new(0);
        let start = |d: &Path| {
            starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            late(d)
        };
        let both = tokio::join!(follow(data, "r1", &start), follow(data, "r2", &start));
        assert!(both.0.is_ok() && both.1.is_ok(), "{both:?}");
        assert_eq!(starts.into_inner(), 1);
    }

    #[tokio::test]
    async fn a_start_that_never_comes_is_tried_twice() {
        let data = tempfile::tempdir().unwrap();
        let starts = std::sync::atomic::AtomicUsize::new(0);
        let start = |_: &Path| {
            starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            begun(data.path(), ago(3600));
            Ok(Command::new("sleep").arg("5").kill_on_drop(true).spawn()?)
        };
        let err = follow(data.path(), "r1", &start).await.unwrap_err();
        assert!(err.to_string().contains("tried twice"), "{err:#}");
        assert_eq!(starts.into_inner(), 2);
        // One whose process ends at once is told at once, and leaves nothing to wait for.
        let ends = |_: &Path| Ok(Command::new("true").spawn()?);
        let err = follow(data.path(), "r2", &ends).await.unwrap_err();
        assert!(err.to_string().contains("did not start: "), "{err:#}");
        assert!(!has(data.path(), "r2"));
    }

    /// The first process of a job that was started anew comes up after all.
    #[tokio::test]
    async fn a_late_process_runs_no_gate_and_leaves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let files = |dir: &Path| {
            let mut all: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| {
                    let at = e.unwrap().path();
                    (at.clone(), std::fs::read(at).unwrap())
                })
                .collect();
            all.sort();
            all
        };
        let dir = begun(data, ago(0));
        let me = Owner::of(std::process::id()).unwrap();
        let gone = Owner {
            pid: me.pid,
            started: me.started - chrono::Duration::hours(1),
            boot: None,
        };
        for (file, text) in [
            (OWNER, serde_json::to_string(&me).unwrap()),
            (OWNER, serde_json::to_string(&gone).unwrap()),
            (RESULT, "{}".to_string()),
        ] {
            std::fs::write(dir.join(file), text).unwrap();
            let before = files(&dir);
            main(&dir).await.unwrap();
            assert_eq!(files(&dir), before);
        }
        std::fs::remove_dir_all(&dir).unwrap();
        main(&dir).await.unwrap();
        assert!(!dir.exists());
        // Nobody else came: it is the job, however late.
        let dir = begun(data, ago(3600));
        assert_eq!(sign_on(&dir).await.unwrap().unwrap().request, "r1");
        assert!(matches!(look(&dir), Seen::Running));
        // The caller of one that ended so follows the job that runs.
        let other = tempfile::tempdir().unwrap();
        let start = |d: &Path| {
            begun(other.path(), ago(1));
            late(d)?;
            Ok(Command::new("true").spawn()?)
        };
        follow(other.path(), "r1", &start).await.unwrap();
    }

    /// A stopped holder of the lock: nobody goes on without it, and each says so.
    #[tokio::test(start_paused = true)]
    async fn nothing_starts_while_another_holds_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let dir = begun(data, ago(0));
        let before = std::fs::read(dir.join(SPEC)).unwrap();
        let held = lock(data).await.unwrap();
        for err in [
            follow(data, "r2", &never).await.unwrap_err(),
            main(&dir).await.unwrap_err(),
            forget(data, &spec("r1"), None).await.unwrap_err(),
        ] {
            let err = err.to_string();
            assert!(err.contains(LOCK) && err.ends_with("ask again"), "{err}");
        }
        assert_eq!(std::fs::read(dir.join(SPEC)).unwrap(), before);
        assert!(!dir.join(OWNER).exists() && !dir.join(RESULT).exists());
        drop(held);
        assert!(sign_on(&dir).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_killed_holder_frees_the_lock() {
        const ME: &str = "job::tests::a_killed_holder_frees_the_lock";
        if let Ok(data) = std::env::var("AGENT_FLEET_TEST_HOLDER") {
            let _held = lock(Path::new(&data)).await.unwrap();
            std::fs::write(Path::new(&data).join("holds"), "").unwrap();
            std::thread::sleep(Duration::from_secs(60));
            return;
        }
        let data = tempfile::tempdir().unwrap();
        let mut holder = std::process::Command::new(std::env::current_exe().unwrap())
            .args([ME, "--exact"])
            .env("AGENT_FLEET_TEST_HOLDER", data.path())
            .spawn()
            .unwrap();
        while !data.path().join("holds").exists() {
            tokio::time::sleep(POLL).await;
        }
        assert!(crate::lock::is_held(&data.path().join(LOCK)));
        holder.kill().unwrap();
        holder.wait().unwrap();
        let ok = |d: &Path| sh(d, r#"echo '{}' > "$0/result.json""#);
        follow(data.path(), "r1", &ok).await.unwrap();
    }

    /// #3019: the requests on a start that never came are on the one that takes its place.
    #[tokio::test]
    async fn a_start_anew_keeps_who_asked_for_the_same_gate() {
        for (gate, kept) in [("gate.sh", true), ("other.sh", false)] {
            let tmp = tempfile::tempdir().unwrap();
            let data = tmp.path();
            let dir = begun(data, ago(3600));
            let joined = |request: &str, s| Joined {
                request: request.into(),
                asked: ago(s),
            };
            let old = Spec {
                asked: ago(90),
                begun: ago(3600),
                joined: vec![joined("r2", 60), joined("r3", 30)],
                gate: gate.into(),
                ..spec("r1")
            };
            write(&dir.join(SPEC), &old).unwrap();
            ask_and_go(data, &spec("r3"), &slow("{}")).await;
            let now: Spec = read(&dir.join(SPEC)).unwrap();
            assert_eq!(now.request, "r3");
            let names: Vec<_> = now.joined.iter().map(|j| j.request.as_str()).collect();
            assert_eq!(names, if kept { vec!["r1", "r2"] } else { vec![] });
            assert_eq!(asked(data, "r1"), old.asked.filter(|_| kept));
            assert_eq!(asked(data, "r2"), old.joined[0].asked.filter(|_| kept));
            if kept {
                ended(data).await;
                follow(data, "r1", &never).await.unwrap();
                follow(data, "r2", &never).await.unwrap();
            }
        }
    }

    /// #3019: a green result goes before all it answers have looked. The gate that takes its
    /// place answers them, also when their host comes back only then.
    #[tokio::test]
    async fn a_start_over_a_green_result_keeps_who_asked_for_the_same_gate() {
        for (gate, result, kept) in [
            ("gate.sh", "{}", true),
            ("other.sh", "{}", false),
            ("gate.sh", r#"{"error":"RED"}"#, false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let data = tmp.path();
            let dir = begun(data, ago(60));
            let old = Spec {
                asked: ago(90),
                joined: vec![Joined {
                    request: "r2".into(),
                    asked: ago(50),
                }],
                gate: gate.into(),
                ..spec("r1")
            };
            write(&dir.join(SPEC), &old).unwrap();
            std::fs::write(dir.join(RESULT), result).unwrap();
            let new = Spec {
                asked: ago(5),
                ..spec("r3")
            };
            ask_and_go(data, &new, &slow("{}")).await;
            for (request, at) in [("r1", old.asked), ("r2", old.joined[0].asked)] {
                assert_eq!(has(data, request), kept, "{gate} {result} {request}");
                assert_eq!(asked(data, request), at.filter(|_| kept));
            }
            assert_eq!(asked(data, "r3"), new.asked, "its own place");
            if kept {
                ended(data).await;
                follow(data, "r1", &never).await.unwrap();
                follow(data, "r2", &never).await.unwrap();
            }
        }
    }

    /// #3019: another request clears the directory while the first is told of its green gate.
    #[tokio::test]
    async fn a_green_gate_counts_though_its_directory_goes_at_that_moment() {
        for writes_its_own in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let data = tmp.path();
            let dir = begun(data, ago(0));
            std::fs::write(dir.join(LOG), "passed").unwrap();
            std::fs::write(dir.join(RESULT), "{}").unwrap();
            let other = Spec {
                gate: "other.sh".into(),
                ..spec("r2")
            };
            let clears = |_| {
                let held = crate::lock::try_lock(&data.join(LOCK)).unwrap().unwrap();
                clear(&held, &dir).unwrap();
                if writes_its_own {
                    std::fs::create_dir_all(&dir).unwrap();
                    write(&dir.join(SPEC), &other).unwrap();
                }
            };
            let got = run(data, &spec("r1"), &never, &clears, &|_| {}, POLL).await;
            assert_eq!(got.map_err(|e| e.to_string()), Ok(()), "{writes_its_own}");
        }
    }

    /// #3019: the result is judged only under the lock. While another holds it, however long,
    /// nothing is said and nothing fails; and a green one that is gone by then is not taken.
    #[tokio::test(start_paused = true)]
    async fn a_result_is_judged_as_it_stands_under_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let dir = begun(data, ago(0));
        let me = Owner::of(std::process::id()).unwrap();
        write(&dir.join(OWNER), &me).unwrap();
        let said = std::sync::Mutex::new(Vec::new());
        let say = |l| said.lock().unwrap().push(l);
        let mine = spec("r1");
        let follows = run(data, &mine, &never, &say, &|_| {}, POLL);
        let mut follows = std::pin::pin!(follows);
        let wait = LOCK_MAX * 3;
        let early = tokio::time::timeout(wait, &mut follows).await;
        assert!(early.is_err(), "the gate runs: {early:?}");
        let held = lock(data).await.unwrap();
        std::fs::write(dir.join(LOG), "first").unwrap();
        std::fs::write(dir.join(RESULT), "{}").unwrap();
        let early = tokio::time::timeout(wait, &mut follows).await;
        assert!(early.is_err(), "another holds the lock: {early:?}");
        assert!(said.lock().unwrap().is_empty());
        let runs = |d: &Path| {
            write(&d.join(OWNER), &me)?;
            Ok(Command::new("true").spawn()?)
        };
        let started = claim(&held, &dir, &spec("r2"), &runs).unwrap();
        assert!(started.is_some());
        drop(held);
        let early = tokio::time::timeout(wait, &mut follows).await;
        assert!(early.is_err(), "it follows the new one: {early:?}");
        std::fs::write(dir.join(LOG), "second").unwrap();
        std::fs::write(dir.join(RESULT), "{}").unwrap();
        follows.await.unwrap();
        assert_eq!(*said.lock().unwrap(), ["second"]);
    }

    /// A directory that stays would be read again, so nothing starts beside what it says.
    #[tokio::test]
    async fn a_result_that_cannot_be_removed_refuses_and_is_not_taken() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let dir = begun(data.path(), ago(0));
        let rights = |mode| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let update = serde_json::json!({ "error": "waits", "update_first": "/lock" });
        for (result, request) in [("{}".to_string(), "r2"), (update.to_string(), "r1")] {
            std::fs::write(dir.join(RESULT), result).unwrap();
            rights(0o555);
            // Root writes all the same.
            if std::fs::write(dir.join("probe"), "").is_ok() {
                return rights(0o755);
            }
            let ran = follow(data.path(), request, &never).await;
            let dropped = forget(data.path(), &spec("r1"), None).await;
            rights(0o755);
            let err = format!("{:#}", ran.unwrap_err());
            assert!(err.contains(dir.to_str().unwrap()), "{err}");
            assert_eq!(
                dropped.is_err(),
                request == "r2",
                "only a green one is judged"
            );
        }
    }

    /// Two callers judged one kept result; the first ran the gate again.
    #[tokio::test]
    async fn only_the_result_that_was_judged_is_dropped() {
        let data = tempfile::tempdir().unwrap();
        let dir = begun(data.path(), ago(0));
        std::fs::write(dir.join(RESULT), r#"{"base":"new"}"#).unwrap();
        forget(data.path(), &spec("r1"), Some("old")).await.unwrap();
        assert!(dir.exists());
        forget(data.path(), &spec("r1"), Some("new")).await.unwrap();
        assert!(!dir.exists());
    }

    /// As `job-run`: the process says who it is only once it is up.
    fn late(d: &Path) -> Result<Child> {
        late_after(d, "sleep 1")
    }

    /// So, and green once `gate` has ended.
    fn late_after(d: &Path, gate: &str) -> Result<Child> {
        let script = format!(r#"{gate}; echo '{{}}' > "$0/result.json""#);
        let child = Command::new("sh").args(["-c", &script]).arg(d).spawn()?;
        let (at, owner) = (d.join(OWNER), Owner::of(child.id().context("pid")?)?);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = write(&at, &owner);
        });
        Ok(child)
    }

    /// Two hosts of one machine serve the same request. The second looks before the job said
    /// which process it is.
    #[tokio::test]
    async fn a_job_that_has_not_said_its_process_yet_is_not_started_twice() {
        let data = tempfile::tempdir().unwrap();
        let starts = std::sync::atomic::AtomicUsize::new(0);
        let start = |d: &Path| {
            starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            late(d)
        };
        let second = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            follow(data.path(), "r1", &start).await
        };
        let (a, b) = tokio::join!(follow(data.path(), "r1", &start), second);
        let starts = starts.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(starts, 1, "{a:?} {b:?}");
    }

    /// Three processes ask at the same moment, each for twenty requests: one gate, and every
    /// request is noted on it. The gate ends when all have asked, however slow the machine is; a
    /// fault ends it by its bound, and the test red.
    #[tokio::test]
    async fn processes_that_ask_at_once_start_one_job_and_all_join_it() {
        const ME: &str = "job::tests::processes_that_ask_at_once_start_one_job_and_all_join_it";
        const EACH: usize = 20;
        const BOUND: Duration = Duration::from_secs(60);
        let started = |data: &Path| data.join("started");
        if let Ok(who) = std::env::var("AGENT_FLEET_TEST_ASKER") {
            let data = PathBuf::from(std::env::var("AGENT_FLEET_TEST_JOB_DATA").unwrap());
            let start = |d: &Path| {
                use std::io::Write;
                let mut all = std::fs::OpenOptions::new();
                let mut all = all.append(true).create(true).open(started(&data))?;
                all.write_all(b"start\n")?;
                // Its directory is `<data>/jobs/<name>`.
                let tenths = BOUND.as_secs() * 10;
                late_after(
                    d,
                    &format!(
                        r#"n=0; while [ ! -e "$0/../../end" ] && [ $n -lt {tenths} ]; do sleep 0.1; n=$((n+1)); done"#
                    ),
                )
            };
            std::fs::write(data.join(format!("ready-{who}")), "").unwrap();
            while !data.join("go").exists() {
                std::hint::spin_loop();
            }
            let names: Vec<String> = (0..EACH).map(|n| format!("{who}-{n}")).collect();
            let asks = names.iter().map(|r| follow(&data, r, &start));
            for got in futures_util::future::join_all(asks).await {
                got.unwrap();
            }
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path();
        let asker = |who: &str| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([ME, "--exact", "--nocapture"])
                .env("AGENT_FLEET_TEST_ASKER", who)
                .env("AGENT_FLEET_TEST_JOB_DATA", data)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        };
        let who = ["a", "b", "c"];
        let askers = who.map(asker);
        while !who.iter().all(|w| data.join(format!("ready-{w}")).exists()) {
            tokio::time::sleep(POLL).await;
        }
        std::fs::write(data.join("go"), "").unwrap();
        let known = |w: &&str| (0..EACH).filter(|n| has(data, &format!("{w}-{n}"))).count();
        let known = || who.iter().map(known).sum::<usize>();
        let since = std::time::Instant::now();
        while known() < 3 * EACH && since.elapsed() < BOUND {
            tokio::time::sleep(POLL).await;
        }
        std::fs::write(data.join("end"), "").unwrap();
        for asker in askers {
            let out = asker.wait_with_output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            let err = String::from_utf8_lossy(&out.stderr);
            println!("{} {said}{err}", out.status);
        }
        let starts = std::fs::read_to_string(started(data)).unwrap();
        assert_eq!((starts.lines().count(), known()), (1, 3 * EACH));
    }

    #[tokio::test]
    async fn a_long_gate_log_leaves_room_for_what_was_said_before_it() {
        let data = tempfile::tempdir().unwrap();
        let start = |d: &Path| {
            std::fs::write(d.join(LOG), format!("{}END", "x".repeat(9000)))?;
            sh(d, r#"echo '{}' > "$0/result.json""#)
        };
        let why = format!("the kept result is not taken: {}", "y".repeat(500));
        let said = std::sync::Mutex::new(vec![why.clone()]);
        let say = |l| said.lock().unwrap().push(l);
        run(data.path(), &spec("r1"), &start, &say, &|_| {}, POLL)
            .await
            .unwrap();
        let answer = crate::cmdline::tail(&said.into_inner().unwrap().join("\n"));
        assert!(answer.starts_with(&why) && answer.ends_with("END"));
    }

    #[tokio::test]
    async fn a_job_that_yields_to_an_update_is_no_answer_and_is_started_again() {
        let data = tempfile::tempdir().unwrap();
        let yields = |d: &Path| {
            let ran = Err(crate::merge::UpdateFirst("/lock".into()).into());
            write(&d.join(RESULT), &Done::of(ran))?;
            sh(d, "true")
        };
        let err = follow(data.path(), "r1", &yields).await.unwrap_err();
        let first = err.downcast_ref::<crate::merge::UpdateFirst>();
        assert_eq!(first.expect("the type comes through").0, Path::new("/lock"));
        assert!(!has(data.path(), "r1"));
        let ok = |d: &Path| sh(d, r#"echo '{}' > "$0/result.json""#);
        follow(data.path(), "r1", &ok).await.unwrap();
    }

    /// The job side of the test below: this test binary, started as `job-run <dir>`.
    #[tokio::test]
    async fn job_run_stand_in() {
        let mut args = std::env::args().skip_while(|a| a != "job-run").skip(1);
        if let Some(dir) = args.next() {
            main(Path::new(&dir)).await.unwrap();
        }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "git {args:?}: {err}");
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    /// The whole path, no stand-in for the job: a host as undumpable as a real one (#547)
    /// starts `job-run`, which runs the repository's gate and answers, green or red.
    #[tokio::test]
    async fn an_undumpable_host_starts_a_job_that_runs_the_gate() {
        const HOST: &str = "job::tests::an_undumpable_host_starts_a_job_that_runs_the_gate";
        const JOB: &str = "job::tests::job_run_stand_in";
        if let Ok(data) = std::env::var("AGENT_FLEET_TEST_JOB_HOST") {
            let data = PathBuf::from(data);
            #[cfg(target_os = "linux")]
            // SAFETY: only clears this test process's dumpable flag.
            unsafe {
                libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
            }
            let spec: Spec = read(&data.join(SPEC)).unwrap();
            let start = |d: &Path| start_with(&[JOB, "--exact"], d, spec.survives);
            // The gate runs: neither it nor what started it has the lock.
            let on = |step| {
                if step == GateStep::Starts {
                    println!("LOCK held: {}", crate::lock::is_held(&data.join(LOCK)));
                }
            };
            let ran = run(&data, &spec, &start, &|_| {}, &on, POLL).await;
            println!("JOB {:?}", ran.map_err(|e| format!("{e:#}")));
            return;
        }
        for (exit, answer) in [(0, "JOB Ok(())"), (1, "MERGE GATE FAILED")] {
            end_to_end(HOST, exit, answer, false);
        }
        // Started through `systemd-run` where there is one that can.
        if can_survive().await {
            end_to_end(HOST, 0, "JOB Ok(())", true);
        }
    }

    /// A repository whose gate exits `exit`, run by the host side of the test `host`.
    fn end_to_end(host: &str, exit: u8, answer: &str, survives: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let (origin, repo) = (tmp.path().join("origin.git"), tmp.path().join("repo"));
        let ran = tmp.path().join("ran");
        git(
            tmp.path(),
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        git(
            tmp.path(),
            &["clone", "-q", origin.to_str().unwrap(), "repo"],
        );
        let gate = repo.join("gate.sh");
        std::fs::write(
            &gate,
            format!(
                "#!/bin/sh\necho \"$1\" > '{}'\nsleep 1\nexit {exit}\n",
                ran.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&repo, &["add", "gate.sh"]);
        git(&repo, &["commit", "-qm", "gate"]);
        git(&repo, &["push", "-q", "origin", "HEAD:main"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        let spec = Spec {
            checkout: repo.canonicalize().unwrap(),
            head: head.clone(),
            survives,
            ..spec("r1")
        };
        write(&tmp.path().join(SPEC), &spec).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([host, "--exact", "--nocapture"])
            .env("AGENT_FLEET_TEST_JOB_HOST", tmp.path())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}{err}");
        assert!(said.contains(answer), "{said}{err}");
        assert!(said.contains("LOCK held: false"), "{said}{err}");
        assert!(!said.contains("LOCK held: true"), "{said}{err}");
        assert_eq!(std::fs::read_to_string(&ran).unwrap().trim(), head);
    }
}
