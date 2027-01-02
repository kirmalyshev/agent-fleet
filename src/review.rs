//! An independent reviewer at READY (#369), for a worker that cannot run review subagents: a
//! profile's `review = "<profile>"` makes its agent's `READY <owner/repo>#<pr> ... <sha>` spawn one
//! reviewer of that profile for the PR at that sha. It borrows the worker's own worktree when
//! that tree can hold the PR (#569), and otherwise (a PR of another repository, a submodule's
//! included, #756) gets a fresh worktree of the PR head (#616). The
//! reviewer posts one PR comment ending
//! `REVIEW: <sha> <n findings>` (never a `VERDICT`), writes the durable `review.posted`, marks
//! its task done and tells the worker's lead `DONE`; the lead still decides and merges. Once the
//! lifecycle records its review, its host retires the idle reviewer.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Duration, Utc};

use crate::agent_id::agent_place;
use crate::brief::render;
use crate::event::{Known, Level, SpawnRequested, TaskAssigned, TaskCreated};
use crate::fleet_config::{FleetConfig, load_in, parse_over};
use crate::host::Host;
use crate::program::screen::CLAUDE_WOULD_ASK;
use crate::state::name_problem;
use crate::state::{
    MADE, State, TRUST_REF, find_spawn, made, made_parts, pr_of, sha_of, task_of, task_project,
};

pub(crate) mod release;

/// When the PR lifecycle recorded a review by `agent`, if it has. `Reviewed` exists only once
/// that reviewer's spawn result landed, so a post still pending on that proof never answers this.
/// The recording is durable evidence: a newer READY, a terminal merge or a reopen does not erase it.
pub(crate) fn recorded_at(s: &State, agent: &str) -> Option<DateTime<Utc>> {
    use crate::pr_lifecycle::{PrLifecycle, ReviewState};
    s.prs
        .values()
        .filter_map(|lifecycle| {
            let posts = match lifecycle {
                PrLifecycle::Open(open) => &open.recorded_reviews,
                PrLifecycle::Ended(ended) => &ended.recorded_reviews,
            };
            let recorded = posts
                .iter()
                .filter(|review| review.by == agent)
                .map(|review| review.at);
            // A snapshot predating `recorded_reviews` still has the recording in the open
            // state itself.
            let current = match lifecycle {
                PrLifecycle::Open(open) => match &open.review {
                    ReviewState::Reviewed { by, at, .. } if by == agent => Some(*at),
                    _ => None,
                },
                PrLifecycle::Ended(_) => None,
            };
            recorded.chain(current).max()
        })
        .max()
}

/// The reviewer brief when the repository's fleet.toml names no `review_brief`.
pub const GENERIC: &str = "\
You are @@NAME@@, an independent reviewer: you review pull request @@SLUG@@#@@PR@@ at commit @@SHA@@, opened by @@WORKER@@, and change nothing. Your lead is @@LEAD@@.

@@TREE@@

1. `git rev-parse HEAD` should print @@SHA@@. If it prints another commit, the tree has moved: go on, and do what steps 2, 3 and 4 say of a moved tree. Stop only when the commit itself cannot be read (`git cat-file -e '@@SHA@@^{commit}'` fails): post one PR comment saying `not reviewed: HEAD of the tree is <what it printed>, not @@SHA8@@` (no `REVIEW:` line), `agent-fleet tell @@LEAD@@ BLOCKED @@SLUG@@#@@PR@@ \"HEAD is <what it printed>, not @@SHA8@@: not reviewed\"`, and stop with your task left open: the host closes it and re-asks the review in a fresh worktree; the lead decides only what the re-ask cannot fix.
2. Read the PR (`gh pr view @@PR@@ -R @@SLUG@@`), the issue it closes, and the repository's rules (AGENTS.md, CLAUDE.md, CONTRIBUTING.md, whichever exist). In a moved tree read the rules at the commit too (`git show @@SHA@@:AGENTS.md`): the ones in the tree, also those your program loaded at its start, may be another commit's.
3. Review the commit, not the working files: `git diff <base>...@@SHA@@`, and every file with `git show @@SHA@@:<path>`, never from the tree. Check correctness, tests, what the issue asks, the repository's rules. Build and run tests only while HEAD is @@SHA@@ and `git status --porcelain` prints nothing (they reuse the tree's own build output); with uncommitted changes, say in your comment that they were not run because of them. In a moved tree build and run nothing, check nothing out and stash nothing.
4. Right before you post, run `git rev-parse HEAD` again: the tree can move during the review too, and tests you ran in it then do not count. Post ONE comment on the PR: the findings ranked, most severe first, each with file:line, what is wrong and why. If HEAD was another commit at either look, the comment also says that you read @@SHA@@, `the tree moved to <what it printed>: tests not run`, and how the checks stand at that commit (`gh api repos/@@SLUG@@/commits/@@SHA@@/check-runs`, and `/status` in place of `/check-runs`), or, where it has none, that nobody ran the tests. Its last line is exactly `REVIEW: @@SHA@@ <n findings>`.
5. Never write a `VERDICT`, never push, never merge: the lead decides.
6. `agent-fleet task done @@TASK@@`, then `agent-fleet tell @@LEAD@@ DONE @@SLUG@@#@@PR@@ \"review at @@SHA8@@: <n> findings\"`, and stop.
";

/// How many reviewer spawns the log already holds for this PR at this sha. One PR's review is
/// one attempt chain, however its implementer was handed off: they make the next attempt's name
/// unique, so a re-asked review at the same sha cannot reuse the first attempt's agent or task id.
fn prior_attempts(s: &State, _worker: &str, slug: &str, pr: u64, sha: &str) -> usize {
    let short = &sha[..sha.len().min(8)];
    let base = format!("rv{pr}-{short}");
    let number = |name: &str| {
        let short = name.rsplit('/').next().unwrap_or(name);
        let at = short.find(&base)?;
        match &short[at + base.len()..] {
            "" => Some(1),
            n => n
                .strip_prefix("-r")
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|n| *n > 1),
        }
    };
    let mut prior = 0;
    for sp in s.spawns.values().filter(|sp| made(sp)) {
        let matches = made_parts(&sp.request.why).is_some_and(|(_w, sl, p, at)| {
            p == pr && sl.eq_ignore_ascii_case(slug) && crate::pr_lifecycle::same_sha(&at, sha)
        });
        if matches {
            prior = prior.max(number(&sp.request.name).unwrap_or(1));
        }
    }
    // Tasks do not prune when spawns do. A first attempt whose record is gone still occupies
    // its deterministic task id, so the task titles count as attempts too. So does a task whose
    // id carries the attempt's name and is finished, whatever its title: assigning a fresh
    // attempt to that id would collide with it.
    let title = format!("review {slug}#{pr} at {short}");
    for (id, task) in &s.tasks {
        match number(id) {
            // An open one keeps the base name, so `due` sees its task and waits for it.
            Some(n) if task.title == title || task.state().is_terminal() => prior = prior.max(n),
            None if task.title == title => prior = prior.max(1),
            _ => {}
        }
    }
    prior
}

/// The reviewer agent's short name for this attempt: the first is `<prefix>rv<pr>-<sha8>`,
/// a re-asked one at the same sha gets `-r2`, `-r3` and so on. `s` is the shared fold, so the
/// host that asks and `merge`'s pre-spawn refusal derive the same name.
pub(crate) fn reviewer_name(
    s: &State,
    prefix: &str,
    worker: &str,
    slug: &str,
    pr: u64,
    sha: &str,
) -> String {
    let base = format!("{}rv{pr}-{}", prefix, &sha[..sha.len().min(8)]);
    match prior_attempts(s, worker, slug, pr, sha) + 1 {
        1 => base,
        n => format!("{base}-r{n}"),
    }
}

/// Whether this host process wrote the reviewer spawn and therefore owes its task writes. The
/// request's `host`/`session` name where the reviewer runs, not who wrote the spawn; the worker
/// named in its `why` carries the writer's session.
fn written_here(sp: &crate::state::Spawn, host: &str, session: &str) -> bool {
    sp.by == format!("host:{host}")
        && made_parts(&sp.request.why)
            .and_then(|(worker, ..)| agent_place(&worker).map(|place| place.1.to_string()))
            .is_some_and(|worker_session| worker_session == session)
}

/// This host's reviewers whose task is open and has no owner, as `TaskAssigned` to write: an
/// assignment that failed after its spawn and task were written (hub down, spool not empty) is
/// asked again each tick until the hub takes it.
pub fn unassigned(s: &State, host: &str, session: &str) -> Vec<(String, TaskAssigned)> {
    s.spawns
        .values()
        .filter(|sp| made(sp) && written_here(sp, host, session))
        .filter_map(|sp| {
            let task = task_of(sp);
            let t = s.tasks.get(&task)?;
            // A reviewer that came up and went down is not handed its task again.
            use crate::presence::Life;
            let down = matches!(
                s.life(&sp.request.agent, chrono::Utc::now()),
                Life::Down { .. } | Life::Gone { .. } | Life::Retired
            );
            (t.owner().is_none() && !t.state().is_terminal() && !down).then(|| {
                let a = TaskAssigned {
                    expect: None,
                    agent: sp.request.agent.clone(),
                    lead: sp.request.lead.clone(),
                };
                (task, a)
            })
        })
        .collect()
}

/// Why a fresh READY starts no reviewer: the host logs it once, and tells `tell` (the worker's
/// lead) when only the operator can unblock it (#487): with no spawn written, nothing else
/// would show it.
#[derive(Debug)]
pub struct Skip {
    pub why: String,
    pub tell: Option<String>,
    /// The `<owner/repo>`, `<pr>` a due review is for, when there is one: `serve` tells or logs
    /// nothing until GitHub calls that PR open (#610).
    pub pr: Option<(String, u64)>,
    /// `<host> <repo> <pr slug>#<pr>` when the skip is a claude reviewer refused for an untrusted folder:
    /// the tell's ref is then `TRUST_REF@` this, which the fold reads as a held cause (#585).
    pub trust: Option<Box<str>>,
    /// What stays the same while the reason does, when `why` does not: it carries a load that
    /// changes every tick. One key is told once (#1316). `None`: `why` itself is.
    pub key: Option<Box<str>>,
    /// A tell of its own about the PR at a head, sent once in place of the `BLOCKED` one, and
    /// only while the PR holds that head (#2830).
    pub ask: Option<Box<(crate::event::MsgSent, String)>>,
}

/// The key of a refusal that passes by itself: a host over its limits, a full cap, a quota.
const WAITS: &str = "waits";

impl Skip {
    /// Whether nothing but time is in the way: the host asks again every tick.
    fn waits(&self) -> bool {
        self.key
            .as_deref()
            .is_some_and(|k| k.split("; ").all(|part| part.ends_with(WAITS)))
    }

    /// The text to log and tell, the first time this refusal is seen for its PR and sha.
    fn first(&self, warned: &mut HashSet<String>) -> Option<String> {
        if !warned.insert(self.said()) {
            return None;
        }
        Some(if self.waits() {
            format!(
                "{}; the host retries by itself and says when it starts one",
                self.why
            )
        } else {
            self.why.clone()
        })
    }

    /// What `warned` keeps of it.
    fn said(&self) -> String {
        self.key.as_deref().unwrap_or(&self.why).to_string()
    }
}

/// How the keys of one PR's refusals at `sha` start.
fn refusal_key(slug: &str, pr: u64, sha: &str) -> String {
    format!("reviewer for {}#{pr} at {sha}: ", slug.to_ascii_lowercase())
}

impl From<String> for Skip {
    fn from(why: String) -> Self {
        Skip {
            why,
            tell: None,
            pr: None,
            trust: None,
            key: None,
            ask: None,
        }
    }
}

/// What `due` asks for: the reviewer's task, and the spawn that starts it.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub task: String,
    pub title: String,
    /// The pull request under review, checked still open before its reviewer is spawned: a
    /// durable READY of a PR closed outside `agent-fleet merge` must not resurrect one.
    pub repo: String,
    pub pr: u64,
    /// The READY's sha, checked to be a commit of the PR before the spawn (#1316).
    pub sha: String,
    pub request: SpawnRequested,
}

/// The worker facts a durable READY carries even after the worker's own spawn record prunes.
/// Reviewer attempts a recorded HEAD mismatch ended: `(agent, task)` of each. Neither an
/// attempt still live in the review state, nor one that went on to post at this sha — only
/// the stopped mismatch reporter. Its task is open on purpose: closing it while the attempt
/// was live would have ended the review `Gone` and let merge pass unreviewed.
fn mismatch_ended_attempts(s: &State) -> Vec<(String, String)> {
    use crate::pr_lifecycle::{PrLifecycle, ReviewState, same_sha};
    let mut out = Vec::new();
    for sp in s.spawns.values() {
        let Some((_, slug, pr, sha)) = crate::state::made_parts(&sp.request.why) else {
            continue;
        };
        let Some(PrLifecycle::Open(open)) = s.prs.get(&State::verdict_key(&slug, pr)) else {
            continue;
        };
        if !open.review_mismatches.iter().any(|m| same_sha(m, &sha)) {
            continue;
        }
        let agent = &sp.request.agent;
        let current = match &open.review {
            ReviewState::Requested { reviewer, .. } | ReviewState::Running { reviewer, .. } => {
                reviewer == agent
            }
            _ => false,
        };
        let posted = match &open.review {
            ReviewState::Reviewed {
                by, sha: at_sha, ..
            } if by == agent && same_sha(at_sha, &sha) => true,
            _ => open
                .recorded_reviews
                .iter()
                .any(|r| &r.by == agent && same_sha(&r.sha, &sha)),
        };
        if current || posted {
            continue;
        }
        out.push((agent.clone(), crate::state::task_of(sp)));
    }
    out
}

/// `(agent, task)` of mismatch-ended reviewer attempts whose task is still open. The re-due
/// stands in state before the host writes this close, so the late `ReviewerTaskClosed` is a
/// no-op in the lifecycle: the close frees the reviewer for #712's retire and nothing else.
pub(crate) fn mismatch_open_tasks(s: &State) -> Vec<(String, String)> {
    mismatch_ended_attempts(s)
        .into_iter()
        .filter(|(_, task)| s.tasks.get(task).is_some_and(|t| !t.state().is_terminal()))
        .collect()
}

/// Whether a reviewer attempt of this agent ended in a HEAD mismatch: its job is over as
/// surely as a posted review ends it (#712), so the host retires it on the same rule.
pub(crate) fn mismatch_ended(s: &State, agent: &str) -> bool {
    mismatch_ended_attempts(s).iter().any(|(a, _)| a == agent)
}

struct WorkerFacts {
    id: String,
    host: String,
    session: String,
    repo: String,
    profile: String,
    lead: Option<String>,
    /// The worktree and branch the worker's spawn was answered with (#569) — or, when that
    /// record is gone, a scanned tree of the same repository still at the PR head (#713).
    tree: Option<(String, String)>,
    /// The previous attempt at this sha stopped on a borrowed tree's HEAD mismatch: the retry
    /// borrows nothing, however well a tree fits now.
    force_light: bool,
}

/// The repository the worker of `ready` was spawned in: its spawn's (`sp`), since the tree is the
/// spawn's too, else the READY's own copy, kept because the spawn record prunes first. The host
/// that owes the reviewer and the merge gate that predicts it both ask here.
pub(crate) fn worker_repo<'a>(
    sp: Option<&'a crate::state::Spawn>,
    ready: &'a crate::pr_lifecycle::Ready,
) -> Option<&'a str> {
    sp.map(|sp| sp.request.repo.as_str())
        .or(ready.repo.as_deref())
}

/// The profile the worker of `ready` runs: the one its READY recorded, else its spawn's (`sp`).
pub(crate) fn worker_profile<'a>(
    sp: Option<&'a crate::state::Spawn>,
    ready: &'a crate::pr_lifecycle::Ready,
) -> Option<&'a str> {
    ready
        .profile
        .as_deref()
        .or_else(|| sp.map(|sp| sp.request.profile.as_str()))
}

/// A connected repository's fleet.toml and its `review_brief` template, read.
pub struct Repo {
    pub cfg: FleetConfig,
    pub brief: Option<String>,
    /// The `[review] also` files, the machine's and the base branch's: added to whatever brief is
    /// used.
    pub also: Vec<String>,
    /// The connected checkout on this host: scanned worktrees whose main checkout is this path
    /// belong to the repository, so one still at the PR head can be borrowed even when the
    /// author's spawn record is gone (#713).
    pub dir: std::path::PathBuf,
}

/// A scanned worktree of the repository checked out at `dir` whose HEAD is the PR head right
/// now, for when the author's spawn record is gone or pruned (#713): the scan still knows the
/// tree, and the live `rev-parse` is the spawn-time check the borrow depends on. Detached
/// trees are skipped — a light review tree of an earlier attempt is not the author's branch —
/// and so is anything the live check cannot confirm.
fn scan_borrow(
    s: &State,
    host: &str,
    dir: &Path,
    sha: &str,
    implementers: &[String],
) -> Option<(String, String)> {
    let want = crate::scan::real(&dir.to_string_lossy());
    s.worktrees
        .values()
        .filter(|w| w.state.host == host)
        // Whose tree matters as much as where it points: the scan lists every worktree,
        // including the main checkout an in-place author — or the operator — works in.
        // Only a herdr-linked tree the fleet itself made for the worker (or a predecessor it
        // inherited the work from) is the author's; its spawn marker outlives the record.
        .filter(|w| w.state.herdr && w.state.path != w.state.repo)
        .filter(|w| w.state.repo == want || w.state.repo == dir.to_string_lossy().as_ref())
        .filter(|w| crate::pr_lifecycle::same_sha(&w.state.head, sha))
        .filter_map(|w| {
            w.state
                .branch
                .clone()
                .map(|branch| (w.state.path.clone(), branch))
        })
        .find(|(path, _)| {
            crate::scan::marked_agent(path).is_some_and(|marked| implementers.contains(&marked))
                && tree_at_head(path, sha)
        })
}

/// The reviewers to spawn now for agents spawned on `host` in `session` (one host process per
/// session, so only one of them asks): one per durable READY whose worker profile names a
/// `review` profile and whose lifecycle still owes the spawn. The lifecycle, not
/// `State.reports`, is the evidence: a later ordinary tell cannot erase it, and it does not
/// age out while the PR waits. `Err` says why a READY that should start one cannot. `repos`:
/// every repository connected on this host, by slug.
pub fn due(
    s: &State,
    host: &str,
    session: &str,
    repos: &BTreeMap<String, Repo>,
) -> Vec<Result<Want, Skip>> {
    use crate::pr_lifecycle::{PrLifecycle, ReviewState, same_sha};
    let mut out = Vec::new();
    for (key, lifecycle) in &s.prs {
        let PrLifecycle::Open(open) = lifecycle else {
            continue;
        };
        let ReviewState::Due {
            sha: due_sha,
            worker,
            ..
        } = &open.review
        else {
            continue;
        };
        let Some(ready) = open.ready.as_ref().filter(|r| same_sha(&r.sha, due_sha)) else {
            continue;
        };
        let Some((slug, pr)) = pr_of(key, "") else {
            continue;
        };
        let Some((worker_host, worker_session)) = agent_place(worker) else {
            continue;
        };
        if worker_host != host || worker_session != session {
            continue;
        };
        let sp = find_spawn(s, worker);
        let ready_lead = ready.lead.clone().or_else(|| {
            sp.and_then(|sp| sp.request.lead.clone())
                .or_else(|| sp.map(|sp| sp.by.clone()))
        });
        // This host owes the spawn and merge waits for it: a skip here tells the lead (#509).
        let owed = |why: String| {
            Err(Skip {
                why: format!("reviewer for {slug}#{pr} not started: {why}"),
                tell: Some(lead_of(s, worker, ready_lead.clone())),
                pr: Some((slug.clone(), pr)),
                trust: None,
                key: None,
                ask: None,
            })
        };
        let Some(worker_repo) = worker_repo(sp, ready).map(str::to_string) else {
            out.push(owed(format!("{worker}'s repository is unknown")));
            continue;
        };
        let Some(repo) = repos.get(&worker_repo) else {
            out.push(owed(format!("{worker_repo} is not connected on {host}")));
            continue;
        };
        let Some(profile) = worker_profile(sp, ready).map(str::to_string) else {
            continue;
        };
        let Some(rvs) = repo
            .cfg
            .profiles
            .get(&profile)
            .map(|p| &p.review)
            .filter(|r| !r.is_empty())
        else {
            continue;
        };
        if let Some(named) = named_reviewer(s, open, Utc::now()) {
            let at = (slug.as_str(), pr, ready.sha.as_str());
            let lead = lead_of(s, worker, ready_lead.clone());
            out.push(Err(named_word(at, named, lead)));
            if named.1.holds() {
                continue;
            }
        }
        let in_place = sp.is_some_and(|sp| sp.request.in_place);
        let mut tree = sp.and_then(|sp| {
            let r = sp.result().filter(|r| r.ok && !sp.request.in_place)?;
            Some((r.worktree.clone()?, sp.branch().to_string()))
        });
        // Borrow more often (#713): the spawn record prunes long before the PR is merged, but
        // the scan still knows the author's tree. An in-place author works in the host's own
        // checkout; that is never borrowed, so no scan substitutes for it either.
        if tree.is_none() && !in_place {
            let implementers: Vec<String> = std::iter::once(worker.clone())
                .chain(open.implementer_predecessors.iter().cloned())
                .collect();
            tree = scan_borrow(s, worker_host, &repo.dir, &ready.sha, &implementers);
        }
        let facts = WorkerFacts {
            id: worker.clone(),
            host: worker_host.into(),
            session: worker_session.into(),
            repo: worker_repo,
            profile,
            lead: ready_lead,
            tree,
            force_light: open.review_mismatches.iter().any(|s| same_sha(s, due_sha)),
        };
        out.push(
            pick(s, &facts, repos, rvs, (&slug, pr, &ready.sha)).map_err(|mut e| {
                e.pr = Some((slug.clone(), pr));
                e.key = e
                    .key
                    .map(|k| format!("{}{k}", refusal_key(&slug, pr, &ready.sha)).into());
                e
            }),
        );
    }
    // A malformed READY cannot key a lifecycle, so reports are still scanned — only to say
    // what is wrong. They never prove a valid review is due; the lifecycle alone does that.
    for (id, report) in &s.reports {
        if !report.kind.eq_ignore_ascii_case("READY")
            || s.pr_in(&report.reference, &report.text).is_some() && sha_of(&report.text).is_some()
        {
            continue;
        }
        let Some(sp) =
            find_spawn(s, id).filter(|sp| sp.request.host == host && sp.request.session == session)
        else {
            continue;
        };
        let Some(repo) = repos.get(&sp.request.repo) else {
            continue;
        };
        if repo
            .cfg
            .profiles
            .get(&sp.request.profile)
            .is_none_or(|p| p.review.is_empty())
        {
            continue;
        }
        out.push(Err(Skip::from(format!(
            "{id} READY names no <owner>/<repo>#<pr> and sha: {} {}",
            report.reference, report.text
        ))));
    }
    out.retain(|w| match w {
        Ok(w) => {
            !s.tasks.contains_key(&w.task)
                && !s.agents.contains_key(&w.request.agent)
                && !s
                    .spawns
                    .values()
                    .any(|x| x.request.agent == w.request.agent)
        }
        Err(_) => true,
    });
    out
}

/// A new sha handed to the reviewer that already reviewed the PR (#454): the tell that gives it
/// the delta, and the event that moves the lifecycle.
pub(crate) struct Handoff {
    pub tell: crate::event::MsgSent,
    pub event: crate::event::ReviewHandoff,
}

/// Whether a PR's named reviewer sees to the review.
#[derive(Clone, Copy, PartialEq)]
enum NamedIs {
    Up,
    /// Not up yet: it is asked once it is, for a tell before that may be lost.
    Starting,
    /// Why it cannot review now.
    Cannot(&'static str),
}

impl NamedIs {
    /// While it holds, the host starts no reviewer of its own and hands none the new head (#2830).
    fn holds(self) -> bool {
        matches!(self, Self::Up | Self::Starting)
    }
}

/// The PR's named reviewer and how it stands. `None`: none is named, or the named one may not
/// review this PR.
fn named_reviewer<'a>(
    s: &State,
    open: &'a crate::pr_lifecycle::OpenPr,
    now: DateTime<Utc>,
) -> Option<(&'a str, NamedIs)> {
    use crate::event::AgentState;
    use crate::state::Coming;
    let n = open.named_reviewer.as_ref()?;
    if crate::pr_lifecycle::naming_refused(open, &n.reviewer, &n.by).is_some() {
        return None;
    }
    let state = s.agents.get(&n.reviewer).map(|a| a.state);
    let is = match state {
        _ if s.retire_open(&n.reviewer) => NamedIs::Cannot("is being retired"),
        None => match s.coming(&n.reviewer, now) {
            Coming::Starting => NamedIs::Starting,
            Coming::Overdue => NamedIs::Cannot("did not come up"),
            Coming::Failed => NamedIs::Cannot("could not be started"),
            Coming::HostDown => NamedIs::Cannot("is not up, and its host is down"),
            Coming::Gone => NamedIs::Cannot("is gone"),
        },
        Some(AgentState::Idle | AgentState::Working | AgentState::Done) => NamedIs::Up,
        Some(AgentState::Blocked) => NamedIs::Cannot("is blocked"),
        Some(AgentState::Unknown) => NamedIs::Cannot("cannot be read"),
    };
    Some((&n.reviewer, is))
}

/// What the host says instead of, or beside, its own reviewer of `slug#pr` at `sha`: the named
/// one is asked, or the lead hears why it cannot be. Of one that is starting only the log says it.
fn named_word(
    (slug, pr, sha): (&str, u64, &str),
    (name, is): (&str, NamedIs),
    lead: String,
) -> Skip {
    let (to, kind, key, text) = match is {
        NamedIs::Starting => {
            return Skip {
                why: format!(
                    "{name}, named to review {slug}#{pr}, is starting: it is asked once it is up, and the host starts none"
                ),
                tell: None,
                pr: Some((slug.to_string(), pr)),
                trust: None,
                key: Some(format!("named starts {name} {slug}#{pr} {sha}").into()),
                ask: None,
            };
        }
        NamedIs::Up => (
            name.to_string(),
            crate::event::TellKind::Review.wire(),
            format!("named {name} {slug}#{pr} {sha}"),
            format!(
                "{slug}#{pr} is ready at {sha}: you are its named reviewer, so the host starts none. \
                 Review it (`git fetch origin`), post ONE comment on the PR whose last line is exactly \
                 `REVIEW: {sha} <n findings>`, never push or merge, then \
                 `agent-fleet review-posted {slug}#{pr} {sha} <n>`."
            ),
        ),
        NamedIs::Cannot(why) => (
            lead,
            "INFO",
            format!("named cannot {name} {slug}#{pr} {sha}"),
            format!(
                "{name}, named to review {slug}#{pr}, {why}: the host sees to the review itself at {}",
                crate::pr_lifecycle::short_sha(sha)
            ),
        ),
    };
    let tell = crate::event::MsgSent {
        to,
        kind: kind.into(),
        reference: format!("{slug}#{pr}"),
        text: text.clone(),
        closes: Vec::new(),
        group: None,
        answer_by: None,
    };
    Skip {
        why: text,
        tell: None,
        pr: Some((slug.to_string(), pr)),
        trust: None,
        key: Some(key.into()),
        ask: Some(Box::new((tell, sha.to_string()))),
    }
}

/// The sha of the newest recorded review of an open PR that is not `sha`: what a second reading
/// starts from (#2823).
fn read_before<'a>(s: &'a State, slug: &str, pr: u64, sha: &str) -> Option<&'a str> {
    let reviews = &s.open_pr(slug, pr)?.recorded_reviews;
    let last = reviews.last()?;
    (!crate::pr_lifecycle::same_sha(&last.sha, sha)).then_some(last.sha.as_str())
}

/// The handoffs this host owes: a PR whose review is `Due` at a new sha, whose worker is this
/// host's, and whose last reviewer is still up here (working, idle or done; no retire asked, not
/// blocked or unreadable), and whose earlier spawn is still on record. Anything else is the
/// ordinary cold spawn of `due`. The reviewer is told the old and new sha so it reviews the
/// delta; the old sha is the one it last reviewed, else the one it was spawned for.
pub(crate) fn handoffs(s: &State, host: &str, session: &str) -> Vec<Handoff> {
    use crate::event::AgentState;
    use crate::pr_lifecycle::{PrLifecycle, ReviewState, same_sha, short_sha};
    let mut out = Vec::new();
    for (key, lifecycle) in &s.prs {
        let PrLifecycle::Open(open) = lifecycle else {
            continue;
        };
        let (ReviewState::Due { sha, worker, .. }, Some(reviewer)) =
            (&open.review, &open.last_reviewer)
        else {
            continue;
        };
        if !open
            .ready
            .as_ref()
            .is_some_and(|r| r.worker == *worker && same_sha(&r.sha, sha))
            || agent_place(worker) != Some((host, session))
            || !crate::pr_lifecycle::independent_reviewer(open, reviewer, worker)
        {
            continue;
        }
        if named_reviewer(s, open, Utc::now()).is_some_and(|(_, is)| is.holds()) {
            continue;
        }
        let Some((slug, pr)) = pr_of(key, "") else {
            continue;
        };
        let up = s.agents.get(reviewer).is_some_and(|a| {
            a.host == host
                && matches!(
                    a.state,
                    AgentState::Idle | AgentState::Working | AgentState::Done
                )
        });
        let retiring = s.retire_open(reviewer);
        // The spawn that made the reviewer for this PR, while its record lasts.
        let Some((spawn, sp, spawned_at)) = s.spawns.iter().find_map(|(id, sp)| {
            let (_, slug2, pr2, at) = made_parts(&sp.request.why).filter(|_| made(sp))?;
            (sp.request.agent == *reviewer
                && slug2.eq_ignore_ascii_case(&slug)
                && pr2 == pr
                && sp.result().is_some_and(|r| r.ok))
            .then(|| (id.clone(), sp, at))
        }) else {
            continue;
        };
        if !up || retiring {
            continue;
        }
        let old = open
            .recorded_reviews
            .iter()
            .rev()
            .find(|r| r.by == *reviewer)
            .map_or(spawned_at, |r| r.sha.clone());
        if same_sha(&old, sha) {
            continue;
        }
        let text = format!(
            "{slug}#{pr} moved from {} to {sha}: review only the delta (`git fetch origin`, then \
             `git diff {old} {sha}`; the first review stands for the rest). Post ONE comment on the PR whose last \
             line is exactly `REVIEW: {sha} <n findings>`, never a VERDICT, never push or merge, then \
             `agent-fleet review-posted {slug}#{pr} {sha} <n>`.",
            short_sha(&old)
        );
        out.push(Handoff {
            tell: crate::event::MsgSent {
                to: reviewer.clone(),
                kind: crate::event::TellKind::Review.wire().into(),
                reference: format!("{slug}#{pr}"),
                text,
                closes: Vec::new(),
                group: None,
                answer_by: None,
            },
            event: crate::event::ReviewHandoff {
                repo: slug,
                pr,
                sha: sha.clone(),
                reviewer: reviewer.clone(),
                spawn,
                task: task_of(sp),
            },
        });
    }
    out
}

/// Where a reviewer goes, and whether it borrows the author's worktree.
pub(crate) struct Placement {
    pub host: String,
    /// True when the reviewer gets a fresh worktree of its own; false when it borrows the author's.
    pub fresh: bool,
}

/// The host and tree a reviewer of `prof` gets. The reviewer borrows the author's tree on the
/// author's host (#569) only when that tree can hold the PR: the same repository, and no host
/// pin; a submodule checkout inside it is never borrowed (#756). A pin elsewhere, or a PR of another repository, instead
/// gives the reviewer its own fresh worktree on the pinned or author's host (#616). Claude Code
/// asks "Is this a project you trust?" in a checkout it was never told to trust, and the fleet
/// never answers (#487): a claude reviewer goes only where the target host's last `host.health`
/// does not list `repo` in `claude_untrusted`.
pub(crate) fn reviewer_place(
    s: &State,
    (kind, pin): (&str, Option<&str>),
    worker_host: &str,
    checkout_repo: &str,
    borrowable_tree: bool,
) -> Result<Placement, String> {
    let pinned = pin.filter(|p| *p != worker_host);
    let host = pinned.unwrap_or(worker_host).to_string();
    // The light form is the universal fallback (#713): a tree that cannot be borrowed — a pin
    // elsewhere, a PR of another repository, a missing tree or one
    // at the wrong commit — never blocks the review; it moves it into the reviewer's own
    // detached worktree at the PR head.
    let fresh = pinned.is_some() || !borrowable_tree;
    // A pinned spawn runs nowhere but its pin. Before writing it, the pin must be known here
    // and must connect the checkout the request will name; otherwise that host can only fail it.
    if pinned.is_some() {
        let Some(report) = s.hosts.get(&host) else {
            return Err(format!(
                "the review profile is pinned to {host}, and {host} has not reported its repositories"
            ));
        };
        if !report
            .repos
            .iter()
            .any(|r| r.eq_ignore_ascii_case(checkout_repo))
        {
            return Err(format!(
                "the review profile is pinned to {host}, and {host} does not connect {checkout_repo}"
            ));
        }
    }
    // Slugs compare as GitHub's do; `want` spells the request as the target host does (#629).
    if untrusted(s, kind, &host, checkout_repo) {
        return Err(format!(
            "{CLAUDE_WOULD_ASK} {checkout_repo} on {host}, and the fleet never answers: the operator runs `claude` once in its checkout there and accepts its question about the folder"
        ));
    }
    Ok(Placement { host, fresh })
}

/// A fresh reviewer's host under the machine-pressure limits an implementer's spawn is held to
/// (#747): the placed host while it is under them (a pin that is over them refuses); else the author's
/// host, then the least-loaded host that reports fresh stats and connects `repo`. A borrowed
/// tree stays where it is, and so does a host with no stats (as in `choose_host`). `Err` when
/// none is under the limits: the next tick asks again.
fn relieve(
    s: &State,
    cfg: &FleetConfig,
    place: Placement,
    (kind, quota): (&str, &str),
    (worker_host, repo, pinned): (&str, &str, bool),
) -> Result<Placement, String> {
    let cannot = crate::spawn::no_start(s, &place.host);
    let over = crate::spawn::host_pressure(cfg, s, &place.host);
    if !place.fresh || (over.is_empty() && cannot.is_none()) {
        return Ok(place);
    }
    // A pin is strict, as in `choose_host`: overload refuses, never reroutes.
    if pinned {
        if let Some(why) = &cannot {
            return Err(why.clone());
        }
        return Err(format!(
            "host {} (the review profile's pin) is over its spawn limits: {}",
            place.host,
            over.join("; ")
        ));
    }
    let now = Utc::now();
    let mut others: Vec<&String> = s
        .hosts
        .iter()
        .filter(|(h, r)| {
            **h != place.host
                && now - r.ts <= crate::spawn::HOST_DOWN_AFTER
                && r.machine.is_some()
                && r.repos.iter().any(|x| x.eq_ignore_ascii_case(repo))
        })
        .map(|(h, _)| h)
        .collect();
    others.sort_by_key(|h| {
        (
            **h != worker_host,
            (s.hosts[*h].load5_per_core().unwrap_or(f64::MAX) * 1000.0) as i64,
        )
    });
    for h in others {
        if crate::spawn::no_start(s, h).is_none()
            && crate::spawn::host_pressure(cfg, s, h).is_empty()
            && crate::spawn::quota_gate(cfg, s, h, quota, now).is_none()
            && !untrusted(s, kind, h, repo)
        {
            return Ok(Placement {
                host: h.clone(),
                fresh: true,
            });
        }
    }
    if let Some(why) = cannot {
        return Err(format!(
            "{why} No other host that connects {repo} can take the review."
        ));
    }
    Err(format!(
        "host {} is over its spawn limits ({}) and no other host that connects {repo} is under them",
        place.host,
        over.join("; ")
    ))
}

/// Whether a `kind` reviewer in `repo` on `host` would meet Claude Code's trust dialog (#487).
pub(crate) fn untrusted(s: &State, kind: &str, host: &str, repo: &str) -> bool {
    crate::program::start::claude_setup(kind)
        && s.hosts
            .get(host)
            .and_then(|x| x.claude_untrusted.as_ref())
            .is_some_and(|u| u.iter().any(|r| r.eq_ignore_ascii_case(repo)))
}

/// `git rev-parse HEAD` of `tree` is the commit under review: the live spawn-time check the
/// borrowed form depends on (#713). Neither a spawn record's nor a scan's word for it is fresh
/// — the author may have moved the tree since either was written.
pub(crate) fn tree_at_head(tree: &str, sha: &str) -> bool {
    let out = std::process::Command::new("git")
        .args(["-C", tree, "rev-parse", "HEAD"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output();
    match out {
        Ok(o) if o.status.success() => {
            crate::pr_lifecycle::same_sha(String::from_utf8_lossy(&o.stdout).trim(), sha)
        }
        _ => false,
    }
}

/// The worktree paragraph of a reviewer's brief. The light tree (#713) is the spawn's own:
/// already detached at the PR's commit, retired with the reviewer, and provisioned by the
/// repository's ready hook only when the review profile opted in with `review_ready`.
fn tree_brief(fresh: bool, worker: &str, provisioned: bool) -> String {
    if fresh {
        let ready = if provisioned {
            "The repository's ready hook ran in it, so a review that builds or runs the gates has what it needs."
        } else {
            "The repository's ready hook did not run in it, so nothing is installed: if this review must build or run the gates and cannot, say so in your review comment rather than provisioning the tree yourself."
        };
        format!(
            "You work in your own light review worktree, not {worker}'s: it is already checked out at the PR's commit with a detached HEAD, nothing else uses it, and it is retired with you. {ready}

Never commit, push, stash, reset or edit anything in this tree; leave `git status` as you found it."
        )
    } else {
        format!(
            "You work in {worker}'s own worktree, which is theirs: they may still be working in it.

Never check out, switch, commit, stash, reset or edit anything in this tree; leave `git status` as you found it."
        )
    }
}

/// Who hears about `worker`'s review: its current lead, else the READY's, else the coordinator.
fn lead_of(s: &State, worker: &str, ready_lead: Option<String>) -> String {
    s.roles
        .get(worker)
        .and_then(|r| r.lead.clone())
        .or(ready_lead)
        .unwrap_or_else(|| crate::event::COORDINATOR.into())
}

/// The reviewer for a READY (#564): the first of the author's profile's `review` candidates that
/// is not the author's own profile and has a seat under its `cap`, quota and trust on its host
/// (`want` checks trust and placement). The host is always the author's (#569) unless the
/// candidate pins one, so there is no host fallback. Each skipped candidate goes into the spawn's
/// `why`; when none can take it, the one `Skip` names every candidate and its reason, and the
/// next tick asks again, so a READY of any age keeps retrying while the PR is open at that sha.
fn pick(
    s: &State,
    w: &WorkerFacts,
    repos: &BTreeMap<String, Repo>,
    rvs: &[String],
    target: (&str, u64, &str),
) -> Result<Want, Skip> {
    let (slug, pr, sha) = target;
    let cfg = &repos[&w.repo].cfg;
    let now = Utc::now();
    let mut skipped = Vec::new();
    // The same refusals without what changes every tick (#1316).
    let mut keys = Vec::new();
    let mut last: Option<Skip> = None;
    let mut attempts = 0;
    let mut trusted_out = 0;
    // #2823: with `[classes]`, a reader never goes down a class. Only the candidates that may
    // read, another profile than the author's first; the author's own where it alone is left.
    let classed = !cfg.classes.is_empty();
    let order: Vec<&String> = if classed {
        for rv in rvs.iter().filter(|r| !cfg.may_read(r)) {
            skipped.push(format!("{rv} skipped: not of a reader's class"));
            keys.push(format!("{rv} other class"));
        }
        let (others, own): (Vec<&String>, Vec<&String>) =
            (rvs.iter().filter(|r| cfg.may_read(r))).partition(|r| **r != w.profile);
        match others.is_empty() {
            true => own,
            false => others,
        }
    } else {
        rvs.iter().collect()
    };
    for rv in order {
        if !classed && *rv == w.profile {
            skipped.push(format!("{rv} skipped: it is the author's profile"));
            continue;
        }
        let prof = &cfg.profiles[rv];
        let cap = prof.cap.filter(|c| {
            crate::spawn::profile_load(s, rv, &w.repo).max(crate::spawn::profile_load(s, rv, slug))
                >= *c as usize
        });
        if let Some(c) = cap {
            skipped.push(format!("{rv} skipped: at cap {c}"));
            keys.push(format!("{rv} {WAITS}"));
            continue;
        }
        let on = prof.host.as_deref().unwrap_or(&w.host);
        if let Some(reason) =
            crate::spawn::quota_gate(cfg, s, on, &crate::fleet_config::quota_kind(prof), now)
                .or_else(|| s.profile_held(on, rv, now))
        {
            skipped.push(format!("{rv} skipped: {reason} on {on}"));
            keys.push(format!("{rv} {WAITS}"));
            continue;
        }
        attempts += 1;
        match want(s, w, repos, rv, target) {
            Ok(mut ok) => {
                if !skipped.is_empty() {
                    ok.request.why = format!("{}; {}", ok.request.why, skipped.join("; "));
                }
                return Ok(ok);
            }
            Err(sk) => {
                let reason = sk
                    .why
                    .split_once(" not started: ")
                    .map_or(sk.why.as_str(), |x| x.1);
                skipped.push(format!("{rv} skipped: {reason}"));
                keys.push(format!("{rv} {}", sk.key.as_deref().unwrap_or(reason)));
                trusted_out += usize::from(sk.trust.is_some());
                last = Some(sk);
            }
        }
    }
    // One real attempt, the rest never tried: its refusal stands as it was (and keeps the
    // trust held cause, #585).
    if attempts == 1 && rvs.len() == 1 {
        return Err(last.expect("one attempt failed"));
    }
    let lead = lead_of(s, &w.id, w.lead.clone());
    Err(Skip {
        why: format!(
            "reviewer for {slug}#{pr} at {} not started: {}",
            &sha[..sha.len().min(8)],
            skipped.join("; ")
        ),
        tell: Some(lead),
        pr: None,
        trust: last
            .and_then(|l| l.trust)
            .filter(|_| trusted_out == attempts),
        key: (!keys.is_empty()).then(|| keys.join("; ").into()),
        ask: None,
    })
}

/// The routing facts of a reviewer profile, as one repository's fleet.toml defines them.
#[derive(Debug, Clone, Default)]
pub struct RouteProfile {
    pub kind: String,
    pub prefix: String,
    pub host: Option<String>,
    pub review_ready: bool,
}

impl From<&crate::fleet_config::Profile> for RouteProfile {
    fn from(p: &crate::fleet_config::Profile) -> Self {
        Self {
            kind: p.kind.clone(),
            prefix: p.prefix.clone(),
            host: p.host.clone(),
            review_ready: p.review_ready,
        }
    }
}

/// Where a fresh reviewer's worktree goes and which repository's profile spawns it.
#[derive(Debug, Clone)]
pub struct Route {
    /// The repository to spawn in, spelled as the executing host's checkout spells it.
    pub repo: String,
    pub profile: RouteProfile,
}

/// The one place that picks the reviewer's checkout and profile; `want` spawns what it says and
/// `merge` predicts from it, so the two cannot diverge. A fresh reviewer's worktree is in the
/// PR's repository when the writer has it loaded with the review profile (the spawn reads the
/// profile, and `auto_retire` its `[idle]`, from there), else in the worker's repository,
/// fetching the PR there. `loaded(slug)` is that repository's slug as spelled by the writer's
/// checkout, with the review profile its config defines; none when it is not connected or its
/// config did not load. Slugs compare as GitHub's do. None: the worker's repository has no
/// such profile.
pub fn route<'a>(
    s: &State,
    (worker_host, worker_repo): (&str, &str),
    pr_repo: &str,
    loaded: impl Fn(&str) -> Option<(&'a str, RouteProfile)>,
) -> Option<Route> {
    let at = loaded(pr_repo);
    let worker = || loaded(worker_repo);
    let (mut repo, mut prof) = match at {
        Some((k, p)) => (k.to_string(), p),
        None => {
            let (k, p) = worker()?;
            (k.to_string(), p)
        }
    };
    // The preference above is for the writing host's checkout. A pinned reviewer runs on its
    // pin instead; when that host connects the worker's repository but not the PR's, the fresh
    // worktree belongs in the repository it can actually open and fetches the pull ref there.
    if let Some(pin) = prof.host.as_deref().filter(|p| *p != worker_host)
        && !repo.eq_ignore_ascii_case(worker_repo)
        && let Some(report) = s.hosts.get(pin)
        && !report.repos.iter().any(|r| r.eq_ignore_ascii_case(&repo))
        && report
            .repos
            .iter()
            .any(|r| r.eq_ignore_ascii_case(worker_repo))
    {
        let (k, p) = worker()?;
        (repo, prof) = (k.to_string(), p);
    }
    // The executing host finds its checkout by the request's exact spelling: use its own.
    if let Some(own) = s
        .hosts
        .get(prof.host.as_deref().unwrap_or(worker_host))
        .and_then(|h| h.repos.iter().find(|r| r.eq_ignore_ascii_case(&repo)))
    {
        repo = own.clone();
    }
    Some(Route {
        repo,
        profile: prof,
    })
}

/// `slug` as `repos` spells it, with the profile `rv` its config defines: what `route` asks.
fn loaded_in<'a>(
    repos: &'a BTreeMap<String, Repo>,
    rv: &str,
    slug: &str,
) -> Option<(&'a str, RouteProfile)> {
    let (r, x) = repos.iter().find(|(r, _)| r.eq_ignore_ascii_case(slug))?;
    Some((r, x.cfg.profiles.get(rv)?.into()))
}

/// Where the tree of a reviewer that a lead asks for in another repository than the PR's belongs.
#[derive(Debug, PartialEq)]
pub enum Belongs {
    /// Where it was asked for: the PR's own repository, or one the host does not serve or has not
    /// reported yet.
    Here,
    /// In the PR's repository, as the host spells it: it can start a reviewer there.
    ThePrs(String),
    /// Where it was asked for, though the host serves the PR's repository: why that one starts no
    /// reviewer.
    HereSince(String),
}

/// Asked of `route`, as for a reviewer the host starts by itself (#2882). `asked`: the repository
/// of the spawn, and its profile `rv` there. `checkouts`: this machine's, where the PR
/// repository's fleet.toml is read: a host's report names no profiles.
pub fn belongs(
    s: &State,
    host: &str,
    (asked, rv, profile): (&str, &str, &crate::fleet_config::Profile),
    pr_repo: &str,
    checkouts: &BTreeMap<String, std::path::PathBuf>,
    machine: Option<&Path>,
) -> Belongs {
    let same = |r: &&String| r.eq_ignore_ascii_case(pr_repo);
    let served = s.hosts.get(host).and_then(|h| h.repos.iter().find(same));
    let Some(served) = served.filter(|_| !asked.eq_ignore_ascii_case(pr_repo)) else {
        return Belongs::Here;
    };
    let Some((slug, dir)) = checkouts.iter().find(|(r, _)| same(r)) else {
        return Belongs::HereSince(format!(
            "this machine has no checkout of {served}, so it is not known whether it can start a reviewer"
        ));
    };
    let repos = match load(dir, machine) {
        Ok((repo, _)) => BTreeMap::from([(slug.clone(), repo)]),
        Err(e) => {
            let why = format!("{e:#}").replace('\n', " ");
            return Belongs::HereSince(format!("the fleet.toml of {served} does not load: {why}"));
        }
    };
    let at = route(s, (host, asked), pr_repo, |k| {
        if k.eq_ignore_ascii_case(asked) {
            return Some((asked, profile.into()));
        }
        loaded_in(&repos, rv, k)
    });
    if at.is_some_and(|r| r.repo.eq_ignore_ascii_case(pr_repo)) {
        return Belongs::ThePrs(served.clone());
    }
    Belongs::HereSince(match loaded_in(&repos, rv, pr_repo) {
        None => format!("the fleet.toml of {served} has no review profile `{rv}`"),
        Some(_) => format!("its profile `{rv}` is pinned to a host that does not serve {served}"),
    })
}

fn want(
    s: &State,
    w: &WorkerFacts,
    repos: &BTreeMap<String, Repo>,
    rv: &str,
    (slug, pr, sha): (&str, u64, &str),
) -> Result<Want, Skip> {
    let worker = w.id.as_str();
    let repo = &repos[&w.repo];
    // A PR of another repository never borrows a submodule checkout inside the worker's tree
    // (#756): Claude never trusted that path, so the reviewer stopped at the folder-trust prompt.
    // It gets a fresh worktree of the PR's own repository instead.
    let Route {
        repo: spawn_repo,
        profile: prof,
    } = route(s, (&w.host, &w.repo), slug, |k| loaded_in(repos, rv, k))
        .expect("due() only wants a reviewer the worker repository's profile names");
    let sha8 = &sha[..sha.len().min(8)];
    let name = reviewer_name(s, &prof.prefix, worker, slug, pr, sha);
    if let Some(why) = name_problem(&name) {
        return Err(format!("reviewer for {slug}#{pr}: {why}").into());
    }
    let lead = lead_of(s, worker, w.lead.clone());
    let skip = |why: String| Skip {
        why: format!("reviewer for {slug}#{pr} at {sha8} not started: {why}"),
        tell: Some(lead.clone()),
        pr: None,
        trust: None,
        key: None,
        ask: None,
    };
    // The spawn-time check (#713): the author's tree is borrowed only while its HEAD is the PR
    // head right now. A tree that moved — or whose record is stale — is not a failed review
    // waiting to happen; the reviewer gets the light form instead.
    let borrowable_tree = if slug.eq_ignore_ascii_case(&w.repo) {
        !w.force_light
            && w.tree
                .as_ref()
                .is_some_and(|(tree, _)| tree_at_head(tree, sha))
    } else {
        false
    };
    let opened_repo = spawn_repo.as_str();
    let place = reviewer_place(
        s,
        (&prof.kind, prof.host.as_deref()),
        &w.host,
        opened_repo,
        borrowable_tree,
    )
    .map_err(|why| {
        let mut sk = skip(why);
        let on = prof
            .host
            .as_deref()
            .filter(|p| *p != w.host)
            .unwrap_or(&w.host);
        if untrusted(s, &prof.kind, on, opened_repo) {
            sk.trust = Some(format!("{on} {opened_repo} {slug}#{pr}").into());
        }
        sk
    })?;
    let quota = crate::fleet_config::quota_kind(&repo.cfg.profiles[rv]);
    let pinned = prof.host.is_some();
    let place = relieve(
        s,
        &repo.cfg,
        place,
        (&prof.kind, &quota),
        (&w.host, opened_repo, pinned),
    )
    .map_err(|why| Skip {
        key: Some(WAITS.into()),
        ..skip(why)
    })?;
    let (tree, branch) = if place.fresh {
        (None, name.clone())
    } else {
        let (tree, branch) = w
            .tree
            .clone()
            .ok_or_else(|| skip(format!("{worker} has no worktree of its own to review in")))?;
        (Some(tree), branch)
    };
    let host = place.host;
    let remote = if !place.fresh || slug.eq_ignore_ascii_case(&spawn_repo) {
        "origin".to_string()
    } else {
        format!("https://github.com/{slug}.git")
    };
    let tree_brief = tree_brief(place.fresh, worker, prof.review_ready);
    let agent = format!("agent:{host}/{}/{name}", w.session);
    let task = format!("task:{}/{name}", task_project(&spawn_repo));
    let mut vals = repo.cfg.vars.clone();
    for (k, v) in [
        ("NAME", name.as_str()),
        ("SLUG", slug),
        ("REMOTE", &remote),
        ("PR", &pr.to_string()),
        ("SHA", sha),
        ("SHA8", sha8),
        ("WORKER", worker),
        ("LEAD", &lead),
        ("TASK", &task),
        ("TREE", tree_brief.as_str()),
    ] {
        vals.insert(k.into(), v.into());
    }
    let template = repo.brief.as_deref().unwrap_or(GENERIC);
    let mut brief = render(template, &vals)
        .map_err(|e| Skip::from(format!("reviewer brief for {slug}#{pr}: {e:#}")))?;
    for also in &repo.also {
        brief.push_str("\n\n");
        brief.push_str(also);
    }
    if let Some(old) = read_before(s, slug, pr, sha) {
        brief.push_str(&format!(
            "\n\nThis pull request was already reviewed at {old}: review only what changed since \
             (`git diff {old} {sha}`), say of each finding of that first review whether it is \
             settled, and the first review stands for the rest. Where {old} is no \
             ancestor of {sha}, review it whole."
        ));
    }
    // A custom brief written before @@TREE@@ existed still describes the borrowed-tree case; in a
    // fresh tree it must first learn how to reach the PR's commit.
    let brief = if place.fresh && !template.contains("@@TREE@@") {
        format!(
            "{tree_brief}

{brief}"
        )
    } else {
        brief
    };
    let brief = match crate::forge::remote_of(slug) {
        Some(server) => format!("{brief}\n\n{}", crate::brief::server(slug, &server)),
        None => brief,
    };
    // The evidence command is protocol, not house style: even a repository's custom
    // review_brief must write it before closing the task.
    let brief = format!(
        "{brief}

After posting the review comment and before closing the task, record its evidence: `agent-fleet review-posted {slug}#{pr} {sha} <findings>` — the same findings count the comment's REVIEW line carries. If it refuses, fix that before `task done`.
"
    );
    Ok(Want {
        title: format!("review {slug}#{pr} at {sha8}"),
        task,
        repo: slug.to_string(),
        pr,
        sha: sha.to_string(),
        request: SpawnRequested {
            class: None,
            estimate: None,
            // The host's reviewer reads (#2823).
            role: crate::writers::WRITERS_ON.then(|| "reader".into()),
            branch,
            name,
            agent,
            host,
            session: w.session.clone(),
            repo: spawn_repo,
            issue: None,
            profile: rv.into(),
            brief,
            level: Some(Level::Implementer),
            lead: Some(lead),
            worktree: tree,
            in_place: false,
            replaces: None,
            handoff: None,
            takes_name: None,
            expect: None,
            mcp: Vec::new(),
            needs: None,
            why: format!(
                "{worker} READY {slug}#{pr} at {sha}; profile {}{MADE}{rv:?}",
                w.profile
            ),
        },
    })
}

/// A connected checkout's fleet.toml and review brief as on its base branch (`origin/HEAD`,
/// else `origin/main`, as of the host's last fetch): the operator's checkout is often behind
/// it, and `merge` reads its gate from there too. When the base branch has none, the working
/// tree's (or the machine's); the note says so when the checkout has a fleet.toml of its own.
/// The spawn reads the reviewer profile from the working tree, so a base-branch `review` whose
/// profile the working tree lacks is dropped, and the note says so.
fn load(dir: &Path, machine: Option<&Path>) -> Result<(Repo, Option<String>)> {
    let git = |args: &[&str]| crate::worktree::git(dir, args);
    let base =
        git(&["rev-parse", "--abbrev-ref", "origin/HEAD"]).unwrap_or_else(|| "origin/main".into());
    let show = |f: &str| git(&["show", &format!("{base}:.agent-fleet/{f}")]);
    // `cfg_dir`: where the brief is read when the base branch has no fleet.toml.
    // One that only adds to the machine's file holds no profiles: the working tree's load reads
    // both.
    let at_base = show("fleet.toml");
    let at_base_src = at_base.clone();
    let adds = at_base
        .as_deref()
        .is_some_and(crate::fleet_config::is_addition);
    // Whether `review_brief` is the machine's, and so is there and not on the base.
    let mut brief_is_the_machines = false;
    let (mut cfg, cfg_dir, mut note) = match at_base.filter(|_| !adds) {
        Some(src) => {
            let (cfg, differ, _) = parse_over(&src, machine, dir)
                .with_context(|| format!("{base}:.agent-fleet/fleet.toml"))?;
            brief_is_the_machines = differ
                .iter()
                .any(|d| d.key == "review_brief" && d.held.is_none());
            (cfg, None, None)
        }
        None => {
            let (cfg, cfg_dir) = load_in(dir, machine)?;
            let note = (!adds && dir.join(".agent-fleet/fleet.toml").exists()).then(|| {
                format!(
                    "{base}:.agent-fleet/fleet.toml unreadable in {}, using the working tree's",
                    dir.display()
                )
            });
            (cfg, Some(cfg_dir), note)
        }
    };
    if cfg_dir.is_none() {
        let here = load_in(dir, machine).map(|(c, _)| c).ok();
        for (name, p) in cfg.profiles.iter_mut() {
            let (kept, missing): (Vec<_>, Vec<_>) = p
                .review
                .iter()
                .cloned()
                .partition(|rv| here.as_ref().is_some_and(|h| h.profiles.contains_key(rv)));
            for rv in &missing {
                note = Some(format!(
                    "review profile {rv:?} of {name:?} is on {base} but not in the working tree of {}: no reviewer of it until it is pulled",
                    dir.display()
                ));
            }
            p.review = kept;
        }
    }
    let brief = match (&cfg.review_brief, &cfg_dir) {
        _ if cfg.profiles.values().all(|p| p.review.is_empty()) => None,
        (None, _) => None,
        (Some(f), None) if brief_is_the_machines => {
            Some(std::fs::read_to_string(f).with_context(|| format!("read review_brief {f:?}"))?)
        }
        (Some(f), None) => {
            Some(show(f).ok_or_else(|| anyhow!("review_brief: git show {base}:.agent-fleet/{f}"))?)
        }
        (Some(f), Some(d)) => Some(
            std::fs::read_to_string(d.join(f))
                .with_context(|| format!("read review_brief {f:?}"))?,
        ),
    };
    let mut also = Vec::new();
    let of = |src: &str| crate::fleet_config::ReviewAsks::of(src).map(|a| a.also);
    if let Some(m) = machine
        && let Ok(src) = std::fs::read_to_string(m.join("fleet.toml"))
        && let Some(f) = of(&src)?
    {
        let f = m.join(f);
        also.push(
            std::fs::read_to_string(&f).with_context(|| format!("read [review] also {f:?}"))?,
        );
    }
    if let Some(src) = &at_base_src
        && let Some(f) = of(src)?
    {
        let text = show(&f);
        also.push(text.ok_or_else(|| anyhow!("[review] also: git show {base}:.agent-fleet/{f}"))?);
    }
    // With no base file the working tree's own counts, as for the brief.
    if at_base_src.is_none()
        && let Some(d) = cfg_dir.as_deref().filter(|d| Some(*d) != machine)
        && let Ok(src) = std::fs::read_to_string(d.join("fleet.toml"))
        && let Some(f) = of(&src)?
    {
        let f = d.join(f);
        let text = std::fs::read_to_string(&f);
        also.push(text.with_context(|| format!("read [review] also {f:?}"))?);
    }
    Ok((
        Repo {
            cfg,
            brief,
            also,
            dir: dir.to_path_buf(),
        },
        note,
    ))
}

/// A reviewer task whose spawn and lifecycle exist but whose task write did not land. The
/// spawn itself must not be retried — it may already be starting — so only the deterministic
/// task and its assignment are written again.
fn missing_tasks(
    s: &State,
    host: &str,
    session: &str,
) -> Vec<(String, String, Option<String>, TaskAssigned, String)> {
    use crate::pr_lifecycle::{PrLifecycle, ReviewState};
    let mut out = Vec::new();
    for (key, lifecycle) in &s.prs {
        let PrLifecycle::Open(open) = lifecycle else {
            continue;
        };
        let (sha, task, reviewer) = match &open.review {
            ReviewState::Requested {
                sha,
                task,
                reviewer,
                ..
            }
            | ReviewState::Running {
                sha,
                task,
                reviewer,
                ..
            } => (sha, task, reviewer),
            _ => continue,
        };
        if s.tasks.contains_key(task) {
            continue;
        }
        let Some(spawn) = s
            .spawns
            .values()
            .find(|sp| made(sp) && task_of(sp) == *task && written_here(sp, host, session))
        else {
            continue;
        };
        let Some((slug, pr)) = pr_of(key, "") else {
            continue;
        };
        let title = format!("review {slug}#{pr} at {}", &sha[..sha.len().min(8)]);
        let assigned = TaskAssigned {
            expect: None,
            agent: reviewer.clone(),
            lead: spawn.request.lead.clone(),
        };
        out.push((
            task.clone(),
            title,
            Some(crate::forge::pr_url(&slug, pr)),
            assigned,
            task_project(&spawn.request.repo).to_string(),
        ));
    }
    out
}

/// The PR's head when `sha` is no commit of `<repo>#<pr>`, `None` when the PR holds it (#1316).
async fn foreign_sha(gh: &str, repo: &str, pr: u64, sha: &str) -> Result<Option<String>> {
    use crate::pr_lifecycle::same_sha;
    let of = crate::forge::pr_commits(gh, repo, pr).await?;
    let held = same_sha(&of.head, sha) || of.commits.iter().any(|oid| same_sha(oid, sha)) || of.cut;
    Ok((!held).then_some(of.head))
}

/// Who is told that the READY of `<repo>#<pr>` names a commit the PR does not hold, and what: its
/// worker while it is up, else the worker's lead.
fn foreign_tell(
    s: &State,
    repo: &str,
    pr: u64,
    sha: &str,
    head: &str,
) -> Option<crate::event::MsgSent> {
    let ready = s.open_pr(repo, pr)?.ready.as_ref()?;
    let to = if s.agents.contains_key(&ready.worker) {
        ready.worker.clone()
    } else {
        lead_of(s, &ready.worker, ready.lead.clone())
    };
    Some(crate::event::MsgSent {
        to,
        kind: "BLOCKED".into(),
        reference: format!("{repo}#{pr}"),
        text: format!(
            "no review of {repo}#{pr} starts: the READY names {sha}, which is no commit of that PR. Its head is {head}; send READY again at the head"
        ),
        closes: Vec::new(),
        group: None,
        answer_by: None,
    })
}

/// What GitHub last said of a PR, and when: whether it is open (`still_open`), and that it does
/// not hold a sha (`held`, under that refusal's key).
type Checks = BTreeMap<(String, u64), (bool, DateTime<Utc>)>;

/// Whether the review the READY of `<repo>#<pr>` asks for may start at `sha`: only at a commit
/// the PR holds. That it holds none is told once, but asked again after a minute: GitHub may show
/// a pushed commit late, and a READY sent again at the same sha is the same review. When GitHub
/// does not say, the next tick asks again.
async fn held(
    host: &Host,
    state: &State,
    warned: &mut HashSet<String>,
    checks: &mut Checks,
    (gh, now): (&str, DateTime<Utc>),
    (repo, pr, sha): (&str, u64, &str),
) -> bool {
    let key = format!("{}foreign", refusal_key(repo, pr, sha));
    let asked = (key.clone(), pr);
    if checks
        .get(&asked)
        .is_some_and(|(_, at)| now - *at < Duration::minutes(1))
    {
        return false;
    }
    let head = match foreign_sha(gh, repo, pr, sha).await {
        Ok(None) => {
            checks.remove(&asked);
            warned.remove(&key);
            return true;
        }
        Ok(Some(head)) => head,
        Err(e) => {
            warn_once(
                warned,
                format!(
                    "{repo}#{pr}: its commits could not be read ({e:#}): no reviewer this tick"
                ),
            );
            return false;
        }
    };
    checks.insert(asked, (false, now));
    if warned.contains(&key) {
        return false;
    }
    let Some(tell) = foreign_tell(state, repo, pr, sha, &head) else {
        return false;
    };
    eprintln!(
        "agent-fleet host: review: {repo}#{pr}: tells {} ({}): {}",
        tell.to,
        tell.kind,
        crate::cmdline::unlogged(&tell.text)
    );
    if host.publish(host.presence(Known::MsgSent(tell))).await {
        warned.insert(key);
    }
    false
}

/// The host's tick: reads each connected repository's fleet.toml, then writes each due
/// reviewer's spawn, then its task and the task's assignment. A spawn the hub did not take is
/// asked again next tick; one it took is in the replica, so `due` skips it. `warned` keeps each
/// problem to one log line.
/// Whether GitHub calls `<repo>#<pr>` open now, through `check`; one answer is kept (open
/// 1 min, not open 1 h) in `open_checks`. Not open or not known: false, logged once (#610). A
/// repository GitHub does not know is asked for again after an hour, not each tick (#1611).
// ponytail: one gh call an hour per stale lifecycle PR per host; end such lifecycles if it adds up.
async fn still_open<F, Fut>(
    (repo, pr): &(String, u64),
    open_checks: &mut Checks,
    warned: &mut HashSet<String>,
    now: DateTime<Utc>,
    check: F,
) -> bool
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let key = (repo.clone(), *pr);
    let cached = open_checks.get(&key).and_then(|(open, at)| {
        let keep = if *open {
            Duration::minutes(1)
        } else {
            Duration::hours(1)
        };
        (now - *at < keep).then_some(*open)
    });
    match cached {
        Some(open) => open,
        None => match check().await {
            Ok(open) => {
                open_checks.insert(key, (open, now));
                if !open {
                    warn_once(
                        warned,
                        format!(
                            "{repo}#{pr} is no longer open: no reviewer is owed for its durable READY"
                        ),
                    );
                }
                open
            }
            Err(e) => {
                if crate::forge::says_no_such_repo(&format!("{e:#}")) {
                    open_checks.insert(key, (false, now));
                }
                warn_once(
                    warned,
                    format!("{repo}#{pr} could not be checked open ({e:#}): no reviewer this tick"),
                );
                false
            }
        },
    }
}

/// Logs `msg` once per host process; true the first time.
fn warn_once(warned: &mut HashSet<String>, msg: String) -> bool {
    let new = warned.insert(msg.clone());
    if new {
        eprintln!("agent-fleet host: review: {msg}");
    }
    new
}

pub async fn serve(
    host: &Host,
    state: &State,
    warned: &mut HashSet<String>,
    open_checks: &mut Checks,
) {
    let gh = crate::forge::program();
    serve_with(host, state, warned, open_checks, (&gh, Utc::now())).await;
}

/// `serve` with its `gh` binary and its clock given.
async fn serve_with(
    host: &Host,
    state: &State,
    warned: &mut HashSet<String>,
    open_checks: &mut Checks,
    (gh, now): (&str, DateTime<Utc>),
) {
    let checkouts = match host.cfg.checkouts_now() {
        Ok(c) => c,
        Err(e) => {
            warn_once(warned, format!("connected repositories unreadable: {e:#}"));
            return;
        }
    };
    let mut repos = BTreeMap::new();
    for (slug, dir) in checkouts {
        match load(&dir, host.cfg.config_dir.as_deref()) {
            Ok((repo, note)) => {
                if let Some(n) = note {
                    warn_once(warned, format!("{slug}: {n}"));
                }
                repos.insert(slug, repo);
            }
            Err(e) => {
                warn_once(warned, format!("{slug}: fleet.toml: {e:#}"));
            }
        }
    }
    // The reviewer of the last attempt, still up, gets the new sha as a delta (#454): its tell
    // first, then the event that moves the lifecycle, so a lost event only repeats the tell. A
    // PR it is not owed for falls through to the cold spawn below.
    let handed = handoffs(state, &host.cfg.host, &host.cfg.session);
    // The state is this tick's snapshot: `due` below still sees these PRs `Due`, and a cold
    // spawn beside the handoff would review the sha twice.
    let handed_prs: HashSet<(String, u64)> = handed
        .iter()
        .map(|h| (h.event.repo.to_ascii_lowercase(), h.event.pr))
        .collect();
    for h in handed {
        let (what, project) = (
            format!("{}#{} to {}", h.event.repo, h.event.pr, h.event.reviewer),
            task_project(&h.event.repo).to_string(),
        );
        if !still_open(
            &(h.event.repo.clone(), h.event.pr),
            open_checks,
            warned,
            now,
            || crate::forge::pr_open(gh, &h.event.repo, h.event.pr),
        )
        .await
        {
            continue;
        }
        if !held(
            host,
            state,
            warned,
            open_checks,
            (gh, now),
            (&h.event.repo, h.event.pr, &h.event.sha),
        )
        .await
        {
            continue;
        }
        if host.publish(host.presence(Known::MsgSent(h.tell))).await
            && host
                .publish(crate::event::Envelope::new(
                    host.actor(),
                    project,
                    Known::ReviewHandoff(h.event),
                ))
                .await
        {
            eprintln!(
                "agent-fleet host: review: {what}: the delta handed to the standing reviewer"
            );
        } else {
            eprintln!(
                "agent-fleet host: review: {what}: handoff not written; asked again next tick"
            );
        }
    }
    release::run(host, state, &repos, warned).await;
    release::run_fixes(host, state, &repos, warned).await;
    release::run_clean(host, state, &repos, warned).await;
    // The hosts this pass has given a reviewer its own tree: the snapshot does not show it, so
    // the next one there waits for the next pass, which counts it (#2830).
    let mut new_tree = HashSet::new();
    for w in due(state, &host.cfg.host, &host.cfg.session, &repos) {
        if w.as_ref()
            .is_ok_and(|w| w.request.worktree.is_none() && new_tree.contains(&w.request.host))
        {
            continue;
        }
        // A skip already said once says nothing new: no GitHub call for it.
        if let Err(e) = &w
            && warned.contains(&e.said())
        {
            continue;
        }
        // A READY on a merged or closed PR owes nothing: no spawn, no tell (#610).
        let key = match &w {
            Ok(w) => Some((w.repo.clone(), w.pr)),
            Err(e) => e.pr.clone(),
        };
        let asks = matches!(&w, Err(e) if e.ask.is_some());
        if !asks
            && key
                .as_ref()
                .is_some_and(|(r, n)| handed_prs.contains(&(r.to_ascii_lowercase(), *n)))
        {
            continue;
        }
        if let Some(key) = key
            && !still_open(&key, open_checks, warned, now, || {
                crate::forge::pr_open(gh, &key.0, key.1)
            })
            .await
        {
            continue;
        }
        if let Err(Skip {
            ask: Some(ask),
            pr: Some((repo, pr)),
            ..
        }) = &w
            && !held(
                host,
                state,
                warned,
                open_checks,
                (gh, now),
                (repo, *pr, &ask.1),
            )
            .await
        {
            continue;
        }
        let mut w = match w {
            Ok(w) => w,
            Err(e) => {
                // Told once, like the log line: no spawn is written, so nothing else shows it.
                let Some(text) = e.first(warned) else {
                    continue;
                };
                if let Some(ask) = &e.ask {
                    let tell = Known::MsgSent(ask.0.clone());
                    if !host.publish(host.presence(tell)).await {
                        warned.remove(&e.said());
                    }
                    continue;
                }
                // The fleet's own words, with git's or a path: nothing else may show them.
                let shown = crate::cmdline::without_userinfo(&text);
                eprintln!("agent-fleet host: review: {shown}");
                let said = e.said();
                if let Some(lead) = e.tell {
                    let reference = e
                        .trust
                        .map_or_else(|| "review".to_string(), |t| format!("{TRUST_REF}@{t}"));
                    let m = Known::MsgSent(crate::event::MsgSent {
                        to: lead,
                        kind: "BLOCKED".into(),
                        reference,
                        text,
                        closes: Vec::new(),
                        group: None,
                        answer_by: None,
                    });
                    if !host.publish(host.presence(m)).await {
                        eprintln!(
                            "agent-fleet host: review: the lead was not told; asked again next tick"
                        );
                        warned.remove(&said);
                    }
                }
                continue;
            }
        };
        if !held(
            host,
            state,
            warned,
            open_checks,
            (gh, now),
            (&w.repo, w.pr, &w.sha),
        )
        .await
        {
            continue;
        }
        crate::handoff::canonicalize_worktree_at_writer(&mut w.request, &host.cfg.host);
        let project = task_project(&w.request.repo).to_string();
        let ev = |body| crate::event::Envelope::new(host.actor(), project.clone(), body);
        let takes_tree = w.request.worktree.is_none().then(|| w.request.host.clone());
        let (agent, lead, why) = (
            w.request.agent.clone(),
            w.request.lead.clone(),
            w.request.why.clone(),
        );
        if !host
            .publish(ev(Known::SpawnRequested(Box::new(w.request))))
            .await
        {
            continue;
        }
        new_tree.extend(takes_tree);
        let why = crate::cmdline::unlogged(&why);
        eprintln!("agent-fleet host: review: spawn requested for {agent}: {why}");
        // The lead heard that none started: say that one does now (#1316).
        let refused = refusal_key(&w.repo, w.pr, &w.sha);
        if warned.iter().any(|k| k.starts_with(&refused))
            && let Some(to) = lead.clone()
        {
            warned.retain(|k| !k.starts_with(&refused));
            let started = Known::MsgSent(crate::event::MsgSent {
                to,
                kind: "INFO".into(),
                reference: format!("{}#{}", w.repo, w.pr),
                text: format!("the reviewer that waited is being started now: {agent}"),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            if !host.publish(host.presence(started)).await {
                eprintln!("agent-fleet host: review: the lead was not told that {agent} starts");
            }
        }
        let task_ok = host
            .publish(
                ev(Known::TaskCreated(TaskCreated {
                    title: w.title.clone(),
                    // The pull request is the task's record: its close ends the review (#785).
                    url: Some(crate::forge::pr_url(&w.repo, w.pr)),
                }))
                .task(&w.task),
            )
            .await
            && host
                .publish(
                    ev(Known::TaskAssigned(TaskAssigned {
                        expect: None,
                        agent: agent.clone(),
                        lead,
                    }))
                    .task(&w.task),
                )
                .await;
        if !task_ok {
            eprintln!(
                "agent-fleet host: review: {agent}: task {} not written; asked again next tick",
                w.task
            );
        }
    }
    for (agent, task) in mismatch_open_tasks(state) {
        // The re-due is already folded, so this close cannot end the review `Gone` — the
        // lifecycle only lets a live attempt's task do that. The open task did its job while
        // the attempt was live; now it only keeps a stopped reviewer looking busy (#713).
        let Some(t) = state.tasks.get(&task) else {
            continue;
        };
        let mut e = crate::event::Envelope::new(
            host.actor(),
            t.project.clone(),
            Known::TaskState(crate::event::TaskStateChanged {
                state: crate::event::TaskState::Canceled,
                reason: None,
            }),
        )
        .task(&task);
        if let Some(re) = t.attempt() {
            e = e.re(re);
        }
        if let Some(why) = state.refuses_task_event(&e.clone().into_event()) {
            eprintln!("agent-fleet host: review: {task} stays open ({why})");
            continue;
        }
        if host.publish(e).await {
            eprintln!(
                "agent-fleet host: review: {task} closed: {agent}'s tree moved before the review"
            );
        }
    }
    for (task, title, url, assigned, project) in
        missing_tasks(state, &host.cfg.host, &host.cfg.session)
    {
        let ev = |body| crate::event::Envelope::new(host.actor(), project.clone(), body);
        let ok = host
            .publish(ev(Known::TaskCreated(TaskCreated { title, url })).task(&task))
            .await
            && host
                .publish(ev(Known::TaskAssigned(assigned)).task(&task))
                .await;
        if ok {
            eprintln!("agent-fleet host: review: {task} written on retry");
        } else {
            eprintln!("agent-fleet host: review: {task} still not written; asked again next tick");
        }
    }
    for (task, a) in unassigned(state, &host.cfg.host, &host.cfg.session) {
        let project = task
            .trim_start_matches("task:")
            .split('/')
            .next()
            .unwrap_or_default();
        let agent = a.agent.clone();
        let e = crate::event::Envelope::new(host.actor(), project, Known::TaskAssigned(a));
        if host.publish(e.task(&task)).await {
            eprintln!("agent-fleet host: review: {task} assigned to {agent} on retry");
        }
    }
}

#[cfg(test)]
mod tests {
    /// #1644: a reviewer is not placed where no agent can start.
    #[test]
    fn a_review_is_not_placed_where_no_agent_can_start() {
        let c = FleetConfig::parse(
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\nprefix = \"p-\"\n[[rules]]\nprofile = \"p\"\n",
        )
        .unwrap();
        let mut s = State::default();
        let h: crate::state::Host = serde_json::from_value(serde_json::json!({
            "agents": 0, "disk_free": 1, "disk_total": 0, "ts": Utc::now(),
            "mux_down": "no agent can start here: x.",
        }))
        .unwrap();
        s.hosts.insert("h".into(), h);
        let place = Placement {
            host: "h".into(),
            fresh: true,
        };
        let e = relieve(&s, &c, place, ("claude", "claude"), ("h", "o/r", false))
            .err()
            .unwrap();
        assert!(e.starts_with("host h: no agent can start here: x."), "{e}");
    }

    #[test]
    fn placement_compares_slugs_case_insensitively() {
        let mut s = State::default();
        let host = serde_json::json!({
            "disk_free": 1, "disk_total": 1, "agents": 0, "repos": ["O/R"],
            "claude_untrusted": ["O/R"], "ts": chrono::Utc::now(),
        });
        s.hosts
            .insert("p".into(), serde_json::from_value(host).unwrap());
        let e = reviewer_place(&s, ("claude", Some("p")), "w", "o/r", false)
            .err()
            .unwrap();
        assert!(
            e.contains("trust"),
            "connected despite the spelling, but untrusted: {e}"
        );
        let ok = reviewer_place(&s, ("devin", Some("p")), "w", "o/r", false);
        assert!(ok.is_ok());
    }

    use super::*;
    use crate::event::{Actor, ActorKind, AgentState, AgentUp, Envelope, MsgSent, WorktreeState};

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[tokio::test]
    async fn a_durable_readys_pr_is_spawned_for_only_while_github_says_it_is_open() {
        let dir = tempfile::tempdir().unwrap();
        for (state, open) in [("OPEN", true), ("MERGED", false), ("CLOSED", false)] {
            let gh = dir.path().join(format!("gh-{state}"));
            crate::write_script(
                &gh,
                &format!("#!/bin/sh\nprintf '{{\"state\":\"{state}\"}}\\n'\n"),
            );
            assert_eq!(
                crate::forge::pr_open(gh.to_str().unwrap(), "o/r", 7)
                    .await
                    .unwrap(),
                open,
                "{state}"
            );
        }
    }
    const TOML: &str = "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n";

    fn repos(toml: &str, brief: Option<&str>) -> BTreeMap<String, Repo> {
        BTreeMap::from([(
            "o/r".to_string(),
            Repo {
                cfg: FleetConfig::parse(toml).unwrap(),
                brief: brief.map(Into::into),
                also: Vec::new(),
                dir: std::path::PathBuf::new(),
            },
        )])
    }

    /// A real git checkout of one commit on `main`, and that commit's sha: the borrow is
    /// decided by the live `rev-parse HEAD` at spawn time (#713), so only a real tree at the
    /// PR sha can be borrowed — a fake path always gets the light form.
    fn git_tree() -> (tempfile::TempDir, std::path::PathBuf, String) {
        let d = tempfile::tempdir().unwrap();
        let tree = d.path().join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        sh(&tree, &["init", "-q", "-b", "main"]);
        std::fs::write(tree.join("f"), "f\n").unwrap();
        sh(&tree, &["add", "f"]);
        sh(&tree, &["commit", "-qm", "one"]);
        let sha = sh(&tree, &["rev-parse", "HEAD"]);
        (d, tree, sha)
    }

    /// A real checkout `co` with a linked worktree `tree` at its only commit — what the scan
    /// reports for the author's tree, with the fleet's spawn marker written the way
    /// `run_spawn` writes it — and the commit sha. Returns (guard, co, tree, sha).
    fn linked_tree() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        String,
    ) {
        let d = tempfile::tempdir().unwrap();
        let co = d.path().join("co");
        std::fs::create_dir_all(&co).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        std::fs::write(co.join("f"), "f\n").unwrap();
        sh(&co, &["add", "f"]);
        sh(&co, &["commit", "-qm", "one"]);
        let sha = sh(&co, &["rev-parse", "HEAD"]);
        let tree = d.path().join("tree");
        sh(
            &co,
            &[
                "worktree",
                "add",
                "-q",
                tree.to_str().unwrap(),
                "-b",
                "dv-7",
            ],
        );
        let gd = crate::scan::worktree_gitdir(tree.to_str().unwrap()).unwrap();
        std::fs::write(gd.join(crate::scan::SPAWN_MARK), "agent:h/s/dv-7").unwrap();
        (d, co, tree, sha)
    }

    fn due_one(s: &State, co: &std::path::Path) -> Want {
        let mut r = repos(TOML, None);
        r.get_mut("o/r").unwrap().dir = co.to_path_buf();
        due(s, "h", "s", &r).remove(0).unwrap()
    }

    /// A worker whose spawn record is gone, a READY at `sha` folded.
    fn pruned_worker(sha: &str) -> State {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", sha);
        s.spawns.clear();
        s
    }

    /// A parent checkout with `src/platform` initialized as an `o/sub` gitlink submodule, and
    /// the submodule HEAD's sha.
    fn submodule_tree() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        String,
    ) {
        let d = tempfile::tempdir().unwrap();
        let tree = d.path().join("tree");
        let sub = tree.join("src/platform");
        std::fs::create_dir_all(&sub).unwrap();
        sh(&tree, &["init", "-q", "-b", "main"]);
        std::fs::write(
            tree.join(".gitmodules"),
            "[submodule \"src/platform\"]\n\tpath = src/platform\n\turl = https://github.com/o/sub.git\n",
        )
        .unwrap();
        sh(
            &tree,
            &[
                "config",
                "submodule.src/platform.url",
                "https://github.com/o/sub.git",
            ],
        );
        sh(&sub, &["init", "-q", "-b", "main"]);
        std::fs::write(sub.join("f"), "f\n").unwrap();
        sh(&sub, &["add", "f"]);
        sh(&sub, &["commit", "-qm", "sub"]);
        let sha = sh(&sub, &["rev-parse", "HEAD"]);
        let cacheinfo = format!("160000,{sha},src/platform");
        sh(&tree, &["update-index", "--add", "--cacheinfo", &cacheinfo]);
        (d, tree, sub, sha)
    }

    fn apply(s: &mut State, kind: ActorKind, id: &str, body: Known) {
        let e = Envelope::new(
            Actor {
                kind,
                id: id.into(),
            },
            "r",
            body,
        );
        s.apply(&e.into_event());
    }

    /// `dv-7`, a devin worker on host h whose lead is `lead`, up.
    fn worker(profile: &str) -> State {
        let mut s = State::default();
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-7", "agent": "agent:h/s/dv-7", "host": "h", "session": "s",
            "repo": "o/r", "issue": 7, "branch": "dv-7", "profile": profile, "brief": "",
            "lead": "agent:h/s/lead", "why": "t"
        }))
        .unwrap();
        apply(
            &mut s,
            ActorKind::Agent,
            "agent:h/s/lead",
            Known::SpawnRequested(Box::new(req)),
        );
        for sp in s.spawns.values_mut() {
            sp.set_result_for_test(Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-7".into(),
                ok: true,
                pane: None,
                worktree: Some("/w/dv-7".into()),
                error: None,
                model: None,
            }));
        }
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/dv-7".into(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Working,
            }),
        );
        s
    }

    fn tell(s: &mut State, kind: &str, reference: &str, text: &str) {
        apply(
            s,
            ActorKind::Agent,
            "agent:h/s/dv-7",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: kind.into(),
                reference: reference.into(),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
    }

    fn oks(s: &State, r: &BTreeMap<String, Repo>) -> Vec<Want> {
        due(s, "h", "s", r)
            .into_iter()
            .map(|w| w.unwrap())
            .collect()
    }

    /// `reviewer` up on h in `state`.
    fn up(reviewer: &str, state: AgentState) -> Known {
        Known::AgentUp(AgentUp {
            agent: reviewer.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state,
            pane: Some("w:1".into()),
        })
    }

    /// `o/r#12` reviewed at `SHA` by a reviewer that is still up: the state, that reviewer and the
    /// id of its spawn.
    fn standing() -> (State, String, String) {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let w = oks(&s, &repos(TOML, None)).remove(0);
        let reviewer = w.request.agent.clone();
        let host_actor = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                body,
            )
        };
        let req = host_actor(Known::SpawnRequested(Box::new(w.request.clone())));
        let spawn_id = req.id.clone();
        s.apply(&req.into_event());
        s.apply(
            &host_actor(Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: reviewer.clone(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }))
            .re(&spawn_id)
            .into_event(),
        );
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            up(&reviewer, AgentState::Idle),
        );
        apply(
            &mut s,
            ActorKind::Agent,
            &reviewer,
            Known::ReviewPosted(crate::event::ReviewPosted {
                repo: "o/r".into(),
                pr: 12,
                sha: SHA.into(),
                findings: 1,
            }),
        );
        (s, reviewer, spawn_id)
    }

    /// The host `h`, a checkout of `o/r` with `TOML`, and a `gh` that calls every PR open at the
    /// commits last given to `holds`; `tick` runs the review pass at `min` minutes from now and
    /// returns what it wrote: (type, tell kind or empty, text or sha).
    struct Ticks {
        dir: tempfile::TempDir,
        host: std::sync::Arc<Host>,
        gh: String,
        warned: HashSet<String>,
        checks: Checks,
        start: DateTime<Utc>,
        seen: usize,
    }

    impl Ticks {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let co = crate::spawn::tests::checkout(dir.path());
            std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
            std::fs::write(co.join(".agent-fleet/fleet.toml"), TOML).unwrap();
            let cfg = crate::spawn::tests::host_cfg(dir.path(), dir.path().join("sock"), false);
            let host = crate::spawn::tests::host_of(dir.path(), cfg);
            let gh = dir.path().join("gh");
            let commits = dir.path().join("commits.json");
            crate::write_script(
                &gh,
                &format!(
                    "#!/bin/sh\ncase \"$*\" in\n*commits*) cat '{}' ;;\n*) echo '{{\"state\":\"OPEN\"}}' ;;\nesac\n",
                    commits.display()
                ),
            );
            Ticks {
                gh: gh.to_str().unwrap().into(),
                dir,
                host,
                warned: HashSet::new(),
                checks: Checks::new(),
                start: Utc::now(),
                seen: 0,
            }
        }

        fn holds(&self, sha: &str) {
            let v = serde_json::json!({ "headRefOid": sha, "commits": [{ "oid": sha }] });
            std::fs::write(self.dir.path().join("commits.json"), v.to_string()).unwrap();
        }

        async fn tick(&mut self, s: &State, min: i64) -> Vec<(&'static str, String, String)> {
            let at = (self.gh.as_str(), self.start + Duration::minutes(min));
            serve_with(&self.host, s, &mut self.warned, &mut self.checks, at).await;
            let log = self.host.replica.lock().unwrap().all().unwrap();
            let new = log[self.seen..]
                .iter()
                .filter_map(|e| match &e.body {
                    crate::event::Body::Known(Known::MsgSent(m)) => {
                        Some(("tell", m.kind.clone(), m.text.clone()))
                    }
                    crate::event::Body::Known(Known::SpawnRequested(r)) => {
                        Some(("spawn", String::new(), r.brief.clone()))
                    }
                    crate::event::Body::Known(Known::ReviewHandoff(h)) => {
                        Some(("handoff", String::new(), h.sha.clone()))
                    }
                    _ => None,
                })
                .collect();
            self.seen = log.len();
            new
        }
    }

    /// #2830: four reviews due at once on a host with disk for one tree: one reviewer starts, and
    /// the pass after it counts that tree before a health report shows it.
    #[tokio::test]
    async fn four_due_reviews_on_a_host_with_room_for_one_start_one() {
        for (rooms, second) in [(1, 0), (4, 1)] {
            let mut s = worker("devin");
            let floor = FleetConfig::parse(TOML).unwrap().limits().min_disk_free;
            let mut h = crate::spawn::tests::machine_host(0.1);
            h.disk_free = floor + rooms * crate::fleet_config::SPAWN_DISK + 1;
            h.ts = Utc::now();
            s.hosts.insert("h".into(), h);
            for pr in 12..16 {
                tell(&mut s, "READY", &format!("o/r#{pr}"), SHA);
            }
            // The worker is long up: its own start holds no disk.
            s.spawns.clear();
            let mut t = Ticks::new();
            t.holds(SHA);
            let spawns = |w: &[(&str, String, String)]| w.iter().filter(|x| x.0 == "spawn").count();
            assert_eq!(spawns(&t.tick(&s, 0).await), 1, "room for {rooms}");
            for e in t.host.replica.lock().unwrap().all().unwrap() {
                s.apply(&e);
            }
            assert_eq!(spawns(&t.tick(&s, 2).await), second, "room for {rooms}");
        }
    }

    /// The named reviewer of `o/r#12`, as `agent-fleet reviewer` folds it.
    fn named(s: &mut State, reviewer: &str) {
        for pr in s.prs.values_mut() {
            let crate::pr_lifecycle::PrLifecycle::Open(o) = pr else {
                continue;
            };
            o.named_reviewer = Some(crate::pr_lifecycle::NamedReviewer {
                reviewer: reviewer.into(),
                by: "agent:h/s/lead".into(),
                at: Utc::now(),
            });
        }
    }

    const NAMED: &str = "agent:h/s/named";

    /// #2830: a named reviewer that is up reviews the head: the host asks it once and starts none.
    #[tokio::test]
    async fn a_named_reviewer_that_is_up_is_asked_and_no_other_is_started() {
        let mut s = worker("devin");
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            up(NAMED, AgentState::Working),
        );
        tell(&mut s, "READY", "o/r#12", SHA);
        named(&mut s, NAMED);
        let mut t = Ticks::new();
        t.holds(SHA);
        let wrote = t.tick(&s, 0).await;
        assert_eq!(kinds(&wrote), [("tell", "REVIEW")]);
        assert!(
            wrote[0].2.contains(&format!("REVIEW: {SHA} <n findings>")),
            "{wrote:?}"
        );
        assert_eq!(kinds(&t.tick(&s, 2).await), []);
    }

    /// Told once is per reviewer: the one named after it at the same head hears it too.
    #[tokio::test]
    async fn a_reviewer_named_after_another_at_the_same_head_is_asked() {
        let next = "agent:h/s/next";
        let mut s = worker("devin");
        for agent in [NAMED, next] {
            apply(
                &mut s,
                ActorKind::Host,
                "host:h",
                up(agent, AgentState::Idle),
            );
        }
        tell(&mut s, "READY", "o/r#12", SHA);
        named(&mut s, NAMED);
        let mut t = Ticks::new();
        t.holds(SHA);
        assert_eq!(kinds(&t.tick(&s, 0).await), [("tell", "REVIEW")]);
        named(&mut s, next);
        assert_eq!(kinds(&t.tick(&s, 2).await), [("tell", "REVIEW")]);
        let log = t.host.replica.lock().unwrap().all().unwrap();
        let to: Vec<&str> = log
            .iter()
            .filter_map(|e| match &e.body {
                crate::event::Body::Known(Known::MsgSent(m)) => Some(m.to.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(to, [NAMED, next]);
        assert_eq!(kinds(&t.tick(&s, 4).await), []);
    }

    /// One that cannot review now holds nothing back: the host's own starts and the lead hears why.
    #[tokio::test]
    async fn a_named_reviewer_that_cannot_review_leaves_the_host_to_start_one() {
        for (state, retiring, why) in [
            (Some(AgentState::Blocked), false, "is blocked"),
            (None, false, "is gone"),
            (Some(AgentState::Idle), true, "is being retired"),
        ] {
            let mut s = worker("devin");
            if let Some(state) = state {
                apply(&mut s, ActorKind::Host, "host:h", up(NAMED, state));
            }
            tell(&mut s, "READY", "o/r#12", SHA);
            named(&mut s, NAMED);
            if retiring {
                let retire = serde_json::json!({ "agent": NAMED, "host": "h" });
                let retire = Known::RetireRequested(serde_json::from_value(retire).unwrap());
                apply(&mut s, ActorKind::Agent, "agent:h/s/lead", retire);
            }
            let mut t = Ticks::new();
            t.holds(SHA);
            let wrote = t.tick(&s, 0).await;
            assert_eq!(
                kinds(&wrote)[..2],
                [("tell", "INFO"), ("spawn", "")],
                "{why}"
            );
            assert!(wrote[0].2.contains(why), "{wrote:?}");
            let again = t.tick(&s, 2).await;
            assert!(kinds(&again).iter().all(|k| k.1 != "INFO"), "{why}: once");
        }
    }

    /// The spawn of the named reviewer, asked `asked` minutes ago, begun and answered as given.
    fn spawn_named(s: &mut State, asked: i64, begun: Option<i64>, answer: Option<(bool, i64)>) {
        let ago = |m| Utc::now() - Duration::minutes(m);
        let request = serde_json::json!({ "name": "named", "agent": NAMED, "host": "h",
            "session": "s", "repo": "o/r", "branch": "named", "profile": "sonnet", "brief": "x",
            "why": "t" });
        let request = Box::new(serde_json::from_value(request).unwrap());
        let actor = |kind, id: &str| Actor {
            kind,
            id: id.into(),
        };
        let lead = actor(ActorKind::Agent, "agent:h/s/lead");
        let mut e = Envelope::new(lead, "p", Known::SpawnRequested(request));
        e.ts = ago(asked);
        let id = e.id.clone();
        s.apply(&e.into_event());
        let mut by_host = |body, at| {
            let mut e = Envelope::new(actor(ActorKind::Host, "host:h"), "p", body).re(&id);
            e.ts = ago(at);
            s.apply(&e.into_event());
        };
        if let Some(at) = begun {
            let body = crate::event::SpawnStarted {
                agent: NAMED.into(),
                run: "run1".into(),
            };
            by_host(Known::SpawnStarted(body), at);
        }
        if let Some((ok, at)) = answer {
            let body =
                serde_json::json!({ "agent": NAMED, "ok": ok, "error": (!ok).then_some("boom") });
            by_host(
                Known::SpawnResult(serde_json::from_value(body).unwrap()),
                at,
            );
        }
    }

    /// #2830: a named reviewer on its way holds the host's own back unsaid, and is asked once when
    /// it is up.
    #[tokio::test]
    async fn a_named_reviewer_that_is_starting_is_waited_for_and_then_asked_once() {
        for (asked, begun, answer) in [
            (0, None, None),
            (14, None, None),
            (40, Some(34), None),
            (40, Some(30), Some((true, 1))),
        ] {
            let mut s = worker("devin");
            tell(&mut s, "READY", "o/r#12", SHA);
            named(&mut s, NAMED);
            spawn_named(&mut s, asked, begun, answer);
            let mut t = Ticks::new();
            t.holds(SHA);
            assert_eq!(kinds(&t.tick(&s, 0).await), [], "asked {asked} min ago");
            let logged = |t: &Ticks| t.warned.iter().any(|k| k.starts_with("named starts"));
            assert!(logged(&t), "{:?}", t.warned);
            apply(
                &mut s,
                ActorKind::Host,
                "host:h",
                up(NAMED, AgentState::Idle),
            );
            assert_eq!(kinds(&t.tick(&s, 2).await), [("tell", "REVIEW")]);
            assert_eq!(kinds(&t.tick(&s, 4).await), []);
        }
    }

    /// #2830: past the time a start takes, or once its spawn failed, the host's own starts.
    #[tokio::test]
    async fn a_named_reviewer_that_does_not_come_up_is_not_waited_for() {
        for (asked, begun, answer, why) in [
            (16, None, None, "did not come up"),
            (40, Some(36), None, "did not come up"),
            (1, Some(1), Some((false, 0)), "could not be started"),
            (40, Some(30), Some((true, 6)), "is gone"),
        ] {
            let mut s = worker("devin");
            tell(&mut s, "READY", "o/r#12", SHA);
            named(&mut s, NAMED);
            spawn_named(&mut s, asked, begun, answer);
            let mut t = Ticks::new();
            t.holds(SHA);
            let wrote = t.tick(&s, 0).await;
            assert_eq!(
                kinds(&wrote)[..2],
                [("tell", "INFO"), ("spawn", "")],
                "{why}"
            );
            assert!(wrote[0].2.contains(why), "{wrote:?}");
        }
    }

    /// #2830, in the order of the commands: a READY, then `spawn --reviews`, which names its
    /// reviewer once the request is written and again once it is up. A pass runs after each step.
    #[tokio::test]
    async fn a_reviewer_spawned_after_the_ready_is_the_only_one() {
        let mut s = worker("devin");
        let lead = "agent:h/s/lead";
        let role = serde_json::json!({ "agent": lead, "level": "domain-lead" });
        let role = Known::AgentRole(serde_json::from_value(role).unwrap());
        apply(&mut s, ActorKind::Host, "host:h", role);
        tell(&mut s, "READY", "o/r#12", SHA);
        let name = |s: &mut State, who: &str| {
            let body = serde_json::json!({ "repo": "o/r", "pr": 12, "reviewer": who });
            let body = Known::ReviewerNamed(serde_json::from_value(body).unwrap());
            apply(s, ActorKind::Agent, lead, body);
        };
        let mut t = Ticks::new();
        t.holds(SHA);
        spawn_named(&mut s, 0, None, None);
        name(&mut s, NAMED);
        assert_eq!(kinds(&t.tick(&s, 0).await), [], "asked");
        s.spawns.retain(|_, sp| sp.request.agent != NAMED);
        spawn_named(&mut s, 1, Some(0), None);
        assert_eq!(kinds(&t.tick(&s, 1).await), [], "begun");
        s.spawns.retain(|_, sp| sp.request.agent != NAMED);
        spawn_named(&mut s, 1, Some(1), Some((true, 0)));
        name(&mut s, NAMED);
        assert_eq!(kinds(&t.tick(&s, 2).await), [], "answered");
        let idle = up(NAMED, AgentState::Idle);
        apply(&mut s, ActorKind::Host, "host:h", idle);
        assert_eq!(kinds(&t.tick(&s, 3).await), [("tell", "REVIEW")]);
        assert_eq!(kinds(&t.tick(&s, 4).await), []);
    }

    /// #2830: the one who wrote the change is no reviewer by being named before it is up, nor
    /// before its READY.
    #[tokio::test]
    async fn an_author_named_while_it_is_not_up_holds_no_review_back() {
        let author = "agent:h/s/dv-7";
        for before_ready in [true, false] {
            let mut s = worker("devin");
            let lead = "agent:h/s/lead";
            let role = serde_json::json!({ "agent": lead, "level": "domain-lead" });
            let role = Known::AgentRole(serde_json::from_value(role).unwrap());
            apply(&mut s, ActorKind::Host, "host:h", role);
            let body = serde_json::json!({ "repo": "o/r", "pr": 12, "reviewer": author });
            let body = Known::ReviewerNamed(serde_json::from_value(body).unwrap());
            if before_ready {
                apply(&mut s, ActorKind::Agent, lead, body.clone());
            }
            tell(&mut s, "READY", "o/r#12", SHA);
            if !before_ready {
                apply(&mut s, ActorKind::Agent, lead, body);
            }
            let down = serde_json::json!({ "agent": author });
            let down = Known::AgentDown(serde_json::from_value(down).unwrap());
            apply(&mut s, ActorKind::Host, "host:h", down);
            assert!(!s.agents.contains_key(author));
            // Its spawn was answered this minute, so it would count as starting.
            assert_eq!(s.coming(author, Utc::now()), crate::state::Coming::Starting);
            let mut t = Ticks::new();
            t.holds(SHA);
            assert_eq!(kinds(&t.tick(&s, 0).await)[..1], [("spawn", "")]);
        }
    }

    /// The reviewer the host made last gets no new head beside a named one, up or starting.
    #[test]
    fn a_named_reviewer_keeps_the_new_head_from_the_last_one() {
        let (mut s, _, _) = standing();
        let new = "89abcdef0123456789abcdef0123456789abcdef";
        tell(&mut s, "READY", "o/r#12", new);
        assert_eq!(handoffs(&s, "h", "s").len(), 1);
        named(&mut s, NAMED);
        assert_eq!(handoffs(&s, "h", "s").len(), 1, "gone");
        spawn_named(&mut s, 0, None, None);
        assert!(handoffs(&s, "h", "s").is_empty(), "starting");
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            up(NAMED, AgentState::Idle),
        );
        assert!(handoffs(&s, "h", "s").is_empty());
    }

    /// The (type, tell kind) of what a tick wrote.
    fn kinds<'a>(wrote: &'a [(&'static str, String, String)]) -> Vec<(&'a str, &'a str)> {
        wrote.iter().map(|(t, k, _)| (*t, k.as_str())).collect()
    }

    /// #1316: the host's tick starts no reviewer at a sha the PR does not hold and says so once;
    /// once the PR holds that same sha, the review starts.
    #[tokio::test]
    async fn a_foreign_sha_starts_no_reviewer_until_the_pr_holds_it() {
        let mut t = Ticks::new();
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let head = "a".repeat(40);
        t.holds(&head);
        let wrote = t.tick(&s, 0).await;
        assert_eq!(kinds(&wrote), [("tell", "BLOCKED")], "{wrote:?}");
        assert!(wrote[0].2.contains(&head), "{wrote:?}");
        assert!(t.tick(&s, 2).await.is_empty(), "asked again, told once");
        t.holds(SHA);
        let wrote = t.tick(&s, 4).await;
        assert_eq!(kinds(&wrote), [("spawn", "")], "{wrote:?}");
        assert!(wrote[0].2.contains(SHA), "{wrote:?}");
    }

    /// #1316: the same for the reviewer that is still up: neither the delta nor a cold spawn.
    #[tokio::test]
    async fn a_foreign_sha_is_not_handed_to_the_standing_reviewer_until_the_pr_holds_it() {
        const NEW: &str = "ffffffffffffffffffffffffffffffffffffffff";
        let (mut s, _, _) = standing();
        tell(&mut s, "READY", "o/r#12", NEW);
        let mut t = Ticks::new();
        t.holds(SHA);
        let wrote = t.tick(&s, 0).await;
        assert_eq!(kinds(&wrote), [("tell", "BLOCKED")], "{wrote:?}");
        assert!(t.tick(&s, 2).await.is_empty());
        t.holds(NEW);
        let wrote = t.tick(&s, 4).await;
        assert_eq!(
            kinds(&wrote),
            [("tell", "REVIEW"), ("handoff", "")],
            "{wrote:?}"
        );
    }

    /// #1316: a busy host is told once, whatever its load; when the reviewer starts, one `INFO`.
    #[tokio::test]
    async fn a_reviewer_that_waited_for_a_busy_host_is_announced_when_it_starts() {
        let mut t = Ticks::new();
        t.holds(SHA);
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let mut load = |l: f64| {
            health(&mut s, "h", &["o/r"], &[]);
            s.hosts.get_mut("h").unwrap().machine = crate::spawn::tests::machine_host(l).machine;
            s.clone()
        };
        let wrote = t.tick(&load(100.0), 0).await;
        assert_eq!(kinds(&wrote), [("tell", "BLOCKED")], "{wrote:?}");
        assert!(t.tick(&load(120.0), 2).await.is_empty());
        let wrote = t.tick(&load(0.1), 4).await;
        assert_eq!(
            kinds(&wrote),
            [("spawn", ""), ("tell", "INFO")],
            "{wrote:?}"
        );
    }

    /// #2437: the next head is rung only to a reviewer whose spawn has its ok answer, which an
    /// adoption gives a request no run recorded a start of.
    #[test]
    fn a_reviewer_is_rung_for_the_next_head_once_its_spawn_is_answered() {
        let (mut s, _, spawn_id) = standing();
        tell(&mut s, "READY", "o/r#12", &"f".repeat(40));
        let answered = handoffs(&s, "h", "s");
        assert_eq!(answered.len(), 1);
        assert!(s.spawns[&spawn_id].start().is_none());
        let sp = s.spawns.get_mut(&spawn_id).unwrap();
        sp.set_result_for_test(None);
        assert!(handoffs(&s, "h", "s").is_empty());
    }

    /// #2823: a cold reviewer of a PR already reviewed starts from that review's sha.
    #[test]
    fn a_second_reading_starts_from_the_last_recorded_review() {
        const NEW: &str = "ffffffffffffffffffffffffffffffffffffffff";
        let none = worker("devin");
        assert_eq!(read_before(&none, "o/r", 12, NEW), None);
        let (s, ..) = standing();
        assert_eq!(read_before(&s, "o/r", 12, NEW), Some(SHA));
        assert_eq!(read_before(&s, "o/r", 12, SHA), None);
    }

    /// #454: a READY at a new sha while the first reviewer is still up hands it the delta; a
    /// reviewer that is gone, blocked, retiring, elsewhere or whose spawn record is pruned
    /// leaves the cold spawn of `due` as it was.
    #[test]
    fn a_standing_reviewer_that_is_up_gets_the_delta_and_any_other_case_spawns_cold() {
        const NEW: &str = "ffffffffffffffffffffffffffffffffffffffff";
        let (mut s, reviewer, spawn_id) = standing();
        let r = repos(TOML, None);
        tell(&mut s, "READY", "o/r#12", NEW);
        let got = handoffs(&s, "h", "s");
        let [h] = got.as_slice() else {
            panic!("{}", got.len())
        };
        assert_eq!(
            (h.tell.to.as_str(), h.tell.kind.as_str()),
            (reviewer.as_str(), "REVIEW")
        );
        assert!(
            h.tell.text.contains(&SHA[..8]) && h.tell.text.contains(NEW),
            "the delta names old and new: {}",
            h.tell.text
        );
        assert_eq!(
            (h.event.sha.as_str(), h.event.spawn.as_str()),
            (NEW, spawn_id.as_str())
        );
        // Another host's tick owes it nothing.
        assert!(handoffs(&s, "other", "s").is_empty());
        // Not up (a prompt waiting), or retiring, or its spawn record gone: the cold spawn stays.
        let mut blocked = s.clone();
        apply(
            &mut blocked,
            ActorKind::Host,
            "host:h",
            up(&reviewer, AgentState::Blocked),
        );
        let mut pruned = s.clone();
        pruned.spawns.remove(&spawn_id);
        let mut gone = s.clone();
        gone.agents.remove(&reviewer);
        // The table refuses a handoff to an implementer's predecessor: none is written, or the
        // PR would stay Due, resend every tick and never get its cold spawn.
        let mut predecessor = s.clone();
        let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = predecessor.prs.get_mut("o/r#12")
        else {
            panic!("open")
        };
        open.implementer_predecessors.push(reviewer.clone());
        for (why, st) in [
            ("blocked", &blocked),
            ("pruned", &pruned),
            ("gone", &gone),
            ("predecessor", &predecessor),
        ] {
            assert!(handoffs(st, "h", "s").is_empty(), "{why}");
            assert_eq!(oks(st, &r).len(), 1, "{why}: the cold spawn is still due");
        }
    }

    #[test]
    fn a_ready_from_a_profile_with_review_asks_one_reviewer_for_that_pr_and_sha() {
        let mut s = worker("devin");
        let r = repos(TOML, None);
        tell(&mut s, "READY", "o/r#12", &format!("gates green at {SHA}"));
        let got = oks(&s, &r);
        assert_eq!(got.len(), 1, "{got:?}");
        let w = &got[0];
        assert_eq!(w.request.name, "s-rv12-01234567");
        assert_eq!(w.request.agent, "agent:h/s/s-rv12-01234567");
        assert_eq!(w.request.profile, "sonnet");
        assert_eq!(w.request.lead.as_deref(), Some("agent:h/s/lead"));
        assert_eq!(w.request.issue, None, "never the worker's issue task");
        assert_eq!(w.task, "task:r/s-rv12-01234567");
        assert_eq!(w.title, "review o/r#12 at 01234567");
        assert!(w.request.brief.contains(SHA), "{}", w.request.brief);
        assert!(
            w.request.why.contains(SHA),
            "the lifecycle evidence must name the full sha, not only the collision-prone name prefix: {}",
            w.request.why
        );
    }

    /// #2215: a worker whose multiplexer went for over a day comes back with its repository
    /// known, and its READY still starts a reviewer. A closed one's record is dropped as before.
    #[test]
    fn a_worker_back_after_its_multiplexer_went_still_gets_its_reviewer() {
        let asked = |reason: &str| {
            let mut s = worker("devin");
            let ago = |hours| chrono::Utc::now() - chrono::Duration::hours(hours);
            // Spawned long ago: its age alone keeps no record.
            for sp in s.spawns.values_mut() {
                sp.since = ago(72);
                sp.set_answered_for_test(Some(ago(72)));
            }
            let mut down = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                Known::AgentDown(crate::event::AgentDown {
                    agent: "agent:h/s/dv-7".into(),
                    reason: Some(reason.into()),
                    session: None,
                }),
            )
            .into_event();
            down.ts = ago(30);
            s.apply(&down);
            apply(
                &mut s,
                ActorKind::Host,
                "host:h",
                up("agent:h/s/dv-7", AgentState::Working),
            );
            tell(&mut s, "READY", "o/r#12", SHA);
            due(&s, "h", "s", &repos(TOML, None))
        };
        let lost = asked("gone from herdr");
        assert!(matches!(lost[..], [Ok(_)]), "{lost:?}");
        let closed = asked("pane closed");
        assert!(!closed.iter().any(Result::is_ok), "{closed:?}");
    }

    /// #569: no new worktree for review. The reviewer opens in the tree its author's spawn
    /// was answered with, on the author's host, on the author's branch.
    #[test]
    fn the_reviewer_works_in_the_author_s_tree_on_the_author_s_host() {
        let (_d, tree, sha) = git_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "o/r#12", &sha);
        let w = oks(&s, &repos(TOML, None)).remove(0);
        assert_eq!(
            w.request.worktree.as_deref(),
            Some(tree.to_string_lossy().as_ref())
        );
        assert_eq!(w.request.host, "h");
        assert_eq!(w.request.repo, "o/r");
        assert_eq!(w.request.branch, "dv-7", "the author's branch, no new one");
        assert!(!w.request.in_place);
        assert!(
            w.request.brief.contains("agent:h/s/dv-7's own worktree"),
            "names whose tree: {}",
            w.request.brief
        );
    }

    /// #713: end to end — a borrowed reviewer that stops on the HEAD mismatch is re-asked
    /// once, and the retry takes the light form even though the author's tree still fits.
    #[test]
    fn a_borrowed_reviewer_reporting_a_head_mismatch_is_re_attempted_once_in_the_light_form() {
        let (_d, tree, sha) = git_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "o/r#12", &sha);
        let first = oks(&s, &repos(TOML, None)).remove(0);
        assert!(
            first.request.worktree.is_some(),
            "the first attempt borrows the fitting tree"
        );
        let host_actor = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let req = Envelope::new(
            host_actor(),
            "r",
            Known::SpawnRequested(Box::new(first.request.clone())),
        );
        let spawn_id = req.id.clone();
        s.apply(&req.into_event());
        let result = Envelope::new(
            host_actor(),
            "r",
            Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: first.request.agent.clone(),
                ok: true,
                pane: None,
                worktree: first.request.worktree.clone(),
                error: None,
                model: None,
            }),
        )
        .re(&spawn_id);
        s.apply(&result.into_event());
        assert!(
            oks(&s, &repos(TOML, None)).is_empty(),
            "a running review asks nothing"
        );
        let sha8 = &sha[..8];
        // Older briefs order this text for every other HEAD, and today's for a commit that cannot be
        // read: the words are the same.
        let text = format!("HEAD is <what it printed>, not {sha8}: not reviewed");
        assert!(first.request.brief.contains(&format!("\"{text}\"")));
        let stop = Known::MsgSent(MsgSent {
            to: "agent:h/s/lead".into(),
            kind: "BLOCKED".into(),
            reference: "o/r#12".into(),
            text: text.replace("<what it printed>", "0123456789abcdef"),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let agent = &first.request.agent;
        apply(&mut s, ActorKind::Agent, agent, stop.clone());
        // One second reviewer, also where the first says it again.
        apply(&mut s, ActorKind::Agent, agent, stop);
        assert_eq!(oks(&s, &repos(TOML, None)).len(), 1);
        let retry = oks(&s, &repos(TOML, None)).remove(0);
        assert!(
            retry.request.name.ends_with("-r2"),
            "the retry is the next attempt: {}",
            retry.request.name
        );
        assert_eq!(
            retry.request.worktree, None,
            "forced light however well the tree still fits"
        );
        assert!(
            retry.request.brief.contains("light review worktree"),
            "{}",
            retry.request.brief
        );
    }

    /// The retry-fixture of `a_borrowed_reviewer_reporting_a_head_mismatch_is_re_attempted_once`:
    /// the first reviewer's spawn folded, its BLOCKED mismatch in, the review due again.
    fn mismatched_state() -> (State, Want, String) {
        let (_d, tree, sha) = git_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "o/r#12", &sha);
        let first = oks(&s, &repos(TOML, None)).remove(0);
        let host_actor = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let req = Envelope::new(
            host_actor(),
            "r",
            Known::SpawnRequested(Box::new(first.request.clone())),
        );
        let spawn_id = req.id.clone();
        s.apply(&req.into_event());
        // The task the serve loop writes with the spawn.
        for known in [
            Known::TaskCreated(crate::event::TaskCreated {
                title: first.title.clone(),
                url: None,
            }),
            Known::TaskAssigned(crate::event::TaskAssigned {
                expect: None,
                agent: first.request.agent.clone(),
                lead: None,
            }),
        ] {
            let mut e = Envelope::new(host_actor(), "r", known);
            e.task = Some(first.task.clone());
            s.apply(&e.into_event());
        }
        let result = Envelope::new(
            host_actor(),
            "r",
            Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: first.request.agent.clone(),
                ok: true,
                pane: None,
                worktree: first.request.worktree.clone(),
                error: None,
                model: None,
            }),
        )
        .re(&spawn_id);
        s.apply(&result.into_event());
        let sha8 = &sha[..8];
        apply(
            &mut s,
            ActorKind::Agent,
            &first.request.agent,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "BLOCKED".into(),
                reference: "o/r#12".into(),
                text: format!("HEAD is 0123456789abcdef, not {sha8}: not reviewed"),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        (s, first, sha)
    }

    /// #713 should-fix: the first reviewer stopped on the mismatch with its task open, as the
    /// brief tells it to. Once the review is due again the host closes that task — it did its
    /// job while the attempt was live — and #712's retire can end the reviewer.
    #[test]
    fn a_re_due_review_closes_the_mismatched_reviewers_open_task() {
        let (s, first, _sha) = mismatched_state();
        let got = mismatch_open_tasks(&s);
        assert_eq!(
            got,
            vec![(first.request.agent.clone(), first.task.clone())],
            "the stopped reviewer's open task is the host's to close"
        );
    }

    /// The retry's own task is never the host's: while the retry runs it is the live attempt,
    /// and once its review is recorded the mismatch in the list is not its doing.
    #[test]
    fn the_retrys_task_is_never_closed_for_it() {
        let (mut s, _first, sha) = mismatched_state();
        let retry = oks(&s, &repos(TOML, None)).remove(0);
        let host_actor = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let req = Envelope::new(
            host_actor(),
            "r",
            Known::SpawnRequested(Box::new(retry.request.clone())),
        );
        s.apply(&req.into_event());
        let mut e = Envelope::new(
            host_actor(),
            "r",
            Known::TaskCreated(crate::event::TaskCreated {
                title: retry.title.clone(),
                url: None,
            }),
        );
        e.task = Some(retry.task.clone());
        s.apply(&e.into_event());
        assert!(
            !mismatch_open_tasks(&s)
                .iter()
                .any(|(_, t)| *t == retry.task),
            "the running retry's open task is not the host's"
        );
        // Nor after its review posts: `recorded_reviews` then names it at this sha.
        apply(
            &mut s,
            ActorKind::Agent,
            &retry.request.agent,
            Known::ReviewPosted(crate::event::ReviewPosted {
                repo: "o/r".into(),
                pr: 12,
                sha: sha.clone(),
                findings: 0,
            }),
        );
        assert!(
            !mismatch_open_tasks(&s)
                .iter()
                .any(|(_, t)| *t == retry.task),
            "the posted retry's open task is its own to close"
        );
    }

    /// The close is one-shot: a terminal task is not offered again.
    #[test]
    fn a_closed_mismatch_task_is_not_closed_twice() {
        let (mut s, first, _sha) = mismatched_state();
        let mut e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            Known::TaskState(crate::event::TaskStateChanged {
                state: crate::event::TaskState::Canceled,
                reason: None,
            }),
        );
        e.task = Some(first.task.clone());
        s.apply(&e.into_event());
        assert!(
            mismatch_open_tasks(&s).is_empty(),
            "closed once, then never"
        );
    }

    /// #610: a skip of a due review names its PR, so `serve` asks GitHub whether it is still
    /// open before it tells the lead: a READY on a merged or closed PR owes nothing.
    #[test]
    fn a_skip_of_a_due_review_names_its_pr() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let e = due(&s, "h", "s", &BTreeMap::new()).remove(0).unwrap_err();
        assert_eq!(e.pr, Some(("o/r".to_string(), 12)), "{e:?}");
    }

    /// #1382: an agent started by hand sent its READY before it was adopted; the adoption still
    /// starts its reader.
    #[test]
    fn an_adopted_agent_s_ready_starts_a_reader() {
        let mut s = worker("devin");
        s.spawns.clear();
        s.roles.clear();
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            Known::AgentRole(crate::event::AgentRole {
                agent: "agent:h/s/lead".into(),
                level: Some(crate::event::Level::DomainLead),
                lead: None,
                domain: None,
            }),
        );
        tell(&mut s, "READY", "o/r#12", SHA);
        let e = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap_err();
        assert!(format!("{e:?}").contains("repository is unknown"), "{e:?}");
        apply(
            &mut s,
            ActorKind::Agent,
            "agent:h/s/dv-7",
            Known::AgentAdopted(crate::event::AgentAdopted {
                agent: "agent:h/s/dv-7".into(),
                repo: "o/r".into(),
                profile: "devin".into(),
                worktree: Some("/w/dv-7".into()),
                branch: Some("dv-7".into()),
                lead: Some("agent:h/s/lead".into()),
            }),
        );
        assert_eq!(oks(&s, &repos(TOML, None)).len(), 1);
    }

    /// #610: the open check gates every due result. Not open, or not known: nothing is told
    /// and nothing spawns. One answer is cached (open 1 min, not open 1 h), so a stale PR costs
    /// one GitHub call an hour.
    #[tokio::test]
    async fn only_a_pr_github_calls_open_passes_the_open_check() {
        let now = Utc::now();
        let key = ("o/r".to_string(), 12);
        let mut checks = BTreeMap::new();
        let mut warned = HashSet::new();
        let calls = std::cell::Cell::new(0);
        let ask = |answer: Result<bool>| {
            calls.set(calls.get() + 1);
            async move { answer }
        };
        assert!(
            !still_open(&key, &mut checks, &mut warned, now, || ask(Ok(false))).await,
            "merged or closed"
        );
        assert!(
            !still_open(&key, &mut checks, &mut warned, now, || ask(Ok(true))).await,
            "the closed answer is kept for the hour"
        );
        assert_eq!(calls.get(), 1);
        let later = now + Duration::hours(2);
        assert!(still_open(&key, &mut checks, &mut warned, later, || ask(Ok(true))).await);
        let other = ("o/r".to_string(), 13);
        assert!(
            !still_open(&other, &mut checks, &mut warned, now, || ask(Err(
                anyhow::anyhow!("gh down")
            )))
            .await,
            "an unknown answer tells nobody this tick"
        );
        assert!(!checks.contains_key(&other), "a failed check is not cached");
        // #1611: no such repository is an answer. It is kept for the hour, then asked again.
        let gone = ("r/1541".to_string(), 12);
        let unknown = "gh pr view 12 -R r/1541: GraphQL: Could not resolve to a Repository with the name 'r/1541'. (repository)";
        calls.set(0);
        for (hours, asked) in [(0, 1), (0, 1), (2, 2)] {
            let at = now + Duration::hours(hours);
            let answer = || ask(Err(anyhow::anyhow!(unknown)));
            assert!(!still_open(&gone, &mut checks, &mut warned, at, answer).await);
            assert_eq!(calls.get(), asked);
        }
        let said: Vec<_> = warned.iter().filter(|m| m.contains("r/1541")).collect();
        assert_eq!(said.len(), 1, "said once, and not that it closed: {said:?}");
    }

    /// #713: no recorded tree to borrow (unanswered, failed, or in place in the host's own
    /// checkout) blocks nothing: the light form is the universal fallback, a reviewer in its
    /// own detached worktree at the PR head.
    #[test]
    fn an_author_without_a_tree_of_its_own_gets_a_light_reviewer() {
        let ready = |s: &mut State| tell(s, "READY", "o/r#12", SHA);
        let light = |s: &State| {
            let w = due(s, "h", "s", &repos(TOML, None)).remove(0).unwrap();
            assert_eq!(w.request.worktree, None, "the light form borrows no tree");
            assert_eq!(w.request.branch, w.request.name, "its own branch");
            assert!(
                w.request
                    .brief
                    .contains("You work in your own light review worktree"),
                "{}",
                w.request.brief
            );
        };
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.set_result_for_test(None);
        }
        ready(&mut s);
        light(&s);
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.request.in_place = true;
        }
        ready(&mut s);
        light(&s);
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().ok = false;
        }
        ready(&mut s);
        light(&s);
    }

    /// `host` reports serving `repos`, Claude Code asking to trust `untrusted` of them.
    fn health(s: &mut State, host: &str, repos: &[&str], untrusted: &[&str]) {
        let d = serde_json::from_value(serde_json::json!({
            "host": host, "disk_free": 0, "disk_total": 0, "agents": 0,
            "repos": repos, "claude_untrusted": untrusted,
        }))
        .unwrap();
        let actor = format!("host:{host}");
        apply(s, ActorKind::Host, &actor, Known::HostHealth(Box::new(d)));
    }

    /// #487, #569: the tree is on the author's host, so the reviewer goes nowhere else. A claude
    /// reviewer where Claude Code would ask to trust the checkout, or a profile pinned to another
    /// host, starts none and the lead hears why.
    #[test]
    fn the_reviewer_goes_only_to_the_author_s_host_and_only_where_claude_trusts_it() {
        let (_d, tree, sha) = git_tree();
        let sha8 = &sha[..8];
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "o/r#12", &sha);
        health(&mut s, "h", &["o/r"], &["o/r"]);
        health(&mut s, "h2", &["o/r"], &[]);
        let got = |s: &State, toml: &str| due(s, "h", "s", &repos(toml, None));
        let e = got(&s, TOML).remove(0).unwrap_err();
        assert!(e.why.contains("trust o/r on h"), "{e:?}");
        assert_eq!(e.tell.as_deref(), Some("agent:h/s/lead"));
        // Another program never sees the dialog.
        let codex = TOML.replace("kind = \"claude\"", "kind = \"codex\"");
        assert_eq!(got(&s, &codex).remove(0).unwrap().request.host, "h");
        health(&mut s, "h", &["o/r"], &[]);
        assert_eq!(got(&s, TOML).remove(0).unwrap().request.host, "h");
        // Pinned to another host: the reviewer gets its own light tree there (#616, #713).
        let pinned = TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"h2\"");
        let w = got(&s, &pinned).remove(0).unwrap();
        assert_eq!(w.request.host, "h2");
        assert_eq!(
            w.request.agent,
            format!("agent:h2/s/s-rv12-{sha8}"),
            "{w:?}"
        );
        assert_eq!(w.request.worktree, None, "a light tree, not the author's");
        assert_eq!(w.request.branch, w.request.name, "its own branch");
        assert!(
            w.request
                .brief
                .contains("You work in your own light review worktree"),
            "{}",
            w.request.brief
        );
        // Pinned to the author's host: fine, and still borrowed. That needs no health
        // record: this process itself is the proof the checkout is connected here.
        let here = TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"h\"");
        assert_eq!(got(&s, &here).remove(0).unwrap().request.host, "h");
        s.hosts.remove("h");
        assert_eq!(got(&s, &here).remove(0).unwrap().request.host, "h");
    }

    const LIST: &str = "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = [\"cx\", \"devin\", \"sonnet\"]\n[profiles.cx]\nkind = \"codex\"\nprefix = \"cx-\"\ncap = 1\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n";

    fn out_of_quota(s: &mut State, kind: &str) {
        let now = Utc::now();
        s.quotas.insert(
            format!("h:{kind}"),
            crate::state::Quota {
                windows: Vec::new(),
                plan: None,
                exhausted: true,
                read_at: now,
                ts: now,
                exhausted_since: Some(now),
            },
        );
    }

    /// #564: the candidates in order; one out of quota, and the author's own profile, are
    /// skipped and the why line says so.
    #[test]
    fn a_candidate_out_of_quota_and_the_authors_profile_are_skipped_and_named() {
        let mut s = worker("devin");
        let r = repos(LIST, None);
        tell(&mut s, "READY", "o/r#12", &format!("gates green at {SHA}"));
        assert_eq!(oks(&s, &r)[0].request.profile, "cx", "the first takes it");
        out_of_quota(&mut s, "codex");
        let got = oks(&s, &r);
        assert_eq!(got[0].request.profile, "sonnet");
        let why = &got[0].request.why;
        assert!(
            why.contains("cx skipped: codex quota exhausted on h"),
            "{why}"
        );
        assert!(
            why.contains("devin skipped: it is the author's profile"),
            "{why}"
        );
        assert!(
            made_parts(why).is_some(),
            "the lifecycle still reads it: {why}"
        );
    }

    /// #1077: an Unknown quota (a full reading taken before its reset passed) lets one probe
    /// reviewer through; with it running, the next candidate takes the review.
    #[test]
    fn an_unknown_quota_lets_one_probe_reviewer_through() {
        let mut s = worker("devin");
        let r = repos(&LIST.replace("cap = 1\n", ""), None);
        tell(&mut s, "READY", "o/r#12", &format!("gates green at {SHA}"));
        let now = Utc::now();
        let reset = now - Duration::hours(2);
        s.quotas.insert(
            "h:codex".into(),
            crate::state::Quota {
                windows: vec![crate::event::QuotaWindow {
                    name: "week".into(),
                    used_pct: 100.0,
                    resets_at: Some(reset),
                }],
                plan: None,
                exhausted: false,
                read_at: now - Duration::days(4),
                ts: now,
                exhausted_since: None,
            },
        );
        assert_eq!(oks(&s, &r)[0].request.profile, "cx", "the probe");
        let mut req = oks(&s, &r).remove(0).request;
        req.agent = "agent:h/s/probe".into();
        s.spawns.insert(
            "probe".into(),
            crate::state::Spawn::requested(
                req,
                "a".into(),
                "o/r".into(),
                now - Duration::minutes(1),
            ),
        );
        let got = oks(&s, &r);
        assert_eq!(got[0].request.profile, "sonnet");
        let why = &got[0].request.why;
        assert!(
            why.contains(
                "cx skipped: codex quota reading predates its reset; one probe spawn is running"
            ),
            "{why}"
        );
    }

    /// #564: none can take it: one BLOCKED naming every candidate, asked again each tick (the
    /// READY's age does not matter), nothing spawned twice, and a freed candidate then spawns.
    #[test]
    fn with_every_candidate_blocked_the_lead_hears_once_and_the_next_tick_asks_again() {
        let mut s = worker("devin");
        let r = repos(LIST, None);
        tell(&mut s, "READY", "o/r#12", &format!("gates green at {SHA}"));
        out_of_quota(&mut s, "codex");
        out_of_quota(&mut s, "claude");
        let blocked = |s: &State| {
            let mut got = due(s, "h", "s", &r);
            assert_eq!(got.len(), 1);
            got.remove(0).unwrap_err()
        };
        let e = blocked(&s);
        for part in ["cx skipped", "devin skipped", "sonnet skipped"] {
            assert!(e.why.contains(part), "{}", e.why);
        }
        assert_eq!(e.tell.as_deref(), Some("agent:h/s/lead"));
        assert_eq!(
            blocked(&s).why,
            e.why,
            "the same words, so `serve` tells once"
        );
        // An hour on, still due.
        for p in s.prs.values_mut() {
            if let crate::pr_lifecycle::PrLifecycle::Open(o) = p
                && let Some(r) = o.ready.as_mut()
            {
                r.at -= Duration::hours(2);
            }
        }
        blocked(&s);
        s.quotas.remove("h:claude");
        assert_eq!(oks(&s, &r).len(), 1, "one reviewer, once");
    }

    /// #564: a candidate at its `cap` has no seat.
    #[test]
    fn a_candidate_at_its_cap_is_skipped() {
        let mut s = worker("devin");
        let r = repos(LIST, None);
        tell(&mut s, "READY", "o/r#12", &format!("gates green at {SHA}"));
        // A pending request of the candidate's profile holds its one seat.
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "cx-1", "agent": "agent:h/s/cx-1", "host": "h", "session": "s",
            "repo": "o/r", "branch": "cx-1", "profile": "cx", "brief": "", "why": "t"
        }))
        .unwrap();
        apply(
            &mut s,
            ActorKind::Agent,
            "agent:h/s/lead",
            Known::SpawnRequested(Box::new(req)),
        );
        let got = oks(&s, &r);
        assert_eq!(got[0].request.profile, "sonnet", "{:?}", got[0].request.why);
        assert!(
            got[0].request.why.contains("cx skipped: at cap 1"),
            "{}",
            got[0].request.why
        );
    }

    /// A pinned host must be known to connect the checkout the spawn will ask it for; otherwise
    /// the request can only fail there, so the lead hears why instead (#616).
    #[test]
    fn a_pinned_reviewer_needs_a_host_that_connects_the_checkout() {
        let pinned = TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"h2\"");
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        health(&mut s, "h2", &[], &[]);
        let e = due(&s, "h", "s", &repos(&pinned, None))
            .remove(0)
            .unwrap_err();
        assert!(e.why.contains("h2 does not connect o/r"), "{e:?}");
        assert_eq!(e.tell.as_deref(), Some("agent:h/s/lead"));

        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let e = due(&s, "h", "s", &repos(&pinned, None))
            .remove(0)
            .unwrap_err();
        assert!(e.why.contains("h2 has not reported"), "{e:?}");
    }

    /// #747: a fresh reviewer is held to the same machine-pressure limits as an implementer: an
    /// overloaded host fails over to a host under them, and with none the lead hears why.
    #[test]
    fn a_fresh_reviewer_on_an_overloaded_host_fails_over() {
        let load = |s: &mut State, h: &str, l: f64| {
            health(s, h, &["o/r"], &[]);
            s.hosts.get_mut(h).unwrap().machine = crate::spawn::tests::machine_host(l).machine;
        };
        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        load(&mut s, "h", 100.0);
        load(&mut s, "h2", 0.1);
        let w = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap();
        assert_eq!(w.request.host, "h2");
        load(&mut s, "h2", 100.0);
        let e = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap_err();
        assert!(e.why.contains("over its spawn limits"), "{e:?}");
        load(&mut s, "h", 0.1);
        let w = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap();
        assert_eq!(w.request.host, "h");
    }

    /// #1316: two busy refusals in a row are one tell, though the load in them differs; a refusal
    /// of another kind, or at another sha, is told too.
    #[test]
    fn a_busy_refusal_is_told_once_per_pr_and_sha() {
        let load = |s: &mut State, l: f64| {
            health(s, "h", &["o/r"], &[]);
            s.hosts.get_mut("h").unwrap().machine = crate::spawn::tests::machine_host(l).machine;
        };
        let refusal =
            |s: &State, toml: &str| due(s, "h", "s", &repos(toml, None)).remove(0).unwrap_err();
        let mut warned = HashSet::new();
        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        load(&mut s, 100.0);
        let one = refusal(&s, TOML);
        load(&mut s, 120.0);
        let two = refusal(&s, TOML);
        assert_ne!(one.why, two.why, "the load is in the text");
        let text = one.first(&mut warned).expect("the first is told");
        assert!(text.contains("retries by itself"), "{text}");
        assert_eq!(two.first(&mut warned), None, "the second is not");
        assert!(
            warned
                .iter()
                .all(|k| k.starts_with(&refusal_key("other/repo", 7, SHA))),
            "the start of the reviewer finds it: {warned:?}"
        );
        let pinned = TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"h2\"");
        let other = refusal(&s, &pinned);
        let text = other.first(&mut warned).expect("another reason is told");
        assert!(!text.contains("retries by itself"), "{text}");
        tell(&mut s, "READY", "other/repo#7", &SHA.replace('0', "f"));
        assert!(
            refusal(&s, TOML).first(&mut warned).is_some(),
            "another sha is told"
        );
    }

    /// #1316: a review starts only at a commit the PR holds; its head and an earlier commit are
    /// both one, another repository's is not, and no answer decides nothing.
    #[tokio::test]
    async fn a_sha_the_pr_does_not_hold_is_foreign() {
        let dir = tempfile::tempdir().unwrap();
        let gh = |name: &str, body: &str| {
            let p = dir.path().join(name);
            crate::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
            p.to_str().unwrap().to_string()
        };
        let (old, foreign) = ("a".repeat(40), "b".repeat(40));
        let ok = gh(
            "ok",
            &format!(
                "echo '{{\"headRefOid\":\"{SHA}\",\"commits\":[{{\"oid\":\"{old}\"}},{{\"oid\":\"{SHA}\"}}]}}'"
            ),
        );
        for held in [SHA, old.as_str()] {
            assert_eq!(foreign_sha(&ok, "o/r", 7, held).await.unwrap(), None);
        }
        assert_eq!(
            foreign_sha(&ok, "o/r", 7, &foreign).await.unwrap(),
            Some(SHA.to_string())
        );
        for (name, body) in [("fails", "exit 1"), ("empty", "echo '{}'")] {
            assert!(
                foreign_sha(&gh(name, body), "o/r", 7, SHA).await.is_err(),
                "{name}"
            );
        }
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#7", &foreign);
        let m = foreign_tell(&s, "o/r", 7, &foreign, SHA).expect("somebody is told");
        assert!(m.text.contains(&format!("Its head is {SHA}")), "{}", m.text);
    }

    /// #747: a pinned reviewer never leaves its pin: over the limits it is skipped.
    #[test]
    fn a_pinned_reviewer_on_an_overloaded_host_is_skipped_not_rerouted() {
        let pinned = TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"h2\"");
        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        for (h, l) in [("h", 0.1), ("h2", 100.0)] {
            health(&mut s, h, &["o/r"], &[]);
            let m = crate::spawn::tests::machine_host(l);
            let x = s.hosts.get_mut(h).unwrap();
            (x.machine, x.disk_free, x.disk_total) = (m.machine, m.disk_free, m.disk_total);
        }
        let e = due(&s, "h", "s", &repos(&pinned, None))
            .remove(0)
            .unwrap_err();
        assert!(e.why.contains("pin) is over its spawn limits"), "{e:?}");
    }

    /// #747: a pin that names the author's own host is still a pin: no failover off it.
    #[test]
    fn a_reviewer_pinned_to_the_author_s_host_is_skipped_when_it_is_overloaded() {
        let pinned = TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"h\"");
        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        for (h, l) in [("h", 100.0), ("h2", 0.1)] {
            health(&mut s, h, &["o/r"], &[]);
            let m = crate::spawn::tests::machine_host(l);
            let x = s.hosts.get_mut(h).unwrap();
            (x.machine, x.disk_free, x.disk_total) = (m.machine, m.disk_free, m.disk_total);
        }
        let e = due(&s, "h", "s", &repos(&pinned, None))
            .remove(0)
            .unwrap_err();
        assert!(e.why.contains("pin) is over its spawn limits"), "{e:?}");
    }

    /// A READY naming another repository's PR (a submodule's, say) cannot borrow the author's
    /// superproject tree, so the reviewer gets a fresh tree and fetches that PR's head there (#616).
    #[test]
    fn a_ready_naming_another_repository_s_pr_gets_a_fresh_review_tree() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        let w = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap();
        assert_eq!(w.request.host, "h", "unpinned: the worker's host");
        assert_eq!(
            w.request.repo, "o/r",
            "the worker repo carries the review profile"
        );
        assert_eq!(w.request.worktree, None, "a fresh tree, not the author's");
        assert_eq!(w.request.branch, w.request.name, "its own branch");
        assert!(
            w.request
                .brief
                .contains("You work in your own light review worktree"),
            "{}",
            w.request.brief
        );
        // A fresh review does not need the author's tree at all: even a worker spawn record
        // without one (pruned, failed or in place) does not block a cross-repository review.
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.set_result_for_test(None);
        }
        tell(&mut s, "READY", "other/repo#7", SHA);
        let w = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap();
        assert_eq!(w.request.worktree, None);

        // The same repository spelled otherwise is the author's, so the author's tree is borrowed.
        let (_d, tree, sha) = git_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "O/R#7", &sha);
        let w = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap();
        assert_eq!(
            w.request.worktree.as_deref(),
            Some(tree.to_string_lossy().as_ref())
        );
    }

    /// #756: a PR in a submodule's repository never borrows the checkout inside the worker's
    /// tree (Claude never trusted that path): the reviewer gets a fresh worktree.
    #[test]
    fn a_ready_for_a_pr_in_a_worktree_submodule_gets_a_fresh_reviewer() {
        let (_d, tree, sub, sha) = submodule_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.request.repo = "o/super".into();
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "O/Sub#12", &sha);
        let mut rr = repos(TOML, None);
        let repo = rr.remove("o/r").unwrap();
        rr.insert("o/super".into(), repo);
        rr.insert(
            "o/sub".into(),
            Repo {
                cfg: FleetConfig::parse(TOML).unwrap(),
                brief: None,
                also: Vec::new(),
                dir: std::path::PathBuf::new(),
            },
        );

        let w = due(&s, "h", "s", &rr).remove(0).unwrap();
        assert_eq!(w.request.host, "h");
        assert_ne!(
            w.request.worktree.as_deref(),
            Some(
                std::fs::canonicalize(&sub)
                    .unwrap()
                    .to_string_lossy()
                    .as_ref()
            ),
            "never the submodule checkout"
        );
        assert!(w.request.worktree.is_none(), "a fresh worktree of its own");
        assert_ne!(w.request.branch, "dv-7", "not the author's branch");
    }

    /// A usable borrowed checkout is at the PR commit. At any other HEAD the reviewer falls
    /// back to #616's fresh tree rather than blocking terminally in the stale submodule.
    #[test]
    fn a_ready_whose_submodule_checkout_is_not_at_the_pr_sha_gets_a_fresh_reviewer() {
        let (_d, tree, _sub, _sha) = submodule_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.request.repo = "o/super".into();
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "o/sub#12", SHA);
        let mut rr = repos(TOML, None);
        let repo = rr.remove("o/r").unwrap();
        rr.insert("o/super".into(), repo);

        let w = due(&s, "h", "s", &rr).remove(0).unwrap();
        assert_eq!(
            w.request.worktree, None,
            "a fresh tree, not the stale submodule"
        );
        assert_ne!(w.request.branch, "dv-7");
        assert!(
            w.request.brief.contains("your own light review worktree"),
            "{}",
            w.request.brief
        );
    }

    /// A review profile pinned away cannot use the worker's local submodule checkout: the same
    /// READY gets the pinned fresh form instead.
    #[test]
    fn a_pinned_review_does_not_borrow_a_worktree_submodule() {
        let pinned = TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"h2\"");
        let (_d, tree, _sub, sha) = submodule_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.request.repo = "o/super".into();
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "o/sub#12", &sha);
        health(&mut s, "h2", &["o/super"], &[]);
        let mut rr = repos(&pinned, None);
        let repo = rr.remove("o/r").unwrap();
        rr.insert("o/super".into(), repo);

        let w = due(&s, "h", "s", &rr).remove(0).unwrap();
        assert_eq!(w.request.host, "h2");
        assert_eq!(w.request.worktree, None);
        assert_eq!(w.request.branch, w.request.name);
    }

    /// The resolver never follows a submodule path out of the worker's tree, and even a nested
    /// repository inside the parent is no checkout until the parent's index registers its gitlink.
    #[test]
    fn a_pinned_cross_repository_review_uses_a_repository_its_host_connects() {
        let pinned = TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"h2\"");
        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        health(&mut s, "h2", &["o/r"], &[]);
        let mut r = repos(&pinned, None);
        r.insert(
            "other/repo".into(),
            Repo {
                cfg: FleetConfig::parse(&pinned).unwrap(),
                brief: None,
                also: Vec::new(),
                dir: std::path::PathBuf::new(),
            },
        );
        let w = due(&s, "h", "s", &r).remove(0).unwrap();
        assert_eq!(w.request.host, "h2");
        assert_eq!(w.request.repo, "o/r");
        assert!(
            w.request
                .brief
                .contains("You work in your own light review worktree"),
            "{}",
            w.request.brief
        );
    }

    /// #2882: a lead's `spawn o/r --reviews other/repo#7` asks the same `route`: refused only
    /// where the host serves the PR's repository and can start the reviewer there.
    #[test]
    fn a_reviewer_belongs_in_the_prs_repository_where_the_host_can_start_it_there() {
        let mut s = State::default();
        health(&mut s, "h", &["o/r", "Other/Repo"], &[]);
        health(&mut s, "far", &["o/r"], &[]);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".agent-fleet/fleet.toml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let here = BTreeMap::from([("other/repo".to_string(), dir.path().to_path_buf())]);
        let cfg = FleetConfig::parse(TOML).unwrap();
        let ask = |host: &str, asked: &str, here: &BTreeMap<_, _>| {
            let rv = &cfg.profiles["sonnet"];
            belongs(&s, host, (asked, "sonnet", rv), "other/repo", here, None)
        };
        let prs = Belongs::ThePrs("Other/Repo".into());
        std::fs::write(&file, TOML).unwrap();
        assert_eq!(ask("h", "o/r", &here), prs);
        assert_eq!(ask("h", "OTHER/repo", &here), Belongs::Here, "the PR's own");
        assert_eq!(ask("far", "o/r", &here), Belongs::Here, "not served there");
        assert_eq!(ask("new", "o/r", &here), Belongs::Here, "no report yet");
        let Belongs::HereSince(why) = ask("h", "o/r", &BTreeMap::new()) else {
            panic!("refused without knowing that the command it names works");
        };
        assert!(
            why.starts_with("this machine has no checkout of Other/Repo"),
            "{why}"
        );

        let since = |toml: &str| {
            std::fs::write(&file, toml).unwrap();
            match ask("h", "o/r", &here) {
                Belongs::HereSince(why) => why,
                b => panic!("{b:?}"),
            }
        };
        let why = since(&TOML.replace("sonnet", "haiku"));
        assert_eq!(
            why,
            "the fleet.toml of Other/Repo has no review profile `sonnet`"
        );
        let why = since("session = [");
        let head = "the fleet.toml of Other/Repo does not load: ";
        assert!(why.starts_with(head) && !why.contains('\n'), "{why}");
        let why = since(&TOML.replace("prefix = \"s-\"", "prefix = \"s-\"\nhost = \"far\""));
        assert!(
            why.contains("pinned to a host that does not serve"),
            "{why}"
        );
    }

    /// #623: the reviewer's profile is the PR repository's when this host has it loaded, else the
    /// worker's repository's. `merge` predicts from the same `route`; its test says the same.
    #[test]
    fn the_reviewer_profile_is_the_pr_repositorys_when_loaded_else_the_workers() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        let mut r = repos(TOML, None);
        let w = oks(&s, &r).remove(0);
        assert!(w.request.name.starts_with("s-"), "{}", w.request.name);
        assert_eq!(w.request.repo, "o/r");
        r.insert(
            "other/repo".into(),
            Repo {
                cfg: FleetConfig::parse(&TOML.replace("prefix = \"s-\"", "prefix = \"p-\""))
                    .unwrap(),
                brief: None,
                also: Vec::new(),
                dir: std::path::PathBuf::new(),
            },
        );
        let w = oks(&s, &r).remove(0);
        assert!(w.request.name.starts_with("p-"), "{}", w.request.name);
        assert_eq!(w.request.repo, "other/repo");
    }

    /// When this host connects the PR's own repository and that fleet.toml knows the reviewer,
    /// the fresh worktree is of that repository and the pull ref comes from its `origin`.
    #[test]
    fn a_ready_naming_a_connected_repositorys_pr_reviews_in_that_repository() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        let mut r = repos(TOML, None);
        r.insert(
            "other/repo".into(),
            Repo {
                cfg: FleetConfig::parse(TOML).unwrap(),
                brief: None,
                also: Vec::new(),
                dir: std::path::PathBuf::new(),
            },
        );
        let w = due(&s, "h", "s", &r).remove(0).unwrap();
        assert_eq!(w.request.repo, "other/repo");
        assert_eq!(w.task, "task:repo/s-rv7-01234567");
        assert!(
            w.request
                .brief
                .contains("You work in your own light review worktree"),
            "{}",
            w.request.brief
        );
    }

    #[test]
    fn the_reviewer_reports_to_the_worker_s_current_lead() {
        let mut s = worker("devin");
        apply(
            &mut s,
            ActorKind::Agent,
            "agent:h/s/lead2",
            Known::AgentRole(crate::event::AgentRole {
                agent: "agent:h/s/dv-7".into(),
                level: Some(Level::Implementer),
                lead: Some("agent:h/s/lead2".into()),
                domain: None,
            }),
        );
        tell(&mut s, "READY", "o/r#12", SHA);
        let w = oks(&s, &repos(TOML, None)).remove(0);
        assert_eq!(w.request.lead.as_deref(), Some("agent:h/s/lead2"));
        assert!(w.request.brief.contains("tell agent:h/s/lead2 DONE"));
    }

    #[test]
    fn a_second_ready_at_the_same_sha_asks_none_and_a_new_sha_asks_a_new_one() {
        let mut s = worker("devin");
        let r = repos(TOML, None);
        tell(&mut s, "READY", "o/r#12", SHA);
        let first = oks(&s, &r).remove(0);
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            Known::SpawnRequested(Box::new(first.request)),
        );
        tell(&mut s, "READY", "o/r#12", &format!("again {SHA}"));
        assert!(oks(&s, &r).is_empty(), "same (PR, sha)");
        tell(
            &mut s,
            "READY",
            "o/r#12",
            "fixed at abcdef1234567890abcdef1234567890abcdef12, 1534 tests, build 20261204, abc1234",
        );
        let got = oks(&s, &r);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].request.name, "s-rv12-abcdef12");
    }

    #[test]
    fn a_review_retry_counts_the_prs_prior_attempt_even_after_a_handoff() {
        let mut s = State::default();
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "s-rv12-01234567", "agent": "agent:h/s/s-rv12-01234567",
            "host": "h", "session": "s", "repo": "o/r", "branch": "s-rv12-01234567",
            "profile": "sonnet", "brief": "",
            "why": format!(
                "agent:h/s/dv-7 READY o/r#12 at {SHA}; profile devin has review = \"sonnet\""
            )
        }))
        .unwrap();
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            Known::SpawnRequested(Box::new(req)),
        );
        assert_eq!(
            reviewer_name(&s, "s-", "agent:h/s/dv-7-2", "o/r", 12, SHA),
            "s-rv12-01234567-r2",
            "the PR and sha have one review attempt chain; a handoff must not reuse the first name"
        );
    }

    #[test]
    fn a_task_holding_the_attempts_id_counts_whatever_its_title() {
        let mut s = State::default();
        let mut e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            Known::TaskCreated(TaskCreated {
                title: "Review O/R#12 at 01234567".into(),
                url: None,
            }),
        );
        e.task = Some("task:r/s-rv12-01234567".into());
        s.apply(&e.into_event());
        let mut done = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            Known::TaskState(crate::event::TaskStateChanged {
                state: crate::event::TaskState::Completed,
                reason: None,
            }),
        );
        done.task = Some("task:r/s-rv12-01234567".into());
        s.apply(&done.into_event());
        assert_eq!(
            reviewer_name(&s, "s-", "agent:h/s/dv-7", "o/r", 12, SHA),
            "s-rv12-01234567-r2",
            "a task with the first attempt's id, in another title form, is not free"
        );
    }

    #[test]
    fn a_ready_after_the_first_review_is_gone_asks_a_second_attempt_with_a_new_name() {
        let mut s = worker("devin");
        let r = repos(TOML, None);
        tell(&mut s, "READY", "o/r#12", &format!("gates green at {SHA}"));
        let first = oks(&s, &r).remove(0);
        let first_task = first.task.clone();
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            Known::SpawnRequested(Box::new(first.request)),
        );
        // The first attempt closes without evidence. A worker READY again is a new ask, not a
        // duplicate of the finished one — so its agent and task cannot reuse the first names.
        let reviewer = format!("agent:h/s/s-rv12-{}", &SHA[..8]);
        let close = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: reviewer,
            },
            "r",
            Known::TaskState(crate::event::TaskStateChanged {
                state: crate::event::TaskState::Completed,
                reason: None,
            }),
        )
        .task(&first_task)
        .into_event();
        s.apply(&close);
        tell(
            &mut s,
            "READY",
            "o/r#12",
            &format!("please review again at {SHA}"),
        );
        let got = oks(&s, &r);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].request.name, "s-rv12-01234567-r2");
        assert_eq!(got[0].task, "task:r/s-rv12-01234567-r2");
    }

    #[test]
    fn the_spawning_host_retries_a_missing_task_even_when_the_reviewer_runs_elsewhere() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let mut w = oks(&s, &repos(TOML, None)).remove(0);
        // `due` puts a reviewer on the author's host (#569); a spawn written before that rule,
        // or by an older host, may still name another.
        w.request.host = "h2".into();
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            Known::SpawnRequested(Box::new(w.request)),
        );
        assert_eq!(
            missing_tasks(&s, "h", "s").len(),
            1,
            "the host that wrote the spawn owes its task writes"
        );
        assert!(
            missing_tasks(&s, "h2", "s").is_empty(),
            "the reviewer's host did not write the spawn"
        );
    }

    #[test]
    fn a_reviewer_task_left_without_an_owner_is_assigned_again_until_it_has_one() {
        let mut s = worker("devin");
        let r = repos(TOML, None);
        tell(&mut s, "READY", "o/r#12", SHA);
        let w = oks(&s, &r).remove(0);
        let (agent, lead) = (w.request.agent.clone(), w.request.lead.clone());
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            Known::SpawnRequested(Box::new(w.request)),
        );
        assert!(
            unassigned(&s, "h", "s").is_empty(),
            "no task yet: nothing can assign one that does not exist"
        );
        assert_eq!(
            missing_tasks(&s, "h", "s").len(),
            1,
            "the lifecycle remembers the spawn whose task write did not land"
        );
        let host_ev = |body| {
            let e = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                body,
            );
            e.task(&w.task).into_event()
        };
        s.apply(&host_ev(Known::TaskCreated(TaskCreated {
            title: w.title.clone(),
            url: Some(format!("https://github.com/{}/pull/{}", w.repo, w.pr)),
        })));
        assert!(
            missing_tasks(&s, "h", "s").is_empty(),
            "the task is there now"
        );
        let got = unassigned(&s, "h", "s");
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].0.as_str(), &got[0].1.agent),
            (w.task.as_str(), &agent)
        );
        assert_eq!(got[0].1.lead, lead);
        assert!(
            unassigned(&s, "other", "s").is_empty(),
            "another host's reviewer"
        );
        s.apply(&host_ev(Known::TaskAssigned(got[0].1.clone())));
        assert!(unassigned(&s, "h", "s").is_empty(), "assigned");
        // Its pane closes: the down releases the task, and a reviewer that is down is never
        // handed it again (it was, every tick, to a dead agent).
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                Known::AgentUp(crate::event::AgentUp {
                    agent: agent.clone(),
                    host: "h".into(),
                    kind: None,
                    state: crate::event::AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event(),
        );
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                Known::AgentDown(crate::event::AgentDown {
                    agent: agent.clone(),
                    reason: Some("pane closed".into()),
                    session: None,
                }),
            )
            .into_event(),
        );
        assert!(s.tasks[&w.task].owner().is_none(), "released on down");
        assert!(
            unassigned(&s, "h", "s").is_empty(),
            "down: not handed again"
        );
        // A new spawn under the id: that down was the previous life's (#534).
        let mut again = s.clone();
        for sp in again.spawns.values_mut() {
            sp.set_answer_for_test(None, None);
            sp.since = Utc::now();
        }
        assert_eq!(unassigned(&again, "h", "s").len(), 1, "respawn asked for");
        // Back up under the same id: handed again.
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                Known::AgentUp(crate::event::AgentUp {
                    agent: agent.clone(),
                    host: "h".into(),
                    kind: None,
                    state: crate::event::AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event(),
        );
        assert_eq!(unassigned(&s, "h", "s").len(), 1, "up again: handed again");
    }

    #[test]
    fn the_reviewer_task_alone_holds_off_a_second_reviewer() {
        let mut s = worker("devin");
        let r = repos(TOML, None);
        tell(&mut s, "READY", "o/r#12", SHA);
        let e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            Known::TaskCreated(TaskCreated {
                title: "x".into(),
                url: None,
            }),
        )
        .task("task:r/s-rv12-01234567");
        s.apply(&e.into_event());
        assert!(oks(&s, &r).is_empty());
    }

    #[test]
    fn no_review_key_no_other_kind_or_other_host_asks_none_and_a_ready_does_not_age_out() {
        let mut s = worker("sonnet");
        tell(&mut s, "READY", "o/r#12", SHA);
        assert!(
            oks(&s, &repos(TOML, None)).is_empty(),
            "profile has no review"
        );
        let mut s = worker("devin");
        tell(&mut s, "OPEN", "o/r#12", SHA);
        assert!(oks(&s, &repos(TOML, None)).is_empty(), "not a READY");
        tell(&mut s, "READY", "o/r#12", SHA);
        assert!(due(&s, "other", "s", &repos(TOML, None)).is_empty());
        assert!(
            due(&s, "h", "s2", &repos(TOML, None)).is_empty(),
            "another session's host process"
        );
        assert_eq!(
            due(&s, "h", "s", &repos(TOML, None)).len(),
            1,
            "the durable READY does not age out (`due` reads no clock) while no reviewer spawn exists"
        );
    }

    /// A due READY whose repository this host does not have connected starts no reviewer, and
    /// merge would wait for it: the lead hears why instead of a silent skip.
    #[test]
    fn a_due_ready_of_a_repository_not_connected_here_tells_the_lead() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let got = due(&s, "h", "s", &BTreeMap::new());
        let [Err(e)] = got.as_slice() else {
            panic!("{got:?}");
        };
        assert!(e.why.contains("o/r is not connected on h"), "{e:?}");
        assert_eq!(e.tell.as_deref(), Some("agent:h/s/lead"));
    }

    #[test]
    fn a_durable_ready_outlives_the_workers_pruned_spawn_record() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        s.spawns.clear();
        // The READY is still owed a reviewer with the spawn gone. No recorded tree and no
        // scanned one at the PR head means nothing to borrow: the reviewer gets the light
        // form (#713) instead of the READY vanishing.
        let got = due(&s, "h", "s", &repos(TOML, None));
        let [Ok(w)] = got.as_slice() else {
            panic!("{got:?}");
        };
        assert_eq!(
            w.request.worktree, None,
            "nothing to borrow: the light form"
        );
        assert!(
            w.request
                .brief
                .contains("You work in your own light review worktree"),
            "{}",
            w.request.brief
        );
    }

    /// #713: the borrow is decided live, at spawn time. A tree whose HEAD moved past the PR's
    /// commit — however well its record reads — is not borrowed: the reviewer gets the light
    /// form instead of blocking on a stale checkout.
    #[test]
    fn an_author_tree_at_another_commit_is_not_borrowed() {
        let (_d, tree, sha) = git_tree();
        std::fs::write(tree.join("f"), "ff\n").unwrap();
        sh(&tree, &["add", "f"]);
        sh(&tree, &["commit", "-qm", "two"]);
        assert_ne!(
            sh(&tree, &["rev-parse", "HEAD"]),
            sha,
            "HEAD moved past the PR's commit, which still exists in the repo"
        );
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "o/r#12", &sha);
        let w = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap();
        assert_eq!(
            w.request.worktree, None,
            "a tree at another commit is not borrowed: the light form"
        );
        assert!(
            w.request
                .brief
                .contains("You work in your own light review worktree"),
            "{}",
            w.request.brief
        );
    }

    /// A `worktree.state` of host h: the scan's word for a tree on `branch` at `head`, its
    /// repository's main checkout at `repo`.
    fn scan_tree(s: &mut State, path: &str, repo: &str, head: &str) {
        scan_tree_as(s, path, repo, head, Some("main"), true);
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_tree_as(
        s: &mut State,
        path: &str,
        repo: &str,
        head: &str,
        branch: Option<&str>,
        herdr: bool,
    ) {
        apply(
            s,
            ActorKind::Host,
            "host:h",
            Known::WorktreeState(WorktreeState {
                host: "h".into(),
                path: path.into(),
                repo: repo.into(),
                branch: branch.map(Into::into),
                head: head.into(),
                unpushed: 0,
                dirty: 0,
                dirty_submodules: 0,
                files: vec![],
                last_commit: Utc::now(),
                in_main: false,
                herdr,
            }),
        );
    }

    /// #713: the spawn record prunes long before the PR merges, but the scan still knows the
    /// author's tree. One on a branch, of the connected checkout, its scanned and live HEAD the
    /// PR's commit, is borrowed as if the record still stood.
    #[test]
    fn a_pruned_spawn_record_borrows_the_scanned_tree_still_at_the_pr_head() {
        let (_d, co, tree, sha) = linked_tree();
        let mut s = pruned_worker(&sha);
        let path = tree.to_string_lossy().into_owned();
        scan_tree(&mut s, &path, &co.to_string_lossy(), &sha);
        let w = due_one(&s, &co);
        assert_eq!(
            w.request.worktree.as_deref(),
            Some(path.as_str()),
            "the scanned tree at the PR head is borrowed"
        );
        assert_eq!(w.request.branch, "main", "the scanned tree's branch");
        assert!(
            w.request.brief.contains("'s own worktree"),
            "{}",
            w.request.brief
        );
    }

    /// The scan lists the main checkout first: an in-place author whose record pruned must not
    /// hand the reviewer the host's own checkout.
    #[test]
    fn a_scanned_main_checkout_is_never_borrowed() {
        let (_d, co, _tree, sha) = linked_tree();
        let mut s = pruned_worker(&sha);
        scan_tree_as(
            &mut s,
            &co.to_string_lossy(),
            &co.to_string_lossy(),
            &sha,
            Some("main"),
            true,
        );
        let w = due_one(&s, &co);
        assert_eq!(
            w.request.worktree, None,
            "the main checkout is not the author's tree"
        );
    }

    /// A tree the fleet never made — an operator's `gh pr checkout` or another agent's — is not
    /// the author's however well its HEAD fits: the spawn marker is the proof whose it is.
    #[test]
    fn an_unmarked_or_strangers_tree_at_the_pr_head_is_not_borrowed() {
        let (_d, co, tree, sha) = linked_tree();
        let path = tree.to_string_lossy().into_owned();
        // The marker naming a stranger is as refusing as none at all.
        for marker in [None, Some("agent:h/s/other")].into_iter().flat_map(|m| {
            let gd = crate::scan::worktree_gitdir(&path).unwrap();
            match m {
                None => {
                    std::fs::remove_file(gd.join(crate::scan::SPAWN_MARK)).unwrap();
                    vec![None]
                }
                Some(x) => {
                    std::fs::write(gd.join(crate::scan::SPAWN_MARK), x).unwrap();
                    vec![Some(x)]
                }
            }
        }) {
            let mut s = pruned_worker(&sha);
            scan_tree(&mut s, &path, &co.to_string_lossy(), &sha);
            let w = due_one(&s, &co);
            assert_eq!(
                w.request.worktree, None,
                "marker {marker:?}: not the worker's tree"
            );
        }
    }

    /// A detached scanned tree is skipped: a light review tree of an earlier attempt sits at
    /// the same commit but is nobody's branch to borrow.
    #[test]
    fn a_detached_scanned_tree_is_not_borrowed() {
        let (_d, co, tree, sha) = linked_tree();
        let mut s = pruned_worker(&sha);
        let path = tree.to_string_lossy().into_owned();
        scan_tree_as(&mut s, &path, &co.to_string_lossy(), &sha, None, true);
        let w = due_one(&s, &co);
        assert_eq!(w.request.worktree, None, "no branch, no borrow");
    }

    /// #713: the scan's word is only as fresh as its last sweep. A scanned tree whose live
    /// HEAD moved past the PR's commit since is not borrowed: the light form instead.
    #[test]
    fn a_scanned_tree_at_another_commit_is_not_borrowed() {
        let (_d, co, tree, sha) = linked_tree();
        let mut s = pruned_worker(&sha);
        let path = tree.to_string_lossy().into_owned();
        scan_tree(&mut s, &path, &co.to_string_lossy(), &sha);
        std::fs::write(tree.join("f"), "ff\n").unwrap();
        sh(&tree, &["add", "f"]);
        sh(&tree, &["commit", "-qm", "two"]);
        let w = due_one(&s, &co);
        assert_eq!(
            w.request.worktree, None,
            "the live check disproves the stale scan: the light form"
        );
        assert!(
            w.request
                .brief
                .contains("You work in your own light review worktree"),
            "{}",
            w.request.brief
        );
    }

    /// The READY keeps the repository it was told in, but the tree is the spawn's: `due` judges
    /// the spawn's, as merge's `reviewer_candidate` does, so the two never disagree.
    #[test]
    fn the_worker_spawns_repository_wins_over_the_readys_copy() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        for sp in s.spawns.values_mut() {
            sp.request.repo = "o/super".into();
        }
        let mut r = repos(TOML, None);
        let repo = r.remove("o/r").unwrap();
        r.insert("o/super".into(), repo);
        let got = due(&s, "h", "s", &r);
        let [Ok(w)] = got.as_slice() else {
            panic!("{got:?}");
        };
        assert_eq!(w.request.repo, "o/super");
        assert_eq!(
            w.request.worktree, None,
            "a fresh tree of the spawn repository"
        );
    }

    #[test]
    fn a_ready_without_pr_or_sha_is_an_error_not_a_spawn() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "dv-7", "all green");
        let got = due(&s, "h", "s", &repos(TOML, None));
        assert!(matches!(got.as_slice(), [Err(_)]), "{got:?}");
    }

    #[test]
    fn the_pr_may_be_in_the_text_and_the_repo_brief_wins() {
        let (_d, tree, sha) = git_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(
            &mut s,
            "READY",
            "task:r/7",
            &format!("o/r#12, head `{sha}`."),
        );
        let got = oks(&s, &repos(TOML, Some("check @@SLUG@@#@@PR@@ @@SHA8@@")));
        assert!(
            got[0]
                .request
                .brief
                .starts_with(&format!("check o/r#12 {}", &sha[..8])),
            "{}",
            got[0].request.brief
        );
        assert!(
            got[0]
                .request
                .brief
                .contains("agent-fleet review-posted o/r#12"),
            "the protocol evidence command is appended even to a custom brief"
        );
    }

    /// A custom brief written for the borrowed-tree form is kept unchanged there; in a fresh
    /// tree the worktree paragraph must come first, or it would never name the fetch and checkout.
    #[test]
    fn a_custom_brief_without_tree_token_is_prefixed_only_in_a_fresh_tree() {
        let custom = "check @@SLUG@@#@@PR@@ at @@SHA8@@; never check out";
        let (_d, tree, sha) = git_tree();
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.result_mut_for_test().unwrap().worktree = Some(tree.to_string_lossy().into_owned());
        }
        tell(&mut s, "READY", "o/r#12", &sha);
        let w = due(&s, "h", "s", &repos(TOML, Some(custom)))
            .remove(0)
            .unwrap();
        assert!(
            w.request
                .brief
                .starts_with(&format!("check o/r#12 at {}", &sha[..8])),
            "{}",
            w.request.brief
        );

        let mut s = worker("devin");
        tell(&mut s, "READY", "other/repo#7", SHA);
        let w = due(&s, "h", "s", &repos(TOML, Some(custom)))
            .remove(0)
            .unwrap();
        assert!(
            w.request
                .brief
                .starts_with("You work in your own light review worktree"),
            "{}",
            w.request.brief
        );
        assert!(
            w.request.brief.contains("check other/repo#7 at 01234567"),
            "{}",
            w.request.brief
        );
    }

    #[test]
    fn the_generic_brief_names_the_sha_and_forbids_verdict_push_and_merge() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let b = oks(&s, &repos(TOML, None)).remove(0).request.brief;
        assert!(b.contains(&format!("REVIEW: {SHA} <n findings>")), "{b}");
        assert!(b.contains("git rev-parse HEAD"), "{b}");
        assert!(
            !b.contains("git checkout"),
            "no checkout in the author's tree: {b}"
        );
        assert!(!b.contains("git fetch") && !b.contains("git stash"), "{b}");
        assert!(b.contains("Never write a `VERDICT`, never push, never merge"));
        assert!(b.contains("agent-fleet review-posted o/r#12"));
        let mismatch = &b[..b.find("2. ").unwrap()];
        assert!(mismatch.contains("task left open"), "{b}");
        assert!(
            !mismatch.contains("task done"),
            "a closed task would let merge pass: {b}"
        );
        assert!(b.contains("agent-fleet task done task:r/s-rv12-01234567"));
        assert!(b.contains("agent-fleet tell agent:h/s/lead DONE o/r#12"));
        assert!(!b.contains("@@"), "{b}");
    }

    /// #2830: a tree whose HEAD is another commit, at the start or once the review is done, ends no
    /// review: the commit is read, nothing is run, and the comment says so.
    #[test]
    fn a_reviewer_whose_tree_moved_reads_the_commit_and_says_that_no_tests_ran() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let b = oks(&s, &repos(TOML, None)).remove(0).request.brief;
        let step = |n: u32| {
            let from = b.find(&format!("\n{n}. ")).unwrap() + 1;
            let to = b[from..].find(&format!("\n{}. ", n + 1)).unwrap();
            &b[from..from + to]
        };
        for (n, words) in [
            (
                1,
                "the tree has moved: go on, and do what steps 2, 3 and 4 say",
            ),
            (1, "Stop only when the commit itself cannot be read"),
            (1, &format!("git cat-file -e '{SHA}^{{commit}}'")),
            (
                2,
                &format!(
                    "In a moved tree read the rules at the commit too (`git show {SHA}:AGENTS.md`)"
                ),
            ),
            (3, &format!("git diff <base>...{SHA}")),
            (3, &format!("git show {SHA}:<path>`, never from the tree")),
            (3, &format!("only while HEAD is {SHA} and")),
            (
                3,
                "build and run nothing, check nothing out and stash nothing",
            ),
            (4, "Right before you post, run `git rev-parse HEAD` again"),
            (4, &format!("that you read {SHA}")),
            (4, "the tree moved to <what it printed>: tests not run"),
            (4, &format!("repos/o/r/commits/{SHA}/check-runs")),
            (4, "that nobody ran the tests"),
        ] {
            assert!(step(n).contains(words), "step {n}: {words}: {}", step(n));
        }
        assert!(!step(3).contains("BLOCKED") && !step(4).contains("BLOCKED"));
    }

    #[test]
    fn only_a_spawn_serve_writes_is_a_reviewers() {
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let w = oks(&s, &repos(TOML, None)).remove(0);
        let agent = w.request.agent.clone();
        let mut by = |kind, id: &str, mut req: SpawnRequested, name: &str| {
            req.agent = format!("agent:h/s/{name}");
            apply(&mut s, kind, id, Known::SpawnRequested(Box::new(req)));
            made(crate::state::find_spawn(&s, &format!("agent:h/s/{name}")).unwrap())
        };
        assert!(
            by(ActorKind::Host, "host:h", w.request.clone(), "a"),
            "{agent}"
        );
        assert!(
            !by(ActorKind::Agent, "agent:h/s/lead", w.request.clone(), "b"),
            "an agent's spawn, whatever its why says"
        );
        let mut plain = w.request.clone();
        plain.why = "a lead asked".into();
        assert!(
            !by(ActorKind::Host, "host:h", plain, "c"),
            "a host's other spawn"
        );
    }

    #[test]
    fn a_review_profile_fleet_toml_does_not_know_is_refused() {
        let bad = TOML.replace("review = \"sonnet\"", "review = \"nope\"");
        let e = FleetConfig::parse(&bad).unwrap_err();
        assert!(format!("{e:#}").contains("unknown review profile"), "{e:#}");
    }

    #[test]
    fn the_first_pr_wins_ref_before_text() {
        let mut s = worker("devin");
        tell(
            &mut s,
            "READY",
            "task:r/7",
            &format!("sub/mod#3 (o/r#12) {SHA}"),
        );
        let w = due(&s, "h", "s", &repos(TOML, None)).remove(0).unwrap();
        assert_eq!(
            (w.repo.as_str(), w.pr),
            ("sub/mod", 3),
            "the ref's PR, not the text's"
        );
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", &format!("sub/mod#3 {SHA}"));
        assert_eq!(
            oks(&s, &repos(TOML, None))[0].title,
            "review o/r#12 at 01234567"
        );
    }

    /// A git call in `dir` with a throwaway identity; returns stdout, panics on failure.
    fn sh(dir: &std::path::Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn the_config_comes_from_the_base_branch_not_a_stale_working_tree() {
        let d = tempfile::tempdir().unwrap();
        let co = d.path().join("co");
        sh(d.path(), &["init", "-q", "--bare", "origin"]);
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        let toml = format!("review_brief = \"rv.md\"\n{TOML}");
        std::fs::write(co.join(".agent-fleet/fleet.toml"), &toml).unwrap();
        std::fs::write(co.join(".agent-fleet/rv.md"), "base @@SLUG@@").unwrap();
        sh(&co, &["add", "."]);
        sh(&co, &["commit", "-q", "-m", "review"]);
        sh(&co, &["push", "-q", "origin", "main"]);
        sh(&co, &["fetch", "-q", "origin"]);
        // The working tree is behind: no `review` key, an old brief.
        let stale = toml.replace("review = \"sonnet\"\n", "");
        std::fs::write(co.join(".agent-fleet/fleet.toml"), stale).unwrap();
        std::fs::write(co.join(".agent-fleet/rv.md"), "old").unwrap();
        let (repo, note) = load(&co, None).unwrap();
        assert_eq!(note, None);
        assert!(
            !repo.cfg.profiles["devin"].review.is_empty(),
            "the base branch's"
        );
        assert_eq!(repo.brief.as_deref(), Some("base @@SLUG@@"));
        let mut s = worker("devin");
        tell(&mut s, "READY", "o/r#12", SHA);
        let r = BTreeMap::from([("o/r".to_string(), repo)]);
        assert_eq!(oks(&s, &r).len(), 1, "still asks");

        // No base branch to read: the working tree, said once.
        sh(&co, &["remote", "remove", "origin"]);
        let (repo, note) = load(&co, None).unwrap();
        assert!(
            repo.cfg.profiles["devin"].review.is_empty(),
            "the working tree's"
        );
        assert!(note.is_some_and(|n| n.contains("working tree")));
    }

    /// #2823: only a `review_brief` that came from the machine's file is read from this machine.
    #[test]
    fn a_base_file_cannot_name_a_file_of_this_machine_as_its_review_brief() {
        let d = tempfile::tempdir().unwrap();
        let (co, machine) = (d.path().join("co"), d.path().join("machine"));
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::write(machine.join("fleet.toml"), "").unwrap();
        std::fs::write(machine.join("secret"), "not for a reviewer").unwrap();
        sh(d.path(), &["init", "-q", "--bare", "origin"]);
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        let named = machine.join("secret");
        let toml = format!("review_brief = \"{}\"\n{TOML}", named.display());
        std::fs::write(co.join(".agent-fleet/fleet.toml"), toml).unwrap();
        sh(&co, &["add", "."]);
        sh(&co, &["commit", "-q", "-m", "review"]);
        sh(&co, &["push", "-q", "origin", "main"]);
        sh(&co, &["fetch", "-q", "origin"]);
        let e = format!("{:#}", load(&co, Some(&machine)).err().unwrap());
        assert!(e.contains("review_brief: git show"), "{e}");
    }

    /// #2823: the machine's `also` and the base's both count, and a missing one is said.
    #[test]
    fn review_also_of_both_files_is_read_and_a_missing_one_is_said() {
        let d = tempfile::tempdir().unwrap();
        let (co, machine) = (d.path().join("co"), d.path().join("machine"));
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::write(machine.join("fleet.toml"), "[review]\nalso = \"mine.md\"\n").unwrap();
        std::fs::write(machine.join("mine.md"), "of the machine").unwrap();
        sh(d.path(), &["init", "-q", "--bare", "origin"]);
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        let toml = format!("{TOML}\n[review]\nalso = \"theirs.md\"\n");
        std::fs::write(co.join(".agent-fleet/fleet.toml"), toml).unwrap();
        let push = || {
            sh(&co, &["add", "."]);
            sh(&co, &["commit", "-q", "-m", "review"]);
            sh(&co, &["push", "-q", "origin", "main"]);
            sh(&co, &["fetch", "-q", "origin"]);
        };
        push();
        let e = format!("{:#}", load(&co, Some(&machine)).err().unwrap());
        assert!(e.contains("[review] also: git show"), "{e}");
        std::fs::write(co.join(".agent-fleet/theirs.md"), "of the base").unwrap();
        push();
        let (repo, _) = load(&co, Some(&machine)).unwrap();
        assert_eq!(repo.also, ["of the machine", "of the base"]);
    }

    #[test]
    fn a_base_file_that_only_adds_to_the_machines_still_has_its_reviewers() {
        let d = tempfile::tempdir().unwrap();
        let co = d.path().join("co");
        let machine = d.path().join("machine");
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::write(machine.join("fleet.toml"), TOML).unwrap();
        sh(d.path(), &["init", "-q", "--bare", "origin"]);
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "ready = \"./dev ready\"\n",
        )
        .unwrap();
        sh(&co, &["add", "."]);
        sh(&co, &["commit", "-q", "-m", "keys"]);
        sh(&co, &["push", "-q", "origin", "main"]);
        sh(&co, &["fetch", "-q", "origin"]);
        let (repo, note) = load(&co, Some(&machine)).unwrap();
        assert_eq!(note, None);
        assert!(!repo.cfg.profiles["devin"].review.is_empty());
        assert_eq!(repo.cfg.ready.as_deref(), Some("./dev ready"));
    }

    #[test]
    fn a_base_branch_review_profile_the_working_tree_lacks_is_dropped_and_said() {
        let d = tempfile::tempdir().unwrap();
        let co = d.path().join("co");
        sh(d.path(), &["init", "-q", "--bare", "origin"]);
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        let toml = TOML.replace("review = \"sonnet\"", "review = \"opus\"")
            + "[profiles.opus]\nkind = \"claude\"\nprefix = \"o-\"\n";
        std::fs::write(co.join(".agent-fleet/fleet.toml"), &toml).unwrap();
        sh(&co, &["add", "."]);
        sh(&co, &["commit", "-q", "-m", "opus"]);
        sh(&co, &["push", "-q", "origin", "main"]);
        // The working tree predates the opus profile: the host's spawn could not start it.
        std::fs::write(co.join(".agent-fleet/fleet.toml"), TOML).unwrap();
        let (repo, note) = load(&co, None).unwrap();
        assert!(repo.cfg.profiles["devin"].review.is_empty());
        let n = note.unwrap();
        assert!(n.contains("\"opus\"") && n.contains("pull"), "{n}");
    }

    const RELEASE_TOML: &str = "session = \"s\"\nbrief = \"b.md\"\n[review]\nrelease = \"ready\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n";

    /// #566: devin's READY at `sha`, its reviewer spawned (ok) into `tree` and so `Running`.
    fn running_review(tree: &str, sha: &str, toml: &str) -> (State, BTreeMap<String, Repo>) {
        let mut s = worker("devin");
        for sp in s.spawns.values_mut() {
            sp.set_result_for_test(Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/dv-7".into(),
                ok: true,
                pane: Some("w:7".into()),
                worktree: Some(tree.into()),
                error: None,
                model: None,
            }));
        }
        tell(&mut s, "READY", "o/r#12", sha);
        apply(
            &mut s,
            ActorKind::Host,
            "host:h",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/dv-7".into(),
                host: "h".into(),
                kind: None,
                pane: Some("w:7".into()),
                state: AgentState::Idle,
            }),
        );
        let r = repos(toml, None);
        let w = oks(&s, &r).remove(0);
        let host_actor = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                body,
            )
        };
        let req = host_actor(Known::SpawnRequested(Box::new(w.request.clone())));
        let id = req.id.clone();
        s.apply(&req.into_event());
        s.apply(
            &host_actor(Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: w.request.agent,
                ok: true,
                pane: None,
                worktree: w.request.worktree,
                error: None,
                model: None,
            }))
            .re(&id)
            .into_event(),
        );
        (s, r)
    }

    #[test]
    fn release_is_due_only_for_a_ready_profile_whose_reviewer_works_in_its_tree() {
        let (_d, tree, sha) = git_tree();
        let t = tree.to_string_lossy().into_owned();
        let (s, r) = running_review(&t, &sha, RELEASE_TOML);
        // #902: an idle that only a file's words told releases no pane.
        assert!(
            release::due(&s, "h", "s", &r, &|_| true).is_empty(),
            "unproven"
        );
        let got = release::due(&s, "h", "s", &r, &|_| false);
        let [d] = got.as_slice() else {
            panic!("{got:?}")
        };
        assert_eq!(
            (d.agent.as_str(), d.pane.as_deref(), d.pr, d.sha.as_str()),
            ("agent:h/s/dv-7", Some("w:7"), 12, sha.as_str())
        );
        assert_eq!(d.tree, t);
        let mut adopted = s.clone();
        for sp in adopted.spawns.values_mut() {
            sp.adopted = sp.request.agent == "agent:h/s/dv-7";
        }
        assert!(
            release::due(&adopted, "h", "s", &r, &|_| false).is_empty(),
            "adopted"
        );
        // `keep` (the default) changes nothing; another host's tick owes nothing.
        let (keep, kr) = running_review(&t, &sha, TOML);
        assert!(
            release::due(&keep, "h", "s", &kr, &|_| false).is_empty(),
            "keep"
        );
        assert!(
            release::due(&s, "other", "s", &r, &|_| false).is_empty(),
            "other host"
        );
        // A reviewer in its own light tree is no reason to close the author's pane.
        let (light, lr) = running_review("/w/not-a-git-tree", &sha, RELEASE_TOML);
        assert!(
            release::due(&light, "h", "s", &lr, &|_| false).is_empty(),
            "light"
        );
        // A claude author reviews itself: its profile names no `review`.
        let claude = RELEASE_TOML.replace(
            "[[rules]]\nprofile = \"devin\"",
            "[[rules]]\nprofile = \"sonnet\"",
        );
        let mut cs = s.clone();
        for sp in cs.spawns.values_mut() {
            if sp.request.agent == "agent:h/s/dv-7" {
                sp.request.profile = "sonnet".into();
            }
        }
        assert!(
            release::due(&cs, "h", "s", &repos(&claude, None), &|_| false).is_empty(),
            "claude"
        );
        // Mid-turn (working or blocked): not at rest, not released.
        for state in [
            AgentState::Working,
            AgentState::Blocked,
            AgentState::Unknown,
        ] {
            let mut busy = s.clone();
            busy.agents.get_mut("agent:h/s/dv-7").unwrap().state = state;
            assert!(
                release::due(&busy, "h", "s", &r, &|_| false).is_empty(),
                "{state:?}"
            );
        }
        let mut done = s.clone();
        done.agents.get_mut("agent:h/s/dv-7").unwrap().state = AgentState::Done;
        assert_eq!(
            release::due(&done, "h", "s", &r, &|_| false).len(),
            1,
            "done is at rest"
        );
        // Already released (its pane gone, so it is not up): never closed twice.
        let mut down = s.clone();
        down.agents.remove("agent:h/s/dv-7");
        assert!(
            release::due(&down, "h", "s", &r, &|_| false).is_empty(),
            "down"
        );
    }

    #[tokio::test]
    async fn release_refuses_a_dirty_tree_a_moved_head_or_an_unpushed_sha() {
        let d = tempfile::tempdir().unwrap();
        let origin = d.path().join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        sh(&origin, &["init", "-q", "--bare", "-b", "main"]);
        let tree = d.path().join("tree");
        sh(d.path(), &["clone", "-q", origin.to_str().unwrap(), "tree"]);
        std::fs::write(tree.join("f"), "f\n").unwrap();
        sh(&tree, &["add", "f"]);
        sh(&tree, &["commit", "-qm", "one"]);
        let t = tree.to_str().unwrap();
        let sha = sh(&tree, &["rev-parse", "HEAD"]);
        // No pushed upstream yet.
        let no_up = release::refusal(t, &sha).await.unwrap();
        assert!(no_up.contains("upstream"), "{no_up}");
        sh(&tree, &["push", "-q", "-u", "origin", "main"]);
        assert_eq!(release::refusal(t, &sha).await, None, "clean and pushed");
        // The READY sha is not the head: a newer local commit, pushed or not.
        std::fs::write(tree.join("f"), "g\n").unwrap();
        let dirty = release::refusal(t, &sha).await.unwrap();
        assert!(dirty.contains("uncommitted"), "{dirty}");
        sh(&tree, &["commit", "-qam", "two"]);
        let moved = release::refusal(t, &sha).await.unwrap();
        assert!(moved.contains("not the READY sha"), "{moved}");
        // HEAD is the READY sha but the pushed branch moved past it.
        let new = sh(&tree, &["rev-parse", "HEAD"]);
        sh(&tree, &["push", "-q"]);
        let stale = release::refusal(t, &sha).await.unwrap();
        assert!(stale.contains("not the READY sha"), "{stale}");
        assert_eq!(release::refusal(t, &new).await, None);
    }

    /// #566 / #902: a released agent's pane is closed and nothing else: its tree is the spawn's
    /// own, so no sweep takes it, and the release writes no retire.
    #[test]
    fn a_released_tree_is_never_sweep_eligible() {
        let (_d, tree, sha) = git_tree();
        let t = tree.to_string_lossy().into_owned();
        let (mut s, r) = running_review(&t, &sha, RELEASE_TOML);
        // The release closes the pane: the agent goes down, its spawn record stays.
        s.agents.remove("agent:h/s/dv-7");
        assert!(s.retires.is_empty(), "release asks for no retire");
        let spawn_trees: HashSet<String> = s
            .spawns
            .values()
            .filter_map(|sp| {
                sp.result()
                    .and_then(|r| r.worktree.as_deref())
                    .map(crate::scan::real)
            })
            .collect();
        assert!(spawn_trees.contains(&crate::scan::real(&t)));
        // Detached, under the temp root and named by a glob: every orphan test passes, yet the
        // spawn's tree is never a candidate.
        sh(&tree, &["checkout", "-q", "--detach"]);
        let temp = [tree.parent().unwrap().to_path_buf()];
        let name = tree.file_name().unwrap().to_string_lossy().into_owned();
        let taken = crate::sweep::orphan_candidates(
            std::slice::from_ref(&tree),
            Path::new("/nonexistent-scratch"),
            &temp,
            &[name],
            None,
            &spawn_trees,
        );
        assert!(taken.is_empty(), "{taken:?}");
        let _ = r;
    }

    /// #566: `running_review`, the reviewer posted `findings` at `sha`, and the released
    /// implementer is down.
    fn reviewed_and_released(findings: u64) -> (State, BTreeMap<String, Repo>) {
        let (_d, tree, sha) = git_tree();
        let t = tree.to_string_lossy().into_owned();
        let (mut s, r) = running_review(&t, &sha, RELEASE_TOML);
        let reviewer = s
            .spawns
            .values()
            .find(|sp| sp.request.name.contains("rv"))
            .unwrap()
            .request
            .agent
            .clone();
        apply(
            &mut s,
            ActorKind::Agent,
            &reviewer,
            Known::ReviewPosted(crate::event::ReviewPosted {
                repo: "o/r".into(),
                pr: 12,
                sha,
                findings,
            }),
        );
        s.agents.remove("agent:h/s/dv-7");
        s.agents.insert_away("agent:h/s/dv-7".into(), Utc::now());
        (s, r)
    }

    /// #2823: with `[classes]` the reviewer never goes down a class.
    #[test]
    fn the_hosts_reviewer_keeps_a_readers_class() {
        let toml = |review: &str, classes: &str| {
            let profiles: String = ["opus", "opus2", "sonnet"]
                .map(|p| format!("[profiles.{p}]\nkind = \"claude\"\nprefix = \"{p}-\"\n"))
                .concat();
            format!(
                "session = \"s\"\nbrief = \"b.md\"\n{profiles}[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = {review}\n[[rules]]\nprofile = \"devin\"\n{classes}"
            )
            .replace("[profiles.opus]\n", &format!("[profiles.opus]\nreview = {review}\n"))
        };
        let classes = "[classes]\nstrong = [\"opus\", \"opus2\"]\nmedium = [\"sonnet\"]\n";
        let pick = |author: &str, review: &str, classes: &str| {
            let mut s = worker(author);
            tell(&mut s, "READY", "o/r#12", SHA);
            s.spawns.clear();
            due(&s, "h", "s", &repos(&toml(review, classes), None))
                .remove(0)
                .map(|w| w.request.profile)
        };
        let got = |a: &str, r: &str, c: &str| pick(a, r, c).map_err(|e| e.why).unwrap();
        // The first candidate is of another class: the one of the reader's is taken.
        assert_eq!(got("devin", r#"["sonnet", "opus"]"#, classes), "opus");
        assert_eq!(got("devin", r#"["sonnet", "opus"]"#, ""), "sonnet");
        // The author's profile alone is left in the class; another of it goes first.
        assert_eq!(got("opus", r#"["opus", "sonnet"]"#, classes), "opus");
        assert_eq!(got("opus", r#"["opus", "sonnet"]"#, ""), "sonnet");
        assert_eq!(got("opus", r#"["opus", "opus2"]"#, classes), "opus2");
        let e = pick("devin", r#"["sonnet"]"#, classes).unwrap_err();
        assert!(e.why.contains("reader's class"), "{}", e.why);
    }

    /// #2823: the fix agent's fallback keeps the class of the implementer's profile.
    #[test]
    fn a_fix_agents_fallback_keeps_the_class() {
        let (mut s, _) = reviewed_and_released(1);
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: Vec::new(),
                plan: Some("no credit".into()),
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now() - chrono::Duration::minutes(1)),
            },
        );
        let toml = |classes: &str| {
            let t = RELEASE_TOML.replace(
                "review = \"sonnet\"\n",
                "review = \"sonnet\"\nfallback = \"sonnet\"\n",
            );
            format!("{t}{classes}")
        };
        let to = |classes: &str| {
            release::fix_due(&s, "h", "s", &repos(&toml(classes), None))
                .first()
                .map(|f| f.to.clone())
        };
        assert_eq!(to("").as_deref(), Some("sonnet"));
        assert_eq!(
            to("[classes]\ncheap = [\"devin\", \"sonnet\"]\n").as_deref(),
            Some("sonnet")
        );
        assert_eq!(to("[classes]\ncheap = [\"devin\"]\n"), None);
    }

    #[test]
    fn findings_on_a_released_implementers_pr_owe_one_fix_agent_of_its_profile() {
        let (s, r) = reviewed_and_released(2);
        let got = release::fix_due(&s, "h", "s", &r);
        let [f] = got.as_slice() else {
            panic!("{got:?}")
        };
        assert_eq!(
            (f.agent.as_str(), f.to.as_str(), f.repo.as_str(), f.pr),
            ("agent:h/s/dv-7", "devin", "o/r", 12)
        );
        assert!(
            f.note.contains("o/r#12") && f.note.contains("2 findings"),
            "{}",
            f.note
        );
        assert!(
            release::fix_due(&s, "other", "s", &r).is_empty(),
            "another host"
        );
        // The fix agent's request names the cause on the wire; the table then refuses a second
        // request for the same review, whatever the host asks again.
        let mut asked = s.clone();
        let sp = asked.spawn_of("agent:h/s/dv-7").unwrap().request.clone();
        let mut req = sp.clone();
        req.name = "dv-7-2".into();
        req.agent = "agent:h/s/dv-7-2".into();
        req.replaces = Some("agent:h/s/dv-7".into());
        req.handoff = Some(crate::handoff::Why::Release);
        apply(
            &mut asked,
            ActorKind::Host,
            "host:h",
            Known::SpawnRequested(Box::new(req)),
        );
        assert!(
            matches!(
                asked.spawn_of("agent:h/s/dv-7").unwrap().handoff,
                crate::handoff::Handoff::Requested {
                    why: crate::handoff::Why::Release,
                    ..
                }
            ),
            "{:?}",
            asked.spawn_of("agent:h/s/dv-7").unwrap().handoff
        );
        assert!(
            release::fix_due(&asked, "h", "s", &r).is_empty(),
            "never two for one review"
        );
    }

    #[test]
    fn no_fix_agent_for_a_clean_review_keep_or_a_live_implementer() {
        let (clean, r) = reviewed_and_released(0);
        assert!(release::fix_due(&clean, "h", "s", &r).is_empty(), "n = 0");
        let c = release::clean_due(&clean, "h", "s", &r);
        assert_eq!((c.len(), c[0].pr), (1, 12), "the lead is told once per sha");
        let keep = repos(TOML, None);
        assert!(
            release::clean_due(&clean, "h", "s", &keep).is_empty(),
            "keep"
        );
        let (found, r2) = reviewed_and_released(1);
        assert!(
            release::clean_due(&found, "h", "s", &r2).is_empty(),
            "n > 0"
        );
        let (s, r) = reviewed_and_released(1);
        assert_eq!(release::fix_due(&s, "h", "s", &r).len(), 1);
        let keep = repos(TOML, None);
        assert!(release::fix_due(&s, "h", "s", &keep).is_empty(), "keep");
        let mut adopted = s.clone();
        for sp in adopted.spawns.values_mut() {
            sp.adopted = true;
        }
        assert!(
            release::fix_due(&adopted, "h", "s", &r).is_empty(),
            "adopted"
        );
        let mut up = s.clone();
        apply(
            &mut up,
            ActorKind::Host,
            "host:h",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/dv-7".into(),
                host: "h".into(),
                kind: None,
                pane: Some("w:7".into()),
                state: AgentState::Idle,
            }),
        );
        assert!(release::fix_due(&up, "h", "s", &r).is_empty(), "still up");
    }

    #[test]
    fn a_failed_fix_agent_handoff_is_not_retried_on_the_next_pass() {
        let (mut s, r) = reviewed_and_released(1);
        let id = release::fix_due(&s, "h", "s", &r)[0].spawn.clone();
        s.spawns.get_mut(&id).unwrap().handoff = crate::handoff::Handoff::Failed {
            spawn: "req".into(),
            why: "no room".into(),
            at: Utc::now(),
        };
        assert!(release::fix_due(&s, "h", "s", &r).is_empty());
    }
}
