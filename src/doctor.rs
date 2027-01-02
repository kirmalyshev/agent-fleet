//! `agent-fleet doctor`: what needs a human look, read off the state. Pure, like the reducer.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use crate::event::Behind;
use crate::event::{AgentState, Level};
use crate::state::{Agent, Hold, State, Worktree};
use crate::state::{workers, worktree_of};
use crate::ui::{ago, at, dur, hold};
use crate::update::short;

mod profiles;
pub use profiles::{profile_findings, window_findings};

/// Idle, done or blocked this long: the agent is stale.
pub const STALE: Duration = Duration::hours(2);
/// Working this long with no CPU and no change in its worktree: the agent may be hung.
pub const HUNG: Duration = Duration::minutes(30);
/// `HUNG` for an agent no `proc.hung` names: its own stall, or one the watch cannot see into.
pub const HUNG_UNPROVEN: Duration = Duration::minutes(90);
pub const HUNG_CPU_PCT: u32 = 2;
pub const HEAVY_RSS_KB: u64 = 4 * 1024 * 1024;
pub const HEAVY_CPU_PCT: u32 = 200;

/// Where an agent or a stray process group becomes a `heavy` finding: the machine's `[doctor]`
/// table, these defaults when unset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeavyLimits {
    pub rss_kb: u64,
    pub cpu_pct: u32,
    /// Swap in use past which a host is a `swap` finding; off unless the machine sets it.
    pub swap_used: Option<u64>,
    /// `[tells] quiet_to_leads`: a tell that waits on purpose is not yet `undelivered`.
    pub quiet_tells: bool,
}

impl Default for HeavyLimits {
    fn default() -> Self {
        Self {
            rss_kb: HEAVY_RSS_KB,
            cpu_pct: HEAVY_CPU_PCT,
            swap_used: None,
            quiet_tells: false,
        }
    }
}
/// Commits this old and still on no remote are worth a nudge.
pub const UNPUSHED: Duration = Duration::hours(1);
/// How long a worktree no agent holds keeps commits on no remote before the coordinator is asked
/// about it (#455).
pub const ORPHAN_ASK: Duration = Duration::hours(24);
/// A clean worktree nobody works in, untouched this long, is clutter.
pub const ABANDONED: Duration = Duration::days(3);
/// A clean worktree nobody works in, still running processes this long after it last changed.
pub const LEFTOVER: Duration = Duration::minutes(10);
/// A refused kill stays a finding this long.
pub const REFUSED: Duration = Duration::hours(1);
/// Queued this long for a resource: worth a look at who holds it.
pub const QUEUED: Duration = Duration::minutes(10);
/// A `heavy` queue's seat takes this long to outlive: its waits are meant to be long, so only
/// a half-hour wait is a finding at all.
pub const HEAVY_WAIT: Duration = Duration::minutes(30);
/// Idle, done or held this long while work queues for its profile's seat is a `seat` finding.
pub const SEAT_IDLE: Duration = Duration::minutes(15);
/// A tell still undelivered this long: its recipient is busy, blocked, or has no host ringing.
pub const UNDELIVERED: Duration = Duration::minutes(10);
/// A quota window this full with its reset still ahead: slow down or it will run out.
pub const QUOTA_PCT: f64 = 90.0;
/// A spawn request unanswered this long means its host is not listening.
pub const SPAWN_UNANSWERED: Duration = Duration::minutes(5);
/// Idle or blocked this long after working: somebody should be told. Same as `host --stall-min`.
pub const STALLED: Duration = Duration::minutes(crate::spawn::STALL_MIN as i64);
/// A failed spawn stays a finding this long.
pub const SPAWN_FAILED: Duration = Duration::hours(1);
/// A host's latest self-update that failed is a finding for this long after the request, and
/// longer while the host still runs the commit it failed on (nothing will ask it again until
/// `origin/main` moves); one a live host left unanswered is a finding from `UPDATE_UNANSWERED`
/// after it.
pub const UPDATE_FAILED: Duration = Duration::seconds(UPDATE_UNANSWERED.num_seconds() + 45 * 60);
/// A failed update is kept past `UPDATE_FAILED` only while its host reported this recently.
pub const UPDATE_HOST_RECENT: Duration = Duration::hours(24);
/// Above the longest an update can take to answer: the wait for another update's lock, one for
/// a seat in the heavy queue, the lock again and the build, with 5 minutes for the git steps.
pub const UPDATE_UNANSWERED: Duration = Duration::seconds(
    (2 * crate::update::LOCK_WAIT.as_secs()
        + crate::update::SEAT_WAIT.as_secs()
        + crate::update::BUILD.as_secs()) as i64
        + 5 * 60,
);
/// How long a host's updates may keep getting no seat in the heavy queue before it is a finding.
pub const UPDATE_NO_SEAT: Duration = Duration::hours(1);
/// The same where the update waits behind every job (`update::NO_QUIET`): that wait is meant.
pub const UPDATE_NO_QUIET: Duration = Duration::hours(12);
/// A `proc.hung` report confirmed this recently is kill proof: three watch ticks.
pub const HUNG_FRESH: Duration = Duration::minutes(6);
/// A hot-group report this old is stale: the host scans every five minutes.
pub const HOG_FRESH: Duration = Duration::minutes(10);
/// A scan time this old stands still, and a tree that has held it this long is named (#2399): a
/// host scans every 5 minutes, longer on a loaded machine, so six scans are no false finding.
pub const SCAN_HELD: Duration = Duration::minutes(30);
/// A stopped hot group stays visible this long.
pub const HOG_STOPPED: Duration = Duration::hours(1);
/// A host whose last `host.health` is older than this is not live (`host_live`).
pub const HOST_LIVE: Duration = Duration::minutes(10);

/// Whether a host whose last report came at `last` is live at `now`: `HOST_LIVE` old still is.
pub fn host_live(last: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now - last <= HOST_LIVE
}

/// Hosts that agree on a commit `origin/main` left behind this long are a `build` finding: the
/// self-update (asked within 5 min, done in minutes) did not take.
pub const BEHIND: Duration = Duration::minutes(15);
/// A host behind this long with a merge on it is a `build` finding: merges may be what keeps the
/// merged change from being rolled out (#1468).
const HELD_BY_MERGE: Duration = Duration::minutes(10);

/// Why the newest update `host` answered failed: it says what clears it.
fn last_failure<'s>(s: &'s State, host: &str) -> Option<&'s str> {
    let newest = s
        .updates
        .values()
        .filter_map(|u| Some((u.since, u.results.get(host)?)))
        .max_by_key(|(since, _)| *since)?;
    newest.1.error()
}

/// `update waits for a merge since …`, in place of `name`'s other `build` line, once it has been
/// behind for `HELD_BY_MERGE`. The caller saw a merge on it.
pub fn waits_for_merge(out: &mut Vec<Finding>, s: &State, name: &str, now: DateTime<Utc>) {
    let Some(h) = s.hosts.get(name) else { return };
    let Some(since) = h.behind_since.filter(|t| now - *t >= HELD_BY_MERGE) else {
        return;
    };
    out.retain(|f| !(f.kind == "build" && f.subject == name));
    out.push(finding(
        "build",
        name,
        format!(
            "update waits for a merge since {}: runs {}, behind origin/main",
            at(now, since),
            short(h.commit.as_deref())
        ),
    ));
}
/// Files every branch touches; sharing them is not duplicate work.
const SHARED_BY_ALL: &[&str] = &[
    "bun.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "Cargo.lock",
    "uv.lock",
];

/// A file this many worked worktrees change is one every change touches, as a code map or a
/// spec is: sharing it says nothing about duplicate work (#2581).
const MANY_BRANCHES: usize = 10;

/// Each file that two or more of `busy` change, with how many do, the most shared first. Lock
/// files and those `MANY_BRANCHES` change are left out.
fn shared_among<'s>(busy: &[(&String, &'s Worktree)]) -> Vec<(&'s str, usize)> {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, w) in busy {
        for f in &w.state.files {
            if !SHARED_BY_ALL.iter().any(|l| f.ends_with(l)) {
                *by.entry(f).or_default() += 1;
            }
        }
    }
    let mut out: Vec<(&str, usize)> = by
        .into_iter()
        .filter(|(_, n)| (2..MANY_BRANCHES).contains(n))
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    out
}

/// `shared_among` the worktrees live agents work in, for the line that folds the pairs.
pub fn shared_files(s: &State) -> Vec<(String, usize)> {
    let keys: BTreeSet<&String> = s
        .agents
        .values()
        .filter_map(|a| worktree_of(s, a).map(|(k, _)| k))
        .collect();
    let busy: Vec<(&String, &Worktree)> = keys
        .into_iter()
        .filter_map(|k| s.worktrees.get_key_value(k))
        .collect();
    shared_among(&busy)
        .into_iter()
        .map(|(f, n)| (f.to_string(), n))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    /// The kinds, and who handles each, are in `web/src/findings.ts`, held by the test
    /// `every_finding_kind_says_who_handles_it_and_only_a_persons_job_is_red`.
    pub kind: &'static str,
    /// The agent id or `<host>:<path>` it is about.
    pub subject: String,
    pub detail: String,
}

/// Who ends the processes a finding names. The findings are written with it and read back with it
/// (`Finding::kill`), so a wording has one place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kill {
    /// The fleet only reports it: `agent-fleet kill` refuses it, and a person may end it.
    Person,
    Fleet,
    /// What a removed worktree left running; `agent-fleet kill` judges each pid.
    Left,
}

impl Kill {
    /// The longer words first: the last ones end the first ones too.
    const ALL: [Kill; 3] = [Kill::Person, Kill::Fleet, Kill::Left];

    fn words(self) -> &'static str {
        match self {
            Kill::Person => " — a person can: kill ",
            Kill::Fleet => " — kill: agent-fleet kill ",
            Kill::Left => ": kill ",
        }
    }

    /// The end of a finding's detail that names `pids`.
    fn line(self, pids: &[u32]) -> String {
        let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
        format!("{}{}", self.words(), pids.join(" "))
    }
}

/// The kinds a person must act on now, and what they do about each: the rows of `FINDING_PLAIN`
/// (`web/src/findings.ts`) that say `you`, word for word. The same test as above fails while the
/// two differ.
pub const ONLY_YOU: [(&str, &str); 18] = [
    (
        "panes",
        "This machine's panes cannot be read on the board as set up; the detail says which half is missing.",
    ),
    (
        "spool",
        "Writes wait on this machine: the program that replays them has not moved for a minute. The detail names it; look at it. Nothing is ended.",
    ),
    (
        "battery",
        "A machine runs on its battery at 20% or less. Plug it in: at 0% every agent on it stops at once.",
    ),
    (
        "away",
        "The coordinator's chat in T3 Code needs you, so work or tells stand still; the detail says what: open T3 Code, renew the token, or answer or approve what the chat asks. Cards still reach this board.",
    ),
    (
        "coordinator-unlisted",
        "The coordinator's chat is not listed, so it gets no tells and no cards. Look that T3 Code is open and the chat is not archived; `agent-fleet coordinator move --to herdr` brings it back.",
    ),
    (
        "coordinator-unproved",
        "An earlier coordinator may still run in the background, so no new one is started. The detail names the command that ends it; then start the coordinator again.",
    ),
    (
        "coordinator-move",
        "A move of the coordinator between herdr and T3 Code stands still; `agent-fleet coordinator move --to herdr` takes it back.",
    ),
    (
        "coordinator-seat",
        "The file that says where the coordinator sits cannot be read, so the fleet starts and ends nothing for it; the detail says why.",
    ),
    (
        "rotate",
        "The coordinator's swap to a fresh session failed; the host asks again after its next compaction. If its pane was left at the shell, it needs a start by hand: the BLOCKED tell has the command.",
    ),
    (
        "missing",
        "This machine lacks a program the fleet needs, or `gh` is not signed in or could not be checked; the detail has what fixes it.",
    ),
    (
        "hub-file",
        "The file that tells the commands on this machine where the hub is has an old address, so they fail; the detail has the file and the address to write into it.",
    ),
    (
        "program-refused",
        "A file in this machine's programs folder was refused, so the fleet does not know its program; the detail says why.",
    ),
    (
        "model-class",
        "In [classes] of fleet.toml a class names a profile that does not exist, or a class that a role needs has no profile. The detail names which; correct it there.",
    ),
    (
        "program-unknown",
        "A profile names an agent program this machine does not know, so a spawn of it here is refused; the detail has the file to add.",
    ),
    (
        "forge-broken",
        "The server of a repository's `[forge]` entry cannot be asked, or its token's file is open to others; the detail has what fixes it.",
    ),
    (
        "unproven",
        "Grok Build on this machine is of a major version the fleet's guard was not proven on; the detail has the proof script.",
    ),
    (
        "tick",
        "No scheduler completes `coordinator tick` on the coordinator's host, so red or conflicting PRs wake nobody; the detail has the scheduler line.",
    ),
    ("bug", "agent-fleet caught a bug in itself."),
];

impl Finding {
    /// What it says before its kill line, who ends the processes, and which.
    pub fn kill(&self) -> Option<(&str, Kill, Vec<u32>)> {
        Kill::ALL.into_iter().find_map(|by| {
            let (said, pids) = self.detail.rsplit_once(by.words())?;
            let pids: Option<Vec<u32>> = pids.split(' ').map(|p| p.parse().ok()).collect();
            Some((said, by, pids?))
        })
    }

    /// Only the person can fix it; every other finding the fleet or a lead handles.
    pub fn only_you(&self) -> bool {
        self.what_to_do().is_some()
    }

    /// What the person does about it, in the board's words.
    pub fn what_to_do(&self) -> Option<&'static str> {
        let row = ONLY_YOU.iter().find(|(kind, _)| *kind == self.kind)?;
        Some(row.1)
    }
}

pub(crate) fn finding(kind: &'static str, subject: impl Into<String>, detail: String) -> Finding {
    Finding {
        kind,
        subject: subject.into(),
        detail,
    }
}

/// #1882: what this machine lacks. `missing` is `setup::missing`'s answer.
pub fn missing_findings(missing: Vec<(&str, String)>) -> Vec<Finding> {
    missing
        .into_iter()
        .map(|(program, line)| finding("missing", program, line))
        .collect()
}

/// #3016: the file that commands take the hub's address from is behind the host's own.
pub fn hub_file_finding(at: String, says: &str, host: &str) -> Finding {
    let detail = format!(
        "this file names the hub at {says}, which does not answer to this fleet's token; the host on this \
         computer uses {host}. Commands that are given no address go by it and fail: write \
         {host} into it"
    );
    finding("hub-file", at, detail)
}

/// #2791: a lead past its limit that no host asks to hand itself over, and why.
pub fn rotate_refused_findings(refused: Vec<(String, String)>) -> Vec<Finding> {
    refused
        .into_iter()
        .map(|(lead, why)| {
            let detail = format!(
                "due to hand itself over and not asked, as the handover would be refused: {why}"
            );
            finding("rotate-refused", lead, detail)
        })
        .collect()
}

/// [`rotate_refused_findings`] of this machine's own look, less the leads that its host's last
/// report already put into `said`: a host of an older build reports none.
pub fn rotate_refused_here(refused: Vec<(String, String)>, said: &[Finding]) -> Vec<Finding> {
    let mut here = rotate_refused_findings(refused);
    here.retain(|f| !(said.iter()).any(|x| x.kind == f.kind && x.subject == f.subject));
    here
}

/// How long a move of the coordinator may stand in one state before it is said.
const MOVE_STUCK: std::time::Duration = std::time::Duration::from_secs(45 * 60);

/// A seated chat that the fleet does not list this long gets no tells and no cards.
const CHAT_UNLISTED: std::time::Duration = std::time::Duration::from_secs(3 * 60);

/// The last start of this machine's host took a minute or more (#3019).
pub fn host_start_finding(host: &str, data_dir: &std::path::Path) -> Option<Finding> {
    crate::host_start::slow(data_dir).map(|said| finding("host-start", host, said))
}

/// #2227: the coordinator's seat file cannot be read, so the fleet starts and ends nothing for
/// it; or a move has stood still.
pub fn coordinator_seat_findings(data_dir: &std::path::Path, listed: bool) -> Vec<Finding> {
    let since = || {
        std::fs::metadata(crate::seat::path(data_dir))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
    };
    // Said beside what the seat says: nothing starts one while this stands (#2409).
    let unproved = crate::ended::unproved::refusal(data_dir).map(|why| {
        let file = crate::ended::unproved::path(data_dir);
        finding(
            "coordinator-unproved",
            "coordinator",
            format!("{why}. The record is in {}", file.display()),
        )
    });
    let unread = crate::ended::unproved::unread(data_dir).map(|why| {
        let file = crate::ended::unproved::path(data_dir);
        finding(
            "coordinator-unread",
            "coordinator",
            format!(
                "whether an earlier coordinator runs is not known: {why}. It was only seen at \
                 work, so a coordinator is still started. The record is in {}",
                file.display()
            ),
        )
    });
    let seat = match crate::seat::read(data_dir) {
        crate::seat::Read::Seat(s)
            if !matches!(s.at, crate::seat::At::Seated { .. })
                && since().is_some_and(|age| age > MOVE_STUCK) =>
        {
            vec![finding(
                "coordinator-move",
                "coordinator",
                "a move of the coordinator stands still: see coordinator-move.log in the data \
                 folder. `agent-fleet coordinator move --to herdr` takes it back"
                    .to_string(),
            )]
        }
        crate::seat::Read::Seat(s)
            if matches!(s.at, crate::seat::At::Seated { .. })
                && !listed
                && since().is_some_and(|age| age > CHAT_UNLISTED) =>
        {
            vec![finding(
                "coordinator-unlisted",
                "coordinator",
                "the coordinator sits in a chat in T3 Code, and the fleet does not list it: it \
                 gets no tells and no cards. Look that T3 Code is open and the chat is not \
                 archived; `agent-fleet coordinator move --to herdr` brings it back"
                    .to_string(),
            )]
        }
        crate::seat::Read::Unreadable(why) => vec![finding(
            "coordinator-seat",
            "coordinator",
            format!(
                "{why}. The fleet starts and ends nothing for the coordinator while this file \
                 cannot be read; an older agent-fleet cannot read a newer file"
            ),
        )],
        _ => Vec::new(),
    };
    seat.into_iter().chain(unproved).chain(unread).collect()
}

/// `comeback`: the return after a crash waits for room (#2215).
pub fn comeback_findings(waits: Option<String>) -> Vec<Finding> {
    waits
        .into_iter()
        .map(|why| finding("comeback", "return", why))
        .collect()
}

/// `comeback`: the return after a crash is on and herdr, by `config`, resumes sessions by itself
/// too (#2215): it does so unless the file says `false`, also when it says nothing or is not there.
pub fn herdr_resume_finding(on: bool, config: &std::path::Path) -> Option<Finding> {
    if !on {
        return None;
    }
    let file = config.display();
    let cannot = |why: String| {
        format!("whether herdr resumes sessions by itself cannot be told: {file}: {why}")
    };
    let said = match std::fs::read_to_string(config) {
        Ok(text) => text.parse::<toml::Table>().map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(e) => Err(e.to_string()),
    };
    let key = said.map(|t| {
        let session = t.get("session");
        session
            .and_then(|s| s.get("resume_agents_on_restore"))
            .cloned()
    });
    let detail = match key {
        Ok(Some(toml::Value::Boolean(false))) => return None,
        Ok(None | Some(toml::Value::Boolean(true))) => format!(
            "the return after a crash is on and herdr resumes sessions by itself too: set \
             `resume_agents_on_restore = false` under `[session]` in {file}"
        ),
        Ok(Some(_)) => cannot("`resume_agents_on_restore` is no true or false".into()),
        Err(why) => cannot(why),
    };
    Some(finding("comeback", "herdr", detail))
}

/// #1469: this machine's `brief.md` or `coordinator.md` is behind the shipped text.
pub fn shipped_findings(dir: &std::path::Path, instance: &str) -> Vec<Finding> {
    crate::shipped::stale(dir)
        .into_iter()
        .map(|s| finding("shipped", s.path.display().to_string(), s.detail(instance)))
        .collect()
}

/// The programs of this machine's own folder: where each comes from, and why a file there is no
/// program. A refused file protects no process of its program from being stopped.
pub fn program_findings(
    local: &[(&str, std::path::PathBuf)],
    refused: &[(std::path::PathBuf, String)],
) -> Vec<Finding> {
    let local = local.iter().map(|(kind, file)| {
        let detail = format!("a program of this machine, from {}", file.display());
        finding("program", *kind, detail)
    });
    let refused = refused.iter().map(|(file, why)| {
        let detail = format!("refused, so the fleet does not know its program: {why}");
        finding("program-refused", file.display().to_string(), detail)
    });
    local.chain(refused).collect()
}

/// The programs each host said it knows (#2007).
pub fn host_program_findings(s: &State) -> Vec<Finding> {
    let listed = s.hosts.iter().filter(|(_, h)| !h.programs.is_empty());
    listed
        .map(|(name, h)| {
            let of = |source: &str| {
                let kinds = h.programs.iter().filter(|p| p.source == source);
                let kinds: Vec<&str> = kinds.map(|p| p.kind.as_str()).collect();
                (!kinds.is_empty()).then(|| format!("{source}: {}", kinds.join(", ")))
            };
            let said: Vec<String> = ["built-in", "shipped", "local"]
                .into_iter()
                .filter_map(of)
                .collect();
            finding("program", name.clone(), said.join("; "))
        })
        .collect()
}

/// The profiles of the connected repositories whose kind this machine does not know, so that
/// its host refuses to spawn them.
pub fn unknown_kind_findings(
    host: &str,
    checkouts: &BTreeMap<String, std::path::PathBuf>,
    machine: Option<&std::path::Path>,
) -> Vec<Finding> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (repo, checkout) in checkouts {
        // A fleet.toml that does not load is another finding's to tell.
        let Ok((cfg, _)) = crate::fleet_config::load_in(checkout, machine) else {
            continue;
        };
        for (name, profile) in &cfg.profiles {
            if let Some(why) = crate::program::unknown(&profile.kind)
                && seen.insert((name.clone(), profile.kind.clone()))
            {
                out.push(finding(
                    "program-unknown",
                    format!("profile {name}"),
                    format!("{repo}: a spawn of it on host {host} is refused: {why}"),
                ));
            }
        }
    }
    out
}

/// What `[classes]` does not say well for a connected repository: a profile there is none of, and
/// a class a role needs with none (#2823). A rule with no profile of a class is no fault: it pins
/// a program or an account. `[classes]` is the machine's, so its fault is said once, with no
/// repository named but where the repository's own `[roles]` asks for the class.
pub fn class_findings(
    checkouts: &BTreeMap<String, std::path::PathBuf>,
    machine: Option<&std::path::Path>,
) -> Vec<Finding> {
    use crate::fleet_config::{SetIn, word};
    let mut said = BTreeSet::new();
    for (repo, checkout) in checkouts {
        let Ok((cfg, _)) = crate::fleet_config::load_in(checkout, machine) else {
            continue;
        };
        if cfg.classes.is_empty() {
            continue;
        }
        for (class, names) in &cfg.classes {
            for n in names.iter().filter(|n| !cfg.profiles.contains_key(*n)) {
                said.insert((
                    format!("classes {}", word(class)),
                    format!("there is no profile {n:?}"),
                ));
            }
        }
        for m in cfg.models().iter().filter(|m| m.profiles.is_empty()) {
            let by = match m.set_in {
                SetIn::Repository => format!(" by [roles] of {repo}"),
                SetIn::Machine | SetIn::BuiltIn => String::new(),
            };
            said.insert((
                format!("classes {}", word(m.class)),
                format!(
                    "no profile has this class, which the {} takes{by}",
                    word(m.role)
                ),
            ));
        }
    }
    said.into_iter()
        .map(|(on, why)| finding("model-class", on, why))
        .collect()
}

/// This machine's Grok Build is of another major version than the fleet's guard was proven on.
/// `here` is `setup::grok_here`'s answer.
pub fn grok_findings(here: Option<(std::path::PathBuf, Option<String>)>) -> Vec<Finding> {
    let major = |v: &str| v.split('.').next().map(str::to_string);
    let proven = crate::program::grok::PROVEN_VERSION;
    let Some((program, Some(line))) = here else {
        return Vec::new();
    };
    // `grok 2.0.25 (…)`
    let here = line.split_whitespace().nth(1).unwrap_or_default();
    if major(here) == major(proven) {
        return Vec::new();
    }
    vec![finding(
        "unproven",
        program.display().to_string(),
        format!(
            "Grok Build {here} is here; the fleet's guard was proven on {proven} and not on this \
             major version: run scripts/grok-live-proof.sh from the agent-fleet repository"
        ),
    )]
}

/// Agents herdr lists in the fleet's session that the hub has no record of (`panes`: pane id and
/// the name herdr gives it): live agents nobody can reach through the fleet (#206).
pub fn unknown_panes(
    s: &State,
    host: &str,
    session: &str,
    panes: &[(String, Option<String>)],
) -> Vec<Finding> {
    let prefix = crate::agent_id::agent_prefix(host, session);
    panes
        .iter()
        // herdr's empty name is no name (the host takes it so)
        .map(|(pane, name)| (pane, name.as_ref().filter(|n| !n.is_empty())))
        .filter(|(pane, name)| {
            let named = format!("{prefix}{}", name.map_or(pane.as_str(), |n| n.as_str()));
            // known by name, or by the pane (the hub's name may differ from herdr's)
            !s.agents.contains_key(&named)
                && !s
                    .agents
                    .iter()
                    .any(|(id, a)| id.starts_with(&prefix) && a.pane.as_deref() == Some(pane))
        })
        .map(|(pane, name)| {
            let fix = name.map_or("<name>", |n| n.as_str());
            finding(
                "unknown-pane",
                format!("{host}:{pane}"),
                format!(
                    "herdr has an agent in {pane}{} that the hub does not know; \
                     agent-fleet adopt {pane} {fix}",
                    name.map_or(String::new(), |n| format!(" ({n})"))
                ),
            )
        })
        .collect()
}

/// `agent-name`: an agent of `host` up under a name its multiplexer (`refuses`) will not start a
/// program under, as the pane id the fleet gives a pane without a name: no restart and no return
/// after a crash until it has one (#2512).
pub fn unusable_names(
    s: &State,
    host: &str,
    refuses: impl Fn(&str) -> Option<String>,
) -> Vec<Finding> {
    s.agents
        .iter()
        .filter(|(_, a)| a.host == host)
        .filter(|(_, a)| !a.pane.as_deref().is_some_and(crate::mux::chat_pane))
        .filter_map(|(id, _)| {
            let why = refuses(crate::agent_id::short(id))?;
            Some(finding(
                "agent-name",
                id.clone(),
                format!(
                    "{why}; until then it is not restarted and does not come back after a \
                     crash: agent-fleet rename {id} <new-name>"
                ),
            ))
        })
        .collect()
}

/// `name`: a pane the hub holds under another name than herdr's (#711). The fleet's name is the
/// one tells, doorbells, lead chains and tasks address, so a herdr-side rename is shown, not
/// taken over: only `agent-fleet rename` moves those records, after its checks. Left alone, the
/// host keeps the fleet's name while the pane runs the same session (#760).
pub fn name_mismatches(
    s: &State,
    host: &str,
    session: &str,
    panes: &[(String, Option<String>)],
) -> Vec<Finding> {
    let prefix = crate::agent_id::agent_prefix(host, session);
    panes
        .iter()
        .filter_map(|(pane, name)| {
            let name = name.as_deref().filter(|n| !n.is_empty())?;
            let (id, _) = s
                .agents
                .iter()
                .find(|(id, a)| id.starts_with(&prefix) && a.pane.as_deref() == Some(pane))?;
            let ours = crate::agent_id::short(id);
            if ours == name {
                return None;
            }
            let detail = if s.renamed_to(&format!("{prefix}{name}")) == Some(id) {
                format!(
                    "herdr still calls {pane} {name}, renamed to {ours}; its host renames it in herdr within a tick, and tries again every 5 minutes"
                )
            } else if let Some(why) = s.rename_problem(id, &format!("{prefix}{name}"), pane, Utc::now())
            {
                // The hub would refuse the command, so it is not offered (#759).
                format!(
                    "herdr calls {pane} {name}, the fleet {ours}; the hub would refuse renaming it to {name}: {why}; the fleet keeps {ours}"
                )
            } else {
                format!(
                    "herdr calls {pane} {name}, the fleet {ours}; agent-fleet rename {id} {name} \
                     moves its task, roles and tells to {name}; until then the fleet keeps {ours}"
                )
            };
            Some(finding("name", format!("{host}:{pane}"), detail))
        })
        .collect()
}

/// A devin's compactions count only from its `PostCompaction` hook (#651): without it its
/// worn-out handoff is silently off. `home` is this host's.
pub fn devin_hooks(s: &State, host: &str, home: &std::path::Path) -> Option<Finding> {
    let devin = |a: &Agent| a.host == host && a.kind.as_deref() == Some("devin");
    let wired = [".config/devin/config.json", ".claude/settings.json"]
        .iter()
        .filter_map(|f| std::fs::read(home.join(f)).ok())
        .filter_map(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .any(|v| {
            ["PostCompaction", "PostCompact"]
                .iter()
                .any(|e| v["hooks"][e].to_string().contains("hook signal"))
        });
    (s.agents.values().any(devin) && !wired).then(|| {
        finding(
            "hooks",
            host,
            "no devin PostCompaction hook runs `agent-fleet hook signal`: a devin worn out by \
             compactions is never handed off; add it to ~/.config/devin/config.json"
                .into(),
        )
    })
}

/// A devin hears a mid-turn tell only through a PostToolUse `agent-fleet hook mail` (#578). One
/// working in a directory whose project settings and `home`'s configs lack it is deaf until its
/// turn ends; one finding per such directory. Only this host's agents, whose cwd is on this disk.
pub fn devin_mail_hooks(s: &State, host: &str, home: &std::path::Path) -> Vec<Finding> {
    let wired = |dir: &std::path::Path, files: &[&str]| {
        files
            .iter()
            .filter_map(|f| std::fs::read(dir.join(f)).ok())
            .filter_map(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .any(|v| v["hooks"]["PostToolUse"].to_string().contains("hook mail"))
    };
    let user = wired(
        home,
        &[".config/devin/config.json", ".claude/settings.json"],
    );
    let dirs: std::collections::BTreeSet<&str> = s
        .agents
        .values()
        .filter(|a| a.host == host && a.kind.as_deref() == Some("devin"))
        .filter_map(|a| a.usage.as_ref()?.cwd.as_deref())
        .collect();
    dirs.into_iter()
        .filter(|d| !user && !wired(std::path::Path::new(d), &[".claude/settings.json"]))
        .map(|d| {
            finding(
                "hooks",
                format!("{host}:{d}"),
                "no PostToolUse `agent-fleet hook mail` in the project's .claude/settings.json: \
                 a devin here gets a tell only when its turn ends; add the hook there"
                    .into(),
            )
        })
        .collect()
}

/// `review-capacity` (#565): a repository whose implementer profiles (those `rules_for` it name, of a
/// kind that cannot run review subagents: not claude) have
/// no reviewer configured, or whose reviewer candidates cannot all start now: no seat under the
/// `cap`, no quota, or Claude Code untrusted on every live host that connects the repository. One
/// reason per candidate. A candidate pinned to a host is judged there only.
pub fn review_capacity(
    s: &State,
    repo: &str,
    cfg: &crate::fleet_config::FleetConfig,
    now: DateTime<Utc>,
) -> Option<Finding> {
    // Claude workers run review subagents themselves: they need no reviewer profile.
    let implementers: std::collections::BTreeSet<&String> = cfg
        .rules_for(repo)
        .flat_map(|r| &r.profile)
        .filter(|p| cfg.profiles.get(*p).is_some_and(|p| p.kind != "claude"))
        .collect();
    let candidates: std::collections::BTreeSet<&String> = implementers
        .iter()
        .filter_map(|p| cfg.profiles.get(*p))
        .flat_map(|p| &p.review)
        .collect();
    let hosts: Vec<&String> = s
        .hosts
        .iter()
        .filter(|(_, h)| host_live(h.ts, now) && h.repos.iter().any(|r| r == repo))
        .map(|(n, _)| n)
        .collect();
    if implementers.is_empty() {
        return None;
    }
    let detail = if candidates.is_empty() {
        "no implementer profile has a `review` candidate: a READY gets no independent reviewer"
            .to_string()
    } else {
        let mut why = Vec::new();
        for rv in &candidates {
            let Some(prof) = cfg.profiles.get(*rv) else {
                continue;
            };
            let kind = crate::fleet_config::quota_kind(prof);
            if let Some(c) = prof
                .cap
                .filter(|c| crate::spawn::profile_load(s, rv, repo) >= *c as usize)
            {
                why.push(format!("{rv}: at cap {c}"));
                continue;
            }
            let on: Vec<&String> = match &prof.host {
                Some(p) => vec![p],
                None => hosts.clone(),
            };
            let blocked: Vec<String> = on
                .iter()
                .filter_map(|h| {
                    crate::spawn::quota_block_reason(s, h, &kind, now)
                        .or_else(|| {
                            crate::review::untrusted(s, &kind, h, repo)
                                .then(|| format!("Claude Code untrusted for {repo}"))
                        })
                        .map(|r| format!("{r} on {h}"))
                })
                .collect();
            if on.is_empty() {
                why.push(format!("{rv}: no live host connects {repo}"));
            } else if blocked.len() == on.len() {
                why.push(format!("{rv}: {}", blocked.join("; ")));
            } else {
                return None;
            }
        }
        format!("no reviewer candidate can start now: {}", why.join("; "))
    };
    Some(finding("review-capacity", repo, detail))
}

/// One agent holding a profile's seat while work waits for it (#1177).
#[derive(Debug, Clone, PartialEq)]
pub struct SeatIdle {
    pub agent: String,
    pub profile: String,
    pub repo: String,
    /// The agent's state, and what it waits on.
    pub detail: String,
    /// When it began sitting in that state.
    pub since: DateTime<Utc>,
    /// The work that waits for a seat: submitted tasks and queued spawns of the repository.
    pub queued: Vec<String>,
    /// Nothing is left to lose in it (`recommend::keeps`) and no hold is on it. Only then is
    /// `agent-fleet retire` proposed; the host retires nothing itself.
    pub retirable: bool,
}

/// What a resting agent of `host` has committed counts as unpushed no more where the retire would
/// call it saved (#3010): after a squash merge no remote ref holds the head of the pull request.
/// `saved` is the retire's own proof, of an agent, its repository, its tree and that HEAD; no
/// answer leaves the count. For what `doctor` says: a retire asks again.
pub fn count_saved(
    s: &mut State,
    host: &str,
    now: DateTime<Utc>,
    saved: &dyn Fn(&State, &str, &str, &std::path::Path, &str) -> bool,
) {
    let resting = |a: &crate::state::Agent| {
        a.host == host
            && matches!(
                a.state,
                AgentState::Idle | AgentState::Done | AgentState::Blocked
            )
            && now - a.since >= SEAT_IDLE
    };
    let mut held = Vec::new();
    for (id, a) in s.agents.iter().filter(|(_, a)| resting(a)) {
        if let Some((key, w)) = crate::state::worktree_of(s, a)
            && w.state.unpushed > 0
            && let Some(sp) = s.spawn_of(id)
            && saved(
                s,
                id,
                &sp.request.repo,
                std::path::Path::new(&w.state.path),
                &w.state.head,
            )
        {
            held.push(key.clone());
        }
    }
    for key in held {
        if let Some(w) = s.worktrees.get_mut(&key) {
            w.state.unpushed = 0;
        }
    }
}

/// `seat` (#1177): the agents of a profile at its `cap` in `repo` that sit idle, done or held
/// for `SEAT_IDLE` while work queues for a seat. A spawn for that profile is refused right now
/// (`profile_load` at the cap), so each such agent is the seat the queued work lacks. The
/// refusal itself is no event: the cap and the queue are what show it.
pub fn seat_idle(
    s: &State,
    repo: &str,
    cfg: &crate::fleet_config::FleetConfig,
    now: DateTime<Utc>,
) -> Vec<SeatIdle> {
    let project = crate::state::task_project(repo);
    let mut queued: Vec<String> = s
        .tasks
        .iter()
        .filter(|(_, t)| t.project == project && t.state() == crate::event::TaskState::Submitted)
        .map(|(id, t)| match t.own_title(id) {
            Some(title) => format!("{id} ({title})"),
            None => id.clone(),
        })
        .collect();
    queued.extend(
        s.queued
            .iter()
            .filter(|(_, q)| q.phase.open() && q.request.target.split('#').next() == Some(repo))
            .map(|(id, q)| format!("spawn {} ({id})", q.request.target)),
    );
    if queued.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (profile, p) in &cfg.profiles {
        let Some(cap) = p.cap else { continue };
        if crate::spawn::profile_load(s, profile, repo) < cap as usize {
            continue;
        }
        for (id, a) in &s.agents {
            let Some(sp) = s.spawn_of(id) else { continue };
            if sp.request.profile != *profile || sp.request.repo != repo {
                continue;
            }
            let held_on = held(s, id, now);
            if held_on.is_none() && !matches!(a.state, AgentState::Idle | AgentState::Done) {
                continue;
            }
            if now - a.since < SEAT_IDLE {
                continue;
            }
            let open_task = s
                .tasks
                .iter()
                .any(|(_, t)| t.owner() == Some(id) && !t.state().is_terminal());
            let keeps = crate::recommend::keeps(s, id, a, now);
            let state = serde_json::to_value(a.state)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            let on = if let Some(h) = &held_on {
                h.clone()
            } else if let Some((r, _, _)) = resource_wait(s, id, a) {
                r
            } else if open_task {
                "its open task".to_string()
            } else {
                "nothing: no open task".to_string()
            };
            out.push(SeatIdle {
                agent: id.clone(),
                profile: profile.clone(),
                repo: repo.into(),
                detail: format!("{state} since {}, waits on {on}", ago(now, a.since)),
                since: a.since,
                queued: queued.clone(),
                // A hold is the one thing only this rule reads: `keeps` has no blockers.
                retirable: keeps.is_empty() && held_on.is_none(),
            });
        }
    }
    out
}

impl SeatIdle {
    /// The one line a finding and the coordinator's tell share.
    pub fn text(&self) -> String {
        let mut q: Vec<&str> = self.queued.iter().take(3).map(String::as_str).collect();
        if self.queued.len() > 3 {
            q.push("…");
        }
        let mut t = format!(
            "{} holds a {} seat ({} is at its cap) and is {}; waiting for a seat: {}",
            self.agent,
            self.profile,
            self.repo,
            self.detail,
            q.join(", ")
        );
        if self.retirable {
            t += &format!(
                "; nothing is left in it: close its task and the cleanup frees the seat; by hand, the person's yes: `agent-fleet ask retire {} '<why>'`",
                self.agent
            );
        }
        t
    }
}

/// `seat_idle` as findings.
pub fn seat_findings(
    s: &State,
    repo: &str,
    cfg: &crate::fleet_config::FleetConfig,
    now: DateTime<Utc>,
) -> Vec<Finding> {
    seat_idle(s, repo, cfg, now)
        .into_iter()
        .map(|x| finding("seat", &x.agent, x.text()))
        .collect()
}

/// The attribution invariant's self-check (#449): a process a live agent's marker owns must
/// never reach an ORPHAN finding — its own env's, or any ancestor's, up to init. When the
/// proof got through anyway, the line says "fleet bug" instead of offering the kill — an
/// attributed process is nobody's to stop but its owner's. Reads this host's environments
/// only; a pid on another host, or an environment that cannot be read, keeps its finding.
pub fn self_check(s: &State, host: &str, f: &mut [Finding]) {
    let procs = crate::scan::Procs::read();
    self_check_in(s, host, f, &procs, &crate::scan::env_mark)
}

fn self_check_in(
    s: &State,
    host: &str,
    f: &mut [Finding],
    procs: &crate::scan::Procs,
    env: &dyn Fn(u32) -> Option<crate::scan::Marks>,
) {
    let (panes, spawned) = crate::scan::marks_context(s, host);
    for x in f.iter_mut() {
        if x.kind != "orphan" {
            continue;
        }
        let Some((h, pid)) = x.subject.rsplit_once(':') else {
            continue;
        };
        if h != host {
            continue;
        }
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        let o = s.proof(h, pid).and_then(crate::state::ProcProof::orphan);
        // A stray in a live agent's tree carrying that agent's mark is expected, not a bug.
        if s.proof(h, pid)
            .is_some_and(crate::state::ProcProof::report_only)
        {
            continue;
        }
        // The marker may sit on the process or on any ancestor — attribution covers the
        // whole subtree the same way `Attrib::owner` walks it.
        let mut at = Some(pid);
        let mut owner = None;
        for _ in 0..512 {
            let Some(cur) = at else { break };
            let started = if cur == pid {
                o.map(|o| o.started)
            } else {
                procs.0.get(&cur).and_then(|p| p.started)
            };
            if let Some(marks) = env(cur)
                && let Some(a) = crate::scan::mark_owner(&marks, &panes, &spawned, started)
                    .filter(|a| s.agents.contains_key(a))
            {
                owner = Some(a);
                break;
            }
            at = procs.0.get(&cur).map(|p| p.ppid).filter(|pp| *pp > 1);
        }
        let Some(owner) = owner else {
            continue;
        };
        x.kind = "bug";
        x.detail = format!(
            "fleet bug: marked to live agent {owner} yet proved an orphan — {}",
            x.detail.split(" — kill:").next().unwrap_or(&x.detail)
        );
    }
}

/// #455: the worktrees on `host` the fleet made (herdr or a spawn) that no agent holds, with
/// commits on no remote that main does not already hold (a squash-merged branch whose remote
/// was pruned), agentless for `ORPHAN_ASK` (`Worktree::agentless_since`). Each is the coordinator's to ask about;
/// nothing pushes them.
pub fn orphan_asks<'a>(
    s: &'a State,
    host: &str,
    now: DateTime<Utc>,
) -> Vec<(&'a String, &'a Worktree)> {
    let workers = workers(s);
    s.worktrees
        .iter()
        .filter(|(key, w)| {
            w.state.host == host
                && w.state.herdr
                && w.state.unpushed > 0
                && !w.state.in_main
                && now - w.agentless_since() >= ORPHAN_ASK
                && !workers.contains_key(*key)
        })
        .collect()
}

/// Who a resource holder is for a capacity rule: its worktree, else its cwd, else its pid.
fn holder_of(s: &State, host: &str, h: &Hold) -> String {
    let Some(cwd) = h.cwd.as_deref() else {
        return format!("pid {}", h.pid);
    };
    s.worktrees
        .iter()
        .filter(|(_, w)| {
            w.state.host == host
                && (cwd == w.state.path || cwd.starts_with(&format!("{}/", w.state.path)))
        })
        .max_by_key(|(_, w)| w.state.path.len())
        .map_or(cwd.to_string(), |(k, _)| k.clone())
}

fn procs(n: u32) -> String {
    format!("{n} process{}", if n == 1 { "" } else { "es" })
}

fn mb(kb: u64) -> String {
    format!("{:.0} MB", kb as f64 / 1024.0)
}

/// `mb` of what lies at `path`, which may cost memory rather than disk (#2631).
fn mb_at(path: &std::path::Path, kb: u64) -> String {
    let of = if crate::sweep::lies_in_memory(path) {
        " of memory"
    } else {
        ""
    };
    format!("{}{of}", mb(kb))
}

/// Adds to each `tmp` line what the host's last list of leftover scratch says keeps the dir.
pub fn say_what_keeps(found: &mut [Finding], kept: &std::collections::BTreeMap<String, String>) {
    for f in found {
        // `<size> in <path>`, then what else is said, each after `; `.
        let path = f.detail.split_once(" in ").map(|(_, rest)| rest);
        let why = path
            .and_then(|p| p.split("; ").next())
            .and_then(|p| kept.get(p));
        match why.map(String::as_str) {
            Some(crate::sweep::leftover::WOULD_GO) => f.detail.push_str("; nothing keeps it"),
            Some(why) => f.detail = format!("{}; kept: {why}", f.detail),
            None => {}
        }
    }
}

/// `tmp`: the sums of the host's last look at the leftover scratch folders (#2443).
pub fn leftover_finding(sums: String) -> Finding {
    finding("tmp", "leftover-scratch", sums)
}

/// `tmp`: each scratch folder kept from a closed agent, with what keeps it (#2567).
pub fn held_findings(host: &str, base: &std::path::Path) -> Vec<Finding> {
    crate::sweep::proof::held_records(base, host)
        .into_iter()
        .map(|(_, agent, words)| finding("tmp", agent, words))
        .collect()
}

/// `tmp`: each scratch dir on this machine's disk (`base/<session>/<name>`, see `tmpdir`), in a
/// session `host`'s agents or spawns use, that holds files, with its size, named as `host`'s
/// agent. One whose agent is not up says so: nothing removed it (a pane closed while no host ran,
/// or one its agent had left before).
pub fn tmp_findings(s: &State, host: &str, base: &std::path::Path) -> Vec<Finding> {
    let subdirs = |d: &std::path::Path| -> Vec<std::fs::DirEntry> {
        let mut v: Vec<_> = std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .collect();
        v.sort_by_key(|e| e.file_name());
        v
    };
    // Only the sessions this host's agents or spawns use: the base is the machine's, shared with
    // every other instance, whose agents this state cannot see.
    let ours: std::collections::BTreeSet<&str> = s
        .agents
        .iter()
        .filter(|(_, a)| a.host == host)
        .filter_map(|(id, _)| id.rsplit('/').nth(1))
        .chain(
            s.spawns
                .values()
                .filter(|sp| sp.request.host == host)
                .map(|sp| sp.request.session.as_str()),
        )
        .collect();
    let mut out = Vec::new();
    for se in subdirs(base) {
        if !ours.contains(se.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        for ae in subdirs(&se.path()) {
            let id = format!(
                "agent:{host}/{}/{}",
                se.file_name().to_string_lossy(),
                ae.file_name().to_string_lossy()
            );
            let b = crate::tmpdir::size(&ae.path());
            if b > 0 {
                let up = if s.agents.contains_key(&id) {
                    String::new()
                } else if let Some(until) = s.agents.lost_until(&id, chrono::Utc::now()) {
                    // Nobody is asked to delete it (#2215).
                    format!("; kept until {} for its return", until.format("%F %R UTC"))
                } else {
                    "; no agent up".into()
                };
                let size = mb_at(&ae.path(), b / 1024);
                let detail = format!("{size} in {}{up}", ae.path().display());
                out.push(finding("tmp", &id, detail));
            }
        }
    }
    out
}

/// `temp` (#1179): each folder in the machine's temp roots over `min` bytes (Claude scratchpads,
/// stray worktrees), with its size, owner by positive proof or unknown, and whether the owner is
/// up. Report only.
pub fn temp_findings(s: &State, host: &str, min: u64, procs: &crate::scan::Procs) -> Vec<Finding> {
    let tmp = crate::platform::FACTS.tmp;
    let roots: Vec<_> = tmp.iter().map(std::path::PathBuf::from).collect();
    let own = crate::tmpdir::cache_base();
    let cands =
        crate::tempscan::candidates(&roots, &crate::transcripts::scratch_root(), own.as_deref());
    crate::tempscan::report(s, host, &cands, min, procs)
        .iter()
        .map(|t| {
            finding(
                "temp",
                t.path.display().to_string(),
                crate::tempscan::describe(t),
            )
        })
        .collect()
}

/// A scratchpad smaller than this is not listed.
pub const SCRATCHPAD_MIN: u64 = 100 * 1024 * 1024;

/// `scratchpad` (#1179): each Claude scratchpad (`<root>/s/<id>/scratchpad`, `root` being
/// `transcripts::scratch_root`) of at least `min` bytes, with its size and its owner: the
/// processes holding it open (`probe`), else by the live sessions of `configs`
/// (`transcripts::live_owners`, the sweep's own proof). Only a listing: the disk sweep decides
/// what goes (`sweep::sweep_scratchpads`).
pub async fn scratchpad_findings(
    root: &std::path::Path,
    min: u64,
    probe: crate::sweep::Prober,
    configs: Result<Vec<std::path::PathBuf>, String>,
) -> Vec<Finding> {
    let mut pads: Vec<_> = std::fs::read_dir(root.join("s"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("scratchpad"))
        .filter(|p| p.is_dir())
        .collect();
    pads.sort();
    let id = |pad: &std::path::Path| {
        pad.parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let big: Vec<_> = pads
        .into_iter()
        .filter_map(|pad| {
            let (b, exact) = crate::tmpdir::size_known(&pad);
            (b >= min).then_some((pad, b, exact))
        })
        .collect();
    if big.is_empty() {
        return Vec::new();
    }
    // Asked once for all of them: it reads every live session's transcript.
    let ids: Vec<String> = big.iter().map(|p| id(&p.0)).collect();
    let owned = configs.and_then(|c| crate::transcripts::live_owners(&c, &ids));
    let mut out = Vec::new();
    for (pad, b, exact) in big {
        let owner = match probe(&pad).await {
            Ok(p) if p.holders.is_empty() => match &owned {
                Ok(l) if l.contains(&id(&pad)) => {
                    "owner up, its Claude session is live".to_string()
                }
                Ok(_) => "owner gone".to_string(),
                Err(e) => format!("owner unproven: {e}"),
            },
            Ok(p) => format!(
                "owner up, held by pid {}",
                p.holders
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Err(e) => format!("owner unproven: {e}"),
        };
        // #2567: by name alone.
        let secrets = crate::sweep::proof::secret_names(&pad);
        let secrets = match secrets.is_empty() {
            true => String::new(),
            false => format!("holds env or secret files: {}; ", secrets.join(", ")),
        };
        out.push(finding(
            "scratchpad",
            pad.display().to_string(),
            format!(
                "{secrets}{}{}; {owner}",
                if exact { "" } else { "at least " },
                mb_at(&pad, b / 1024)
            ),
        ));
    }
    out
}

/// How long `doctor` runs before it skips the checks that walk disks and ask other programs.
pub const BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// `doctor`'s time budget, and what it left out. A check that has started is not cut short.
pub struct Budget {
    until: std::time::Instant,
    skipped: Vec<&'static str>,
}

impl Budget {
    pub fn new(limit: std::time::Duration) -> Self {
        Self {
            until: std::time::Instant::now() + limit,
            skipped: Vec::new(),
        }
    }

    /// Whether there is time for `check`; when not, it is named in `finding`.
    pub fn allows(&mut self, check: &'static str) -> bool {
        let left = std::time::Instant::now() < self.until;
        if !left {
            self.skipped.push(check);
        }
        left
    }

    /// The end of a part of the time left, at most `most`, for a check that asks other machines.
    pub fn share(&self, most: std::time::Duration) -> std::time::Instant {
        self.until.min(std::time::Instant::now() + most)
    }

    /// `check` did not see all of it in its time.
    pub fn left_out(&mut self, check: &'static str) {
        self.skipped.push(check);
    }

    /// `skipped`: what was not looked at, so a short list never reads as a clean one.
    pub fn finding(&self) -> Option<Finding> {
        (!self.skipped.is_empty()).then(|| {
            finding(
                "skipped",
                "doctor",
                format!(
                    "out of time, not checked: {}; run `agent-fleet doctor` again when the \
                     machine is less busy",
                    self.skipped.join(", ")
                ),
            )
        })
    }
}

/// `checkout-held`: a connected checkout the sweep could not pull for more than a day (#3062);
/// `held` is `held_checkout::long_held`'s answer.
pub fn held_checkout_findings(held: Vec<(String, String)>) -> Vec<Finding> {
    held.into_iter()
        .map(|(repo, said)| finding("checkout-held", repo, said))
        .collect()
}

/// `fleet-toml`: a connected checkout whose `.agent-fleet/fleet.toml` has no local edit but
/// differs from the default branch's (`origin/HEAD`, as of the last fetch): the host reads the
/// working tree, so the change on the default branch does nothing until the checkout is pulled (#258).
pub fn stale_fleet_toml_findings(
    checkouts: &std::collections::BTreeMap<String, std::path::PathBuf>,
) -> Vec<Finding> {
    const F: &str = ".agent-fleet/fleet.toml";
    checkouts
        .iter()
        .filter_map(|(repo, dir)| {
            let git = |a: &[&str]| crate::worktree::git(dir, a);
            let base = git(&["rev-parse", "--abbrev-ref", "origin/HEAD"])?;
            let theirs = git(&["show", &format!("{base}:{F}")])?;
            let ours = std::fs::read_to_string(dir.join(F)).ok()?;
            // A local edit is the operator's own; only a plain lag is stale.
            let edited = git(&["status", "--porcelain", "--", F]).is_none_or(|s| !s.is_empty());
            (theirs.trim() != ours.trim() && !edited).then(|| {
                finding(
                    "fleet-toml",
                    repo,
                    format!(
                        "{F} in {} differs from {base}; the host reads the checkout: pull it",
                        dir.display()
                    ),
                )
            })
        })
        .collect()
}

/// #1989: `agent-fleet merge` here cannot rebuild a repository's built files without the Bun its
/// rebuild script pins. Only a script with a `# needs-bun: <file>` line says so. The script and
/// that file are read at the default branch, as a merge reads them, and the script is never run.
/// Bun is looked for as the script does: on `path`, then in `installed`, its installer's place.
pub fn bun_findings(
    checkouts: &std::collections::BTreeMap<String, std::path::PathBuf>,
    path: &std::ffi::OsStr,
    installed: Option<&std::path::Path>,
) -> Vec<Finding> {
    let version = |dir: &std::path::Path| {
        let out = std::process::Command::new(dir.join("bun"))
            .arg("--version")
            .output()
            .ok()?;
        let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !line.is_empty()).then_some(line)
    };
    let mut on_path = None;
    checkouts
        .iter()
        .filter_map(|(repo, dir)| {
            let git = |a: &[&str]| crate::worktree::git(dir, a);
            let base = git(&["rev-parse", "--abbrev-ref", "origin/HEAD"])?;
            let base = base.trim();
            let script = git(&["show", &format!("{base}:.agent-fleet/rebuild.sh")])?;
            let file = script
                .lines()
                .find_map(|l| l.strip_prefix("# needs-bun:"))?;
            let package = git(&["show", &format!("{base}:{}", file.trim())])?;
            let package: serde_json::Value = serde_json::from_str(&package).ok()?;
            let want = package["packageManager"].as_str()?.strip_prefix("bun@")?;
            // It goes into a command line a person runs: a version and nothing else.
            if !want
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
            {
                return None;
            }
            let on_path = on_path
                .get_or_insert_with(|| {
                    std::env::split_paths(path)
                        .find(|d| d.join("bun").is_file())
                        .and_then(|d| version(&d))
                })
                .as_deref();
            let there = installed.and_then(version);
            if on_path == Some(want) || there.as_deref() == Some(want) {
                return None;
            }
            let place = installed.map_or_else(
                || "its installer's place".to_string(),
                |d| d.display().to_string(),
            );
            Some(finding(
                "missing",
                repo,
                format!(
                    "agent-fleet merge on this machine cannot rebuild the built files of {repo}: \
                     needs Bun {want}, found {} on PATH and {} in {place}. Install it: \
                     curl -fsSL https://bun.sh/install | bash -s bun-v{want} (checked with this \
                     shell's PATH; a host service that merges has a PATH of its own)",
                    on_path.unwrap_or("none"),
                    there.as_deref().unwrap_or("none"),
                ),
            ))
        })
        .collect()
}

/// A hold is loud from the first day (#2003): the machine takes nothing newer until it is let go.
/// `runs` is the commit the host reports: a hold it has not reached is not said as reached.
fn held_finding(
    host: &str,
    hold: &crate::event::HeldRelease,
    runs: Option<&str>,
    now: DateTime<Utc>,
) -> Finding {
    let release = &hold.release;
    let commit = crate::update::short(Some(&hold.commit));
    let since = ago(now, hold.since);
    let detail = if runs == Some(hold.commit.as_str()) {
        format!("held at release {release} ({commit}) since {since} ago: it takes no other")
    } else {
        let runs = crate::update::short(runs);
        format!(
            "is to be held at release {release} ({commit}) since {since} ago, but runs {runs}: not taken yet; the reason is in the host's log"
        )
    };
    finding(
        "update",
        format!("host:{host}"),
        format!("{detail}; take `hold` out of [update] in its fleet.toml to let go"),
    )
}

/// This machine's own hold, read from its fleet.toml: its host does not report it yet. An
/// unreadable table is told by the host's failed update.
pub fn hold_findings(
    s: &State,
    host: &str,
    dir: &std::path::Path,
    now: DateTime<Utc>,
) -> Option<Finding> {
    let known = s.hosts.get(host);
    if known.is_some_and(|h| h.held.is_some()) {
        return None;
    }
    let hold = crate::fleet_config::update_config(dir).ok()?.hold?;
    let runs = known.and_then(|h| h.commit.as_deref());
    Some(held_finding(host, &hold, runs, now))
}

/// The docs schedule the tick every 5 minutes. Six of those leave room for slow ticks (each
/// `gh` and probe call may take 15 s), ones skipped behind the lock and a short sleep of the
/// machine, and still report within the half hour a change already waits before it wakes.
pub const TICK_STALE: Duration = Duration::minutes(30);

/// `tick`: on the root coordinator's host, no `coordinator tick` completed lately, so nothing
/// schedules it or its scheduler entry fails. `dir` is the machine's config dir. Report only.
pub fn tick_findings(
    s: &State,
    host: &str,
    dir: &std::path::Path,
    instance: &str,
    now: DateTime<Utc>,
) -> Option<Finding> {
    let root = s.coordinator()?;
    if s.agents.get(root)?.host != host {
        return None;
    }
    let id = format!("{host}:coordinator-tick");
    let by_host = match crate::fleet_config::host_tick(dir) {
        Ok(by_host) => by_host,
        // Said also while a cron job still ticks: the host does not.
        Err(e) => return Some(finding("tick", id, format!("the host runs no tick: {e:#}"))),
    };
    let path = crate::tick::completed_path(dir);
    // The host ticks less often over many repositories: two missed ticks are not yet stale.
    let repos = crate::fleet_config::registered(dir).map_or(0, |r| r.len());
    let interval = crate::tick::scheduled::every(repos).as_secs();
    let limit = TICK_STALE.max(Duration::seconds(3 * interval as i64));
    let what = match crate::tick::read_completed(&path) {
        Ok(Some(at)) if now - at <= limit => return None,
        Ok(Some(at)) => format!(
            "`coordinator tick` last completed {} minutes ago",
            (now - at).num_minutes()
        ),
        Ok(None) => "`coordinator tick` has never completed on this machine".into(),
        Err(e) => {
            return Some(finding(
                "tick",
                format!("{host}:coordinator-tick"),
                format!(
                    "unknown whether `coordinator tick` runs: {}: {e:#}",
                    path.display()
                ),
            ));
        }
    };
    let flag = match instance {
        crate::client::DEFAULT_INSTANCE => String::new(),
        name => format!(" --instance {name}"),
    };
    let fix = if by_host {
        format!(
            "The host of this machine runs it: is `agent-fleet host{flag}` up, and what does its \
             log say?"
        )
    } else {
        let exe = crate::cmdline::this_exe().map_or_else(
            |_| "agent-fleet".into(),
            |p| crate::cmdline::sh_quote(&p.to_string_lossy()),
        );
        format!(
            "`[vars] host_tick` is off, so schedule it (docs/GUIDE.md): cron `*/5 * * * * {exe} \
             coordinator tick{flag}` with a PATH that holds `gh`; on macOS the LaunchAgent there, \
             not cron"
        )
    };
    Some(finding(
        "tick",
        id,
        format!(
            "{what}: red or conflicting PRs wake nobody, no `CHECKS` is sent and `pr.state` is \
             not refreshed. {fix}"
        ),
    ))
}

/// `undelivered`, of the coordinator's host: relayed tells it holds for a digest more than two
/// windows after they were sent (#2975). `dir`: the config dir of the machine `here`, whose
/// window counts only where the coordinator is up; no host reports its own, so elsewhere the
/// default is taken and named. One tell alone gets no digest: it rings as itself.
pub fn digest_findings(
    s: &State,
    here: &str,
    dir: Option<&std::path::Path>,
    now: DateTime<Utc>,
) -> Option<Finding> {
    let host = &s.agents.get(s.coordinator()?)?.host;
    let default = crate::fleet_config::DEFAULT_TELL_DIGEST_SEC;
    let (sec, from) = if host != here {
        let from = format!("the default: the setting of {host} is not known on this machine");
        (default, from)
    } else {
        match dir.map(crate::fleet_config::tell_digest_sec) {
            Some(Ok(sec)) => (sec, "[tells] digest_sec".into()),
            Some(Err(_)) => (
                default,
                "the default: [tells] digest_sec does not load".into(),
            ),
            None => (default, "the default".into()),
        }
    };
    let window = Duration::try_seconds(i64::try_from(sec).ok()?)?;
    // No window is that long, so the plan holds every tell that waits for a digest.
    let waits = s.tell_digest(host, now, Duration::MAX, &|_| false).held;
    let late: Vec<DateTime<Utc>> = waits
        .iter()
        .filter_map(|id| s.mail.get(id))
        .filter(|m| *m.state() == crate::tell::MailState::Sent)
        .map(|m| m.msg.since)
        .filter(|since| (now - *since) / 2 > window)
        .collect();
    let oldest = late.iter().min().filter(|_| late.len() > 1)?;
    Some(finding(
        "undelivered",
        host,
        format!(
            "{} relayed tells to the coordinator wait for a digest that {host} owes, the oldest \
             since {} ({}): over two windows of {sec} s ({from}). The log of that host says why \
             each waits",
            late.len(),
            at(now, *oldest),
            ago(now, *oldest),
        ),
    ))
}

/// `bundles`: the files a retire wrote for commits only a tree's reflog held (#1891), in `dir`.
/// Nothing removes them: their number and size are said, so that growth is seen.
pub fn bundle_findings(host: &str, dir: &std::path::Path) -> Option<Finding> {
    let sizes: Vec<u64> = (std::fs::read_dir(dir).ok()?.flatten())
        .filter(|e| e.path().extension().is_some_and(|x| x == "bundle"))
        .filter_map(|e| e.metadata().ok().map(|m| m.len()))
        .collect();
    if sizes.is_empty() {
        return None;
    }
    Some(finding(
        "bundles",
        format!("{host}:bundles"),
        format!(
            "{} file(s), {} KB, in {}: commits of retired trees that only their reflog held. \
             Nothing removes them; `git fetch <file> 'refs/kept/*:refs/restored/*'` in the \
             repository brings one back",
            sizes.len(),
            sizes.iter().sum::<u64>().div_ceil(1024),
            dir.display()
        ),
    ))
}

/// `coordinator`: the root coordinator's session is not as a coordinator start leaves it (#1965),
/// as after a `--resume` typed by hand. `stands` is its folder and the configured one, where they
/// differ; `bare`: it runs without the fleet's settings. Report only: nothing is restarted.
pub fn coordinator_start_finding(
    host: &str,
    instance: &str,
    stands: Option<(&std::path::Path, &std::path::Path)>,
    bare: bool,
) -> Option<Finding> {
    let folder = stands.map(|(at, cwd)| {
        format!(
            "stands in {} and not in [coordinator] cwd {}",
            at.display(),
            cwd.display()
        )
    });
    let settings = bare.then(|| "runs without the fleet's settings (the lean start)".to_string());
    let lost: Vec<String> = [folder, settings].into_iter().flatten().collect();
    if lost.is_empty() {
        return None;
    }
    let flag = match instance {
        crate::client::DEFAULT_INSTANCE => String::new(),
        name => format!(" --instance {name}"),
    };
    Some(finding(
        "coordinator",
        format!("{host}:coordinator-start"),
        format!(
            "the coordinator {}: resumed by hand, or by its program's own restart? Put it right \
             in its session: write the handover, then `agent-fleet coordinator rotate{flag}`",
            lost.join(" and ")
        ),
    ))
}

/// `lead`: each standing lead the machine's fleet.toml declares (`[leads]`, #1265) that is not up,
/// and that the hub has no slot for yet; once its host declared it, `standing::findings` tells.
pub fn lead_findings(
    s: &State,
    leads: &std::collections::BTreeMap<String, crate::fleet_config::LeadDecl>,
) -> Vec<Finding> {
    leads
        .iter()
        .filter(|(repo, _)| !s.standing_leads.contains_key(&repo.to_ascii_lowercase()))
        .filter(|(repo, d)| !s.declared_lead_up(repo, &d.host, &d.name))
        .map(|(repo, d)| {
            finding(
                "lead",
                &d.name,
                format!(
                    "the standing lead of {repo} (fleet.toml [leads], host {}) is not up: start it, profile {}, brief {}",
                    d.host, d.profile, d.brief
                ),
            )
        })
        .collect()
}

/// `free-lead`: work a free lead could be given (#2576). `old-tasks`: tasks nobody holds that
/// are too old to be offered.
pub fn free_lead_findings(found: &crate::lead_advice::Offers) -> Vec<Finding> {
    let mut out: Vec<Finding> = found
        .offers
        .iter()
        .map(|o| {
            let mut text = o.text();
            if found.no_room {
                text += " (no host has room now: the coordinator is not asked)";
            }
            finding("free-lead", &o.lead, text)
        })
        .collect();
    if found.old > 0 {
        out.push(finding(
            "old-tasks",
            "tasks",
            format!(
                "{} task(s) with no owner that nobody moved for {} days: give or close each \
                 (`agent-fleet task ls`; `task add <task> --to <agent>`, `task rm <task>`)",
                found.old,
                crate::lead_advice::OLD.num_days()
            ),
        ));
    }
    out
}

/// `watch`: the machine's `[idle]` in `dir` does not load, so this host retires no agent for
/// an ended task (#1422).
pub fn idle_findings(dir: &std::path::Path) -> Option<Finding> {
    let e = crate::fleet_config::idle_repos(dir).err()?;
    Some(finding(
        "watch",
        dir.join("fleet.toml").display().to_string(),
        format!("{e:#}; no agent is retired for an ended task until this is fixed"),
    ))
}

/// #1968: the agents whose program runs an older version than the one installed. `looked` is
/// what this machine shows now (`behind::look`); an agent not in it is as its host sampled it.
pub fn behind_findings(s: &State, looked: &BTreeMap<String, Option<Behind>>) -> Vec<Finding> {
    s.agents
        .iter()
        .filter_map(|(id, a)| {
            let b = match looked.get(id) {
                Some(b) => b.as_ref(),
                None => a.usage.as_ref()?.behind.as_ref(),
            }?;
            let kind = a.kind.as_deref().unwrap_or("its program");
            Some(finding(
                "behind",
                id.clone(),
                format!(
                    "runs {kind} {}, {} is installed: `agent-fleet restart {id}`",
                    b.running, b.installed
                ),
            ))
        })
        .collect()
}

/// #2012: the repositories whose checks got slower.
pub fn ci_findings(s: &State, now: DateTime<Utc>) -> Vec<Finding> {
    s.ci.iter()
        .filter_map(|(repo, h)| {
            let c = h.slower(now)?;
            let job = c.why.map_or(String::new(), |why| format!("; {why}"));
            Some(finding(
                "slow-ci",
                repo.clone(),
                format!(
                    "checks take {} s, {} s before{job}; from head {}, seen {}",
                    c.now,
                    c.before,
                    c.slow.head.get(..8).unwrap_or(&c.slow.head),
                    c.slow.since.format("%d %b %H:%M UTC"),
                ),
            ))
        })
        .collect()
}

/// A Rust worktree's `target/` this big is worth a `cargo clean` (#303).
pub const TARGET_MAX: u64 = 5 << 30;

/// Whether `id` is one the fleet asks to rotate: the coordinator or a domain-lead.
fn rotates(s: &State, id: &str) -> bool {
    s.coordinator() == Some(id)
        || s.roles
            .get(id)
            .is_some_and(|r| r.level == crate::event::Level::DomainLead)
}

/// #458: an up coordinator or lead whose known context size reached its `limit` in tokens.
pub fn context_findings(s: &State, limit: &dyn Fn(&str) -> u64) -> Vec<Finding> {
    s.context
        .iter()
        .filter(|(id, c)| s.agents.contains_key(id) && rotates(s, id) && c.tokens >= limit(id))
        .map(|(id, c)| {
            finding(
                "context",
                id.clone(),
                format!(
                    "{} tokens of context (session {}), past rotate_at_tokens {}: hand it over (`agent-fleet handoff`) or let it rotate",
                    c.tokens,
                    c.session.as_deref().unwrap_or("unknown"),
                    limit(id)
                ),
            )
        })
        .collect()
}

/// #2506: an up coordinator or lead whose `limit` lies above the highest size it held when a
/// session of it was compacted: the limit is never met. Nothing is said while no compaction was
/// seen.
pub fn unmet_limit_findings(s: &State, limit: &dyn Fn(&str) -> u64) -> Vec<Finding> {
    s.compacted_peak
        .iter()
        .filter(|(id, peak)| s.agents.contains_key(id) && rotates(s, id) && limit(id) > **peak)
        .map(|(id, peak)| {
            finding(
                "context-limit",
                id.clone(),
                format!(
                    "rotate_at_tokens {} lies above the highest size it reached before a compaction ({peak}), so it is never met: set `[coordinator] rotate_at_tokens` below that",
                    limit(id)
                ),
            )
        })
        .collect()
}

// A record read while the program writes it is half there: only what both looks could not read.
fn twice(mut look: impl FnMut() -> Vec<String>, wait: std::time::Duration) -> Vec<String> {
    let first = look();
    if first.is_empty() {
        return first;
    }
    std::thread::sleep(wait);
    // What comes before the reason names the file.
    let file = |why: &String| why.split(": ").next().map(str::to_string);
    let mut second = look();
    second.retain(|w| first.iter().any(|f| file(f) == file(w)));
    second
}

/// `session-records`: records of a program's sessions that cannot be read, so no handoff or
/// rotation can prove an old session ended. `var` is this process's environment: an agent
/// started with another config folder is not looked at.
pub fn session_record_findings(var: &dyn Fn(&str) -> Option<String>) -> Vec<Finding> {
    let detaching = crate::program::all()
        .iter()
        .filter_map(|p| p.detaching.as_ref());
    detaching
        .filter_map(|d| {
            let folder = (d.folder)(var)?;
            let moment = std::time::Duration::from_millis(500);
            let why = twice(|| (d.unreadable)(&folder), moment);
            let first = why.first()?;
            Some(finding(
                "session-records",
                folder.display().to_string(),
                format!(
                    "{} of its session records cannot be read, first: {first}. Until they can, a handoff or rotation may not prove that the old session ended",
                    why.len()
                ),
            ))
        })
        .collect()
}

/// `target`: each worktree on `host` whose `target/` holds more than `max` bytes (apparent
/// size: a hard-linked object counts once per link), with `cargo clean -p <crate>` as the
/// hint: it drops the crate's own build products, the part that grows, and keeps its deps.
pub fn target_findings(s: &State, host: &str, max: u64) -> Vec<Finding> {
    let mut trees: Vec<&str> = s
        .worktrees
        .values()
        .filter(|w| w.state.host == host)
        .map(|w| w.state.path.as_str())
        .collect();
    trees.sort();
    trees.dedup();
    trees
        .into_iter()
        .filter_map(|t| {
            let wt = std::path::Path::new(t);
            let b = crate::tmpdir::size(&wt.join("target"));
            (b > max).then(|| {
                let krate = std::fs::read_to_string(wt.join("Cargo.toml"))
                    .ok()
                    .and_then(|c| c.parse::<toml::Table>().ok())
                    .and_then(|c| c.get("package")?.get("name")?.as_str().map(str::to_string));
                let clean = match krate {
                    Some(k) => format!("cargo clean -p {k}"),
                    None => "cargo clean".into(),
                };
                finding(
                    "target",
                    format!("{host}:{t}"),
                    format!(
                        "{:.1} GB in {t}/target; run `{clean}` there",
                        b as f64 / (1u64 << 30) as f64
                    ),
                )
            })
        })
        .collect()
}

/// The debug port of the shared browser agents drive through chrome-devtools-mcp.
pub const BROWSER_PORT: u16 = 9222;
/// Tabs named one by one; the rest are counted.
const BROWSER_MAX: usize = 20;

/// The page tabs of the browser on `port`, as `(target id, url)`. `None` when nothing answers:
/// a machine without that browser has nothing to report.
pub fn browser_tabs(port: u16) -> Option<Vec<(String, String)>> {
    use std::io::{Read, Write};
    let t = std::time::Duration::from_secs(2);
    let mut c = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), t).ok()?;
    c.set_read_timeout(Some(t)).ok()?;
    c.write_all(b"GET /json/list HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .ok()?;
    let mut raw = String::new();
    c.read_to_string(&mut raw).ok()?;
    let v: serde_json::Value = serde_json::from_str(raw.split_once("\r\n\r\n")?.1).ok()?;
    Some(
        v.as_array()?
            .iter()
            .filter(|t| t["type"] == "page")
            .filter_map(|t| {
                Some((
                    t["id"].as_str()?.to_string(),
                    t["url"].as_str()?.to_string(),
                ))
            })
            .collect(),
    )
}

/// `browser`: page tabs in the shared browser while no chrome-devtools-mcp process is up on
/// this machine and the process table shows the automation browser on `port` (argv has
/// `--remote-debugging-port=<port>` and `--user-data-dir=`). Every opener of a tab is gone, so the tab outlived it. CDP gives a tab no
/// owner and no age, so while one MCP process is up no tab is called an orphan, and nothing is
/// closed: the finding carries the command that closes it.
pub fn browser_findings(
    tabs: &[(String, String)],
    procs: &crate::scan::Procs,
    host: &str,
    port: u16,
) -> Vec<Finding> {
    let argv = |p: &&crate::scan::Proc| !p.zombie;
    let flag = format!("--remote-debugging-port={port}");
    // Only the automation browser itself: a person's own browser has no such pair of flags.
    let ours = procs.0.values().filter(argv).any(|p| {
        p.args
            .as_deref()
            .is_some_and(|a| a.split(' ').any(|w| w == flag) && a.contains("--user-data-dir="))
    });
    let mcp_up = procs.0.values().filter(argv).any(|p| {
        p.args
            .as_deref()
            .is_some_and(|a| a.contains("chrome-devtools-mcp"))
    });
    if !ours || mcp_up {
        return Vec::new();
    }
    let mut out: Vec<Finding> = tabs
        .iter()
        .take(BROWSER_MAX)
        .map(|(id, url)| {
            let url = bare_url(url);
            finding(
                "browser",
                format!("{host}:browser:{id}"),
                format!(
                    "tab {url} outlived its agent (no chrome-devtools-mcp is up); close it: curl http://127.0.0.1:{port}/json/close/{id}"
                ),
            )
        })
        .collect();
    if tabs.len() > BROWSER_MAX {
        out.push(finding(
            "browser",
            format!("{host}:browser"),
            format!("{} more tabs not listed", tabs.len() - BROWSER_MAX),
        ));
    }
    out
}

/// No query or fragment: they carry tokens and session ids.
fn bare_url(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or_default()
}

/// A renderer of the browser on `port` older than this is judged by its CPU over that life.
const BROWSER_HOT_MIN: chrono::Duration = chrono::Duration::minutes(30);

/// `browser`: a renderer of the automation browser (argv `--remote-debugging-port=<port>` and
/// `--user-data-dir=` on an ancestor) that has lived over 30 minutes and used at least
/// `hog::CPU_PCT` of a core on average over its life. CDP does not say which tab a renderer
/// serves, so the finding names every open tab (no query or fragment) as its candidates.
/// Read-only: the owner closes the tab.
pub fn browser_hot_findings(
    tabs: &[(String, String)],
    procs: &crate::scan::Procs,
    host: &str,
    port: u16,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<Finding> {
    let flag = format!("--remote-debugging-port={port}");
    let ours = |pid: u32| {
        procs
            .0
            .get(&pid)
            .and_then(|p| p.args.as_deref())
            .is_some_and(|a| a.split(' ').any(|w| w == flag) && a.contains("--user-data-dir="))
    };
    let under_ours = |mut pid: u32| {
        // Bounded walk: a ppid cycle cannot loop.
        for _ in 0..16 {
            let Some(p) = procs.0.get(&pid) else {
                return false;
            };
            if ours(p.ppid) {
                return true;
            }
            pid = p.ppid;
        }
        false
    };
    let mut hot: Vec<_> = procs
        .0
        .iter()
        .filter(|(_, p)| {
            !p.zombie
                && p.args
                    .as_deref()
                    .is_some_and(|a| a.contains("--type=renderer"))
        })
        .filter_map(|(&pid, p)| {
            let age = (now - p.started?).num_milliseconds().max(1) as u64;
            let pct = p.cpu_ms * 100 / age;
            (age >= BROWSER_HOT_MIN.num_milliseconds() as u64
                && pct >= u64::from(crate::hog::CPU_PCT)
                && under_ours(pid))
            .then_some((pid, pct, age / 60_000))
        })
        .collect();
    hot.sort_unstable();
    let urls: Vec<&str> = tabs
        .iter()
        .take(BROWSER_MAX)
        .map(|(_, u)| bare_url(u))
        .collect();
    hot.into_iter()
        .map(|(pid, pct, mins)| {
            finding(
                "browser",
                format!("{host}:browser-hot:{pid}"),
                format!(
                    "renderer {pid} averaged {pct}% of a core over {mins} min; it serves one of these tabs: {}",
                    urls.join(", ")
                ),
            )
        })
        .collect()
}

/// `cache`: each cache directory directly under this machine's cache root whose name a
/// successful spawn record proves is an agent's (`<name>`, `<name>-…` or `<name>.…`), whose
/// agent is down, with its size. Live agents' caches are their own business; ambiguous short
/// names are attributed to nobody (`cache::owned_in`).
pub fn cache_finding(e: &crate::cache::Entry, suffix: &str) -> Finding {
    finding(
        "cache",
        &e.agent,
        format!(
            "{}{} in {}; agent down{suffix}",
            if e.exact { "" } else { "at least " },
            mb(e.bytes / 1024),
            e.path.display()
        ),
    )
}

pub fn cache_findings(s: &State, host: &str, root: &std::path::Path) -> Vec<Finding> {
    let unreadable =
        crate::cache::unreadable(root).map(|why| finding("cache", root.display().to_string(), why));
    unreadable
        .into_iter()
        .chain(
            crate::cache::entries_in(s, host, root)
                .iter()
                .filter(|e| !crate::cache::in_use(s, &e.agent))
                .map(|e| cache_finding(e, "")),
        )
        .collect()
}

/// What is missing for this machine's panes to be read on the board (#2500).
pub fn panes_findings(host: &str, missing: Vec<String>) -> Vec<Finding> {
    let subject = format!("{host}:panes");
    (missing.into_iter())
        .map(|m| finding("panes", subject.clone(), m))
        .collect()
}

/// `forgotten`: a linked worktree on `host` (of any clone the host reports, under /tmp too) that
/// is no agent's assigned tree, whose directory name `cache::tree_owner` gives to one agent the
/// log knows on ANY host (`<name>-check`, `<name>-gates`, `<repo>-check-<name>`, the compact
/// `dv1050-check-<sha>`: an agent runs gates on another host over ssh), and whose agent is down:
/// what a retire left behind, with its size. A retire's sweep takes these; this is the backstop.
pub fn extra_findings(s: &State, host: &str) -> Vec<Finding> {
    let workers = workers(s);
    s.worktrees
        .iter()
        .filter(|(k, w)| {
            w.state.host == host && w.state.path != w.state.repo && !workers.contains_key(*k)
        })
        // A spawn's own tree (recorded, or marked in its git dir) is the `forgotten` rule's,
        // with its waits.
        .filter(|(_, w)| {
            !s.spawns
                .values()
                .any(|sp| sp.result().and_then(|r| r.worktree.as_deref()) == Some(&w.state.path))
                && crate::scan::marked_agent(&w.state.path).is_none()
        })
        .filter_map(|(k, w)| {
            let path = std::path::Path::new(&w.state.path);
            let agent = crate::cache::tree_owner(s, path.file_name()?.to_str()?)?;
            if crate::cache::in_use(s, &agent) {
                return None;
            }
            Some(finding(
                "forgotten",
                k,
                format!(
                    "{}, {agent}'s own worktree; agent down: `git worktree remove` it",
                    mb(crate::tmpdir::size(path) / 1024)
                ),
            ))
        })
        .collect()
}

/// The linked worktrees on `host` that no agent is in, no spawn record names and no mark gives
/// an owner (#1830), by their key in the state.
pub(crate) fn ownerless<'a>(s: &'a State, host: &str) -> Vec<(&'a String, &'a Worktree)> {
    let workers = workers(s);
    s.worktrees
        .iter()
        .filter(|(k, w)| {
            let path = &w.state.path;
            w.state.host == host
                && *path != w.state.repo
                && !workers.contains_key(*k)
                && !s
                    .spawns
                    .values()
                    .any(|sp| sp.trees().any(|tree| tree == path))
                && crate::scan::marked_agent(path).is_none()
                // Gone from disk: nothing to own or free.
                && std::path::Path::new(path).join(".git").exists()
        })
        .collect()
}

/// What holds the tree at `path` on `host`: unsaved work and running processes.
pub(crate) fn holds(s: &State, host: &str, path: &str) -> String {
    let key = crate::state::worktree_key(host, path);
    let mut held = Vec::new();
    if let Some(w) = s.worktrees.get(&key) {
        if w.state.unpushed > 0 {
            held.push(format!("{} unpushed commits", w.state.unpushed));
        }
        if w.state.dirty > 0 {
            held.push(format!("{} uncommitted files", w.state.dirty));
        }
    }
    if let Some(p) = s.worktree_procs.get(&key).filter(|p| p.procs.procs > 0) {
        held.push(format!("running {}", p.procs.names.join(", ")));
    }
    match held.is_empty() {
        true => "nothing unsaved, no process".to_string(),
        false => held.join(", "),
    }
}

/// `ownerless`: each of `ownerless`, with its size and what holds it. A name that fits one agent
/// is only the likely maker, not a proof (#1210).
/// `others` are the other fleets here, asked for the agents their locks name.
pub fn ownerless_findings(s: &State, host: &str, others: &crate::worktree::Others) -> Vec<Finding> {
    let up = |agent: &str| crate::worktree::up_in_any_fleet(s, others, agent);
    ownerless(s, host)
        .into_iter()
        .map(|(k, w)| {
            let path = std::path::Path::new(&w.state.path);
            let (bytes, exact) = crate::tmpdir::size_known(path);
            let at_least = if exact { "" } else { "at least " };
            let held = holds(s, host, &w.state.path);
            let maker = path
                .file_name()
                .and_then(|n| crate::cache::tree_owner(s, n.to_str()?))
                .map_or_else(String::new, |a| format!("; likely maker by its name: {a}"));
            let lock = crate::lockowner::owner_of(path, up)
                .map_or_else(String::new, |o| format!("; {}", o.said()));
            let put_back = crate::sweep::deletions::PutBack::said(&w.state.path)
                .map_or_else(String::new, |said| format!("; {said}"));
            finding(
                "ownerless",
                k,
                format!(
                    "no owner, {at_least}{}; holds: {held}{maker}{lock}{put_back}",
                    mb(bytes / 1024)
                ),
            )
        })
        .collect()
}

/// `doctor --apply`'s cache step: remove each down agent's attributed cache directory only
/// after the process probe proves nothing has it open; report what happened in the finding.
pub async fn cache_apply(s: &State, host: &str, root: &std::path::Path) -> Vec<Finding> {
    let mut out: Vec<Finding> = crate::cache::unreadable(root)
        .map(|why| finding("cache", root.display().to_string(), why))
        .into_iter()
        .collect();
    for e in crate::cache::entries_in(s, host, root) {
        if crate::cache::in_use(s, &e.agent) {
            continue;
        }
        let suffix = match crate::cache::remove_unused(&e.path).await {
            Ok(Some(f)) => {
                let mut notes = Vec::new();
                if !f.exact {
                    notes.push("size understated, part unreadable".to_string());
                }
                if !f.unseen.is_empty() {
                    let pids: Vec<String> = f.unseen.iter().map(u32::to_string).collect();
                    notes.push(format!("pids {} unreadable, not checked", pids.join(" ")));
                }
                match notes.is_empty() {
                    true => "; removed".to_string(),
                    false => format!("; removed ({})", notes.join("; ")),
                }
            }
            Ok(None) => "; left in use".to_string(),
            Err(err) => format!("; not removed: {err}"),
        };
        out.push(cache_finding(&e, &suffix));
    }
    out
}

fn files(v: &[&String]) -> String {
    let shown: Vec<&str> = v.iter().take(3).map(|f| f.as_str()).collect();
    match v.len() {
        n if n > 3 => format!("{} (+{})", shown.join(", "), n - 3),
        _ => shown.join(", "),
    }
}

/// `agent` worked, or a later spawn of it succeeded, after its spawn requested at `since`.
fn spawned_since(s: &State, agent: &str, since: DateTime<Utc>) -> bool {
    s.agents
        .get(agent)
        .and_then(|a| a.worked)
        .is_some_and(|w| w > since)
        || s.spawns.values().any(|o| {
            o.request.agent == agent && o.since > since && o.result().is_some_and(|r| r.ok)
        })
}

/// One thing that holds an agent on purpose.
pub enum AgentHold<'a> {
    /// An open blocker on a task it owns.
    Blocker {
        id: &'a str,
        task: &'a str,
        b: &'a crate::state::Blocker,
    },
    /// A task it owns waits for another that is not finished.
    Dep { task: &'a str, dep: &'a str },
    /// Its own `agent-fleet wait`.
    Wait(&'a crate::state::Blocker),
    /// Somebody above it keeps it at rest on purpose (`State::kept`, #2576).
    Kept {
        id: &'a str,
        b: &'a crate::state::Blocker,
    },
}

impl AgentHold<'_> {
    /// As `ps`, `doctor` and the `HELD` ring say it.
    pub fn text(&self) -> String {
        match self {
            AgentHold::Blocker { b, .. } => {
                let mut d = format!("held: {}", b.what);
                if let Some(o) = &b.owner {
                    d += &format!(" · {o}");
                }
                if let Some(w) = &b.unblocks_when {
                    d += &format!(" · unblocks {w}");
                }
                d
            }
            AgentHold::Dep { dep, .. } => format!("held: waits for {dep}"),
            AgentHold::Wait(b) => match &b.unblocks_when {
                Some(w) => format!("held: {} · until {w}", b.what),
                None => format!("held: {}", b.what),
            },
            AgentHold::Kept { b, .. } => {
                format!("held: {} · until {}", b.what, b.rests_until())
            }
        }
    }

    /// The same for a page that says "Held" and the time itself (#3299): neither is in it.
    pub fn words(&self) -> String {
        let (b, by) = match self {
            AgentHold::Dep { dep, .. } => return format!("waits for {dep}"),
            AgentHold::Blocker { b, .. } => (b, b.owner.as_deref()),
            AgentHold::Wait(b) | AgentHold::Kept { b, .. } => (b, None),
        };
        let until = b.until_words().map(|w| format!("until {w}"));
        let parts = [Some(b.what.as_str()), by, until.as_deref()];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    /// The time `words` leaves out.
    pub fn ends(&self) -> Option<DateTime<Utc>> {
        match self {
            AgentHold::Blocker { b, .. } | AgentHold::Wait(b) => b.ends(),
            AgentHold::Kept { b, .. } => Some(b.quiet_until()),
            AgentHold::Dep { .. } => None,
        }
    }

    /// When it was set; a dependency records no such moment.
    pub fn since(&self) -> Option<DateTime<Utc>> {
        match self {
            AgentHold::Blocker { b, .. } | AgentHold::Wait(b) | AgentHold::Kept { b, .. } => {
                Some(b.since)
            }
            AgentHold::Dep { .. } => None,
        }
    }
}

/// Every intentional hold on `id`: per open task of its, the open blockers and unfinished deps,
/// then its own declared wait, then the word of a lead that keeps it. That word holds no agent
/// that works: it speaks of its rest alone.
pub fn holds_of<'a>(
    s: &'a State,
    id: &'a str,
    now: DateTime<Utc>,
) -> impl Iterator<Item = AgentHold<'a>> {
    let works = (s.agents.get(id)).is_some_and(|a| a.state == AgentState::Working);
    let kept = s.kept(id, now).filter(|_| !works);
    let tasks = s
        .tasks
        .iter()
        .filter(move |(_, t)| t.owner() == Some(id) && !t.state().is_terminal());
    tasks
        .flat_map(move |(tid, t)| {
            let blockers = s.holding(tid);
            let deps = t
                .blocked_by
                .iter()
                .filter(|d| s.tasks.get(*d).is_none_or(|dt| !dt.state().is_terminal()));
            blockers
                .map(|(bid, b)| AgentHold::Blocker {
                    id: bid,
                    task: tid,
                    b,
                })
                .chain(deps.map(|dep| AgentHold::Dep { task: tid, dep }))
        })
        .chain(s.wait_of(id).map(AgentHold::Wait))
        .chain(kept.map(|(id, b)| AgentHold::Kept { id, b }))
}

/// The intentional hold on an agent: the first of [`holds_of`]. `None` when nothing holds it.
pub fn held(s: &State, id: &str, now: DateTime<Utc>) -> Option<String> {
    holds_of(s, id, now).next().map(|h| h.text())
}

/// A "~21m" or "ETA 3h" in a hold's scope, as a duration.
fn eta_of(scope: &str) -> Option<Duration> {
    let low = scope.to_lowercase();
    let pos = low
        .find('~')
        .map(|p| p + 1)
        .or_else(|| low.find("eta ").map(|p| p + 4))?;
    let rest = low[pos..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: i64 = digits.parse().ok()?;
    Some(match rest[digits.len()..].trim_start().chars().next() {
        Some('h') => Duration::hours(n),
        _ => Duration::minutes(n),
    })
}

fn eta_str(d: Duration) -> String {
    let m = d.num_minutes();
    if m >= 60 {
        format!("{}h{:02}m", m / 60, m % 60)
    } else {
        format!("{m}m")
    }
}

/// The resource the agent holds or queues for (`State::charges`), as `(detail, since, eta)`: `since`
/// starts the wait's clock, `eta` the holder's stated one ("~21m" in its scope). A legitimate
/// wait, never `hung` or `stalled`.
pub fn resource_wait(
    s: &State,
    id: &str,
    a: &Agent,
) -> Option<(String, DateTime<Utc>, Option<Duration>)> {
    let its = |h: &Hold| s.charges(id, a, h);
    for r in s.resources.values().filter(|r| r.host == a.host) {
        if let Some(h) = &r.holder
            && its(h)
        {
            let scope = h
                .scope
                .as_deref()
                .map(|sc| format!(" ({sc})"))
                .unwrap_or_default();
            return Some((format!("holds {}{scope}", r.resource), h.since, None));
        }
        if let Some(wt) = r.waiting.iter().find(|w| its(w)) {
            let holder = r.holder.as_ref();
            let eta = holder.and_then(|h| h.scope.as_deref()).and_then(eta_of);
            let behind = holder
                .map(|h| {
                    format!(
                        " behind {}",
                        h.scope
                            .clone()
                            .or_else(|| h.cwd.clone())
                            .unwrap_or_else(|| format!("pid {}", h.pid))
                    )
                })
                .unwrap_or_default();
            let eta_s = eta
                .map(|d| format!(", ~{}", eta_str(d)))
                .unwrap_or_default();
            return Some((
                format!("waiting for {}{behind}{eta_s}", r.resource),
                wt.since,
                eta,
            ));
        }
    }
    None
}

/// #1177: why an agent holds its seat without working, as `ps` shows it: `held` when a task of
/// it is held on a blocker or a dependency, else the resource it queues for. A resource it only
/// holds while it runs is not parked.
pub fn parked(s: &State, id: &str, a: &Agent, now: DateTime<Utc>) -> Option<String> {
    if held(s, id, now).is_some() {
        return Some("held".into());
    }
    let (what, _, _) = resource_wait(s, id, a)?;
    let r = what.strip_prefix("waiting for ")?;
    Some(
        r.split(" behind")
            .next()
            .unwrap_or(r)
            .split(',')
            .next()
            .unwrap_or(r)
            .to_string(),
    )
}

/// #1177: per profile and repository, the seats `ps` counts: busy (working, not parked), parked
/// (see `parked`) and idle (up and neither). Only agents with a spawn record have a profile.
pub fn seat_counts(s: &State, now: DateTime<Utc>) -> BTreeMap<(String, String), [usize; 3]> {
    let mut out: BTreeMap<(String, String), [usize; 3]> = BTreeMap::new();
    for (id, a) in &s.agents {
        let Some(sp) = s.spawn_of(id) else { continue };
        let n = out
            .entry((sp.request.profile.clone(), sp.request.repo.clone()))
            .or_default();
        if parked(s, id, a, now).is_some() {
            n[1] += 1;
        } else if a.state == AgentState::Working {
            n[0] += 1;
        } else {
            n[2] += 1;
        }
    }
    out
}

/// `stalled`: idle or blocked at least `min` since it last worked — but never parked: an
/// agent that reached `done` and has not worked since awaits its next assignment, and an
/// idle stretch there is the `stale` finding's to name, not a stall's. The host's push uses
/// this exact predicate, so the board and the notice can never disagree.
pub fn stalled(a: &Agent, now: DateTime<Utc>, min: Duration) -> Option<String> {
    let idle_for = now - a.since;
    let parked = a.finished.is_some_and(|f| a.worked.is_none_or(|w| w <= f));
    (matches!(a.state, AgentState::Idle | AgentState::Blocked)
        && idle_for >= min
        && !parked
        && a.worked.is_some())
    .then(|| format!("idle for {}m since it worked", idle_for.num_minutes()))
}

/// `deaf`: not `working`, and a tell it was rung for again sits unread `min` after its send
/// (`State::unheeded`). The stretch starts at that send, so the `working` blip each ring
/// draws (codex, #348) neither resets it nor makes a `done` agent look parked; for a pane that
/// queues input it starts no earlier than the current state: `(start, text)`.
pub fn deaf(
    s: &State,
    id: &str,
    a: &Agent,
    now: DateTime<Utc>,
    min: Duration,
) -> Option<(DateTime<Utc>, String)> {
    if a.state == AgentState::Working {
        return None;
    }
    let m = s.unheeded(id, now, min)?;
    // A pane that queues input (claude) is rung mid-turn: those rings prove nothing until it
    // has itself sat stopped `min`.
    let start = if crate::state::queues_input(a.kind.as_deref()) {
        m.since.max(a.since)
    } else {
        m.since
    };
    if now - start < min {
        return None;
    }
    Some((
        start,
        format!(
            "{} {} from {} delivered, not acknowledged for {}m",
            m.kind,
            m.reference,
            crate::agent_id::short(&m.from),
            (now - m.since).num_minutes()
        ),
    ))
}

/// `hung`: `working` and under HUNG_CPU_PCT, its worktree unchanged, for HUNG when the host's watch
/// proved a process of the agent hung (`proc.hung`), else for HUNG_UNPROVEN. A pane tree that
/// samples 0% CPU while a command waits under load proves nothing alone (s-c844, 18 Nov: 38 min,
/// `bun run check` queued under load 68), so the bare reading needs three times as long; the
/// watch's report is what makes 30 minutes enough.
pub fn hung(s: &State, id: &str, a: &Agent, now: DateTime<Utc>) -> Option<String> {
    let need = if hung_pids_of(s, id, now) {
        HUNG
    } else {
        HUNG_UNPROVEN
    };
    // a worktree waiting on a resource is a legitimate wait, not a hang
    if resource_wait(s, id, a).is_some() {
        return None;
    }
    let u = a.usage.as_ref()?;
    let wt = worktree_of(s, a);
    if a.state != AgentState::Working
        || now - a.since < need
        || !u.cpu_pct.is_some_and(|c| c < HUNG_CPU_PCT)
        || !wt.is_none_or(|(_, w)| now - w.since >= need)
    {
        return None;
    }
    let still = wt.map_or(String::new(), |(_, w)| {
        format!(", its worktree unchanged for {}", ago(now, w.since))
    });
    Some(format!(
        "working for {} at {}% CPU{still}",
        ago(now, a.since),
        u.cpu_pct.unwrap_or(0)
    ))
}

/// Who a stuck agent's notice goes to: its declared lead, else an up root-coordinator, else
/// nobody — and never the agent itself.
pub fn escalate<'a>(s: &'a State, id: &str) -> Option<&'a str> {
    // A lead that is down, gone or retired passes the notice to its replacement when a handoff
    // replaced it (#458), else up its own chain (#268); one the
    // log knows nothing of, or whose respawn is in flight or booting, is still addressed, so
    // its tells wait for it.
    let now = Utc::now();
    let dead = |l: &str| {
        matches!(
            s.life(l, now),
            crate::presence::Life::Down { .. }
                | crate::presence::Life::Gone { .. }
                | crate::presence::Life::Retired
        )
    };
    let mut seen: Vec<&str> = vec![id];
    let first = s.roles.get(id).and_then(|r| r.lead.as_deref());
    let mut next = first;
    while let Some(l) = next {
        if !dead(l) {
            return (l != id).then_some(l);
        }
        if seen.contains(&l) {
            break;
        }
        seen.push(l);
        // #458: a lead handed to a fresh session is reached at its replacement.
        next = match s.spawn_of(l).map(|sp| &sp.handoff) {
            Some(crate::handoff::Handoff::Replaced { by, .. }) => Some(by.as_str()),
            _ => s.roles.get(l).and_then(|r| r.lead.as_deref()),
        };
    }
    // Nobody up above: the recorded lead still gets it, so its tell dead-letters to the
    // coordinator later instead of never being written.
    s.coordinator().or(first).filter(|r| *r != id)
}

/// "; <who> told" when a stuck agent has somebody, "; nobody to tell" when it does not.
fn told(s: &State, id: &str) -> String {
    escalate(s, id).map_or_else(|| "; nobody to tell".to_string(), |t| format!("; {t} told"))
}

/// What proves one pid killable at scan time. `Worktree` group records are the legacy
/// cwd-backed proof and carry no process start; a `proc.orphaned` record is the explicit
/// proof state and is re-checked against the live attempt by `proof::may_kill` before a
/// signal. `dir` is absent when the proof recorded no cwd: only the legacy proof fails its
/// cwd re-check closed there rather than treating `/` as proof.
#[derive(Debug, Clone, PartialEq)]
pub struct Killable {
    pub dir: Option<String>,
    pub scan_proof: Option<crate::state::ProcProof>,
    /// The legacy worktree-group evidence's conservative process-table read time. It carries
    /// no start time, so a live process started after it cannot be proved the scan's process.
    pub evidence_at: Option<DateTime<Utc>>,
}

/// Whether the live process is the attempt a kill proof names. A `proc.orphaned` record is
/// permission only through `may_kill`. A worktree group's pid list carries no start time, so
/// its legacy proof is bounded by the scan's process-table read time instead: a pid reused
/// after that scan started later than the evidence and is not its process.
pub fn proof_attempt(proof: &Killable, live_started: Option<DateTime<Utc>>) -> bool {
    match (&proof.scan_proof, proof.evidence_at) {
        (Some(p), _) => crate::proof::may_kill(Some(p), live_started).is_ok(),
        (None, Some(at)) => crate::proof::legacy_scan_attempt(at, live_started),
        (None, None) => false,
    }
}

/// Whether the live cwd still satisfies a killable proof's cwd evidence. A legacy
/// worktree-group proof is cwd-backed and its directory is mandatory; an explicit scan
/// proof recorded without one is not cwd-backed, so its process-attempt identity alone is
/// the permission `may_kill` re-checks.
pub fn proof_cwd_matches(proof: &Killable, cwd: Option<&str>) -> bool {
    if let Some(o) = proof
        .scan_proof
        .as_ref()
        .and_then(crate::state::ProcProof::killable_orphan)
    {
        return o
            .cwd
            .as_deref()
            .is_none_or(|dir| cwd.is_some_and(|cwd| crate::scan::inside(cwd, dir)));
    }
    proof
        .dir
        .as_deref()
        .is_some_and(|dir| cwd.is_some_and(|cwd| crate::scan::inside(cwd, dir)))
}

/// Whether the legacy cwd-backed worktree-group proof may act on a pid whose `<host>:<pid>`
/// key also has an explicit proof record. No record is the legacy case; every record goes
/// through `may_kill`, except that a keep which no longer holds is not a veto. `live_started`
/// is the process-table start when the caller has one, or the record's own start when doctor
/// is only deciding which records may name the pid.
pub fn legacy_proof_permits(
    s: &State,
    host: &str,
    pid: u32,
    live_started: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    match s.proof(host, pid) {
        None => true,
        Some(p) if p.kept().is_some_and(|k| !s.keep_live(k, now)) => true,
        // An ended attempt's tombstone says nothing about a process that started after the
        // tombstone was written. A merely different start reading is not that: a stepped
        // clock moves the same process's start. No recorded start never passes.
        Some(crate::state::ProcProof {
            at,
            state: crate::proof::ProofState::Unproved { last_started },
            ..
        }) if last_started.is_some() && live_started.is_some_and(|l| l > *at) => true,
        Some(p) => crate::proof::may_kill(Some(p), live_started).is_ok(),
    }
}

/// Whether `<host>:<pid>` holds only an `Unproved` tombstone. Doctor has no live start to
/// tell it from the tombstoned attempt's successor, so it defers to `kill`'s live check.
fn tombstoned(s: &State, host: &str, pid: u32) -> bool {
    s.proof(host, pid)
        .is_some_and(|p| matches!(p.state, crate::proof::ProofState::Unproved { .. }))
}

/// Pids on `host` that doctor proves orphaned. A repo's main checkout is never included:
/// its processes may be the human's. The host's own `proc.orphaned` proofs — a reparented
/// tool whose device is gone, a lock whose recorded owner died — count the same.
pub fn killable(
    s: &State,
    now: DateTime<Utc>,
    host: &str,
) -> std::collections::BTreeMap<u32, Killable> {
    let mut out: std::collections::BTreeMap<u32, Killable> = findings(s, now)
        .iter()
        .filter(|f| {
            f.kind == "orphan"
                || (f.kind == "forgotten"
                    && s.worktrees
                        .get(&f.subject)
                        .is_some_and(|w| w.state.path != w.state.repo))
        })
        .filter_map(|f| s.worktree_procs.get(&f.subject))
        .filter(|p| p.procs.host == host)
        .flat_map(|p| {
            p.procs
                .pids
                .iter()
                .map(|&pid| (pid, p.procs.path.clone(), p.procs.read_at))
        })
        .filter(|(_, _, evidence_at)| evidence_at.is_some())
        .filter(|(pid, _, _)| !kept_pid(s, host, *pid, now))
        .filter(|(pid, _, _)| {
            let started = s
                .proof(host, *pid)
                .and_then(crate::state::ProcProof::started);
            tombstoned(s, host, *pid) || legacy_proof_permits(s, host, *pid, started, now)
        })
        .map(|(pid, dir, evidence_at)| {
            (
                pid,
                Killable {
                    dir: Some(dir),
                    scan_proof: None,
                    evidence_at,
                },
            )
        })
        .collect();
    // Doctor has no live process table. This still goes through the one permission check,
    // evaluated at the attempt the proof recorded; `kill` evaluates it again against the
    // live process before signalling.
    for p in s
        .proof_records()
        .filter(|p| p.host == host && crate::proof::may_kill(Some(*p), p.started()).is_ok())
    {
        let Some(o) = p.killable_orphan() else {
            continue;
        };
        out.entry(o.pid)
            .and_modify(|k| {
                k.scan_proof = Some(p.clone());
                if k.dir.is_none() {
                    k.dir = o.cwd.clone();
                }
            })
            .or_insert_with(|| Killable {
                dir: o.cwd.clone(),
                scan_proof: Some(p.clone()),
                evidence_at: None,
            });
    }
    out
}

/// A keep on `<host>:<pid>` that still holds — the pid's own start is not checked here:
/// callers with no process table accept the small window a reused pid opens.
fn kept_pid(s: &State, host: &str, pid: u32, now: DateTime<Utc>) -> bool {
    s.keep(host, pid).is_some_and(|k| s.keep_live(k, now))
}

/// Pids on `host` a `proc.hung` report names, with when it was first found hung: a live
/// process with that pid that started later is not the one that hung. Only a report the host
/// confirmed within `HUNG_FRESH` counts: one nobody re-checks proves nothing for `kill`.
pub fn hung_pids(
    s: &State,
    host: &str,
    now: DateTime<Utc>,
) -> std::collections::BTreeMap<u32, DateTime<Utc>> {
    s.hung
        .values()
        .filter(|h| h.host == host && h.checked.is_some_and(|c| now - c <= HUNG_FRESH))
        .flat_map(|h| {
            let since = h.since.unwrap_or(DateTime::<Utc>::MIN_UTC);
            std::iter::once(h.pid)
                .chain(h.pids.iter().copied())
                .map(move |p| (p, since))
        })
        .collect()
}

/// Whether the host's watch has a fresh `proc.hung` for a process this agent started.
fn hung_pids_of(s: &State, id: &str, now: DateTime<Utc>) -> bool {
    s.hung
        .values()
        .any(|h| h.agent.as_deref() == Some(id) && h.checked.is_some_and(|c| now - c <= HUNG_FRESH))
}

/// The `n` agents holding the most resident memory on `host`, largest first: `id 4.2 GB, ...`.
fn top_holders(s: &State, host: &str, n: usize) -> String {
    let mut v: Vec<(&String, u64)> = s
        .agents
        .iter()
        .filter(|(_, a)| a.host == host)
        .filter_map(|(id, a)| Some((id, a.usage.as_ref()?.rss_kb?)))
        .collect();
    v.sort_by_key(|(_, kb)| std::cmp::Reverse(*kb));
    v.iter()
        .take(n)
        .map(|(id, kb)| format!("{id} {:.1} GB", *kb as f64 / (1024.0 * 1024.0)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How long the record of a start with no sandbox is said: where nobody asks for the mode on
/// that host again, no later start clears it (#2890).
const SANDBOX_SAID: Duration = Duration::days(7);

pub(crate) fn sandbox_finding(
    host: &str,
    n: &crate::state::NoSandbox,
    now: DateTime<Utc>,
) -> Option<Finding> {
    (now - n.at < SANDBOX_SAID).then(|| {
        finding(
            "sandbox",
            host,
            format!(
                "the last start on it that asked for `--mode auto` had no sandbox, so such an \
                 agent asks at each command ({}): {}",
                crate::agent_id::short(&n.agent),
                n.why
            ),
        )
    })
}

pub fn findings(s: &State, now: DateTime<Utc>) -> Vec<Finding> {
    findings_with(s, now, HeavyLimits::default())
}

/// A hub restarts itself onto a replaced program; one that still differs from its machine's host
/// after an hour did not, and serves nothing newer until a person restarts it (#2507).
pub fn hub_finding(h: &crate::state::HubRuns, now: DateTime<Utc>) -> Option<Finding> {
    if now - h.since < Duration::hours(1) {
        return None;
    }
    let which = if h.older {
        "an older program"
    } else {
        "another program"
    };
    Some(finding(
        "behind",
        &h.host,
        format!(
            "the hub on {} runs {which}, {}; its host runs {}: restart the hub",
            h.host,
            short(Some(&h.commit)),
            short(Some(&h.host_commit))
        ),
    ))
}

/// The merges whose host says nothing of them (#1388), as the hub counted them.
pub fn untaken_findings(
    s: &State,
    untaken: &BTreeMap<String, crate::state::Untaken>,
) -> Vec<Finding> {
    (untaken.iter())
        .filter_map(|(id, u)| {
            let m = s.merges.get(id)?;
            let by = crate::agent_id::short(&m.by);
            Some(finding(
                "untaken-merge",
                format!("{}#{}", m.request.repo, m.request.pr),
                format!("its merge, asked by {by}, has not begun: {}", u.says(m)),
            ))
        })
        .collect()
}

pub fn findings_with(s: &State, now: DateTime<Utc>, heavy: HeavyLimits) -> Vec<Finding> {
    let mut out = Vec::new();
    out.extend(s.hub.as_ref().and_then(|h| hub_finding(h, now)));
    out.extend(untaken_findings(s, &s.untaken));
    for (name, h) in &s.hosts {
        if !host_live(h.ts, now) {
            continue;
        }
        if let Some(hold) = &h.held {
            out.push(held_finding(name, hold, h.commit.as_deref(), now));
        }
        out.extend(
            s.no_sandbox
                .get(name)
                .and_then(|n| sandbox_finding(name, n, now)),
        );
        if let Some(p) = h.machine.as_ref().and_then(|m| m.power)
            && p.percent <= crate::battery::LOW
            && let Some(words) = p.words()
        {
            out.push(finding(
                "battery",
                name,
                format!("{words}: plug it in, at 0% every agent on it stops at once"),
            ));
        }
        if let (Some(limit), Some(m)) = (heavy.swap_used, &h.machine)
            && m.swap_used > limit
        {
            let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
            out.push(finding(
                "swap",
                name,
                format!(
                    "{:.1} GB of swap in use, over {:.1} GB; top holders: {}",
                    gb(m.swap_used),
                    gb(limit),
                    top_holders(s, name, 3)
                ),
            ));
        }
        let pressure = h.pressure(&crate::state::Limits::default());
        if !pressure.is_empty() {
            let mut detail = pressure.join("; ");
            let top = h.disk_breakdown(3);
            if pressure.iter().any(|r| r.starts_with("disk free")) && !top.is_empty() {
                detail += &format!("; largest: {}", top.join(", "));
            }
            out.push(finding("host", name, detail));
        }
        // A host whose multiplexer is down or away has its own finding. One with no scan yet
        // counts from its start, and only if it lists its programs: an older one may never send
        // a scan time.
        let since = h
            .scanned_at
            .or_else(|| h.started.filter(|_| !h.programs.is_empty()));
        if h.mux_down.is_none()
            && h.away.is_none()
            && let Some(since) = since.filter(|t| now - *t >= SCAN_HELD)
        {
            out.push(finding(
                "scan",
                name,
                format!(
                    "no worktree scan that every repository answered since {}: a remote handoff \
                     onto this host cannot tell. `agent-fleet doctor` on it names the worktree \
                     or repository, if one holds it",
                    at(now, since)
                ),
            ));
        }
    }
    // #458: a failed coordinator rotation, until a new session of it comes up.
    for (id, rotation) in &s.rotations {
        if let crate::state::Rotation::Failed { reason, at, .. } = rotation {
            out.push(finding(
                "rotate",
                id,
                format!(
                    "coordinator rotate failed {} ago: {}; the host asks the coordinator again after its next compaction or {} h, and where the old session is gone its host starts a new one by itself (the card says what stands in the way)",
                    ago(now, *at),
                    reason,
                    crate::rotate::RENUDGE.num_hours()
                ),
            ));
        }
    }
    for (id, w) in &s.waiting {
        if s.agents
            .get(id)
            .is_some_and(|a| a.state != AgentState::Working)
            // `rung`: the host re-rang past its own `--waiting-min`, so both agree for any value.
            && w.rung
        {
            out.push(finding(
                "unanswered",
                id,
                format!(
                    "{} to {} {} ago, no reply: {}",
                    w.kind,
                    w.to,
                    ago(now, w.since),
                    w.text
                ),
            ));
        }
    }
    for o in s.owed_rung(now) {
        if (s.agents.get(&o.from)).is_some_and(|a| a.state != AgentState::Working) {
            out.push(finding(
                "unanswered",
                &o.from,
                format!(
                    "{} {} to {} {} ago, no reply",
                    o.kind,
                    o.reference,
                    o.to,
                    ago(now, o.since)
                ),
            ));
        }
    }
    // Worktree key → the live agents working in it.
    let mut occupied: BTreeMap<&String, Vec<&String>> = BTreeMap::new();
    for (id, a) in &s.agents {
        let wt = worktree_of(s, a);
        // A READY reviewer in its author's tree (#569) is there on purpose.
        // A lead spawned `--in-place`, or a domain lead or the root in its repository's main
        // checkout, shares it on purpose (#702, #775).
        if let Some((key, w)) = wt
            && !crate::state::find_spawn(s, id)
                .is_some_and(|sp| crate::state::borrowed(s, sp) || sp.request.in_place)
            && !(w.state.path == w.state.repo
                && s.roles
                    .get(id)
                    .is_some_and(|r| matches!(r.level, Level::DomainLead | Level::RootCoordinator)))
        {
            occupied.entry(key).or_default().push(id);
        }
        let idle_for = now - a.since;
        let cause = s
            .episodes
            .get(id)
            .map(|st| format!("; {}", st.cause.kind().name()))
            .unwrap_or_default();
        if crate::asking::unguarded(s, id) {
            out.push(finding(
                "unguarded",
                id,
                format!("on {}: {}", a.host, crate::asking::UNGUARDED),
            ));
        }
        if let Some(asks) = crate::asking::too_often(s, id, now) {
            out.push(finding(
                "asking",
                id,
                format!("{}{}", asks.words(), told(s, id)),
            ));
        }
        if let Some(h) = held(s, id, now) {
            out.push(finding("held", id, format!("{h}{}", told(s, id))));
        } else if resource_wait(s, id, a).is_none()
            && let Some(detail) = stalled(a, now, STALLED)
        {
            out.push(finding(
                "stalled",
                id,
                format!("{detail}{cause}{}", told(s, id)),
            ));
        }
        if matches!(
            a.state,
            AgentState::Idle | AgentState::Done | AgentState::Blocked
        ) && idle_for >= STALE
        {
            let state = serde_json::to_value(a.state).unwrap_or_default();
            out.push(finding(
                "stale",
                id,
                format!(
                    "{} for {}: {}",
                    state.as_str().unwrap_or("?"),
                    ago(now, a.since),
                    crate::recommend::recommend(s, id, now).map_or_else(
                        || format!("give it work, or: {}", s.how_it_closes(id, None)),
                        |r| r.text()
                    )
                ),
            ));
        }
        if let Some(r) = s.roles.get(id)
            && let Some(lead) = &r.lead
        {
            if !s.agents.contains_key(lead) {
                out.push(finding("role", id, format!("its lead {lead} is down")));
            }
            if let Some(l) = s.roles.get(lead)
                // A domain lead may lead other domain leads (#2581).
                && (l.level < r.level || (l.level == r.level && l.level != Level::DomainLead))
            {
                out.push(finding(
                    "role",
                    id,
                    format!("reports to {lead}, a {}, but is a {}", l.level, r.level),
                ));
            }
        }
        if let Some(detail) = hung(s, id, a, now) {
            out.push(finding(
                "hung",
                id,
                format!("{detail}{cause}{}", told(s, id)),
            ));
        }
        let Some(u) = &a.usage else { continue };
        if let (Some(rss), Some(cpu)) = (u.rss_kb, u.cpu_pct)
            && (rss >= heavy.rss_kb || cpu >= heavy.cpu_pct)
        {
            out.push(finding(
                "heavy",
                id,
                format!(
                    "{:.1} GB, {}% CPU over {} processes; top holders on {}: {}",
                    rss as f64 / (1024.0 * 1024.0),
                    cpu,
                    u.procs.unwrap_or(0),
                    a.host,
                    top_holders(s, &a.host, 3)
                ),
            ));
        }
    }
    let roots: Vec<&String> = s
        .agents
        .keys()
        .filter(|id| {
            s.roles
                .get(*id)
                .is_some_and(|r| r.level == Level::RootCoordinator)
        })
        .collect();
    if roots.len() > 1 {
        let all = roots
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        for extra in roots.iter().skip(1) {
            out.push(finding(
                "role",
                *extra,
                format!("{} root coordinators are up: {all}", roots.len()),
            ));
        }
    }
    for (key, agents) in &occupied {
        if agents.len() > 1 {
            let names: Vec<&str> = agents.iter().map(|a| a.as_str()).collect();
            out.push(finding(
                "duplicate",
                key.as_str(),
                format!(
                    "{} agents in one worktree: {}",
                    agents.len(),
                    names.join(", ")
                ),
            ));
        }
    }
    let busy: Vec<(&String, &Worktree)> = occupied
        .keys()
        .filter_map(|k| s.worktrees.get_key_value(*k))
        .collect();
    let shared_at_all: BTreeSet<&str> = shared_among(&busy).into_iter().map(|x| x.0).collect();
    for (i, (ka, a)) in busy.iter().enumerate() {
        for (kb, b) in &busy[i + 1..] {
            let shared: Vec<&String> = a
                .state
                .files
                .iter()
                .filter(|f| b.state.files.contains(f) && shared_at_all.contains(f.as_str()))
                .collect();
            if !shared.is_empty() {
                out.push(finding(
                    "duplicate",
                    format!("{ka} + {kb}"),
                    format!(
                        "{} and {} both change {}",
                        occupied[ka][0],
                        occupied[kb][0],
                        files(&shared)
                    ),
                ));
            }
        }
    }
    for (key, p) in &s.worktree_procs {
        let p = &p.procs;
        let names = p.names.join(", ");
        // Defence in depth: a directory that is a known worktree is never "deleted".
        if p.orphaned && !s.worktrees.contains_key(key) {
            // A pid a live keep covers is never offered a kill line; a live agent's
            // own is already out — the record itself dropped it at publish (#449).
            let pids: Vec<u32> = p
                .pids
                .iter()
                .filter(|pid| !kept_pid(s, &p.host, **pid, now))
                .filter(|pid| {
                    let started = s
                        .proof(&p.host, **pid)
                        .and_then(crate::state::ProcProof::started);
                    tombstoned(s, &p.host, **pid)
                        || legacy_proof_permits(s, &p.host, **pid, started, now)
                })
                // `killable` and `kill` drop a group record with no process-table read time.
                .filter(|_| p.read_at.is_some())
                .copied()
                .collect();
            let kill = if pids.is_empty() {
                String::new()
            } else {
                Kill::Left.line(&pids)
            };
            out.push(finding(
                "orphan",
                key,
                format!(
                    "{} ({names}) still running in this deleted worktree, {}{kill}",
                    procs(p.procs),
                    mb(p.rss_kb),
                ),
            ));
        } else if p.rss_kb >= heavy.rss_kb || p.cpu_pct >= heavy.cpu_pct {
            out.push(finding(
                "heavy",
                key,
                format!(
                    "{names}: {}, {}% CPU over {} processes",
                    mb(p.rss_kb),
                    p.cpu_pct,
                    p.procs
                ),
            ));
        }
    }
    for (p, o) in s.orphan_proofs() {
        let key = format!("{}:{}", o.host, o.pid);
        // A stray in a live agent's tree is reported, not killable: nobody's `kill` should
        // reach into a worktree an agent still runs.
        let how = if o.why.starts_with(crate::scan::LEFT_REPORT) {
            format!(
                "reparented {}, {}; started {}{}",
                o.pid,
                o.why,
                ago(now, o.started),
                Kill::Person.line(&[o.pid])
            )
        } else if o.why.starts_with(crate::scan::LEFT) {
            format!(
                "reparented {}, {}; started {}{}",
                o.pid,
                o.why,
                ago(now, o.started),
                Kill::Fleet.line(&[o.pid])
            )
        } else if p.report_only() {
            format!("reparented {}, {}", o.pid, o.why)
        } else {
            format!(
                "reparented {}, {}{}",
                o.pid,
                o.why,
                Kill::Fleet.line(&[o.pid])
            )
        };
        out.push(finding("orphan", key, how));
    }
    for k in s.kepts() {
        // The pid check is the watch's and `proc`'s — doctor has no process table; a
        // keep that no longer holds (`until` past, or a down owner with none) is no
        // finding.
        if !s.keep_live(k, now) {
            continue;
        }
        let mut detail = format!("kept {}, {} — {}", k.pid, k.why, k.agent);
        if k.by != k.agent {
            detail += &format!(" (by {})", k.by);
        }
        if let Some(u) = k.until {
            detail += &format!(", until {}", crate::ui::at(now, u));
        }
        out.push(finding("kept", format!("{}:{}", k.host, k.pid), detail));
    }
    for v in s.services() {
        out.push(finding(
            "kept",
            format!("{}:{}", v.host, v.pid),
            format!("kept {}, service {}", v.pid, v.unit),
        ));
    }
    for (key, h) in &s.hogs {
        let d = &h.group;
        let active = d.cpu_pct.is_some() && h.stopped().is_none() && now - h.ts <= HOG_FRESH;
        let stopped = h.stopped().is_some_and(|(_, at)| now - at <= HOG_STOPPED);
        if !active && !stopped {
            continue;
        }
        if d.foreign {
            out.push(finding(
                "foreign",
                key.clone(),
                format!(
                    "{}% CPU over {}, group {}: another user's or the OS's, not the fleet's",
                    d.cpu_pct.unwrap_or(0),
                    procs(d.procs),
                    d.pgid
                ),
            ));
            continue;
        }
        let chain = if d.chain.is_empty() {
            "parent chain unknown".to_string()
        } else {
            d.chain.join(" → ")
        };
        let since = d.since.map_or_else(|| "?".into(), |since| ago(now, since));
        let mut detail = format!(
            "{}% CPU over {} for {since}, group {}: {chain}",
            d.cpu_pct.unwrap_or(0),
            procs(d.procs),
            d.pgid,
        );
        if let Some((how, _)) = h.stopped() {
            detail += &format!("; stopped: {how}");
        } else if d.procs as usize == d.pids.len()
            && d.pids.iter().all(|pid| {
                s.proof(&d.host, *pid)
                    .and_then(crate::state::ProcProof::killable_orphan)
                    .is_some()
            })
            && !d.pids.is_empty()
        {
            detail += &Kill::Fleet.line(&d.pids);
        } else {
            detail += "; no orphan proof: report only";
        }
        out.push(finding("hog", key.clone(), detail));
    }
    // Each host's latest update that concerns it: refused or failed, or never answered by a host
    // that is up. A later success clears it.
    let mut by_since: Vec<_> = s.updates.values().collect();
    by_since.sort_by_key(|u| std::cmp::Reverse(u.since));
    for (host, h) in &s.hosts {
        let up = now - h.ts < Duration::minutes(3);
        // Newest first: a request too young to judge does not hide an older failure.
        for u in &by_since {
            // A request already stale when the host started was ignored by it, not left
            // unanswered — unless its `target` is the commit the host runs: that one is
            // answered `current` however old.
            // A minute of slack: the host first looks a few seconds after it starts.
            let ignored = h.started.is_some_and(|st| {
                st - u.since >= crate::update::REQUEST_MAX_AGE + Duration::minutes(1)
            }) && !(u.target.is_some() && u.target.as_deref() == h.commit.as_deref());
            let concerns = u.results.contains_key(host)
                || (up
                    && !ignored
                    && u.host.as_deref().is_none_or(|t| t == host)
                    && u.since <= h.ts);
            let age = now - u.since;
            if !concerns {
                continue;
            }
            let r = u.results.get(host);
            // A host that has not reported for a day is gone, not failing.
            let still_failed = now - h.ts < UPDATE_HOST_RECENT
                && r.is_some_and(|r| {
                    r.failed_on().is_some() && r.failed_on() == h.commit.as_deref()
                });
            if age >= UPDATE_FAILED && !still_failed {
                break;
            }
            // A try that got no seat in the heavy queue is no failure by itself: said once
            // such tries, unanswered ones among them, have gone on for `UPDATE_NO_SEAT`.
            let no_seat = |u: &crate::state::Update| {
                u.results.get(host).is_none_or(|r| {
                    r.error().is_some_and(|e| {
                        e.starts_with(crate::update::NO_SEAT)
                            || e.starts_with(crate::update::NOT_FETCHED)
                            || e.starts_with(crate::update::HELD)
                    })
                })
            };
            let mut asked = u.since;
            if r.is_some() && no_seat(u) {
                let first = by_since
                    .iter()
                    .skip_while(|o| o.since > u.since)
                    .filter(|o| o.host.as_deref().is_none_or(|t| t == host))
                    .take_while(|o| no_seat(o))
                    .last()
                    .map_or(u.since, |o| o.since);
                let quiet = r
                    .and_then(|r| r.error())
                    .is_some_and(|e| e.starts_with(crate::update::NO_QUIET));
                let limit = if quiet {
                    UPDATE_NO_QUIET
                } else {
                    UPDATE_NO_SEAT
                };
                if now - first < limit {
                    break;
                }
                asked = first;
            }
            let why = match r {
                Some(r) if !r.ok() => {
                    format!("failed: {}", r.error().unwrap_or("no error reported"))
                }
                None if age >= UPDATE_UNANSWERED => "not answered".to_string(),
                None => continue,
                Some(_) => break,
            };
            out.push(finding(
                "update",
                format!("host:{host}"),
                format!(
                    "self-update asked {} ago by {}: {why}",
                    ago(now, asked),
                    u.by
                ),
            ));
            break;
        }
    }
    // A keep newer than the report: no kill line until the host's next tick clears it. Without
    // a process table only the kept pid itself is known here.
    for (key, h) in &s.hung {
        if kept_pid(s, &h.host, h.pid, now) {
            continue;
        }
        let pids: Vec<u32> = std::iter::once(h.pid)
            .chain(h.pids.iter().copied().filter(|&p| p != h.pid))
            .filter(|&p| !kept_pid(s, &h.host, p, now))
            .collect();
        let up = h
            .started
            .map(|t| format!(", up {}", ago(now, t)))
            .unwrap_or_default();
        out.push(finding(
            "hung",
            key.clone(),
            format!(
                "{} (pid {}{up}{}) hung {}: {}{}",
                h.command
                    .as_ref()
                    .map_or("?".into(), |c| crate::cmdline::short_cmd(c.as_str())),
                h.pid,
                h.agent
                    .as_deref()
                    .map(|a| format!(", {}", crate::agent_id::short(a)))
                    .unwrap_or_default(),
                h.since.map_or("?".into(), |t| ago(now, t)),
                h.evidence.as_deref().unwrap_or("?"),
                Kill::Fleet.line(&pids)
            ),
        ));
    }
    let workers = workers(s);
    for (key, w) in &s.worktrees {
        let st = &w.state;
        let running = s.worktree_procs.get(key).map_or(String::new(), |p| {
            format!(
                "; still runs {} ({}), {}",
                procs(p.procs.procs),
                p.procs.names.join(", "),
                mb(p.procs.rss_kb)
            )
        });
        let unsaved = st.unpushed > 0 || st.dirty > 0;
        let unchanged = now - w.since;
        let submodules = match st.dirty_submodules {
            0 => String::new(),
            n if n == st.dirty => " (only submodule pointers moved)".into(),
            n => format!(" ({n} of them submodule pointers)"),
        };
        // Only a worktree herdr or spawn made is the fleet's to call forgotten: a main checkout
        // or a scratch worktree an agent once stood in is somebody's own.
        if !workers.contains_key(key) {
            if st.herdr && unsaved && unchanged >= UNPUSHED {
                out.push(finding(
                    "forgotten",
                    key,
                    format!(
                        "no agent for {}, {} unpushed commits, {} dirty files{submodules}{running}",
                        ago(now, w.since),
                        st.unpushed,
                        st.dirty
                    ),
                ));
            } else if !unsaved
                && st.herdr
                && (now - st.last_commit >= ABANDONED
                    || (!running.is_empty() && unchanged >= LEFTOVER))
            {
                let what = if running.is_empty() {
                    ": remove it"
                } else {
                    ""
                };
                out.push(finding(
                    "forgotten",
                    key,
                    format!(
                        "no agent, nothing unsaved{}, last commit {} ago{running}{what}",
                        if st.in_main {
                            ", all of it in main"
                        } else {
                            ""
                        },
                        ago(now, st.last_commit)
                    ),
                ));
            }
        } else if st.unpushed > 0 && now - st.last_commit >= UNPUSHED {
            out.push(finding(
                "unpushed",
                key,
                format!(
                    "{} commits on {} not on any remote for {}",
                    st.unpushed,
                    st.branch.as_deref().unwrap_or("a detached HEAD"),
                    dur((now - st.last_commit).num_milliseconds().max(0) as u64)
                ),
            ));
        }
    }
    for (key, l) in &s.limits {
        if l.until.is_some_and(|u| now >= u) {
            continue;
        }
        let held: Vec<(&String, &Hold)> = s
            .resources
            .values()
            .filter(|r| r.host == l.host && l.resources.contains(&r.resource))
            .filter_map(|r| Some((&r.resource, r.holder.as_ref()?)))
            .collect();
        let holders: std::collections::BTreeSet<String> =
            held.iter().map(|(_, h)| holder_of(s, &l.host, h)).collect();
        if holders.len() > l.max as usize {
            let what: Vec<String> = held
                .iter()
                .map(|(r, h)| format!("{r}: {}", hold(now, h)))
                .collect();
            out.push(finding(
                "breach",
                key,
                format!(
                    "{} hold {} at once, the rule allows {}: {}",
                    holders.len(),
                    l.resources.join(" / "),
                    l.max,
                    what.join("; ")
                ),
            ));
        }
    }
    // A refusal because the pid was already gone refused nothing.
    for k in s
        .refused_kills
        .iter()
        .filter(|k| now - k.ts < REFUSED && !k.reason.ends_with(crate::kill::GONE))
    {
        out.push(finding(
            "refused",
            &k.by,
            format!(
                "tried to kill pid {} ({}) on {} {} ago: {}",
                k.pid,
                k.name,
                k.host,
                ago(now, k.ts),
                k.reason
            ),
        ));
    }
    for p in s.refused_panes.iter().filter(|p| now - p.ts < REFUSED) {
        out.push(finding(
            "refused",
            &p.by,
            format!(
                "tried to type into {}'s pane {} on {} {} ago instead of `agent-fleet tell`: {}",
                p.agent,
                p.pane,
                p.host,
                ago(now, p.ts),
                p.command
            ),
        ));
    }
    for (agent, detail) in crate::standing::findings(s, now) {
        out.push(finding("lead", agent, detail));
    }
    for (agent, lost) in crate::lead_advice::gone_leads(s, now) {
        let detail = crate::lead_advice::left_by(&agent, &lost);
        out.push(finding("lead", agent, detail));
    }
    for w in s.watches.values().filter(|w| !w.ok) {
        out.push(finding(
            "watch",
            format!("host:{}", w.host),
            format!("{} ({}) {} ago: {}", w.name, w.repo, ago(now, w.ts), w.line),
        ));
    }
    // A pane agent no `spawn` made (started by hand): nothing retires or caps it. Listed once
    // its host rang the lead (`UNMANAGED`), like `unanswered`.
    for (id, a) in &s.agents {
        if s.idle.get(id).is_some_and(|e| e.unmanaged.is_some())
            && crate::state::find_spawn(s, id).is_none()
        {
            let wt = worktree_of(s, a)
                .map(|(_, w)| w.state.path.clone())
                .or_else(|| s.first_cwd.get(id).cloned())
                .unwrap_or_else(|| "?".into());
            out.push(finding(
                "unmanaged",
                id,
                format!("pane agent with no spawn record, in {wt}"),
            ));
        }
    }
    for u in s.unmanaged.values() {
        out.push(finding(
            "unmanaged",
            format!("{}:pid {}", u.host, u.pid),
            format!(
                "{} running outside the fleet in {} for {}",
                u.program,
                u.cwd.as_deref().unwrap_or("?"),
                ago(now, u.running_since())
            ),
        ));
    }
    for (key, q) in &s.quotas {
        if q.exhausted_at(now) {
            out.push(finding(
                "quota",
                key,
                format!("out of quota (read {} ago)", ago(now, q.read_at)),
            ));
        } else if let Some(w) = q
            .windows
            .iter()
            .find(|w| w.used_pct >= QUOTA_PCT && w.resets_at.is_some_and(|r| r > now))
        {
            out.push(finding(
                "quota",
                key,
                format!(
                    "{} {:.0}% used until {}",
                    w.name,
                    w.used_pct,
                    at(now, w.resets_at.unwrap())
                ),
            ));
        }
    }
    for sp in s.spawns.values() {
        match sp.result() {
            None if now - sp.since >= SPAWN_UNANSWERED => {
                let r = &sp.request;
                let mut why = format!(
                    "host {} has not picked it up ({} ago)",
                    r.host,
                    ago(now, sp.since)
                );
                if let Some(w) = crate::spawn::session_refused(s, &r.host, &r.session) {
                    why = format!("{why}: {w}");
                }
                out.push(finding("spawn", &r.agent, why));
            }
            Some(r)
                if !r.ok
                    && sp.answered().is_some_and(|t| now - t < SPAWN_FAILED)
                    && !spawned_since(s, &sp.request.agent, sp.since) =>
            {
                out.push(finding(
                    "spawn",
                    &r.agent,
                    format!("spawn failed: {}", r.error.as_deref().unwrap_or("?")),
                ));
            }
            _ => {}
        }
    }
    // A fact, not a fault: a host may be one that never runs agents (#1644).
    for (name, h) in s.hosts.iter().filter(|(_, h)| host_live(h.ts, now)) {
        if let Some(why) = &h.mux_down {
            out.push(finding("host", name, why.clone()));
        }
        if let Some(why) = &h.away {
            out.push(finding("away", name, why.clone()));
        }
        if let Some(why) = &h.no_check {
            out.push(finding("update", format!("host:{name}"), why.clone()));
        }
        let refused = h.rotate_refused.iter();
        out.extend(rotate_refused_findings(
            refused.map(|r| (r.agent.clone(), r.why.clone())).collect(),
        ));
    }
    // Hosts that reported lately and missed an update they could take. That they run different
    // builds says nothing by itself: a macOS host follows only published ones (#1751), and
    // reports `behind_since` once it has one to take, or has waited too long for one.
    let hosts: Vec<_> = s
        .hosts
        .iter()
        .filter(|(_, h)| host_live(h.ts, now))
        .collect();
    let differ = hosts.iter().any(|(_, h)| h.commit != hosts[0].1.commit);
    for (name, h) in &hosts {
        let others = || {
            let others: Vec<String> = hosts
                .iter()
                .filter(|(n, _)| n != name)
                .map(|(n, h)| format!("{n} {}", short(h.commit.as_deref())))
                .collect();
            others.join(", ")
        };
        let runs = short(h.commit.as_deref());
        let detail = match h.behind_since.filter(|t| now - *t >= BEHIND) {
            // It has no clone, so it is never behind and `self-update` cannot help it.
            _ if h.homebrew && differ => format!(
                "runs {runs}; {} ({})",
                others(),
                crate::cmdline::HOMEBREW_UPDATE
            ),
            _ if h.homebrew => continue,
            Some(since) => format!(
                "runs {runs}, behind origin/main for {}{} (agent-fleet self-update; a macOS host takes only a published build){}",
                ago(now, since),
                if differ {
                    format!("; {}", others())
                } else {
                    String::new()
                },
                last_failure(s, name)
                    .map(|why| format!("; its last update failed: {why}"))
                    .unwrap_or_default()
            ),
            // No commit: nothing tells what it runs, so nothing would ever call it behind.
            None if differ && h.commit.is_none() => {
                format!("runs {runs}; {} (agent-fleet self-update)", others())
            }
            None => continue,
        };
        out.push(finding("build", *name, detail));
    }
    // In place of the line above: what the update waits for, whether or not the hosts agree.
    for (name, _) in &hosts {
        if crate::update::merge_under_way(s, name, now).is_some() {
            waits_for_merge(&mut out, s, name, now);
        }
    }
    for (key, r) in &s.resources {
        if r.resource == crate::heavy::HEAVY {
            // The heavy queue's waits are meant to be long: a half-hour seat is a `waiting`
            // finding naming its scope and its place, and `queued` skips the resource.
            for (i, w) in r.waiting.iter().enumerate() {
                if now - w.since >= HEAVY_WAIT {
                    out.push(finding(
                        "waiting",
                        key,
                        format!(
                            "{}, place {} of {} in the heavy queue",
                            hold(now, w),
                            i + 1,
                            r.waiting.len()
                        ),
                    ));
                }
            }
            continue;
        }
        for w in r.waiting.iter().filter(|w| crate::held::is_held(w)) {
            if now - w.since >= crate::held::AFTER {
                out.push(finding("held", key, hold(now, w)));
            }
        }
        for w in r
            .waiting
            .iter()
            .filter(|w| now - w.since >= QUEUED && !crate::held::is_held(w))
        {
            let behind = r
                .holder
                .as_ref()
                .map_or("nobody".to_string(), |h| hold(now, h));
            out.push(finding(
                "queued",
                key,
                format!("{}, behind {behind}", hold(now, w)),
            ));
        }
    }
    // Per recipient (a `coordinator` tell counts for its holder): how many tells wait, the
    // oldest, and what the recipient is doing. A recipient that is not up has no host to ring
    // it; `tell` refuses such a recipient.
    let mut waiting: BTreeMap<&str, (usize, DateTime<Utc>)> = BTreeMap::new();
    let waited = |m: &crate::state::Msg| {
        UNDELIVERED + s.waits_for(&m.from, &m.to, &m.kind, heavy.quiet_tells)
    };
    for m in s.msgs().values().filter(|m| now - m.since >= waited(m)) {
        let Some(r) = s.recipient(&m.to).filter(|r| s.agents.contains_key(r)) else {
            continue;
        };
        let w = waiting.entry(r).or_insert((0, m.since));
        w.0 += 1;
        w.1 = w.1.min(m.since);
    }
    for (to, (n, since)) in waiting {
        let a = &s.agents[to];
        let st = serde_json::to_value(a.state).unwrap_or_default();
        out.push(finding(
            "undelivered",
            to,
            format!(
                "{n} tell(s) waiting, oldest {}; recipient is {} for {}",
                ago(now, since),
                st.as_str().unwrap_or("?"),
                ago(now, a.since)
            ),
        ));
    }
    out.extend(ci_findings(s, now));
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn herdr_that_resumes_by_itself_is_a_finding_while_the_return_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        let said = |on| herdr_resume_finding(on, &file).map(|f| f.detail);
        // No file: herdr's default is on.
        let got = said(true).unwrap();
        assert!(got.contains("resume_agents_on_restore = false"), "{got}");
        assert!(got.contains(file.to_str().unwrap()), "{got}");
        assert_eq!(said(false), None);
        for (text, part) in [
            ("", Some("resumes sessions by itself too")),
            ("[session]\n", Some("resumes sessions by itself too")),
            (
                "[session]\nresume_agents_on_restore = true\n",
                Some("resumes sessions by itself too"),
            ),
            ("[session]\nresume_agents_on_restore = false\n", None),
            (
                "[session]\nresume_agents_on_restore = 0\n",
                Some("cannot be told"),
            ),
            ("[session\n", Some("cannot be told")),
        ] {
            std::fs::write(&file, text).unwrap();
            let got = said(true);
            match part {
                Some(part) => assert!(got.as_deref().is_some_and(|g| g.contains(part)), "{got:?}"),
                None => assert_eq!(got, None, "{text}"),
            }
        }
        // There and not readable as a file.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(said(true).unwrap().contains("cannot be told"));
    }

    /// #2399: a scan time that stands still is a finding; a host that is down, silent or too old
    /// to send one is not.
    #[test]
    fn a_scan_time_that_stands_still_is_a_finding() {
        let now = DateTime::<Utc>::UNIX_EPOCH + Duration::days(100);
        let old = now - SCAN_HELD;
        let host = crate::state::Host {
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
            commit: None,
            behind_since: None,
            held: None,
            renames: false,
            succeeds: false,
            gives: false,
            scanned_at: Some(old),
            heavy_running: None,
            heavy: None,
            homebrew: false,
            with_cleanup: Vec::new(),
            rotate_refused: Vec::new(),
            session: String::new(),
            ts: now,
            started: Some(old),
            programs: vec![crate::state::KnownProgram {
                kind: "claude".into(),
                source: "built-in".into(),
            }],
        };
        let said = |h: &crate::state::Host| {
            let mut s = State::default();
            s.hosts.insert("h".into(), h.clone());
            let f = findings(&s, now);
            let scans = f.iter().filter(|f| f.kind == "scan");
            scans
                .inspect(|f| assert!(!f.detail.contains("  "), "{}", f.detail))
                .count()
        };
        let with = |change: &dyn Fn(&mut crate::state::Host)| {
            let mut h = host.clone();
            change(&mut h);
            said(&h)
        };
        assert_eq!(said(&host), 1);
        assert_eq!(
            with(&|h| h.scanned_at = Some(old + Duration::seconds(1))),
            0
        );
        assert_eq!(with(&|h| h.scanned_at = None), 1, "none since its start");
        assert_eq!(with(&|h| (h.scanned_at, h.started) = (None, Some(now))), 0);
        let older = |h: &mut crate::state::Host| (h.scanned_at, h.programs) = (None, Vec::new());
        assert_eq!(with(&older), 0, "too old to send one");
        assert_eq!(with(&|h| h.ts = now - HOST_LIVE - Duration::seconds(1)), 0);
        assert_eq!(with(&|h| h.mux_down = Some("down".into())), 0);
        assert_eq!(with(&|h| h.away = Some("away".into())), 0);
    }

    /// #2003: a hold not reached is not said as reached, from the report and from the file.
    #[test]
    fn a_hold_says_whether_the_host_runs_what_it_holds() {
        use super::*;
        let now: DateTime<Utc> = "2026-12-04T12:00:00Z".parse().unwrap();
        let commit = "a".repeat(40);
        let dir = tempfile::tempdir().unwrap();
        let toml = format!(
            "[update]\nhold = {{ release = \"0.1.5\", commit = \"{commit}\", since = \"2026-12-04T11:00:00Z\" }}\n"
        );
        std::fs::write(dir.path().join("fleet.toml"), toml).unwrap();
        let hold = crate::fleet_config::update_config(dir.path()).unwrap().hold;
        for (runs, words) in [
            (Some(commit.clone()), "held at release 0.1.5 (aaaaaaa)"),
            (
                Some("b".repeat(40)),
                "but runs bbbbbbb: not taken yet; the reason is in the host's log",
            ),
            (None, "but runs unknown: not taken yet"),
        ] {
            let mut host = crate::state::Host {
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
                commit: runs,
                behind_since: None,
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: None,
                programs: Vec::new(),
            };
            let mut s = State::default();
            s.hosts.insert("h".into(), host.clone());
            let file = hold_findings(&s, "h", dir.path(), now).unwrap().detail;
            assert!(file.contains(words), "{file}");
            host.held = hold.clone();
            s.hosts.insert("h".into(), host);
            assert_eq!(hold_findings(&s, "h", dir.path(), now), None);
            let reported = findings(&s, now);
            let reported = reported.iter().find(|f| f.subject == "host:h").unwrap();
            assert_eq!(reported.detail, file);
        }
    }

    #[test]
    fn a_tmp_line_says_what_the_list_says_keeps_the_folder() {
        let kept = std::collections::BTreeMap::from([
            ("/t/s/a".to_string(), "a standing agent".to_string()),
            ("/t/s/b".to_string(), "would go".to_string()),
        ]);
        let line = |path: &str| {
            let detail = format!("3 MB in {path}; no agent up");
            finding("tmp", "agent:h/s/x", detail)
        };
        let mut found = [line("/t/s/a"), line("/t/s/b"), line("/t/s/ab")];
        say_what_keeps(&mut found, &kept);
        let said: Vec<&str> = found.iter().map(|f| f.detail.as_str()).collect();
        assert_eq!(
            said,
            [
                "3 MB in /t/s/a; no agent up; kept: a standing agent",
                "3 MB in /t/s/b; no agent up; nothing keeps it",
                "3 MB in /t/s/ab; no agent up",
            ]
        );
    }

    /// `kill`'s attempt check: an explicit proof only through `may_kill`, legacy group
    /// evidence only for a process started by its table read, and neither refuses.
    #[test]
    fn a_kill_proof_names_only_its_own_process_attempt() {
        use super::*;
        use crate::proof::{ProofWrite, write};
        let t0: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
        let later = Some(t0 + chrono::Duration::seconds(1));
        let scan = |why: &str| {
            write(
                "h",
                42,
                None,
                ProofWrite::Scan {
                    started: Some(t0),
                    cwd: None,
                    why: Some(why.into()),
                    since: None,
                    at: t0,
                },
            )
        };
        let proof = |scan_proof, evidence_at| Killable {
            dir: None,
            scan_proof,
            evidence_at,
        };
        let orphan = proof(scan("worktree gone"), None);
        assert!(proof_attempt(&orphan, Some(t0)));
        assert!(!proof_attempt(&orphan, later), "reused pid");
        assert!(!proof_attempt(&orphan, None), "unreadable start");
        let stray = proof(scan(crate::scan::LIVE_WHY), Some(t0));
        assert!(
            !proof_attempt(&stray, Some(t0)),
            "a report-only proof is not widened by group evidence"
        );
        let group = proof(None, Some(t0));
        assert!(proof_attempt(&group, Some(t0)));
        assert!(
            !proof_attempt(&group, later),
            "started after the group's scan"
        );
        assert!(
            !proof_attempt(&proof(None, None), Some(t0)),
            "no evidence time"
        );
    }

    /// #458: a failed coordinator rotation is one `rotate` finding naming why.
    #[test]
    fn a_failed_rotation_is_one_finding() {
        use super::*;
        let now = Utc::now();
        let mut s = State::default();
        assert!(!findings(&s, now).iter().any(|f| f.kind == "rotate"));
        s.rotations.insert(
            "agent:h/s/coordinator".into(),
            crate::state::Rotation::Failed {
                session: "session-1".into(),
                attempt: 1,
                reason: "agent_pane_busy".into(),
                at: now - chrono::Duration::minutes(5),
                at_shell: false,
            },
        );
        let f: Vec<_> = findings(&s, now)
            .into_iter()
            .filter(|f| f.kind == "rotate")
            .collect();
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].subject, "agent:h/s/coordinator");
        assert!(f[0].detail.contains("agent_pane_busy"), "{}", f[0].detail);
    }

    #[test]
    fn an_agent_up_under_a_name_herdr_will_not_start_is_named_with_the_rename() {
        let mut s = State::default();
        for (id, host, pane) in [
            ("agent:h/s/w1:p1", "h", "w1:p1"),
            ("agent:h/s/fine", "h", "w2:p1"),
            ("agent:other/s/w3:p1", "other", "w3:p1"),
        ] {
            s.agents.insert(
                id.into(),
                crate::state::Agent {
                    bg_job: false,
                    life: String::new(),
                    host: host.into(),
                    kind: None,
                    pane: Some(pane.into()),
                    state: crate::event::AgentState::Idle,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        }
        let got = unusable_names(&s, "h", crate::mux::herdr_name_problem);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].subject, "agent:h/s/w1:p1");
        let rename = "agent-fleet rename agent:h/s/w1:p1 <new-name>";
        assert!(got[0].detail.ends_with(rename), "{}", got[0].detail);
    }

    #[test]
    fn a_pane_herdr_names_otherwise_is_a_finding_with_the_rename_command() {
        use crate::event::AgentState;
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/old-1".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: Some("w1:p1".into()),
                state: AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let panes = |n: &str| [("w1:p1".to_string(), Some(n.to_string()))];
        assert!(name_mismatches(&s, "h", "s", &panes("old-1")).is_empty());
        // No host follows renames: the hub would refuse, so no command is offered (#759).
        let got = name_mismatches(&s, "h", "s", &panes("new-1"));
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].detail.contains("the hub would refuse")
                && got[0].detail.contains("does not follow renames")
                && !got[0].detail.contains("agent-fleet rename"),
            "{}",
            got[0].detail
        );
        s.follows_renames("h");
        let got = name_mismatches(&s, "h", "s", &panes("new-1"));
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0]
                .detail
                .ends_with("agent-fleet rename agent:h/s/old-1 new-1 moves its task, roles and tells to new-1; until then the fleet keeps old-1"),
            "{}",
            got[0].detail
        );
        // A name an earlier agent's records still hold is refused by the hub: no command.
        s.agents.insert(
            "agent:h/s/other".into(),
            s.agents["agent:h/s/old-1"].clone(),
        );
        let got = name_mismatches(&s, "h", "s", &panes("other"));
        assert!(
            got.iter().all(|f| !f.detail.contains("agent-fleet rename")),
            "{got:?}"
        );
        // A rename the fleet made that herdr has not taken yet says so, with no command.
        s.renamed
            .insert("agent:h/s/new-1".into(), "agent:h/s/old-1".into());
        let got = name_mismatches(&s, "h", "s", &panes("new-1"));
        assert!(
            got[0].detail.contains("herdr still calls"),
            "{}",
            got[0].detail
        );
    }

    #[test]
    fn a_herdr_agent_the_hub_lacks_is_a_finding_with_the_adopt_command() {
        use crate::event::AgentState;
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/known".into(),
            crate::state::Agent {
                bg_job: false,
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
        let panes = [
            ("w1:p1".to_string(), Some("known".to_string())),
            ("w2:p1".to_string(), Some("lost".to_string())),
            ("w3:p1".to_string(), None),
        ];
        let got = unknown_panes(&s, "h", "s", &panes);
        assert_eq!(got.len(), 2, "{got:?}");
        // an empty herdr name is no name; a pane the hub holds under another name is known
        s.agents.get_mut("agent:h/s/known").unwrap().pane = Some("w4:p1".into());
        let odd = [
            ("w4:p1".to_string(), Some("renamed-in-herdr".to_string())),
            ("w5:p1".to_string(), Some(String::new())),
        ];
        let got2 = unknown_panes(&s, "h", "s", &odd);
        assert_eq!(got2.len(), 1, "{got2:?}");
        assert!(got2[0].detail.contains("adopt w5:p1 <name>"));
        assert_eq!(got[0].subject, "h:w2:p1");
        assert!(got[0].detail.ends_with("agent-fleet adopt w2:p1 lost"));
        assert!(got[1].detail.contains("adopt w3:p1 <name>"));
    }

    use super::*;
    use crate::event::WorktreeState;
    use crate::state::{Usage, worktree_key};

    const BROWSER: &str = "chrome --remote-debugging-port=9222 --user-data-dir=/p";

    fn browser_procs(args: &[&str]) -> crate::scan::Procs {
        crate::scan::Procs(
            args.iter()
                .zip(7..)
                .map(|(a, pid)| {
                    let p = crate::scan::Proc {
                        args: Some(a.to_string()),
                        ..Default::default()
                    };
                    (pid, p)
                })
                .collect(),
        )
    }

    #[test]
    fn browser_tabs_are_orphans_only_when_no_mcp_is_up() {
        let tabs = vec![("T1".to_string(), "http://x/".to_string())];
        let none = browser_procs(&[BROWSER, "node unrelated"]);
        let got = browser_findings(&tabs, &none, "h", 9222);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0]
                .detail
                .ends_with("curl http://127.0.0.1:9222/json/close/T1")
        );
        let up = browser_procs(&[BROWSER, "node /x/chrome-devtools-mcp --browser-url=y"]);
        assert!(browser_findings(&tabs, &up, "h", 9222).is_empty());
    }

    #[test]
    fn a_browser_that_is_not_the_automation_one_gets_no_close_lines() {
        let tabs = vec![("T1".to_string(), "http://x/p?token=s#frag".to_string())];
        for argv in [
            "chrome",
            "chrome --remote-debugging-port=9222",
            "chrome --user-data-dir=/p",
            "chrome --remote-debugging-port=9223 --user-data-dir=/p",
        ] {
            assert!(browser_findings(&tabs, &browser_procs(&[argv]), "h", 9222).is_empty());
        }
        let got = browser_findings(&tabs, &browser_procs(&[BROWSER]), "h", 9222);
        assert!(
            got[0].detail.contains("tab http://x/p outlived"),
            "{}",
            got[0].detail
        );
        assert!(!got[0].detail.contains("token"));
    }

    #[test]
    fn a_long_hot_renderer_of_the_automation_browser_names_the_tabs() {
        use chrono::{Duration, Utc};
        let now = Utc::now();
        let tabs = vec![("T1".to_string(), "http://x/p?token=s#f".to_string())];
        let proc = |ppid, cpu_ms, mins, args: &str| crate::scan::Proc {
            ppid,
            cpu_ms,
            started: Some(now - Duration::minutes(mins)),
            args: Some(args.to_string()),
            ..Default::default()
        };
        let r = "chrome --type=renderer";
        let procs = |hot: crate::scan::Proc, other_parent: bool| {
            let mut m = std::collections::HashMap::new();
            m.insert(1, proc(0, 0, 999, BROWSER));
            m.insert(2, proc(1, 0, 999, "chrome --type=zygote"));
            m.insert(3, proc(if other_parent { 9 } else { 2 }, hot.cpu_ms, 0, r));
            m.get_mut(&3).unwrap().started = hot.started;
            crate::scan::Procs(m)
        };
        let ms = |mins: u64, pct: u64| mins * 60_000 * pct / 100;
        let hot = procs(proc(0, ms(150, 64), 150, r), false);
        let got = browser_hot_findings(&tabs, &hot, "h", 9222, now);
        assert_eq!(got.len(), 1);
        assert!(
            got[0].detail.contains("renderer 3 averaged 64%"),
            "{}",
            got[0].detail
        );
        assert!(got[0].detail.contains("http://x/p") && !got[0].detail.contains("token"));
        // Cool, young, or outside the automation browser: nothing.
        for p in [
            procs(proc(0, ms(150, 10), 150, r), false),
            procs(proc(0, ms(20, 90), 20, r), false),
            procs(proc(0, ms(150, 64), 150, r), true),
        ] {
            assert!(browser_hot_findings(&tabs, &p, "h", 9222, now).is_empty());
        }
    }

    #[test]
    fn browser_findings_bound_the_listed_tabs() {
        let tabs: Vec<_> = (0..25)
            .map(|i| (format!("T{i}"), "u".to_string()))
            .collect();
        let got = browser_findings(&tabs, &browser_procs(&[BROWSER]), "h", 9222);
        assert_eq!(got.len(), BROWSER_MAX + 1);
        assert!(got[BROWSER_MAX].detail.starts_with("5 more"));
    }

    #[test]
    fn a_respawning_lead_is_still_addressed_and_only_a_dead_one_escalates() {
        // #534: `Requested` is not dead — a down lead with a spawn in flight keeps its
        // notices; only once that is answered does its own lead take them.
        let now = Utc::now();
        let role = |lead: Option<&str>| crate::state::Role {
            level: Level::Implementer,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/root".into(),
            since: now,
        };
        let worker = "agent:h/s/w";
        let lead = "agent:h/s/lead";
        let root = "agent:h/s/root";
        let mut s = State::default();
        s.roles.insert(worker.into(), role(Some(lead)));
        s.roles.insert(lead.into(), role(Some(root)));
        s.roles.insert(root.into(), role(None));
        s.agents
            .insert(root.into(), agent(AgentState::Idle, now, "/w/r", 0, 1));
        s.agents
            .insert_away(lead.into(), now - Duration::minutes(2));
        let mut sp = crate::cache::tests::spawn(lead, "h", true);
        sp.set_answer_for_test(None, None);
        s.spawns.insert("sp".into(), sp);
        assert_eq!(escalate(&s, worker), Some(lead));
        // The respawn failed: now it is dead, and the notice goes up its chain.
        s.spawns.get_mut("sp").unwrap().set_result_for_test(Some(
            serde_json::from_value(serde_json::json!({"agent": lead, "ok": false})).unwrap(),
        ));
        assert_eq!(escalate(&s, worker), Some(root));
    }

    /// #458: a lead its host handed to a fresh session is reached at the replacement, not
    /// skipped up the chain, even while a sub-agent's role still names the old id.
    #[test]
    fn a_dead_lead_replaced_by_a_handoff_is_reached_at_its_replacement() {
        let now = Utc::now();
        let role = |lead: Option<&str>| crate::state::Role {
            level: Level::Implementer,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/root".into(),
            since: now,
        };
        let (worker, lead, fresh, root) = (
            "agent:h/s/w",
            "agent:h/s/lead",
            "agent:h/s/lead-2",
            "agent:h/s/root",
        );
        let mut s = State::default();
        s.roles.insert(worker.into(), role(Some(lead)));
        s.roles.insert(lead.into(), role(Some(root)));
        s.roles.insert(root.into(), role(None));
        s.agents
            .insert(root.into(), agent(AgentState::Idle, now, "/w/r", 0, 1));
        let mut sp = crate::cache::tests::spawn(lead, "h", true);
        sp.set_result_for_test(Some(
            serde_json::from_value(serde_json::json!({"agent": lead, "ok": false})).unwrap(),
        ));
        s.spawns.insert("sp".into(), sp);
        assert_eq!(escalate(&s, worker), Some(root), "dead, nobody replaced it");
        s.spawns.get_mut("sp").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: fresh.into(),
            old_closed: true,
            name: Default::default(),
        };
        s.agents
            .insert(fresh.into(), agent(AgentState::Idle, now, "/w/l", 0, 1));
        assert_eq!(escalate(&s, worker), Some(fresh));
    }

    #[test]
    fn a_lead_whose_spawn_can_no_longer_run_is_dead() {
        // An unanswered request past `DEAD_AFTER` is dead:
        // the lead is dead for escalation rather than holding notices forever.
        let now = Utc::now();
        let worker = "agent:h/s/w";
        let lead = "agent:h/s/lead";
        let root = "agent:h/s/root";
        let mut s = State::default();
        let role = |lead: Option<&str>| crate::state::Role {
            level: Level::Implementer,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/root".into(),
            since: now,
        };
        s.roles.insert(worker.into(), role(Some(lead)));
        s.roles.insert(lead.into(), role(Some(root)));
        s.roles.insert(root.into(), role(None));
        s.agents
            .insert(root.into(), agent(AgentState::Idle, now, "/w/r", 0, 1));
        // Never seen up: the request's age alone says it.
        let mut sp = crate::cache::tests::spawn(lead, "h", true);
        sp.set_answer_for_test(None, None);
        sp.since = now - Duration::minutes(70);
        s.spawns.insert("sp".into(), sp);
        assert_eq!(escalate(&s, worker), Some(root));
        // Answered ok and never booted, for longer than a boot takes.
        let mut sp = crate::cache::tests::spawn(lead, "h", true);
        sp.since = now - Duration::hours(2);
        sp.set_answered_for_test(Some(sp.since));
        s.spawns.insert("sp".into(), sp);
        assert_eq!(escalate(&s, worker), Some(root));
    }

    fn agent(state: AgentState, since: DateTime<Utc>, cwd: &str, cpu: u32, rss_kb: u64) -> Agent {
        Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: None,
            pane: None,
            state,
            since,
            worked: None,
            finished: None,
            session: String::new(),
            usage: Some(Usage {
                rss_kb: Some(rss_kb),
                cpu_pct: Some(cpu),
                procs: Some(3),
                cwd: Some(cwd.into()),
                ts: since,
                behind: None,
            }),
        }
    }

    /// #3010: after a squash merge no remote ref holds the head, and the retire takes the tree all
    /// the same: `doctor` asks what the retire asks, and gives no other reason than it would.
    #[test]
    fn a_head_the_retire_calls_saved_is_not_unpushed_to_doctor() {
        let (now, id) = (Utc::now(), "agent:h/s/a");
        let rested = now - Duration::days(1);
        let fleet = |state, since, dirty| {
            let mut s = State::default();
            s.agents
                .insert(id.into(), agent(state, since, "/w/a", 0, 0));
            s.worktrees
                .insert("h:/w/a".into(), tree("/w/a", &[], 2, dirty, since));
            let request = serde_json::from_value(serde_json::json!({
                "name": "a", "agent": id, "host": "h", "session": "s", "repo": "o/r",
                "branch": "b", "profile": "p", "brief": "x", "why": "t",
            }));
            let sp =
                crate::state::Spawn::requested(request.unwrap(), "x".into(), "p".into(), since);
            s.spawns.insert("e1".into(), sp);
            s
        };
        let stale = |s: &State| {
            let found = findings(s, now);
            let of = found.iter().find(|f| f.kind == "stale" && f.subject == id);
            of.unwrap().detail.clone()
        };
        let mut s = fleet(AgentState::Idle, rested, 0);
        assert!(stale(&s).contains("2 unpushed"), "{}", stale(&s));
        let head = s.worktrees["h:/w/a"].state.head.clone();
        count_saved(&mut s, "h", now, &|_, _, _, _, _| false);
        assert!(stale(&s).contains("2 unpushed"), "no proof: {}", stale(&s));
        count_saved(&mut s, "h", now, &|_, who, repo, at, sha| {
            (who, repo, at, sha) == (id, "o/r", std::path::Path::new("/w/a"), head.as_str())
        });
        assert!(!stale(&s).contains("unpushed"), "{}", stale(&s));

        // Uncommitted work is still said.
        let mut s = fleet(AgentState::Idle, rested, 3);
        count_saved(&mut s, "h", now, &|_, _, _, _, _| true);
        let said = stale(&s);
        assert!(
            said.contains("3 uncommitted") && !said.contains("unpushed"),
            "{said}"
        );

        // Nobody is asked about a tree of another machine, or of an agent that works or just did.
        for (host, state, since) in [
            ("other", AgentState::Idle, rested),
            ("h", AgentState::Working, rested),
            ("h", AgentState::Idle, now),
        ] {
            let mut s = fleet(state, since, 0);
            count_saved(&mut s, host, now, &|_, _, _, _, _| panic!("asked"));
            assert_eq!(s.worktrees["h:/w/a"].state.unpushed, 2);
        }
    }

    fn tree(
        path: &str,
        files: &[&str],
        unpushed: u32,
        dirty: u32,
        since: DateTime<Utc>,
    ) -> Worktree {
        Worktree {
            state: WorktreeState {
                host: "h".into(),
                path: path.into(),
                repo: "/r/main".into(),
                branch: Some("b".into()),
                head: "abc".into(),
                unpushed,
                dirty,
                dirty_submodules: 0,
                files: files.iter().map(|f| f.to_string()).collect(),
                last_commit: since,
                in_main: false,
                herdr: true,
            },
            since,
            orphaned: None,
        }
    }

    #[test]
    fn a_big_target_dir_is_reported_with_the_crates_clean() {
        let d = tempfile::tempdir().unwrap();
        let wt = d.path().join("w");
        std::fs::create_dir_all(wt.join("target/debug")).unwrap();
        std::fs::write(wt.join("Cargo.toml"), "[package]\nname = \"crab\"\n").unwrap();
        std::fs::write(wt.join("target/debug/x"), vec![0u8; 3000]).unwrap();
        let p = wt.display().to_string();
        let mut s = State::default();
        s.worktrees
            .insert(worktree_key("h", &p), tree(&p, &[], 0, 0, Utc::now()));
        let f = target_findings(&s, "h", 2000);
        assert_eq!(f.len(), 1);
        assert_eq!(
            (f[0].kind, f[0].subject.as_str()),
            ("target", format!("h:{p}").as_str())
        );
        assert!(
            f[0].detail.contains("`cargo clean -p crab`"),
            "{}",
            f[0].detail
        );
        assert!(target_findings(&s, "h", 4000).is_empty(), "under the limit");
        assert!(
            target_findings(&s, "other", 0).is_empty(),
            "another host's tree"
        );
    }

    #[test]
    fn tmp_reports_each_non_empty_scratch_dir_on_disk_up_agent_or_not() {
        let now = Utc::now();
        let d = tempfile::tempdir().unwrap();
        let base = d.path();
        let put = |id: &str, bytes: usize| {
            let s = crate::tmpdir::dir_in(base, id).unwrap();
            std::fs::create_dir_all(&s).unwrap();
            if bytes > 0 {
                std::fs::write(s.join("x"), vec![0u8; bytes]).unwrap();
            }
        };
        // a: up, 3 MB; b: up, empty; c: no agent, left behind
        put("agent:h/s/a", 3 << 20);
        put("agent:h/s/b", 0);
        put("agent:h/s/c", 1 << 20);
        put("agent:h/other/d", 1 << 20); // another instance's session: not ours to judge
        std::fs::write(base.join("stray"), "not a session dir").unwrap();
        let mut s = State::default();
        for id in ["agent:h/s/a", "agent:h/s/b"] {
            s.agents
                .insert(id.into(), agent(AgentState::Idle, now, "/w", 0, 0));
        }
        let f = tmp_findings(&s, "h", base);
        assert_eq!(kinds(&f), [("tmp", "agent:h/s/a"), ("tmp", "agent:h/s/c")]);
        assert!(f[0].detail.starts_with("3 MB in "), "{}", f[0].detail);
        assert!(f[0].detail.ends_with("s/a"), "{}", f[0].detail);
        assert!(f[1].detail.contains("no agent up"), "{}", f[1].detail);
        assert!(!f[0].detail.contains("no agent up"), "{}", f[0].detail);
    }

    fn successful_cache_spawn(id: &str, now: DateTime<Utc>) -> crate::state::Spawn {
        crate::state::Spawn::requested(
            serde_json::from_value(serde_json::json!({
                "name": id.rsplit('/').next().unwrap(), "agent": id, "host": "h", "session": "s",
                "repo": "owner/repo", "branch": "b", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap(),
            "x".into(),
            "p".into(),
            now,
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: id.into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
            Some(now),
        )
    }

    #[test]
    fn cache_reports_a_down_agents_named_cache_dirs_with_their_sizes() {
        let now = Utc::now();
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for (dir, bytes) in [
            ("dv-1-shots", 2usize << 20),
            ("dv-1.old", 1usize << 20),
            ("dv-2-book", 1usize << 20),
        ] {
            std::fs::create_dir(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("x"), vec![0u8; bytes]).unwrap();
        }
        let mut s = State::default();
        s.spawns
            .insert("a".into(), successful_cache_spawn("agent:h/s/dv-1", now));
        s.spawns
            .insert("b".into(), successful_cache_spawn("agent:h/s/dv-2", now));
        s.agents.insert(
            "agent:h/s/dv-2".into(),
            agent(AgentState::Working, now, "/w/dv-2", 0, 0),
        );

        let f = cache_findings(&s, "h", root);
        assert_eq!(
            kinds(&f),
            [("cache", "agent:h/s/dv-1"), ("cache", "agent:h/s/dv-1")],
            "only the down agent's dirs"
        );
        assert!(
            f.iter().any(|x| x.detail.starts_with("2 MB in ")
                && x.detail.ends_with("dv-1-shots; agent down")),
            "{f:#?}"
        );
        assert!(
            f.iter()
                .any(|x| x.detail.starts_with("1 MB in ")
                    && x.detail.ends_with("dv-1.old; agent down")),
            "{f:#?}"
        );
    }

    /// #455 done-when: an orphan with unpushed commits is asked about once, after 24 h.
    #[test]
    fn an_orphan_with_unpushed_commits_is_asked_about_after_a_day() {
        use crate::event::{Actor, ActorKind, Envelope, Known, WorktreeState};
        let t0 = Utc::now() - Duration::hours(30);
        let host = |body| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0;
            e
        };
        let w = tree("/w/gone", &[], 3, 0, t0).state;
        let clean = WorktreeState {
            path: "/w/clean".into(),
            unpushed: 0,
            ..w.clone()
        };
        let mine = WorktreeState {
            path: "/w/mine".into(),
            ..w.clone()
        };
        let merged = WorktreeState {
            path: "/w/merged".into(),
            in_main: true,
            ..w.clone()
        };
        let own = WorktreeState {
            path: "/w/own".into(),
            herdr: false,
            ..w.clone()
        };
        let mut s = State::fold(&[
            host(Known::WorktreeState(w)),
            host(Known::WorktreeState(clean)),
            host(Known::WorktreeState(mine)),
            host(Known::WorktreeState(merged)),
            host(Known::WorktreeState(own)),
        ]);
        s.agents.insert(
            "agent:h/s/mine".into(),
            agent(AgentState::Working, t0, "/w/mine", 0, 0),
        );
        let due = |at| {
            orphan_asks(&s, "h", t0 + at)
                .into_iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>()
        };
        assert!(due(Duration::hours(23)).is_empty(), "not before a day");
        assert_eq!(due(Duration::hours(25)), ["h:/w/gone"]);
        assert!(orphan_asks(&s, "other", t0 + Duration::hours(25)).is_empty());
    }

    /// #455 part 3: the orphan clock is agentless-since: a tree unchanged for days whose worker
    /// went down an hour ago is not asked about until a day after that `agent.down`, and a
    /// change to its data does not restart the clock.
    #[test]
    fn an_orphan_is_counted_from_its_last_workers_down() {
        use crate::event::{Actor, ActorKind, AgentDown, Envelope, Known, WorktreeState};
        let t0 = Utc::now() - Duration::hours(100);
        let at = |h: i64, body| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0 + Duration::hours(h);
            e
        };
        let w = tree("/w/gone", &[], 3, 0, t0).state;
        let mut s = State::fold(&[at(0, Known::WorktreeState(w.clone()))]);
        let a = "agent:h/s/a";
        s.agents
            .insert(a.into(), agent(AgentState::Done, t0, "/w/gone/src", 0, 0));
        s.agents.get_mut(a).unwrap().session = "up1".into();
        let due = |s: &State, h| !orphan_asks(s, "h", t0 + Duration::hours(h)).is_empty();
        assert!(!due(&s, 90), "a worker holds it");
        s.apply(&at(
            80,
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: None,
                session: None,
            }),
        ));
        assert_eq!(
            s.worktrees["h:/w/gone"].orphaned,
            Some(t0 + Duration::hours(80))
        );
        assert!(!due(&s, 100), "20 h agentless, though unchanged for 100 h");
        // New data (one more commit) keeps the clock.
        s.apply(&at(
            90,
            Known::WorktreeState(WorktreeState { unpushed: 4, ..w }),
        ));
        assert!(!due(&s, 103));
        assert!(due(&s, 105), "a day after its worker went down");
        // #477: a worker seen in the tree again restarts the clock there; leaving it without a
        // down leaves it counting from that last sight, not from the tree's old `since`.
        let b = "agent:h/s/b";
        s.agents
            .insert(b.into(), agent(AgentState::Working, t0, "/elsewhere", 0, 0));
        let usage = |cwd: &str| {
            Known::AgentUsage(crate::event::AgentUsage {
                agent: b.into(),
                rss_kb: None,
                cpu_pct: None,
                procs: None,
                cwd: Some(cwd.into()),
                session: None,
                context_tokens: None,
                context_session: None,
                behind: None,
            })
        };
        // First seen elsewhere: the tree is not its home.
        s.apply(&at(103, usage("/elsewhere")));
        s.apply(&at(
            104,
            Known::AgentUsage(crate::event::AgentUsage {
                agent: b.into(),
                rss_kb: None,
                cpu_pct: None,
                procs: None,
                cwd: Some("/w/gone/src".into()),
                session: None,
                context_tokens: None,
                context_session: None,
                behind: None,
            }),
        ));
        assert_eq!(
            s.worktrees["h:/w/gone"].orphaned,
            Some(t0 + Duration::hours(104))
        );
        assert!(!due(&s, 129), "a worker holds it");
        // It leaves without a down: the clock counts from its last sight in the tree.
        s.apply(&at(
            105,
            Known::AgentUsage(crate::event::AgentUsage {
                agent: b.into(),
                rss_kb: None,
                cpu_pct: None,
                procs: None,
                cwd: Some("/w/other".into()),
                session: None,
                context_tokens: None,
                context_session: None,
                behind: None,
            }),
        ));
        assert_eq!(
            s.worktrees["h:/w/gone"].orphaned,
            Some(t0 + Duration::hours(104))
        );
        assert!(!due(&s, 127), "a day from the last sight, not from since");
        assert!(due(&s, 129));
    }

    #[test]
    fn an_extra_worktree_left_by_a_down_agent_of_any_host_is_forgotten_with_its_size() {
        let now = Utc::now();
        let d = tempfile::tempdir().unwrap();
        let mut s = State::default();
        // dv-1 ran on another host and ran its gates here over ssh (the cause of #361's
        // surviving `<cache>/<name>-gates`): no spawn on this host names it.
        let mut sp = successful_cache_spawn("agent:mac/s/dv-1", now);
        sp.request.host = "mac".into();
        s.spawns.insert("a".into(), sp);
        s.spawns
            .insert("b".into(), successful_cache_spawn("agent:h/s/dv-2", now));
        s.agents.insert(
            "agent:h/s/dv-2".into(),
            agent(AgentState::Working, now, "/w/dv-2", 0, 0),
        );
        for (dir, bytes) in [("co-check-dv-1", 2usize << 20), ("dv-2-check", 1 << 20)] {
            let p = d.path().join(dir);
            std::fs::create_dir(&p).unwrap();
            std::fs::write(p.join("x"), vec![0u8; bytes]).unwrap();
            let mut w = tree("/x", &[], 0, 0, now);
            w.state.path = p.to_string_lossy().into_owned();
            s.worktrees.insert(worktree_key("h", &w.state.path), w);
        }
        let f = extra_findings(&s, "h");
        let gone = d.path().join("co-check-dv-1");
        assert_eq!(
            kinds(&f),
            [("forgotten", format!("h:{}", gone.display()).as_str())],
            "only the down agent's tree: {f:#?}"
        );
        assert!(
            f[0].detail
                .starts_with("2 MB, agent:mac/s/dv-1's own worktree; agent down"),
            "{f:#?}"
        );
        assert!(extra_findings(&s, "mac").is_empty(), "another host's trees");
        // A main checkout whose name looks like one is somebody's own.
        let main = d.path().join("dv-1-main");
        std::fs::create_dir(&main).unwrap();
        let mut w = tree("/x", &[], 0, 0, now);
        w.state.path = main.to_string_lossy().into_owned();
        w.state.repo = w.state.path.clone();
        s.worktrees.insert(worktree_key("h", &w.state.path), w);
        assert_eq!(extra_findings(&s, "h").len(), 1, "not the main checkout");
        // A respawn of dv-1 in flight reuses its trees: not forgotten.
        let mut again = successful_cache_spawn("agent:mac/s/dv-1", now);
        again.request.host = "mac".into();
        again.set_result_for_test(None);
        s.spawns.insert("c".into(), again);
        assert!(extra_findings(&s, "h").is_empty(), "respawning");
    }

    #[test]
    fn an_ownerless_finding_leaves_out_the_owned_and_names_processes_and_a_likely_maker() {
        let now = Utc::now();
        let d = tempfile::tempdir().unwrap();
        let mut s = State::default();
        let path = |dir: &str| d.path().join(dir).to_string_lossy().into_owned();
        for dir in ["main", "occupied", "spawned", "busy", "shots-dv-1"] {
            let p = d.path().join(dir);
            std::fs::create_dir_all(p.join(".git")).unwrap();
            let mut w = tree("/x", &[], 0, 0, now);
            w.state.path = path(dir);
            if dir == "main" {
                w.state.repo = path(dir);
            }
            s.worktrees.insert(worktree_key("h", &w.state.path), w);
        }
        s.agents.insert(
            "agent:h/s/in-1".into(),
            agent(AgentState::Working, now, &path("occupied"), 0, 0),
        );
        let mut spawn = successful_cache_spawn("agent:h/s/dv-2", now);
        spawn.set_result_for_test(Some(crate::event::SpawnResult {
            branch: None,
            agent: "agent:h/s/dv-2".into(),
            ok: true,
            pane: None,
            worktree: Some(path("spawned")),
            error: None,
            model: None,
        }));
        s.spawns.insert("a".into(), spawn);
        s.spawns
            .insert("b".into(), successful_cache_spawn("agent:h/s/dv-1", now));
        s.worktree_procs.insert(
            worktree_key("h", &path("busy")),
            crate::state::Procs {
                procs: crate::event::WorktreeProcs {
                    host: "h".into(),
                    path: path("busy"),
                    procs: 1,
                    rss_kb: 1024,
                    cpu_pct: 1,
                    names: vec!["bun".into()],
                    pids: vec![42],
                    orphaned: false,
                    read_at: None,
                },
                ts: now,
            },
        );
        let f = ownerless_findings(&s, "h", &Ok(Vec::new()));
        let named: Vec<&str> = f.iter().map(|f| &f.subject[..]).collect();
        let want = [
            format!("h:{}", path("busy")),
            format!("h:{}", path("shots-dv-1")),
        ];
        assert_eq!(
            named, want,
            "no main checkout, agent's or spawn's tree: {f:#?}"
        );
        assert!(f[0].detail.ends_with("holds: running bun"), "{f:#?}");
        assert!(
            f[1].detail
                .ends_with("; likely maker by its name: agent:h/s/dv-1"),
            "{f:#?}"
        );
    }

    #[test]
    fn a_tree_nobody_owns_is_named_with_its_size_and_what_holds_it() {
        let now = Utc::now();
        let d = tempfile::tempdir().unwrap();
        let mut s = State::default();
        for (dir, unpushed, dirty) in [("kept", 2, 1), ("free", 0, 0), ("marked", 0, 0)] {
            let p = d.path().join(dir);
            let gd = d.path().join(format!("{dir}.git"));
            std::fs::create_dir_all(&p).unwrap();
            std::fs::create_dir_all(&gd).unwrap();
            std::fs::write(p.join(".git"), format!("gitdir: {}", gd.display())).unwrap();
            std::fs::write(p.join("x"), vec![0u8; 2 << 20]).unwrap();
            if dir == "marked" {
                std::fs::write(gd.join(crate::scan::SPAWN_MARK), "agent:h/s/dv-1").unwrap();
            }
            let mut w = tree("/x", &[], unpushed, dirty, now);
            w.state.path = p.to_string_lossy().into_owned();
            s.worktrees.insert(worktree_key("h", &w.state.path), w);
        }
        let f = ownerless_findings(&s, "h", &Ok(Vec::new()));
        let detail = |dir: &str| {
            let path = d.path().join(dir);
            let subject = format!("h:{}", path.display());
            f.iter()
                .find(|f| f.subject == subject)
                .map(|f| &f.detail[..])
        };
        assert_eq!(
            detail("kept"),
            Some("no owner, 2 MB; holds: 2 unpushed commits, 1 uncommitted files")
        );
        assert_eq!(
            detail("free"),
            Some("no owner, 2 MB; holds: nothing unsaved, no process")
        );
        assert_eq!(detail("marked"), None, "its mark names its owner");
        std::fs::write(d.path().join("free.git/locked"), "mine").unwrap();
        let f = ownerless_findings(&s, "h", &Ok(Vec::new()));
        assert!(
            f.iter()
                .any(|f| f.detail.ends_with("no process; locked: mine")),
            "{f:#?}"
        );
        // #3100: what its cleanup put back before the removal refused.
        let record = d.path().join("free.git/agent-fleet-put-back.json");
        let (tip, held) = ("a".repeat(40), "b".repeat(40));
        let put = serde_json::json!({"tip": tip, "files": {"src/a": held}});
        std::fs::write(&record, put.to_string()).unwrap();
        let f = ownerless_findings(&s, "h", &Ok(Vec::new()));
        let said = format!("last commit {}", &tip[..12]);
        let file = format!("src/a (in {})", &held[..12]);
        assert!(
            (f.iter()).any(|f| f.detail.contains(&said) && f.detail.contains(&file)),
            "{f:#?}"
        );
        std::fs::remove_file(&record).unwrap();
        let reason = crate::treelock::reason("agent:h/two/a");
        std::fs::write(d.path().join("free.git/locked"), reason).unwrap();
        for (others, said) in [
            (Ok(Vec::new()), "for agent:h/two/a, which is not up"),
            (Err(anyhow::anyhow!("not listed")), "for agent:h/two/a"),
        ] {
            let f = ownerless_findings(&s, "h", &others);
            assert!(f.iter().any(|f| f.detail.ends_with(said)), "{f:#?}");
        }
        assert!(
            ownerless_findings(&s, "mac", &Ok(Vec::new())).is_empty(),
            "another host's"
        );
    }

    #[test]
    fn a_compact_named_tmp_tree_of_a_second_clone_is_forgotten() {
        let now = Utc::now();
        let d = tempfile::tempdir().unwrap();
        let mut s = State::default();
        let mut sp = successful_cache_spawn("agent:mac/s/dv-1050", now);
        sp.request.host = "mac".into();
        s.spawns.insert("a".into(), sp);
        let p = d.path().join("dv1050-check-1a2b3c4d");
        std::fs::create_dir(&p).unwrap();
        let mut w = tree("/x", &[], 0, 0, now);
        w.state.path = p.to_string_lossy().into_owned();
        w.state.repo = "/elsewhere/second-clone".into();
        s.worktrees.insert(worktree_key("h", &w.state.path), w);
        let f = extra_findings(&s, "h");
        assert_eq!(f.len(), 1, "{f:#?}");
        assert!(
            f[0].detail
                .contains("agent:mac/s/dv-1050's own worktree; agent down"),
            "{f:#?}"
        );
    }

    #[tokio::test]
    async fn cache_apply_removes_a_down_agents_dirs_and_leaves_a_live_agents() {
        let now = Utc::now();
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for dir in ["dv-1-shots", "dv-2-book"] {
            std::fs::create_dir(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("x"), vec![0u8; 1024]).unwrap();
        }
        let mut s = State::default();
        s.spawns
            .insert("a".into(), successful_cache_spawn("agent:h/s/dv-1", now));
        s.spawns
            .insert("b".into(), successful_cache_spawn("agent:h/s/dv-2", now));
        s.agents.insert(
            "agent:h/s/dv-2".into(),
            agent(AgentState::Working, now, "/w/dv-2", 0, 0),
        );

        let f = cache_apply(&s, "h", root).await;
        assert!(
            !root.join("dv-1-shots").exists(),
            "down agent's cache removed"
        );
        assert!(root.join("dv-2-book").exists(), "live agent's cache stays");
        assert!(f.iter().any(|x| x.detail.contains("; removed")), "{f:#?}");
    }

    #[tokio::test]
    async fn an_unreadable_cache_root_is_a_finding_not_a_clean_bill() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&root).is_err(); // false as root: modes are ignored
        let s = State::default();
        let f = cache_findings(&s, "h", &root);
        let apply = cache_apply(&s, "h", &root).await;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        if unreadable {
            for f in [f, apply] {
                assert_eq!(f.len(), 1);
                assert!(f[0].detail.contains("could not read"), "{}", f[0].detail);
            }
        }
    }

    #[tokio::test]
    async fn cache_apply_leaves_a_cache_whose_agent_is_being_respawned() {
        let now = Utc::now();
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::create_dir(root.join("dv-3-shots")).unwrap();
        let mut s = State::default();
        s.spawns
            .insert("a".into(), successful_cache_spawn("agent:h/s/dv-3", now));
        let mut again = successful_cache_spawn("agent:h/s/dv-3", now);
        again.set_result_for_test(None);
        s.spawns.insert("b".into(), again);
        assert!(cache_findings(&s, "h", root).is_empty());
        assert!(cache_apply(&s, "h", root).await.is_empty());
        assert!(root.join("dv-3-shots").exists(), "the respawn reuses it");
    }

    fn kinds(f: &[Finding]) -> Vec<(&str, &str)> {
        f.iter().map(|f| (f.kind, f.subject.as_str())).collect()
    }

    #[test]
    fn a_failed_or_unanswered_update_is_a_finding_until_a_later_one_succeeds() {
        use crate::state::HostUpdate;
        let now = Utc::now();
        let ans = |ok: bool, error: Option<&str>| {
            let r = if ok {
                HostUpdate::Updated {
                    commit: Some("abc1234".into()),
                }
            } else {
                HostUpdate::Failed {
                    commit: None,
                    error: Some(error.unwrap_or("no").to_string()),
                }
            };
            ("mac".to_string(), r)
        };
        let up = |mins: i64,
                  host: Option<&str>,
                  results: Vec<(String, HostUpdate)>|
         -> crate::state::Update {
            crate::state::Update {
                by: "host:ops".into(),
                since: now - Duration::minutes(mins),
                host: host.map(String::from),
                target: None,
                results: results.into_iter().collect(),
            }
        };
        let mut s = State::default();
        s.hosts.insert(
            "mac".into(),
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
                commit: None,
                behind_since: None,
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: None,
                programs: Vec::new(),
            },
        );
        s.updates.insert(
            "a".into(),
            up(
                30,
                None,
                vec![ans(false, Some("a clone with uncommitted changes"))],
            ),
        );
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("update", "host:mac")], "{f:#?}");
        assert!(
            f[0].detail.contains("failed: a clone with uncommitted"),
            "{}",
            f[0].detail
        );
        // A later success clears it.
        s.updates
            .insert("b".into(), up(5, None, vec![ans(true, None)]));
        assert!(findings(&s, now).is_empty());
        // No seat in the heavy queue: said once such tries have gone on for an hour, with why.
        let no_seat = format!("{} in 20 min: less busy", crate::update::NO_SEAT);
        let try_at = |mins| up(mins, Some("mac"), vec![ans(false, Some(&no_seat))]);
        s.updates.clear();
        s.updates.insert("new".into(), try_at(5));
        s.updates.insert("mid".into(), try_at(30));
        assert!(findings(&s, now).is_empty(), "half an hour");
        s.updates.insert("old".into(), try_at(65));
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("update", "host:mac")], "{f:#?}");
        assert!(f[0].detail.contains("less busy"), "{f:#?}");
        assert!(f[0].detail.contains("asked 1h"), "{f:#?}");
        // A check that was not made reads the same way, in `gh`'s own words.
        let unchecked = format!(
            "{}: gh could not check: mkdir /h/.cache: permission denied",
            crate::update::NOT_FETCHED
        );
        let unmade = |mins| up(mins, Some("mac"), vec![ans(false, Some(&unchecked))]);
        s.updates.clear();
        s.updates.insert("new".into(), unmade(5));
        assert!(findings(&s, now).is_empty(), "once");
        s.updates.insert("old".into(), unmade(65));
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("update", "host:mac")], "{f:#?}");
        assert!(f[0].detail.contains("permission denied"), "{f:#?}");
        // So does a host with nothing proved to take.
        let held = format!(
            "{} abc has passed the Linux checks yet",
            crate::update::HELD
        );
        let waits = |mins| up(mins, Some("mac"), vec![ans(false, Some(&held))]);
        s.updates.clear();
        s.updates.insert("new".into(), waits(5));
        assert!(findings(&s, now).is_empty(), "once");
        s.updates.insert("old".into(), waits(65));
        assert_eq!(kinds(&findings(&s, now)), vec![("update", "host:mac")]);
        // Behind every job by design: said only after half a day without a quiet moment.
        let quiet = format!("{} in 20 min: a job ran", crate::update::NO_QUIET);
        let waited = |mins| up(mins, Some("mac"), vec![ans(false, Some(&quiet))]);
        s.updates.clear();
        for mins in (5..=11 * 60).step_by(25) {
            s.updates.insert(format!("t{mins:04}"), waited(mins));
        }
        assert!(findings(&s, now).is_empty(), "eleven hours");
        for mins in (11 * 60..=13 * 60).step_by(25) {
            s.updates.insert(format!("t{mins:04}"), waited(mins));
        }
        assert_eq!(kinds(&findings(&s, now)), vec![("update", "host:mac")]);
        // Never answered by a live host: a finding once old enough, not before.
        s.updates.clear();
        s.updates.insert("c".into(), up(3, Some("mac"), vec![]));
        assert!(findings(&s, now).is_empty(), "too soon");
        let late = UPDATE_UNANSWERED.num_minutes() + 5;
        s.updates.insert("c".into(), up(late, Some("mac"), vec![]));
        let f = findings(&s, now);
        assert!(f[0].detail.contains("not answered"), "{f:#?}");
        // Asked of another host, or an hour old: nothing.
        s.updates
            .insert("c".into(), up(late, Some("other"), vec![]));
        assert!(findings(&s, now).is_empty());
        let gone = UPDATE_FAILED.num_minutes() + 30;
        s.updates.insert("c".into(), up(gone, Some("mac"), vec![]));
        assert!(findings(&s, now).is_empty());
    }

    #[test]
    fn a_young_request_does_not_hide_an_older_failure_and_a_quiet_host_is_not_blamed() {
        use crate::state::HostUpdate;
        let now = Utc::now();
        let host = |ago_min: i64| crate::state::Host {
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
            commit: None,
            behind_since: None,
            held: None,
            renames: false,
            succeeds: false,
            gives: false,
            scanned_at: None,
            heavy_running: None,
            heavy: None,
            homebrew: false,
            ts: now - Duration::minutes(ago_min),
            started: None,
            programs: Vec::new(),
        };
        let up = |mins: i64, results: Vec<(String, HostUpdate)>| crate::state::Update {
            by: "host:ops".into(),
            since: now - Duration::minutes(mins),
            host: None,
            target: None,
            results: results.into_iter().collect(),
        };
        let failed = HostUpdate::Failed {
            commit: None,
            error: Some("boom".into()),
        };
        let mut s = State::default();
        s.hosts.insert("mac".into(), host(0));
        s.updates.insert(
            "old".into(),
            up(30, vec![("mac".to_string(), failed.clone())]),
        );
        s.updates.insert("new".into(), up(2, vec![]));
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("update", "host:mac")], "{f:#?}");
        assert!(f[0].detail.contains("failed: boom"), "{}", f[0].detail);
        // A host quiet for 10 min is down, not ignoring the request.
        s.updates.insert("new".into(), up(45, vec![]));
        s.hosts.insert("mac".into(), host(10));
        s.updates.remove("old");
        assert!(findings(&s, now).is_empty(), "stale host");
        // A request newer than the host's last health: it may not have seen it yet.
        s.hosts.insert("mac".into(), host(0));
        s.updates.insert("new".into(), up(-1, vec![]));
        assert!(findings(&s, now).is_empty());
        // A success with nothing before it.
        s.updates.insert(
            "ok".into(),
            up(
                5,
                vec![(
                    "mac".to_string(),
                    HostUpdate::Updated {
                        commit: Some("abc1234".into()),
                    },
                )],
            ),
        );
        assert!(findings(&s, now).is_empty());
    }

    #[test]
    fn the_unanswered_limit_is_above_the_longest_an_update_takes_to_answer() {
        use crate::update::{BUILD, LOCK_WAIT, SEAT_WAIT};
        let longest = LOCK_WAIT + SEAT_WAIT + LOCK_WAIT + BUILD;
        assert!(UPDATE_UNANSWERED > Duration::from_std(longest).unwrap());
        assert!(UPDATE_FAILED > UPDATE_UNANSWERED);
    }

    #[test]
    fn a_failure_stays_a_finding_while_the_host_runs_the_commit_it_failed_on() {
        use crate::state::HostUpdate;
        let now = Utc::now();
        let mut s = State::default();
        let host = |commit: &str| crate::state::Host {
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
            commit: Some(commit.into()),
            behind_since: None,
            held: None,
            renames: false,
            succeeds: false,
            gives: false,
            scanned_at: None,
            heavy_running: None,
            heavy: None,
            homebrew: false,
            ts: now,
            started: None,
            programs: Vec::new(),
        };
        let failed = HostUpdate::Failed {
            commit: Some("aaa".into()),
            error: Some("cargo install: boom".into()),
        };
        let up = crate::state::Update {
            by: "host:ops".into(),
            since: now - Duration::hours(5),
            host: None,
            target: None,
            results: [("mac".to_string(), failed.clone())].into(),
        };
        s.updates.insert("a".into(), up.clone());
        s.hosts.insert("mac".into(), host("aaa"));
        let f = findings(&s, now);
        assert_eq!(
            kinds(&f),
            vec![("update", "host:mac")],
            "5 h on, still on aaa: {f:#?}"
        );
        // It moved on to another commit: the failure is history.
        s.hosts.insert("mac".into(), host("bbb"));
        assert!(findings(&s, now).is_empty());
        // An older host's failure names no commit: the time limit applies.
        s.hosts.insert("mac".into(), host("aaa"));
        let mut old = up;
        old.results.insert(
            "mac".to_string(),
            HostUpdate::Failed {
                commit: None,
                error: Some("cargo install: boom".into()),
            },
        );
        s.updates.insert("a".into(), old);
        assert!(findings(&s, now).is_empty());
    }

    #[test]
    fn a_later_success_clears_a_retained_failure_and_the_unanswered_limit_has_its_edges() {
        use crate::state::HostUpdate;
        let now = Utc::now();
        let mut s = State::default();
        s.hosts.insert(
            "mac".into(),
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
                commit: Some("aaa".into()),
                behind_since: None,
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: Some(now - Duration::minutes(5)),
                programs: Vec::new(),
            },
        );
        let result = |ok: bool, commit: &str| {
            let r = if ok {
                HostUpdate::Updated {
                    commit: Some(commit.into()),
                }
            } else {
                HostUpdate::Failed {
                    commit: Some(commit.into()),
                    error: Some("no".into()),
                }
            };
            ("mac".to_string(), r)
        };
        let up = |mins: i64, results: Vec<(String, HostUpdate)>| crate::state::Update {
            by: "host:ops".into(),
            since: now - Duration::minutes(mins),
            host: None,
            target: None,
            results: results.into_iter().collect(),
        };
        s.updates
            .insert("old".into(), up(500, vec![result(false, "aaa")]));
        assert_eq!(findings(&s, now).len(), 1, "retained");
        s.updates
            .insert("new".into(), up(100, vec![result(true, "aaa")]));
        assert!(findings(&s, now).is_empty(), "a later success clears it");
        // Unanswered: quiet up to the limit, a finding after it. The host started after the
        // request, so the request (newer than its start) is not the "ignored" kind.
        s.updates.clear();
        s.hosts.get_mut("mac").unwrap().started = Some(now - Duration::minutes(600));
        s.updates.insert("r".into(), up(115, vec![]));
        assert!(
            findings(&s, now).is_empty(),
            "115 min: a build can still be waiting"
        );
        s.updates.insert("r".into(), up(130, vec![]));
        assert_eq!(findings(&s, now).len(), 1);
        // Exactly the request limit at host start: ignored; a minute less: not.
        s.hosts.get_mut("mac").unwrap().started = Some(now - Duration::minutes(114));
        s.updates.insert("r".into(), up(130, vec![]));
        assert!(findings(&s, now).is_empty(), "stale (16 min) at start");
        s.hosts.get_mut("mac").unwrap().started = Some(now - Duration::minutes(115));
        assert_eq!(
            findings(&s, now).len(),
            1,
            "15 min old at start: within the slack"
        );
        // A stale request that the host did answer still reports its result.
        s.hosts.get_mut("mac").unwrap().started = Some(now - Duration::minutes(115));
        s.updates
            .insert("r".into(), up(130, vec![result(false, "aaa")]));
        assert_eq!(findings(&s, now).len(), 1);
    }

    #[test]
    fn a_retained_failure_ends_when_its_host_has_not_reported_for_a_day() {
        use crate::state::HostUpdate;
        let now = Utc::now();
        let mut s = State::default();
        let host = |reported_ago: Duration| crate::state::Host {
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
            commit: Some("aaa".into()),
            behind_since: None,
            held: None,
            renames: false,
            succeeds: false,
            gives: false,
            scanned_at: None,
            heavy_running: None,
            heavy: None,
            homebrew: false,
            ts: now - reported_ago,
            started: None,
            programs: Vec::new(),
        };
        s.updates.insert(
            "a".into(),
            crate::state::Update {
                by: "host:ops".into(),
                since: now - Duration::hours(30),
                host: None,
                target: None,
                results: [(
                    "mac".to_string(),
                    HostUpdate::Failed {
                        commit: Some("aaa".into()),
                        error: Some("boom".into()),
                    },
                )]
                .into(),
            },
        );
        s.hosts.insert("mac".into(), host(Duration::hours(2)));
        assert_eq!(
            findings(&s, now).len(),
            1,
            "reported 2 h ago: still failing"
        );
        s.hosts.insert(
            "mac".into(),
            host(UPDATE_HOST_RECENT - Duration::minutes(1)),
        );
        assert_eq!(findings(&s, now).len(), 1, "just inside the day");
        s.hosts.insert("mac".into(), host(UPDATE_HOST_RECENT));
        assert!(findings(&s, now).is_empty(), "a day exactly: gone");
        s.hosts.insert("mac".into(), host(Duration::hours(25)));
        assert!(
            findings(&s, now).is_empty(),
            "silent for a day: gone, not failing"
        );
    }

    #[test]
    fn a_request_older_than_the_limit_when_the_host_started_was_ignored_not_unanswered() {
        let now = Utc::now();
        let mut s = State::default();
        let host = |started_min_ago: i64| crate::state::Host {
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
            commit: None,
            behind_since: None,
            held: None,
            renames: false,
            succeeds: false,
            gives: false,
            scanned_at: None,
            heavy_running: None,
            heavy: None,
            homebrew: false,
            ts: now,
            started: Some(now - Duration::minutes(started_min_ago)),
            programs: Vec::new(),
        };
        s.updates.insert(
            "r".into(),
            crate::state::Update {
                by: "host:ops".into(),
                since: now - Duration::minutes(140),
                host: None,
                target: None,
                results: Default::default(),
            },
        );
        // Started 110 min ago: the request was 30 min old then, past the limit: ignored.
        s.hosts.insert("mac".into(), host(110));
        assert!(findings(&s, now).is_empty());
        // Started 130 min ago: it was 10 min old, fresh: the host should have answered.
        s.hosts.insert("mac".into(), host(130));
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("update", "host:mac")], "{f:#?}");
    }

    #[test]
    fn a_file_that_many_worktrees_change_makes_no_pair() {
        let now = Utc::now();
        let mut s = State::default();
        for i in 0..MANY_BRANCHES {
            let own: &str = if i < 2 { "src/x.rs" } else { "src/y.rs" };
            let cwd = format!("/w/{i}");
            let files: &[&str] = if i < 3 { &["MAP.md", own] } else { &["MAP.md"] };
            let w = tree(&cwd, files, 0, 0, now);
            s.worktrees.insert(worktree_key("h", &w.state.path), w);
            s.agents.insert(
                format!("agent:h/s/{i}"),
                agent(AgentState::Working, now, &cwd, 0, 1),
            );
        }
        let pairs: Vec<_> = findings(&s, now)
            .into_iter()
            .filter(|f| f.kind == "duplicate")
            .map(|f| f.subject)
            .collect();
        assert_eq!(pairs, ["h:/w/0 + h:/w/1"]);
        assert_eq!(shared_files(&s), [("src/x.rs".to_string(), 2)]);
    }

    #[test]
    fn each_kind_of_trouble_is_found() {
        let now = Utc::now();
        let h = |n| now - Duration::hours(n);
        let mut s = State::default();
        let mut add_tree = |w: Worktree| {
            s.worktrees.insert(worktree_key("h", &w.state.path), w);
        };
        add_tree(tree("/w/a", &["src/x.ts", "bun.lock"], 0, 0, h(2)));
        add_tree(tree("/w/b", &["src/x.ts", "bun.lock"], 0, 0, h(0)));
        add_tree(tree("/w/old", &[], 2, 1, h(5)));
        add_tree(tree("/w/clutter", &[], 0, 0, h(24 * 4)));
        add_tree(tree("/w/late", &[], 3, 0, h(2)));
        s.agents.insert(
            "agent:h/s/hung".into(),
            agent(AgentState::Working, h(1), "/w/a/src", 0, 1024),
        );
        s.agents.insert(
            "agent:h/s/busy".into(),
            agent(AgentState::Working, h(1), "/w/b", 250, 5 * 1024 * 1024),
        );
        s.agents.insert(
            "agent:h/s/idle".into(),
            agent(AgentState::Idle, h(3), "/w/late", 0, 1024),
        );
        proc_hung(&mut s, "agent:h/s/hung", 78, now);
        let f = findings(&s, now);
        let k = kinds(&f);
        assert!(k.contains(&("hung", "agent:h/s/hung")), "{f:#?}");
        assert!(
            !k.contains(&("hung", "agent:h/s/busy")),
            "its worktree just changed"
        );
        assert!(k.contains(&("heavy", "agent:h/s/busy")));
        assert!(k.contains(&("stale", "agent:h/s/idle")));
        assert!(k.contains(&("duplicate", "h:/w/a + h:/w/b")));
        let dup = f.iter().find(|f| f.kind == "duplicate").unwrap();
        assert!(!dup.detail.contains("bun.lock"), "{}", dup.detail);
        assert!(k.contains(&("forgotten", "h:/w/old")));
        assert!(k.contains(&("forgotten", "h:/w/clutter")));
        assert!(k.contains(&("unpushed", "h:/w/late")));
        // the agent-level hung and the process-level hung it needs
        assert_eq!(f.len(), 8, "{f:#?}");
    }

    #[test]
    fn the_heavy_limit_is_the_machines_when_it_sets_one() {
        let now = Utc::now();
        let mut s = State::default();
        // 5 GB at 250% CPU is heavy by default; 5 GB at 250% is under a 6 GB / 300% limit.
        s.agents.insert(
            "agent:h/s/busy".into(),
            agent(AgentState::Working, now, "/w/b", 250, 5 * 1024 * 1024),
        );
        let heavy = |l| {
            findings_with(&s, now, l)
                .iter()
                .any(|f| f.kind == "heavy" && f.subject == "agent:h/s/busy")
        };
        assert!(heavy(HeavyLimits::default()));

        assert!(!heavy(HeavyLimits {
            rss_kb: 6 * 1024 * 1024,
            cpu_pct: 300,
            ..HeavyLimits::default()
        }));
        assert!(heavy(HeavyLimits {
            rss_kb: 6 * 1024 * 1024,
            cpu_pct: 250,
            ..HeavyLimits::default()
        }));
    }

    #[test]
    fn a_host_over_the_swap_limit_is_a_finding_naming_the_top_holders() {
        let now = Utc::now();
        let mut s = State::default();
        let mut x = agent(AgentState::Working, now, "/w/x", 0, 3 * 1024 * 1024);
        x.host = "h".into();
        s.agents.insert("agent:h/s/x".into(), x);
        s.hosts.insert(
            "h".into(),
            serde_json::from_value(serde_json::json!({
                "disk_free": 0, "disk_total": 0, "agents": 1, "ts": now,
                "machine": {"load1": 0.0, "load5": 0.0, "load15": 0.0, "cores": 1,
                    "memory_used": 0, "memory_total": 0,
                    "swap_used": 3_000_000_000u64, "swap_total": 8_000_000_000u64},
            }))
            .unwrap(),
        );
        let swap = |l| {
            findings_with(&s, now, l)
                .into_iter()
                .find(|f| f.kind == "swap")
        };
        assert!(swap(HeavyLimits::default()).is_none(), "off unless set");
        let over = HeavyLimits {
            swap_used: Some(2_000_000_000),
            ..HeavyLimits::default()
        };
        let f = swap(over).unwrap();
        assert_eq!(f.subject, "h");
        assert!(
            f.detail.ends_with("top holders: agent:h/s/x 3.0 GB"),
            "{}",
            f.detail
        );
        let under = HeavyLimits {
            swap_used: Some(4_000_000_000),
            ..HeavyLimits::default()
        };
        assert!(swap(under).is_none());
    }

    #[test]
    fn a_heavy_finding_names_the_hosts_top_three_holders() {
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/busy".into(),
            agent(AgentState::Working, now, "/w/b", 250, 5 * 1024 * 1024),
        );
        for (id, gb) in [("a", 3u64), ("b", 1), ("c", 2), ("d", 1)] {
            let mut x = agent(AgentState::Working, now, "/w/x", 0, gb * 1024 * 1024);
            x.host = "h".into();
            s.agents.insert(format!("agent:h/s/{id}"), x);
        }
        s.agents.get_mut("agent:h/s/busy").unwrap().host = "h".into();
        let f = findings_with(&s, now, HeavyLimits::default());
        let d = &f
            .iter()
            .find(|f| f.kind == "heavy" && f.subject == "agent:h/s/busy")
            .unwrap()
            .detail;
        assert!(
            d.ends_with(
                "top holders on h: agent:h/s/busy 5.0 GB, agent:h/s/a 3.0 GB, agent:h/s/c 2.0 GB"
            ),
            "{d}"
        );
    }

    #[test]
    fn an_idle_agents_unanswered_ask_is_a_finding() {
        let mut s = State::default();
        let a = "agent:h/s/a";
        s.agents.insert(
            a.into(),
            crate::state::Agent {
                bg_job: false,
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
        s.waiting.insert(
            a.into(),
            crate::state::Waiting {
                id: "m".into(),
                to: "agent:h/s/lead".into(),
                kind: "BLOCKED".into(),
                text: "which way?".into(),
                since: Utc::now() - chrono::Duration::minutes(30),
                rung: true,
            },
        );
        let f = findings(&s, Utc::now());
        assert!(
            f.iter().any(|f| f.kind == "unanswered"
                && f.subject == a
                && f.detail.contains("which way?")),
            "{f:?}"
        );
    }

    /// #602: a tombstone vetoes only its own attempt; a group record with no `read_at` gets
    /// no kill line, as `killable` and `kill` drop it.
    #[test]
    fn a_tombstone_vetoes_only_its_attempt_and_no_read_at_no_kill_line() {
        use crate::event::WorktreeProcs;
        use crate::state::Procs;
        let now = Utc::now();
        let t0 = now - Duration::hours(3);
        let mut s = State::default();
        s.insert_test_tombstone("h", 41, Some(t0), now);
        // Written at `now`: a start after it is a newer process; the tombstone's own start and
        // a stepped-clock near start are not, nor is a tombstone with no recorded start.
        let live = |l| legacy_proof_permits(&s, "h", 41, l, now);
        assert!(live(Some(now + Duration::seconds(1))));
        assert!(!live(Some(t0 + Duration::seconds(1))));
        assert!(!live(Some(t0)));
        s.insert_test_tombstone("h", 44, None, now);
        assert!(!legacy_proof_permits(
            &s,
            "h",
            44,
            Some(now + Duration::hours(1)),
            now
        ));
        assert!(!legacy_proof_permits(&s, "h", 41, None, now));
        s.worktree_procs.insert(
            worktree_key("h", "/w/gone"),
            Procs {
                procs: WorktreeProcs {
                    host: "h".into(),
                    path: "/w/gone".into(),
                    procs: 1,
                    rss_kb: 1024,
                    cpu_pct: 1,
                    names: vec!["bun".into()],
                    pids: vec![42],
                    orphaned: true,
                    read_at: None,
                },
                ts: now,
            },
        );
        let f = findings(&s, now);
        assert!(!f[0].detail.contains("kill"), "{}", f[0].detail);
    }

    #[test]
    fn orphans_and_processes_in_forgotten_worktrees() {
        use crate::event::WorktreeProcs;
        use crate::state::Procs;
        let now = Utc::now();
        let mut s = State::default();
        s.worktrees.insert(
            worktree_key("h", "/w/old"),
            tree("/w/old", &[], 0, 0, now - Duration::days(5)),
        );
        let procs = |path: &str, orphaned| Procs {
            procs: WorktreeProcs {
                host: "h".into(),
                path: path.into(),
                procs: 2,
                rss_kb: 300 * 1024,
                cpu_pct: 1,
                names: vec!["bun".into(), "postgres".into()],
                pids: vec![41, 42],
                orphaned,
                read_at: Some(now),
            },
            ts: now,
        };
        s.worktree_procs
            .insert(worktree_key("h", "/w/old"), procs("/w/old", false));
        s.worktree_procs
            .insert(worktree_key("h", "/w/gone"), procs("/w/gone", true));
        let f = findings(&s, now);
        assert_eq!(
            kinds(&f),
            vec![("orphan", "h:/w/gone"), ("forgotten", "h:/w/old")]
        );
        assert!(f[0].detail.ends_with("kill 41 42"), "{}", f[0].detail);
        // Explicit proof state vetoes the legacy group proof in the kill line too:
        // a service-owned pid and a report-only stray are not advertised to `kill`.
        s.worktree_procs
            .get_mut(&worktree_key("h", "/w/gone"))
            .unwrap()
            .procs
            .pids
            .push(43);
        s.insert_test_service(crate::state::Service {
            host: "h".into(),
            pid: 41,
            unit: "example.service".into(),
            started: now,
            since: now,
        });
        s.insert_test_report_only_orphan(crate::state::Orphan {
            host: "h".into(),
            pid: 42,
            cwd: Some("/w/gone".into()),
            why: crate::scan::LIVE_WHY.into(),
            since: now,
            started: now,
        });
        s.insert_test_orphan(crate::state::Orphan {
            host: "h".into(),
            pid: 43,
            cwd: Some("/w/gone".into()),
            why: "worktree gone".into(),
            since: now,
            started: now,
        });
        let f = findings(&s, now);
        let orphan = f
            .iter()
            .find(|f| f.kind == "orphan" && f.subject == "h:/w/gone")
            .unwrap();
        assert!(orphan.detail.ends_with(": kill 43"), "{}", orphan.detail);
        let forgotten = f
            .iter()
            .find(|f| f.kind == "forgotten" && f.subject == "h:/w/old")
            .unwrap();
        assert!(
            forgotten
                .detail
                .contains("still runs 2 processes (bun, postgres), 300 MB"),
            "{}",
            forgotten.detail
        );
        assert!(
            !forgotten.detail.contains("remove it"),
            "stop what runs first: {}",
            forgotten.detail
        );
    }

    #[test]
    fn a_deleted_trees_record_holding_only_a_live_owners_pids_offers_no_kill() {
        // (#449): the host's publish filter dropped the live agent's detached job from
        // the orphaned group's pids and cleared `orphaned` — nothing in the record may
        // reach a kill line, `killable`, or `kill`'s `still_orphaned` proof.
        use crate::event::WorktreeProcs;
        use crate::state::Procs;
        let now = Utc::now();
        let mut s = State::default();
        let record = |path: &str, pids: Vec<u32>, orphaned: bool| Procs {
            procs: WorktreeProcs {
                host: "h".into(),
                path: path.into(),
                procs: pids.len() as u32,
                rss_kb: 1024,
                cpu_pct: 0,
                names: vec!["bun".into()],
                pids,
                orphaned,
                read_at: Some(now),
            },
            ts: now,
        };
        s.worktree_procs.insert(
            worktree_key("h", "/w/all-owned"),
            record("/w/all-owned", Vec::new(), false),
        );
        s.worktree_procs.insert(
            worktree_key("h", "/w/gone"),
            record("/w/gone", vec![41], true),
        );
        let f = findings(&s, now);
        assert!(
            f.iter().all(|x| x.subject != "h:/w/all-owned"),
            "no finding at all for the filtered-out group: {f:#?}"
        );
        assert_eq!(
            killable(&s, now, "h").keys().copied().collect::<Vec<_>>(),
            vec![41]
        );
    }

    #[test]
    fn a_group_pid_with_a_claim_or_scan_state_is_not_legacy_killable() {
        // The worktree group's pid list is legacy cwd-backed proof. Once the same key's
        // explicit proof state says report-only, kept or service, that state machine answer
        // wins and the legacy proof no longer permits a signal.
        use crate::event::WorktreeProcs;
        use crate::state::Procs;
        let now = Utc::now();
        let started = now - Duration::minutes(5);
        let mut s = State::default();
        s.worktree_procs.insert(
            worktree_key("h", "/w/gone"),
            Procs {
                procs: WorktreeProcs {
                    host: "h".into(),
                    path: "/w/gone".into(),
                    procs: 5,
                    rss_kb: 1024,
                    cpu_pct: 0,
                    names: vec!["server".into()],
                    pids: vec![41, 42, 43, 44, 45],
                    orphaned: true,
                    read_at: Some(now),
                },
                ts: now,
            },
        );
        s.insert_test_service(crate::state::Service {
            host: "h".into(),
            pid: 42,
            unit: "example.service".into(),
            started,
            since: now,
        });
        s.insert_test_report_only_orphan(crate::state::Orphan {
            host: "h".into(),
            pid: 43,
            cwd: Some("/w/live".into()),
            why: crate::scan::LIVE_WHY.into(),
            since: now,
            started,
        });
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 44,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "review server".into(),
            until: Some(now + Duration::hours(1)),
            started,
            cwd: None,
            since: now,
        });
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 45,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "finished review server".into(),
            until: Some(now - Duration::minutes(1)),
            started,
            cwd: None,
            since: now - Duration::minutes(2),
        });
        let found = killable(&s, now, "h");
        assert_eq!(
            found.keys().copied().collect::<Vec<_>>(),
            vec![41, 45],
            "only the pid with no contradicting proof state keeps legacy proof"
        );
        assert_eq!(
            found[&41].evidence_at,
            Some(now),
            "the conservative process-table read time is the legacy proof's attempt bound"
        );
        s.worktree_procs
            .get_mut(&worktree_key("h", "/w/gone"))
            .unwrap()
            .procs
            .read_at = None;
        assert!(
            killable(&s, now, "h").is_empty(),
            "legacy evidence from before read_at existed fails closed"
        );
    }

    #[test]
    fn a_cwdless_scan_proof_is_not_cwd_backed_but_a_group_proof_is() {
        let at = Utc::now();
        let orphan = crate::state::ProcProof {
            host: "h".into(),
            pid: 42,
            at,
            state: crate::proof::ProofState::Orphan(crate::proof::Orphan {
                host: "h".into(),
                pid: 42,
                cwd: None,
                why: "device gone".into(),
                since: at,
                started: at,
            }),
        };
        let scan = Killable {
            dir: None,
            scan_proof: Some(orphan),
            evidence_at: None,
        };
        assert!(proof_cwd_matches(&scan, None));
        let merged = Killable {
            dir: Some("/w/gone".into()),
            scan_proof: scan.scan_proof.clone(),
            evidence_at: Some(at),
        };
        assert!(
            proof_cwd_matches(&merged, Some("/elsewhere")),
            "the explicit proof's missing cwd, not the legacy group's directory, is its evidence"
        );
        let legacy = Killable {
            dir: Some("/w/gone".into()),
            scan_proof: None,
            evidence_at: Some(at),
        };
        assert!(proof_cwd_matches(&legacy, Some("/w/gone/server")));
        assert!(!proof_cwd_matches(&legacy, Some("/elsewhere")));
        assert!(
            !proof_cwd_matches(&legacy, None),
            "cwd-backed legacy proof cannot act where the live cwd is unreadable"
        );
    }

    fn leftover_state(agent_in_it: bool) -> (State, DateTime<Utc>) {
        use crate::event::WorktreeProcs;
        use crate::state::Procs;
        let now = Utc::now();
        let mut s = State::default();
        let key = worktree_key("h", "/w/fresh");
        let mut w = tree("/w/fresh", &[], 0, 0, now - Duration::hours(3));
        w.since = now - Duration::minutes(20);
        s.worktrees.insert(key.clone(), w);
        s.worktree_procs.insert(
            key,
            Procs {
                procs: WorktreeProcs {
                    host: "h".into(),
                    path: "/w/fresh".into(),
                    procs: 1,
                    rss_kb: 1024,
                    cpu_pct: 0,
                    names: vec!["server".into()],
                    pids: vec![77],
                    orphaned: false,
                    read_at: Some(now),
                },
                ts: now,
            },
        );
        if agent_in_it {
            s.agents.insert(
                "agent:h/s/a".into(),
                agent(AgentState::Working, now, "/w/fresh", 0, 1024),
            );
        }
        (s, now)
    }

    #[test]
    fn a_forgotten_trees_record_holding_only_a_live_owners_pids_offers_no_kill() {
        // (#449): a live agent's job can sit with its cwd in a tree no live agent
        // holds — a forgotten one. The host's publish filter drops it from the
        // group's pids before the record exists, so `killable` reads nothing for it;
        // only the genuinely unowned pid stays.
        let (mut s, now) = leftover_state(false);
        let p = s
            .worktree_procs
            .get_mut(&worktree_key("h", "/w/fresh"))
            .unwrap();
        // The record as the publish filter wrote it: pid 90 was a live agent's own
        // job and never reached the record — only the unowned 77 did.
        p.procs.pids = vec![77];
        p.procs.procs = 1;
        let k = killable(&s, now, "h");
        assert_eq!(k.keys().copied().collect::<Vec<_>>(), vec![77]);
        assert!(
            !k.contains_key(&90),
            "the live owner's pid was never published"
        );
    }

    #[test]
    fn a_clean_agentless_worktree_still_running_processes_is_found() {
        let (s, now) = leftover_state(false);
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("forgotten", "h:/w/fresh")], "{f:#?}");
        assert_eq!(
            killable(&s, now, "h")
                .get(&77)
                .and_then(|k| k.dir.as_deref()),
            Some("/w/fresh")
        );
        assert!(
            f[0].detail.contains("still runs 1 process"),
            "{}",
            f[0].detail
        );
        let (mut s, now) = leftover_state(false);
        s.worktrees.values_mut().for_each(|w| w.since = now);
        assert!(findings(&s, now).is_empty(), "inside the grace");
    }

    /// #1751: a macOS host that waits for CI's build differs from the Linux ones for an hour at a
    /// time, and is no finding until it says it is behind.
    #[test]
    fn a_host_waiting_for_a_published_build_is_no_finding_until_it_says_it_is_behind() {
        let now = Utc::now();
        let mut s = State::default();
        let host = |s: &mut State, name: &str, commit: Option<&str>, since: Option<i64>| {
            let h = crate::state::Host {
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
                commit: commit.map(str::to_string),
                behind_since: since.map(|m| now - Duration::minutes(m)),
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: None,
                programs: Vec::new(),
            };
            s.hosts.insert(name.into(), h);
        };
        host(&mut s, "linux", Some("2222222bbbb"), None);
        host(&mut s, "mac", Some("1111111aaaa"), None);
        assert!(findings(&s, now).is_empty(), "the ordinary wait");
        host(&mut s, "mac", Some("1111111aaaa"), Some(120));
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("build", "mac")], "{f:#?}");
        assert_eq!(
            f[0].detail,
            "runs 1111111, behind origin/main for 2h00m; linux 2222222 (agent-fleet self-update; a macOS host takes only a published build)"
        );
        // Why it did not take the last one; an answer since then that is no failure ends that.
        let answered = |s: &mut State, id: &str, ago: i64, result| {
            let u = crate::state::Update {
                by: "host:mac".into(),
                since: now - Duration::minutes(ago),
                host: Some("mac".into()),
                target: None,
                results: [("mac".to_string(), result)].into(),
            };
            s.updates.insert(id.into(), u);
        };
        let failed = crate::state::HostUpdate::Failed {
            commit: Some("1111111aaaa".into()),
            error: Some("the clone is on a branch: check main out".into()),
        };
        answered(&mut s, "old", 30, failed);
        let behind = |s: &State| {
            let f = findings(s, now);
            let build = f.into_iter().find(|f| f.kind == "build").unwrap();
            build.detail
        };
        assert!(
            behind(&s)
                .ends_with("; its last update failed: the clone is on a branch: check main out"),
            "{}",
            behind(&s)
        );
        let current = crate::state::HostUpdate::Current { commit: None };
        answered(&mut s, "new", 1, current);
        assert!(!behind(&s).contains("failed"), "{}", behind(&s));
        s.updates.clear();
        // A host that does not say what it runs can never be called behind.
        host(&mut s, "mac", None, None);
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("build", "mac")], "{f:#?}");
        assert_eq!(
            f[0].detail,
            "runs unknown; linux 2222222 (agent-fleet self-update)"
        );
    }

    #[test]
    fn hosts_running_different_builds_are_a_finding() {
        let now = Utc::now();
        let mut s = State::default();
        let host = |s: &mut State, name: &str, commit: Option<&str>, age: i64| {
            let h = crate::state::Host {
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
                commit: commit.map(str::to_string),
                behind_since: None,
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now - Duration::minutes(age),
                started: None,
                programs: Vec::new(),
            };
            s.hosts.insert(name.into(), h);
        };
        host(&mut s, "a", Some("1111111aaaa"), 0);
        host(&mut s, "b", Some("1111111aaaa"), 1);
        host(&mut s, "gone", Some("0000000"), 60);
        assert!(
            findings(&s, now).is_empty(),
            "a long-silent host is not compared"
        );
        // At exactly `HOST_LIVE` a host is live for every finding (#1541).
        let mut edge = s.clone();
        host(&mut edge, "edge", Some("2222222"), HOST_LIVE.num_minutes());
        let e = edge.hosts.get_mut("edge").unwrap();
        e.mux_down = Some("no answer".into());
        e.behind_since = Some(now - BEHIND);
        let f = findings(&edge, now);
        for kind in ["host", "build"] {
            assert!(kinds(&f).contains(&(kind, "edge")), "{kind}: {f:#?}");
        }
        host(&mut s, "c", None, 0);
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("build", "c")], "{f:#?}");
        assert_eq!(
            f[0].detail,
            "runs unknown; a 1111111, b 1111111 (agent-fleet self-update)"
        );
    }

    #[test]
    fn a_homebrew_host_on_another_build_is_told_brew_upgrade_and_not_self_update() {
        let now = Utc::now();
        let host = |commit: &str, homebrew: bool| {
            let body = serde_json::json!({
                "disk_free": 50_000_000_000u64, "disk_total": 100_000_000_000u64,
                "agents": 0, "commit": commit, "homebrew": homebrew, "ts": now,
            });
            serde_json::from_value::<crate::state::Host>(body).unwrap()
        };
        let detail = |brew: &str| {
            let mut s = State::default();
            s.hosts.insert("a".into(), host("1111111aaaa", false));
            s.hosts.insert("b".into(), host(brew, true));
            findings(&s, now)
                .iter()
                .filter(|f| f.kind == "build")
                .map(|f| format!("{}: {}", f.subject, f.detail))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            detail("2222222bbbb"),
            ["b: runs 2222222; a 1111111 (installed with Homebrew: `brew upgrade agent-fleet`)"]
        );
        assert_eq!(
            detail("1111111aaaa"),
            [""; 0],
            "the same build: nothing to say"
        );
    }

    #[test]
    fn a_fleet_on_one_commit_behind_origin_main_is_a_finding_and_one_on_main_is_not() {
        let now = Utc::now();
        let mut s = State::default();
        let host = |s: &mut State, name: &str, behind_min: Option<i64>| {
            let h = crate::state::Host {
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
                commit: Some("1111111aaaa".into()),
                behind_since: behind_min.map(|m| now - Duration::minutes(m)),
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: None,
                programs: Vec::new(),
            };
            s.hosts.insert(name.into(), h);
        };
        host(&mut s, "a", None);
        host(&mut s, "b", None);
        assert!(findings(&s, now).is_empty(), "on origin/main");
        host(&mut s, "a", Some(5));
        host(&mut s, "b", Some(4));
        assert!(findings(&s, now).is_empty(), "behind, the update has time");
        host(&mut s, "a", Some(40));
        host(&mut s, "b", Some(16));
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("build", "a"), ("build", "b")], "{f:#?}");
        assert_eq!(
            f[0].detail,
            "runs 1111111, behind origin/main for 40m (agent-fleet self-update; a macOS host takes only a published build)"
        );
        // #1468: held by a merge, it is said from 10 min on, and in place of that line.
        for name in ["a", "b"] {
            s.merges.insert(
                name.into(),
                crate::state::Merge {
                    request: crate::event::MergeRequested {
                        repo: "o/r".into(),
                        pr: 7,
                        sha: "abc1234".into(),
                        host: name.into(),
                        allow_pin_rewind: None,
                        skip_review: None,
                    },
                    by: "agent:h/s/me".into(),
                    project: "p".into(),
                    result: None,
                    run: Default::default(),
                    since: now,
                },
            );
        }
        host(&mut s, "b", Some(11));
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("build", "a"), ("build", "b")], "{f:#?}");
        let since = at(now, now - Duration::minutes(11));
        assert_eq!(
            f[1].detail,
            format!("update waits for a merge since {since}: runs 1111111, behind origin/main")
        );
    }

    #[test]
    fn only_the_coordinator_and_leads_are_past_a_limit() {
        let now = Utc::now();
        let mut s = State::default();
        for (name, level, tokens) in [
            ("root", Level::RootCoordinator, 160_000),
            ("lead", Level::DomainLead, 300_000),
            ("impl", Level::Implementer, 300_000),
        ] {
            let id = format!("agent:h/s/{name}");
            s.agents
                .insert(id.clone(), agent(AgentState::Working, now, "/w", 0, 1));
            let role = crate::state::Role {
                level,
                lead: None,
                domain: None,
                by: "agent:h/s/root".into(),
                since: now,
            };
            s.roles.insert(id.clone(), role);
            let size = crate::state::ContextSize {
                tokens,
                session: None,
                at: now,
            };
            s.context.insert(id, size);
        }
        let limit = |id: &str| match id.ends_with("root") {
            true => 150_000,
            false => 250_000,
        };
        let found = context_findings(&s, &limit);
        let named: Vec<&str> = found.iter().map(|f| f.subject.as_str()).collect();
        assert_eq!(named, ["agent:h/s/lead", "agent:h/s/root"]);
    }

    #[test]
    fn a_watch_notice_initially_goes_to_a_live_agent_alone() {
        let now = Utc::now();
        let role = |level: Level, lead: Option<&str>| crate::state::Role {
            level,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/root".into(),
            since: now,
        };
        let mut s = State::default();
        for id in ["agent:h/s/a", "agent:h/s/root"] {
            s.agents
                .insert(id.into(), agent(AgentState::Working, now, "/w/a", 0, 1));
        }
        s.roles
            .insert("agent:h/s/root".into(), role(Level::RootCoordinator, None));
        for (id, lead) in [
            ("agent:h/s/lead", Some("agent:h/s/root")),
            ("agent:h/s/a", Some("agent:h/s/lead")),
        ] {
            let level = if id.ends_with("lead") {
                Level::DomainLead
            } else {
                Level::Implementer
            };
            s.roles.insert(id.into(), role(level, lead));
        }
        let r = |s: &State, agent: Option<&str>| {
            crate::watch::notice_recipients(
                s,
                &[],
                agent,
                "ORPHAN",
                "h:30",
                now - Duration::minutes(1),
                now,
                None,
            )
        };
        assert_eq!(r(&s, Some("agent:h/s/a")), vec!["agent:h/s/a"]);
        // No declared lead and no spawn: the chain does not reach the root, so the pane is
        // outside the tree and the escalation hears at once.
        s.roles.get_mut("agent:h/s/a").unwrap().lead = None;
        assert_eq!(r(&s, Some("agent:h/s/a")), vec!["agent:h/s/root"]);
        assert_eq!(
            r(&s, None),
            vec!["agent:h/s/root"],
            "an orphan nobody claims"
        );
    }

    #[test]
    fn a_kept_process_gets_no_hung_kill_line() {
        let now = Utc::now();
        let with = |pid: u32| {
            let mut s = State::default();
            s.hung.insert(
                "h:30".into(),
                crate::event::ProcessHung {
                    host: "h".into(),
                    pid: 30,
                    pids: vec![30, 31],
                    agent: None,
                    command: None,
                    started: None,
                    evidence: None,
                    since: None,
                    checked: Some(now),
                    notice: None,
                },
            );
            s.insert_test_keep(crate::state::Kept {
                start: None,
                host: "h".into(),
                pid,
                agent: "agent:h/s/o-1".into(),
                by: "agent:h/s/o-1".into(),
                why: "long run".into(),
                until: Some(now + Duration::hours(1)),
                started: now,
                cwd: None,
                since: now,
            });
            findings(&s, now)
                .into_iter()
                .filter(|f| f.kind == "hung")
                .map(|f| f.detail)
                .collect::<Vec<_>>()
        };
        assert!(with(30).is_empty());
        assert!(with(31)[0].ends_with("agent-fleet kill 30"));
    }

    #[test]
    fn a_hung_process_is_a_finding_and_names_its_pids_for_kill() {
        let now = Utc::now();
        let mut s = State::default();
        s.hung.insert(
            "h:30".into(),
            crate::event::ProcessHung {
                host: "h".into(),
                pid: 30,
                pids: vec![30, 31],
                agent: Some("agent:h/s/o-1".into()),
                command: Some("bash scripts/e2e.sh".into()),
                started: Some(now - Duration::minutes(20)),
                evidence: Some("0% CPU, output not a file".into()),
                since: Some(now - Duration::minutes(4)),
                checked: Some(now - Duration::minutes(1)),
                notice: None,
            },
        );
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("hung", "h:30")], "{f:#?}");
        assert!(
            f[0].detail.contains("bash e2e.sh (pid 30")
                && f[0].detail.contains("o-1")
                && f[0].detail.contains("0% CPU")
                && f[0].detail.ends_with("agent-fleet kill 30 31"),
            "{}",
            f[0].detail
        );
        let k = hung_pids(&s, "h", now);
        assert_eq!(k.keys().copied().collect::<Vec<_>>(), vec![30, 31]);
        assert_eq!(k[&31], now - Duration::minutes(4));
        assert!(hung_pids(&s, "other", now).is_empty());
        assert!(
            hung_pids(&s, "h", now + HUNG_FRESH).is_empty(),
            "a report nobody re-checked is no proof"
        );
        assert!(
            killable(&s, now, "h").is_empty(),
            "a hung report is no orphan proof"
        );
    }

    #[test]
    fn a_foreign_group_is_one_info_line_and_no_hog() {
        let now = Utc::now();
        let mut s = State::default();
        s.hogs.insert(
            "h:200".into(),
            crate::state::Hog {
                group: crate::state::HogGroup {
                    host: "h".into(),
                    pgid: 200,
                    procs: 1,
                    pids: vec![200],
                    cpu_pct: Some(90),
                    chain: vec![],
                    started: None,
                    since: Some(now - Duration::minutes(16)),
                    foreign: true,
                },
                phase: crate::state::HogPhase::Hot,
                ts: now,
            },
        );
        let f = findings(&s, now);
        assert_eq!(f.iter().filter(|f| f.kind == "foreign").count(), 1);
        assert!(f.iter().all(|f| f.kind != "hog"), "no hog finding");
    }

    #[test]
    fn a_hog_is_a_finding_with_its_parent_chain_and_stop_status() {
        let now = Utc::now();
        let mut s = State::default();
        s.hogs.insert(
            "h:100".into(),
            crate::state::Hog {
                group: crate::state::HogGroup {
                    host: "h".into(),
                    pgid: 100,
                    procs: 2,
                    pids: vec![100, 101],
                    cpu_pct: Some(83),
                    chain: vec![
                        "launchd(1)".into(),
                        "bash(100)".into(),
                        "python(101)".into(),
                    ],
                    started: Some(now - Duration::minutes(30)),
                    since: Some(now - Duration::minutes(16)),
                    foreign: false,
                },
                phase: crate::state::HogPhase::Hot,
                ts: now,
            },
        );
        for pid in [100, 101] {
            s.insert_test_orphan(crate::state::Orphan {
                host: "h".into(),
                pid,
                cwd: Some("/w/gone".into()),
                why: "worktree gone".into(),
                since: now,
                started: now,
            });
        }
        let f = findings(&s, now);
        let hog = f.iter().find(|f| f.kind == "hog").expect("hog finding");
        assert_eq!(hog.subject, "h:100");
        assert!(
            hog.detail.contains("83% CPU over 2 processes")
                && hog.detail.contains("launchd(1) → bash(100) → python(101)")
                && hog.detail.contains("agent-fleet kill 100 101"),
            "{}",
            hog.detail
        );

        s.hogs.get_mut("h:100").unwrap().group.procs = 3;
        let f = findings(&s, now);
        let hog = f.iter().find(|f| f.kind == "hog").expect("hog finding");
        assert!(
            !hog.detail.contains("agent-fleet kill"),
            "a truncated member list cannot be a kill command: {}",
            hog.detail
        );
        s.hogs.get_mut("h:100").unwrap().group.procs = 2;

        s.make_test_orphan_report_only("h", 101);
        s.test_orphan_mut("h", 101).unwrap().why = crate::scan::LIVE_WHY.into();
        let f = findings(&s, now);
        let hog = f.iter().find(|f| f.kind == "hog").expect("hog finding");
        assert!(
            !hog.detail.contains("agent-fleet kill")
                && hog.detail.contains("no orphan proof: report only"),
            "a stray in a live worktree is no kill proof: {}",
            hog.detail
        );
        s.test_orphan_mut("h", 101).unwrap().why = "worktree gone".into();

        let h = s.hogs.get_mut("h:100").unwrap();
        h.group.cpu_pct = None;
        h.phase = crate::state::HogPhase::Stopped {
            how: "TERM 100, 101".into(),
            at: now - Duration::minutes(5),
        };
        let f = findings(&s, now);
        let hog = f
            .iter()
            .find(|f| f.kind == "hog")
            .expect("stopped hog finding");
        assert!(
            hog.detail.contains("stopped: TERM 100, 101"),
            "{}",
            hog.detail
        );

        s.hogs.get_mut("h:100").unwrap().phase = crate::state::HogPhase::Stopped {
            how: "TERM 100, 101".into(),
            at: now - Duration::hours(2),
        };
        assert!(
            findings(&s, now).iter().all(|f| f.kind != "hog"),
            "a stopped hog is history, not a current finding"
        );
    }

    #[test]
    fn a_kept_process_is_shown_with_its_reason_and_no_kill_hint() {
        let mut s = State::default();
        let now = Utc::now();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 55,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "serving the review build".into(),
            until: Some(now + Duration::hours(2)),
            started: now - Duration::minutes(5),
            cwd: None,
            since: now - Duration::minutes(5),
        });
        let f = findings(&s, now);
        let kept = f.iter().find(|f| f.kind == "kept").expect("kept finding");
        assert_eq!(kept.subject, "h:55");
        assert!(
            kept.detail.contains("agent:h/s/a")
                && kept.detail.contains("serving the review build")
                && !kept.detail.contains("agent-fleet kill"),
            "{}",
            kept.detail
        );
        // a keep written by the reportee's lead says so
        s.test_keep_mut("h", 55).unwrap().by = "agent:h/s/lead".into();
        let f = findings(&s, now);
        let kept = f.iter().find(|f| f.kind == "kept").unwrap();
        assert!(kept.detail.contains("agent:h/s/lead"), "{}", kept.detail);
        // an expired keep is no finding
        s.test_keep_mut("h", 55).unwrap().until = Some(now - Duration::minutes(1));
        assert!(findings(&s, now).iter().all(|f| f.kind != "kept"));
        // kept pids are never killable proof
        assert!(killable(&s, now, "h").is_empty());
        // a keep with no `until` holds while its owner is up
        s.test_keep_mut("h", 55).unwrap().until = None;
        assert!(findings(&s, now).iter().all(|f| f.kind != "kept"));
        s.agents.insert(
            "agent:h/s/a".into(),
            agent(AgentState::Idle, now - Duration::minutes(10), "/w", 0, 0),
        );
        assert!(findings(&s, now).iter().any(|f| f.kind == "kept"));
        // A scan proof of the same attempt cannot sit beside the keep: the proof state
        // machine makes that overlap impossible (the reducer tests cover the race).
    }

    #[test]
    fn a_process_under_a_live_keep_is_never_an_orphan_nor_killable() {
        // #435: the gate's demo backend — `make` reparented to init in the repo's main
        // checkout and its `bun run` child below it — is covered while the keep lives.
        let mut s = State::default();
        let now = Utc::now();
        let t0 = now - Duration::minutes(30);
        s.agents.insert(
            "agent:h/s/gate".into(),
            agent(AgentState::Working, t0, "/repo", 0, 0),
        );
        // proofs folded before the keep covered them: the kept pid itself, a descendant,
        // a stray that started before it, and one started after it but not under the kept pid
        for (pid, cwd, started) in [
            (60, "/repo", t0),
            (61, "/repo/backend", t0 + Duration::minutes(1)),
            (70, "/repo/tmp", t0 - Duration::minutes(1)),
            (71, "/repo/also", t0 + Duration::minutes(2)),
        ] {
            s.insert_test_orphan(crate::state::Orphan {
                host: "h".into(),
                pid,
                cwd: Some(cwd.into()),
                why: "group leader dead".into(),
                since: now,
                started,
            });
        }
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/gate".into(),
            by: "agent:h/s/gate".into(),
            why: "release-gate demo backend".into(),
            until: None,
            started: t0,
            cwd: Some("/repo".into()),
            since: t0,
        });
        // doctor has no process table: only the kept pid's own record is answered here —
        // every stray inside the tree, before or after the keep, keeps proving until the
        // host's scan (real parentage) clears a covered descendant's record
        let f = findings(&s, now);
        let orphans = f
            .iter()
            .filter(|f| f.kind == "orphan")
            .map(|f| f.subject.as_str())
            .collect::<Vec<_>>();
        assert_eq!(orphans, ["h:61", "h:70", "h:71"], "{f:?}");
        assert_eq!(
            killable(&s, now, "h").keys().copied().collect::<Vec<_>>(),
            vec![61, 70, 71]
        );
        assert!(crate::ui::ps(&s, now, &Default::default()).contains("KEPT"));
        // the host's scan spares what the keep truly covers and clears the covered
        // descendant's record; the kept pid itself was never both keep and orphan
        s.remove_test_proof("h", 61);
        let f = findings(&s, now);
        let orphans = f
            .iter()
            .filter(|f| f.kind == "orphan")
            .map(|f| f.subject.as_str())
            .collect::<Vec<_>>();
        assert_eq!(orphans, ["h:70", "h:71"], "{f:?}");
        assert_eq!(
            killable(&s, now, "h").keys().copied().collect::<Vec<_>>(),
            vec![70, 71]
        );
        // a transient owner down inside the grace still covers: a restart or a reboot
        // gap proves nothing
        s.agents.remove("agent:h/s/gate");
        s.agents.insert_away(
            "agent:h/s/gate".into(),
            now - crate::state::KEEP_DOWN_GRACE / 2,
        );
        assert!(crate::ui::ps(&s, now, &Default::default()).contains("KEPT"));
        // past the grace the keep lapses: ORPHAN returns with the kill lines, and `ps`
        // drops the KEPT line
        s.agents.insert_away(
            "agent:h/s/gate".into(),
            now - crate::state::KEEP_DOWN_GRACE - Duration::minutes(1),
        );
        for (pid, cwd, started) in [
            (60, "/repo", t0),
            (61, "/repo/backend", t0 + Duration::minutes(1)),
        ] {
            s.insert_test_orphan(crate::state::Orphan {
                host: "h".into(),
                pid,
                cwd: Some(cwd.into()),
                why: "group leader dead".into(),
                since: now,
                started,
            });
        }
        let f = findings(&s, now);
        let orphans = f
            .iter()
            .filter(|f| f.kind == "orphan")
            .map(|f| f.subject.as_str())
            .collect::<Vec<_>>();
        assert_eq!(orphans, ["h:60", "h:61", "h:70", "h:71"], "{f:?}");
        assert_eq!(
            killable(&s, now, "h").keys().copied().collect::<Vec<_>>(),
            vec![60, 61, 70, 71]
        );
        assert!(!crate::ui::ps(&s, now, &Default::default()).contains("KEPT"));
    }

    #[test]
    fn a_live_agents_marked_orphan_reads_as_a_fleet_bug_not_a_kill() {
        // #449's tripwire: a killable orphan finding for a pid whose environment names a
        // live agent means attribution broke — the line says "fleet bug", never a kill.
        let mut s = State::default();
        let now = Utc::now();
        s.agents.insert(
            "agent:h/s/r-1".into(),
            agent(AgentState::Working, now - Duration::minutes(30), "/w", 0, 0),
        );
        s.insert_test_orphan(crate::state::Orphan {
            host: "h".into(),
            pid: 42,
            cwd: Some("/tmp".into()),
            why: "worktree gone".into(),
            since: now,
            started: now - Duration::minutes(5),
        });
        let env = |pid: u32| {
            (pid == 42).then_some(crate::scan::Marks {
                agent: Some("agent:h/s/r-1".into()),
                pane: None,
            })
        };
        let mut f = findings(&s, now);
        assert!(f.iter().any(|x| x.kind == "orphan" && x.subject == "h:42"));
        self_check_in(&s, "h", &mut f, &crate::scan::Procs::default(), &env);
        let bug = f.iter().find(|x| x.subject == "h:42").unwrap();
        assert_eq!(bug.kind, "bug");
        assert!(
            bug.detail.contains("fleet bug") && !bug.detail.contains("agent-fleet kill"),
            "{bug:?}"
        );
        // The marker may sit on an ancestor: a child whose own env is unreadable still
        // attributes through its marked parent.
        let mut procs = crate::scan::Procs::default();
        procs.0.insert(
            50,
            crate::scan::Proc {
                start: None,
                ppid: 1,
                cpu_ms: 0,
                rss_kb: 0,
                name: "p".into(),
                cwd: None,
                deleted: false,
                args: None,
                started: None,
                pgid: Some(50),
                sid: None,
                zombie: false,
                service: None,
            },
        );
        procs.0.insert(
            44,
            crate::scan::Proc {
                ppid: 50,
                ..procs.0[&50].clone()
            },
        );
        let env2 = |pid: u32| {
            (pid == 50).then_some(crate::scan::Marks {
                agent: Some("agent:h/s/r-1".into()),
                pane: None,
            })
        };
        let mut f = vec![finding(
            "orphan",
            "h:44",
            "reparented 44, worktree gone — kill: agent-fleet kill 44".into(),
        )];
        self_check_in(&s, "h", &mut f, &procs, &env2);
        assert_eq!(f[0].kind, "bug", "{f:?}");
        // A stray in the live agent's own tree is expected, not a bug; another host's
        // orphan keeps its finding — its environment is not here to read.
        let mut f = vec![
            finding(
                "orphan",
                "h:43",
                "reparented 43, stray in a live worktree".into(),
            ),
            finding(
                "orphan",
                "other:42",
                "reparented 42, worktree gone — kill: agent-fleet kill 42".into(),
            ),
        ];
        s.insert_test_report_only_orphan(crate::state::Orphan {
            host: "h".into(),
            pid: 43,
            cwd: Some("/w".into()),
            why: crate::scan::LIVE_WHY.into(),
            since: now,
            started: now - Duration::minutes(5),
        });
        s.insert_test_orphan(crate::state::Orphan {
            host: "other".into(),
            pid: 42,
            cwd: None,
            why: "worktree gone".into(),
            since: now,
            started: now,
        });
        self_check_in(&s, "h", &mut f, &crate::scan::Procs::default(), &env);
        assert!(f.iter().all(|x| x.kind == "orphan"), "{f:?}");
    }

    #[test]
    fn a_service_owned_process_is_a_kept_finding_naming_its_unit() {
        let mut s = State::default();
        let now = Utc::now();
        s.insert_test_service(crate::state::Service {
            host: "h".into(),
            pid: 100,
            unit: "x.service".into(),
            started: now - Duration::minutes(5),
            since: now - Duration::minutes(5),
        });
        let f = findings(&s, now);
        let kept = f.iter().find(|f| f.kind == "kept").expect("kept finding");
        assert_eq!(kept.subject, "h:100");
        assert_eq!(kept.detail, "kept 100, service x.service");
        assert!(!kept.detail.contains("agent-fleet kill"));
        // a service pid is never killable proof
        assert!(killable(&s, now, "h").is_empty());
        // A scan proof cannot sit beside the service claim: one proof state names the
        // process attempt.
    }

    #[test]
    fn an_occupied_worktree_running_processes_is_not_found() {
        let (s, now) = leftover_state(true);
        assert!(findings(&s, now).is_empty());
        assert!(killable(&s, now, "h").is_empty());
    }

    #[test]
    fn only_a_worktree_herdr_made_is_forgotten() {
        // A main checkout, or a linked worktree outside herdr's directory (a scratchpad): the
        // host reports neither as herdr's, dirty or clean, with processes or without.
        for main in [true, false] {
            for dirty in [2, 0] {
                let (mut s, now) = leftover_state(false);
                let w = s.worktrees.values_mut().next().unwrap();
                if main {
                    w.state.repo = w.state.path.clone();
                }
                w.state.herdr = false;
                w.state.dirty = dirty;
                w.state.last_commit = now - Duration::days(5);
                w.since = now - Duration::hours(2);
                let f = findings(&s, now);
                assert!(f.is_empty(), "main {main}, dirty {dirty}: {f:#?}");
                assert!(killable(&s, now, "h").is_empty());
            }
        }
    }

    #[test]
    fn a_worktree_dirty_only_by_submodule_pointers_says_so() {
        let now = Utc::now();
        let mut s = State::default();
        let mut w = tree("/w/sub", &[], 0, 1, now - Duration::hours(2));
        w.state.dirty_submodules = 1;
        s.worktrees.insert(worktree_key("h", "/w/sub"), w);
        let mut w = tree("/w/mix", &[], 0, 3, now - Duration::hours(2));
        w.state.dirty_submodules = 1;
        s.worktrees.insert(worktree_key("h", "/w/mix"), w);
        let f = findings(&s, now);
        let detail = |p: &str| &f.iter().find(|f| f.subject == p).unwrap().detail;
        assert!(
            detail("h:/w/sub").contains("1 dirty files (only submodule pointers moved)"),
            "{f:#?}"
        );
        assert!(
            detail("h:/w/mix").contains("3 dirty files (1 of them submodule pointers)"),
            "{f:#?}"
        );
    }

    #[test]
    fn a_clean_agentless_worktree_without_processes_is_unchanged() {
        let (mut s, now) = leftover_state(false);
        s.worktree_procs.clear();
        assert!(findings(&s, now).is_empty());
    }

    #[test]
    fn two_agents_in_one_worktree_is_duplicate_work() {
        let now = Utc::now();
        let mut s = State::default();
        s.worktrees
            .insert(worktree_key("h", "/w/a"), tree("/w/a", &[], 0, 0, now));
        for name in ["agent:h/s/x", "agent:h/s/y"] {
            s.agents
                .insert(name.into(), agent(AgentState::Working, now, "/w/a", 50, 1));
        }
        assert_eq!(kinds(&findings(&s, now)), vec![("duplicate", "h:/w/a")]);
    }

    /// #569: a READY reviewer works in its author's tree on purpose; the pair is no duplicate.
    #[test]
    fn an_author_and_its_borrowing_reviewer_in_one_worktree_are_not_duplicate_work() {
        let now = Utc::now();
        let mut s = State::default();
        s.worktrees
            .insert(worktree_key("h", "/w/a"), tree("/w/a", &[], 0, 0, now));
        for name in ["agent:h/s/x", "agent:h/s/s-rv12-01234567"] {
            s.agents
                .insert(name.into(), agent(AgentState::Working, now, "/w/a", 50, 1));
        }
        let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv12-01234567", "agent": "agent:h/s/s-rv12-01234567", "host": "h",
            "session": "s", "repo": "o/r", "branch": "x", "profile": "sonnet", "brief": "",
            "worktree": "/w/a",
            "why": "agent:h/s/x READY o/r#12 at 01234567; profile devin has review = \"sonnet\""
        }))
        .unwrap();
        s.spawns.insert(
            "e1".into(),
            crate::state::Spawn::requested(req, "host:h".into(), "r".into(), now),
        );
        assert!(
            kinds(&findings(&s, now)).is_empty(),
            "{:?}",
            kinds(&findings(&s, now))
        );
    }

    /// #775: in-place leads and the root share their repository's main checkout on purpose;
    /// an implementer spawned there without `--in-place` still reports.
    #[test]
    fn in_place_leads_in_the_main_checkout_are_not_duplicate_work() {
        let now = Utc::now();
        let mut s = State::default();
        let mut t = tree("/r/main", &[], 0, 0, now);
        t.state.repo = "/r/main".into();
        s.worktrees.insert(worktree_key("h", "/r/main"), t);
        let spawn = |name: &str, in_place: bool| {
            let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": name, "agent": format!("agent:h/s/{name}"), "host": "h", "session": "s",
                "repo": "o/r", "branch": "x", "profile": "sonnet", "brief": "", "why": "t",
                "in_place": in_place
            }))
            .unwrap();
            crate::state::Spawn::requested(req, "host:h".into(), "r".into(), now)
        };
        for (i, n) in ["ui", "voice", "api"].iter().enumerate() {
            s.agents.insert(
                format!("agent:h/s/{n}"),
                agent(AgentState::Working, now, "/r/main", 50, 1),
            );
            s.spawns.insert(format!("e{i}"), spawn(n, true));
        }
        s.agents.insert(
            "agent:h/s/root".into(),
            agent(AgentState::Working, now, "/r/main", 50, 1),
        );
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "h".into(),
                since: now,
            },
        );
        assert!(
            kinds(&findings(&s, now)).is_empty(),
            "{:?}",
            kinds(&findings(&s, now))
        );
        s.agents.insert(
            "agent:h/s/impl".into(),
            agent(AgentState::Working, now, "/r/main", 50, 1),
        );
        s.agents.insert(
            "agent:h/s/impl2".into(),
            agent(AgentState::Working, now, "/r/main", 50, 1),
        );
        s.spawns.insert("e8".into(), spawn("impl", false));
        s.spawns.insert("e9".into(), spawn("impl2", false));
        assert_eq!(kinds(&findings(&s, now)), vec![("duplicate", "h:/r/main")]);
    }

    #[test]
    fn an_agent_measured_only_by_its_cwd_is_placed_and_never_hung() {
        let now = Utc::now();
        let mut s = State::default();
        s.worktrees.insert(
            worktree_key("h", "/w/a"),
            tree("/w/a", &[], 0, 0, now - Duration::hours(2)),
        );
        let mut a = agent(AgentState::Working, now - Duration::hours(1), "/w/a", 0, 0);
        let u = a.usage.as_mut().unwrap();
        (u.rss_kb, u.cpu_pct, u.procs) = (None, None, None);
        s.agents.insert("agent:h/s/mac".into(), a.clone());
        assert_eq!(worktree_of(&s, &a).map(|(k, _)| k.as_str()), Some("h:/w/a"));
        assert!(findings(&s, now).is_empty(), "no CPU reading is not 0% CPU");
    }

    /// The host's watch proved a process of `agent` hung, just now.
    fn proc_hung(s: &mut State, agent: &str, pid: u32, now: DateTime<Utc>) {
        s.hung.insert(
            format!("h:{pid}"),
            crate::event::ProcessHung {
                host: "h".into(),
                pid,
                pids: vec![],
                agent: Some(agent.into()),
                command: None,
                started: None,
                evidence: None,
                since: None,
                checked: Some(now),
                notice: None,
            },
        );
    }

    #[test]
    fn an_agent_at_zero_cpu_without_a_hung_process_is_not_hung() {
        // 24 processes at 0% CPU for 38 min: a check tree waiting under load (s-c844, 18 Nov).
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/queued".into(),
            agent(
                AgentState::Working,
                now - Duration::hours(1),
                "/w/a",
                0,
                1024,
            ),
        );
        assert!(findings(&s, now).iter().all(|f| f.kind != "hung"));
    }

    #[test]
    fn a_macos_sampled_agent_can_be_hung() {
        // On macOS the numbers now come from `ps`, so the low-CPU read is real.
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/mac".into(),
            agent(
                AgentState::Working,
                now - Duration::hours(1),
                "/w/a",
                0,
                1024,
            ),
        );
        proc_hung(&mut s, "agent:h/s/mac", 77, now);
        let f = findings(&s, now);
        let k = kinds(&f);
        assert!(k.contains(&("hung", "agent:h/s/mac")), "{k:?}");
    }

    #[test]
    fn an_agent_at_zero_cpu_is_hung_only_when_proven_or_for_three_times_as_long() {
        let now = Utc::now();
        let at = |since: Duration, proven: bool| {
            let mut s = State::default();
            s.agents.insert(
                "agent:h/s/q".into(),
                agent(AgentState::Working, now - since, "/w/a", 0, 1024),
            );
            if proven {
                proc_hung(&mut s, "agent:h/s/q", 77, now);
            }
            kinds(&findings(&s, now)).contains(&("hung", "agent:h/s/q"))
        };
        assert!(
            !at(Duration::minutes(40), false),
            "s-c844: 40 min queued, unproven"
        );
        assert!(at(Duration::minutes(40), true), "proven hung at 40 min");
        assert!(
            at(Duration::minutes(100), false),
            "100 min of nothing is hung"
        );
        assert!(
            !at(Duration::minutes(20), true),
            "proven but not yet long enough"
        );
    }

    #[test]
    fn a_stuck_finding_says_who_was_told() {
        use crate::state::Role;
        let now = Utc::now();
        let mut s = State::default();
        let role = |level: Level, lead: Option<&str>| Role {
            level,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/root".into(),
            since: now,
        };
        let mut a = agent(AgentState::Idle, now - Duration::minutes(20), "/w/a", 0, 1);
        a.worked = Some(now - Duration::minutes(40));
        s.agents.insert("agent:h/s/a".into(), a);
        let detail = |s: &State| {
            findings(s, now)
                .into_iter()
                .find(|f| f.kind == "stalled" && f.subject == "agent:h/s/a")
                .map(|f| f.detail)
        };
        assert_eq!(
            detail(&s).as_deref(),
            Some("idle for 20m since it worked; nobody to tell")
        );
        s.roles.insert(
            "agent:h/s/a".into(),
            role(Level::Implementer, Some("agent:h/s/lead")),
        );
        assert_eq!(
            detail(&s).as_deref(),
            Some("idle for 20m since it worked; agent:h/s/lead told"),
            "the lead wins over any root"
        );
        // No lead: an up root-coordinator is told; it is never the agent itself.
        s.roles.get_mut("agent:h/s/a").unwrap().lead = None;
        let mut root = agent(AgentState::Idle, now - Duration::minutes(20), "/w/b", 0, 1);
        root.worked = Some(now - Duration::minutes(40));
        s.agents.insert("agent:h/s/root".into(), root);
        s.roles
            .insert("agent:h/s/root".into(), role(Level::RootCoordinator, None));
        assert_eq!(
            detail(&s).as_deref(),
            Some("idle for 20m since it worked; agent:h/s/root told")
        );
        let f = findings(&s, now);
        let r = f.iter().find(|f| f.subject == "agent:h/s/root").unwrap();
        assert_eq!(r.detail, "idle for 20m since it worked; nobody to tell");
    }

    #[test]
    fn a_parked_agent_is_stale_never_stalled() {
        let now = Utc::now();
        // Reached `done` and idle since: parked awaiting work — `stale` names it, `stalled` does not.
        let mut a = agent(AgentState::Idle, now - Duration::minutes(20), "/w/a", 0, 1);
        a.worked = Some(now - Duration::minutes(40));
        a.finished = Some(now - Duration::minutes(25));
        assert_eq!(stalled(&a, now, STALLED), None);
        // Working again after the finish re-arms the stall: a long idle then is one.
        a.worked = Some(now - Duration::minutes(15));
        assert!(stalled(&a, now, STALLED).is_some());
    }

    #[test]
    fn a_capacity_rule_counts_worktrees_and_a_long_wait_is_queued() {
        use crate::event::ResourceLimit;
        use crate::state::Resource;
        let now = Utc::now();
        let mut s = State::default();
        s.worktrees
            .insert(worktree_key("h", "/w/a"), tree("/w/a", &[], 0, 0, now));
        let at = |pid, cwd: &str, mins| Hold {
            agent: None,
            pid,
            started: None,
            cwd: Some(cwd.into()),
            scope: None,
            since: now - Duration::minutes(mins),
        };
        let mut put = |name: &str, holder: Option<Hold>, waiting: Vec<Hold>| {
            s.resources.insert(
                worktree_key("h", name),
                Resource {
                    host: "h".into(),
                    resource: name.into(),
                    holder,
                    waiting,
                },
            );
        };
        put("sim", Some(at(1, "/w/a", 30)), vec![at(3, "/w/b", 12)]);
        put("build.1", Some(at(2, "/w/a/src/mobile", 5)), vec![]);
        let rule = |max, until| ResourceLimit {
            host: "h".into(),
            name: "native".into(),
            resources: vec!["sim".into(), "build.1".into()],
            max,
            until,
        };
        s.limits.insert("h:native".into(), rule(1, None));
        assert_eq!(
            kinds(&findings(&s, now)),
            vec![("queued", "h:sim")],
            "one worktree holding both is one holder"
        );
        s.resources.get_mut("h:build.1").unwrap().holder = Some(at(2, "/w/c", 5));
        assert_eq!(
            kinds(&findings(&s, now)),
            vec![("breach", "h:native"), ("queued", "h:sim")]
        );
        s.limits
            .insert("h:native".into(), rule(1, Some(now - Duration::minutes(1))));
        assert_eq!(
            kinds(&findings(&s, now)),
            vec![("queued", "h:sim")],
            "expired"
        );
    }

    #[test]
    fn a_held_admission_seat_is_held_after_five_minutes_not_queued() {
        let now = Utc::now();
        let mut s = State::default();
        let seat = |scope: &str, mins| Hold {
            agent: None,
            pid: 3,
            started: None,
            cwd: Some("/w/b".into()),
            scope: Some(scope.into()),
            since: now - Duration::minutes(mins),
        };
        let put = |s: &mut State, h: Hold| {
            s.resources.insert(
                worktree_key("h", "sim"),
                crate::state::Resource {
                    host: "h".into(),
                    resource: "sim".into(),
                    holder: None,
                    waiting: vec![h],
                },
            );
        };
        put(&mut s, seat("held load 97.0 > 60", 4));
        assert!(findings(&s, now).is_empty());
        put(&mut s, seat("held load 97.0 > 60", 12));
        assert_eq!(kinds(&findings(&s, now)), vec![("held", "h:sim")]);
    }

    #[test]
    fn a_role_finding_when_the_lead_is_down() {
        use crate::state::Role;
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/worker".into(),
            agent(AgentState::Working, now, "/w/a", 50, 1),
        );
        s.roles.insert(
            "agent:h/s/worker".into(),
            Role {
                level: Level::Implementer,
                lead: Some("agent:h/s/lead".into()),
                domain: None,
                by: "agent:h/s/lead".into(),
                since: now,
            },
        );
        // A role for an agent that is not up is no finding on its own.
        s.roles.insert(
            "agent:h/s/ghost".into(),
            Role {
                level: Level::Implementer,
                lead: Some("agent:h/s/lead".into()),
                domain: None,
                by: "agent:h/s/lead".into(),
                since: now,
            },
        );
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("role", "agent:h/s/worker")]);
        assert_eq!(f[0].detail, "its lead agent:h/s/lead is down");
    }

    #[test]
    fn a_role_finding_when_the_lead_is_not_above() {
        use crate::state::Role;
        let now = Utc::now();
        let mut s = State::default();
        for id in ["agent:h/s/worker", "agent:h/s/lead"] {
            s.agents
                .insert(id.into(), agent(AgentState::Working, now, "/w/a", 50, 1));
        }
        let role = |level, lead: Option<&str>| Role {
            level,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/root".into(),
            since: now,
        };
        let two = |s: &mut State, level| {
            let lead = Some("agent:h/s/lead");
            s.roles.insert("agent:h/s/worker".into(), role(level, lead));
            s.roles.insert("agent:h/s/lead".into(), role(level, None));
        };
        two(&mut s, Level::DomainLead);
        assert_eq!(kinds(&findings(&s, now)), vec![]);
        two(&mut s, Level::ImplementationLead);
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("role", "agent:h/s/worker")]);
        assert_eq!(
            f[0].detail,
            "reports to agent:h/s/lead, a implementation-lead, but is a implementation-lead"
        );
    }

    #[test]
    fn a_role_finding_for_each_extra_root_coordinator() {
        use crate::state::Role;
        let now = Utc::now();
        let mut s = State::default();
        for id in ["agent:h/s/root-a", "agent:h/s/root-b", "agent:h/s/root-c"] {
            s.agents
                .insert(id.into(), agent(AgentState::Working, now, "/w/a", 50, 1));
            s.roles.insert(
                id.into(),
                Role {
                    level: Level::RootCoordinator,
                    lead: None,
                    domain: None,
                    by: "agent:h/s/root-a".into(),
                    since: now,
                },
            );
        }
        let f = findings(&s, now);
        let subjects: Vec<&str> = f.iter().map(|f| f.subject.as_str()).collect();
        assert_eq!(subjects, ["agent:h/s/root-b", "agent:h/s/root-c"]);
        assert!(f[0].detail.contains("3 root coordinators are up"));
    }

    #[test]
    fn a_pane_agent_with_no_spawn_record_is_unmanaged_with_its_worktree() {
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.first_cwd.insert("agent:h/s/a".into(), "/w/x".into());
        assert!(
            findings(&s, Utc::now())
                .iter()
                .all(|f| f.kind != "unmanaged")
        );
        s.idle.entry("agent:h/s/a".into()).or_default().unmanaged = Some(Utc::now());
        let f = findings(&s, Utc::now());
        let u = f.iter().find(|f| f.kind == "unmanaged").unwrap();
        assert_eq!(u.subject, "agent:h/s/a");
        assert!(u.detail.contains("/w/x"), "{}", u.detail);
    }

    #[test]
    fn an_unmanaged_agent_is_a_finding() {
        let now = Utc::now();
        let mut s = State::default();
        s.unmanaged.insert(
            "h:77".into(),
            crate::state::Unmanaged {
                host: "h".into(),
                pid: 77,
                program: "devin".into(),
                cwd: Some("/w/x".into()),
                since: now - Duration::minutes(10),
                started: Some(now - Duration::minutes(20)),
                ts: Some(now),
            },
        );
        let f = findings(&s, now);
        let u = f.iter().find(|f| f.kind == "unmanaged").unwrap();
        assert_eq!(u.subject, "h:pid 77");
        assert_eq!(u.detail, "devin running outside the fleet in /w/x for 20m");
    }

    #[test]
    fn a_quota_finding_when_exhausted_or_nearly_full() {
        use crate::event::QuotaWindow;
        use crate::state::Quota;
        let now = Utc::now();
        let mut s = State::default();
        let quota = |exhausted, windows: Vec<(&str, f64, Option<DateTime<Utc>>)>| Quota {
            windows: windows
                .into_iter()
                .map(|(name, used_pct, resets_at)| QuotaWindow {
                    name: name.into(),
                    used_pct,
                    resets_at,
                })
                .collect(),
            plan: None,
            exhausted,
            read_at: now,
            ts: now,
            exhausted_since: exhausted.then_some(now),
        };
        s.quotas.insert(
            "h:claude".into(),
            quota(false, vec![("5h", 95.0, Some(now + Duration::hours(1)))]),
        );
        s.quotas
            .insert("h:codex".into(), quota(true, vec![("5h", 100.0, None)]));
        // Nearly full but already reset: no finding.
        s.quotas.insert(
            "h2:claude".into(),
            quota(false, vec![("5h", 99.0, Some(now - Duration::minutes(1)))]),
        );
        // Nearly full with no reset known: no finding.
        s.quotas
            .insert("h3:claude".into(), quota(false, vec![("day", 99.0, None)]));
        // #2714: flagged out, and its reset has passed since the reading: no finding.
        let passed = Some(now - Duration::minutes(1));
        let mut reset = quota(true, vec![("5h", 100.0, passed)]);
        reset.read_at = now - Duration::minutes(10);
        s.quotas.insert("h4:claude".into(), reset);
        // Room to run: no finding.
        s.quotas.insert(
            "h:devin".into(),
            quota(false, vec![("week", 50.0, Some(now + Duration::days(3)))]),
        );
        let f = findings(&s, now);
        assert_eq!(
            kinds(&f),
            vec![("quota", "h:claude"), ("quota", "h:codex")],
            "{f:#?}"
        );
        assert!(f[0].detail.contains("5h 95% used until"), "{}", f[0].detail);
        assert!(f[1].detail.contains("out of quota"), "{}", f[1].detail);
    }

    #[test]
    fn a_declared_lead_that_is_not_up_is_named_and_one_up_under_another_name_is_not() {
        let decl = crate::fleet_config::LeadDecl {
            name: "lead-x".into(),
            profile: "claude".into(),
            host: "h".into(),
            brief: "~/b.md".into(),
        };
        let leads = BTreeMap::from([("o/r".to_string(), decl)]);
        let fold = |s: &mut State, ty: &str, data: serde_json::Value| {
            let body: crate::event::Known =
                serde_json::from_value(serde_json::json!({ "type": ty, "data": data })).unwrap();
            let actor = crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            };
            s.apply(&crate::event::Envelope::new(actor, "p", body).into_event());
        };
        let up = |s: &mut State, agent: &str| {
            let data = serde_json::json!({ "agent": agent, "host": "h", "state": "idle" });
            fold(s, "agent.up", data);
        };
        let f = lead_findings(&State::default(), &leads);
        assert_eq!(
            (f.len(), f[0].kind, f[0].subject.as_str()),
            (1, "lead", "lead-x")
        );
        assert!(f[0].detail.contains("o/r") && f[0].detail.contains("not up"));
        // Declared by its host: its slot speaks for it, so one lead is never named twice.
        let mut s = State::default();
        let declared = serde_json::json!({ "host": "h", "leads": [{ "repo": "O/R",
            "agent": "agent:h/s/lead-x", "profile": "claude", "brief": "~/b.md" }] });
        fold(&mut s, "lead.declared", declared);
        assert!(lead_findings(&s, &leads).is_empty());
        // The same name on another host is another agent.
        let mut s = State::default();
        up(&mut s, "agent:k/s/lead-x");
        assert_eq!(lead_findings(&s, &leads).len(), 1);
        up(&mut s, "agent:h/s/lead-x");
        assert!(lead_findings(&s, &leads).is_empty());
        // Up under a new name, as a handoff leaves it: known by its domain.
        let mut s = State::default();
        up(&mut s, "agent:h/s/lead-x-2");
        assert_eq!(lead_findings(&s, &leads).len(), 1);
        let role = |domain: &str| {
            serde_json::json!({ "agent": "agent:h/s/lead-x-2", "level": "domain-lead",
                "domain": domain })
        };
        fold(&mut s, "agent.role", role("elsewhere"));
        assert_eq!(lead_findings(&s, &leads).len(), 1);
        fold(&mut s, "agent.role", role("o/r"));
        assert!(lead_findings(&s, &leads).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_machine_without_the_bun_a_repositorys_rebuild_pins_is_named() {
        let t = tempfile::tempdir().unwrap();
        let sh = |d: &std::path::Path, a: &[&str]| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(a)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "{a:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        let (origin, co, other) = (t.path().join("o"), t.path().join("c"), t.path().join("p"));
        std::fs::create_dir(&origin).unwrap();
        sh(&origin, &["init", "-q", "--bare", "-b", "main"]);
        sh(t.path(), &["clone", "-q", origin.to_str().unwrap(), "p"]);
        let put = |script: &str| {
            std::fs::create_dir_all(other.join(".agent-fleet")).unwrap();
            std::fs::create_dir_all(other.join("web")).unwrap();
            std::fs::write(other.join(".agent-fleet/rebuild.sh"), script).unwrap();
            let package = "{\"packageManager\": \"bun@1.2.3\"}";
            std::fs::write(other.join("web/package.json"), package).unwrap();
            sh(&other, &["add", "."]);
            sh(&other, &["commit", "-qm", "x", "--allow-empty"]);
            sh(&other, &["push", "-q", "origin", "HEAD:main"]);
        };
        // Run, it would leave a mark: it is only read.
        let mark = t.path().join("ran");
        put(&format!(
            "# needs-bun: web/package.json\ntouch {}\n",
            mark.display()
        ));
        sh(t.path(), &["clone", "-q", origin.to_str().unwrap(), "c"]);
        let repos = std::collections::BTreeMap::from([("o/r".to_string(), co.clone())]);
        let (on_path, installed) = (t.path().join("path"), t.path().join("installed"));
        std::fs::create_dir(&on_path).unwrap();
        std::fs::create_dir(&installed).unwrap();
        let fake = |dir: &std::path::Path, v: &str| {
            crate::write_script(&dir.join("bun"), &format!("#!/bin/sh\necho {v}\n"));
        };
        let look = || bun_findings(&repos, on_path.as_os_str(), Some(&installed));

        let f = look();
        assert_eq!(kinds(&f), vec![("missing", "o/r")], "{f:#?}");
        let said = &f[0].detail;
        assert!(
            said.contains("needs Bun 1.2.3, found none on PATH and none in"),
            "{said}"
        );
        assert!(said.contains("bash -s bun-v1.2.3"), "{said}");

        fake(&on_path, "1.0.0");
        assert!(look()[0].detail.contains("found 1.0.0 on PATH and none in"));
        fake(&installed, "1.2.3");
        assert!(look().is_empty(), "the installer's place has it");
        std::fs::remove_file(installed.join("bun")).unwrap();
        fake(&on_path, "1.2.3");
        assert!(look().is_empty(), "the PATH has it");
        std::fs::remove_file(on_path.join("bun")).unwrap();

        // Whatever branch the checkout is on, the default branch's script counts.
        sh(&co, &["checkout", "-q", "-b", "elsewhere"]);
        std::fs::remove_file(co.join(".agent-fleet/rebuild.sh")).unwrap();
        assert_eq!(look().len(), 1);

        put("npm run build\n");
        sh(&co, &["fetch", "-q", "origin"]);
        assert!(look().is_empty(), "a script without the line says nothing");
        assert!(!mark.exists());
    }

    #[test]
    fn a_checkout_behind_the_default_branch_fleet_toml_is_named() {
        let t = tempfile::tempdir().unwrap();
        let sh = |d: &std::path::Path, a: &[&str]| {
            let o = std::process::Command::new("git")
                .arg("-C")
                .arg(d)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(a)
                .output()
                .unwrap();
            assert!(
                o.status.success(),
                "{a:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        let (origin, co, other) = (t.path().join("o"), t.path().join("c"), t.path().join("p"));
        std::fs::create_dir(&origin).unwrap();
        sh(&origin, &["init", "-q", "--bare", "-b", "main"]);
        let put = |d: &std::path::Path, body: &str| {
            std::fs::create_dir_all(d.join(".agent-fleet")).unwrap();
            std::fs::write(d.join(".agent-fleet/fleet.toml"), body).unwrap();
        };
        sh(t.path(), &["clone", "-q", origin.to_str().unwrap(), "p"]);
        put(&other, "a = 1\n");
        sh(&other, &["add", "."]);
        sh(&other, &["commit", "-qm", "one"]);
        sh(&other, &["push", "-q", "origin", "HEAD:main"]);
        sh(t.path(), &["clone", "-q", origin.to_str().unwrap(), "c"]);
        let repos = std::collections::BTreeMap::from([("o/r".to_string(), co.clone())]);
        assert!(stale_fleet_toml_findings(&repos).is_empty());
        put(&other, "a = 2\n");
        sh(&other, &["commit", "-qam", "two"]);
        sh(&other, &["push", "-q", "origin", "HEAD:main"]);
        sh(&co, &["fetch", "-q", "origin"]);
        let f = stale_fleet_toml_findings(&repos);
        assert_eq!(kinds(&f), vec![("fleet-toml", "o/r")], "{f:#?}");
        // A local edit is the operator's own.
        put(&co, "a = 3\n");
        assert!(stale_fleet_toml_findings(&repos).is_empty());
    }

    #[test]
    fn session_records_that_cannot_be_read_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_str().unwrap().to_string();
        let found =
            || session_record_findings(&|k| (k == "CLAUDE_CONFIG_DIR").then(|| folder.clone()));
        assert!(found().is_empty(), "no records at all is not unreadable");
        std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
        std::fs::create_dir_all(dir.path().join("jobs/a")).unwrap();
        std::fs::write(dir.path().join("sessions/1.json"), "{}").unwrap();
        // Only the whole reader sees a record without its fields.
        assert!(
            found()[0].detail.starts_with("1 of its"),
            "{:?}",
            found()[0].detail
        );
        std::fs::write(dir.path().join("sessions/2.json"), "{").unwrap();
        std::fs::write(dir.path().join("jobs/a/state.json"), "{").unwrap();
        let two = found();
        assert_eq!((two.len(), two[0].kind), (1, "session-records"));
        assert!(two[0].detail.starts_with("2 of its"), "{}", two[0].detail);
    }

    #[test]
    fn a_record_one_look_alone_cannot_read_is_no_finding() {
        let looks = |mut all: Vec<Vec<&str>>| {
            let look = || all.remove(0).into_iter().map(String::from).collect();
            twice(look, std::time::Duration::ZERO)
        };
        assert!(looks(vec![vec!["read a: half"], vec![]]).is_empty());
        assert!(looks(vec![vec!["read a: half"], vec!["read b: half"]]).is_empty());
        let both = looks(vec![
            vec!["read a: at 1", "read b: x"],
            vec!["read a: at 9"],
        ]);
        assert_eq!(both, ["read a: at 9"]);
    }

    #[test]
    fn a_quiet_fleet_has_no_findings() {
        let now = Utc::now();
        let mut s = State::default();
        s.worktrees
            .insert(worktree_key("h", "/w/a"), tree("/w/a", &["f"], 1, 0, now));
        s.agents.insert(
            "agent:h/s/x".into(),
            agent(AgentState::Working, now, "/w/a", 80, 1),
        );
        assert!(findings(&s, now).is_empty());
    }

    #[test]
    fn a_held_task_and_a_resource_wait_are_neither_stalled_nor_hung() {
        let now = Utc::now();
        let h = |n| now - Duration::hours(n);
        let mut s = State::default();
        s.worktrees
            .insert(worktree_key("h", "/w/a"), tree("/w/a", &[], 0, 0, h(1)));
        let mut a = agent(AgentState::Idle, h(1), "/w/a", 0, 1024);
        a.worked = Some(h(1));
        s.agents.insert("agent:h/s/held".into(), a);
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "t",
                crate::event::TaskState::Working,
                Some("agent:h/s/held".into()),
                h(1),
            ),
        );
        s.blockers.insert(
            "b1".into(),
            crate::state::Blocker {
                agent: None,
                task: Some("task:p/1".into()),
                what: "waits for the perf run".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
                by: "agent:h/s/x".into(),
                since: h(1),
                woken: None,
            },
        );
        assert_eq!(
            held(&s, "agent:h/s/held", now).as_deref(),
            Some("held: waits for the perf run")
        );
        let f = findings(&s, now);
        assert!(
            f.iter()
                .any(|x| x.kind == "held" && x.subject == "agent:h/s/held"),
            "{f:#?}"
        );
        assert!(
            !f.iter()
                .any(|x| x.kind == "stalled" && x.subject == "agent:h/s/held")
        );
        // #254: a wait the agent declares with no task holds it; working again lapses it.
        let me = "agent:h/s/lead";
        s.agents
            .insert(me.into(), agent(AgentState::Idle, h(1), "/w/l", 0, 1024));
        let mut w = s.blockers["b1"].clone();
        (w.task, w.what, w.by, w.unblocks_when) = (
            None,
            "waits for the review".into(),
            me.into(),
            Some("Friday".into()),
        );
        s.blockers.insert("b2".into(), w.clone());
        assert_eq!(
            held(&s, me, now).as_deref(),
            Some("held: waits for the review · until Friday")
        );
        w.owner = Some("agent:h/s/boss".into()); // a BLOCKED tell has an owner: not a wait
        s.blockers.insert("b2".into(), w);
        assert!(held(&s, me, now).is_none());
        s.blockers.get_mut("b2").unwrap().owner = None;
        s.agents.get_mut(me).unwrap().worked = Some(h(1) + Duration::hours(1));
        assert!(
            held(&s, me, now).is_none(),
            "it worked since: the wait lapsed"
        );
        // a working agent 1st in the sim queue behind a "~21m" e2e is a legitimate wait
        s.agents.insert(
            "agent:h/s/q".into(),
            agent(AgentState::Working, h(1), "/w/a", 0, 1024),
        );
        s.resources.insert(
            "h:sim".into(),
            crate::state::Resource {
                host: "h".into(),
                resource: "sim".into(),
                holder: Some(Hold {
                    agent: None,
                    pid: 1,
                    started: None,
                    cwd: Some("/w/other".into()),
                    scope: Some("e2e, ~21m".into()),
                    since: h(1),
                }),
                waiting: vec![Hold {
                    agent: None,
                    pid: 2,
                    started: None,
                    cwd: Some("/w/a/x".into()),
                    scope: None,
                    since: now - Duration::minutes(10),
                }],
            },
        );
        let q = s.agents.get("agent:h/s/q").unwrap();
        let (detail, _, eta) = resource_wait(&s, "agent:h/s/q", q).unwrap();
        assert!(
            detail.contains("waiting for sim behind e2e, ~21m") || detail.contains("~21m"),
            "{detail}"
        );
        assert_eq!(eta, Some(Duration::minutes(21)));
        assert!(
            hung(&s, "q", q, now).is_none(),
            "a queued agent is not hung"
        );
        let f = findings(&s, now);
        assert!(
            !f.iter()
                .any(|x| x.kind == "stalled" && x.subject == "agent:h/s/q")
        );
    }

    #[test]
    fn a_half_hour_heavy_waiter_is_a_waiting_finding_naming_scope_and_place() {
        let now = Utc::now();
        let mut s = State::default();
        let w = |pid, scope: &str, mins| Hold {
            agent: None,
            pid,
            started: None,
            cwd: Some("/w/b".into()),
            scope: Some(scope.into()),
            since: now - Duration::minutes(mins),
        };
        s.resources.insert(
            "h:heavy".into(),
            crate::state::Resource {
                host: "h".into(),
                resource: "heavy".into(),
                holder: Some(w(1, "e2e", 40)),
                waiting: vec![w(2, "ui shots", 31), w(3, "perf", 20)],
            },
        );
        let f = findings(&s, now);
        let heavy: Vec<&Finding> = f.iter().filter(|x| x.subject == "h:heavy").collect();
        assert_eq!(heavy.len(), 1, "{f:#?}");
        assert_eq!(heavy[0].kind, "waiting");
        assert!(
            heavy[0].detail.contains("\"ui shots\"") && heavy[0].detail.contains("place 1 of 2"),
            "{}",
            heavy[0].detail
        );
    }

    #[test]
    fn a_refusal_of_a_gone_pid_is_no_finding() {
        let now = Utc::now();
        let mut s = State::default();
        for (pid, reason) in [
            (7, format!("pid 7: {}", crate::kill::GONE)),
            (8, "pid 8 (node) is not yours".to_string()),
        ] {
            s.refused_kills.push(crate::state::RefusedKill {
                by: "agent:h/s/a".into(),
                host: "h".into(),
                pid,
                name: "node".into(),
                reason,
                ts: now,
            });
        }
        let f = findings(&s, now);
        assert_eq!(f.len(), 1, "{f:#?}");
        assert!(
            f[0].kind == "refused" && f[0].detail.contains("pid 8"),
            "{f:#?}"
        );
    }

    #[test]
    fn a_failed_watch_is_a_finding_until_the_next_ok_report() {
        let now = Utc::now();
        let mut s = State::default();
        let put = |s: &mut State, ok: bool| {
            s.watches.insert(
                "h:refresh".into(),
                crate::state::Watch {
                    host: "h".into(),
                    repo: "o/r".into(),
                    name: "refresh".into(),
                    ok,
                    line: "refused: dirty tree".into(),
                    ts: now,
                },
            );
        };
        put(&mut s, false);
        let f = findings(&s, now);
        assert_eq!(kinds(&f), vec![("watch", "host:h")], "{f:#?}");
        assert!(f[0].detail.contains("refused: dirty tree"), "{f:#?}");
        put(&mut s, true);
        assert!(findings(&s, now).is_empty());
    }

    #[test]
    fn a_refused_pane_write_is_a_finding_for_an_hour() {
        let now = Utc::now();
        let mut s = State::default();
        for (pane, ts) in [("wA:p1", now), ("wB:p1", now - REFUSED)] {
            s.refused_panes.push(crate::state::RefusedPane {
                by: "agent:h/s/coordinator".into(),
                host: "h".into(),
                pane: pane.into(),
                agent: "dv".into(),
                command: format!("herdr pane send-text {pane} hi"),
                ts,
            });
        }
        let f = findings(&s, now);
        assert_eq!(f.len(), 1, "{f:#?}");
        assert_eq!(f[0].kind, "refused");
        assert_eq!(f[0].subject, "agent:h/s/coordinator");
        assert!(f[0].detail.contains("dv's pane wA:p1"), "{f:#?}");
        assert!(f[0].detail.contains("agent-fleet tell"), "{f:#?}");
    }

    #[test]
    fn a_failed_spawn_clears_once_the_agent_works_or_a_later_spawn_succeeds() {
        let now = Utc::now();
        let id = "agent:h/s/a";
        let spawn = |ok, since: DateTime<Utc>| {
            crate::state::Spawn::requested(
                serde_json::from_value(serde_json::json!({
                    "name": "a", "agent": id, "host": "h", "session": "s", "repo": "r",
                    "branch": "b", "profile": "p", "brief": "x", "why": "t"
                }))
                .unwrap(),
                "x".into(),
                "p".into(),
                since,
            )
            .with_answer_for_test(
                Some(crate::event::SpawnResult {
                    branch: None,
                    agent: id.into(),
                    ok,
                    pane: None,
                    worktree: None,
                    error: (!ok).then(|| "no pane".into()),
                    model: None,
                }),
                Some(since),
            )
        };
        let failed = now - Duration::minutes(10);
        let mut s = State::default();
        s.spawns.insert("e1".into(), spawn(false, failed));
        assert_eq!(kinds(&findings(&s, now)), [("spawn", id)], "still failed");
        let mut a = agent(AgentState::Working, now, "/w/a", 0, 0);
        a.worked = Some(failed - Duration::minutes(1));
        s.agents.insert(id.into(), a.clone());
        assert_eq!(
            kinds(&findings(&s, now)),
            [("spawn", id)],
            "worked before it"
        );
        a.worked = Some(now);
        s.agents.insert(id.into(), a);
        assert_eq!(kinds(&findings(&s, now)), [], "it works now");
        s.agents.clear();
        s.spawns
            .insert("e0".into(), spawn(true, failed - Duration::minutes(1)));
        assert_eq!(
            kinds(&findings(&s, now)),
            [("spawn", id)],
            "an older ok spawn"
        );
        s.spawns.insert("e2".into(), spawn(true, now));
        assert_eq!(kinds(&findings(&s, now)), [], "a later spawn succeeded");
    }

    /// #2791: from the hub's state, so the board has it too; a silent host's last word is not
    /// shown as if it were now, and the lead's own machine says it once.
    #[test]
    fn a_refused_handover_is_said_from_the_report_of_a_live_host_and_once_on_its_machine() {
        let now = Utc::now();
        let lead = "agent:h/s/lead";
        let mut s = State::default();
        let host = serde_json::json!({ "disk_free": 50_000_000_000_u64,
            "disk_total": 100_000_000_000_u64, "agents": 1, "ts": now,
            "rotate_refused": [{ "agent": lead, "why": "no profile" }] });
        s.hosts
            .insert("h".into(), serde_json::from_value(host).unwrap());
        let f = findings(&s, now);
        assert_eq!(kinds(&f), [("rotate-refused", lead)]);
        assert!(f[0].detail.ends_with("refused: no profile"), "{f:#?}");

        let own = || vec![(lead.to_string(), "no profile".to_string())];
        assert!(rotate_refused_here(own(), &f).is_empty());
        let other = vec![("agent:h/s/other".to_string(), "why".to_string())];
        let both = [own(), other].concat();
        let here = rotate_refused_here(both, &f);
        assert_eq!(kinds(&here), [("rotate-refused", "agent:h/s/other")]);

        s.hosts.get_mut("h").unwrap().ts = now - HOST_LIVE - Duration::seconds(1);
        let silent = findings(&s, now);
        assert_eq!(kinds(&silent), []);
        assert_eq!(rotate_refused_here(own(), &silent).len(), 1);
    }

    #[test]
    fn a_host_over_spawn_limits_is_a_finding_with_the_disk_breakdown() {
        let now = Utc::now();
        let mut s = State::default();
        s.hosts.insert(
            "h".into(),
            crate::state::Host {
                session: String::new(),
                with_cleanup: Vec::new(),
                rotate_refused: Vec::new(),
                disk_free: 1_000_000_000,
                disk_total: 100_000_000_000,
                agents: 0,
                machine: Some(crate::event::MachineStats {
                    load1: 30.0,
                    load5: 30.0,
                    load15: 30.0,
                    cores: 8,
                    memory_used: 1_000_000_000,
                    memory_total: 32_000_000_000,
                    ..Default::default()
                }),
                disk: Some(crate::event::DiskReport {
                    sampled_at: now,
                    breakdown_at: Some(now),
                    breakdown: vec![crate::event::DiskEntry {
                        root: "home".into(),
                        path: "/u/big".into(),
                        bytes: 8_000_000_000,
                        agent: None,
                    }],
                }),
                repos: Vec::new(),
                mux_down: None,
                away: None,
                no_check: None,
                claude_untrusted: None,
                commit: None,
                behind_since: None,
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: None,
                programs: Vec::new(),
            },
        );
        let f = findings(&s, now);
        assert_eq!(kinds(&f), [("host", "h")]);
        assert!(
            f[0].detail.contains("5-minute load 30.0 on 8 cores")
                && f[0].detail.contains("disk free 1.0 GB below 5.0 GB")
                && f[0].detail.contains("largest: /u/big 8.0 GB"),
            "{}",
            f[0].detail
        );
        // A silent host is already reported by the update checks as unreachable/absent; pressure
        // is a live-host finding, not another reason to blame a dead one.
        s.hosts.get_mut("h").unwrap().ts = now - Duration::minutes(11);
        assert!(
            !findings(&s, now).iter().any(|f| f.kind == "host"),
            "no pressure finding for a silent host"
        );
    }

    #[test]
    fn a_tell_waiting_on_a_busy_agent_is_an_undelivered_finding() {
        let now = Utc::now();
        let id = "agent:h/s/a";
        let msg = |since| crate::state::Msg {
            from: "agent:h/s/c".into(),
            to: id.into(),
            kind: "OK".into(),
            reference: "r".into(),
            text: "go".into(),
            since,
        };
        let mut s = State::default();
        s.agents
            .insert(id.into(), agent(AgentState::Working, now, "/w/a", 0, 0));
        s.mail.insert(
            "m1".into(),
            crate::tell::Mail::sent(msg(now - UNDELIVERED + Duration::minutes(1))),
        );
        assert_eq!(kinds(&findings(&s, now)), [], "fresh tell is not late yet");
        s.mail.insert(
            "m2".into(),
            crate::tell::Mail::sent(msg(now - UNDELIVERED - Duration::minutes(3))),
        );
        s.mail.insert(
            "m3".into(),
            crate::tell::Mail::sent(msg(now - UNDELIVERED - Duration::minutes(1))),
        );
        let f = findings(&s, now);
        assert_eq!(
            kinds(&f),
            [("undelivered", id)],
            "one finding per recipient"
        );
        assert!(
            f[0].detail.starts_with("2 tell(s) waiting"),
            "{}",
            f[0].detail
        );
        assert!(f[0].detail.contains("working"), "{}", f[0].detail);
    }

    #[test]
    fn a_coordinator_tell_counts_for_its_holder() {
        use crate::state::Msg;
        let now = Utc::now();
        let id = "agent:h/s/c";
        let mut s = State::default();
        s.agents
            .insert(id.into(), agent(AgentState::Working, now, "/w/c", 0, 0));
        s.roles.insert(
            id.into(),
            crate::state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: id.into(),
                since: now,
            },
        );
        for (k, to) in [("m1", "coordinator"), ("m2", id)] {
            s.mail.insert(
                k.into(),
                crate::tell::Mail::sent(Msg {
                    from: "agent:h/s/x".into(),
                    to: to.into(),
                    kind: "OK".into(),
                    reference: "r".into(),
                    text: "t".into(),
                    since: now - UNDELIVERED - Duration::minutes(1),
                }),
            );
        }
        assert_eq!(s.pending_for(id).0, 2);
        assert_eq!(s.pending_for("coordinator").0, 2);
        let f = findings(&s, now);
        assert_eq!(
            kinds(&f),
            [("undelivered", id)],
            "one finding, for the holder"
        );
        assert!(f[0].detail.starts_with("2 tell(s)"), "{}", f[0].detail);
    }

    #[test]
    fn a_devin_without_its_post_compaction_hook_is_reported() {
        let mut s = State::default();
        let e = crate::event::Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            crate::event::Known::AgentUp(crate::event::AgentUp {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                kind: Some("devin".into()),
                state: crate::event::AgentState::Idle,
                pane: None,
            }),
        )
        .into_event();
        s.apply(&e);
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".config/devin");
        std::fs::create_dir_all(&dir).unwrap();
        let wire = |cmd: &str| {
            let v = serde_json::json!({ "hooks": { "PostCompaction": [cmd] } });
            std::fs::write(dir.join("config.json"), v.to_string()).unwrap();
        };
        wire("something else");
        assert!(devin_hooks(&s, "h", home.path()).is_some());
        assert!(devin_hooks(&s, "other", home.path()).is_none());
        wire("agent-fleet hook signal || true");
        assert!(devin_hooks(&s, "h", home.path()).is_none());
    }

    #[test]
    fn a_devin_in_a_repo_without_hook_mail_is_reported() {
        let mut s = State::default();
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap().to_string();
        s.agents.insert(
            "agent:h/s/a".into(),
            Agent {
                bg_job: false,
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                usage: Some(crate::state::Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some(cwd),
                    ts: Utc::now(),
                    behind: None,
                }),
                session: String::new(),
                life: String::new(),
            },
        );
        let home = tempfile::tempdir().unwrap();
        assert_eq!(devin_mail_hooks(&s, "h", home.path()).len(), 1);
        assert!(devin_mail_hooks(&s, "other", home.path()).is_empty());
        let c = dir.path().join(".claude");
        std::fs::create_dir_all(&c).unwrap();
        let v =
            serde_json::json!({ "hooks": { "PostToolUse": ["agent-fleet hook mail || true"] } });
        std::fs::write(c.join("settings.json"), v.to_string()).unwrap();
        assert!(devin_mail_hooks(&s, "h", home.path()).is_empty());
    }

    /// #565: a repository with no reviewer configured, and one whose candidates are all out of
    /// quota, are named with the reason per candidate; one with a candidate that can start is not.
    #[test]
    fn review_capacity_names_a_repo_with_no_reviewer_or_none_that_can_start() {
        use crate::spawn::tests::{cfg, machine_host};
        let now = Utc::now();
        let toml = |review: &str| {
            format!(
                r#"
session = "s"
brief = "b.md"
[profiles.sonnet]
kind = "claude"
prefix = "s-"
[profiles.codex]
kind = "codex"
prefix = "cx-"
[profiles.devin]
kind = "devin"
prefix = "dv-"
{review}
[[rules]]
profile = "devin"
"#
            )
        };
        let mut s = State::default();
        let mut h = machine_host(0.1);
        h.repos = vec!["o/r".into()];
        h.ts = now;
        s.hosts.insert("h".into(), h);

        // A claude-only repository reviews itself with subagents: no finding.
        let claude_only =
            cfg(&toml("").replace("profile = \"devin\"", "profile = \"sonnet\"")).unwrap();
        assert!(review_capacity(&s, "o/r", &claude_only, now).is_none());
        let none = cfg(&toml("")).unwrap();
        let f = review_capacity(&s, "o/r", &none, now).unwrap();
        assert_eq!((f.kind, f.subject.as_str()), ("review-capacity", "o/r"));
        assert!(
            f.detail.contains("no implementer profile has a `review`"),
            "{}",
            f.detail
        );

        // #1347: only the rules that route the repository count, up to its own default.
        let scoped = cfg(&toml("").replace(
            "[[rules]]",
            "[repos]\n\"o/r\" = \"/r\"\n[[rules]]\nrepos = [\"o/r\"]\nprofile = \"sonnet\"\n[[rules]]",
        ))
        .unwrap();
        assert!(review_capacity(&s, "o/r", &scoped, now).is_none());
        assert!(review_capacity(&s, "o/other", &scoped, now).is_some());

        let c = cfg(&toml(r#"review = ["codex", "sonnet"]"#)).unwrap();
        assert!(review_capacity(&s, "o/r", &c, now).is_none());
        let out = |exhausted| crate::state::Quota {
            windows: vec![],
            plan: None,
            exhausted,
            read_at: now,
            ts: now,
            exhausted_since: exhausted.then_some(now),
        };
        s.quotas.insert("h:codex".into(), out(true));
        // One candidate left: still capacity.
        assert!(review_capacity(&s, "o/r", &c, now).is_none());
        s.quotas.insert("h:claude".into(), out(true));
        let d = review_capacity(&s, "o/r", &c, now).unwrap().detail;
        assert!(d.contains("codex: codex quota exhausted on h"), "{d}");
        assert!(d.contains("sonnet: claude quota exhausted on h"), "{d}");
    }

    #[test]
    fn an_idle_agent_at_cap_while_work_queues_is_a_seat_finding() {
        let now = Utc::now();
        let cfg = crate::fleet_config::FleetConfig::parse(
            r#"
session = "s"
brief = "b.md"
[profiles.devin]
kind = "devin"
prefix = "dv-"
cap = 1
[[rules]]
profile = "devin"
"#,
        )
        .unwrap();
        let id = "agent:h/s/dv-1";
        let mut s = State::default();
        s.spawns.insert(
            "e1".into(),
            crate::state::Spawn::requested(
                serde_json::from_value(serde_json::json!({
                    "name": "dv-1", "agent": id, "host": "h", "session": "s", "repo": "o/r",
                    "branch": "b", "profile": "devin", "brief": "x", "why": "t"
                }))
                .unwrap(),
                "x".into(),
                "p".into(),
                now - Duration::hours(1),
            ),
        );
        let ago = |m| now - Duration::minutes(m);
        s.agents
            .insert(id.into(), agent(AgentState::Idle, ago(20), "/w/a", 0, 0));
        // No queued work: the idle seat blocks nobody.
        assert!(seat_findings(&s, "o/r", &cfg, now).is_empty());
        s.tasks.insert(
            "task:r/9".into(),
            crate::state::task_for_test(
                "r",
                "next thing",
                crate::event::TaskState::Submitted,
                None,
                ago(30),
            ),
        );
        let f = seat_findings(&s, "o/r", &cfg, now);
        assert_eq!((f[0].kind, f[0].subject.as_str()), ("seat", id));
        for want in [
            "devin",
            "waits on nothing",
            "task:r/9",
            "agent-fleet ask retire",
        ] {
            assert!(f[0].detail.contains(want), "{want}: {}", f[0].detail);
        }
        // Idle for less than SEAT_IDLE: not yet.
        s.agents
            .insert(id.into(), agent(AgentState::Idle, ago(5), "/w/a", 0, 0));
        assert!(seat_findings(&s, "o/r", &cfg, now).is_empty());
        // Working holds its seat rightly.
        s.agents
            .insert(id.into(), agent(AgentState::Working, ago(20), "/w/a", 0, 0));
        assert!(seat_findings(&s, "o/r", &cfg, now).is_empty());
        // Below the cap a spawn is not refused.
        s.agents
            .insert(id.into(), agent(AgentState::Idle, ago(20), "/w/a", 0, 0));
        let roomy = crate::fleet_config::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\ncap = 2\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        assert!(seat_findings(&s, "o/r", &roomy, now).is_empty());
        // The host's tell: once per idle stretch, to the coordinator.
        let t = crate::watch::seat_tells(&s, &[], "h", &[("o/r".into(), cfg)], now);
        assert_eq!(t.len(), 1);
        assert_eq!(
            (t[0].to.as_str(), t[0].reference.as_str()),
            (crate::event::COORDINATOR, "seat:agent:h/s/dv-1")
        );
    }

    #[tokio::test]
    async fn a_big_scratchpad_is_listed_with_its_size_and_whether_its_owner_is_up() {
        let d = tempfile::tempdir().unwrap();
        let pad = d.path().join("s/abc/scratchpad");
        std::fs::create_dir_all(&pad).unwrap();
        std::fs::write(pad.join("photo"), vec![0u8; 3 << 20]).unwrap();
        let small = d.path().join("s/def/scratchpad");
        std::fs::create_dir_all(&small).unwrap();
        std::fs::write(small.join("x"), "x").unwrap();
        // One live session, this process: its transcript says `said`.
        let config = d.path().join("claude");
        std::fs::create_dir_all(config.join("sessions")).unwrap();
        std::fs::create_dir_all(config.join("projects/p")).unwrap();
        let me = std::process::id();
        std::fs::write(
            config.join(format!("sessions/{me}.json")),
            format!(r#"{{"pid":{me},"sessionId":"live"}}"#),
        )
        .unwrap();
        let said = |text: &str| {
            std::fs::write(config.join("projects/p/live.jsonl"), text).unwrap();
        };
        let configs = || Ok(vec![config.clone()]);
        let idle: crate::sweep::Prober = |_| Box::pin(async { Ok(Default::default()) });
        // It only quotes the id: its own recorded scratchpad is another one (#1956).
        said(r#"{"scratchpadDirectory":"/tmp/claude-1/s/xyz/scratchpad","out":"s/abc"}"#);
        let f = scratchpad_findings(d.path(), 1 << 20, idle, configs()).await;
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].detail.contains("3 MB") && f[0].detail.contains("owner gone"));
        let busy: crate::sweep::Prober = |_| {
            Box::pin(async {
                Ok(crate::scan::Probe {
                    holders: vec![42],
                    unseen: vec![],
                })
            })
        };
        let f = scratchpad_findings(d.path(), 1 << 20, busy, configs()).await;
        assert!(f[0].detail.contains("owner up, held by pid 42"), "{f:?}");
        said(r#"{"scratchpadDirectory":"/tmp/claude-1/s/abc/scratchpad"}"#);
        let f = scratchpad_findings(d.path(), 1 << 20, idle, configs()).await;
        assert!(f[0].detail.contains("session is live"), "{f:?}");
        let f = scratchpad_findings(d.path(), 1 << 20, idle, Err("no repos".into())).await;
        assert!(f[0].detail.contains("owner unproven: no repos"), "{f:?}");
    }

    #[test]
    fn a_held_agent_is_parked_and_the_seat_counts_split_busy_parked_idle() {
        let now = Utc::now();
        let h = now - Duration::hours(1);
        let mut s = State::default();
        for (n, st) in [
            ("held", AgentState::Idle),
            ("busy", AgentState::Working),
            ("idle", AgentState::Idle),
        ] {
            let id = format!("agent:h/s/{n}");
            s.agents.insert(id.clone(), agent(st, h, "/w/x", 0, 0));
            s.spawns.insert(
                n.into(),
                crate::state::Spawn::requested(
                    serde_json::from_value(serde_json::json!({
                        "name": n, "agent": id, "host": "h", "session": "s", "repo": "o/r",
                        "branch": "b", "profile": "devin", "brief": "x", "why": "t"
                    }))
                    .unwrap(),
                    "x".into(),
                    "p".into(),
                    h,
                ),
            );
        }
        s.tasks.insert(
            "task:r/1".into(),
            crate::state::task_for_test(
                "r",
                "t",
                crate::event::TaskState::Working,
                Some("agent:h/s/held".into()),
                h,
            ),
        );
        s.blockers.insert(
            "b1".into(),
            crate::state::Blocker {
                agent: None,
                task: Some("task:r/1".into()),
                what: "waits for the sim".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
                by: "agent:h/s/x".into(),
                since: h,
                woken: None,
            },
        );
        let a = |n: &str| s.agents[&format!("agent:h/s/{n}")].clone();
        assert_eq!(
            parked(&s, "agent:h/s/held", &a("held"), now).as_deref(),
            Some("held")
        );
        assert_eq!(parked(&s, "agent:h/s/idle", &a("idle"), now), None);
        assert_eq!(
            seat_counts(&s, now)[&("devin".to_string(), "o/r".to_string())],
            [1, 1, 1]
        );
        let ps = crate::ui::ps(&s, now, &Default::default());
        assert!(ps.contains("SEATS") && ps.contains("PARKED"), "{ps}");
        let row = ps
            .lines()
            .find(|l| l.starts_with("agent:h/s/held"))
            .unwrap();
        assert!(row.contains(" held "), "{row}");
    }

    #[test]
    fn a_digest_overdue_by_two_windows_is_named_with_the_host_that_owes_it() {
        use super::*;
        let now: DateTime<Utc> = "2026-12-30T12:00:00Z".parse().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("fleet.toml");
        let mut s = State::default();
        let tell = |s: &mut State, id: &str, kind: &str, secs: i64| {
            let msg = crate::state::Msg {
                from: "agent:h/s/worker".into(),
                to: "coordinator".into(),
                kind: kind.into(),
                reference: "r".into(),
                text: "private words".into(),
                since: now - Duration::seconds(secs),
            };
            s.mail.insert(id.into(), crate::tell::Mail::sent(msg));
        };
        let find = |s: &State, here: &str| digest_findings(s, here, Some(dir.path()), now);
        tell(&mut s, "t1", "INFO", 660);
        tell(&mut s, "t2", "DONE", 610);
        let root = "agent:h/s/root";
        s.roles.insert(
            root.into(),
            crate::state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: root.into(),
                since: now,
            },
        );
        assert!(find(&s, "h").is_none(), "no coordinator is up");
        s.agents
            .insert(root.into(), agent(AgentState::Idle, now, "/r", 0, 0));

        tell(&mut s, "asked", "ASK", 9000);
        tell(&mut s, "fresh", "INFO", 600);
        let f = find(&s, "h").unwrap();
        assert_eq!((f.kind, f.subject.as_str()), ("undelivered", "h"));
        assert!(f.detail.starts_with("2 relayed tells"), "{}", f.detail);
        assert!(
            f.detail.contains("300 s ([tells] digest_sec)"),
            "{}",
            f.detail
        );
        assert!(!f.detail.contains("private"), "{}", f.detail);

        // The coordinator's host has its own window; another machine does not know it.
        std::fs::write(&toml, "[tells]\ndigest_sec = 3600\n").unwrap();
        assert!(find(&s, "h").is_none(), "within two of its windows");
        let other = find(&s, "k").unwrap().detail;
        assert!(
            other.contains("300 s (the default: the setting of h is not known on this machine)"),
            "{other}"
        );
        std::fs::write(&toml, "[tells]\ndigest_sec = 0\n").unwrap();
        let bad = find(&s, "h").unwrap().detail;
        assert!(bad.contains("does not load"), "{bad}");

        s.mail.remove("t2");
        assert!(find(&s, "k").is_none(), "one alone gets no digest");
    }

    /// #1361: never ran, stale, fresh, unreadable; silent off the root's host or with no root.
    #[test]
    fn a_tick_that_no_scheduler_runs_is_reported_on_the_root_host() {
        use super::*;
        let now: DateTime<Utc> = "2026-12-04T12:00:00Z".parse().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = crate::tick::completed_path(dir.path());
        let mut s = State::default();
        let find = |s: &State, host: &str| {
            tick_findings(s, host, dir.path(), "default", now).map(|f| f.detail)
        };
        assert_eq!(find(&s, "h"), None, "no root");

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
        assert_eq!(find(&s, "h"), None, "the root is not up");
        s.agents.insert(
            "agent:h/s/root".into(),
            agent(AgentState::Idle, now, "/r", 0, 0),
        );
        assert_eq!(find(&s, "other"), None, "not the root's host");

        let never = find(&s, "h").unwrap();
        assert!(never.contains("never completed"), "{never}");
        assert!(
            never.contains("`CHECKS`") && never.contains("coordinator tick`"),
            "{never}"
        );
        let named = tick_findings(&s, "h", dir.path(), "p", now).unwrap();
        assert!(
            named.detail.contains("`agent-fleet host --instance p` up"),
            "{}",
            named.detail
        );
        assert!(!named.detail.contains("cron"), "{}", named.detail);

        // Switched off: a scheduler of one's own, started by the path the program has.
        let toml = dir.path().join("fleet.toml");
        std::fs::write(&toml, "[vars]\nhost_tick = \"off\"\n").unwrap();
        let off = tick_findings(&s, "h", dir.path(), "p", now).unwrap().detail;
        let exe = crate::cmdline::sh_quote(&crate::cmdline::this_exe().unwrap().to_string_lossy());
        assert!(
            off.contains(&format!("{exe} coordinator tick --instance p`")),
            "{off}"
        );

        // A word that is neither: said even when a tick just completed.
        std::fs::write(&toml, "[vars]\nhost_tick = \"no\"\n").unwrap();
        crate::tick::write_completed(&path, now).unwrap();
        let bad = find(&s, "h").unwrap();
        assert!(
            bad.contains("host_tick") && bad.contains("\"off\""),
            "{bad}"
        );
        std::fs::remove_file(&toml).unwrap();
        std::fs::remove_file(&path).unwrap();

        crate::tick::write_completed(&path, now - TICK_STALE).unwrap();
        assert_eq!(find(&s, "h"), None, "fresh");
        crate::tick::write_completed(&path, now - Duration::minutes(31)).unwrap();
        let stale = find(&s, "h").unwrap();
        assert!(stale.contains("last completed 31 minutes ago"), "{stale}");

        std::fs::write(&path, "not a time").unwrap();
        let bad = find(&s, "h").unwrap();
        assert!(bad.starts_with("unknown whether"), "{bad}");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let bad = find(&s, "h").unwrap();
        assert!(bad.starts_with("unknown whether"), "{bad}");
    }

    #[test]
    fn a_hosts_programs_are_listed_by_where_they_come_from() {
        let report: Vec<_> = [serde_json::json!({
            "id": ulid::Ulid::new().to_string(), "v": 1, "ts": "2026-01-01T00:00:00Z",
            "project": "p", "actor": { "kind": "host", "id": "host:h" }, "type": "host.health",
            "data": { "host": "h", "disk_free": 1, "disk_total": 2, "agents": 0, "programs": [
                { "kind": "pi", "source": "local" },
                { "kind": "claude", "source": "built-in" },
                { "kind": "codex", "source": "built-in" },
            ]},
        })]
        .iter()
        .map(|v| crate::event::parse_strict(v).unwrap().into_event())
        .collect();
        let got = host_program_findings(&State::fold(&report));
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].subject, "h");
        assert_eq!(got[0].detail, "built-in: claude, codex; local: pi");
        assert!(host_program_findings(&State::default()).is_empty());
    }

    #[test]
    fn a_profile_of_an_unknown_kind_is_listed_once() {
        let d = tempfile::tempdir().unwrap();
        let fleet = d.path().join(".agent-fleet");
        std::fs::create_dir_all(&fleet).unwrap();
        std::fs::write(
            fleet.join("fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.ok]\nkind = \"claude\"\n\
             [profiles.odd]\nkind = \"no-such-program\"\n[[rules]]\nprofile = \"ok\"\n",
        )
        .unwrap();
        let checkouts = ["o/a", "o/b"]
            .map(|r| (r.to_string(), d.path().to_path_buf()))
            .into();
        let got = unknown_kind_findings("h", &checkouts, None);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].subject, "profile odd");
        assert!(got[0].detail.contains("on host h is refused"), "{got:?}");
        assert!(got[0].detail.contains("no-such-program.toml"), "{got:?}");
    }

    #[test]
    fn a_grok_of_another_major_version_is_named_and_the_proven_one_is_not() {
        let here =
            |line: Option<&str>| grok_findings(Some(("/x/grok".into(), line.map(String::from))));
        assert!(here(Some("grok 2.9.0 (abc)")).is_empty());
        assert!(here(None).is_empty(), "another program of that name");
        assert!(grok_findings(None).is_empty());
        let got = here(Some("grok 3.0.1 (abc)"));
        assert!(got[0].detail.contains("3.0.1"), "{got:?}");
    }

    #[test]
    fn a_spent_budget_names_every_check_it_skipped() {
        let mut time = Budget::new(std::time::Duration::from_secs(3600));
        assert!(time.allows("temp folders"));
        assert!(time.finding().is_none());
        let mut spent = Budget::new(std::time::Duration::ZERO);
        assert!(!spent.allows("temp folders"));
        assert!(!spent.allows("scratchpads"));
        let said = spent.finding().unwrap();
        assert!(
            said.detail.contains("temp folders, scratchpads"),
            "{}",
            said.detail
        );
    }

    #[test]
    fn a_seated_chat_that_stays_unlisted_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let seat = crate::seat::Seat {
            version: 1,
            attempt: "one".into(),
            at: crate::seat::At::Seated {
                place: crate::seat::Place {
                    session: "s".into(),
                    program: "claude".into(),
                    url: "u".into(),
                    token_file: "t".into(),
                },
                thread: "th".into(),
            },
        };
        crate::seat::write(dir.path(), &seat).unwrap();
        assert!(
            coordinator_seat_findings(dir.path(), false).is_empty(),
            "too soon"
        );
        let then = std::time::SystemTime::now() - CHAT_UNLISTED * 2;
        std::fs::File::options()
            .write(true)
            .open(crate::seat::path(dir.path()))
            .and_then(|f| f.set_modified(then))
            .unwrap();
        let said = coordinator_seat_findings(dir.path(), false);
        assert_eq!(said.len(), 1);
        assert!(coordinator_seat_findings(dir.path(), true).is_empty());
    }

    /// #2823: the machine's fault is said once, a rule that pins a program not at all.
    #[test]
    fn a_fault_of_classes_is_said_once_and_a_pinned_rule_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let machine = dir.path().join("m");
        std::fs::create_dir(&machine).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            "[classes]\nstrong = [\"p\", \"gone\"]\nmedium = [\"p\"]\n",
        )
        .unwrap();
        let repo = |name: &str, extra: &str| {
            let co = dir.path().join(name);
            std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
            std::fs::write(
                co.join(".agent-fleet/fleet.toml"),
                format!(
                    "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[profiles.q]\nkind = \"codex\"\n\
                     [[rules]]\nmatch = [\"own\"]\nprofile = \"q\"\n[[rules]]\nprofile = \"p\"\n{extra}"
                ),
            )
            .unwrap();
            (format!("o/{name}"), co)
        };
        let checkouts =
            BTreeMap::from([repo("a", ""), repo("b", "[roles]\ngoal-lead = \"cheap\"\n")]);
        let got: Vec<String> = class_findings(&checkouts, Some(&machine))
            .into_iter()
            .map(|f| format!("{}: {}", f.subject, f.detail))
            .collect();
        assert_eq!(
            got,
            [
                "classes cheap: no profile has this class, which the goal-lead takes by [roles] of o/b",
                "classes strong: there is no profile \"gone\"",
            ]
        );
    }

    /// What a finding is written with it is read back with: a new wording cannot fall between.
    #[test]
    fn a_kill_line_is_read_as_it_was_written() {
        for by in Kill::ALL {
            let f = finding(
                "orphan",
                "h:42",
                format!("why: kill it{}", by.line(&[42, 43])),
            );
            assert_eq!(f.kill(), Some(("why: kill it", by, vec![42, 43])));
        }
        for none in ["why: kill it", "kept 42", ": kill ", "x: kill 42 soon"] {
            assert_eq!(finding("orphan", "h:42", none.into()).kill(), None);
        }
        let source = include_str!("doctor.rs");
        let product = source.split("\nmod tests {").next().unwrap();
        assert!(!product.contains("kill {"), "written by `Kill::line` alone");
    }
}
