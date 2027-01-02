//! `agent-fleet self-update`: each host pulls the clone its binary was built from. A pull that
//! changes what the binary is built from rebuilds into its own binary's place and exits, so its
//! supervisor starts the new one.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;

use crate::client::Client;
use crate::cmdline::COMMIT;
use crate::cmdline::tail;
use crate::event::{HeldRelease, Known, MsgSent, UpdateOutcome, UpdateRequested, UpdateResult};
use crate::fleet_config::{Follows, UpdateConfig};
use crate::follow::Refusal;
use crate::heavy;
use crate::host::Host;
use crate::run_mode::{HOLD_MAX, OrderEvent};
use crate::state::{HostUpdate, State};

mod download;
mod hold;

use download::{Download, Got, Source};
use hold::Hold;

/// The file beside the program that names its clone, for a program not built on this machine
/// (#2374): written before a downloaded one takes its place.
const CLONE_RECORD: &str = "agent-fleet.clone";

/// The checkout this binary was built from: `cargo install --path <clone>` compiles it in place.
/// A build from the updater's own tree (`own_tree`) names the clone in `AGENT_FLEET_CLONE`.
pub(crate) const COMPILED_CLONE: &str = match option_env!("AGENT_FLEET_CLONE") {
    Some(clone) => clone,
    None => env!("CARGO_MANIFEST_DIR"),
};
/// What `COMPILED_CLONE` above is read with: a commit without it is not built from the updater's
/// own tree, since that binary would take the tree, which is removed, for its clone.
const NAMES_ITS_CLONE: &str = "option_env!(\"AGENT_FLEET_CLONE\")";
/// The first commit whose program reads `CLONE_RECORD` (#2625): 0.1.6 and later hold it.
const READS_CLONE: &str = "98f21e709d91b523a4f0c2e33239b7aacb95062a";

/// What the record beside the program says, checked or not.
pub(crate) fn recorded_clone() -> Option<PathBuf> {
    record_in(
        &crate::cmdline::this_exe()
            .ok()?
            .with_file_name(CLONE_RECORD),
    )
}

fn record_in(record: &Path) -> Option<PathBuf> {
    let named = PathBuf::from(std::fs::read_to_string(record).ok()?.trim());
    Some(named)
}

/// The clone this program updates itself from: the recorded one, when its `origin` is the
/// repository the program names, else the path compiled in.
pub(crate) fn clone_dir() -> PathBuf {
    static BELIEVED: Mutex<Option<Believed>> = Mutex::new(None);
    let compiled = Path::new(COMPILED_CLONE);
    let Ok(exe) = crate::cmdline::this_exe() else {
        return compiled.into();
    };
    let mut kept = BELIEVED.lock().unwrap_or_else(|e| e.into_inner());
    kept_clone(&mut kept, &exe.with_file_name(CLONE_RECORD), compiled)
}

/// The record's time and the clone it was believed to name.
type Believed = (std::time::SystemTime, PathBuf);

/// Only a believed record is kept: a `git` that failed once is asked again.
fn kept_clone(kept: &mut Option<Believed>, record: &Path, compiled: &Path) -> PathBuf {
    let Ok(changed) = std::fs::metadata(record).and_then(|m| m.modified()) else {
        return compiled.into();
    };
    if let Some((at, clone)) = kept
        && *at == changed
    {
        return clone.clone();
    }
    let clone = believed(record_in(record), compiled);
    *kept = (clone != compiled).then(|| (changed, clone.clone()));
    clone
}

/// Names `clone` beside `exe`, whole or not at all.
fn record_clone(exe: &Path, clone: &Path) -> Result<()> {
    let clone = clone
        .canonicalize()
        .with_context(|| format!("find {}", clone.display()))?;
    let record = exe.with_file_name(CLONE_RECORD);
    let tmp = record.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, format!("{}\n", clone.display()))
        .and_then(|()| std::fs::rename(&tmp, &record))
        .with_context(|| format!("write {}", record.display()))
}

fn believed(recorded: Option<PathBuf>, compiled: &Path) -> PathBuf {
    let ours = crate::fleet_config::slug_from_url(env!("CARGO_PKG_REPOSITORY"));
    recorded
        .filter(|p| {
            p.is_absolute()
                && crate::fleet_config::slug_of(p)
                    .zip(ours)
                    .is_some_and(|(its, ours)| its.eq_ignore_ascii_case(&ours))
        })
        .unwrap_or_else(|| compiled.into())
}

/// What a round of the update loop does.
#[derive(Debug, PartialEq)]
enum Round {
    Take(UpdateConfig),
    /// Somebody meant updates to work: said where `doctor` looks, unasked.
    Say(String),
    /// Nothing is wrong, this program just has no clone (the desktop app installs one built on
    /// GitHub): nothing is asked or told, and a request is answered with the reason.
    Refuse(String),
}

/// `clone` is what [`clone_dir`] answered, `recorded` what the record names, if there is one.
fn round(
    config: Result<crate::fleet_config::UpdateConfig>,
    recorded: Option<&Path>,
    clone: &Path,
) -> Round {
    let config = match config {
        Ok(config) => config,
        Err(e) => return Round::Say(format!("{e:#}")),
    };
    if clone.join(".git").exists() {
        return Round::Take(config);
    }
    let none = format!("there is no clone at {} to update from", clone.display());
    match recorded {
        Some(named) => Round::Say(format!(
            "{CLONE_RECORD} names {}, which is no clone of this program, and {none}",
            named.display()
        )),
        None => Round::Refuse(none),
    }
}

/// Exit status after a replace: non-zero, so `Restart=on-failure` and launchd's `KeepAlive`
/// (even with `SuccessfulExit=false`) both start the new binary.
pub const RESTART_STATUS: i32 = 75;
/// A request this old when the host first sees it is ignored: a host down at the time does not
/// rebuild by surprise later.
pub(crate) const REQUEST_MAX_AGE: chrono::Duration = chrono::Duration::minutes(15);
/// How long `self-update` waits for every host to run its new commit.
pub(crate) const WAIT: Duration = Duration::from_secs(20 * 60);

/// The first 7 characters of a commit, or `unknown`.
pub fn short(commit: Option<&str>) -> &str {
    commit.map_or("unknown", |c| c.get(..7).unwrap_or(c))
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The clone's `main` is the commit this binary runs: nothing to do.
    Current(String),
    /// The pulled commits do not change the binary: the clone fast-forwarded, this commit still runs.
    Skipped { running: String, target: String },
    /// The binary at `exe` was replaced by a build of this commit; the process must restart.
    Replaced(String),
}

/// A fetch waits on the network, a build compiles: each gets a wall-clock limit, or a hung
/// credential prompt or compiler silences the host for good.
const PULL: Duration = Duration::from_secs(120);
const GIT: Duration = Duration::from_secs(60);
/// `<exe> --version`: a whole binary answers at once.
const VERSION: Duration = Duration::from_secs(10);
pub(crate) const BUILD: Duration = Duration::from_secs(30 * 60);
/// A `.agent-fleet-update-<pid>` untouched this long (more than `BUILD`) is assumed to be the
/// leftover of a killed update, not another host's build in progress.
const LEFTOVER: Duration = Duration::from_secs(45 * 60);
/// How long a finished update waits for spawns and handoffs in flight before it exits anyway: a
/// hung one must not keep the old binary running for good. Under the age at which a spawn
/// request is answered `expired` (`state::REQUEST_MAX_AGE`): one that arrives when the drain
/// starts must still be fresh for the new process.
const DRAIN_MAX: Duration = Duration::from_secs(10 * 60);
/// How long a finished update waits out a running merge gate, still serving, before the drain
/// (and its `DRAIN_MAX`) starts: a gate may wait `merge::GATE_MAX` for another and then run as
/// long.
const GATE_DRAIN_MAX: Duration = Duration::from_secs(3 * 60 * 60);
/// How long an update waits for another update in its clone (a build may take `BUILD`).
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(35 * 60);
/// How long a build waits for its seat in the machine's heavy queue (#2374): over the longest
/// wait seen there. It then gives up, and the next look asks again.
pub(crate) const SEAT_WAIT: Duration = Duration::from_secs(20 * 60);
/// How long an update is due before a host with a heavy queue asks for it over its load limit: a
/// busy host then updates about twice an hour at most, not after every merge.
const DUE_OVER_LOAD: chrono::Duration = chrono::Duration::minutes(30);
/// How an update that got no seat begins its error. Not a try that failed: `settled` asks again,
/// and `doctor` says it only once such tries have gone on for an hour.
pub(crate) const NO_SEAT: &str = "no seat in the heavy queue";
/// The same where a build goes behind every job (`heavy::Rule::builds_last`): `doctor` says it
/// only once no quiet moment has come for hours.
pub(crate) const NO_QUIET: &str = "no seat in the heavy queue: no quiet moment";

/// How the answer of a held host begins (`[update] hold`): no failed try.
pub(crate) const PINNED: &str = "this machine holds";

/// The machine's heavy queue, where a build waits its turn like any other heavy job.
#[derive(Clone)]
struct Queue {
    root: PathBuf,
    rule: heavy::Rule,
    measure: Arc<dyn Fn() -> heavy::Measure + Send + Sync>,
    poll: Duration,
    wait: Duration,
}

/// Waits for the build's seat. While it waits no merge gate is held for the update: one that has
/// a seat in the queue would wait for the update, which waits for the queue.
async fn seat_in<I: Io>(
    io: &I,
    q: Queue,
    clone: &Path,
    due: Option<chrono::DateTime<Utc>>,
) -> Result<Held> {
    let mut seat = heavy::Seat::new(&q.root, q.rule, clone);
    let until = tokio::time::Instant::now() + q.wait;
    let mut waited = false;
    let overdue = || due.is_some_and(|due| Utc::now() - due >= DUE_OVER_LOAD);
    while !seat.try_take(&*q.measure, overdue())? {
        if !std::mem::replace(&mut waited, true) {
            io.note("update: the build queues behind the machine's heavy jobs".into());
            io.order(OrderEvent::Clear).await;
        }
        if tokio::time::Instant::now() >= until {
            let why = heavy::list(&q.root, &q.rule, &(q.measure)(), Utc::now().timestamp())?
                .pop()
                .unwrap_or_default();
            let min = q.wait.as_secs() / 60;
            let prefix = match q.rule.builds_last() {
                true => NO_QUIET,
                false => NO_SEAT,
            };
            let m = (q.measure)();
            // Named, so that `doctor`'s line says memory when that is what holds the update.
            if !q.rule.build_fits(&m) {
                let gib = |b: u64| b as f64 / (1u64 << 30) as f64;
                bail!(
                    "{prefix} in {min} min: memory: {:.1} GiB available, a build needs {:.1}",
                    gib(m.memory_free.unwrap_or(0)),
                    gib(q.rule.build_needs(&m))
                );
            }
            if q.rule.builds_last() {
                bail!("{prefix} in {min} min: a job ran or waited");
            }
            bail!("{prefix} in {min} min: {why}");
        }
        tokio::time::sleep(q.poll).await;
    }
    if waited {
        let at = tokio::time::Instant::now();
        io.order(OrderEvent::Due { at }).await;
    }
    Ok(Held { seat, q })
}

/// Waits out a gate that is not this host's before a build, which would take its CPU (#1285);
/// the update is due meanwhile, so no further gate starts (#1468).
async fn outside_gates_end<I: Io>(io: &I, c: &Ctx<'_>) -> Result<()> {
    let bound = tokio::time::Instant::now() + c.gate_drain_max;
    let mut said = false;
    while let Some(why) = io.outside_gate().await {
        if tokio::time::Instant::now() >= bound {
            let min = c.gate_drain_max.as_secs() / 60;
            bail!("{NO_SEAT}: {why} after {min} min, so nothing was built");
        }
        if !std::mem::replace(&mut said, true) {
            io.note(format!("update: the build waits because {why}"));
        }
        tokio::time::sleep(c.poll).await;
    }
    Ok(())
}

/// The build's seat, held.
struct Held {
    seat: heavy::Seat,
    q: Queue,
}

impl Held {
    /// Returns once the build is to be ended for another job (`heavy::gives_way`).
    async fn given_way(&self) {
        loop {
            match self.seat.gives_way(&*self.q.measure) {
                Ok(true) => return,
                Ok(false) => {}
                Err(e) => eprintln!("agent-fleet host: update: the heavy queue: {e:#}"),
            }
            tokio::time::sleep(self.q.poll).await;
        }
    }
}

/// Which commits an update takes.
#[derive(Debug, Clone, PartialEq)]
enum Takes {
    /// The head of `origin/main`.
    Head,
    /// The newest commit of `origin/main` with a published build.
    Published,
    /// The newest release after the running commit. With `built`, only one that also has a
    /// published build: a tag pushed by hand is there before CI has tested its commit.
    Release { built: bool },
    /// The release the machine holds, back to it too. `built` as for `Release`.
    Held { hold: HeldRelease, built: bool },
}

impl Takes {
    /// A macOS host takes only a commit that CI published a build of (#1751): CI publishes once
    /// every check is green, the macOS one too, so no Mac runs code no Mac has tested.
    fn here(config: UpdateConfig) -> Self {
        let tested = crate::platform::FACTS.published_only;
        if let Some(hold) = config.hold {
            return Self::Held {
                hold,
                built: tested,
            };
        }
        match config.follow {
            Follows::Releases => Self::Release { built: tested },
            Follows::Main if tested => Self::Published,
            Follows::Main => Self::Head,
        }
    }

    /// Whether the host follows `main`, commit by commit: only its own updates are bundled (#3019).
    fn bundled(&self) -> bool {
        matches!(self, Self::Head | Self::Published)
    }

    /// Whether a hold keeps the host at `running`.
    fn holds(&self, running: Option<&str>) -> bool {
        matches!(self, Self::Held { hold, .. } if running == Some(hold.commit.as_str()))
    }

    /// The answer to a request for another commit while held.
    fn held_words(&self) -> String {
        match self {
            Self::Held { hold, .. } => format!(
                "{PINNED} release {} since {}: nothing else is taken until `hold` leaves [update] \
                 in this machine's fleet.toml",
                hold.release,
                hold.since.format("%Y-%m-%d %H:%MZ")
            ),
            _ => String::new(),
        }
    }

    /// What the newest commit to take is called.
    fn newest(&self) -> &'static str {
        match self {
            Self::Head => "origin/main",
            Self::Published => "the newest commit with a published build",
            Self::Release { .. } => "the newest release",
            Self::Held { .. } => "the held release",
        }
    }
}
/// How long such a host is behind with no published build to take before it says so: a build
/// takes the macOS job, which waits its turn.
const PUBLISH_WAIT: chrono::Duration = chrono::Duration::hours(2);
/// How long a host of `main` has nothing proved to take before `doctor` is told.
const HELD_SAID: chrono::Duration = chrono::Duration::hours(1);
/// How an error or `doctor`'s line begins when no commit ahead is proved (#2696): no failed try.
pub(crate) const HELD: &str = "held: no commit after";
/// What `doctor` says of a host of `main` whose `origin` marks no commit at all.
const UNMARKED: &str =
    "origin has no linux-<commit> tag, so this host builds the head of main, checked or not";
/// What `doctor` says of a host that would download and cannot check.
const NO_GH: &str = "no gh here can check a downloaded program, so this host builds: install a current gh on the service's PATH";
/// How many published commits are asked for a program.
const PROGRAMS_ASKED: usize = 5;
/// How a failed check of a downloaded program begins its error. Not tried again for that commit.
pub(crate) const BAD_PROGRAM: &str = "the downloaded program failed its check";
/// The same, for a commit refused earlier: nothing is fetched and nobody is told again.
const REFUSED_BEFORE: &str = "the downloaded program failed its check before";
/// The file beside the program that lists the commits whose program was refused, one to a line.
const REFUSED_RECORD: &str = "agent-fleet.refused";
/// How an error begins when GitHub did not answer about a program: no failed try.
pub(crate) const NOT_FETCHED: &str = "the program was not fetched";
/// How often a host looks whether it is behind `origin/main`.
const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
/// How often a finished update looks for the work in flight to end.
const DRAIN_POLL: Duration = Duration::from_secs(1);
/// How often a waiting update looks through the checkouts for a merge.
const MERGES_EVERY: chrono::Duration = chrono::Duration::seconds(30);

/// How many times a fetch that lost a ref race is run, and the pause before each new try (times
/// the tries so far).
const FETCH_TRIES: u32 = 4;
const FETCH_PAUSE: Duration = Duration::from_millis(500);
/// How many failed updates to one `origin/main` commit end the asking: each may be a whole
/// build, which holds merge gates.
const UPDATE_TRIES: usize = 3;

/// Git's words when another fetch in a repository sharing the refs moved or locked one first.
fn lost_ref_race(why: &str) -> bool {
    // The last two are how a batched ref update (git 2.5x) words the same loss; a held ref lock
    // reads "reference already exists".
    [
        "cannot lock ref",
        "incorrect old value provided",
        "reference already exists",
    ]
    .iter()
    .any(|m| why.contains(m))
}

/// Runs `fetch`, again after a short pause while it fails only for having lost a ref race.
pub(crate) async fn retry_fetch<T, E, F, Fut>(mut fetch: F) -> Result<T, E>
where
    E: std::fmt::Display,
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
{
    let mut tries = 1;
    loop {
        match fetch().await {
            Err(e) if tries < FETCH_TRIES && lost_ref_race(&format!("{e:#}")) => {
                let why = crate::cmdline::without_userinfo(&format!("{e:#}"));
                eprintln!("agent-fleet: fetch lost a ref race, trying again: {why}");
                tokio::time::sleep(FETCH_PAUSE * tries).await;
                tries += 1;
            }
            done => return done,
        }
    }
}

/// Runs `c` to the end, or kills its whole process group after `limit` (cargo and git start
/// children of their own). No git prompt (the environment applies to cargo too): under a
/// supervisor nobody can answer.
async fn limited(mut c: tokio::process::Command, limit: Duration) -> Result<std::process::Output> {
    c.env("GIT_TERMINAL_PROMPT", "0");
    crate::kill::limited(c, limit).await
}

/// What `exe --version` says, when it runs, exits 0 and names itself: proof that a replaced
/// binary is whole.
pub(crate) async fn binary_says(exe: &Path) -> Result<String> {
    let mut c = tokio::process::Command::new(exe);
    c.arg("--version");
    let out = limited(c, VERSION)
        .await
        .with_context(|| format!("run {} --version", exe.display()))?;
    if !out.status.success() {
        bail!("{} --version exited {}", exe.display(), out.status);
    }
    let says = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // An empty or truncated file can "run" as an empty script and exit 0: it must say who it is.
    if !says.starts_with("agent-fleet ") {
        bail!("{} --version says {says:?}", exe.display());
    }
    Ok(says)
}

/// Whether a hub running `running` (full commit) may follow the build that `says` (its
/// `--version` line): only to the same commit or one built on top of it. An older or unrelated
/// build (a rollback), a commit git does not know, no clone to ask, a line with no commit: all
/// refuse, with the reason. Judged by git in `clone`.
pub(crate) async fn can_follow(
    clone: &Path,
    running: Option<&str>,
    says: &str,
) -> Result<(), Refusal> {
    let running = running
        .ok_or_else(|| Refusal::Definite("this hub does not know which commit it runs".into()))?;
    // `--version` prints `agent-fleet <version> <commit>`; the commit is the last word (a
    // leading paren is still accepted). A line with no commit ("agent-fleet 0.1.0") has none.
    let last = says.split_whitespace().last().unwrap_or_default();
    let new: String = last
        .trim_start_matches('(')
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    if new.len() < 7 || new.len() != last.trim_start_matches('(').trim_end_matches(')').len() {
        return Err(Refusal::Definite(format!(
            "it does not say which commit it is ({says:?})"
        )));
    }
    if running.starts_with(new.as_str()) {
        return Ok(());
    }
    let c = crate::git::command_async(clone, &["merge-base", "--is-ancestor", running, &new]);
    // 0: the running commit is an ancestor of the new one (newer); 1: not (older, or unrelated);
    // anything else (git missing, a timeout, a commit it has not fetched): cannot tell yet.
    let cannot = |why: String| {
        Refusal::Retry(format!(
            "git cannot tell whether {new} is newer than {} in {}: {why}",
            short(Some(running)),
            clone.display()
        ))
    };
    match limited(c, GIT).await {
        Ok(o) => match o.status.code() {
            Some(0) => Ok(()),
            Some(1) => Err(Refusal::Definite(format!(
                "it is an older or unrelated build ({says})"
            ))),
            _ => Err(cannot(format!(
                "git exited {}: {}",
                o.status,
                tail(String::from_utf8_lossy(&o.stderr).trim())
            ))),
        },
        Err(e) => Err(cannot(format!("{e:#}"))),
    }
}

/// Runs `c`: Ok when it exits 0. It ran and failed: `Definite`, with what it said. It did not run
/// or did not finish: `Retry`.
pub(crate) async fn probe(c: tokio::process::Command, limit: Duration) -> Result<(), Refusal> {
    let out = limited(c, limit)
        .await
        .map_err(|e| Refusal::Retry(format!("{e:#}")))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = tail(said.trim());
    Err(Refusal::Definite(format!(
        "exited {}: {}",
        out.status,
        if said.is_empty() {
            "(no output)"
        } else {
            &said
        }
    )))
}

/// Whether git should be told `ssh -o BatchMode=yes`: not when the operator chose an ssh command
/// (`GIT_SSH_COMMAND` or `GIT_SSH`, or `core.sshCommand` in the clone), which BatchMode would override. Only
/// git's "not set" (exit 1) allows it: any other failure leaves the operator's setting alone.
async fn wants_batch_ssh(clone: &Path, env_set: bool) -> bool {
    if env_set {
        return false;
    }
    let c = crate::git::command_async(clone, &["config", "--get", "core.sshCommand"]);
    match limited(c, GIT).await.map(|o| o.status.code()) {
        Ok(Some(1)) => true,
        Ok(Some(0)) => false,
        other => {
            eprintln!(
                "agent-fleet host: update: cannot read core.sshCommand ({other:?}); leaving ssh as configured"
            );
            false
        }
    }
}

/// `git -C <clone> <args>`, told not to prompt for ssh when no ssh command is configured.
async fn git_command(clone: &Path, args: &[&str]) -> tokio::process::Command {
    let mut c = crate::git::command_async(clone, args);
    // git takes its ssh from GIT_SSH_COMMAND, then core.sshCommand, then GIT_SSH.
    let chosen =
        std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some();
    if wants_batch_ssh(clone, chosen).await {
        c.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    c
}

async fn git_in(clone: &Path, args: &[&str], limit: Duration) -> Result<String> {
    let c = git_command(clone, args).await;
    let out = limited(c, limit)
        .await
        .with_context(|| format!("git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} ({}): {}",
            args.join(" "),
            out.status,
            tail(String::from_utf8_lossy(&out.stderr).trim())
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn fetch_main(clone: &Path) -> Result<()> {
    retry_fetch(|| git_in(clone, &["fetch", "--quiet", "origin", "main"], PULL)).await?;
    Ok(())
}

/// One update at a time per clone: the lock lives in the clone's git dir, so two hosts of one
/// machine never race on `git pull` or both build. An update waits for it (`wait`), the timer's
/// fetch does not. The file is only held, never read: dropping it releases the lock.
struct Lock(#[allow(dead_code)] crate::lock::Held);

/// Takes the lock at once or fails.
async fn lock(clone: &Path) -> Result<Lock> {
    lock_for(clone, Duration::ZERO).await
}

/// Takes the lock, waiting up to `wait` for another update in the clone to end.
async fn lock_for(clone: &Path, wait: Duration) -> Result<Lock> {
    let dir = git_in(clone, &["rev-parse", "--absolute-git-dir"], GIT).await?;
    let path = PathBuf::from(dir).join("agent-fleet-update.lock");
    match crate::lock::lock_within(&path, wait, crate::lock::POLL).await? {
        Some(held) => Ok(Lock(held)),
        None => bail!("another update is running in {}", clone.display()),
    }
}

/// Removes the build directories a killed update left next to the binary.
pub fn sweep(dir: &Path, older_than: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= older_than);
        let name = e.file_name().to_string_lossy().into_owned();
        // Another host of this machine may be building in it right now.
        let building = name
            .strip_prefix(".agent-fleet-update-")
            .and_then(|p| p.parse::<i32>().ok())
            .is_some_and(|pid| unsafe { libc::kill(pid, 0) } == 0);
        if old
            && !building
            && name.starts_with(".agent-fleet-update-")
            && let Err(err) = std::fs::remove_dir_all(e.path())
        {
            eprintln!("agent-fleet host: sweep {}: {err}", e.path().display());
        }
    }
}

/// What is compiled in from outside `src/`, a folder with its `/`. A test finds each
/// `include_str!` and `include_bytes!` that leaves `src/` and fails on one that is not here.
/// `programs/` holds the programs that are a file (#2018).
const COMPILED_IN: [&str; 13] = [
    "agents/asks-the-person.md",
    "agents/coordinator.md",
    "agents/goal-lead.md",
    "agents/implementer.md",
    "agents/interview.md",
    "agents/project-lead.md",
    "skills/fleet/SKILL.md",
    "docs/brief.example.md",
    "docs/fleet.example.toml",
    "docs/SETUP-GUIDE.md",
    "docs/shipped/",
    "programs/",
    "scripts/replay-files.txt",
];

/// Whether this path changes what `cargo install` builds, the pinned toolchain included. `Cargo.*`
/// is the root glob: this is one crate, and a manifest in a subdirectory is not its own.
pub(crate) fn affects_binary(path: &str) -> bool {
    path == "build.rs"
        || path == "rust-toolchain.toml"
        || path == "src"
        || path.starts_with("src/")
        || (path.starts_with("Cargo.") && !path.contains('/'))
        || COMPILED_IN
            .iter()
            .any(|c| path == *c || (c.ends_with('/') && path.starts_with(c)))
}

/// Whether `from..to` changes anything the binary is built from.
async fn binary_differs(clone: &Path, from: &str, to: &str) -> Result<bool> {
    let diff = git_in(clone, &["diff", "--name-only", "-z", from, to], GIT).await?;
    Ok(diff.split('\0').any(|p| !p.is_empty() && affects_binary(p)))
}

/// Whether `old` is an ancestor of `new` in `clone`.
async fn ancestor(clone: &Path, old: &str, new: &str) -> Result<bool> {
    let c = crate::git::command_async(clone, &["merge-base", "--is-ancestor", old, new]);
    let out = limited(c, GIT).await?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "git merge-base ({}): {}",
            out.status,
            tail(String::from_utf8_lossy(&out.stderr).trim())
        ),
    }
}

/// Whether replacing the binary built from `running` with one built from `target` can change it.
/// Anything not proved otherwise rebuilds: a skipped build must never strand a source change.
async fn binary_change(clone: &Path, running: &str, target: &str) -> bool {
    if running == target {
        return false;
    }
    match ancestor(clone, running, target).await {
        Ok(true) => binary_differs(clone, running, target).await.unwrap_or(true),
        _ => true,
    }
}

/// Pulls `clone` (which must be on `main` with no uncommitted changes), and unless `running` is
/// already its head, builds it and renames the build over `exe`. A pull whose commits touch none
/// of what `affects_binary` names fast-forwards the clone but does not build. The old
/// binary stays as `<exe>.prev`: to roll back, rename it over `exe` and restart.
/// `takes` says how far the clone moves, and builds: to the head of `origin/main`, or no further
/// than the newest published commit (`newest_published`) or release (`newest_release`). A clean
/// clone already past that commit along `origin/main` stays where it is, and the commit is built
/// from a tree of the update's own (`own_tree`). With no release after `running` the update is
/// `Current`: it never goes back.
#[cfg(test)]
async fn update(clone: &Path, exe: &Path, running: Option<&str>) -> Result<Outcome> {
    update_waiting(clone, exe, running, LOCK_WAIT, Takes::Head).await
}

#[cfg(test)]
async fn update_waiting(
    clone: &Path,
    exe: &Path,
    running: Option<&str>,
    wait: Duration,
    takes: Takes,
) -> Result<Outcome> {
    let no_queue = None::<std::future::Ready<Result<Option<Held>>>>;
    update_seated(clone, exe, running, wait, takes, no_queue, None).await
}

/// What CI has proved of `main` for a host that builds it: the tag `linux-<commit>` is set only
/// once every Linux check is green, so a red, running or replaced run leaves none.
enum Proof {
    /// `origin` has no such tag at all (a fork, a mirror): nothing to go by.
    Unmarked,
    /// The newest marked commit ahead of the running one that changes the binary.
    Newest(String),
    /// None ahead is marked.
    Nothing,
}

async fn proved(clone: &Path, running: Option<&str>) -> Result<Proof> {
    let marked = tagged_commits(clone, "linux-").await?;
    if marked.is_empty() {
        return Ok(Proof::Unmarked);
    }
    let main = main_commits(clone).await?;
    let newer = main.lines().take_while(|c| Some(*c) != running);
    for commit in newer.filter(|c| marked.contains(*c)) {
        // Never back: only what the running commit is behind.
        if let Some(running) = running
            && !(ancestor(clone, running, commit).await?
                && binary_change(clone, running, commit).await)
        {
            continue;
        }
        return Ok(Proof::Newest(commit.to_string()));
    }
    Ok(Proof::Nothing)
}

fn held(running: Option<&str>) -> String {
    format!(
        "{HELD} {} has passed the Linux checks yet; to build it anyway, copy the running program aside (cargo install keeps no .prev), run `cargo install --locked --path .` in the clone and restart the service",
        short(running)
    )
}

/// Looks for what to take and builds it. With a `seat` the build waits for it: the clone's lock
/// is let go meanwhile, and the look is made again, so what is built is the newest then.
async fn update_seated(
    clone: &Path,
    exe: &Path,
    running: Option<&str>,
    wait: Duration,
    takes: Takes,
    seat: Option<impl Future<Output = Result<Option<Held>>>>,
    program: Option<&Download>,
) -> Result<Outcome> {
    let mut found = look(clone, running, wait, &takes).await?;
    // Needs no seat: nothing is compiled. The clone's lock is held meanwhile.
    if let (Look::Build { head, .. }, Some(program)) = (&found, program)
        && let Some(taken) = take_program(program, clone, exe, running, &takes, head).await?
    {
        return Ok(taken);
    }
    // Given back when this returns, whatever the second look finds.
    let mut held = None;
    if let (Look::Build { .. }, Some(seat)) = (&found, seat) {
        drop(found);
        held = seat.await?;
        found = look(clone, running, wait, &takes).await?;
    }
    match found {
        Look::Done(outcome) => Ok(outcome),
        Look::Build {
            _lock,
            head,
            own,
            release,
        } => {
            let token = held.as_ref().map(|h| h.seat.token().to_string());
            let build = install(clone, exe, head, own, release, token.as_deref());
            let Some(held) = &held else {
                return build.await;
            };
            // Dropped, the build's process group goes with it (`kill::limited`).
            tokio::select! {
                done = build => done,
                () = held.given_way() => bail!(
                    "{NO_QUIET}: memory ran short beside another job, so the build was ended"
                ),
            }
        }
    }
}

/// What a look at the clone found: nothing to build, or what to, with the clone's lock.
enum Look {
    Done(Outcome),
    Build {
        _lock: Lock,
        head: String,
        /// Built in a tree of the update's own: the clone is past it.
        own: bool,
        release: Option<String>,
    },
}

async fn look(clone: &Path, running: Option<&str>, wait: Duration, takes: &Takes) -> Result<Look> {
    // First: the checks below must hold while this update pulls. Another host of this machine
    // may be building in the same clone: wait for it rather than fail, or this host would
    // answer `failed` and, with nothing left to ask for, stay on the old binary.
    let _lock = lock_for(clone, wait).await?;
    let branch = git_in(clone, &["symbolic-ref", "--short", "HEAD"], GIT)
        .await
        .map_err(|e| {
            if format!("{e:#}").contains("not a symbolic ref") {
                anyhow!("{} is not on a branch", clone.display())
            } else {
                e
            }
        })?;
    if branch != "main" {
        bail!(
            "{} is on {branch}, not main: check main out there to update",
            clone.display()
        );
    }
    if !git_in(
        clone,
        &["status", "--porcelain", "--untracked-files=no"],
        GIT,
    )
    .await?
    .is_empty()
    {
        bail!(
            "{} has uncommitted changes: commit or remove them to update",
            clone.display()
        );
    }
    fetch_main(clone).await?;
    let mut target = git_in(clone, &["rev-parse", "origin/main"], GIT).await?;
    // Whether the target is something else than "as far as `origin/main` goes".
    let mut picks = match takes {
        Takes::Head => false,
        // Commits that change nothing the binary is built from need no build, so no published one.
        Takes::Published => match running {
            Some(running) => binary_change(clone, running, &target).await,
            None => true,
        },
        Takes::Release { .. } | Takes::Held { .. } => true,
    };
    // The version the build is told, when it is a release's.
    let mut release = None;
    if picks {
        target = match takes {
            Takes::Held { hold, built } => {
                release = Some(hold.release.clone());
                held_commit(clone, hold, *built).await?
            }
            Takes::Release { built } => match newest_release(clone, running, *built).await? {
                Some((version, commit)) => {
                    release = Some(version);
                    commit
                }
                // Nothing to take, and nothing to go back to.
                None => match running {
                    Some(running) => return Ok(Look::Done(Outcome::Current(running.to_string()))),
                    None => bail!("origin has no release of a commit of main to take"),
                },
            },
            _ => match newest_published(clone, running).await? {
                Some(commit) => commit,
                // Nothing newer is no refusal (#2507).
                None => match running {
                    Some(running) if at_published(clone, running).await? => {
                        return Ok(Look::Done(Outcome::Current(running.to_string())));
                    }
                    _ => bail!(
                        "CI has published no build of a commit of main after {}: a macOS host takes only such a commit",
                        short(running)
                    ),
                },
            },
        };
    }
    if *takes == Takes::Head {
        match proved(clone, running).await? {
            Proof::Unmarked => {}
            Proof::Newest(commit) => (target, picks) = (commit, true),
            // Stays, unless what is ahead leaves the binary as it is.
            Proof::Nothing => {
                let same = match running {
                    Some(running) => !binary_change(clone, running, &target).await,
                    None => false,
                };
                if !same {
                    bail!("{}", held(running));
                }
            }
        }
    }
    git_in(clone, &["merge", "--ff-only", &target], GIT).await?;
    let mut head = git_in(clone, &["rev-parse", "HEAD"], GIT).await?;
    // The build is of the clone's HEAD, which someone may have moved further, by hand.
    let mut own = false;
    if matches!(takes, Takes::Held { .. }) {
        // Exactly the held commit: a person asked for it, so nothing in the clone speaks
        // against it.
        if head != target {
            (head, own) = (target, true);
        }
    } else if picks && binary_change(clone, &target, &head).await {
        // Pulled along `origin/main` and nothing else: the running commit decides (#1993). A
        // commit of the clone's own may be a person holding this host back.
        let pulled = running.is_some()
            && ancestor(clone, &target, &head).await?
            && ancestor(clone, &head, "origin/main").await?;
        if !pulled {
            bail!(
                "{} is at {}, past {}, {}, with commits origin/main does not have: it updates once they are off main",
                clone.display(),
                short(Some(&head)),
                short(Some(&target)),
                takes.newest()
            );
        }
        (head, own) = (target, true);
    }
    if running == Some(head.as_str()) {
        return Ok(Look::Done(Outcome::Current(head)));
    }
    if let Some(running) = running
        && !binary_change(clone, running, &head).await
    {
        return Ok(Look::Done(Outcome::Skipped {
            running: running.to_string(),
            target: head,
        }));
    }
    Ok(Look::Build {
        _lock,
        head,
        own,
        release,
    })
}

async fn install(
    clone: &Path,
    exe: &Path,
    head: String,
    own: bool,
    release: Option<String>,
    token: Option<&str>,
) -> Result<Outcome> {
    let dir = exe.parent().context("the binary has no directory")?;
    // Built beside the binary, so the rename is atomic. Overwriting it in place kills the running
    // process on macOS (code signing).
    let root = dir.join(format!(".agent-fleet-update-{}", std::process::id()));
    clean(&root);
    // A supervised daemon's PATH may lack cargo; `cargo install` puts binaries next to it.
    let cargo = Some(dir.join("cargo"))
        .filter(|c| c.exists())
        .unwrap_or_else(|| PathBuf::from("cargo"));
    let built = build(
        &cargo,
        clone,
        &root,
        own.then_some(head.as_str()),
        release.as_deref(),
        token,
    )
    .await;
    let new = root.join("bin/agent-fleet");
    let built = match built {
        Ok(()) => reports(&new, &head).await,
        err => err,
    };
    // The new binary has proved nothing past `--version` yet: the old one stays reachable.
    let done = built.and_then(|()| swap(exe, &new));
    clean(&root);
    done?;
    Ok(Outcome::Replaced(head))
}

/// `cargo install` into `root`: of the clone as it stands, or, with `own`, of that commit in a
/// tree of the update's own under `root`. `release` is the version it is to carry.
async fn build(
    cargo: &Path,
    clone: &Path,
    root: &Path,
    own: Option<&str>,
    release: Option<&str>,
    token: Option<&str>,
) -> Result<()> {
    // Below the person's own programs, as a heavy job runs (#2367).
    let lower = crate::fleet_config::lowers();
    let mut build =
        tokio::process::Command::from(crate::platform::class_command(cargo.as_os_str(), lower));
    // A `run --heavy` inside the build must not queue behind the build.
    if let Some(token) = token {
        build.env(heavy::ENV, token);
    }
    match release {
        Some(version) => build.env("AGENT_FLEET_RELEASE", version),
        None => build.env_remove("AGENT_FLEET_RELEASE"),
    };
    let src = match own {
        Some(commit) => {
            let src = own_tree(clone, root, commit).await?;
            // Its own target too: two source trees in one can reuse each other's builds (#590).
            build
                .env("AGENT_FLEET_CLONE", clone)
                .arg("install")
                .arg("--target-dir")
                .arg(root.join("target"));
            src
        }
        None => {
            build.arg("install");
            clone.to_path_buf()
        }
    };
    // In the source: rustup picks the toolchain by the current directory, and the clone pins it.
    // Not the whole machine (#1370): a job may run beside this one.
    build
        .env("CARGO_BUILD_JOBS", "4")
        .current_dir(&src)
        .args(["--locked", "--path"])
        .arg(&src)
        .arg("--root")
        .arg(root);
    let out = limited(build, BUILD)
        .await
        .with_context(|| format!("run {}", cargo.display()))?;
    if !out.status.success() {
        bail!(
            "cargo install: {}",
            tail(String::from_utf8_lossy(&out.stderr).trim())
        );
    }
    Ok(())
}

/// A checkout of `commit` in `root`, borrowing the clone's objects: the clone itself (its branch,
/// files and list of worktrees) is left alone. It goes with `root` (`clean`, `sweep`).
async fn own_tree(clone: &Path, root: &Path, commit: &str) -> Result<PathBuf> {
    let reads = ["grep", "-q", "-F", NAMES_ITS_CLONE, commit, "--", "src"];
    if git_in(clone, &reads, GIT).await.is_err() {
        bail!(
            "{} is past {}, which cannot be built from a tree apart: it updates once there is a commit to take at or after the clone's",
            clone.display(),
            short(Some(commit))
        );
    }
    let src = root.join("src");
    let (from, to) = (clone.to_string_lossy(), src.to_string_lossy());
    git_in(
        clone,
        &["clone", "--quiet", "--shared", "--no-checkout", &from, &to],
        GIT,
    )
    .await?;
    git_in(&src, &["checkout", "--quiet", "--detach", commit], GIT).await?;
    Ok(src)
}

/// Fails unless the build at `new` runs and its `--version` names `head`: a build of anything
/// else, or one that does not start, never replaces the binary.
async fn reports(new: &Path, head: &str) -> Result<()> {
    let mut c = tokio::process::Command::new(new);
    c.arg("--version");
    let out = limited(c, GIT)
        .await
        .with_context(|| format!("run {} --version", new.display()))?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || !said.split_whitespace().any(|w| w == head) {
        bail!(
            "the build reports {:?}, not {head}; the old binary is kept",
            said.trim()
        );
    }
    guards(new).await
}

/// The time a new build's guard has for one harmless call.
const GUARD: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });

/// Fails unless the guard of the build at `new` lets a harmless command pass: every agent asks it
/// before each Bash, and one that fails refuses them all. It runs in an empty home and is told of
/// no hub, token or pane, so nothing of it reaches the fleet.
async fn guards(new: &Path) -> Result<()> {
    use std::io::{Seek, Write};
    let home = tempfile::tempdir().context("a folder for the build's guard")?;
    let mut call = tempfile::tempfile().context("a call for the build's guard")?;
    call.write_all(br#"{"tool_name":"Bash","tool_input":{"command":"ls"}}"#)?;
    call.rewind()?;
    let mut c = tokio::process::Command::new(new);
    c.args(["hook", "bash"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(home.path());
    for key in [
        "HOME",
        "AGENT_FLEET_HOME",
        "AGENT_FLEET_CONFIG_DIR",
        "TMPDIR",
    ] {
        c.env(key, home.path());
    }
    let out = crate::kill::limited_fed(c, call.into(), GUARD)
        .await
        .context("the build's guard gave no answer; the old binary is kept")?;
    if !out.status.success() {
        bail!(
            "the build's guard failed on `ls` ({}): {}; the old binary is kept",
            out.status,
            tail(&String::from_utf8_lossy(&out.stderr)).trim()
        );
    }
    Ok(())
}

/// Removes a build directory; a leftover is logged, `sweep` retries it later.
fn clean(root: &Path) {
    if let Err(e) = std::fs::remove_dir_all(root)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("agent-fleet host: update: remove {}: {e}", root.display());
    }
}

/// Makes `prev` the old binary: a hard link (else a copy) under a temporary name, renamed over
/// the old `prev` only once whole, so a failed copy leaves the previous rollback copy intact.
fn keep_prev(exe: &Path, prev: &Path, link: bool) -> Result<()> {
    let tmp = prev.with_file_name(format!(
        "{}.tmp-{}",
        prev.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let made = if link {
        std::fs::hard_link(exe, &tmp).or_else(|_| std::fs::copy(exe, &tmp).map(|_| ()))
    } else {
        std::fs::copy(exe, &tmp).map(|_| ())
    };
    let done = made.and_then(|()| std::fs::rename(&tmp, prev));
    // Renaming a link onto a link of the same file does nothing and leaves `tmp` behind.
    let _ = std::fs::remove_file(&tmp);
    done.map_err(|e| anyhow!("keep the old binary as {}: {e}", prev.display()))
}

/// The requests that ask `me` (or every host) and it has not answered: still fresh enough to
/// run, or — however old — whose `target` is the commit `running` already is, which want only
/// the `current` answer (a restarted host proves its update took without pulling again).
/// The request id is the attempt id.
fn pending_for(
    s: &State,
    me: &str,
    now: chrono::DateTime<Utc>,
    running: Option<&str>,
) -> Vec<Pending> {
    let mut v: Vec<_> = s
        .updates
        .iter()
        .filter(|(_, u)| {
            u.host.as_deref().is_none_or(|h| h == me)
                && !u.results.contains_key(me)
                && (now - u.since < REQUEST_MAX_AGE
                    || u.target.as_deref().is_some_and(|t| Some(t) == running))
        })
        .map(|(id, u)| Pending {
            id: id.clone(),
            since: u.since,
            target: u.target.clone(),
        })
        .collect();
    // Newest first: the freshest attempt supersedes and is answered before any revived stale.
    v.sort_by_key(|p| std::cmp::Reverse(p.since));
    v
}

/// A request this host owes an answer to: its id, its time, and the `origin/main` commit it
/// named, when it named one.
#[derive(Debug, Clone, PartialEq)]
struct Pending {
    id: String,
    since: chrono::DateTime<Utc>,
    target: Option<String>,
}

/// Why `host` must not be restarted now (#1285): a merge asked of it that it has not answered,
/// for as long as its asker waits for the answer.
pub(crate) fn merge_under_way(s: &State, host: &str, now: chrono::DateTime<Utc>) -> Option<String> {
    s.merges
        .values()
        .find(|m| {
            // As `merge::serve::due`: a `since` ahead of this clock is fresh.
            let fresh = now < m.since
                || (now - m.since)
                    .to_std()
                    .is_ok_and(|age| age <= crate::merge::WAIT);
            m.request.host == host && m.result.is_none() && fresh
        })
        .map(|m| {
            format!(
                "a merge of {}#{} is under way",
                m.request.repo, m.request.pr
            )
        })
}

/// The tells `Io::unrung` counts: those due to ring now, on this host. One that rests holds
/// nothing: a status line, an expired one, one to an agent stopped on its account, a quiet one
/// that waits for others (`quiet`, `[tells] quiet_to_leads`) and one that waits for the
/// coordinator's next digest (`window`).
fn unrung_on(
    s: &State,
    host: &str,
    now: chrono::DateTime<Utc>,
    quiet: bool,
    window: chrono::Duration,
) -> usize {
    let digest = s.tell_digest(host, now, window, &|_| false);
    // With a digest to write now, all it holds is due.
    let resting = match digest.digest {
        Some(_) => Default::default(),
        None => digest.held,
    };
    let here = |to: &str| {
        s.recipient(to)
            .filter(|to| !s.stopped_on_account(to))
            .and_then(|a| s.agents.get(a))
            .is_some_and(|a| a.host == host)
    };
    s.msgs()
        .iter()
        .filter(|(id, m)| {
            !m.silent()
                && !m.expired(now)
                && !resting.contains(*id)
                && !(quiet && s.held_quiet(id, now))
                && here(&m.to)
        })
        .count()
}

/// The messages that tell the root coordinator a restart cut work off.
fn drain_warnings(s: &State, text: &str) -> Vec<MsgSent> {
    crate::watch::recipients(s, None)
        .into_iter()
        .map(|to| MsgSent {
            to,
            kind: "UPDATE".into(),
            reference: "update-drain".into(),
            text: text.to_string(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        })
        .collect()
}

/// What `settled` reads of this host's answer to a request: one that got no seat in the heavy
/// queue, met a hold, or got no answer about a program, reads as never answered: it is asked
/// again and is no failed try.
fn answered_ok(r: Option<&HostUpdate>, target: &str) -> Option<bool> {
    let r = r.filter(|r| {
        !r.error().is_some_and(|e| {
            e.starts_with(NO_SEAT)
                || e.starts_with(HELD)
                || e.starts_with(PINNED)
                || e.starts_with(NOT_FETCHED)
        })
    })?;
    // A downloaded program may be of an older commit: the one asked for is still to take.
    if matches!(r, HostUpdate::Updated { commit: Some(commit) } if commit != target) {
        return None;
    }
    Some(r.ok() || r.error().is_some_and(|e| e.starts_with(BAD_PROGRAM)))
}

/// [`settled`] for `target` from the fold. A request for it counts only when no later one, for
/// something else, was answered ok: the host went elsewhere since (a hold took it back), and what
/// it once answered of `target` says nothing now.
fn settled_for(s: &State, me: &str, target: &str) -> bool {
    let mine = || {
        s.updates
            .values()
            .filter(|u| u.host.as_deref().is_none_or(|h| h == me))
    };
    let left = mine()
        .filter(|u| {
            u.target.as_deref() != Some(target)
                && u.results
                    .get(me)
                    .is_some_and(|r| r.ok() && r.commit() != Some(target))
        })
        .map(|u| u.since)
        .max();
    settled(
        mine()
            .filter(|u| u.target.as_deref() == Some(target) && left.is_none_or(|l| u.since > l))
            .map(|u| (u.since, answered_ok(u.results.get(me), target))),
    )
}

/// Whether nothing is left to ask for a target, from each request for it: its time and, when
/// this host answered, whether that answer was ok. The newest must be answered (else it went
/// stale or was lost), and ok, or the `UPDATE_TRIES`th failure.
fn settled(requests: impl Iterator<Item = (chrono::DateTime<Utc>, Option<bool>)>) -> bool {
    let (mut newest, mut failed) = (None, 0);
    for (since, ok) in requests {
        failed += usize::from(ok == Some(false));
        if newest.is_none_or(|(t, _)| since >= t) {
            newest = Some((since, ok));
        }
    }
    match newest {
        Some((_, Some(ok))) => ok || failed >= UPDATE_TRIES,
        _ => false,
    }
}

/// What a tick needs from its host, so the tick is testable with fakes.
trait Io {
    /// Requests not yet answered by this host, still fresh or already satisfied by `running`.
    /// `None` is a replica read error: it says nothing about the requests, so no local answer state may change on it.
    fn pending(&self) -> Option<Vec<Pending>>;
    /// Whether the requests for `target` that ask this host leave nothing to ask (`settled`):
    /// the fold's memory of what was already asked. `None` is a replica read error.
    fn settled(&self, target: &str) -> Option<bool>;
    /// Whether the answer was written.
    async fn publish(&self, id: &str, r: UpdateResult) -> bool;
    /// Writes an `update.requested` that asks this host only, for `target` when there is one;
    /// whether it was written.
    async fn ask(&self, target: Option<&str>) -> bool;
    /// Spawn or handoff work in flight that an exit would cut short.
    fn busy(&self) -> bool;
    /// What that work is.
    fn busy_work(&self) -> Vec<String>;
    /// The merge this host runs or is asked for: no update starts over it (#1285).
    async fn merging(&self) -> Option<String>;
    /// Any merge this host runs, a detached gate included.
    fn merge_runs(&self) -> Option<String>;
    /// `merge_runs`, or one asked of this host, or a gate or batch of another process here.
    async fn any_merge(&self) -> Option<String>;
    /// How many tells to agents of this host are not rung yet, without those that never ring by
    /// themselves.
    fn unrung(&self) -> usize;
    /// When this host last restarted into an update; the error says why that cannot be told.
    fn last_update(&self) -> Result<Option<chrono::DateTime<Utc>>, String>;
    /// This host restarts into an update now.
    fn updated(&self);
    /// Seconds this process's own start was silent (`host_start::Start::fold`).
    fn start_fold(&self) -> Option<f64>;
    fn now(&self) -> chrono::DateTime<Utc> {
        Utc::now()
    }
    /// The commit the due update is for, for a merge that waits for it to name.
    fn due_for(&self, _target: Option<&str>) {}
    /// Says whether a due update goes before new merge gates (#1468).
    async fn order(&self, event: OrderEvent);
    /// The new program at `exe` folds the log and saves its state while this host still serves
    /// (#3019). Whatever goes wrong with it, the update goes on.
    async fn fold_ahead(&self, exe: &Path);
    /// The new binary is in place: from here to the restart no new merge gate starts.
    async fn installed(&self);
    /// The merge this host runs now: a restart waits for it.
    async fn gate_running(&self) -> Option<String>;
    /// A gate of a process that is not this host's (a batch or a merge run in a pane): only a
    /// build and the restart after it wait for it (#2374), a download for neither.
    async fn outside_gate(&self) -> Option<String>;
    /// The machine's heavy queue, when it has one.
    fn queue(&self) -> Option<Queue>;
    /// What stands in this host's update for `doctor` to say; `None` clears it.
    fn says(&self, _line: Option<String>) {}
    /// Why the machine is too loaded to build and restart now: `None` when it is not (#1245).
    fn overloaded(&self) -> Option<String>;
    /// Tells the root coordinator.
    async fn warn(&self, text: String);
    /// One line for the host's log.
    fn note(&self, line: String);
    /// One way: no new such work starts, until the process exits. `for_commit` names the binary
    /// the drain is for; the move is refused once the host already left `Serving`. False: a
    /// merge started since the last look and nothing changed; `over_merge` drains regardless.
    fn drain(&self, for_commit: String, until: tokio::time::Instant, over_merge: bool) -> bool;
    /// To each page that types here, before the exit (#2879).
    async fn last_word(&self);
    fn exit(&self, code: i32);
}

struct HostIo(Arc<Host>);

/// How long the new program may read the log ahead. What it had saved by then still counts.
pub(crate) const FOLD_AHEAD_MAX: Duration = Duration::from_secs(15 * 60);

/// By the machine's own rule for heavy jobs, or without one by the fleet's floor.
fn memory_short(m: &heavy::Measure, rule: Option<&heavy::Rule>) -> bool {
    match rule {
        Some(rule) => m.under_floor(rule),
        None => m
            .memory_free
            .is_some_and(|f| f < crate::state::Limits::default().min_memory_free),
    }
}

/// `exe` with the arguments of this host and `--check`: the same data dir, nothing started.
fn check_command(
    exe: &Path,
    args: impl Iterator<Item = std::ffi::OsString>,
    lower: bool,
) -> tokio::process::Command {
    let mut c = crate::platform::class_command(exe.as_os_str(), lower);
    c.args(args).arg("--check");
    c.into()
}

/// Runs `c` for at most `limit`, then ends its group; the line for the log. An older program does
/// not know `--check` and says so here.
async fn folded_ahead(c: tokio::process::Command, limit: Duration) -> String {
    let begun = std::time::Instant::now();
    let done = probe(c, limit).await;
    let took = begun.elapsed().as_secs();
    match done {
        Ok(()) => format!("update: the new program read the log ahead in {took} s"),
        // The start says itself how much was left and how long it took.
        Err(Refusal::Definite(why) | Refusal::Retry(why)) => format!(
            "update: the log was not wholly read ahead ({took} s), the start reads the rest itself: {}",
            error_first(&why)
        ),
    }
}

/// `said` from its `Error:` line on, and what came before it after that: the first line is the one
/// a search of the log shows.
fn error_first(said: &str) -> String {
    let lines: Vec<&str> = said.lines().collect();
    let at = lines.iter().position(|l| l.starts_with("Error: "));
    let (before, error) = lines.split_at(at.unwrap_or(0));
    [error, before].concat().join("\n")
}

impl Io for HostIo {
    fn says(&self, line: Option<String>) {
        self.0.update_says(line);
    }

    fn due_for(&self, target: Option<&str>) {
        *self.0.update_target.lock().unwrap() = target.map(str::to_string);
    }

    /// Where a build goes behind every job, no merge gate waits for an update either.
    async fn order(&self, event: OrderEvent) {
        if matches!(event, OrderEvent::Due { .. })
            && self.queue().is_some_and(|q| q.rule.builds_last())
        {
            return;
        }
        self.0.order(event).await;
    }

    async fn fold_ahead(&self, exe: &Path) {
        let rule = self.queue().map(|q| q.rule);
        let cfg = &self.0.cfg;
        let short = crate::files::short_of_disk(crate::sweep::real_fs, &cfg.data_dir, 0);
        let why = if short {
            Some("the disk is short")
        } else if memory_short(&heavy::measure(), rule.as_ref()) {
            Some("memory is short")
        } else {
            None
        };
        if let Some(why) = why {
            self.note(format!("update: the log is not read ahead: {why}"));
            return;
        }
        let lower = crate::fleet_config::lowers();
        let c = check_command(exe, std::env::args_os().skip(1), lower);
        self.note(folded_ahead(c, FOLD_AHEAD_MAX).await);
        // What a child that was ended left half written.
        crate::checkpoint::host::sweep(&cfg.replica);
    }

    /// Also where builds go last, whose `order` held nothing while this one waited and built
    /// (#2651). A hold that runs already is left as it is.
    async fn installed(&self) {
        let at = tokio::time::Instant::now();
        self.0.order(OrderEvent::Due { at }).await;
    }

    /// Read each time, as `run --heavy` does; its place on disk is the one the host took at
    /// its start.
    fn queue(&self) -> Option<Queue> {
        let root = self.0.cfg.heavy_root.clone()?;
        let dir = crate::fleet_config::machine_dir(crate::client::DEFAULT_INSTANCE)?;
        let rule = crate::fleet_config::heavy_config(&dir).unwrap_or_else(|e| {
            eprintln!("agent-fleet host: update: builds outside the heavy queue: {e:#}");
            None
        })?;
        Some(Queue {
            root,
            rule,
            measure: Arc::new(heavy::measure),
            poll: Duration::from_secs(5),
            wait: SEAT_WAIT,
        })
    }

    fn overloaded(&self) -> Option<String> {
        overload(
            &crate::stats::machine_usage(),
            crate::fleet_config::DEFAULT_MAX_LOAD_PER_CORE,
        )
    }

    async fn merging(&self) -> Option<String> {
        if let Some(running) = self.gate_running().await {
            return Some(running);
        }
        // Merges asked for wait behind the update at their gate, and where a gate outlives the
        // host, an unanswered request is taken up again (#1412): the restarted host runs them.
        if self.0.holds_merges() || crate::job::can_survive().await {
            return None;
        }
        let v = self.0.view().ok()?;
        merge_under_way(&v.state, &self.0.cfg.host, Utc::now())
    }

    fn merge_runs(&self) -> Option<String> {
        let mut work = self.0.busy_work().into_iter();
        if let Some(w) = work.find(|w| w.starts_with(crate::run_mode::MERGE_WORK)) {
            return Some(format!("the {w} is under way"));
        }
        // One that outlived a restart, before its merge is taken up again.
        (!crate::job::surviving(&self.0.cfg.data_dir).is_empty())
            .then(|| "a merge gate is running".to_string())
    }

    async fn any_merge(&self) -> Option<String> {
        if let Some(running) = self.merge_runs() {
            return Some(running);
        }
        if let Ok(v) = self.0.view()
            && let Some(asked) = merge_under_way(&v.state, &self.0.cfg.host, Utc::now())
        {
            return Some(asked);
        }
        for (repo, checkout) in self.0.cfg.checkouts_now().ok()? {
            if crate::merge::gate_running(&checkout).await {
                return Some(format!("a merge gate of {repo} is running"));
            }
            if crate::merge::stack::batch_running(&checkout).await {
                return Some(format!("a merge batch of {repo} is running"));
            }
        }
        None
    }

    fn unrung(&self) -> usize {
        let dir = self.0.cfg.config_dir.as_deref();
        // As the delivery loop reads them.
        let window = dir
            .and_then(|d| crate::fleet_config::tell_digest_sec(d).ok())
            .unwrap_or(crate::fleet_config::DEFAULT_TELL_DIGEST_SEC);
        let quiet = crate::fleet_config::tells_quiet(dir);
        let window = chrono::Duration::seconds(window as i64);
        self.0.view().map_or(0, |v| {
            unrung_on(&v.state, &self.0.cfg.host, Utc::now(), quiet, window)
        })
    }

    fn last_update(&self) -> Result<Option<chrono::DateTime<Utc>>, String> {
        hold::read(&self.0.cfg.data_dir, Utc::now())
    }

    fn updated(&self) {
        if let Err(e) = hold::write(&self.0.cfg.data_dir, Utc::now()) {
            eprintln!("agent-fleet host: update: its time is not kept: {e}");
        }
    }

    fn start_fold(&self) -> Option<f64> {
        self.0.start.fold()
    }

    async fn gate_running(&self) -> Option<String> {
        // The guard `merge::serve` holds.
        let mut asked = self.0.unparked_work().into_iter();
        let w = asked.find(|w| w.starts_with(crate::run_mode::MERGE_WORK))?;
        Some(format!("the {w} is under way"))
    }

    async fn outside_gate(&self) -> Option<String> {
        let apart = crate::job::surviving(&self.0.cfg.data_dir);
        for (repo, checkout) in self.0.cfg.checkouts_now().ok()? {
            let here = checkout.canonicalize().unwrap_or_else(|_| checkout.clone());
            if !apart.contains(&here) && crate::merge::gate_running(&checkout).await {
                return Some(format!("a merge gate of {repo} is running"));
            }
        }
        None
    }

    fn pending(&self) -> Option<Vec<Pending>> {
        match self.0.view() {
            Ok(v) => Some(pending_for(&v.state, &self.0.cfg.host, Utc::now(), COMMIT)),
            Err(err) => {
                eprintln!("agent-fleet host: replica: {err}");
                None
            }
        }
    }

    fn settled(&self, target: &str) -> Option<bool> {
        match self.0.view() {
            Ok(v) => Some(settled_for(&v.state, &self.0.cfg.host, target)),
            Err(err) => {
                eprintln!("agent-fleet host: replica: {err}");
                None
            }
        }
    }

    async fn publish(&self, id: &str, r: UpdateResult) -> bool {
        self.0
            .publish(self.0.presence(Known::UpdateResult(r)).re(id))
            .await
    }

    async fn ask(&self, target: Option<&str>) -> bool {
        let body = Known::UpdateRequested(UpdateRequested {
            host: Some(self.0.cfg.host.clone()),
            target: target.map(String::from),
        });
        self.0.publish(self.0.presence(body)).await
    }

    fn busy(&self) -> bool {
        self.0.is_busy() && !self.0.unparked_work().is_empty()
    }

    fn busy_work(&self) -> Vec<String> {
        self.0.unparked_work()
    }

    fn note(&self, line: String) {
        eprintln!("agent-fleet host: {line}");
    }

    async fn warn(&self, text: String) {
        let view = match self.0.view() {
            Ok(v) => v,
            Err(e) => {
                eprintln!("agent-fleet host: update: cannot tell the coordinator: {e:#}");
                return;
            }
        };
        let msgs = drain_warnings(&view.state, &text);
        if msgs.is_empty() {
            eprintln!("agent-fleet host: update: no root coordinator to tell");
        }
        for m in msgs {
            self.0.publish(self.0.presence(Known::MsgSent(m))).await;
        }
    }

    fn drain(&self, for_commit: String, until: tokio::time::Instant, over_merge: bool) -> bool {
        if !over_merge {
            return self.0.drain_unless_merging(for_commit, until);
        }
        self.0.drain(for_commit, until);
        true
    }

    async fn last_word(&self) {
        crate::pane_keeper::last_word().await;
    }

    fn exit(&self, code: i32) {
        self.0.finish_draining();
        crate::daemon_log::exit(code)
    }
}

/// One host's state for one update request. The request id is the attempt id; every move goes
/// through `next`, so a repeated scan cannot run it twice and a late publish cannot rewrite it.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    Pending,
    Updating {
        since: chrono::DateTime<Utc>,
    },
    Answer {
        result: UpdateResult,
        written: bool,
    },
    Draining {
        until: tokio::time::Instant,
        result: UpdateResult,
    },
    Exiting,
}

#[derive(Debug, Clone, PartialEq)]
enum StepEvent {
    Start {
        since: chrono::DateTime<Utc>,
    },
    Finished {
        result: UpdateResult,
    },
    Replaced {
        result: UpdateResult,
        until: tokio::time::Instant,
    },
    Published,
    Exit,
}

impl Step {
    /// The one transition table. A refused move changes nothing; side effects happen only after
    /// the caller has applied the move it names.
    fn next(&self, event: StepEvent) -> Option<Self> {
        match (self, event) {
            (Self::Pending, StepEvent::Start { since }) => Some(Self::Updating { since }),
            (Self::Updating { .. }, StepEvent::Finished { result }) => Some(Self::Answer {
                result,
                written: false,
            }),
            (Self::Updating { .. }, StepEvent::Replaced { result, until }) => {
                Some(Self::Draining { result, until })
            }
            (
                Self::Answer {
                    result,
                    written: false,
                },
                StepEvent::Published,
            ) => Some(Self::Answer {
                result: result.clone(),
                written: true,
            }),
            (Self::Draining { .. }, StepEvent::Exit) => Some(Self::Exiting),
            _ => None,
        }
    }
}

/// The process-local state of every request this process has started or answered.
#[derive(Default)]
struct HostUpdates {
    steps: BTreeMap<String, Step>,
    /// The requests already logged as held back by a merge: once each, not once a tick.
    held: std::collections::BTreeSet<String>,
}

impl HostUpdates {
    /// Apply `event` to `id` through the table. An absent entry is the input state `Pending`.
    /// Returns whether the move was legal.
    fn apply(&mut self, id: &str, event: StepEvent) -> bool {
        let from = self.steps.get(id).cloned().unwrap_or(Step::Pending);
        let Some(to) = from.next(event) else {
            return false;
        };
        self.steps.insert(id.to_string(), to);
        true
    }

    fn started(&self, id: &str) -> bool {
        self.steps.contains_key(id)
    }

    fn unwritten(&self) -> Vec<(String, UpdateResult)> {
        self.steps
            .iter()
            .filter_map(|(id, step)| match step {
                Step::Answer {
                    result,
                    written: false,
                } => Some((id.clone(), result.clone())),
                _ => None,
            })
            .collect()
    }
}

/// The timer's memory. What it asked for is not kept here: the fold holds each request's
/// `target` and this host's answer, so the memory survives a restart.
#[derive(Default)]
struct Timer {
    last: Option<tokio::time::Instant>,
    /// Since when the fetch has found `origin/main` ahead of this binary's commit; `host.health`
    /// reports it, so `doctor` sees a fleet that agrees on an old commit.
    behind_since: Option<chrono::DateTime<Utc>>,
    /// Since when there has been a commit to take. The same as `behind_since`, except on a host
    /// that takes only published ones.
    due_since: Option<chrono::DateTime<Utc>>,
    /// The last look found an update held by a merge or by tells: look again as soon as it ends.
    waiting: bool,
    /// When `wait_over` last looked for a merge.
    merges_at: Option<chrono::DateTime<Utc>>,
    /// What held the last look's update, said once.
    hold: Option<Hold>,
    /// The last look that found an update held by tells: no fault, so `behind_since` starts after.
    tells_at: Option<chrono::DateTime<Utc>>,
    /// The time of the last update cannot be told: said once.
    no_time: Option<String>,
    /// Since when nothing ahead is proved.
    held_since: Option<chrono::DateTime<Utc>>,
}

/// What a tick runs against.
struct Ctx<'a> {
    me: &'a str,
    /// Since when there has been a commit to take (`Timer::due_since`).
    due: Option<chrono::DateTime<Utc>>,
    clone: &'a Path,
    /// This binary's path; when it cannot be told, every request is answered with the error.
    exe: &'a Result<PathBuf>,
    running: Option<&'a str>,
    poll: Duration,
    drain_max: Duration,
    /// How long a running merge gate is waited out before the drain starts.
    gate_drain_max: Duration,
    /// How often the timer looks at `origin/main`.
    check_every: Duration,
    takes: Takes,
    /// Where a program made on GitHub is taken from, when this host takes one (#2374).
    program: Option<Download>,
}

/// The download of this machine's program, when one is published for it and `clone` is of the
/// repository that does (a fork's host builds its own). A Mac of `main` has none.
fn program_of(clone: &Path, takes: &Takes) -> Option<Download> {
    let asset = crate::platform::FACTS.download?;
    if *takes == Takes::Published {
        return None;
    }
    let ours = crate::fleet_config::slug_from_url(env!("CARGO_PKG_REPOSITORY"))?;
    crate::fleet_config::slug_of(clone).filter(|its| its.eq_ignore_ascii_case(&ours))?;
    Some(Download {
        gh: crate::forge::program().into(),
        web: "https://github.com".into(),
        api: "https://api.github.com".into(),
        slug: ours,
        asset,
        reads_clone: READS_CLONE.into(),
    })
}

fn refused(exe: &Path) -> HashSet<String> {
    let list = std::fs::read_to_string(exe.with_file_name(REFUSED_RECORD)).unwrap_or_default();
    list.lines().map(String::from).collect()
}

fn refuse(exe: &Path, commit: &str) {
    use std::io::Write;
    let record = exe.with_file_name(REFUSED_RECORD);
    let written = std::fs::File::options()
        .create(true)
        .append(true)
        .open(&record)
        .and_then(|mut f| writeln!(f, "{commit}"));
    if let Err(e) = written {
        eprintln!("agent-fleet host: update: write {}: {e}", record.display());
    }
}

/// What there is to download.
enum Found {
    Program(Source),
    /// The newest release's program was refused: nothing of that commit is taken.
    Refused(String),
    None,
}

/// The program to take after `running`: the newest release's, or the newest among the last few
/// commits of `main` that CI published one of. Only a commit of `main` is named, and none whose
/// program was refused.
async fn find_program(
    program: &Download,
    clone: &Path,
    running: Option<&str>,
    takes: &Takes,
    refused: &HashSet<String>,
) -> Result<Found> {
    let candidates = match takes {
        // `newest_release` passes over a tag that is not on `main`: nothing of it is fetched.
        // Only a program that finds its clone by `agent-fleet.clone` (#2625): an older one, taken
        // as a file, would find none and never update again. So an older release is built.
        Takes::Held { hold, built } => {
            let reads = ancestor(clone, &program.reads_clone, &hold.commit).await;
            match reads.unwrap_or(false) {
                true => {
                    let commit = held_commit(clone, hold, *built).await?;
                    vec![Source::of_release(&hold.release, &commit)]
                }
                false => Vec::new(),
            }
        }
        Takes::Release { built } => newest_release(clone, running, *built)
            .await?
            .map(|(version, commit)| Source::of_release(&version, &commit))
            .into_iter()
            .collect(),
        _ => {
            let published = tagged_commits(clone, "linux-").await?;
            main_commits(clone)
                .await?
                .lines()
                .take_while(|c| Some(*c) != running)
                .filter(|c| published.contains(*c))
                .take(PROGRAMS_ASKED)
                .map(Source::of_main)
                .collect::<Vec<_>>()
        }
    };
    for of in candidates {
        if refused.contains(&of.commit) {
            match takes {
                Takes::Release { .. } => return Ok(Found::Refused(of.commit)),
                _ => continue,
            }
        }
        // A held host goes back too, and `look` has seen that the commits differ.
        if !matches!(takes, Takes::Held { .. })
            && let Some(running) = running
            && !(ancestor(clone, running, &of.commit).await?
                && binary_change(clone, running, &of.commit).await)
        {
            continue;
        }
        if program.has(&of).await? {
            return Ok(Found::Program(of));
        }
    }
    Ok(Found::None)
}

/// Downloads and installs the program there is. `None`: none to take or nothing to check it with,
/// so the old way, a build. An error: GitHub did not answer (the next look tries again), or the
/// check failed; nothing is built either way.
async fn take_program(
    program: &Download,
    clone: &Path,
    exe: &Path,
    running: Option<&str>,
    takes: &Takes,
    head: &str,
) -> Result<Option<Outcome>> {
    if !program.usable().await {
        eprintln!("agent-fleet host: update: builds: this gh cannot check a downloaded program");
        return Ok(None);
    }
    let refused = refused(exe);
    let found = find_program(program, clone, running, takes, &refused).await;
    let before = |commit: &str| {
        anyhow!(
            "{REFUSED_BEFORE}: of {}; nothing is built for it, and `agent-fleet self-update` builds",
            short(Some(commit))
        )
    };
    // A held release with no answer about its program is built: the hold does not wait for one.
    let held = matches!(takes, Takes::Held { .. });
    let found = match found {
        Err(e) if held => {
            eprintln!("agent-fleet host: update: builds: {e:#}");
            return Ok(None);
        }
        found => found.map_err(|e| anyhow!("{NOT_FETCHED}: {e:#}"))?,
    };
    let of = match found {
        Found::Program(of) => of,
        Found::Refused(commit) => return Err(before(&commit)),
        Found::None if refused.contains(head) => return Err(before(head)),
        Found::None => return Ok(None),
    };
    let commit = of.commit.clone();
    let dir = exe.parent().context("the binary has no directory")?;
    let root = dir.join(format!(".agent-fleet-update-{}", std::process::id()));
    clean(&root);
    std::fs::create_dir_all(&root).with_context(|| format!("make {}", root.display()))?;
    let new = root.join(program.asset);
    let done = match program.fetch(&of, &new).await {
        Got::File => match reports_written(&new, &commit).await {
            // The record first: the program that replaces this one has no clone of its own.
            Ok(()) => record_clone(exe, clone)
                .and_then(|()| swap(exe, &new))
                .map(|()| Some(Outcome::Replaced(commit.clone()))),
            // Attested, and it does not run here: built, as before.
            Err(e) => {
                eprintln!("agent-fleet host: update: builds: {e:#}");
                Ok(None)
            }
        },
        Got::Missing(why) => {
            eprintln!("agent-fleet host: update: builds: {why}");
            Ok(None)
        }
        Got::Unreached(why) if held => {
            eprintln!("agent-fleet host: update: builds: {why}");
            Ok(None)
        }
        Got::Unreached(why) => Err(anyhow!("{NOT_FETCHED}: {why}")),
        Got::Bad(why) => {
            refuse(exe, &commit);
            Err(anyhow!(
                "{BAD_PROGRAM}: of {}, {why}. It was removed and nothing is built for it; `agent-fleet self-update` builds",
                short(Some(&commit))
            ))
        }
    };
    clean(&root);
    done
}

/// `reports` of a file this process just wrote: it is "busy" for as long as a child another thread
/// forked meanwhile still holds it open.
async fn reports_written(new: &Path, head: &str) -> Result<()> {
    for _ in 0..50 {
        match reports(new, head).await {
            Err(e) if format!("{e:#}").contains("Text file busy") => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            done => return done,
        }
    }
    reports(new, head).await
}

/// Puts `new` in place of `exe`, the old one kept as `<exe>.prev`.
fn swap(exe: &Path, new: &Path) -> Result<()> {
    let prev = exe.with_file_name(format!(
        "{}.prev",
        exe.file_name().unwrap_or_default().to_string_lossy()
    ));
    // No rollback copy, no update.
    keep_prev(exe, &prev, true)?;
    std::fs::rename(new, exe).with_context(|| format!("move the build to {}", exe.display()))
}

impl Timer {
    /// What `host.health` reports: a wait for CI's build is no fault until `PUBLISH_WAIT`.
    fn reported(&self, now: chrono::DateTime<Utc>) -> Option<chrono::DateTime<Utc>> {
        let due = self
            .due_since
            .map(|due| self.tells_at.map_or(due, |at| due.max(at)));
        due.or(self
            .behind_since
            .filter(|since| now - *since >= PUBLISH_WAIT))
    }
}

impl Timer {
    /// Whether `hold` keeps back the update due since `due`. The same one is said once.
    fn held_by<I: Io>(&mut self, io: &I, c: &Ctx<'_>, hold: Option<Hold>, target: &str) -> bool {
        let Some(hold) = hold else {
            self.hold = None;
            return false;
        };
        if !self.hold.as_ref().is_some_and(|h| h.like(&hold)) {
            io.note(format!(
                "update: {} is {}; not asking yet: {}",
                c.takes.newest(),
                short(Some(target)),
                hold.says(self.due_since.unwrap_or_else(|| io.now()))
            ));
        }
        self.hold = Some(hold);
        true
    }

    /// Whether what the last look waited for is over. Asked every few seconds, so what costs
    /// nothing goes first: the tells are in memory, a merge is looked for in every checkout.
    async fn wait_over<I: Io>(&mut self, io: &I, c: &Ctx<'_>) -> bool {
        if c.takes.bundled()
            && let Some(due) = self.due_since
        {
            let now = io.now();
            if Hold::work(due, now, None, io.unrung()).is_some() {
                return false;
            }
            // A clock set back counts as time gone by.
            let since = self.merges_at.map(|at| now - at);
            if since.is_some_and(|s| s >= chrono::Duration::zero() && s < MERGES_EVERY) {
                return false;
            }
            self.merges_at = Some(now);
            if Hold::work(due, now, io.any_merge().await, 0).is_some() {
                return false;
            }
        }
        io.merging().await.is_none()
    }
}

/// Sends an answer that is not written yet; whether it is now.
async fn send_again<I: Io>(io: &I, answer: Option<(&str, &UpdateResult)>, written: bool) -> bool {
    match answer {
        Some((id, result)) if !written => io.publish(id, result.clone()).await,
        _ => written,
    }
}

/// Before a restart into another binary: waits out a merge this host runs, and after a build
/// (`built`) a gate of another process too, before an update it asked itself for (`own`) a detached
/// one too, stops new work, and waits for the spawns and handoffs in flight. Each wait has its
/// bound. Meanwhile `answer` is sent until written; whether it is.
async fn let_work_end<I: Io>(
    io: &I,
    c: &Ctx<'_>,
    for_commit: String,
    answer: Option<(&str, &UpdateResult)>,
    mut written: bool,
    built: bool,
    own: bool,
) -> bool {
    io.installed().await;
    // A running gate is waited out while the host still serves, up to a bound in hours
    // (#1285); only then does the drain start.
    let bound = tokio::time::Instant::now() + c.gate_drain_max;
    let (mut said, mut over) = (false, false);
    let until = loop {
        let running = match io.gate_running().await {
            None if built => io.outside_gate().await,
            running => running,
        };
        let running = running.or_else(|| own.then(|| io.merge_runs()).flatten());
        if !over && let Some(why) = running {
            if tokio::time::Instant::now() >= bound {
                let text = format!(
                    "{}: an update restarts this host although {why}: it waited {} min.",
                    c.me,
                    c.gate_drain_max.as_secs() / 60
                );
                let said = crate::cmdline::unlogged(&text);
                eprintln!(
                    "agent-fleet host: {}: restarts although not idle: {said}",
                    c.me
                );
                io.warn(text).await;
                over = true;
                continue;
            }
            if !said {
                io.note(format!(
                    "update: the restart waits because {why}, at most {} min",
                    c.gate_drain_max.as_secs() / 60
                ));
                said = true;
            }
            written = send_again(io, answer, written).await;
            tokio::time::sleep(c.poll).await;
            continue;
        }
        let until = tokio::time::Instant::now() + c.drain_max;
        if io.drain(for_commit.clone(), until, over) {
            break until;
        }
        tokio::time::sleep(c.poll).await;
    };
    while io.busy() {
        written = send_again(io, answer, written).await;
        if tokio::time::Instant::now() >= until {
            let text = format!(
                "{}: an update restarts this host after {} min with work still running: {}. A spawn cut off by it is answered \"host restarted\" and must be re-requested.",
                c.me,
                c.drain_max.as_secs() / 60,
                io.busy_work().join(", ")
            );
            let said = crate::cmdline::unlogged(&text);
            eprintln!(
                "agent-fleet host: {}: restarts with work running: {said}",
                c.me
            );
            io.warn(text).await;
            break;
        }
        tokio::time::sleep(c.poll).await;
    }
    written
}

/// A Homebrew install's way to a new binary (#1834): it builds and writes nothing. Each request
/// is answered with the command to run, and once `brew upgrade` put a newer version at
/// `stable`, the host goes on to it as the hub does.
async fn follow_upgrades(host: Arc<Host>, stable: PathBuf) {
    let (me, io) = (host.cfg.host.clone(), HostIo(host.clone()));
    let started = crate::cmdline::running_exe()
        .ok()
        .and_then(|e| crate::follow::file_id(&e));
    let at = stable.clone();
    let (found, upgraded) = tokio::sync::oneshot::channel();
    let follow = crate::follow::follow_binary(
        stable,
        started,
        Duration::from_secs(5),
        Duration::from_secs(60),
        move || {
            let exe = at.clone();
            async move {
                let says = binary_says(&exe)
                    .await
                    .map_err(|e| Refusal::Retry(format!("{e:#}")))?;
                crate::follow::version_follows(crate::cmdline::VERSION, COMMIT, &says)
            }
        },
        move || {
            let _ = found.send(());
        },
    );
    let refuse = async {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            refuse_updates(&io, &me, COMMIT, crate::cmdline::HOMEBREW_UPDATE).await;
        }
    };
    tokio::select! {
        () = follow => {}
        () = refuse => {}
    }
    // Followed, or nothing to follow with: the sender is dropped only unsent.
    if upgraded.await.is_err() {
        return;
    }
    eprintln!("agent-fleet host: upgraded; restarting once spawns and handoffs in flight end");
    let exe = crate::cmdline::this_exe();
    let c = Ctx {
        me: &me,
        due: None,
        clone: &clone_dir(),
        exe: &exe,
        running: COMMIT,
        poll: DRAIN_POLL,
        drain_max: DRAIN_MAX,
        gate_drain_max: GATE_DRAIN_MAX,
        check_every: CHECK_EVERY,
        // Nothing is taken from here on.
        takes: Takes::here(UpdateConfig::default()),
        program: None,
    };
    if let Ok(exe) = &exe {
        io.fold_ahead(exe).await;
    }
    let_work_end(
        &io,
        &c,
        "a Homebrew upgrade".into(),
        None,
        false,
        true,
        false,
    )
    .await;
    crate::pane_keeper::last_word().await;
    restart(&host, exe)
}

/// Goes on to the binary at `exe` in the same process, so that a host no supervisor watches
/// (one started in a pane) stays up. A sealed host took its token from a keyring once: only its
/// supervisor's launcher can give it again, so it exits for that.
fn restart(host: &Host, exe: Result<PathBuf>) {
    use std::os::unix::process::CommandExt;
    host.finish_draining();
    if crate::hostseal::held().is_none() {
        match exe {
            Ok(exe) => {
                let mut c = crate::follow::restart_command(&exe);
                crate::daemon_log::hand_back(&mut c);
                let err = c.exec();
                eprintln!("agent-fleet host: cannot start {}: {err}", exe.display());
            }
            Err(e) => eprintln!("agent-fleet host: {e:#}"),
        }
    }
    crate::daemon_log::exit(RESTART_STATUS)
}

/// Executes each request this host has not answered and answers `update.result`. Once the binary
/// was replaced it stops new spawns and handoffs, waits (at most `drain_max`) for those in
/// flight, then exits with `RESTART_STATUS`. Every request moves through `HostUpdates`' one
/// transition table; an answer that was not written stays in `Answer{written:false}` until it is,
/// independent of replica hiccups and request age.
async fn tick<I: Io>(io: &I, c: &Ctx<'_>, updates: &mut HostUpdates) {
    let Some(pending) = io.pending() else {
        return;
    };
    // Answers that were not written are sent again as they are: the update is not run twice.
    for (id, result) in updates.unwritten() {
        if io.publish(&id, result).await {
            updates.apply(&id, StepEvent::Published);
        }
    }
    for p in pending {
        if updates.started(&p.id) {
            continue;
        }
        // Over a merge, no pull or build starts (#1285); the request is looked at again on
        // the next tick. One already satisfied is only answered.
        let satisfied = p.target.is_some() && p.target.as_deref() == c.running;
        if !satisfied {
            // From here to the restart no new gate starts (#1468), for at most
            // `run_mode::HOLD_MAX`. Before the look, so none starts between the two.
            let at = tokio::time::Instant::now();
            io.due_for(p.target.as_deref());
            io.order(OrderEvent::Due { at }).await;
            if let Some(why) = io.merging().await {
                if updates.held.insert(p.id.clone()) {
                    io.note(format!("update: request {} waits because {why}", p.id));
                }
                continue;
            }
        }
        if !updates.apply(&p.id, StepEvent::Start { since: p.since }) {
            continue;
        }
        // A request whose `target` is the commit this binary already runs is answered `current`
        // at any age: a stale request never starts an update, and a restarted host proves its
        // update took without pulling again.
        let built = AtomicBool::new(false);
        let done = match (p.target.as_deref(), c.exe) {
            (Some(target), _) if Some(target) == c.running => {
                Ok(Outcome::Current(target.to_string()))
            }
            // Asked to another commit while at the held one: said, not answered `current`.
            (Some(_), _) if c.takes.holds(c.running) => Err(anyhow!(c.takes.held_words())),
            (_, Ok(exe)) => {
                // Asked for only where something is compiled.
                let seat = async {
                    built.store(true, Ordering::SeqCst);
                    outside_gates_end(io, c).await?;
                    match io.queue() {
                        Some(q) => seat_in(io, q, c.clone, c.due).await.map(Some),
                        None => Ok(None),
                    }
                };
                let program = c.program.as_ref();
                let (seat, takes) = (Some(seat), c.takes.clone());
                update_seated(c.clone, exe, c.running, LOCK_WAIT, takes, seat, program).await
            }
            (_, Err(err)) => Err(anyhow!("cannot tell this binary's path: {err:#}")),
        };
        let (outcome, replaced) = match done {
            Ok(Outcome::Current(commit)) => {
                io.note(format!("update: already at {}", short(Some(&commit))));
                (UpdateOutcome::Current { commit }, false)
            }
            Ok(Outcome::Skipped { running, target }) => {
                io.note(format!(
                    "update: {} does not change the binary; still at {}",
                    short(Some(&target)),
                    short(Some(&running))
                ));
                (UpdateOutcome::Skipped { running, target }, false)
            }
            Ok(Outcome::Replaced(commit)) => {
                io.note(format!(
                            "update: built and installed {} (was {}); restarting once spawns and handoffs in flight end",
                            short(Some(&commit)),
                            short(c.running)
                        ));
                (UpdateOutcome::Replaced { commit }, true)
            }
            // The commit it still runs: a failure leaves it as it was.
            Err(err) => {
                let why = tail(&format!("{err:#}"));
                io.note(format!("update: failed: {why}"));
                if why.starts_with(BAD_PROGRAM) && !why.starts_with(REFUSED_BEFORE) {
                    io.warn(format!("{}: {why}", c.me)).await;
                }
                (
                    UpdateOutcome::Failed {
                        running: c.running.map(String::from),
                        error: why,
                    },
                    false,
                )
            }
        };
        let result = UpdateResult {
            host: c.me.to_string(),
            outcome,
        };
        let until = tokio::time::Instant::now() + c.drain_max;
        let event = if replaced {
            StepEvent::Replaced {
                result: result.clone(),
                until,
            }
        } else {
            StepEvent::Finished {
                result: result.clone(),
            }
        };
        updates.apply(&p.id, event);
        // It ended with no restart to come: merges go again.
        if !replaced && !satisfied {
            io.order(OrderEvent::Clear).await;
        }
        let written = io.publish(&p.id, result.clone()).await;
        if !replaced {
            if written {
                updates.apply(&p.id, StepEvent::Published);
            } else {
                eprintln!(
                    "agent-fleet host: update.result for {} not written; retrying",
                    p.id
                );
            }
            continue;
        }
        if !written {
            eprintln!(
                "agent-fleet host: update.result for {} not written; the restarted host answers it",
                p.id
            );
        }
        // A spawn cut off by the exit is answered "host restarted" and not run again.
        let for_commit = result.commit().unwrap_or_default().to_string();
        // Merge gates may start meanwhile: `let_work_end` holds them again and waits for one.
        if let Ok(exe) = c.exe {
            io.order(OrderEvent::Clear).await;
            io.fold_ahead(exe).await;
        }
        let answer = Some((p.id.as_str(), &result));
        let written = let_work_end(
            io,
            c,
            for_commit,
            answer,
            written,
            built.load(Ordering::SeqCst),
            c.takes.bundled() && p.target.is_some(),
        )
        .await;
        // The last try: a request older than `REQUEST_MAX_AGE` is not answered after the restart.
        if !written {
            io.publish(&p.id, result).await;
        }
        eprintln!("agent-fleet host: binary replaced; exiting for the supervisor to restart");
        updates.apply(&p.id, StepEvent::Exit);
        io.updated();
        io.last_word().await;
        io.exit(RESTART_STATUS);
        return;
    }
}

/// The tags of `origin` that match `pattern`, each with the commit it names. Read from the remote,
/// so that a deleted one no longer counts.
async fn remote_tags(clone: &Path, pattern: &str) -> Result<BTreeMap<String, String>> {
    let out = git_in(clone, &["ls-remote", "--tags", "origin", pattern], GIT).await?;
    let mut tags = BTreeMap::new();
    for (object, name) in out.lines().filter_map(|l| l.split_once("\trefs/tags/")) {
        // An annotated tag is listed twice: the `^{}` line, which follows, names its commit.
        let name = name.strip_suffix("^{}").unwrap_or(name);
        tags.insert(name.to_string(), object.to_string());
    }
    Ok(tags)
}

/// The commits with a published build: `publish` in CI releases each as `build-<commit>`, a tag on
/// that commit (a draft has none).
async fn built_commits(clone: &Path) -> Result<HashSet<String>> {
    tagged_commits(clone, "build-").await
}

/// The commits a tag `<prefix><commit>` of `origin` marks.
async fn tagged_commits(clone: &Path, prefix: &str) -> Result<HashSet<String>> {
    Ok(remote_tags(clone, &format!("refs/tags/{prefix}*"))
        .await?
        .into_iter()
        .filter(|(name, commit)| name.strip_prefix(prefix) == Some(commit.as_str()))
        .map(|(_, commit)| commit)
        .collect())
}

/// `origin/main`, its first parents, newest first.
async fn main_commits(clone: &Path) -> Result<String> {
    git_in(clone, &["rev-list", "--first-parent", "origin/main"], GIT).await
}

/// The newest commit of `origin/main` that has a published build and comes after `running`.
/// Whether `running` is the newest published commit of main, or one past it.
async fn at_published(clone: &Path, running: &str) -> Result<bool> {
    let built = built_commits(clone).await?;
    let main = main_commits(clone).await?;
    let Some(newest) = main.lines().find(|c| built.contains(*c)) else {
        return Ok(false);
    };
    Ok(running == newest || ancestor(clone, newest, running).await?)
}

async fn newest_published(clone: &Path, running: Option<&str>) -> Result<Option<String>> {
    let built = built_commits(clone).await?;
    let main = main_commits(clone).await?;
    let Some(newest) = main.lines().find(|c| built.contains(*c)) else {
        return Ok(None);
    };
    Ok(match running {
        Some(running) if running == newest || !ancestor(clone, running, newest).await? => None,
        _ => Some(newest.to_string()),
    })
}

/// The version and commit of the release with the highest version among those of `origin/main`
/// that come after `running`. A release is a tag named by a version, `0.1.2` or `v0.1.2`.
async fn newest_release(
    clone: &Path,
    running: Option<&str>,
    built: bool,
) -> Result<Option<(String, String)>> {
    let mut releases: Vec<_> = remote_tags(clone, "refs/tags/*")
        .await?
        .into_iter()
        .filter_map(|(name, commit)| Some((crate::version::triple(&name)?, commit)))
        .collect();
    releases.sort_by(|a, b| b.cmp(a));
    if built {
        let built = built_commits(clone).await?;
        releases.retain(|(_, commit)| built.contains(commit));
    }
    let main = main_commits(clone).await?;
    let main: HashSet<&str> = main.lines().collect();
    for ((a, b, c), commit) in releases {
        if !main.contains(commit.as_str()) || running == Some(commit.as_str()) {
            continue;
        }
        match running {
            Some(running) if !ancestor(clone, running, &commit).await? => {}
            _ => return Ok(Some((format!("{a}.{b}.{c}"), commit))),
        }
    }
    Ok(None)
}

/// The commit of a held release: the one the hold pins, where `origin` still has that release of
/// it on `origin/main`, with `built` with a published build.
async fn held_commit(clone: &Path, hold: &HeldRelease, built: bool) -> Result<String> {
    let wanted = crate::version::triple(&hold.release);
    let tagged = remote_tags(clone, "refs/tags/*")
        .await?
        .into_iter()
        .any(|(name, commit)| crate::version::triple(&name) == wanted && commit == hold.commit);
    let takeable = tagged
        && main_commits(clone).await?.lines().any(|c| c == hold.commit)
        && (!built || built_commits(clone).await?.contains(&hold.commit));
    if !takeable {
        bail!(
            "{PINNED} release {} at {}, and origin has no such release of that commit{}: nothing is taken",
            hold.release,
            short(Some(&hold.commit)),
            if built { " with a published build" } else { "" }
        );
    }
    Ok(hold.commit.clone())
}

/// `origin/main`, or with `Takes::Release` the newest release, when this binary's commit is an
/// ancestor of it and not it: the host is behind. With `Takes::Held`, the held commit when this
/// binary is not it, older or newer. The caller holds the clone's lock for the fetch.
async fn behind(clone: &Path, running: Option<&str>, takes: &Takes) -> Result<Option<String>> {
    let Some(running) = running else {
        return Ok(None);
    };
    fetch_main(clone).await?;
    let target = match takes {
        Takes::Held { hold, built } => held_commit(clone, hold, *built).await?,
        Takes::Release { built } => match newest_release(clone, Some(running), *built).await? {
            Some((_, commit)) => commit,
            None => return Ok(None),
        },
        _ => git_in(clone, &["rev-parse", "origin/main"], GIT).await?,
    };
    if target == running {
        return Ok(None);
    }
    // Behind only when the commits change what the binary is built from. A docs-only
    // `origin/main` is not a reason to restart, and does not start `behind_since`.
    if !ancestor(clone, running, &target).await? {
        return Ok(matches!(takes, Takes::Held { .. }).then_some(target));
    }
    if binary_differs(clone, running, &target)
        .await
        .unwrap_or(true)
    {
        Ok(Some(target))
    } else {
        Ok(None)
    }
}

/// Every `check_every`: when this host's commit is behind `origin/main`, ask this host (and no
/// other) to update, once per target the fold still owes an answer for. A host that follows `main`
/// asks at most once an hour, or once in 5 min after a start that was short, and not over its merges
/// or tells for a while (`hold`, #3019, #3081). The
/// request is run by `tick` like any other. While a merge holds the update of another host, or one
/// past those limits, no new merge gate starts and it is asked for as soon as the running ones end
/// (#1468).
async fn timer<I: Io>(io: &I, c: &Ctx<'_>, t: &mut Timer) {
    let now = tokio::time::Instant::now();
    if t.last.is_some_and(|l| now - l < c.check_every) && !(t.waiting && t.wait_over(io, c).await) {
        return;
    }
    t.last = Some(now);
    // A request for this host is already waiting: let it run first.
    if io.pending().is_none_or(|p| !p.is_empty()) {
        return;
    }
    // Another update running means nothing to say now; what is known about being behind stays.
    let Ok(_lock) = lock(c.clone).await else {
        return;
    };
    match behind(c.clone, c.running, &c.takes).await {
        Ok(Some(target)) => {
            t.behind_since.get_or_insert_with(Utc::now);
            t.waiting = false;
            let mut unmarked = false;
            let target = if c.takes == Takes::Head {
                match proved(c.clone, c.running).await {
                    Ok(Proof::Unmarked) => {
                        unmarked = true;
                        target
                    }
                    Ok(Proof::Newest(commit)) => commit,
                    // Nothing to take yet: nothing is asked, and merges have nothing to wait for.
                    Ok(Proof::Nothing) => {
                        t.due_since = None;
                        let since = *t.held_since.get_or_insert_with(Utc::now);
                        if Utc::now() - since >= HELD_SAID {
                            io.says(Some(held(c.running)));
                        }
                        return io.order(OrderEvent::Clear).await;
                    }
                    Err(e) => return eprintln!("agent-fleet host: update check: {e:#}"),
                }
            } else if c.takes == Takes::Published {
                match newest_published(c.clone, c.running).await {
                    Ok(Some(published)) => published,
                    // Nothing to take yet: nothing is asked, and merges have nothing to wait for.
                    Ok(None) => {
                        t.due_since = None;
                        return io.order(OrderEvent::Clear).await;
                    }
                    Err(e) => return eprintln!("agent-fleet host: update check: {e:#}"),
                }
            } else {
                target
            };
            // Not too soon after the last one (#3019, #3081): until then none is due, so nothing
            // is behind either.
            if c.takes.bundled() {
                // There is one to take now, so the line that says there is none goes.
                if t.held_since.take().is_some() {
                    io.says(None);
                }
                let last = io.last_update();
                let no_time = last.as_ref().err().cloned();
                if let Some(why) = no_time.as_ref().filter(|_| t.no_time != no_time) {
                    io.note(format!("update: the last one holds nothing: {why}"));
                }
                t.no_time = no_time;
                let last = last.unwrap_or_default();
                if let Some(apart) = Hold::apart(last, io.start_fold(), io.now()) {
                    t.held_by(io, c, Some(apart), &target);
                    t.due_since = None;
                    return io.order(OrderEvent::Clear).await;
                }
            }
            // Not started again when `origin/main` moves: since when there was one to take.
            let due = *t.due_since.get_or_insert_with(|| io.now());
            // A target this host is done with (it answered ok, or failed `UPDATE_TRIES` times) is
            // not asked for again until `origin/main` moves, and holds no merge. A failed one is
            // asked again, and so is one never answered. A replica read error asks nothing.
            match io.settled(&target) {
                Some(false) => {}
                Some(true) => return io.order(OrderEvent::Clear).await,
                None => return,
            }
            // Until it is asked for only the update waits, and takes no lock: a merge that waited
            // for it meanwhile would hold it for good.
            if c.takes.bundled() {
                let hold = Hold::work(due, io.now(), io.any_merge().await, io.unrung());
                if matches!(hold, Some(Hold::Tells(_))) {
                    t.tells_at = Some(io.now());
                }
                if t.held_by(io, c, hold, &target) {
                    t.waiting = true;
                    return io.order(OrderEvent::Clear).await;
                }
            }
            if let Some(why) = io.merging().await {
                // Held by a merge: it goes before the next one (#1468).
                io.due_for(Some(&target));
                io.order(OrderEvent::Due { at: now }).await;
                t.waiting = true;
                io.note(format!(
                    "update: {} is {}; {why}: no new merge gate starts until this host has updated, at most {} min",
                    c.takes.newest(),
                    short(Some(&target)),
                    HOLD_MAX.as_secs() / 60
                ));
                return;
            }
            // An auto-update builds, then restarts the host, which folds its whole replica
            // again: not on a machine past its load limit (#1245), asked once the load is back
            // under. With a heavy queue the build waits there for room anyway, so after
            // `DUE_OVER_LOAD` the request goes out over the limit (#2374). A person's
            // `agent-fleet update` is not held back.
            let mut over = String::new();
            t.held_since = None;
            let can = match &c.program {
                Some(program) => program.usable().await,
                None => true,
            };
            let line = if unmarked {
                Some(UNMARKED)
            } else {
                (!can).then_some(NO_GH)
            };
            io.says(line.map(String::from));
            if let Some(why) = io.overloaded() {
                if io.queue().is_none() || io.now() - due < DUE_OVER_LOAD {
                    // Nothing is asked for, so merges have nothing to wait for.
                    io.order(OrderEvent::Clear).await;
                    io.note(format!(
                        "update: {} is {}; not asking while {why}",
                        c.takes.newest(),
                        short(Some(&target))
                    ));
                    return;
                }
                over = format!(
                    ", over the load limit ({why}), due since {}",
                    due.format("%H:%M:%SZ")
                );
            }
            if io.ask(Some(&target)).await {
                io.note(format!(
                    "update: running {}, {} is {}; asked this host to update{over}",
                    short(c.running),
                    c.takes.newest(),
                    short(Some(&target))
                ));
            }
        }
        Ok(None) => {
            if t.held_since.take().is_some() {
                io.says(None);
            }
            t.behind_since = None;
            t.due_since = None;
            t.hold = None;
            t.tells_at = None;
            t.waiting = false;
            io.order(OrderEvent::Clear).await;
        }
        // A failed fetch tells nothing: the clock keeps running.
        Err(e) => eprintln!("agent-fleet host: update check: {e:#}"),
    }
}

/// Why `m` is past `per_core` (the 5-minute load per online core, as `state::Host::pressure`
/// reads it), or `None`; a machine whose cores are unknown is not held back.
fn overload(m: &crate::event::MachineStats, per_core: f64) -> Option<String> {
    (m.cores > 0 && m.load5 > per_core * m.cores as f64).then(|| {
        format!(
            "5-minute load {:.1} on {} cores is over {per_core:.1}/core",
            m.load5, m.cores
        )
    })
}

/// A scratch host's answer to each request (#1559), and a Homebrew install's (#1834): neither
/// pulls nor builds.
async fn refuse_updates<I: Io>(io: &I, me: &str, running: Option<&str>, why: &str) {
    for p in io.pending().unwrap_or_default() {
        let result = UpdateResult {
            host: me.to_string(),
            outcome: UpdateOutcome::Failed {
                running: running.map(String::from),
                error: why.into(),
            },
        };
        io.publish(&p.id, result).await;
    }
}

/// The update setting cannot be read, so what this host is to take is unknown: it takes nothing.
/// It asks itself once per reason (`told`) and answers that with it, as every request, so that
/// `doctor` shows it from any machine and for as long as the host runs this commit.
async fn take_nothing<I: Io>(
    io: &I,
    me: &str,
    running: Option<&str>,
    why: &str,
    told: &mut Option<String>,
) {
    let why = format!(
        "{why}; nothing is taken until it is right, then `agent-fleet self-update` clears this"
    );
    if told.as_ref() != Some(&why) {
        io.note(format!("update: {why}"));
        if io.ask(None).await {
            *told = Some(why.clone());
        }
    }
    refuse_updates(io, me, running, &why).await;
}

pub async fn update_loop(host: Arc<Host>) {
    // First: a scratch host of a Homebrew install builds nothing either, and follows upgrades.
    if let Some(stable) = crate::cmdline::homebrew() {
        return follow_upgrades(host, stable).await;
    }
    if host.cfg.scratch.is_some() {
        let (me, io) = (host.cfg.host.clone(), HostIo(host));
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            refuse_updates(&io, &me, COMMIT, "a scratch host does not self-update").await;
        }
    }
    let exe = crate::cmdline::this_exe();
    match &exe {
        Ok(exe) => {
            if let Some(dir) = exe.parent() {
                sweep(dir, LEFTOVER);
            }
        }
        Err(err) => eprintln!("agent-fleet host: update: {err:#}"),
    }
    let me = host.cfg.host.clone();
    let io = HostIo(host.clone());
    let mut updates = HostUpdates::default();
    let mut timer_state = Timer::default();
    let mut swept = tokio::time::Instant::now();
    let mut told = None;
    // Apart from the loop below, which a build or a running gate keeps: the bound of a hold
    // must let the gates go all the same.
    let holds = host.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            holds.sync_gate_holds().await;
        }
    });
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        // A killed update's directory is too young to go at the start that follows it.
        if swept.elapsed() >= CHECK_EVERY {
            swept = tokio::time::Instant::now();
            if let Some(dir) = exe.as_ref().ok().and_then(|e| e.parent()) {
                sweep(dir, LEFTOVER);
            }
        }
        // Read each time: a change applies with no restart.
        let config = host
            .cfg
            .config_dir
            .as_deref()
            .map_or(Ok(Default::default()), crate::fleet_config::update_config);
        let clone = clone_dir();
        let program;
        let takes = match round(config, recorded_clone().as_deref(), &clone) {
            Round::Take(config) => {
                told = None;
                let download = config.download != Some(false);
                let takes = Takes::here(config);
                program = download.then(|| program_of(&clone, &takes)).flatten();
                takes
            }
            Round::Say(why) => {
                take_nothing(&io, &me, COMMIT, &why, &mut told).await;
                continue;
            }
            Round::Refuse(why) => {
                told = None;
                refuse_updates(&io, &me, COMMIT, &why).await;
                continue;
            }
        };
        let c = Ctx {
            me: &me,
            due: timer_state.due_since,
            clone: &clone,
            exe: &exe,
            running: COMMIT,
            poll: DRAIN_POLL,
            drain_max: DRAIN_MAX,
            gate_drain_max: GATE_DRAIN_MAX,
            check_every: CHECK_EVERY,
            takes,
            program,
        };
        tick(&io, &c, &mut updates).await;
        timer(&io, &c, &mut timer_state).await;
        host.set_behind(timer_state.reported(Utc::now()));
    }
}

/// Follows the hub until each of `hosts` answered `update.result` and reports, in
/// `host.health`, the commit it named. Fails if any refused or did not get there in time.
pub async fn wait(client: &Client, id: &str, hosts: &[String]) -> Result<()> {
    wait_with(|| client.state(), id, hosts, Duration::from_secs(2), WAIT).await
}

async fn wait_with<F, Fut>(
    fetch: F,
    id: &str,
    hosts: &[String],
    poll: Duration,
    limit: Duration,
) -> Result<()>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<State>>,
{
    // host → whether it got there
    let mut done: BTreeMap<&str, bool> = BTreeMap::new();
    let mut last = None;
    let all = |s: State| {
        for h in hosts {
            if done.contains_key(h.as_str()) {
                continue;
            }
            let Some(r) = s.updates.get(id).and_then(|u| u.results.get(h)) else {
                continue;
            };
            let host = s.hosts.get(h);
            let runs = host.and_then(|x| x.commit.as_deref());
            // Answered with no build while main is ahead: nothing to take yet (#2507).
            let held = matches!(r, HostUpdate::Current { .. })
                && host.is_some_and(|x| x.behind_since.is_some());
            if !r.ok() {
                println!("{h}  refused: {}", r.error().unwrap_or("?"));
                done.insert(h, false);
            } else if runs == r.commit() {
                let ahead = if held {
                    ", the newest it can take; main is ahead"
                } else {
                    ""
                };
                println!("{h}  runs {}{ahead}", short(runs));
                done.insert(h, true);
            }
        }
        last = Some(s);
        (done.len() == hosts.len()).then_some(())
    };
    if let Err(why) = crate::client::follow(fetch, "update results", poll, limit, all).await? {
        for h in hosts.iter().filter(|h| !done.contains_key(h.as_str())) {
            let s = last.as_ref();
            let runs = s
                .and_then(|s| s.hosts.get(h))
                .and_then(|x| x.commit.as_deref());
            match s.and_then(|s| s.updates.get(id)?.results.get(h)) {
                None => println!("{h}  no answer (still runs {})", short(runs)),
                Some(r) => println!(
                    "{h}  built {} but still runs {} — it restarts after a merge gate running on it (at most 3 h); with none, did its supervisor restart it?",
                    short(r.commit()),
                    short(runs)
                ),
            }
        }
        bail!(
            "not every host runs its new build after {} min{why}",
            limit.as_secs() / 60
        );
    }
    if done.values().any(|ok| !ok) {
        bail!("some hosts refused the update");
    }
    Ok(())
}

/// Whether `p` is a program as the shell sees it: a file with an execute bit.
pub(crate) fn runs(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Every `agent-fleet` file on `path`, in PATH order, each once (a directory listed twice, or a
/// link to a file already seen, is one).
pub fn on_path(path: &std::ffi::OsStr) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    std::env::split_paths(path)
        .map(|d| d.join("agent-fleet"))
        .filter(|p| runs(p))
        .filter(|p| seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .collect()
}

/// The warning when the first `agent-fleet` on PATH is not the installed build `commit`, the one
/// this host runs (#332): an earlier copy shadows it, and every call through PATH runs the copy.
/// `hits` are each file on PATH, in order, with what its `--version` says. Names both; nothing
/// is ever removed for the caller. With no file on PATH that is the build, nothing is claimed.
pub fn shadowed(hits: &[(PathBuf, String)], commit: &str) -> Option<String> {
    let runs = |says: &str| says.split_whitespace().any(|w| w == commit);
    let (first, says) = hits.first()?;
    if runs(says) {
        return None;
    }
    // Only a later file that is the build proves a shadow: with none, the host may simply not
    // have restarted onto what PATH holds yet (an update in flight).
    let (installed, is) = hits.iter().find(|(_, s)| runs(s))?;
    Some(format!(
        "{} ({says}) comes first on PATH and shadows the installed build {} ({is}); every \
         agent-fleet call here runs the first one. Move or remove it by hand (agent-fleet never \
         deletes it)",
        first.display(),
        installed.display()
    ))
}

/// `shadowed` for this process's PATH, as the shell that ran it sees PATH.
pub async fn path_check(commit: &str) -> Option<String> {
    let mut hits = Vec::new();
    for p in on_path(&std::env::var_os("PATH").unwrap_or_default()) {
        let says = binary_says(&p)
            .await
            .unwrap_or_else(|e| format!("does not run: {e:#}"));
        hits.push((p, says));
    }
    shadowed(&hits, commit)
}

/// The reader of this crate's own source, shared with the tests under `tests/`.
#[cfg(test)]
#[path = "../tests/source/mod.rs"]
mod source;

#[cfg(test)]
mod tests {

    #[test]
    fn a_stale_copy_first_on_path_is_named_with_the_installed_one() {
        let new = "98c63c8aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let hit = |p: &str, c: &str| (PathBuf::from(p), format!("agent-fleet 0.1.0 {c}"));
        assert_eq!(shadowed(&[hit("/c/agent-fleet", new)], new), None);
        assert_eq!(shadowed(&[], new), None, "none on PATH: nothing shadows");
        let w = shadowed(
            &[
                hit("/l/agent-fleet", "b38bb50bbbb"),
                hit("/c/agent-fleet", new),
            ],
            new,
        )
        .unwrap();
        assert!(
            w.starts_with("/l/agent-fleet (agent-fleet 0.1.0 b38bb50bbbb) comes first"),
            "{w}"
        );
        assert!(
            w.contains("shadows the installed build /c/agent-fleet"),
            "{w}"
        );
        assert!(w.contains("never deletes"), "{w}");
        // Nothing on PATH is the build yet (the host has not restarted onto it): no claim.
        let old = "b38bb50bbbb";
        assert_eq!(
            shadowed(
                &[hit("/l/agent-fleet", old), hit("/c/agent-fleet", old)],
                new
            ),
            None
        );
    }

    #[test]
    fn on_path_lists_each_file_once_in_path_order() {
        let t = tempfile::tempdir().unwrap();
        let (a, b, none) = (
            t.path().join("a"),
            t.path().join("b"),
            t.path().join("none"),
        );
        for d in [&a, &b, &none] {
            std::fs::create_dir(d).unwrap();
        }
        use std::os::unix::fs::PermissionsExt;
        for d in [&a, &b, &none] {
            let f = d.join("agent-fleet");
            std::fs::write(&f, "").unwrap();
            let mode = if d == &none { 0o644 } else { 0o755 };
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let path = std::env::join_paths([&none, &b, &a, &b]).unwrap();
        assert_eq!(
            on_path(&path),
            vec![b.join("agent-fleet"), a.join("agent-fleet")]
        );
    }
    use super::*;
    use std::process::Command;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// An origin with one commit on `main`, a clone of it, and a binary dir with a fake `cargo`
    /// that "builds" a script whose `--version` names the clone's head.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        fixture_with(&builds(r#""$(git -C "$src" rev-parse HEAD)""#))
    }

    /// A fake `cargo install` body whose build answers `--version` with `commit` (shell words).
    fn builds(commit: &str) -> String {
        format!(
            r#"while [ $# -gt 0 ]; do case $1 in --root) root=$2;; --path) src=$2;; esac; shift; done
mkdir -p "$root/bin"
printf '#!/bin/sh\necho agent-fleet 0.1.0 %s\n' {commit} > "$root/bin/agent-fleet"
chmod +x "$root/bin/agent-fleet"
"#
        )
    }

    fn fixture_with(cargo_body: &str) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let origin = t.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        sh(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("f"), "1").unwrap();
        sh(&origin, &["add", "f"]);
        sh(&origin, &["commit", "-qm", "one"]);
        let clone = t.path().join("clone");
        sh(
            t.path(),
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        let bin = t.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let cargo = bin.join("cargo");
        crate::write_script(&cargo, &format!("#!/bin/sh\n{cargo_body}"));
        let exe = bin.join("agent-fleet");
        std::fs::write(&exe, "old").unwrap();
        (t, origin, clone, exe)
    }

    /// A queue under `root` with a ceiling of 1.0 a core, and the load it reads, in hundredths.
    fn queue(root: &Path, wait: Duration) -> (Queue, Arc<std::sync::atomic::AtomicU32>) {
        let load = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let read = load.clone();
        let measure = move || heavy::Measure {
            cores: 16,
            load_per_core: f64::from(read.load(std::sync::atomic::Ordering::SeqCst)) / 100.0,
            memory_free: None,
            memory_total: 0,
            swap_used: 0,
            swap_total: 0,
            swap_counts: true,
            pressed: false,
            on_battery: None,
        };
        let q = Queue {
            root: root.to_path_buf(),
            rule: heavy::Rule {
                update_last: false,
                max_load_per_core: 1.0,
                min_memory_free: 0,
                min_battery: 30,
            },
            measure: Arc::new(measure),
            poll: POLL,
            wait,
        };
        (q, load)
    }

    /// Another process's job asks for a seat: whether it got one.
    fn other_takes(q: &Queue, job: u32, scope: &str) -> bool {
        let me = heavy::Waiter {
            pid: job,
            scope,
            cwd: "/w",
            who: "",
            token: "other",
            passed: Default::default(),
            overdue: false,
        };
        let mut register = || Ok(job);
        let got = heavy::take(&q.root, &q.rule, &me, &*q.measure, &mut register, &Utc::now);
        got.unwrap().is_some()
    }

    /// The scopes of the jobs that have a seat.
    fn seated(q: &Queue) -> Vec<String> {
        let marks = std::fs::read_dir(q.root.join("heavy/running"));
        let mut scopes: Vec<String> = marks
            .into_iter()
            .flatten()
            .filter_map(|e| std::fs::read_to_string(e.unwrap().path()).ok())
            .filter_map(|m| m.lines().nth(1).map(str::to_string))
            .collect();
        scopes.sort();
        scopes
    }

    struct Other(std::process::Child);
    impl Other {
        fn new() -> Self {
            let c = std::process::Command::new("sleep").arg("60").spawn();
            Self(c.unwrap())
        }
    }
    impl Drop for Other {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    const GATE: &str = "agent-fleet merge o/r#1 abc";

    /// #2374: a gate that has a seat must not wait for a queued update, nor the update for it.
    /// In either order of arrival.
    #[tokio::test]
    async fn a_queued_build_and_a_merge_gate_do_not_wait_for_each_other() {
        let at = |load: &std::sync::atomic::AtomicU32, hundredths| {
            load.store(hundredths, std::sync::atomic::Ordering::SeqCst)
        };
        for gate_first in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let (q, load) = queue(t.path(), Duration::from_secs(30));
            let (job, gate) = (Other::new(), Other::new());
            assert!(other_takes(&q, job.0.id(), "cargo test"));
            std::fs::write(q.root.join("heavy/last"), "0").unwrap();
            if gate_first {
                assert!(other_takes(&q, gate.0.id(), GATE));
                std::fs::write(q.root.join("heavy/last"), "0").unwrap();
            }
            at(&load, 150);
            let io = Fake::default();
            let build = seat_in(&io, q.clone(), t.path(), None);
            let others = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(*io.order.borrow(), ["clear"], "no gate is held meanwhile");
                if !gate_first {
                    // It queued after the build, and goes first: the gate's own ceiling.
                    assert!(other_takes(&q, gate.0.id(), GATE));
                    std::fs::write(q.root.join("heavy/last"), "0").unwrap();
                }
                at(&load, 0);
            };
            let (seat, ()) = tokio::join!(build, others);
            let seat = seat.unwrap();
            assert_eq!(*io.order.borrow(), ["clear", "due"]);
            // The gate still runs beside the build.
            assert_eq!(seated(&q), [GATE, heavy::BUILD_SCOPE, "cargo test"]);
            drop(seat);
            assert_eq!(seated(&q), [GATE, "cargo test"], "gate first: {gate_first}");
        }
    }

    /// Where builds go last: a job arrives while memory is short, the build is ended, and the
    /// answer is no failed try, so it is asked again.
    #[tokio::test]
    async fn a_build_is_ended_for_a_job_that_comes_while_memory_is_short() {
        let (t, origin, clone, exe) = fixture_with("exec sleep 60");
        let running = sh(&origin, &["rev-parse", "HEAD"]);
        newer(&origin);
        let (mut q, _) = queue(&t.path().join("queue"), Duration::from_secs(30));
        q.rule.max_load_per_core = 0.0;
        let short = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (read, calm) = (short.clone(), q.measure.clone());
        q.measure = Arc::new(move || heavy::Measure {
            pressed: read.load(std::sync::atomic::Ordering::SeqCst),
            ..calm()
        });
        let io = Fake::default();
        let seat = seat_in(&io, q.clone(), &clone, None);
        let build = update_seated(
            &clone,
            &exe,
            Some(&running),
            LOCK_WAIT,
            Takes::Head,
            Some(async { seat.await.map(Some) }),
            None,
        );
        let job = Other::new();
        let comes = async {
            while seated(&q).is_empty() {
                tokio::time::sleep(POLL).await;
            }
            short.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(!other_takes(&q, job.0.id(), "cargo test"), "not beside it");
        };
        let (done, ()) = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(build, comes)
        })
        .await
        .expect("the build was ended");
        let why = format!("{:#}", done.unwrap_err());
        assert!(why.starts_with(NO_QUIET), "{why}");
        assert!(seated(&q).is_empty(), "the seat is given back");
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
    }

    /// #2374: where jobs overlap, a job running at load 0.6 over the ceiling: a build due over
    /// half an hour goes beside it, a younger one waits.
    #[tokio::test]
    async fn an_update_due_long_enough_is_built_beside_a_running_job() {
        for (minutes, goes) in [(29, false), (31, true)] {
            let t = tempfile::tempdir().unwrap();
            let (mut q, load) = queue(t.path(), Duration::ZERO);
            q.rule.max_load_per_core = 0.5;
            let job = Other::new();
            assert!(other_takes(&q, job.0.id(), "cargo test"));
            std::fs::write(q.root.join("heavy/last"), "0").unwrap();
            load.store(60, std::sync::atomic::Ordering::SeqCst);
            let due = Utc::now() - chrono::Duration::minutes(minutes);
            let seat = seat_in(&Fake::default(), q.clone(), t.path(), Some(due)).await;
            assert_eq!(seat.is_ok(), goes, "due {minutes} min");
        }
    }

    #[tokio::test]
    async fn a_build_that_gets_no_seat_says_why_and_keeps_its_place() {
        let t = tempfile::tempdir().unwrap();
        let (q, load) = queue(t.path(), Duration::ZERO);
        let job = Other::new();
        assert!(other_takes(&q, job.0.id(), "cargo test"));
        load.store(150, std::sync::atomic::Ordering::SeqCst);
        let io = Fake::default();
        let why = format!(
            "{:#}",
            seat_in(&io, q.clone(), t.path(), None).await.err().unwrap()
        );
        assert!(why.starts_with(NO_SEAT), "{why}");
        assert!(why.contains("less busy"), "{why}");
        assert_eq!(seated(&q), ["cargo test"]);
        let left = |dir: &str| std::fs::read_dir(q.root.join(dir)).unwrap().count();
        assert_eq!((left("heavy.waiting"), left("heavy.left")), (0, 1));
    }

    #[test]
    fn an_update_that_got_no_seat_is_asked_again_and_is_no_failed_try() {
        let failed = |error: &str| HostUpdate::Failed {
            commit: None,
            error: Some(error.into()),
        };
        assert_eq!(
            answered_ok(Some(&failed("cargo install: boom")), "t"),
            Some(false)
        );
        let no_seat = failed(&format!("{NO_SEAT} in 20 min: less busy"));
        assert_eq!(answered_ok(Some(&no_seat), "t"), None);
        assert_eq!(answered_ok(None, "t"), None);
        let now = Utc::now();
        let tries = [&no_seat, &no_seat, &no_seat, &no_seat];
        assert!(!settled(
            tries.iter().map(|r| (now, answered_ok(Some(r), "t")))
        ));
    }

    /// The build waits for its seat without the clone's lock, takes the newest commit then, runs
    /// under the seat's token and gives the seat back whether it succeeds or not.
    #[tokio::test]
    async fn the_build_has_a_seat_and_builds_what_is_newest_when_it_gets_it() {
        for fails in [false, true] {
            let then = if fails {
                "exit 1\n".to_string()
            } else {
                builds(r#""$(git -C "$src" rev-parse HEAD)""#)
            };
            let notes = r#"here=$(dirname "$0")
cat "$here"/../queue/heavy/running/* > "$here/mark"
echo "$AGENT_FLEET_HEAVY" > "$here/token"
"#;
            let (t, origin, clone, exe) = fixture_with(&format!("{notes}{then}"));
            newer(&origin);
            let (q, _) = queue(&t.path().join("queue"), Duration::from_secs(30));
            let io = Fake::default();
            let newest = std::cell::RefCell::new(String::new());
            let seat = async {
                // The lock is free while the build queues.
                drop(lock(&clone).await.unwrap());
                commit_file(&origin, "src/lib.rs", "// three\n", "three");
                *newest.borrow_mut() = sh(&origin, &["rev-parse", "HEAD"]);
                seat_in(&io, q.clone(), &clone, None).await.map(Some)
            };
            let done =
                update_seated(&clone, &exe, None, LOCK_WAIT, Takes::Head, Some(seat), None).await;
            match done {
                Ok(o) => assert_eq!(o, Outcome::Replaced(newest.borrow().clone())),
                Err(e) => assert!(fails, "{e:#}"),
            }
            let mark = std::fs::read_to_string(exe.with_file_name("mark")).unwrap();
            let token = std::fs::read_to_string(exe.with_file_name("token")).unwrap();
            assert_eq!(mark.lines().nth(1), Some(heavy::BUILD_SCOPE), "{mark}");
            assert_eq!(mark.lines().nth(5), Some(token.trim()), "{mark}");
            assert!(seated(&q).is_empty());
        }
    }

    #[tokio::test]
    async fn nothing_to_build_takes_no_seat_and_one_found_so_later_gives_it_back() {
        let (t, origin, clone, exe) = fixture();
        let running = sh(&origin, &["rev-parse", "HEAD"]);
        let never = async { panic!("nothing to build asks for no seat") };
        let done = update_seated(
            &clone,
            &exe,
            Some(&running),
            LOCK_WAIT,
            Takes::Head,
            Some(never),
            None,
        )
        .await;
        assert_eq!(done.unwrap(), Outcome::Current(running.clone()));
        newer(&origin);
        let (q, _) = queue(&t.path().join("queue"), Duration::from_secs(30));
        let io = Fake::default();
        let seat = async {
            let seat = seat_in(&io, q.clone(), &clone, None).await;
            std::fs::write(clone.join("f"), "changed by hand").unwrap();
            seat.map(Some)
        };
        let done = update_seated(
            &clone,
            &exe,
            Some(&running),
            LOCK_WAIT,
            Takes::Head,
            Some(seat),
            None,
        )
        .await;
        assert!(format!("{:#}", done.unwrap_err()).contains("uncommitted"));
        assert!(seated(&q).is_empty());
    }

    #[tokio::test]
    async fn cargo_runs_in_the_clone_so_its_pinned_toolchain_builds_it() {
        let here = r#"pwd -P > "$(dirname "$0")/built-in"
"#;
        let (_t, origin, clone, exe) = fixture_with(&format!("{here}{}", builds("new")));
        newer(&origin);
        update(&clone, &exe, None).await.ok();
        let built_in = std::fs::read_to_string(exe.with_file_name("built-in")).unwrap();
        assert_eq!(
            Path::new(built_in.trim_end()),
            clone.canonicalize().unwrap()
        );
    }

    #[tokio::test]
    async fn a_dirty_clone_or_one_off_main_is_refused_and_the_binary_untouched() {
        let (_t, _origin, clone, exe) = fixture();
        std::fs::write(clone.join("f"), "edited").unwrap();
        let err = update(&clone, &exe, None).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("uncommitted changes"),
            "{err:#}"
        );
        sh(&clone, &["checkout", "-q", "f"]);
        sh(&clone, &["checkout", "-qb", "feature"]);
        let err = update(&clone, &exe, None).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("is on feature, not main"),
            "{err:#}"
        );
        sh(&clone, &["checkout", "-q", "--detach"]);
        let err = update(&clone, &exe, None).await.unwrap_err();
        assert!(format!("{err:#}").contains("not on a branch"), "{err:#}");
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
    }

    #[tokio::test]
    async fn it_pulls_main_builds_and_renames_the_build_over_the_binary() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        // An untracked file is not a dirty clone.
        std::fs::write(clone.join("scratch"), "x").unwrap();
        assert_eq!(
            update(&clone, &exe, Some(&first)).await.unwrap(),
            Outcome::Current(first.clone()),
            "nothing new: no build"
        );
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        newer(&origin);
        let second = sh(&origin, &["rev-parse", "HEAD"]);
        assert_eq!(
            update(&clone, &exe, Some(&first)).await.unwrap(),
            Outcome::Replaced(second.clone())
        );
        assert!(std::fs::read_to_string(&exe).unwrap().contains(&second));
        let left: Vec<_> = std::fs::read_dir(exe.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 3, "cargo, the binary, its .prev: {left:?}");
        let prev = exe.with_file_name("agent-fleet.prev");
        assert_eq!(
            std::fs::read_to_string(prev).unwrap(),
            "old",
            "rollback copy"
        );
    }

    #[tokio::test]
    async fn a_change_outside_the_binary_fast_forwards_but_does_not_build() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        std::fs::write(origin.join("README.md"), "docs\n").unwrap();
        sh(&origin, &["add", "README.md"]);
        sh(&origin, &["commit", "-qm", "docs"]);
        let target = sh(&origin, &["rev-parse", "HEAD"]);
        assert!(update(&clone, &exe, Some(&first)).await.is_ok());
        assert_eq!(
            std::fs::read_to_string(&exe).unwrap(),
            "old",
            "nothing that changes the binary: no build"
        );
        assert!(!exe.with_file_name("agent-fleet.prev").exists());
        assert_eq!(
            sh(&clone, &["rev-parse", "HEAD"]),
            target,
            "the clone still fast-forwards"
        );
    }

    #[test]
    fn only_source_manifests_and_the_build_script_count_as_binary_changes() {
        for path in [
            "src",
            "src/main.rs",
            "src/nested/x.rs",
            "Cargo.toml",
            "Cargo.lock",
            "Cargo.config",
            "build.rs",
            "rust-toolchain.toml",
            "docs/fleet.example.toml",
            "docs/shipped/brief.md.history",
            "programs/omp.toml",
        ] {
            assert!(affects_binary(path), "{path}");
        }
        for path in [
            "README.md",
            "docs/PROTOCOL.md",
            "schema/agent-fleet.schema.json",
            "nested/Cargo.toml",
            "cargo.toml",
            "build",
        ] {
            assert!(!affects_binary(path), "{path}");
        }
    }

    /// The repository path `from`'s `include` of `path` names; `from` is a module of `src/`.
    fn included(from: &str, path: &str) -> String {
        let mut at: Vec<&str> = vec!["src"];
        at.extend(from.split('/'));
        at.pop();
        for part in path.split('/') {
            match part {
                ".." => assert!(at.pop().is_some(), "{from}: {path} leaves the repository"),
                "." => {}
                part => at.push(part),
            }
        }
        at.join("/")
    }

    #[test]
    fn every_file_compiled_in_counts_as_a_binary_change() {
        let mut files = BTreeMap::new();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        super::source::sources(&src, "", &mut files);
        let mut outside = 0;
        // Only what can be a path stays: a bracket in a string would end a test item too early.
        let path = |s: &str| {
            !s.contains(['{', '}', '(', ')', '[', ']', ';', ' ']) && !s.contains("include_")
        };
        for (module, code) in super::source::products(&files, path) {
            for include in ["include_str!(", "include_bytes!("] {
                for (at, _) in code.match_indices(include) {
                    let arg = code[at + include.len()..].trim_start();
                    // A file of the board page: `build.rs` names its folder, `src` or a copy
                    // of it that is built from `web/`.
                    let named = arg.strip_prefix("concat!(").and_then(|a| {
                        a.trim_start()
                            .strip_prefix("env!(\"AGENT_FLEET_PAGE_DIR\"),")
                    });
                    if let Some(named) = named {
                        let file = named
                            .trim_start()
                            .strip_prefix("\"/")
                            .and_then(|a| a.split_once('"'));
                        let (file, _) = file.expect("a file of the page");
                        assert!(affects_binary(&format!("src/{file}")), "{file}");
                        continue;
                    }
                    let path = arg.strip_prefix('"').and_then(|a| a.split_once('"'));
                    let (path, _) = path.unwrap_or_else(|| {
                        panic!("{module}: write the path of {include}…) as one string")
                    });
                    let file = included(module, path);
                    assert!(
                        affects_binary(&file),
                        "{module} compiles in {file}: add it to `COMPILED_IN` (src/update.rs)"
                    );
                    outside += usize::from(!file.starts_with("src/"));
                }
            }
        }
        assert!(outside >= 5, "the search found only {outside}");
    }

    #[tokio::test]
    async fn a_source_change_after_a_skipped_one_still_builds() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        commit_file(&origin, "README.md", "docs\n", "docs");
        assert!(matches!(
            update(&clone, &exe, Some(&first)).await.unwrap(),
            Outcome::Skipped { .. }
        ));
        newer(&origin);
        let target = sh(&origin, &["rev-parse", "HEAD"]);
        assert_eq!(
            update(&clone, &exe, Some(&first)).await.unwrap(),
            Outcome::Replaced(target)
        );
    }

    #[tokio::test]
    async fn a_failed_source_build_is_not_forgotten_when_only_docs_follow() {
        let t = tempfile::tempdir().unwrap();
        let builds = t.path().join("builds");
        let (_f, origin, clone, exe) = fixture_with(&format!(
            "echo x >> {}; echo 'error: boom' >&2; exit 1\n",
            builds.display()
        ));
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        assert!(update(&clone, &exe, Some(&first)).await.is_err());
        commit_file(&origin, "README.md", "docs\n", "docs");
        assert!(update(&clone, &exe, Some(&first)).await.is_err());
        assert_eq!(
            std::fs::read_to_string(&builds).unwrap().lines().count(),
            2,
            "the docs commit did not erase the source change already pulled"
        );
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Fresh requests with no target, as the replica would hold them.
    fn pendings(v: &[&str]) -> Vec<Pending> {
        v.iter()
            .map(|id| Pending {
                id: id.to_string(),
                since: Utc::now(),
                target: None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_failed_cargo_keeps_the_old_binary_and_leaves_nothing() {
        let (_t, origin, clone, exe) = fixture_with("echo 'error: boom' >&2; exit 101\n");
        newer(&origin);
        let err = update(&clone, &exe, None).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("cargo install: error: boom"),
            "{err:#}"
        );
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        let left: Vec<_> = std::fs::read_dir(exe.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 2, "no build dir, no .prev: {left:?}");
    }

    #[tokio::test]
    async fn a_build_whose_guard_fails_or_hangs_is_never_installed() {
        for (guard, said) in [
            ("echo boom >&2; exit 101", "boom"),
            ("exit 2", "failed on `ls`"),
            ("sleep 30", "gave no answer"),
        ] {
            let ok = builds(r#""$(git -C "$src" rev-parse HEAD)""#);
            let asks = format!(
                "echo 'if [ \"$1\" = hook ]; then {guard}; fi' >> \"$root/bin/agent-fleet\"\n"
            );
            let (_t, origin, clone, exe) = fixture_with(&format!("{ok}{asks}"));
            newer(&origin);
            let err = format!("{:#}", update(&clone, &exe, None).await.unwrap_err());
            assert!(err.contains(said) && err.contains("is kept"), "{err}");
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        }
    }

    /// The guard of a build is asked about `ls`, and told of nothing that leads to the fleet.
    #[tokio::test]
    async fn a_builds_guard_is_asked_apart_from_the_fleet() {
        let d = tempfile::tempdir().unwrap();
        let (new, seen) = (d.path().join("new"), d.path().join("seen"));
        let body = format!(
            "#!/bin/sh\n{{ echo \"$*\"; cat; echo; env; }} > '{}'\n",
            seen.display()
        );
        crate::write_script(&new, &body);
        guards(&new).await.unwrap();
        let seen = std::fs::read_to_string(&seen).unwrap();
        assert!(
            seen.starts_with("hook bash\n") && seen.contains("\"ls\""),
            "{seen}"
        );
        for key in [
            "AGENT_FLEET_HUB=",
            "TOKEN",
            "HERDR",
            "TMUX",
            "AGENT_FLEET_HOST=",
        ] {
            assert!(!seen.contains(key), "{key}: {seen}");
        }
        let home = seen
            .lines()
            .find_map(|l| l.strip_prefix("AGENT_FLEET_HOME="));
        assert!(!Path::new(home.unwrap()).exists(), "it is gone after it");
    }

    #[tokio::test]
    async fn a_build_reporting_another_commit_is_never_installed() {
        let (_t, origin, clone, exe) = fixture_with(&builds(&"0".repeat(40)));
        newer(&origin);
        let err = update(&clone, &exe, None).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("the old binary is kept"),
            "{err:#}"
        );
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        let left: Vec<_> = std::fs::read_dir(exe.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            left.len(),
            2,
            "cargo and the binary, no build, no .prev: {left:?}"
        );
    }

    #[tokio::test]
    async fn a_diverged_clone_is_refused_and_the_binary_untouched() {
        let (_t, origin, clone, exe) = fixture();
        std::fs::write(clone.join("f"), "local").unwrap();
        sh(&clone, &["commit", "-qam", "local"]);
        std::fs::write(origin.join("f"), "2").unwrap();
        sh(&origin, &["commit", "-qam", "two"]);
        let err = update(&clone, &exe, None).await.unwrap_err();
        assert!(format!("{err:#}").contains("git merge"), "{err:#}");
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
    }

    #[tokio::test]
    async fn a_second_update_in_one_clone_is_refused_while_the_first_holds_the_lock() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let held = lock(&clone).await.unwrap();
        let err = update_waiting(&clone, &exe, None, Duration::from_millis(300), Takes::Head)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("another update is running"),
            "{err:#}"
        );
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        drop(held);
        assert!(update(&clone, &exe, None).await.is_ok());
    }

    #[tokio::test]
    async fn an_update_waits_for_a_sibling_in_the_clone_instead_of_failing() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let held = lock(&clone).await.unwrap();
        let (done, _) = tokio::join!(
            update_waiting(&clone, &exe, None, Duration::from_secs(10), Takes::Head),
            async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                drop(held);
            }
        );
        assert!(matches!(done.unwrap(), Outcome::Replaced(_)));
    }

    #[tokio::test]
    async fn a_command_past_its_limit_is_killed_with_its_children_and_never_prompts() {
        let t = tempfile::tempdir().unwrap();
        let mark = t.path().join("late");
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c")
            .arg(format!("(sleep 1; touch {}) & sleep 30", mark.display()));
        let started = std::time::Instant::now();
        let e = limited(c, Duration::from_millis(300)).await.unwrap_err();
        assert!(format!("{e}").contains("timed out"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert!(!mark.exists(), "the child died with the group");
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg("echo $GIT_TERMINAL_PROMPT");
        let out = limited(c, Duration::from_secs(5)).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "0");
    }

    #[test]
    fn sweep_removes_old_build_dirs_of_dead_processes_only() {
        let t = tempfile::tempdir().unwrap();
        let dead = t.path().join(".agent-fleet-update-123456789");
        let live = t
            .path()
            .join(format!(".agent-fleet-update-{}", std::process::id()));
        std::fs::create_dir(&dead).unwrap();
        std::fs::create_dir(&live).unwrap();
        std::fs::create_dir(t.path().join("keep")).unwrap();
        sweep(t.path(), Duration::from_secs(3600));
        assert!(dead.exists(), "too young");
        sweep(t.path(), Duration::ZERO);
        assert!(!dead.exists());
        assert!(live.exists(), "its process is alive: a build in progress");
        assert!(t.path().join("keep").exists());
    }

    /// A host with the log and the exit faked. Its `requests` stand in for the replica's
    /// updates: `publish` is the fold's record of an answer.
    #[derive(Default)]
    struct Fake {
        said_last: std::cell::Cell<bool>,
        requests: std::cell::RefCell<Vec<Pending>>,
        answered_ids: std::cell::RefCell<std::collections::HashSet<String>>,
        failed_ids: std::cell::RefCell<std::collections::HashSet<String>>,
        asked_targets: std::cell::RefCell<Vec<String>>,
        /// The commit the binary runs, mirroring `Ctx::running`.
        running: std::cell::RefCell<Option<String>>,
        replica_error: std::cell::Cell<bool>,
        log: std::cell::RefCell<Vec<String>>,
        busy: std::cell::Cell<bool>,
        /// A merge that takes its guard after the last look: the next drain is refused once.
        late_merge: std::cell::Cell<bool>,
        drop_publish: std::cell::Cell<bool>,
        asked: std::cell::Cell<usize>,
        ask_fails: std::cell::Cell<bool>,
        overloaded: std::cell::RefCell<Option<String>>,
        merging: std::cell::RefCell<Option<String>>,
        gate: std::cell::RefCell<Option<String>>,
        /// A merge gate that starts while the new program reads the log.
        gate_in_fold: std::cell::RefCell<Option<String>>,
        outside: std::cell::RefCell<Option<String>>,
        notes: std::cell::RefCell<Vec<String>>,
        results: std::cell::RefCell<Vec<UpdateResult>>,
        order: std::cell::RefCell<Vec<&'static str>>,
        queue: std::cell::RefCell<Option<Queue>>,
        any_merge: std::cell::RefCell<Option<String>>,
        /// How often `any_merge` was asked.
        merge_looks: std::cell::Cell<usize>,
        /// A detached gate: it holds back only the host's own update.
        detached: std::cell::RefCell<Option<String>>,
        tells: std::cell::Cell<usize>,
        last_update: std::cell::RefCell<Option<Result<chrono::DateTime<Utc>, String>>>,
        /// The clock, when the test sets it.
        clock: std::cell::Cell<Option<chrono::DateTime<Utc>>>,
        /// How long the running process's start was silent.
        start_fold: std::cell::Cell<Option<f64>>,
    }

    impl Fake {
        fn passes(&self, minutes: i64) {
            let now = self.now() + chrono::Duration::minutes(minutes);
            self.clock.set(Some(now));
        }
        /// Every request answered, as if the fold had seen each one's `update.result`.
        fn answer_all(&self) {
            let ids: Vec<String> = self
                .requests
                .borrow()
                .iter()
                .map(|p| p.id.clone())
                .collect();
            self.answered_ids.borrow_mut().extend(ids);
        }
    }

    impl Io for Fake {
        fn queue(&self) -> Option<Queue> {
            self.queue.borrow().clone()
        }
        fn overloaded(&self) -> Option<String> {
            self.overloaded.borrow().clone()
        }
        async fn merging(&self) -> Option<String> {
            self.merging.borrow().clone()
        }
        fn merge_runs(&self) -> Option<String> {
            self.detached.borrow().clone()
        }
        async fn any_merge(&self) -> Option<String> {
            self.merge_looks.set(self.merge_looks.get() + 1);
            self.any_merge.borrow().clone()
        }
        fn unrung(&self) -> usize {
            self.tells.get()
        }
        fn last_update(&self) -> Result<Option<chrono::DateTime<Utc>>, String> {
            self.last_update.borrow().clone().transpose()
        }
        fn updated(&self) {
            *self.last_update.borrow_mut() = Some(Ok(self.now()));
        }
        fn now(&self) -> chrono::DateTime<Utc> {
            self.clock.get().unwrap_or_else(Utc::now)
        }
        fn start_fold(&self) -> Option<f64> {
            self.start_fold.get()
        }
        async fn order(&self, event: OrderEvent) {
            self.order.borrow_mut().push(match event {
                OrderEvent::Due { .. } => "due",
                OrderEvent::Clear => "clear",
                OrderEvent::Expire { .. } => "expire",
            });
        }
        async fn fold_ahead(&self, _exe: &Path) {
            assert!(!self.log.borrow().iter().any(|l| l.contains("drain")));
            self.order.borrow_mut().push("fold");
            if let Some(gate) = self.gate_in_fold.borrow_mut().take() {
                *self.gate.borrow_mut() = Some(gate);
            }
        }
        async fn installed(&self) {
            self.order.borrow_mut().push("installed");
        }
        async fn gate_running(&self) -> Option<String> {
            self.gate.borrow().clone()
        }
        async fn outside_gate(&self) -> Option<String> {
            self.outside.borrow().clone()
        }
        fn pending(&self) -> Option<Vec<Pending>> {
            if self.replica_error.get() {
                return None;
            }
            let now = Utc::now();
            let running = self.running.borrow();
            Some(
                self.requests
                    .borrow()
                    .iter()
                    .filter(|p| {
                        !self.answered_ids.borrow().contains(&p.id)
                            && (now - p.since < REQUEST_MAX_AGE
                                || p.target
                                    .as_deref()
                                    .is_some_and(|t| Some(t) == running.as_deref()))
                    })
                    .cloned()
                    .collect(),
            )
        }
        fn settled(&self, target: &str) -> Option<bool> {
            if self.replica_error.get() {
                return None;
            }
            let (answered, failed) = (self.answered_ids.borrow(), self.failed_ids.borrow());
            Some(settled(
                self.requests
                    .borrow()
                    .iter()
                    .filter(|p| p.target.as_deref() == Some(target))
                    .map(|p| {
                        let ok = answered.contains(&p.id).then(|| !failed.contains(&p.id));
                        (p.since, ok)
                    }),
            ))
        }
        async fn publish(&self, id: &str, r: UpdateResult) -> bool {
            self.log
                .borrow_mut()
                .push(format!("publish {id} ok={}", r.ok()));
            self.results.borrow_mut().push(r);
            if !self.drop_publish.get() {
                if self.results.borrow().last().is_some_and(|r| !r.ok()) {
                    self.failed_ids.borrow_mut().insert(id.to_string());
                }
                self.answered_ids.borrow_mut().insert(id.to_string());
            }
            !self.drop_publish.get()
        }
        async fn ask(&self, target: Option<&str>) -> bool {
            self.log.borrow_mut().push("ask".into());
            if self.ask_fails.get() {
                return false;
            }
            let n = self.asked.get() + 1;
            self.asked.set(n);
            self.asked_targets
                .borrow_mut()
                .push(target.unwrap_or_default().to_string());
            self.requests.borrow_mut().push(Pending {
                id: format!("own{n}"),
                since: Utc::now(),
                target: target.map(String::from),
            });
            true
        }
        fn busy(&self) -> bool {
            self.busy.get()
        }
        fn busy_work(&self) -> Vec<String> {
            vec!["spawn of agent:h/s/x".into()]
        }
        fn note(&self, line: String) {
            self.notes.borrow_mut().push(line);
        }
        async fn warn(&self, text: String) {
            self.log.borrow_mut().push(format!("warn {text}"));
        }
        fn drain(&self, _for_commit: String, _until: tokio::time::Instant, over: bool) -> bool {
            if !over && self.late_merge.take() {
                *self.gate.borrow_mut() = Some("the merge of o/r#7 is under way".into());
                return false;
            }
            self.log.borrow_mut().push("drain".into());
            true
        }
        async fn last_word(&self) {
            self.said_last.set(true);
        }
        fn exit(&self, code: i32) {
            assert!(self.said_last.get(), "no last word before the exit");
            self.log.borrow_mut().push(format!("exit {code}"));
        }
    }

    const POLL: Duration = Duration::from_millis(10);

    fn ctx<'a>(clone: &'a Path, exe: &'a Result<PathBuf>, running: Option<&'a str>) -> Ctx<'a> {
        Ctx {
            me: "h",
            due: None,
            clone,
            exe,
            running,
            poll: POLL,
            drain_max: Duration::from_secs(30),
            gate_drain_max: Duration::from_secs(60),
            check_every: Duration::ZERO,
            takes: Takes::Head,
            program: None,
        }
    }

    fn commit_file(origin: &Path, path: &str, content: &str, message: &str) {
        let file = origin.join(path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(file, content).unwrap();
        sh(origin, &["add", path]);
        sh(origin, &["commit", "-qm", message]);
    }

    fn newer(origin: &Path) {
        commit_file(origin, "src/main.rs", "fn main() {}\n", "two");
    }

    /// What `publish` in CI leaves of `origin`'s head: the tag its release makes.
    fn publish(origin: &Path) -> String {
        let head = sh(origin, &["rev-parse", "HEAD"]);
        sh(origin, &["tag", &format!("build-{head}")]);
        head
    }

    async fn mac_update(clone: &Path, exe: &Path, running: &str) -> Result<Outcome> {
        update_waiting(clone, exe, Some(running), LOCK_WAIT, Takes::Published).await
    }

    /// #1563: with two Mac jobs on main the older commit's build may be published after the
    /// newer one's. A host goes by the order of the commits, and never back.
    #[tokio::test]
    async fn a_build_published_late_takes_no_macos_host_back() {
        let (_t, origin, clone, exe) = fixture();
        let running = publish(&origin);
        newer(&origin);
        let older = sh(&origin, &["rev-parse", "HEAD"]);
        commit_file(&origin, "src/main.rs", "fn main() { }\n", "three");
        let newest = publish(&origin);
        sh(&origin, &["tag", &format!("build-{older}"), &older]);
        let done = mac_update(&clone, &exe, &running).await.unwrap();
        assert_eq!(done, Outcome::Replaced(newest.clone()));
        let after = mac_update(&clone, &exe, &newest).await.unwrap();
        assert_eq!(after, Outcome::Current(newest));
    }

    #[tokio::test]
    async fn a_macos_host_does_not_take_a_commit_without_a_published_build() {
        let (_t, origin, clone, exe) = fixture();
        let first = publish(&origin);
        newer(&origin);
        // A tag under another commit's name, and one that is not CI's, publish nothing.
        sh(&origin, &["tag", &format!("build-{first}x")]);
        sh(&origin, &["tag", "v1"]);
        for running in [Some(first.as_str()), None] {
            let done = update_waiting(&clone, &exe, running, LOCK_WAIT, Takes::Published).await;
            // A host that does not know its commit takes the newest published one.
            match (running, done) {
                // It runs the newest published build: up to date, not refused.
                (Some(running), Ok(Outcome::Current(c))) => assert_eq!(c, running),
                (None, Ok(Outcome::Replaced(commit))) => assert_eq!(commit, first),
                (_, other) => panic!("{running:?}: {other:?}"),
            }
            assert_eq!(sh(&clone, &["rev-parse", "HEAD"]), first);
        }
        // The same commit on a Linux host: taken.
        let second = sh(&origin, &["rev-parse", "HEAD"]);
        assert_eq!(
            update(&clone, &exe, Some(&first)).await.unwrap(),
            Outcome::Replaced(second)
        );
    }

    #[tokio::test]
    async fn a_macos_host_with_no_published_build_at_all_is_refused() {
        let (_t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let err = mac_update(&clone, &exe, &running).await.unwrap_err();
        assert!(format!("{err:#}").contains("published no build"), "{err:#}");
    }

    #[tokio::test]
    async fn a_macos_host_stops_at_the_newest_published_commit() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let built = publish(&origin);
        commit_file(&origin, "src/other.rs", "\n", "three");
        assert_eq!(
            mac_update(&clone, &exe, &first).await.unwrap(),
            Outcome::Replaced(built.clone())
        );
        assert!(std::fs::read_to_string(&exe).unwrap().contains(&built));
        assert_eq!(sh(&clone, &["rev-parse", "HEAD"]), built);
        assert_eq!(
            mac_update(&clone, &exe, &built).await.unwrap(),
            Outcome::Current(built.clone())
        );
        // Past the newest published build, by hand: up to date too, and never back.
        let past = sh(&origin, &["rev-parse", "HEAD"]);
        assert_eq!(
            mac_update(&clone, &exe, &past).await.unwrap(),
            Outcome::Current(past.clone())
        );
    }

    /// A fake `cargo` that notes what it was asked to build, and how.
    fn noting() -> String {
        format!(
            "echo \"$AGENT_FLEET_CLONE $*\" > \"$(dirname \"$0\")/asked\"\n\
             echo \"$AGENT_FLEET_RELEASE\" > \"$(dirname \"$0\")/release\"\n{}",
            builds(r#""$(git -C "$src" rev-parse HEAD)""#)
        )
    }

    /// Running A, published B, the clone at C past B (#1993). The commits change the binary.
    fn pulled_past(reads_clone: bool) -> (tempfile::TempDir, PathBuf, PathBuf, [String; 3]) {
        let (t, origin, clone, exe) = fixture_with(&noting());
        let a = sh(&clone, &["rev-parse", "HEAD"]);
        let source = if reads_clone {
            include_str!("update.rs")
        } else {
            "fn main() {}\n"
        };
        commit_file(&origin, "src/update.rs", source, "b");
        let b = publish(&origin);
        commit_file(&origin, "src/other.rs", "\n", "c");
        let c = sh(&origin, &["rev-parse", "HEAD"]);
        sh(&clone, &["pull", "-q", "--ff-only"]);
        (t, clone, exe, [a, b, c])
    }

    fn work_dirs(exe: &Path) -> usize {
        std::fs::read_dir(exe.parent().unwrap())
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with(".agent-fleet-update-")
            })
            .count()
    }

    #[tokio::test]
    async fn a_clone_pulled_past_the_published_build_does_not_hold_a_macos_host_back() {
        let (_t, clone, exe, [a, b, c]) = pulled_past(true);
        assert_eq!(
            mac_update(&clone, &exe, &a).await.unwrap(),
            Outcome::Replaced(b.clone())
        );
        assert!(std::fs::read_to_string(&exe).unwrap().contains(&b));
        assert_eq!(sh(&clone, &["rev-parse", "HEAD"]), c, "the clone stays");
        assert_eq!(sh(&clone, &["symbolic-ref", "--short", "HEAD"]), "main");
        assert_eq!(sh(&clone, &["status", "--porcelain"]), "");
        assert_eq!(sh(&clone, &["worktree", "list"]).lines().count(), 1);
        let asked = std::fs::read_to_string(exe.with_file_name("asked")).unwrap();
        assert!(
            asked.starts_with(&format!("{} install --target-dir ", clone.display())),
            "{asked}"
        );
        assert_eq!(work_dirs(&exe), 0);
    }

    #[tokio::test]
    async fn a_clone_somebody_holds_refuses_and_a_commit_that_loses_its_clone_is_not_built() {
        let (_t, clone, exe, [a, ..]) = pulled_past(true);
        let refused = async |why: &str| {
            let err = mac_update(&clone, &exe, &a).await.unwrap_err();
            assert!(format!("{err:#}").contains(why), "{why}: {err:#}");
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
            assert_eq!(work_dirs(&exe), 0);
        };
        sh(&clone, &["commit", "-q", "--allow-empty", "-m", "local"]);
        std::fs::write(clone.join("src/other.rs"), "local\n").unwrap();
        refused("uncommitted changes").await;
        sh(&clone, &["commit", "-qam", "local"]);
        refused("commits origin/main does not have").await;
        sh(&clone, &["reset", "-q", "--hard", "origin/main"]);
        sh(&clone, &["checkout", "-qb", "feature"]);
        refused("not main").await;
        sh(&clone, &["checkout", "-q", "--detach"]);
        refused("not on a branch").await;

        let (_t, clone, exe, [a, ..]) = pulled_past(false);
        let err = mac_update(&clone, &exe, &a).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("cannot be built from a tree apart"),
            "{err:#}"
        );
        assert_eq!(work_dirs(&exe), 0);
    }

    const RELEASE: Takes = Takes::Release { built: false };

    fn tag(origin: &Path, name: &str) {
        sh(origin, &["tag", name]);
    }

    /// What `release-build.yml` leaves behind is what a Mac on releases asks for.
    #[tokio::test]
    async fn a_mac_on_releases_takes_a_release_by_the_mark_the_release_leaves() {
        let workflow = include_str!("../.github/workflows/release-build.yml");
        for part in [
            "tag=\"build-$GITHUB_SHA\"",
            "gh release create \"$tag\" agent-fleet-*",
        ] {
            assert!(workflow.contains(part), "{part}");
        }
        let (_t, origin, clone, exe) = fixture();
        let a = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let head = sh(&origin, &["rev-parse", "HEAD"]);
        tag(&origin, "0.1.3");
        let mac = Takes::Release { built: true };
        let take = || update_waiting(&clone, &exe, Some(&a), LOCK_WAIT, mac.clone());
        assert_eq!(take().await.unwrap(), Outcome::Current(a.clone()));
        tag(&origin, &format!("build-{head}"));
        assert_eq!(take().await.unwrap(), Outcome::Replaced(head));
    }

    #[tokio::test]
    async fn a_host_that_follows_releases_takes_the_highest_one_after_its_commit_and_no_other() {
        let (_t, origin, clone, exe) = fixture();
        let a = sh(&clone, &["rev-parse", "HEAD"]);
        tag(&origin, "v0.1.1");
        newer(&origin);
        let take = |running: String| {
            let (clone, exe) = (clone.clone(), exe.clone());
            async move { update_waiting(&clone, &exe, Some(&running), LOCK_WAIT, RELEASE).await }
        };
        // A merge alone moves nothing.
        assert_eq!(take(a.clone()).await.unwrap(), Outcome::Current(a.clone()));
        assert_eq!(sh(&clone, &["rev-parse", "HEAD"]), a);
        let b = sh(&origin, &["rev-parse", "HEAD"]);
        // Annotated, and without the `v`; `0.1.10` is past `0.1.9`.
        sh(&origin, &["tag", "-a", "0.1.10", "-m", "r"]);
        commit_file(&origin, "src/other.rs", "\n", "three");
        tag(&origin, "v0.1.9");
        commit_file(&origin, "src/more.rs", "\n", "four");
        for not_a_release in ["build-x", "0.2", "1.0.0-rc1"] {
            tag(&origin, not_a_release);
        }
        // A release of a commit that is not on main.
        sh(&origin, &["checkout", "-q", "-b", "side"]);
        commit_file(&origin, "src/side.rs", "\n", "side");
        tag(&origin, "9.0.0");
        sh(&origin, &["checkout", "-q", "main"]);
        assert_eq!(take(a).await.unwrap(), Outcome::Replaced(b.clone()));
        assert_eq!(sh(&clone, &["rev-parse", "HEAD"]), b);
        // The higher number is the older commit: from it, only what comes after counts.
        let c = sh(&origin, &["rev-parse", "v0.1.9"]);
        assert_eq!(take(b).await.unwrap(), Outcome::Replaced(c.clone()));
        assert_eq!(take(c.clone()).await.unwrap(), Outcome::Current(c));
        // Past the newest release: it waits, and never goes back.
        let head = sh(&origin, &["rev-parse", "HEAD"]);
        sh(&clone, &["pull", "-q", "--ff-only"]);
        assert_eq!(
            take(head.clone()).await.unwrap(),
            Outcome::Current(head.clone())
        );
    }

    #[tokio::test]
    async fn a_release_with_no_published_build_is_not_taken_where_only_tested_code_runs() {
        let (_t, origin, clone, _exe) = fixture();
        let a = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let built = publish(&origin);
        tag(&origin, "0.1.2");
        commit_file(&origin, "src/other.rs", "\n", "three");
        tag(&origin, "0.1.3");
        let pushed = sh(&origin, &["rev-parse", "HEAD"]);
        fetch_main(&clone).await.unwrap();
        for (only_built, want) in [(true, &built), (false, &pushed)] {
            let got = newest_release(&clone, Some(&a), only_built).await.unwrap();
            assert_eq!(got.map(|(_, c)| c).as_ref(), Some(want), "{only_built}");
        }
    }

    fn held(release: &str, commit: &str) -> Takes {
        Takes::Held {
            hold: HeldRelease {
                release: release.into(),
                commit: commit.into(),
                since: Utc::now() - chrono::Duration::days(2),
            },
            built: false,
        }
    }

    /// The case the hold is for: a host on `main` past a release goes back to it, and stays.
    #[tokio::test]
    async fn a_held_host_goes_back_to_the_release_and_takes_nothing_newer() {
        let (_t, origin, clone, exe) = fixture_with(&noting());
        // A release that can be built from a tree apart, as 0.1.5 is.
        commit_file(
            &origin,
            "src/main.rs",
            &format!("// {NAMES_ITS_CLONE}\n"),
            "two",
        );
        let release = sh(&origin, &["rev-parse", "HEAD"]);
        tag(&origin, "0.1.5");
        commit_file(&origin, "src/other.rs", "\n", "three");
        let main = sh(&origin, &["rev-parse", "HEAD"]);
        sh(&clone, &["pull", "-q"]);
        let takes = held("0.1.5", &release);
        fetch_main(&clone).await.unwrap();
        let target = behind(&clone, Some(&main), &takes).await.unwrap();
        assert_eq!(target.as_ref(), Some(&release));
        let done = update_waiting(&clone, &exe, Some(&main), LOCK_WAIT, takes.clone()).await;
        assert_eq!(done.unwrap(), Outcome::Replaced(release.clone()));
        let asked = std::fs::read_to_string(exe.with_file_name("release")).unwrap();
        assert_eq!(asked.trim(), "0.1.5");
        assert_eq!(sh(&clone, &["rev-parse", "HEAD"]), main, "the clone stays");
        // At the held commit: not behind, and main moving on changes nothing.
        commit_file(&origin, "src/other.rs", "\n\n", "four");
        tag(&origin, "0.1.6");
        fetch_main(&clone).await.unwrap();
        assert_eq!(behind(&clone, Some(&release), &takes).await.unwrap(), None);
        let done = update_waiting(&clone, &exe, Some(&release), LOCK_WAIT, takes).await;
        assert_eq!(done.unwrap(), Outcome::Current(release));
    }

    #[tokio::test]
    async fn a_hold_takes_only_that_release_of_that_commit() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let second = sh(&origin, &["rev-parse", "HEAD"]);
        tag(&origin, "0.1.5");
        // No such release, a release of another commit (a tag moved since), no published build.
        for takes in [
            held("0.1.4", &second),
            held("0.1.5", &first),
            Takes::Held {
                hold: match held("0.1.5", &second) {
                    Takes::Held { hold, .. } => hold,
                    _ => unreachable!(),
                },
                built: true,
            },
        ] {
            let err = update_waiting(&clone, &exe, Some(&first), LOCK_WAIT, takes.clone())
                .await
                .unwrap_err();
            assert!(format!("{err:#}").starts_with(PINNED), "{takes:?}: {err:#}");
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old", "{takes:?}");
        }
    }

    /// A request for another commit is told of the hold, and is no failed try.
    #[tokio::test]
    async fn a_request_to_another_commit_is_answered_that_the_host_is_held() {
        let (_t, origin, clone, exe) = fixture();
        let release = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let main = sh(&origin, &["rev-parse", "HEAD"]);
        let exe = Ok(exe);
        let io = Fake::default();
        io.requests.borrow_mut().push(Pending {
            id: "r1".into(),
            since: Utc::now(),
            target: Some(main),
        });
        let c = Ctx {
            takes: held("0.1.5", &release),
            ..ctx(&clone, &exe, Some(&release))
        };
        tick(&io, &c, &mut HostUpdates::default()).await;
        let results = io.results.borrow();
        let error = results[0].error().unwrap();
        assert!(
            error.starts_with(PINNED) && error.contains("0.1.5"),
            "{error}"
        );
        let failed = HostUpdate::Failed {
            commit: None,
            error: Some(error.into()),
        };
        assert_eq!(answered_ok(Some(&failed), "t"), None);
    }

    /// A target answered ok before the host was taken back from it is asked again: else a hold
    /// let go would leave the host where it was.
    #[test]
    fn what_was_taken_before_a_hold_took_it_back_is_not_settled() {
        use crate::state::Update;
        let now = Utc::now();
        let answered = |ago: i64, target: &str, commit: &str| Update {
            by: "host:h".into(),
            since: now - chrono::Duration::hours(ago),
            host: Some("h".into()),
            target: Some(target.into()),
            results: [(
                "h".to_string(),
                HostUpdate::Updated {
                    commit: Some(commit.into()),
                },
            )]
            .into(),
        };
        let mut s = State::default();
        s.updates.insert("new".into(), answered(3, "new", "new"));
        assert!(settled_for(&s, "h", "new"), "a hand rollback keeps it so");
        s.updates.insert("back".into(), answered(2, "old", "old"));
        assert!(!settled_for(&s, "h", "new"));
        assert!(settled_for(&s, "h", "old"));
        s.updates.insert("again".into(), answered(1, "new", "new"));
        assert!(settled_for(&s, "h", "new"));
        assert!(!settled_for(&s, "h", "old"), "and the next hold of it");
    }

    #[test]
    fn a_hold_is_read_whole_or_not_at_all() {
        let t = tempfile::tempdir().unwrap();
        let read = |hold: &str| {
            let toml = format!("[update]\nfollow = \"releases\"\nhold = {hold}\n");
            std::fs::write(t.path().join("fleet.toml"), toml).unwrap();
            crate::fleet_config::update_config(t.path())
        };
        let commit = "0".repeat(40);
        let since = "since = \"2026-12-27T10:00:00Z\"";
        let good = format!("{{ release = \"0.1.5\", commit = \"{commit}\", {since} }}");
        let config = read(&good).unwrap();
        assert!(matches!(Takes::here(config), Takes::Held { .. }));
        for wrong in [
            "\"0.1.5\"".to_string(),
            format!("{{ release = \"0.1.5\", {since} }}"),
            format!("{{ release = \"main\", commit = \"{commit}\", {since} }}"),
            format!("{{ release = \"0.1.5\", commit = \"0ba9f81\", {since} }}"),
            good.replace(" }", ", until = 1 }"),
        ] {
            assert!(read(&wrong).is_err(), "{wrong}");
        }
    }

    #[tokio::test]
    async fn the_timer_of_a_host_that_follows_releases_is_behind_only_a_release() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        let c = Ctx {
            takes: RELEASE,
            ..ctx(&clone, &exe, Some(&first))
        };
        let mut t = Timer::default();
        timer(&io, &c, &mut t).await;
        assert!(io.asked_targets.borrow().is_empty());
        assert!(
            t.behind_since.is_none(),
            "main alone is nothing to be behind"
        );
        tag(&origin, "0.1.2");
        let release = sh(&origin, &["rev-parse", "HEAD"]);
        commit_file(&origin, "src/other.rs", "\n", "three");
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.asked_targets.borrow(), [release]);
        assert!(t.reported(Utc::now()).is_some());
    }

    #[test]
    fn a_recorded_clone_is_believed_only_when_it_is_of_this_repository() {
        let t = tempfile::tempdir().unwrap();
        let record = t.path().join(CLONE_RECORD);
        let compiled = Path::new("/compiled/in");
        let read = || believed(record_in(&record), compiled);
        assert_eq!(read(), compiled, "no record: as before");

        let repo = |name: &str, origin: &str| {
            let dir = t.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            sh(&dir, &["init", "-q"]);
            sh(&dir, &["remote", "add", "origin", origin]);
            dir
        };
        let ours = repo("ours", &format!("{}.git", env!("CARGO_PKG_REPOSITORY")));
        let other = repo("other", "https://github.com/someone/else.git");
        for (named, want) in [
            (ours.clone(), ours),
            (other, compiled.to_path_buf()),
            (t.path().join("gone"), compiled.to_path_buf()),
            (PathBuf::from("relative"), compiled.to_path_buf()),
        ] {
            std::fs::write(&record, format!("{}\n", named.display())).unwrap();
            assert_eq!(read(), want, "{named:?}");
        }
    }

    #[test]
    fn only_a_record_or_a_wrong_setting_is_said_unasked_where_there_is_no_clone() {
        let t = tempfile::tempdir().unwrap();
        let (clone, none) = (t.path().join("clone"), t.path().join("none"));
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let ok = || Ok(Default::default());
        assert_eq!(
            round(ok(), None, &clone),
            Round::Take(UpdateConfig::default())
        );
        // A record not believed, with the compiled clone there: that one counts.
        assert_eq!(
            round(ok(), Some(&none), &clone),
            Round::Take(UpdateConfig::default())
        );
        // No record, no clone: the desktop app's program. Silent until asked.
        let Round::Refuse(why) = round(ok(), None, &none) else {
            panic!("said unasked");
        };
        assert!(why.contains("there is no clone at"), "{why}");
        // A record that names no clone of this program: somebody meant it to work.
        let gone = t.path().join("gone");
        let Round::Say(why) = round(ok(), Some(&gone), &none) else {
            panic!("kept quiet");
        };
        assert!(why.contains(CLONE_RECORD) && why.contains("gone"), "{why}");
        let wrong = round(Err(anyhow::anyhow!("[update] is wrong")), None, &none);
        assert_eq!(wrong, Round::Say("[update] is wrong".into()));
    }

    /// GitHub as a download sees it: each path's body, else 404; and a `gh` that says what
    /// `verdict` holds of a check.
    struct Hub {
        program: Download,
        files: Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>>,
        verdict: PathBuf,
    }

    async fn github(dir: &Path) -> Hub {
        let files: Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>> = Default::default();
        let served = files.clone();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let found = served.lock().unwrap().get(uri.path()).cloned();
            async move {
                match found {
                    Some(body) => (axum::http::StatusCode::OK, body),
                    None => (axum::http::StatusCode::NOT_FOUND, Vec::new()),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (gh, verdict) = (dir.join("gh"), dir.join("verdict"));
        std::fs::write(&verdict, "").unwrap();
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in *--help) echo '--bundle --signer-workflow --signer-digest --source-ref --source-digest'; exit 0;; esac\necho \"$*\" >>\"$0.asked\"\n[ -s '{0}' ] || exit 0\ncat '{0}' >&2\nexit 1\n",
                verdict.display()
            ),
        );
        Hub {
            program: Download {
                gh,
                web: at.clone(),
                api: at,
                slug: "o/r".into(),
                asset: "agent-fleet-test",
                reads_clone: String::new(),
            },
            files,
            verdict,
        }
    }

    impl Hub {
        /// The program of `commit` on the release `tag`, and its attestation.
        fn attach(&self, tag: &str, commit: &str) {
            let body = format!("#!/bin/sh\necho agent-fleet 0.1.0 {commit}\n").into_bytes();
            let digest: String = ring::digest::digest(&ring::digest::SHA256, &body)
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let mut files = self.files.lock().unwrap();
            files.insert(
                format!("/o/r/releases/download/{tag}/agent-fleet-test"),
                body,
            );
            files.insert(
                format!("/repos/o/r/attestations/sha256:{digest}"),
                br#"{"attestations":[{"bundle":{"mediaType":"m"}}]}"#.to_vec(),
            );
        }
    }

    async fn download(
        clone: &Path,
        exe: &Path,
        running: &str,
        hub: &Hub,
        takes: Takes,
    ) -> Result<Outcome> {
        let no_queue = None::<std::future::Ready<Result<Option<Held>>>>;
        let program = Some(&hub.program);
        update_seated(
            clone,
            exe,
            Some(running),
            LOCK_WAIT,
            takes,
            no_queue,
            program,
        )
        .await
    }

    /// A release of `origin` that can be built, main past it, and a clone at main. Returns the
    /// release's commit and main's.
    fn released(origin: &Path, clone: &Path, version: &str) -> (String, String) {
        let source = format!("// {NAMES_ITS_CLONE}\n");
        commit_file(origin, "src/main.rs", &source, "two");
        let release = sh(origin, &["rev-parse", "HEAD"]);
        tag(origin, version);
        commit_file(origin, "src/other.rs", "\n", "three");
        sh(clone, &["pull", "-q"]);
        (release, sh(origin, &["rev-parse", "HEAD"]))
    }

    /// A held release whose program reads the clone record is taken as its ready program.
    #[tokio::test]
    async fn a_held_release_that_reads_its_clone_is_downloaded() {
        let (t, origin, clone, exe) = fixture_with(&noting());
        let (release, main) = released(&origin, &clone, "0.1.6");
        let mut hub = github(t.path()).await;
        hub.program.reads_clone = release.clone();
        hub.attach("0.1.6", &release);
        let takes = held("0.1.6", &release);
        let done = download(&clone, &exe, &main, &hub, takes).await.unwrap();
        assert_eq!(done, Outcome::Replaced(release.clone()));
        assert!(std::fs::read_to_string(&exe).unwrap().contains(&release));
        assert!(exe.with_file_name(CLONE_RECORD).exists());
        assert!(!exe.with_file_name("release").exists(), "nothing built");
    }

    /// An older program, taken as a file, would find no clone and never update again.
    #[tokio::test]
    async fn a_held_release_that_does_not_read_its_clone_is_built() {
        let (t, origin, clone, exe) = fixture_with(&noting());
        let (release, main) = released(&origin, &clone, "0.1.5");
        let mut hub = github(t.path()).await;
        hub.program.reads_clone = main.clone();
        hub.attach("0.1.5", &release);
        let takes = held("0.1.5", &release);
        let done = download(&clone, &exe, &main, &hub, takes).await.unwrap();
        assert_eq!(done, Outcome::Replaced(release));
        let built = std::fs::read_to_string(exe.with_file_name("release")).unwrap();
        assert_eq!(built.trim(), "0.1.5");
    }

    #[tokio::test]
    async fn a_held_release_with_no_program_or_no_answer_is_built() {
        for answers in [true, false] {
            let (t, origin, clone, exe) = fixture_with(&noting());
            let (release, main) = released(&origin, &clone, "0.1.6");
            let mut hub = github(t.path()).await;
            hub.program.reads_clone = release.clone();
            if !answers {
                hub.program.web = "http://127.0.0.1:1".into();
                hub.program.api = "http://127.0.0.1:1".into();
            }
            let takes = held("0.1.6", &release);
            let done = download(&clone, &exe, &main, &hub, takes).await.unwrap();
            assert_eq!(done, Outcome::Replaced(release), "answers {answers}");
            assert!(exe.with_file_name("release").exists(), "answers {answers}");
        }
    }

    /// CI's `linux-<commit>` of the commit `origin` is at.
    fn program_published(origin: &Path) -> String {
        let commit = sh(origin, &["rev-parse", "HEAD"]);
        sh(origin, &["tag", "-f", &format!("linux-{commit}")]);
        commit
    }

    /// #2374: the program takes the running one's place, with its clone named first, and the old
    /// one, which reads its compiled path, still finds it after going back.
    #[tokio::test]
    async fn a_checked_download_is_swapped_in_with_its_clone_recorded() {
        let (t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let built = program_published(&origin);
        let hub = github(t.path()).await;
        hub.attach(&format!("linux-{built}"), &built);
        let before = std::fs::read(&exe).unwrap();
        assert_eq!(
            download(&clone, &exe, &running, &hub, Takes::Head)
                .await
                .unwrap(),
            Outcome::Replaced(built.clone())
        );
        assert!(std::fs::read_to_string(&exe).unwrap().contains(&built));
        assert_eq!(
            std::fs::read(exe.with_file_name("agent-fleet.prev")).unwrap(),
            before
        );
        let record = exe.with_file_name(CLONE_RECORD);
        assert_eq!(record_in(&record), Some(clone.canonicalize().unwrap()));
        // What `.prev` reads: its compiled path, which is this clone.
        assert_eq!(clone_from_record(&record, &clone), clone);
        let asked = std::fs::read_to_string(t.path().join("gh.asked")).unwrap();
        for flag in [
            "--repo o/r",
            "--signer-workflow o/r/.github/workflows/rust.yml",
            "--source-ref refs/heads/main",
            &format!("--signer-digest {built}"),
            &format!("--source-digest {built}"),
            "--deny-self-hosted-runners",
        ] {
            assert!(asked.contains(flag), "{flag}: {asked}");
        }
    }

    fn clone_from_record(record: &Path, compiled: &Path) -> PathBuf {
        kept_clone(&mut None, record, compiled)
    }

    /// CI builds one program at a time, so the newest published commit may have none.
    #[tokio::test]
    async fn the_newest_commit_with_a_program_is_taken() {
        let (t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let with = program_published(&origin);
        commit_file(&origin, "src/main.rs", "fn main() { }\n", "three");
        program_published(&origin);
        let hub = github(t.path()).await;
        hub.attach(&format!("linux-{with}"), &with);
        assert_eq!(
            download(&clone, &exe, &running, &hub, Takes::Head)
                .await
                .unwrap(),
            Outcome::Replaced(with)
        );
    }

    /// A failed check installs nothing and builds nothing: the fake cargo would have replaced it.
    #[tokio::test]
    async fn a_download_that_fails_its_check_is_neither_installed_nor_built() {
        let (t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let built = program_published(&origin);
        let hub = github(t.path()).await;
        hub.attach(&format!("linux-{built}"), &built);
        std::fs::write(
            &hub.verdict,
            "Error: verifying with issuer \"sigstore.dev\"",
        )
        .unwrap();
        let before = std::fs::read(&exe).unwrap();
        let err = download(&clone, &exe, &running, &hub, Takes::Head)
            .await
            .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.starts_with(BAD_PROGRAM), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), before);
        assert!(!exe.with_file_name(CLONE_RECORD).exists());
        let left = std::fs::read_dir(exe.parent().unwrap())
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with(".agent-fleet-update-")
            })
            .count();
        assert_eq!(left, 0, "the refused file is removed");
        // Once: not fetched again, not built, and not told as a new failure.
        let again = download(&clone, &exe, &running, &hub, Takes::Head)
            .await
            .unwrap_err();
        assert!(
            format!("{again:#}").starts_with(REFUSED_BEFORE),
            "{again:#}"
        );
        let asked = std::fs::read_to_string(t.path().join("gh.asked")).unwrap();
        assert_eq!(asked.lines().count(), 1, "{asked}");
        assert_eq!(std::fs::read(&exe).unwrap(), before);
    }

    /// #2374: a host following releases takes the release's own file, checked against the
    /// release's run; a tag off `main` is not even fetched.
    #[tokio::test]
    async fn a_releases_own_file_is_taken_and_a_release_off_main_is_refused() {
        let (t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let released = sh(&origin, &["rev-parse", "HEAD"]);
        sh(&origin, &["tag", "0.2.0"]);
        sh(&origin, &["checkout", "-q", "-b", "side"]);
        commit_file(&origin, "src/main.rs", "fn main() { loop {} }\n", "side");
        let off = sh(&origin, &["rev-parse", "HEAD"]);
        sh(&origin, &["tag", "0.3.0"]);
        sh(&origin, &["checkout", "-q", "main"]);
        let hub = github(t.path()).await;
        hub.attach("0.3.0", &off);
        hub.attach("0.2.0", &released);
        let takes = Takes::Release { built: false };
        assert_eq!(
            download(&clone, &exe, &running, &hub, takes).await.unwrap(),
            Outcome::Replaced(released.clone())
        );
        let asked = std::fs::read_to_string(t.path().join("gh.asked")).unwrap();
        assert_eq!(asked.lines().count(), 1, "{asked}");
        for flag in [
            "--signer-workflow o/r/.github/workflows/release-build.yml",
            "--source-ref refs/heads/release-candidate/0.2.0",
            &format!("--signer-digest {released}"),
            &format!("--source-digest {released}"),
        ] {
            assert!(asked.contains(flag), "{flag}: {asked}");
        }
    }

    /// GitHub out of reach is no failed check and no build: the next look tries again.
    #[tokio::test]
    async fn an_unreached_github_installs_and_builds_nothing_and_is_asked_again() {
        let (t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let built = program_published(&origin);
        let hub = github(t.path()).await;
        hub.attach(&format!("linux-{built}"), &built);
        std::fs::write(&hub.verdict, "dial tcp: lookup api.github.com").unwrap();
        let before = std::fs::read(&exe).unwrap();
        let err = download(&clone, &exe, &running, &hub, Takes::Head)
            .await
            .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.starts_with(NOT_FETCHED), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), before);
        let failed = HostUpdate::Failed {
            commit: None,
            error: Some(err),
        };
        assert_eq!(answered_ok(Some(&failed), &built), None);
    }

    /// The words are `gh` 2.108's. With no network or an unwritable home it checks nothing.
    #[tokio::test]
    async fn only_a_refusal_of_gh_is_a_failed_check() {
        let none =
            "error creating Sigstore verifier: no valid Sigstore verifiers could be initialized";
        for (said, refused) in [
            (none, false),
            ("context deadline exceeded", false),
            ("Error: expected something else", false),
            ("Error: verifying with issuer \"sigstore.dev\"", true),
            (
                "Error: expected SourceRepositoryRef to be refs/heads/main, got refs/heads/x",
                true,
            ),
            (
                "Error: expected BuildSignerDigest to be 1111, got 0ba9",
                true,
            ),
            (
                "Error: expected SourceRepositoryDigest to be 1111, got 0ba9",
                true,
            ),
        ] {
            let (t, origin, clone, exe) = fixture();
            let running = sh(&clone, &["rev-parse", "HEAD"]);
            newer(&origin);
            let built = program_published(&origin);
            let hub = github(t.path()).await;
            hub.attach(&format!("linux-{built}"), &built);
            std::fs::write(&hub.verdict, said).unwrap();
            let err = download(&clone, &exe, &running, &hub, Takes::Head)
                .await
                .unwrap_err();
            let err = format!("{err:#}");
            let begins = if refused { BAD_PROGRAM } else { NOT_FETCHED };
            assert!(err.starts_with(begins), "{said}: {err}");
        }
    }

    /// No file, or no way to check one: built, as before.
    #[tokio::test]
    async fn with_no_program_or_no_way_to_check_it_the_host_builds() {
        for case in ["no file", "no gh"] {
            let (t, origin, clone, exe) = fixture();
            let running = sh(&clone, &["rev-parse", "HEAD"]);
            newer(&origin);
            let built = program_published(&origin);
            let mut hub = github(t.path()).await;
            if case != "no file" {
                hub.attach(&format!("linux-{built}"), &built);
            }
            if case == "no gh" {
                hub.program.gh = t.path().join("none");
            }
            assert_eq!(
                download(&clone, &exe, &running, &hub, Takes::Head)
                    .await
                    .unwrap(),
                Outcome::Replaced(built.clone()),
                "{case}"
            );
            assert!(!exe.with_file_name(CLONE_RECORD).exists(), "{case}: built");
        }
    }

    /// #2696: a red or unfinished head is not built. An older commit ahead that CI marked is.
    #[tokio::test]
    async fn a_host_of_main_builds_the_newest_proved_commit_not_the_head() {
        let (_t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let proved = program_published(&origin);
        commit_file(&origin, "src/main.rs", "fn main() { loop {} }\n", "red");
        assert_eq!(
            update(&clone, &exe, Some(&running)).await.unwrap(),
            Outcome::Replaced(proved.clone())
        );
        // Nothing marked ahead of it: it stays, and says how a person goes on.
        let before = std::fs::read(&exe).unwrap();
        let err = update(&clone, &exe, Some(&proved)).await.unwrap_err();
        let err = format!("{err:#}");
        assert!(err.starts_with(HELD), "{err}");
        assert!(err.contains("copy the running program aside"), "{err}");
        assert_eq!(std::fs::read(&exe).unwrap(), before);
        let failed = HostUpdate::Failed {
            commit: None,
            error: Some(err),
        };
        assert_eq!(answered_ok(Some(&failed), "t"), None);
        // A commit of its own past the newest tag: never back.
        let ahead = sh(&origin, &["rev-parse", "HEAD"]);
        commit_file(
            &origin,
            "src/main.rs",
            "fn main() { todo!() }\n",
            "unproved",
        );
        let err = update(&clone, &exe, Some(&ahead)).await.unwrap_err();
        assert!(format!("{err:#}").starts_with(HELD), "{err:#}");
    }

    #[tokio::test]
    async fn the_timer_asks_for_the_proved_commit_and_for_nothing_when_none_is() {
        let (_t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        sh(&origin, &["tag", &format!("linux-{running}")]);
        newer(&origin);
        let exe = Ok(exe);
        let (io, mut t) = (Fake::default(), Timer::default());
        let c = ctx(&clone, &exe, Some(&running));
        timer(&io, &c, &mut t).await;
        assert!(io.asked_targets.borrow().is_empty());
        let proved = program_published(&origin);
        commit_file(&origin, "src/main.rs", "fn main() { loop {} }\n", "red");
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.asked_targets.borrow(), vec![proved]);
    }

    #[test]
    fn a_failed_check_is_done_with_and_an_older_program_leaves_the_target_open() {
        let bad = HostUpdate::Failed {
            commit: None,
            error: Some(format!("{BAD_PROGRAM}: of abc")),
        };
        assert_eq!(answered_ok(Some(&bad), "t"), Some(true));
        let updated = |c: &str| HostUpdate::Updated {
            commit: Some(c.into()),
        };
        assert_eq!(answered_ok(Some(&updated("t")), "t"), Some(true));
        assert_eq!(answered_ok(Some(&updated("older")), "t"), None);
    }

    #[test]
    fn a_believed_clone_is_kept_until_the_record_changes() {
        let t = tempfile::tempdir().unwrap();
        let record = t.path().join(CLONE_RECORD);
        let compiled = Path::new("/compiled/in");
        let mut kept = None;
        assert_eq!(kept_clone(&mut kept, &record, compiled), compiled);
        let dir = t.path().join("ours");
        std::fs::create_dir(&dir).unwrap();
        sh(&dir, &["init", "-q"]);
        sh(
            &dir,
            &["remote", "add", "origin", env!("CARGO_PKG_REPOSITORY")],
        );
        std::fs::write(&record, dir.display().to_string()).unwrap();
        assert_eq!(kept_clone(&mut kept, &record, compiled), dir);
        // Not asked again: the clone's `origin` is not read while the record stands.
        sh(&dir, &["remote", "remove", "origin"]);
        assert_eq!(kept_clone(&mut kept, &record, compiled), dir);
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&record)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(kept_clone(&mut kept, &record, compiled), compiled);
    }

    #[test]
    fn the_update_setting_is_main_unless_the_machine_asks_for_releases() {
        let t = tempfile::tempdir().unwrap();
        let read = || crate::fleet_config::update_config(t.path()).map(|c| c.follow);
        assert_eq!(read().unwrap(), Follows::Main, "no fleet.toml");
        for (toml, want) in [
            ("", Follows::Main),
            ("[update]\n", Follows::Main),
            ("[update]\nfollow = \"main\"\n", Follows::Main),
            ("[update]\nfollow = \"releases\"\n", Follows::Releases),
        ] {
            std::fs::write(t.path().join("fleet.toml"), toml).unwrap();
            assert_eq!(read().unwrap(), want, "{toml:?}");
        }
        // The key of #2374, accepted before anything reads it; without it, the old shape.
        for (toml, want) in [
            ("[update]\nfollow = \"releases\"\n", None),
            ("[update]\ndownload = false\n", Some(false)),
        ] {
            std::fs::write(t.path().join("fleet.toml"), toml).unwrap();
            let config = crate::fleet_config::update_config(t.path()).unwrap();
            assert_eq!(config.download, want, "{toml:?}");
        }
        // A mistake in another table, or a key of a newer version, is not this setting's.
        for (update, want) in [
            ("", Follows::Main),
            ("[update]\nfollow = \"releases\"\n", Follows::Releases),
        ] {
            let toml = format!("[doctor]\nnot_a_key = 1\n[newer]\nx = 1\n{update}");
            std::fs::write(t.path().join("fleet.toml"), &toml).unwrap();
            assert_eq!(read().unwrap(), want, "{toml:?}");
        }
        for (wrong, names) in [
            ("[update]\nfollow = \"release\"\n", "[update]"),
            ("[update]\nfolow = \"releases\"\n", "folow"),
            ("update = 1\n", "[update]"),
            ("[update\n", "fleet.toml"),
        ] {
            std::fs::write(t.path().join("fleet.toml"), wrong).unwrap();
            let err = format!("{:#}", read().unwrap_err());
            assert!(err.contains(names), "{wrong:?}: {err}");
        }
    }

    #[tokio::test]
    async fn a_host_that_cannot_read_the_setting_says_so_where_doctor_looks() {
        let io = Fake::default();
        io.ask_fails.set(true);
        let mut told = None;
        take_nothing(&io, "h", Some("abc"), "bad [update]", &mut told).await;
        assert!(told.is_none(), "not written: asked again");
        io.ask_fails.set(false);
        take_nothing(&io, "h", Some("abc"), "bad [update]", &mut told).await;
        take_nothing(&io, "h", Some("abc"), "bad [update]", &mut told).await;
        assert_eq!(io.asked.get(), 1, "one request per reason");
        let results = io.results.borrow().clone();
        assert_eq!(results.len(), 1, "{results:?}");
        assert!(results[0].error().unwrap().starts_with("bad [update]; "));
        take_nothing(&io, "h", Some("abc"), "another reason", &mut told).await;
        assert_eq!(io.asked.get(), 2);
    }

    #[tokio::test]
    async fn a_clone_pulled_past_a_release_does_not_hold_a_host_back() {
        let (_t, clone, exe, [a, b, c]) = pulled_past(true);
        sh(
            &clone,
            &["push", "-q", "origin", &format!("{b}:refs/tags/v0.1.2")],
        );
        assert_eq!(
            update_waiting(&clone, &exe, Some(&a), LOCK_WAIT, RELEASE)
                .await
                .unwrap(),
            Outcome::Replaced(b)
        );
        assert_eq!(sh(&clone, &["rev-parse", "HEAD"]), c, "the clone stays");
        let told = std::fs::read_to_string(exe.with_file_name("release")).unwrap();
        assert_eq!(told, "0.1.2\n");
    }

    #[test]
    fn this_source_reads_the_clone_it_is_told() {
        assert!(include_str!("update.rs").contains(NAMES_ITS_CLONE));
    }

    #[tokio::test]
    async fn a_macos_host_needs_no_published_build_for_what_it_does_not_build() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        commit_file(&origin, "README.md", "docs\n", "docs");
        assert!(matches!(
            mac_update(&clone, &exe, &first).await.unwrap(),
            Outcome::Skipped { .. }
        ));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
    }

    #[tokio::test]
    async fn the_timer_of_a_macos_host_asks_only_for_a_published_commit() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        let c = Ctx {
            takes: Takes::Published,
            ..ctx(&clone, &exe, Some(&first))
        };
        let mut t = Timer::default();
        timer(&io, &c, &mut t).await;
        assert!(io.asked_targets.borrow().is_empty());
        let since = t.behind_since.expect("behind all the same");
        assert_eq!(t.reported(since), None, "CI is still at work");
        assert_eq!(t.reported(since + PUBLISH_WAIT), Some(since));
        let built = publish(&origin);
        commit_file(&origin, "src/other.rs", "\n", "three");
        t.last = None;
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.asked_targets.borrow(), [built]);
        assert!(t.reported(Utc::now()).is_some(), "there is one to take");
    }

    #[tokio::test]
    async fn the_exit_waits_for_the_work_in_flight_and_nothing_new_starts() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        io.busy.set(true);
        let mut seen = HostUpdates::default();
        let c = ctx(&clone, &exe, None);
        tokio::join!(tick(&io, &c, &mut seen), async {
            while !io.log.borrow().contains(&"drain".to_string()) {
                tokio::time::sleep(POLL).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(
                *io.log.borrow(),
                ["publish r1 ok=true", "drain"],
                "answered and draining, not gone"
            );
            io.busy.set(false);
        });
        assert_eq!(*io.log.borrow(), ["publish r1 ok=true", "drain", "exit 75"]);
    }

    #[tokio::test]
    async fn work_that_never_ends_cannot_keep_the_old_binary_running() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        io.busy.set(true);
        let c = Ctx {
            drain_max: Duration::from_millis(100),
            ..ctx(&clone, &exe, None)
        };
        tick(&io, &c, &mut HostUpdates::default()).await;
        let log = io.log.borrow();
        assert_eq!(log.last().unwrap(), "exit 75");
        let warn = log.iter().find(|l| l.starts_with("warn ")).expect("told");
        assert!(
            warn.contains("spawn of agent:h/s/x") && warn.contains("host restarted"),
            "{warn}"
        );
    }

    /// #1285: no update starts while a merge is under way; once the result is in, it does.
    #[tokio::test]
    async fn an_update_waits_for_a_merge_under_way() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        *io.merging.borrow_mut() = Some("a merge of o/r#7 is under way".into());
        let mut seen = HostUpdates::default();
        let c = ctx(&clone, &exe, None);
        tick(&io, &c, &mut seen).await;
        tick(&io, &c, &mut seen).await;
        assert!(io.log.borrow().is_empty(), "{:?}", io.log.borrow());
        let held = |n: &&String| n.contains("request r1 waits because a merge of o/r#7");
        assert_eq!(io.notes.borrow().iter().filter(held).count(), 1);
        *io.merging.borrow_mut() = None;
        tick(&io, &c, &mut seen).await;
        assert_eq!(*io.log.borrow(), ["publish r1 ok=true", "drain", "exit 75"]);
        // #3019: merge gates may start while the new program reads the log, and none after it.
        let order = io.order.borrow();
        assert_eq!(order[order.len() - 3..], ["clear", "fold", "installed"]);
    }

    /// #3019: the hold over merges and tells (three hours, 15 min) ends when the host asks for the
    /// update. A gate that starts while the log is read is waited for once, by the restart's own
    /// bound, and starts no hold anew.
    #[tokio::test]
    async fn a_gate_begun_while_the_log_is_read_is_waited_for_once() {
        for ends in [true, false] {
            let (_t, origin, clone, exe) = fixture();
            let first = sh(&clone, &["rev-parse", "HEAD"]);
            newer(&origin);
            let exe = Ok(exe);
            let io = Fake::default();
            io.passes(0);
            // Held by a merge until its limit is over.
            *io.any_merge.borrow_mut() = Some("a merge".into());
            let long = Duration::from_secs(3600);
            let c = Ctx {
                gate_drain_max: if ends {
                    long
                } else {
                    Duration::from_millis(300)
                },
                ..ctx(&clone, &exe, Some(&first))
            };
            let mut t = Timer::default();
            timer(&io, &c, &mut t).await;
            assert_eq!(io.asked.get(), 0);
            io.passes(180);
            t.last = None;
            timer(&io, &c, &mut t).await;
            assert_eq!(io.asked.get(), 1);

            *io.gate_in_fold.borrow_mut() = Some("a merge gate is running".into());
            let waits = |n: &String| n.contains("the restart waits because");
            let mut seen = HostUpdates::default();
            tokio::join!(tick(&io, &c, &mut seen), async {
                while !io.notes.borrow().iter().any(waits) {
                    tokio::time::sleep(POLL).await;
                }
                assert!(!io.log.borrow().iter().any(|l| l.starts_with("exit")));
                if ends {
                    *io.gate.borrow_mut() = None;
                }
            });
            assert_eq!(io.log.borrow().last().unwrap(), "exit 75", "ends: {ends}");
            assert_eq!(io.notes.borrow().iter().filter(|n| waits(n)).count(), 1);
            let order = io.order.borrow();
            assert_eq!(order[order.len() - 3..], ["clear", "fold", "installed"]);
            assert_eq!(io.asked.get(), 1);
        }
    }

    /// #3019: whatever the new program does with `--check`, there is a line and the update goes on.
    #[tokio::test]
    async fn a_program_that_fails_or_hangs_at_reading_ahead_is_ended_and_said() {
        let t = tempfile::tempdir().unwrap();
        let (exe, seen) = (t.path().join("new"), t.path().join("seen"));
        let run = async |body: &str, limit| {
            crate::write_script(&exe, &format!("#!/bin/sh\n{body}\n"));
            let args = ["host", "--session", "s"].map(std::ffi::OsString::from);
            folded_ahead(check_command(&exe, args.into_iter(), false), limit).await
        };
        let long = Duration::from_secs(30);
        let said = run(&format!("echo \"$@\" > '{}'", seen.display()), long).await;
        assert!(said.contains("read the log ahead in"), "{said}");
        let args = std::fs::read_to_string(&seen).unwrap();
        assert_eq!(args.trim(), "host --session s --check");

        let said = run("echo \"unexpected argument '--check'\" >&2; exit 2", long).await;
        assert!(
            said.contains("not wholly read ahead") && said.contains("unexpected argument"),
            "{said}"
        );

        // The reason stands on the first line, and nothing is said of a slow start.
        let said = run(
            "echo 'folded 250000 events and saved' >&2; echo 'Error: the state could not be saved' >&2; exit 1",
            long,
        )
        .await;
        let lines: Vec<_> = said.lines().collect();
        assert!(
            lines[0].ends_with("itself: Error: the state could not be saved"),
            "{said}"
        );
        assert!(
            lines[1].ends_with("folded 250000 events and saved"),
            "{said}"
        );
        assert!(!said.contains("slow"), "{said}");

        let child = t.path().join("child");
        let hang = format!("sleep 600 & echo $! > '{}'; wait", child.display());
        let said = run(&hang, Duration::from_secs(1)).await;
        assert!(said.contains("not wholly read ahead"), "{said}");
        let pid = std::fs::read_to_string(&child).unwrap();
        let pid: u32 = pid.trim().parse().unwrap();
        let ended = async {
            while crate::scan::alive(pid) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(long, ended)
            .await
            .expect("its group is ended");
    }

    #[test]
    fn the_log_is_not_read_ahead_while_memory_is_short() {
        let floor = crate::state::Limits::default().min_memory_free;
        let t = tempfile::tempdir().unwrap();
        let (q, _) = queue(t.path(), Duration::ZERO);
        let mut m = (q.measure)();
        for (free, short) in [(floor - 1, true), (floor, false)] {
            m.memory_free = Some(free);
            assert_eq!(memory_short(&m, None), short);
            let rule = heavy::Rule {
                min_memory_free: floor,
                ..q.rule
            };
            assert_eq!(memory_short(&m, Some(&rule)), short);
        }
    }

    /// #1468, gates back to back: the update starts after the first gate, not after the last.
    #[tokio::test]
    async fn an_update_held_by_a_gate_goes_before_the_next_gate() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::spawn::tests::host_cfg(dir.path(), dir.path().join("sock"), false);
        cfg.checkouts = BTreeMap::from([("o/r".to_string(), clone.clone())]);
        let host = Arc::new(Host::new(
            cfg,
            crate::client::Client::new(
                "http://127.0.0.1:9",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            crate::store::Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let io = HostIo(host.clone());
        // A gate run by hand: it holds its checkout's lock and nothing else.
        let lock = clone.join(".git/agent-fleet-merge.lock");
        let first = crate::lock::lock_file(&lock, Duration::ZERO, "test")
            .await
            .unwrap();
        assert_eq!(io.merging().await, None, "no start waits for it");
        let fake = Fake::default();
        *fake.outside.borrow_mut() = io.outside_gate().await;
        assert!(fake.outside.borrow().is_some(), "a build does");
        let c = Ctx {
            check_every: Duration::from_secs(3600),
            ..ctx(&clone, &exe, Some(&running))
        };
        let mut t = Timer::default();
        timer(&fake, &c, &mut t).await;
        assert_eq!(*fake.log.borrow(), ["ask"]);
        io.order(OrderEvent::Due {
            at: tokio::time::Instant::now(),
        })
        .await;
        // The next gate finds this held once it has the gate lock, and gives that back.
        let next = crate::run_mode::update_lock(&clone).await.unwrap();
        let taken = |lock: &Path| {
            let lock = lock.to_path_buf();
            async move {
                crate::lock::lock_file(&lock, Duration::ZERO, "test")
                    .await
                    .is_err()
            }
        };
        assert!(taken(&next).await);
        let mut seen = HostUpdates::default();
        tokio::join!(tick(&fake, &c, &mut seen), async {
            while fake
                .notes
                .borrow()
                .iter()
                .all(|n| !n.contains("the build waits"))
            {
                tokio::time::sleep(POLL).await;
            }
            assert_eq!(*fake.log.borrow(), ["ask"], "nothing built beside the gate");
            assert_eq!(fake.order.borrow().last(), Some(&"due"), "no further gate");
            drop(first);
            assert_eq!(io.outside_gate().await, None);
            *fake.outside.borrow_mut() = None;
        });
        assert_eq!(fake.log.borrow().last().unwrap(), "exit 75");
        // Let go only while the new program reads the log ahead (#3019), then held to the exit.
        let order = fake.order.borrow().clone();
        let (before, last) = order.split_at(order.len() - 3);
        assert!(!before.contains(&"clear"), "{order:?}");
        assert_eq!(last, ["clear", "fold", "installed"]);
        // The bound passes: let go. The same once the host is gone.
        tokio::time::pause();
        tokio::time::advance(HOLD_MAX).await;
        tokio::time::resume();
        host.sync_gate_holds().await;
        assert!(!taken(&next).await);
        tokio::time::pause();
        tokio::time::advance(HOLD_MAX).await;
        tokio::time::resume();
        io.order(OrderEvent::Due {
            at: tokio::time::Instant::now(),
        })
        .await;
        assert!(taken(&next).await);
        drop(io);
        drop(host);
        assert!(!taken(&next).await);
    }

    /// #2374: a download takes no CPU from a gate, and a restart ends no process of a pane.
    #[tokio::test]
    async fn a_downloaded_update_installs_and_restarts_beside_an_outside_gate() {
        let (t, origin, clone, exe) = fixture();
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let built = program_published(&origin);
        let hub = github(t.path()).await;
        hub.attach(&format!("linux-{built}"), &built);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        *io.outside.borrow_mut() = Some("a merge gate of o/r is running".into());
        let c = Ctx {
            program: Some(hub.program.clone()),
            ..ctx(&clone, &exe, Some(&running))
        };
        tick(&io, &c, &mut HostUpdates::default()).await;
        assert_eq!(*io.log.borrow(), ["publish r1 ok=true", "drain", "exit 75"]);
        let waited = |n: &String| n.contains("waits because");
        assert!(!io.notes.borrow().iter().any(waited));
    }

    #[tokio::test]
    async fn the_restart_after_a_build_waits_for_an_outside_gate() {
        let (_t, _origin, clone, exe) = fixture();
        let exe = Ok(exe);
        let io = Fake::default();
        *io.outside.borrow_mut() = Some("a merge gate of o/r is running".into());
        let c = ctx(&clone, &exe, None);
        tokio::join!(
            let_work_end(&io, &c, "abc".into(), None, false, true, false),
            async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert!(io.log.borrow().is_empty(), "no drain over it");
                *io.outside.borrow_mut() = None;
            }
        );
        assert_eq!(*io.log.borrow(), ["drain"]);
    }

    /// A build that found no gap is no failed try: it is asked again.
    #[tokio::test]
    async fn a_build_gives_up_on_an_outside_gate_that_never_ends() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        *io.outside.borrow_mut() = Some("a merge gate of o/r is running".into());
        let c = Ctx {
            gate_drain_max: Duration::from_millis(50),
            ..ctx(&clone, &exe, None)
        };
        tick(&io, &c, &mut HostUpdates::default()).await;
        let results = io.results.borrow();
        let UpdateOutcome::Failed { error, .. } = &results[0].outcome else {
            panic!("{results:?}");
        };
        assert!(error.starts_with(NO_SEAT), "{error}");
    }

    /// #2651: once the new binary is in place new gates wait, whatever `order` let through before.
    #[tokio::test]
    async fn an_installed_update_holds_new_gates_where_builds_go_last() {
        let (_t, _origin, clone, _exe) = fixture();
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::spawn::tests::host_cfg(dir.path(), dir.path().join("sock"), false);
        cfg.checkouts = BTreeMap::from([("o/r".to_string(), clone.clone())]);
        let host = Arc::new(Host::new(
            cfg,
            crate::client::Client::new(
                "http://127.0.0.1:9",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            crate::store::Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let io = HostIo(host.clone());
        io.installed().await;
        assert!(host.holds_merges());
    }

    /// #1468: an overloaded host asks for no update, so it holds no merge gate.
    #[tokio::test]
    async fn an_overloaded_host_holds_no_merge() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        let io = Fake::default();
        *io.overloaded.borrow_mut() = Some("5-minute load is over".into());
        timer(
            &io,
            &ctx(&clone, &exe, Some(&running)),
            &mut Timer::default(),
        )
        .await;
        assert!(io.log.borrow().is_empty(), "{:?}", io.log.borrow());
        assert_eq!(*io.order.borrow(), ["clear"]);
    }

    /// #1468: an update that ends with no restart lets merges go again.
    #[tokio::test]
    async fn an_update_that_fails_or_is_not_needed_holds_no_merge() {
        let (_t, origin, clone, _exe) = fixture();
        newer(&origin);
        let exe = Err(anyhow!("no path"));
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        let c = ctx(&clone, &exe, Some(&running));
        tick(&io, &c, &mut HostUpdates::default()).await;
        assert!(!io.results.borrow()[0].ok());
        assert_eq!(*io.order.borrow(), ["due", "clear"]);
        // The target that failed is not asked for again, and holds nothing over a merge.
        let target = sh(&origin, &["rev-parse", "HEAD"]);
        io.requests.borrow_mut().push(Pending {
            id: "r2".into(),
            since: Utc::now(),
            target: Some(target),
        });
        io.answered_ids.borrow_mut().insert("r2".into());
        io.order.borrow_mut().clear();
        *io.merging.borrow_mut() = Some("a merge of o/r#7 is under way".into());
        timer(&io, &c, &mut Timer::default()).await;
        assert_eq!(*io.order.borrow(), ["clear"]);
    }

    #[tokio::test]
    async fn a_running_gate_is_waited_out_past_the_drain_limit() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        // A merge this host started after the update did.
        *io.gate.borrow_mut() = Some("a merge gate of o/r is running".into());
        let c = Ctx {
            drain_max: Duration::from_millis(50),
            ..ctx(&clone, &exe, None)
        };
        let mut seen = HostUpdates::default();
        tokio::join!(tick(&io, &c, &mut seen), async {
            while io.log.borrow().is_empty() {
                tokio::time::sleep(POLL).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            // Not draining: the host still takes spawns, merges and doorbells.
            assert_eq!(*io.log.borrow(), ["publish r1 ok=true"]);
            assert!(
                io.notes
                    .borrow()
                    .iter()
                    .any(|n| n.contains("waits because")),
                "{:?}",
                io.notes.borrow()
            );
            *io.gate.borrow_mut() = None;
        });
        assert_eq!(*io.log.borrow(), ["publish r1 ok=true", "drain", "exit 75"]);
    }

    #[tokio::test]
    async fn a_merge_that_starts_after_the_last_look_is_waited_out_too() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        io.late_merge.set(true);
        let c = ctx(&clone, &exe, None);
        let mut seen = HostUpdates::default();
        tokio::join!(tick(&io, &c, &mut seen), async {
            while io.log.borrow().is_empty() {
                tokio::time::sleep(POLL).await;
            }
            assert_eq!(*io.log.borrow(), ["publish r1 ok=true"], "no drain over it");
            *io.gate.borrow_mut() = None;
        });
        assert_eq!(*io.log.borrow(), ["publish r1 ok=true", "drain", "exit 75"]);
    }

    #[tokio::test]
    async fn a_gate_that_never_ends_is_cut_off_at_its_bound_and_named() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        *io.gate.borrow_mut() = Some("a merge gate of o/r is running".into());
        let c = Ctx {
            drain_max: Duration::from_millis(20),
            gate_drain_max: Duration::from_millis(100),
            ..ctx(&clone, &exe, None)
        };
        tick(&io, &c, &mut HostUpdates::default()).await;
        let log = io.log.borrow();
        assert_eq!(log.last().unwrap(), "exit 75");
        assert!(
            log.iter()
                .any(|l| l.starts_with("warn ") && l.contains("merge gate of o/r")),
            "{log:?}"
        );
    }

    #[tokio::test]
    async fn the_timer_asks_for_no_update_while_a_merge_is_under_way() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let running = sh(&clone, &["rev-parse", "HEAD"]);
        let io = Fake::default();
        *io.merging.borrow_mut() = Some("a merge of o/r#7 is under way".into());
        let c = ctx(&clone, &exe, Some(&running));
        let mut t = Timer::default();
        timer(&io, &c, &mut t).await;
        assert!(io.log.borrow().is_empty(), "{:?}", io.log.borrow());
        assert!(
            io.notes.borrow().iter().any(|n| n.contains("o/r#7")),
            "{:?}",
            io.notes.borrow()
        );
        assert!(t.behind_since.is_some(), "still behind");
        *io.merging.borrow_mut() = None;
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.log.borrow(), ["ask"]);
    }

    /// The host spawns while a replaced binary waits for a gate (#1285): from the file now there.
    #[test]
    fn the_host_starts_itself_from_the_path_of_a_replaced_binary() {
        let path = |p: &str| crate::cmdline::not_deleted(PathBuf::from(p));
        assert_eq!(
            path("/x/agent-fleet (deleted)"),
            PathBuf::from("/x/agent-fleet")
        );
        assert_eq!(path("/x/agent-fleet"), PathBuf::from("/x/agent-fleet"));
        for src in [include_str!("queued.rs"), include_str!("chores.rs")] {
            assert!(
                !src.contains("env::current_exe"),
                "use crate::cmdline::this_exe"
            );
        }
    }

    /// #1412: a merge following a detached gate holds no restart; any other merge does.
    #[tokio::test]
    async fn a_parked_merge_holds_no_restart_and_an_unparked_one_does() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("sock");
        let host = Arc::new(Host::new(
            crate::spawn::tests::host_cfg(dir.path(), sock, false),
            crate::client::Client::new(
                "http://127.0.0.1:9",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            crate::store::Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let io = HostIo(host.clone());
        let until = tokio::time::Instant::now() + Duration::from_secs(60);
        let _followed = host.busy_guard("merge of o/r#7").unwrap();
        assert!(
            !io.drain("abc".into(), until, false),
            "a merge holds its guard"
        );
        assert!(!host.is_draining());
        assert!(io.busy() && io.gate_running().await.is_some());
        let parked = host.park("merge of o/r#7".into());
        assert!(!io.busy() && io.gate_running().await.is_none());
        let other = host.busy_guard("merge of o/r#8").unwrap();
        assert!(io.busy());
        assert!(io.gate_running().await.is_some_and(|w| w.contains("o/r#8")));
        drop(other);
        drop(parked);
        assert!(io.busy(), "the gate ended: the merge after it counts again");
        let parked = host.park("merge of o/r#7".into());
        assert!(
            io.drain("abc".into(), until, false),
            "a parked merge holds none"
        );
        assert!(host.is_draining());
        drop(parked);
    }

    #[test]
    fn a_merge_is_under_way_until_answered_or_its_asker_gives_up() {
        use crate::event::{MergeRequested, MergeResult};
        use crate::state::Merge;
        let now = Utc::now();
        let under_way = |host: &str, age_min: i64, answered: bool| {
            let mut s = State::default();
            s.merges.insert(
                "m".into(),
                Merge {
                    request: MergeRequested {
                        repo: "o/r".into(),
                        pr: 7,
                        sha: "abc1234".into(),
                        host: host.into(),
                        allow_pin_rewind: None,
                        skip_review: None,
                    },
                    by: "agent:h/s/me".into(),
                    project: "p".into(),
                    result: answered.then(|| MergeResult {
                        ok: true,
                        text: String::new(),
                    }),
                    run: Default::default(),
                    since: now - chrono::Duration::minutes(age_min),
                },
            );
            merge_under_way(&s, "h", now).is_some()
        };
        assert!(under_way("h", 40, false));
        assert!(!under_way("h", 40, true));
        assert!(!under_way("other", 1, false));
        assert!(!under_way("h", 80, false));
        assert!(under_way("h", -5, false), "asked by a clock ahead of ours");
    }

    #[test]
    fn the_drain_ends_before_a_spawn_request_that_arrived_with_it_expires() {
        let max = chrono::Duration::from_std(DRAIN_MAX).unwrap();
        assert!(max < crate::state::REQUEST_MAX_AGE);
    }

    #[test]
    fn keep_prev_is_repeatable_and_works_with_no_previous_copy() {
        let t = tempfile::tempdir().unwrap();
        let (exe, prev) = (
            t.path().join("agent-fleet"),
            t.path().join("agent-fleet.prev"),
        );
        std::fs::write(&exe, "v1").unwrap();
        keep_prev(&exe, &prev, true).unwrap();
        // A retried update links the same file again: nothing is left behind.
        keep_prev(&exe, &prev, true).unwrap();
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), "v1");
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn an_update_whose_rollback_copy_cannot_be_kept_fails_before_the_rename() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        // A directory where the rollback copy goes: the rename onto it fails.
        let prev = exe.with_file_name("agent-fleet.prev");
        std::fs::create_dir(&prev).unwrap();
        std::fs::write(prev.join("x"), "x").unwrap();
        let err = update(&clone, &exe, None).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("keep the old binary"),
            "{err:#}"
        );
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
    }

    #[test]
    fn a_rollback_copy_that_cannot_be_made_leaves_the_previous_one_whole_and_no_temp() {
        let t = tempfile::tempdir().unwrap();
        let (exe, prev) = (
            t.path().join("agent-fleet"),
            t.path().join("agent-fleet.prev"),
        );
        std::fs::write(&exe, "v2").unwrap();
        std::fs::write(&prev, "v1").unwrap();
        // Link, then copy, both replace it.
        keep_prev(&exe, &prev, true).unwrap();
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), "v2");
        std::fs::write(&exe, "v3").unwrap();
        std::fs::remove_file(&prev).unwrap();
        std::fs::write(&prev, "v2").unwrap();
        keep_prev(&exe, &prev, false).unwrap();
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), "v3");
        // The source is gone: the copy fails and `prev` is untouched.
        std::fs::remove_file(&exe).unwrap();
        assert!(keep_prev(&exe, &prev, false).is_err());
        assert!(keep_prev(&exe, &prev, true).is_err());
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), "v3");
        let left: Vec<_> = std::fs::read_dir(t.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temp left: {left:?}");
    }

    #[tokio::test]
    async fn batch_ssh_is_set_only_when_the_operator_chose_no_ssh_command() {
        let (_t, _origin, clone, _exe) = fixture();
        assert!(wants_batch_ssh(&clone, false).await);
        assert!(
            !wants_batch_ssh(&clone, true).await,
            "GIT_SSH_COMMAND is set"
        );
        let envs = |c: &tokio::process::Command| {
            c.as_std()
                .get_envs()
                .any(|(k, v)| k == "GIT_SSH_COMMAND" && v.is_some())
        };
        assert!(
            envs(&git_command(&clone, &["status"]).await),
            "wired into the command"
        );
        sh(&clone, &["config", "core.sshCommand", "ssh -i /k"]);
        assert!(
            !wants_batch_ssh(&clone, false).await,
            "core.sshCommand is set"
        );
        assert!(!envs(&git_command(&clone, &["status"]).await));
        // An unreadable clone is not "unset": the operator's setting is not overridden.
        assert!(!wants_batch_ssh(Path::new("/nonexistent/clone"), false).await);
    }

    #[test]
    fn the_root_coordinator_is_told_and_nobody_when_there_is_none() {
        let now = Utc::now();
        let agent = || crate::state::Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: crate::event::AgentState::Working,
            since: now,
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        };
        let mut s = State::default();
        assert!(drain_warnings(&s, "x").is_empty());
        s.agents.insert("agent:h/s/root".into(), agent());
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: crate::event::Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/root".into(),
                since: now,
            },
        );
        let m = drain_warnings(&s, "cut off");
        assert_eq!(m.len(), 1);
        assert_eq!(
            (
                m[0].to.as_str(),
                m[0].kind.as_str(),
                m[0].reference.as_str(),
                m[0].text.as_str()
            ),
            ("agent:h/s/root", "UPDATE", "update-drain", "cut off")
        );
    }

    #[tokio::test]
    async fn a_replaced_binary_restarts_even_if_the_answer_was_not_written() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        io.drop_publish.set(true);
        *io.requests.borrow_mut() = pendings(&["r1"]);
        tick(&io, &ctx(&clone, &exe, None), &mut HostUpdates::default()).await;
        // The new process finds the request unanswered and answers it: no second build here.
        assert_eq!(
            *io.log.borrow(),
            [
                "publish r1 ok=true",
                "drain",
                "publish r1 ok=true",
                "exit 75"
            ]
        );
    }

    #[tokio::test]
    async fn an_answer_that_was_not_written_is_retried_and_a_request_runs_once() {
        let (_t, _origin, clone, exe) = fixture();
        let head = sh(&clone, &["rev-parse", "HEAD"]);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        io.drop_publish.set(true);
        let mut seen = HostUpdates::default();
        let c = ctx(&clone, &exe, Some(&head));
        tick(&io, &c, &mut seen).await;
        tick(&io, &c, &mut seen).await;
        io.drop_publish.set(false);
        tick(&io, &c, &mut seen).await;
        tick(&io, &c, &mut seen).await;
        assert_eq!(
            *io.log.borrow(),
            ["publish r1 ok=true"; 3],
            "retried until written, then once"
        );
    }

    #[tokio::test]
    async fn a_replica_read_error_does_not_drop_an_unwritten_answer() {
        let t = tempfile::tempdir().unwrap();
        let builds = t.path().join("builds");
        let (_f, origin, clone, exe) = fixture_with(&format!(
            "echo x >> {}; echo 'error: boom' >&2; exit 1\n",
            builds.display()
        ));
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        io.drop_publish.set(true);
        let (mut seen, c) = (HostUpdates::default(), ctx(&clone, &exe, None));
        tick(&io, &c, &mut seen).await;
        assert_eq!(io.results.borrow().len(), 1);
        // A replica read error answers no pending list at all. It must say nothing about whether
        // the request still exists, so the unsent answer must survive it.
        io.replica_error.set(true);
        tick(&io, &c, &mut seen).await;
        io.replica_error.set(false);
        io.drop_publish.set(false);
        tick(&io, &c, &mut seen).await;
        assert_eq!(
            io.results.borrow().len(),
            2,
            "the answer is written once the replica and hub are back"
        );
        assert_eq!(
            std::fs::read_to_string(&builds).unwrap().lines().count(),
            1,
            "without running the update again"
        );
    }

    #[tokio::test]
    async fn an_unwritten_answer_is_sent_again_without_running_the_update_again() {
        let t = tempfile::tempdir().unwrap();
        let builds = t.path().join("builds");
        let (_f, origin, clone, exe) = fixture_with(&format!(
            "echo x >> {}; echo 'error: boom' >&2; exit 1\n",
            builds.display()
        ));
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        io.drop_publish.set(true);
        let (mut seen, c) = (HostUpdates::default(), ctx(&clone, &exe, None));
        tick(&io, &c, &mut seen).await;
        tick(&io, &c, &mut seen).await;
        io.drop_publish.set(false);
        tick(&io, &c, &mut seen).await;
        tick(&io, &c, &mut seen).await;
        assert_eq!(std::fs::read_to_string(&builds).unwrap().lines().count(), 1);
        assert_eq!(
            io.results.borrow().len(),
            3,
            "sent until written, then no more"
        );
        assert!(io.results.borrow()[2].error().unwrap().contains("boom"));
    }

    #[tokio::test]
    async fn the_timer_ignores_a_target_that_does_not_change_the_binary() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        commit_file(&origin, "README.md", "docs\n", "docs");
        let exe = Ok(exe);
        let io = Fake::default();
        let mut t = Timer::default();
        timer(&io, &ctx(&clone, &exe, Some(&first)), &mut t).await;
        assert!(io.log.borrow().is_empty(), "nothing to rebuild: no request");
        assert!(t.behind_since.is_none());
        assert!(
            behind(&clone, Some(&first), &Takes::Head)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_skipped_update_answers_with_the_commit_it_still_runs_and_never_exits() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        commit_file(&origin, "README.md", "docs\n", "docs");
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        tick(
            &io,
            &ctx(&clone, &exe, Some(&first)),
            &mut HostUpdates::default(),
        )
        .await;
        assert_eq!(*io.log.borrow(), ["publish r1 ok=true"]);
        let r = &io.results.borrow()[0];
        assert!(r.ok());
        assert_eq!(r.commit(), Some(first.as_str()));
        assert!(
            io.notes.borrow()[0].contains("does not change the binary"),
            "{:?}",
            io.notes
        );
    }

    #[tokio::test]
    async fn the_timer_asks_once_per_target_only_while_behind_origin_main() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        let exe = Ok(exe);
        let io = Fake::default();
        let (mut t, running) = (Timer::default(), Some(first.as_str()));
        let c = ctx(&clone, &exe, running);
        timer(&io, &c, &mut t).await;
        assert!(io.log.borrow().is_empty(), "up to date: no request");
        assert!(t.behind_since.is_none());
        newer(&origin);
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.log.borrow(), ["ask"], "behind: one request");
        let since = t.behind_since.expect("behind since the fetch saw it");
        // The request is answered; still behind (it built nothing, say): not asked again.
        io.answer_all();
        timer(&io, &c, &mut t).await;
        assert_eq!(io.log.borrow().len(), 1, "same target: once");
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "three"]);
        timer(&io, &c, &mut t).await;
        assert_eq!(io.log.borrow().len(), 2, "origin/main moved: asked again");
        assert_eq!(t.behind_since, Some(since), "behind since the first time");
        // origin/main went back (a revert, say) to the commit this binary runs: not behind.
        sh(&origin, &["reset", "-q", "--hard", &first]);
        io.answer_all();
        timer(&io, &c, &mut t).await;
        assert!(t.behind_since.is_none(), "on origin/main again");
    }

    /// #1245: behind `origin/main` on a machine past its load limit, the timer asks nothing
    /// (an update builds and restarts the host); once the load is under, it asks.
    #[tokio::test]
    async fn the_timer_asks_for_no_update_while_the_machine_is_overloaded() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        let exe = Ok(exe);
        let io = Fake::default();
        let (mut t, running) = (Timer::default(), Some(first.as_str()));
        let c = ctx(&clone, &exe, running);
        newer(&origin);
        let m = |load5: f64| crate::event::MachineStats {
            load5,
            cores: 8,
            ..Default::default()
        };
        *io.overloaded.borrow_mut() = overload(&m(36.0), 2.0);
        timer(&io, &c, &mut t).await;
        assert!(io.log.borrow().is_empty(), "overloaded: no request");
        assert!(t.behind_since.is_some(), "still known to be behind");
        assert!(
            io.notes
                .borrow()
                .iter()
                .any(|n| n.contains("4.5") || n.contains("36.0")),
            "{:?}",
            io.notes
        );
        *io.overloaded.borrow_mut() = overload(&m(12.0), 2.0);
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.log.borrow(), ["ask"], "load under the limit: asked");
        assert!(
            overload(&m(16.0), 2.0).is_none(),
            "at the limit is not over it"
        );
        assert!(overload(&crate::event::MachineStats::default(), 2.0).is_none());
    }

    /// #2374: with a heavy queue a loaded machine asks too, once the update has been due for
    /// `DUE_OVER_LOAD`; without one never. A merge under way goes first all the same.
    #[tokio::test]
    async fn over_the_load_limit_a_host_with_a_queue_asks_once_the_update_is_long_due() {
        for queued in [true, false] {
            let (dir, origin, clone, exe) = fixture();
            let first = sh(&clone, &["rev-parse", "HEAD"]);
            let exe = Ok(exe);
            let io = Fake::default();
            *io.queue.borrow_mut() = queued.then(|| queue(dir.path(), SEAT_WAIT).0);
            *io.overloaded.borrow_mut() = Some("5-minute load is over".into());
            newer(&origin);
            let c = ctx(&clone, &exe, Some(&first));
            let mut t = Timer::default();
            let asked = || io.log.borrow().iter().filter(|l| *l == "ask").count();
            timer(&io, &c, &mut t).await;
            assert!(t.due_since.is_some());
            let minutes = |m| Some(Utc::now() - chrono::Duration::minutes(m));
            // A newer commit meanwhile does not start the count again.
            let due = minutes(29);
            t.due_since = due;
            commit_file(&origin, "src/lib.rs", "// three\n", "three");
            timer(&io, &c, &mut t).await;
            assert_eq!((t.due_since, asked()), (due, 0), "queue: {queued}");
            t.due_since = minutes(31);
            *io.merging.borrow_mut() = Some("a merge gate is running".into());
            timer(&io, &c, &mut t).await;
            assert_eq!(asked(), 0, "the merge goes first");
            *io.merging.borrow_mut() = None;
            timer(&io, &c, &mut t).await;
            assert_eq!(asked(), usize::from(queued), "queue: {queued}");
            let said = io.notes.borrow().last().cloned().unwrap_or_default();
            assert_eq!(said.contains("over the load limit"), queued, "{said}");
        }
    }

    /// #3019: what a host on `main` does by itself, on a clock the test sets.
    #[tokio::test]
    async fn a_host_on_main_asks_itself_once_an_hour_for_the_newest_commit_then() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        io.passes(0);
        let c = ctx(&clone, &exe, Some(&first));
        io.updated();
        // A restart: nothing but the time is left.
        let mut t = Timer::default();
        io.passes(59);
        timer(&io, &c, &mut t).await;
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 0);
        assert_eq!(io.notes.borrow().len(), 1, "said once: {:?}", io.notes);
        assert!(io.notes.borrow()[0].contains("once an hour"));
        assert!(t.reported(io.now()).is_none(), "nothing is wrong");
        commit_file(&origin, "src/other.rs", "\n", "three");
        let newest = sh(&origin, &["rev-parse", "HEAD"]);
        io.passes(1);
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.asked_targets.borrow(), [newest]);
        assert_eq!(
            t.reported(io.now()),
            Some(io.now()),
            "from now on it is due"
        );
    }

    #[tokio::test]
    async fn a_slow_start_after_a_quick_one_goes_back_to_the_hour() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        io.passes(0);
        let c = ctx(&clone, &exe, Some(&first));

        io.start_fold.set(Some(0.1));
        io.updated();
        let mut t = Timer::default();
        io.passes(4);
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 0);
        assert!(
            io.notes.borrow()[0].contains("once in 5 min"),
            "{:?}",
            io.notes
        );
        io.passes(1);
        t = Timer::default();
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 1);

        // It restarted, and this start was long.
        io.answer_all();
        io.updated();
        io.start_fold.set(Some(45.0));
        commit_file(&origin, "src/other.rs", "\n", "three");
        io.passes(59);
        t = Timer::default();
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 1);
        let said = io.notes.borrow().last().cloned().unwrap_or_default();
        assert!(said.contains("once an hour"), "{said}");
        io.passes(1);
        t = Timer::default();
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 2);
    }

    #[tokio::test]
    async fn a_time_that_cannot_be_told_holds_no_update() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        *io.last_update.borrow_mut() = Some(Err("damaged".into()));
        let c = ctx(&clone, &exe, Some(&first));
        timer(&io, &c, &mut Timer::default()).await;
        assert_eq!(io.asked.get(), 1);
        assert!(io.notes.borrow()[0].contains("damaged"), "{:?}", io.notes);
    }

    #[tokio::test]
    async fn a_failed_update_starts_no_hour_and_one_asked_by_hand_goes_at_once_and_does() {
        let (_f, origin, clone, exe) = fixture_with("echo 'error: boom' >&2; exit 1\n");
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        let c = ctx(&clone, &exe, Some(&first));
        timer(&io, &c, &mut Timer::default()).await;
        tick(&io, &c, &mut HostUpdates::default()).await;
        assert!(!io.results.borrow()[0].ok());
        assert!(io.last_update.borrow().is_none());

        let (_f, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        io.passes(0);
        io.updated();
        io.passes(1);
        // Tells and a detached gate hold only what the host asks for itself.
        io.tells.set(3);
        *io.any_merge.borrow_mut() = Some("a merge".into());
        *io.detached.borrow_mut() = Some("a merge".into());
        *io.requests.borrow_mut() = pendings(&["hand"]);
        let c = ctx(&clone, &exe, Some(&first));
        tick(&io, &c, &mut HostUpdates::default()).await;
        assert!(io.log.borrow().iter().any(|l| l.starts_with("exit")));
        assert_eq!(*io.last_update.borrow(), Some(Ok(io.now())), "it counts");
    }

    #[test]
    fn only_a_tell_due_to_ring_now_counts() {
        use crate::event::Level;
        use crate::state::{Msg, Role};
        use crate::tell::Mail;
        let now = Utc::now();
        let min = chrono::Duration::minutes;
        let (root, lead) = ("agent:h/s/root", "agent:h/s/lead");
        let (imp, there) = ("agent:h/s/imp", "agent:o/s/b");
        let mut fleet = State::default();
        for (id, host, level) in [
            (root, "h", Level::RootCoordinator),
            (lead, "h", Level::DomainLead),
            (imp, "h", Level::Implementer),
            (there, "o", Level::Implementer),
        ] {
            let agent = serde_json::json!({"host": host, "state": "idle", "since": now});
            fleet
                .agents
                .insert(id.into(), serde_json::from_value(agent).unwrap());
            let role = Role {
                level,
                lead: None,
                domain: None,
                by: root.into(),
                since: now,
            };
            fleet.roles.insert(id.into(), role);
        }
        // (the case, its tells as (to, from, kind, minutes ago), those that count)
        type Tells<'a> = &'a [(&'a str, &'a str, &'a str, i64)];
        let cases: [(&str, Tells, usize); 10] = [
            ("a tell due to ring", &[(imp, lead, "ASK", 0)], 1),
            ("one to another host", &[(there, lead, "ASK", 0)], 0),
            ("a status line", &[(imp, "host:h", "IDLE", 0)], 0),
            ("an expired one", &[(imp, lead, "ASK", 25 * 60)], 0),
            ("a quiet one that waits", &[(lead, imp, "INFO", 5)], 0),
            (
                "a quiet one whose wait is over",
                &[(lead, imp, "INFO", 15)],
                1,
            ),
            (
                "a quiet one goes along with one that rings, which alone counts",
                &[(lead, imp, "INFO", 5), (lead, imp, "ASK", 0)],
                1,
            ),
            (
                "two for a digest that is not due",
                &[(root, imp, "DONE", 2), (root, lead, "DONE", 1)],
                0,
            ),
            (
                "two for a digest that is due",
                &[(root, imp, "DONE", 6), (root, lead, "DONE", 1)],
                2,
            ),
            (
                "one that wakes the coordinator",
                &[(root, imp, "BLOCKED", 0)],
                1,
            ),
        ];
        let count = |s: &State, quiet| unrung_on(s, "h", now, quiet, min(5));
        let with = |tells: Tells| {
            let mut s = fleet.clone();
            for (n, (to, from, kind, ago)) in tells.iter().enumerate() {
                let msg = Msg {
                    from: (*from).into(),
                    to: (*to).into(),
                    kind: (*kind).into(),
                    reference: "r".into(),
                    text: "t".into(),
                    since: now - min(*ago),
                };
                s.mail.insert(n.to_string(), Mail::sent(msg));
            }
            s
        };
        for (case, tells, due) in cases {
            assert_eq!(count(&with(tells), true), due, "{case}");
        }
        // With the switch off a quiet kind rings at once.
        assert_eq!(count(&with(&[(lead, imp, "INFO", 5)]), false), 1);
        // Stopped on its account, it cannot be rung.
        let mut stopped = with(&[(imp, lead, "ASK", 0)]);
        let stop = crate::state::signalled("account", None, "claude", now).unwrap();
        stopped.episodes.insert(imp.into(), stop);
        assert_eq!(count(&stopped, true), 0);
        // Rung, it no longer counts.
        let mut rung = with(&[(imp, lead, "ASK", 0)]);
        for (id, mail) in std::mem::take(&mut rung.mail) {
            rung.mail.insert(id, Mail::delivered(mail.msg, now, 1));
        }
        assert_eq!(count(&rung, true), 0);
    }

    #[tokio::test]
    async fn a_release_is_taken_at_once() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        tag(&origin, "0.1.2");
        let exe = Ok(exe);
        let io = Fake::default();
        io.updated();
        io.tells.set(3);
        *io.any_merge.borrow_mut() = Some("a merge".into());
        let c = Ctx {
            takes: RELEASE,
            ..ctx(&clone, &exe, Some(&first))
        };
        timer(&io, &c, &mut Timer::default()).await;
        assert_eq!(io.asked.get(), 1);
    }

    /// A merge waits for the lock that "due" takes, so an update that waits for merges never
    /// takes it; past the limit the order of #1468 applies again.
    #[tokio::test]
    async fn merges_hold_an_update_that_takes_no_lock_for_three_hours_at_most() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        io.passes(0);
        *io.any_merge.borrow_mut() = Some("a merge of o/r#7 is under way".into());
        *io.merging.borrow_mut() = Some("the merge of o/r#7 is under way".into());
        let c = Ctx {
            check_every: Duration::from_secs(3600),
            ..ctx(&clone, &exe, Some(&first))
        };
        let mut t = Timer::default();
        timer(&io, &c, &mut t).await;
        io.passes(179);
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 0);
        assert_eq!(*io.order.borrow(), ["clear"], "and no second look");
        assert!(t.reported(io.now()).is_some(), "doctor names the merge");
        io.passes(1);
        t.last = None;
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.order.borrow(), ["clear", "due"]);
        assert_eq!(io.asked.get(), 0, "the running one ends first");
        *io.merging.borrow_mut() = None;
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 1, "at once, though another merge waits");

        // Without the limit in play: as soon as the merges are over.
        let io = Fake::default();
        *io.any_merge.borrow_mut() = Some("a merge".into());
        let mut t = Timer::default();
        timer(&io, &c, &mut t).await;
        *io.any_merge.borrow_mut() = None;
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 1);
    }

    #[tokio::test]
    async fn tells_hold_an_update_for_three_minutes_at_most() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let c = Ctx {
            check_every: Duration::from_secs(3600),
            ..ctx(&clone, &exe, Some(&first))
        };
        for rung in [true, false] {
            let io = Fake::default();
            io.passes(0);
            io.tells.set(2);
            let mut t = Timer::default();
            timer(&io, &c, &mut t).await;
            io.passes(2);
            timer(&io, &c, &mut t).await;
            assert_eq!(io.asked.get(), 0);
            if rung {
                io.tells.set(0);
            } else {
                io.passes(1);
            }
            timer(&io, &c, &mut t).await;
            assert_eq!(io.asked.get(), 1, "rung: {rung}");
        }
    }

    /// #3019: every 5 s, as `update_loop` asks.
    #[tokio::test]
    async fn a_waiting_update_looks_for_merges_every_30_s_and_not_while_tells_hold_it() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let c = Ctx {
            check_every: Duration::from_secs(3600),
            ..ctx(&clone, &exe, Some(&first))
        };
        let io = Fake::default();
        let start = io.now();
        let at = |s: i64| io.clock.set(Some(start + chrono::Duration::seconds(s)));
        io.tells.set(1);
        let mut t = Timer::default();
        timer(&io, &c, &mut t).await;
        io.merge_looks.set(0);
        for s in (5..=60).step_by(5) {
            at(s);
            timer(&io, &c, &mut t).await;
        }
        assert_eq!(io.merge_looks.get(), 0, "the tells answer it");

        io.tells.set(0);
        *io.any_merge.borrow_mut() = Some("a merge".into());
        for s in (65..=125).step_by(5) {
            at(s);
            timer(&io, &c, &mut t).await;
        }
        assert_eq!(io.merge_looks.get(), 3, "at 65, 95 and 125 s");
        *io.any_merge.borrow_mut() = None;
        at(150);
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 0);
        at(155);
        timer(&io, &c, &mut t).await;
        assert_eq!(io.asked.get(), 1, "30 s after the last look at most");
    }

    /// Each limit alone does not prove this: the one must not start the other anew.
    #[tokio::test]
    async fn a_host_held_by_tells_and_merges_in_turn_updates_within_the_longer_limit() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        io.passes(0);
        let (start, c) = (io.now(), ctx(&clone, &exe, Some(&first)));
        let mut t = Timer::default();
        // Never both gone at once while the tells still count, then one merge after another.
        for look in 0..100 {
            let merge = look % 2 == 0 || io.now() - start >= hold::TELLS_MAX;
            io.tells.set(usize::from(!merge));
            *io.any_merge.borrow_mut() = merge.then(|| "a merge".to_string());
            timer(&io, &c, &mut t).await;
            if io.asked.get() > 0 {
                break;
            }
            io.passes(5);
        }
        assert_eq!(io.asked.get(), 1);
        assert_eq!(io.now() - start, hold::MERGES_MAX);
    }

    #[tokio::test]
    async fn the_restart_of_an_own_update_waits_for_a_detached_gate() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        let c = ctx(&clone, &exe, Some(&first));
        timer(&io, &c, &mut Timer::default()).await;
        *io.detached.borrow_mut() = Some("the merge of o/r#7 is under way".into());
        let mut seen = HostUpdates::default();
        let ends = async {
            while !io.order.borrow().contains(&"installed") {
                tokio::time::sleep(POLL).await;
            }
            tokio::time::sleep(POLL * 5).await;
            assert!(!io.log.borrow().contains(&"drain".to_string()));
            *io.detached.borrow_mut() = None;
        };
        tokio::join!(tick(&io, &c, &mut seen), ends);
        assert!(io.log.borrow().iter().any(|l| l.starts_with("exit")));
    }

    #[tokio::test]
    async fn the_timer_waits_for_its_interval_and_for_a_request_already_pending() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        let mut t = Timer::default();
        let slow = Ctx {
            check_every: Duration::from_secs(3600),
            ..ctx(&clone, &exe, Some(&first))
        };
        *io.requests.borrow_mut() = pendings(&["other"]);
        timer(&io, &slow, &mut t).await;
        assert!(io.log.borrow().is_empty(), "a request is waiting");
        io.answer_all();
        timer(&io, &slow, &mut t).await;
        assert!(io.log.borrow().is_empty(), "the interval has not passed");
    }

    #[tokio::test]
    async fn the_timer_leaves_a_build_from_elsewhere_and_an_unknown_commit_alone() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        for running in [Some("0123456789abcdef0123456789abcdef01234567"), None] {
            let mut t = Timer::default();
            timer(&io, &ctx(&clone, &exe, running), &mut t).await;
        }
        assert!(io.log.borrow().is_empty());
    }

    #[tokio::test]
    async fn the_timer_does_not_replace_a_diverged_build_or_one_ahead_of_origin() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        sh(&clone, &["commit", "-q", "--allow-empty", "-m", "local"]);
        let local = sh(&clone, &["rev-parse", "HEAD"]);
        let exe = Ok(exe);
        let io = Fake::default();
        // A real commit that is not an ancestor of origin/main: not ours to replace.
        let mut t = Timer::default();
        assert!(
            behind(&clone, Some(&local), &Takes::Head)
                .await
                .unwrap()
                .is_none()
        );
        timer(&io, &ctx(&clone, &exe, Some(&local)), &mut t).await;
        assert!(io.log.borrow().is_empty());
        // An unknown commit is an error, not a request.
        assert!(
            behind(&clone, Some(&"0".repeat(40)), &Takes::Head)
                .await
                .is_err()
        );
    }

    /// A clone behind its origin whose first `n` fetches find `origin/main` locked, by a real
    /// git: the remote's `upload-pack` takes the lock as another fetch would, and each run of it
    /// is a line in the returned file.
    fn losing_fetches(n: usize) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let (t, origin, clone, exe) = fixture();
        newer(&origin);
        let runs = t.path().join("runs");
        let pack = t.path().join("upload-pack");
        let lock = clone.join(".git/refs/remotes/origin/main.lock");
        crate::write_script(
            &pack,
            &format!(
                "#!/bin/sh\necho x >> '{runs}'\nmkdir -p \"$(dirname '{lock}')\"\n\
                 if [ $(wc -l < '{runs}') -le {n} ]; then : > '{lock}'; else rm -f '{lock}'; fi\n\
                 exec git-upload-pack \"$@\"\n",
                runs = runs.display(),
                lock = lock.display(),
            ),
        );
        sh(
            &clone,
            &["config", "remote.origin.uploadpack", pack.to_str().unwrap()],
        );
        (t, clone, exe, runs)
    }

    fn lines(f: &Path) -> usize {
        std::fs::read_to_string(f).unwrap().lines().count()
    }

    #[tokio::test]
    async fn a_fetch_that_loses_the_ref_race_once_is_run_again() {
        let (_t, clone, _exe, runs) = losing_fetches(1);
        let head = sh(&clone, &["rev-parse", "HEAD"]);
        assert!(
            behind(&clone, Some(&head), &Takes::Head)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(lines(&runs), 2);
    }

    #[tokio::test]
    async fn a_fetch_that_always_loses_the_ref_race_gives_up() {
        let (_t, clone, _exe, runs) = losing_fetches(100);
        let head = sh(&clone, &["rev-parse", "HEAD"]);
        let err = behind(&clone, Some(&head), &Takes::Head).await.unwrap_err();
        assert!(lost_ref_race(&format!("{err:#}")), "{err:#}");
        assert_eq!(lines(&runs), FETCH_TRIES as usize);
    }

    #[tokio::test]
    async fn only_a_lost_ref_race_is_tried_again() {
        for (why, runs) in [
            (
                "error: fetching ref refs/remotes/origin/main failed: incorrect old value provided",
                2,
            ),
            ("fatal: could not read from remote repository", 1),
        ] {
            let mut ran = 0;
            let got = retry_fetch(|| {
                ran += 1;
                let out = if ran == 1 {
                    Err(why.to_string())
                } else {
                    Ok(())
                };
                async move { out }
            })
            .await;
            assert_eq!((ran, got.is_ok()), (runs, runs == 2), "{why}");
        }
    }

    #[tokio::test]
    async fn a_scratch_host_answers_an_update_request_without_updating() {
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        refuse_updates(&io, "h", Some("abc"), "a scratch host does not self-update").await;
        assert_eq!(*io.log.borrow(), ["publish r1 ok=false"]);
        assert_eq!(io.results.borrow()[0].commit(), Some("abc"));
    }

    #[tokio::test]
    async fn a_request_that_was_not_written_is_asked_again_next_interval() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        io.ask_fails.set(true);
        let (mut t, c) = (Timer::default(), ctx(&clone, &exe, Some(&first)));
        timer(&io, &c, &mut t).await;
        io.ask_fails.set(false);
        timer(&io, &c, &mut t).await;
        assert_eq!(*io.log.borrow(), ["ask", "ask"]);
        let target = sh(&clone, &["rev-parse", "origin/main"]);
        assert_eq!(io.asked_targets.borrow().as_slice(), [target]);
    }

    #[tokio::test]
    async fn a_stale_unanswered_request_for_a_target_is_asked_again() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let target = sh(&origin, &["rev-parse", "HEAD"]);
        let exe = Ok(exe);
        let io = Fake::default();
        // The request for the commit origin/main now names went stale without an answer.
        *io.requests.borrow_mut() = vec![Pending {
            id: "r0".into(),
            since: Utc::now() - REQUEST_MAX_AGE - chrono::Duration::minutes(1),
            target: Some(target.clone()),
        }];
        let mut t = Timer::default();
        timer(&io, &ctx(&clone, &exe, Some(&first)), &mut t).await;
        assert_eq!(*io.log.borrow(), ["ask"]);
        assert_eq!(io.asked_targets.borrow().as_slice(), [target]);
    }

    #[tokio::test]
    async fn a_request_whose_target_the_binary_runs_is_answered_current_at_any_age() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        // origin/main moved on: running the update would build and restart, not answer current.
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        // The request went stale before the restarted host first saw it; its target is the
        // commit the binary already runs.
        *io.requests.borrow_mut() = vec![Pending {
            id: "r1".into(),
            since: Utc::now() - REQUEST_MAX_AGE - chrono::Duration::minutes(1),
            target: Some(first.clone()),
        }];
        *io.running.borrow_mut() = Some(first.clone());
        tick(
            &io,
            &ctx(&clone, &exe, Some(&first)),
            &mut HostUpdates::default(),
        )
        .await;
        assert_eq!(
            *io.log.borrow(),
            ["publish r1 ok=true"],
            "answered, no build"
        );
        assert_eq!(
            io.results.borrow()[0].outcome,
            UpdateOutcome::Current { commit: first }
        );
    }

    #[tokio::test]
    async fn the_timer_asks_nothing_while_an_update_holds_the_lock_or_origin_is_unreachable() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        let c = ctx(&clone, &exe, Some(&first));
        let since = Utc::now() - chrono::Duration::hours(1);
        let mut t = Timer {
            behind_since: Some(since),
            ..Timer::default()
        };
        let held = lock(&clone).await.unwrap();
        timer(&io, &c, &mut t).await;
        assert!(io.log.borrow().is_empty(), "an update is running");
        drop(held);
        sh(&clone, &["remote", "set-url", "origin", "/nonexistent"]);
        t.last = None;
        timer(&io, &c, &mut t).await;
        assert!(
            io.log.borrow().is_empty(),
            "origin unreachable: logged, no request"
        );
        assert_eq!(t.behind_since, Some(since), "neither resets the clock");
    }

    #[tokio::test]
    async fn a_failed_update_is_asked_again_a_few_times_per_target() {
        let t = tempfile::tempdir().unwrap();
        let builds = t.path().join("builds");
        let (_f, origin, clone, exe) = fixture_with(&format!(
            "echo x >> {}; echo 'error: boom' >&2; exit 1\n",
            builds.display()
        ));
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        newer(&origin);
        let exe = Ok(exe);
        let io = Fake::default();
        let (mut seen, mut tm) = (HostUpdates::default(), Timer::default());
        let c = ctx(&clone, &exe, Some(&first));
        for _ in 0..UPDATE_TRIES + 2 {
            timer(&io, &c, &mut tm).await;
            tick(&io, &c, &mut seen).await;
        }
        assert_eq!(lines(&builds), UPDATE_TRIES, "then no more");
        assert_eq!(io.asked.get(), UPDATE_TRIES);
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "three"]);
        timer(&io, &c, &mut tm).await;
        tick(&io, &c, &mut seen).await;
        assert_eq!(lines(&builds), UPDATE_TRIES + 1, "origin/main moved");
    }

    #[test]
    fn a_request_for_one_host_is_pending_for_that_host_only() {
        let now = Utc::now();
        let mut s = state_with(&[], &[]);
        s.updates.clear();
        let ask = |host: Option<&str>| crate::state::Update {
            by: "host:x".into(),
            since: now,
            host: host.map(String::from),
            target: None,
            results: BTreeMap::new(),
        };
        s.updates.insert("all".into(), ask(None));
        s.updates.insert("mine".into(), ask(Some("h")));
        s.updates.insert("yours".into(), ask(Some("other")));
        let ids: Vec<_> = pending_for(&s, "h", now, None)
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, ["all", "mine"]);
    }

    #[tokio::test]
    async fn a_failed_update_answers_with_the_commit_the_host_still_runs() {
        let (_t, _origin, clone, exe) = fixture();
        std::fs::write(clone.join("f"), "dirty").unwrap();
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        tick(
            &io,
            &ctx(&clone, &exe, Some("abc1234")),
            &mut HostUpdates::default(),
        )
        .await;
        let r = &io.results.borrow()[0];
        assert!(!r.ok());
        assert_eq!(r.commit(), Some("abc1234"));
    }

    #[tokio::test]
    async fn the_host_logs_when_the_timer_asks_and_when_an_update_ends() {
        let (_t, origin, clone, exe) = fixture();
        let first = sh(&clone, &["rev-parse", "HEAD"]);
        let exe = Ok(exe);
        let io = Fake::default();
        let c = ctx(&clone, &exe, Some(&first));
        let mut t = Timer::default();
        // Up to date: the check says nothing, the update says it is current.
        timer(&io, &c, &mut t).await;
        *io.requests.borrow_mut() = pendings(&["r0"]);
        tick(&io, &c, &mut HostUpdates::default()).await;
        assert_eq!(io.notes.borrow().len(), 1);
        assert!(
            io.notes.borrow()[0].starts_with("update: already at "),
            "{:?}",
            io.notes
        );
        // Behind: the timer logs that it asked, with both commits.
        io.notes.borrow_mut().clear();
        newer(&origin);
        timer(&io, &c, &mut t).await;
        let notes = io.notes.borrow().clone();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains(&first[..7]) && notes[0].contains("asked this host to update"),
            "{notes:?}"
        );
        // Its request runs: built and installed, then restarting.
        io.notes.borrow_mut().clear();
        tick(&io, &c, &mut HostUpdates::default()).await;
        let notes = io.notes.borrow().clone();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("built and installed") && notes[0].contains(&first[..7]),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_update_is_logged_with_its_cause() {
        let (_t, _origin, clone, exe) = fixture();
        std::fs::write(clone.join("f"), "dirty").unwrap();
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        tick(&io, &ctx(&clone, &exe, None), &mut HostUpdates::default()).await;
        let notes = io.notes.borrow();
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].starts_with("update: failed: ") && notes[0].contains("uncommitted"),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn a_refused_update_never_exits() {
        let (_t, _origin, clone, exe) = fixture();
        std::fs::write(clone.join("f"), "dirty").unwrap();
        let exe = Ok(exe);
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r2"]);
        tick(&io, &ctx(&clone, &exe, None), &mut HostUpdates::default()).await;
        assert_eq!(*io.log.borrow(), ["publish r2 ok=false"]);
        assert!(
            io.results.borrow()[0]
                .error()
                .unwrap()
                .contains("uncommitted")
        );
    }

    #[tokio::test]
    async fn a_binary_whose_path_is_unknown_still_answers_the_request() {
        let (_t, _origin, clone, _exe) = fixture();
        let exe: Result<PathBuf> = Err(anyhow!("no /proc"));
        let io = Fake::default();
        *io.requests.borrow_mut() = pendings(&["r1"]);
        tick(&io, &ctx(&clone, &exe, None), &mut HostUpdates::default()).await;
        assert_eq!(*io.log.borrow(), ["publish r1 ok=false"]);
        assert!(io.results.borrow()[0].error().unwrap().contains("no /proc"));
    }

    #[test]
    fn only_fresh_requests_this_host_has_not_answered_are_pending() {
        let now = Utc::now();
        let mut s = state_with(&[], &[]);
        let fresh = |results: &[&str]| crate::state::Update {
            by: "host:x".into(),
            since: now,
            host: None,
            target: None,
            results: results
                .iter()
                .map(|h| {
                    (
                        h.to_string(),
                        crate::state::HostUpdate::Updated {
                            commit: Some("abc1234".into()),
                        },
                    )
                })
                .collect(),
        };
        s.updates.clear();
        s.updates.insert("fresh".into(), fresh(&[]));
        s.updates.insert("mine".into(), fresh(&["h"]));
        s.updates.insert("theirs".into(), fresh(&["other"]));
        let stale = |target: Option<&str>| crate::state::Update {
            since: now - REQUEST_MAX_AGE - chrono::Duration::seconds(1),
            target: target.map(String::from),
            ..fresh(&[])
        };
        s.updates.insert("stale".into(), stale(None));
        // Stale but for the commit the binary runs: it still wants the `current` answer.
        s.updates.insert("stale-ran".into(), stale(Some("abc1234")));
        // Stale for another commit: never answered, never run.
        s.updates
            .insert("stale-other".into(), stale(Some("def5678")));
        let ids: Vec<_> = pending_for(&s, "h", now, Some("abc1234"))
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, ["fresh", "theirs", "stale-ran"]);
        // A binary that cannot name its commit revives nothing.
        let ids: Vec<_> = pending_for(&s, "h", now, None)
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, ["fresh", "theirs"]);
    }

    #[tokio::test]
    async fn the_second_update_keeps_the_build_before_it_as_prev() {
        let (_t, origin, clone, exe) = fixture();
        newer(&origin);
        assert!(update(&clone, &exe, None).await.is_ok());
        std::fs::write(&exe, "first").unwrap();
        sh(&origin, &["commit", "-q", "--allow-empty", "-m", "three"]);
        assert!(update(&clone, &exe, None).await.is_ok());
        let prev = exe.with_file_name("agent-fleet.prev");
        assert_eq!(std::fs::read_to_string(prev).unwrap(), "first");
    }

    fn state_with(hosts: &[(&str, Option<&str>)], results: &[(&str, bool, Option<&str>)]) -> State {
        let mut s = State::default();
        let ts = Utc::now();
        for (h, commit) in hosts {
            s.hosts.insert(
                h.to_string(),
                crate::state::Host {
                    session: String::new(),
                    with_cleanup: Vec::new(),
                    rotate_refused: Vec::new(),
                    disk_free: 50_000_000_000,
                    disk_total: 100_000_000_000,
                    agents: 0,
                    machine: None,
                    disk: None,
                    repos: Vec::new(),
                    mux_down: None,
                    away: None,
                    no_check: None,
                    claude_untrusted: None,
                    commit: commit.map(String::from),
                    behind_since: None,
                    held: None,
                    renames: false,
                    succeeds: false,
                    gives: false,
                    scanned_at: None,
                    heavy_running: None,
                    heavy: None,
                    homebrew: false,
                    ts,
                    started: None,
                    programs: Vec::new(),
                },
            );
        }
        let mut u = crate::state::Update {
            by: "host:x".into(),
            since: ts,
            host: None,
            target: None,
            results: BTreeMap::new(),
        };
        for (h, ok, commit) in results {
            let result = if *ok {
                crate::state::HostUpdate::Updated {
                    commit: Some(commit.unwrap_or("abc1234").to_string()),
                }
            } else {
                crate::state::HostUpdate::Failed {
                    commit: commit.map(String::from),
                    error: Some("no".to_string()),
                }
            };
            u.results.insert(h.to_string(), result);
        }
        s.updates.insert("r1".into(), u);
        s
    }

    async fn waited(s: State, hosts: &[&str], limit: Duration) -> Result<()> {
        let hosts: Vec<String> = hosts.iter().map(|h| h.to_string()).collect();
        wait_with(|| async { Ok(s.clone()) }, "r1", &hosts, POLL, limit).await
    }

    #[tokio::test]
    async fn wait_survives_a_hub_that_fails_and_names_it_when_it_gives_up() {
        let ok = state_with(&[("a", Some("abc"))], &[("a", true, Some("abc"))]);
        let calls = std::cell::Cell::new(0);
        let hosts = ids(&["a"]);
        wait_with(
            || {
                calls.set(calls.get() + 1);
                let r = if calls.get() < 3 {
                    Err(anyhow!("hub down"))
                } else {
                    Ok(ok.clone())
                };
                async move { r }
            },
            "r1",
            &hosts,
            POLL,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let e = wait_with(
            || async { Err(anyhow!("hub down")) },
            "r1",
            &hosts,
            POLL,
            Duration::from_millis(100),
        )
        .await
        .unwrap_err();
        assert!(format!("{e}").contains("hub down"), "{e}");
    }

    #[tokio::test]
    async fn wait_ends_when_every_host_runs_the_commit_it_built() {
        let s = state_with(
            &[("a", Some("abc")), ("b", Some("abc"))],
            &[("a", true, Some("abc")), ("b", true, Some("abc"))],
        );
        waited(s, &["a", "b"], Duration::from_secs(5))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn wait_reports_a_failure_that_names_the_commit_the_host_runs_as_refused() {
        let s = state_with(&[("a", Some("abc"))], &[("a", false, Some("abc"))]);
        let e = waited(s, &["a"], Duration::from_secs(5)).await.unwrap_err();
        assert!(format!("{e}").contains("refused"), "{e}");
    }

    #[tokio::test]
    async fn wait_fails_on_a_refusal_and_on_a_host_that_never_restarts() {
        let refused = state_with(&[("a", Some("old"))], &[("a", false, None)]);
        let e = waited(refused, &["a"], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(format!("{e}").contains("refused"), "{e}");
        // Built `new`, still reports `old`: no supervisor restart.
        let stuck = state_with(&[("a", Some("old"))], &[("a", true, Some("new"))]);
        let e = waited(stuck, &["a"], Duration::from_millis(100))
            .await
            .unwrap_err();
        assert!(format!("{e}").contains("not every host"), "{e}");
        let silent = state_with(&[("a", Some("old"))], &[]);
        assert!(
            waited(silent, &["a"], Duration::from_millis(100))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_replaced_binary_must_run_and_exit_zero_to_be_followed() {
        let (_t, _origin, _clone, exe) = fixture();
        let bin = exe.with_file_name("probe");
        let put = |body: &str| crate::write_script(&bin, body);
        put("#!/bin/sh\necho 'agent-fleet 0.1.0 abc1234'\n");
        assert_eq!(
            binary_says(&bin).await.unwrap(),
            "agent-fleet 0.1.0 abc1234"
        );
        put("#!/bin/sh\necho boom; exit 3\n");
        assert!(binary_says(&bin).await.is_err(), "exits non-zero");
        put("");
        assert!(
            binary_says(&bin).await.is_err(),
            "empty: exits 0 but says nothing"
        );
        put("#!/bin/sh\necho hello\n");
        assert!(binary_says(&bin).await.is_err(), "not this program");
        assert!(binary_says(&exe.with_file_name("missing")).await.is_err());
    }

    #[tokio::test]
    async fn a_hub_follows_only_the_same_commit_or_one_built_on_it() {
        let (_t, _origin, clone, _exe) = fixture();
        let old = sh(&clone, &["rev-parse", "HEAD"]);
        sh(&clone, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let new = sh(&clone, &["rev-parse", "HEAD"]);
        sh(&clone, &["checkout", "-q", "-b", "side", &old]);
        sh(&clone, &["commit", "-q", "--allow-empty", "-m", "side"]);
        let side = sh(&clone, &["rev-parse", "HEAD"]);
        let says = |c: &str| format!("agent-fleet 0.1.0 {c}");
        let can = |running: Option<&str>, says: &str| {
            let (clone, running, says) =
                (clone.clone(), running.map(String::from), says.to_string());
            async move { can_follow(&clone, running.as_deref(), &says).await }
        };
        assert!(
            can(Some(&old), &says(&new)).await.is_ok(),
            "newer: an update"
        );
        assert!(
            can(Some(&new), &says(&new)).await.is_ok(),
            "the same commit rebuilt"
        );
        let e = can(Some(&new), &says(&old)).await.unwrap_err();
        assert!(
            matches!(&e, Refusal::Definite(w) if w.contains("older or unrelated")),
            "{e:?}"
        );
        assert!(
            matches!(
                can(Some(&new), &says(&side)).await,
                Err(Refusal::Definite(_))
            ),
            "unrelated"
        );
        // Unknown means no: a commit git has not heard of, no commit, no clone.
        assert!(
            can(
                Some(&new),
                "agent-fleet 0.1.0 0123456789abcdef0123456789abcdef01234567"
            )
            .await
            .is_err()
        );
        assert!(can(None, &says(&old)).await.is_err(), "own commit unknown");
        assert!(
            can(Some(&new), "agent-fleet 0.1.0").await.is_err(),
            "no commit in the line"
        );
        assert!(
            can(Some(&new), "agent-fleet 0.1.0 (unknown)")
                .await
                .is_err()
        );
        assert!(
            can_follow(Path::new("/nonexistent"), Some(&new), &says(&old))
                .await
                .is_err()
        );
        assert!(
            can_follow(Path::new("/nonexistent"), Some(&old), &says(&new))
                .await
                .is_err(),
            "no clone: cannot tell"
        );
    }

    #[tokio::test]
    async fn what_git_cannot_tell_is_retried_and_says_why() {
        let (_t, _origin, clone, _exe) = fixture();
        let new = sh(&clone, &["rev-parse", "HEAD"]);
        let ask = |clone: &Path, says: String| {
            let (clone, new) = (clone.to_path_buf(), new.clone());
            async move { can_follow(&clone, Some(&new), &says).await }
        };
        // A commit git has not fetched (exit 128): ask again later, with git's own words.
        let e = ask(
            &clone,
            "agent-fleet 0.1.0 0123456789abcdef0123456789abcdef01234567".into(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&e, Refusal::Retry(w) if w.contains("git exited") && w.contains("128")),
            "{e:?}"
        );
        // No clone to ask: git cannot run there.
        let e = ask(
            Path::new("/nonexistent"),
            format!("agent-fleet 0.1.0 {}", "a".repeat(40)),
        )
        .await
        .unwrap_err();
        assert!(matches!(e, Refusal::Retry(_)), "{e:?}");
        // A line that names no commit, and an unknown own commit, are definite.
        assert!(matches!(
            ask(&clone, "agent-fleet 0.1.0".into()).await,
            Err(Refusal::Definite(_))
        ));
    }

    #[tokio::test]
    async fn a_probe_that_did_not_run_is_retried_and_one_that_said_nothing_is_readable() {
        let none = tokio::process::Command::new("/nonexistent/agent-fleet");
        assert!(matches!(
            probe(none, Duration::from_secs(5)).await,
            Err(Refusal::Retry(_))
        ));
        let mut quiet = tokio::process::Command::new("sh");
        quiet.arg("-c").arg("exit 4");
        match probe(quiet, Duration::from_secs(5)).await {
            Err(Refusal::Definite(w)) => assert!(w.contains("(no output)"), "{w}"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_probe_passes_on_exit_zero_and_reports_what_a_failure_said() {
        let t = tempfile::tempdir().unwrap();
        let sh_c = |script: &str| {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(script);
            c
        };
        assert!(probe(sh_c("exit 0"), Duration::from_secs(5)).await.is_ok());
        let e = probe(
            sh_c("echo 'the log holds 3 events' >&2; exit 1"),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&e, Refusal::Definite(w) if w.contains("the log holds 3 events")),
            "{e:?}"
        );
        let e = probe(sh_c("sleep 30"), Duration::from_millis(200))
            .await
            .unwrap_err();
        assert!(
            matches!(&e, Refusal::Retry(w) if w.contains("timed out")),
            "a timeout proved nothing: {e:?}"
        );
        drop(t);
    }

    #[test]
    fn short_never_panics_on_odd_input() {
        assert_eq!(short(Some("0123456789abcdef")), "0123456");
        assert_eq!(short(Some("abc")), "abc");
        assert_eq!(short(Some("ééééé")), "ééééé");
        assert_eq!(short(None), "unknown");
    }
}
