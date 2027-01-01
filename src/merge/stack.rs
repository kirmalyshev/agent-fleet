//! `agent-fleet merge --batch <owner/repo>` (#2006): approved PRs stacked as their squash merges
//! would land, the stack checked by the repository's gate, and each PR merged by the plain
//! merge's own rules once the check covers it. `batch::Batch` is the table; this file does what
//! `Batch::next` says and writes each step it took as `merge.batch`.
//!
//! Nothing merges that the check did not cover: the base must have the tree of the stack under
//! the PR, and the merge about to be issued the tree of the stack with it (`Covered`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};

use super::{
    Ask, BATCH_LOCK, Config, HubNow, UpdateFirst, admit, checks, git, merged_line, pr_view,
    rebuild, refuses_one, run_detaching, run_gate, terminal_done,
};
use crate::agent_id::agent_place;
use crate::batch::{Batch, Next};
use crate::event::{BatchMember, BatchStep, Envelope, Known, MsgSent, TellKind};
use crate::pr_lifecycle::{PrLifecycle, VerdictState};
use crate::red_main::Cache;
use crate::state::State;

/// The most a `report` or a `why` holds: an event has a size limit (`event::MAX_EVENT_BYTES`),
/// and escaping can make a byte six.
const TEXT_MAX: usize = 4096;

/// How long a running batch waits for a hub that does not answer: each of its merges moves
/// main, and the hub then updates and restarts.
pub(crate) const HUB_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// `read`, again every `pause` while nothing answers or the answer breaks off, for at most
/// `bound`. Every other error is the answer: a status, or a body that does not parse.
pub(crate) async fn when_up<T, F, Fut>(
    bound: std::time::Duration,
    pause: std::time::Duration,
    say: &(dyn Fn(String) + Sync),
    read: F,
) -> Result<T>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let start = std::time::Instant::now();
    let mut told = false;
    loop {
        match read().await {
            Err(e)
                if start.elapsed() < bound
                    && e.downcast_ref::<reqwest::Error>().is_some_and(broke_off) =>
            {
                if !told {
                    say(format!("batch: waiting for the hub ({e:#})"));
                    told = true;
                }
                tokio::time::sleep(pause).await;
            }
            answer => return answer,
        }
    }
}

/// No hub, or one that stopped in the middle: the connection refused or closed, or the body
/// cut off.
fn broke_off(e: &reqwest::Error) -> bool {
    e.is_connect() || e.is_timeout() || e.is_request() || e.is_body() || e.is_decode()
}

/// A change under one of these is judged by the base's copy, so the PRs stacked on it would be
/// checked by the old one: such a PR goes alone.
const ALONE: [&str; 4] = [
    ".github/",
    "scripts/merge-gate",
    "scripts/lint-agents.sh",
    ".agent-fleet/rebuild.sh",
];

/// The reducer's inputs: the list `scripts/merge-gate.sh` replays for, as this program was built
/// with it. It only shapes a batch; the gate reads the base tip's own.
const REDUCER: &str = include_str!("../../scripts/replay-files.txt");

fn in_reducer(file: &str) -> bool {
    REDUCER
        .lines()
        .filter(|p| !p.is_empty() && !p.starts_with('#'))
        .any(|p| file == p || (p.ends_with('/') && file.starts_with(p)))
}

/// The trees of the stack on each side of one PR.
pub(crate) struct Covered {
    pub before: String,
    pub after: String,
    pub ci: Arc<Cache>,
}

impl Covered {
    /// What a gate of one PR ran (#2852): `head` merged into the base commit it ran against.
    pub(super) async fn of_gate(co: &Path, ran_on: &str, head: &str) -> Result<Self> {
        let (after, _) = rebuild::git_merge_tree(co, head, ran_on)
            .await
            .map_err(|e| anyhow!("git merge-tree: {e}"))?;
        Ok(Self {
            before: tree_of(co, ran_on).await?,
            after,
            ci: Arc::default(),
        })
    }

    /// The base still has the tree the check built on, and merging `head` into it gives the tree
    /// the check ran.
    pub(super) async fn holds(&self, a: &Ask<'_>, base: &str, head: &str) -> Result<()> {
        let n = a.pr;
        let co = (a.checkout)()?;
        let tip = fetch(&co, base, &[n]).await?;
        if tree_of(&co, &tip).await? != self.before {
            bail!(
                "#{n}: {base} moved by a merge that is not the batch's: the check covers it no more"
            );
        }
        let (tree, conflicts) = rebuild::git_merge_tree(&co, head, &tip)
            .await
            .map_err(|e| anyhow!("git merge-tree: {e}"))?;
        if !conflicts.is_empty() || tree != self.after {
            bail!("#{n}: merging {head} into {base} does not give the tree the check ran");
        }
        Ok(())
    }
}

/// The base's tip, fetched with the heads of `prs`.
pub(super) async fn fetch(co: &Path, base: &str, prs: &[u64]) -> Result<String> {
    let remote = format!("refs/remotes/origin/{base}");
    let mut args = vec![
        "fetch".to_string(),
        "-q".into(),
        "origin".into(),
        format!("+refs/heads/{base}:{remote}"),
    ];
    args.extend(prs.iter().map(|n| format!("pull/{n}/head")));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::update::retry_fetch(|| git(co, &args))
        .await
        .map_err(|e| anyhow!("git fetch in {}: {e}", co.display()))?;
    git(co, &["rev-parse", &remote])
        .await
        .map_err(|e| anyhow!("git rev-parse {remote}: {e}"))
}

async fn tree_of(co: &Path, commit: &str) -> Result<String> {
    git(co, &["rev-parse", &format!("{commit}^{{tree}}")])
        .await
        .map_err(|e| anyhow!("git rev-parse {commit}: {e}"))
}

/// The hub, as the runner reads and writes it.
pub(crate) trait Hub {
    async fn state(&self) -> Result<State>;
    /// Writes one event as the runner and returns its id.
    async fn write(&self, re: Option<&str>, body: Known) -> Result<String>;
}

/// What a batch of one repository runs with.
pub(crate) struct Setup<'a> {
    pub gh: &'a str,
    pub repo: &'a str,
    /// Who runs it: its id writes the steps.
    pub caller: &'a str,
    pub project: &'a str,
    pub machine: &'a Config,
    /// The jobs of ended runs of the base, asked once for the whole batch.
    pub ci: Arc<Cache>,
    pub checkout: &'a (dyn Fn() -> Result<PathBuf> + Sync),
    pub hub_now: &'a HubNow,
    pub tick: std::time::Duration,
    /// When the batch began: its place in the line for the gate through all its rounds, as a
    /// merge let in between would void what the stack proved.
    pub place: super::Place,
}

impl Setup<'_> {
    fn ask<'b>(&'b self, pr: u64, sha: &'b str, hub: &'b State) -> Ask<'b> {
        Ask {
            gh: self.gh,
            repo: self.repo,
            pr,
            sha,
            allow_pin_rewind: None,
            skip_review: None,
            caller: Some(self.caller),
            hub: Some(hub),
            hub_now: Some(self.hub_now),
            machine: self.machine,
            checkout: self.checkout,
            tick: self.tick,
            gh_limit: crate::forge::LIMIT,
            place: self.place.clone(),
        }
    }
}

/// One PR ready for a batch.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub pr: u64,
    /// The head to merge.
    pub sha: String,
    pub base: String,
    ready: DateTime<Utc>,
    fixes_main: bool,
    /// A red of the base concerns it (`red_main::holding`).
    held: bool,
    alone: bool,
    /// Its place in `--only`; 0 without one.
    at: usize,
    /// The place of its work in the order of goals and tasks (`priority`); `usize::MAX` without.
    place: usize,
    /// The files it changes.
    files: Vec<String>,
    reducer: Reducer,
    /// Its head is not the one its READY named: merges of the base were taken into it, the
    /// runner's rebuild among them.
    updated: bool,
    /// Why its required checks do not count yet.
    waits: Option<String>,
    /// The checks GitHub lists for its head.
    listed: Vec<String>,
}

/// What a run would take, and what it prepares for the run after it.
pub(crate) struct Gathered {
    /// The batch, in merge order.
    pub members: Vec<Candidate>,
    /// PRs with built files left out of this batch, to rebuild on their base: in order, until
    /// one is pushed.
    pub next: Vec<Candidate>,
    /// The batch's PR with built files that `next` waits for; without one, rebuilt now.
    pub after: Option<u64>,
}

/// What a PR does to the reducer, under a gate that replays the log for one.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Reducer {
    Untouched,
    Changes,
    /// And its body names differences the replay may show (`replay: expected /path`). The gate
    /// joins these lines over the whole stack, so one could hide another PR's unmeant difference
    /// at the same path.
    Expects,
}

/// The batch this run would take, in merge order, at most `max`; `say` names each PR left out
/// and why. `only`, when it names any: these PRs alone, merged in this order.
pub(crate) async fn gather(
    s: &Setup<'_>,
    state: &State,
    only: &[u64],
    max: usize,
    say: &(dyn Fn(String) + Sync),
) -> Result<Gathered> {
    let mut approved = BTreeMap::new();
    for (key, life) in &state.prs {
        let PrLifecycle::Open(open) = life else {
            continue;
        };
        let Some((repo, n)) = key.rsplit_once('#') else {
            continue;
        };
        let VerdictState::Ready { at, .. } = &open.verdict else {
            continue;
        };
        let (true, Ok(n)) = (repo.eq_ignore_ascii_case(s.repo), n.parse::<u64>()) else {
            continue;
        };
        approved.insert(n, *at);
    }
    let asked: Vec<u64> = match only {
        [] => approved.keys().copied().collect(),
        _ => only.to_vec(),
    };
    // Read side by side, as GitHub is slow to answer; taken in the order asked.
    let answers = futures_util::future::join_all(asked.iter().map(|&n| {
        let at = approved.get(&n).copied();
        async move {
            match at {
                Some(at) => candidate(s, state, n, at, say).await,
                None => Err(anyhow!("the hub holds no READY verdict for it")),
            }
        }
    }))
    .await;
    let ranks = crate::priority::ranks(state, "");
    let mut ready = Vec::new();
    for (place, (n, answer)) in asked.iter().zip(answers).enumerate() {
        match answer {
            Ok(mut c) => {
                c.at = if only.is_empty() { 0 } else { place };
                let key = State::verdict_key(s.repo, *n);
                c.place = ranks.get(&key).and_then(|r| r.place).unwrap_or(usize::MAX);
                ready.push(c);
            }
            Err(e) => say(format!("#{n} left out: {e:#}")),
        }
    }
    let Some(base) = ready.first().map(|c| c.base.clone()) else {
        return Ok(Gathered {
            members: ready,
            next: Vec::new(),
            after: None,
        });
    };
    let ci = crate::red_main::read(s.gh, s.repo, &base, &s.ci)
        .await
        .with_context(|| format!("cannot tell whether {base} is red"))?;
    for note in &ci.unread {
        say(format!("CI of {base}: {note}"));
    }
    for lifted in &ci.lifted {
        say(format!("{base}: {}", lifted.says()));
    }
    let reds = ci.red;
    if !reds.is_empty() {
        for c in &mut ready {
            let body = crate::forge::pr_body_in_json(super::forge_of(s.gh), s.repo, c.pr).await?;
            c.fixes_main = crate::red_main::fix_named(&body, &reds);
            let (holds, lines) = crate::red_main::holding(s.gh, s.repo, &base, &c.sha, &reds).await;
            c.held = !holds.is_empty();
            if c.held && !c.fixes_main {
                lines.iter().for_each(|l| say(format!("#{}: {l}", c.pr)));
            }
        }
    }
    let built = built_files(s, &base).await?;
    let stale = behind(s, &base, &built, &mut ready).await?;
    let (ready, rebuild) = one_page(ready, &built, &stale, say);
    let mut taken = order(ready, max, &built, say);
    let mut queue = rebuild;
    for c in &queue {
        say(format!(
            "#{} left out: {base} changed the built files after its head",
            c.pr
        ));
    }
    let mut members = taken.members.iter();
    taken.after = members.find(|m| changes_built(m, &built)).map(|m| m.pr);
    queue.append(&mut taken.next);
    taken.next = queue;
    if !taken.next.is_empty() {
        let prs: Vec<String> = taken.next.iter().map(|c| format!("#{}", c.pr)).collect();
        let when = match taken.after {
            Some(_) => "once this batch's built files have merged",
            None => "now",
        };
        say(format!(
            "rebuilt {when}: the first of {} that can be",
            prs.join(", ")
        ));
    }
    Ok(taken)
}

fn changes_built(c: &Candidate, built: &[String]) -> bool {
    c.files.iter().any(|f| built.contains(f))
}

/// Which PRs with built files are behind the base's last commit that changed one: merged, such a
/// head may give built files that match no source (#2006). A current head moved past its READY also
/// waits for every required check GitHub has yet to list.
async fn behind(
    s: &Setup<'_>,
    base: &str,
    built: &[String],
    ready: &mut [Candidate],
) -> Result<BTreeSet<u64>> {
    let mut stale = BTreeSet::new();
    let pages: Vec<u64> = ready
        .iter()
        .filter(|c| c.base == base && changes_built(c, built))
        .map(|c| c.pr)
        .collect();
    if pages.is_empty() {
        return Ok(stale);
    }
    let co = (s.checkout)()?;
    let tip = fetch(&co, base, &pages).await?;
    let paths: Vec<String> = built.iter().map(|p| format!(":(literal){p}")).collect();
    let mut args = vec!["log", "-1", "--format=%H", tip.as_str(), "--"];
    args.extend(paths.iter().map(String::as_str));
    let last = git(&co, &args)
        .await
        .map_err(|e| anyhow!("git log {base}: {e}"))?;
    let required = crate::red_main::required_names(s.gh, s.repo, base)
        .await
        .with_context(|| format!("what {base} requires is unreadable"))?;
    for c in ready.iter_mut().filter(|c| pages.contains(&c.pr)) {
        let holds = ["merge-base", "--is-ancestor", last.as_str(), c.sha.as_str()];
        if !last.is_empty() && git(&co, &holds).await.is_err() {
            stale.insert(c.pr);
            continue;
        }
        let unlisted: Vec<&str> = required
            .iter()
            .filter(|n| !c.listed.contains(n))
            .map(String::as_str)
            .collect();
        if c.updated && c.waits.is_none() && !unlisted.is_empty() {
            c.waits = Some(format!("checks not listed yet: {}", unlisted.join(", ")));
        }
    }
    Ok(stale)
}

/// Leaves out the PRs whose checks do not count yet, and of those with built files each that must
/// not be taken now. Also those behind, to rebuild, in order. While the checks of an
/// updated one run, no other is taken or rebuilt, but a fix of main; one whose checks failed is
/// no candidate, so it holds nothing back.
fn one_page(
    mut ready: Vec<Candidate>,
    built: &[String],
    stale: &BTreeSet<u64>,
    say: &(dyn Fn(String) + Sync),
) -> (Vec<Candidate>, Vec<Candidate>) {
    ready.sort_by_key(|c| (!c.fixes_main, c.at, c.place, c.ready, c.pr));
    let flight = ready
        .iter()
        .find(|c| {
            changes_built(c, built) && !stale.contains(&c.pr) && c.updated && c.waits.is_some()
        })
        .map(|c| c.pr);
    let mut rebuild = Vec::new();
    ready.retain(|c| {
        // A red main holds it: `order` says so, and it gets no push.
        let page = changes_built(c, built) && (c.fixes_main || !c.held);
        let why = if page && !c.fixes_main && flight.is_some_and(|f| f != c.pr) {
            let f = flight.unwrap_or_default();
            format!("#{f} is updated and its checks run: one PR with built files at a time")
        } else if page && stale.contains(&c.pr) {
            rebuild.push(c.clone());
            return false;
        } else if let Some(why) = &c.waits {
            why.clone()
        } else {
            return true;
        };
        say(format!("#{} left out: {why}", c.pr));
        false
    });
    // A fix of main is rebuilt before another's built files go in and put it behind again.
    if let Some(fix) = rebuild.first().filter(|c| c.fixes_main) {
        ready.retain(|c| {
            let keep = c.fixes_main || !changes_built(c, built);
            if !keep {
                say(format!("#{} left out: #{} is rebuilt first", c.pr, fix.pr));
            }
            keep
        });
    }
    (ready, rebuild)
}

/// Rebuilds the first of `next` that can be on its base, also where git merges it clean: its
/// checks run while other batches go on, and it merges in a later one. Nothing waits here, and
/// nothing fails: what goes wrong is said, on the PR too, and the next one is tried.
pub(crate) async fn rebuild_next(
    s: &Setup<'_>,
    state: &State,
    next: &[Candidate],
    say: &(dyn Fn(String) + Sync),
) {
    for c in next {
        let n = c.pr;
        // A READY that was taken back meanwhile gets no push.
        if let Err(e) = super::verdict(s.repo, n, Some(state)) {
            say(format!("#{n} not rebuilt: {e}"));
            continue;
        }
        let a = s.ask(n, &c.sha, state);
        match rebuild::push(&a, &c.base, &c.sha, true, say).await {
            Ok(new) => {
                let text = format!(
                    "agent-fleet merge: pushed {new}, `{}` merged into {} with the built files \
                     built from both, since `{0}` changed them after your head. The READY carries \
                     to it; it merges in a later batch, once its checks pass. A push of yours on \
                     top needs a new READY.",
                    c.base, c.sha
                );
                let via = super::forge_of(s.gh);
                if let Err(e) = crate::forge::post_comment(via, s.repo, n, &text).await {
                    say(format!("#{n}: rebuilt, but the PR was not told: {e:#}"));
                }
                return;
            }
            Err(why) => {
                say(format!("#{n} not rebuilt: {why}"));
                if let Err(e) = tell_unbuilt(s, c, &why).await {
                    say(format!("#{n}: the PR was not told: {e:#}"));
                }
            }
        }
    }
}

/// Says on the PR, once a head, why it cannot be rebuilt. Paths of this machine stay here.
async fn tell_unbuilt(s: &Setup<'_>, c: &Candidate, why: &str) -> Result<()> {
    let start = format!("agent-fleet merge: could not rebuild {} ", c.sha);
    if crate::forge::has_comment(super::forge_of(s.gh), s.repo, c.pr, &start).await? {
        return Ok(());
    }
    let why: Vec<&str> = why
        .split_whitespace()
        .map(
            |w| match w.trim_start_matches(['\'', '"', '(']).starts_with('/') {
                true => "<path>",
                false => w,
            },
        )
        .collect();
    let text = format!(
        "{start}on `{}`: {}. It merges in no batch until it is rebuilt: a conflict or a broken \
         build is its author's to mend.",
        c.base,
        why.join(" ")
    );
    crate::forge::post_comment(super::forge_of(s.gh), s.repo, c.pr, &text).await
}

/// What the base's rebuild script builds; none when it has no such script.
async fn built_files(s: &Setup<'_>, base: &str) -> Result<Vec<String>> {
    match crate::forge::file(super::forge_of(s.gh), s.repo, rebuild::SCRIPT, base).await {
        Ok(Some(script)) => rebuild::listed(&script, &(s.checkout)()?).await,
        Ok(None) => Ok(Vec::new()),
        Err(e) => Err(e.context(format!("read {base}'s {}", rebuild::SCRIPT))),
    }
}

/// The order and the cut: `Fixes-main` first, then as `--only` named them, then the order of
/// goals and tasks (`priority`), then the oldest READY; while main is red one fix of it and the PRs no red concerns; a PR that goes alone is a
/// batch of its own when it is first, else waits. At most one changes a built file: two built
/// files that merge without a conflict may match no source. Any number change the reducer: the
/// gate replays once over the stack, and a difference no body names halves the stack until its
/// owner is found. One that names expected differences is the only one of them.
fn order(
    mut ready: Vec<Candidate>,
    max: usize,
    built: &[String],
    say: &(dyn Fn(String) + Sync),
) -> Gathered {
    let none = |members| Gathered {
        members,
        next: Vec::new(),
        after: None,
    };
    ready.sort_by_key(|c| (!c.fixes_main, c.at, c.place, c.ready, c.pr));
    // While main is red: one fix of it, and what no red of it concerns.
    let mut fix = None;
    let before = ready.len();
    ready.retain(|c| {
        if c.fixes_main && fix.is_none() {
            fix = Some(c.pr);
        } else if c.held {
            say(format!(
                "#{} left out: main is red and it is not its fix",
                c.pr
            ));
            return false;
        }
        true
    });
    let Some(first) = ready.first().cloned() else {
        if before > 0 {
            say("main is red and no approved PR gets past it".into());
        }
        return none(ready);
    };
    if first.alone {
        say(format!("#{}: goes alone", first.pr));
        for c in ready.iter().skip(1) {
            say(format!("#{} left out: #{} goes alone", c.pr, first.pr));
        }
        return none(vec![first]);
    }
    // The first taken PR that changes the reducer, and the first that changes a built file.
    // The batch's one PR with built files: a fix of main, else one the runner or its author has
    // already brought onto the base, whose checks ran there. `--only`'s own order stands.
    let mut building = None;
    if ready.iter().all(|c| c.at == 0) {
        let can = || {
            ready
                .iter()
                .filter(|c| !c.alone && c.base == first.base && changes_built(c, built))
        };
        let chosen = can()
            .find(|c| c.fixes_main)
            .or_else(|| can().find(|c| c.updated));
        building = chosen.map(|c| c.pr);
    }
    let mut next = Vec::new();
    let mut reducing: Option<(u64, Reducer)> = None;
    ready.retain(|c| {
        let file = c.files.iter().find(|f| built.contains(f));
        let why = if c.alone {
            "goes alone: the next run takes it".to_string()
        } else if c.base != first.base {
            format!("its base is {}, not {}", c.base, first.base)
        } else if let (Some(f), Some(m)) = (file, building.filter(|m| *m != c.pr)) {
            next.push(c.clone());
            format!("changes the built file {f}, and so does #{m}: one such PR a batch")
        } else if let Some((m, first)) = reducing
            && c.reducer != Reducer::Untouched
            && (first == Reducer::Expects || c.reducer == Reducer::Expects)
        {
            let expects = if first == Reducer::Expects { m } else { c.pr };
            format!(
                "changes the reducer, and so does #{m}: #{expects} names differences with \
                 `replay: expected`, so it is the only such PR of its batch"
            )
        } else {
            building = building.or(file.map(|_| c.pr));
            if c.reducer != Reducer::Untouched {
                reducing = reducing.or(Some((c.pr, c.reducer)));
            }
            return true;
        };
        say(format!("#{} left out: {why}", c.pr));
        false
    });
    for c in ready.iter().skip(max) {
        say(format!("#{} left out: over --max {max}", c.pr));
    }
    ready.truncate(max);
    // Only behind a batch that takes one: `--max` may have cut it.
    let after = ready.iter().find(|c| changes_built(c, built)).map(|c| c.pr);
    if after.is_none() {
        next.clear();
    }
    let reducing: Vec<String> = ready
        .iter()
        .filter(|c| c.reducer != Reducer::Untouched)
        .map(|c| format!("#{}", c.pr))
        .collect();
    if !reducing.is_empty() {
        say(format!(
            "changes the reducer: {}; a replay difference is one of theirs",
            reducing.join(", ")
        ));
    }
    Gathered {
        members: ready,
        next,
        after,
    }
}

async fn candidate(
    s: &Setup<'_>,
    state: &State,
    n: u64,
    ready: DateTime<Utc>,
    say: &(dyn Fn(String) + Sync),
) -> Result<Candidate> {
    let view = pr_view(&s.ask(n, "", state)).await?;
    if view.state != "OPEN" {
        bail!("it is {}", view.state);
    }
    let sha = view.head.clone();
    let breaks: Vec<Option<&str>> = state
        .batches
        .values()
        .filter(|b| b.repo.eq_ignore_ascii_case(s.repo))
        .flat_map(|b| b.breaks(n, &sha))
        .collect();
    let by_hand = format!(
        "if the host was at fault, `agent-fleet merge {}#{n} {sha}` still takes it",
        s.repo
    );
    // One break that was not for the body alone holds until a new head.
    if breaks.contains(&None) {
        bail!("it broke a batch at this head: it needs a new one ({by_hand})");
    }
    if !breaks.is_empty() {
        let body = crate::forge::pr_body_in_json(super::forge_of(s.gh), s.repo, n).await?;
        if breaks.contains(&Some(crate::batch::body_hash(&body).as_str())) {
            bail!(
                "it broke a batch at this head for its body alone, which has not changed since: \
                 mend the body as the gate said, and the next batch takes it ({by_hand})"
            );
        }
    }
    let a = s.ask(n, &sha, state);
    let admitted = admit(&a, &view, say).await?;
    if admitted.cfg.merge.gate.is_none() {
        bail!("no [merge] gate to check a stack with");
    }
    if admitted.cfg.merge.up_to_date {
        bail!("[merge] up_to_date allows no stack");
    }
    let out = match crate::forge::required_checks(super::forge_of(s.gh), s.repo, n).await {
        Ok(out) => out,
        Err(e) if format!("{e:#}").contains("checks reported") => "[]".into(),
        Err(e) => return Err(e),
    };
    let listed: serde_json::Value = serde_json::from_str(&out).context("gh pr checks: bad JSON")?;
    let mut waits = None;
    match checks(&listed) {
        Ok(None) => {}
        Ok(Some(running)) => waits = Some(format!("checks still run: {}", running.join(", "))),
        // No required check at all: a gate of the repository's own is what proves it.
        Err(failed) if failed.is_empty() && admitted.cfg.merge.gate_proves() => {}
        Err(failed) if failed.is_empty() => bail!("{}", super::NO_PROOF_BY_AN_INHERITED_GATE),
        Err(failed) => bail!("required check failed: {}", failed.join(", ")),
    }
    let files = crate::forge::changed_paths(super::forge_of(s.gh), s.repo, n).await?;
    let alone = files.iter().any(|f| ALONE.iter().any(|a| f.starts_with(a)));
    let replays = admitted.cfg.merge.gate.as_deref();
    let reducer = if replays.is_some_and(|g| g.ends_with("merge-gate.sh"))
        && files.iter().any(|f| in_reducer(f))
    {
        let body = crate::forge::pr_body_in_json(super::forge_of(s.gh), s.repo, n).await?;
        // As the gate reads it.
        match body.lines().any(|l| l.starts_with("replay: expected")) {
            true => Reducer::Expects,
            false => Reducer::Changes,
        }
    } else {
        Reducer::Untouched
    };
    if crate::forge::is_draft(super::forge_of(s.gh), s.repo, n).await? {
        bail!("it is a draft");
    }
    let updated = super::verdict(s.repo, n, Some(state))
        .is_ok_and(|(read, _)| !read.eq_ignore_ascii_case(&sha));
    Ok(Candidate {
        place: usize::MAX,
        pr: n,
        sha,
        base: view.base,
        ready,
        fixes_main: false,
        held: false,
        alone,
        at: 0,
        files,
        reducer,
        updated,
        waits,
        listed: listed
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["name"].as_str().map(str::to_string))
            .collect(),
    })
}

/// How a batch ended.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Ran {
    pub merged: Vec<u64>,
    pub broke: Vec<u64>,
    pub checks: u32,
    pub flakes: Vec<Vec<u64>>,
}

struct Runner<'a, H: Hub> {
    s: &'a Setup<'a>,
    hub: &'a H,
    say: &'a (dyn Fn(String) + Sync),
    id: String,
    table: Batch,
    base: String,
    co: PathBuf,
    /// The stack of the newest check, by PR.
    stack: BTreeMap<u64, Covered>,
    /// The tree the base must have: the one the last stack was built on, or the one the last
    /// merge left. `None` before the first stack.
    expect: Option<String>,
    /// The commits of this batch's merges, oldest first.
    commits: Vec<String>,
    /// `[merge] ends_older_runs` of the base, as the newest check read it.
    ends: Vec<String>,
    old_runs: super::old_runs::OldRuns,
    report: String,
    /// The PRs of the newest red stack.
    red: Vec<u64>,
    /// Gate runs beside the table's rounds: a PR run alone before it is blamed.
    alone: u32,
    ran: Ran,
}

/// Runs the batch of `members` (two or more) to its end. A kernel lock on this checkout says for
/// as long as the run lives that it does: one whose runner was killed is ended by its host
/// (`end_dead`) or by the next batch.
pub(crate) async fn run<H: Hub>(
    s: &Setup<'_>,
    hub: &H,
    members: &[Candidate],
    say: &(dyn Fn(String) + Sync),
) -> Result<Ran> {
    let co = (s.checkout)()?;
    let co = co
        .canonicalize()
        .with_context(|| format!("canonicalize {}", co.display()))?;
    let lock = batch_lock(&co).await?;
    let Some(_held) = crate::lock::try_lock(&lock)? else {
        bail!("a batch of {} runs from this checkout already", s.repo);
    };
    // Whoever on this host left one open is dead: it held this lock while it lived. Another
    // host's runner holds another lock, and its own host ends it (`end_dead`).
    let host = |id: &str| agent_place(id).map(|(h, _)| h.to_string());
    let here = host(s.caller);
    for (id, b) in hub.state().await?.batches {
        if b.repo.eq_ignore_ascii_case(s.repo) && !b.ended() && host(&b.by) == here {
            let why = "ended by the next batch of this repository".into();
            let stop = Known::MergeBatch(BatchStep::Stopped { why });
            hub.write(Some(&id), stop).await?;
        }
    }
    let first = members.first().context("an empty batch")?;
    let listed: Vec<BatchMember> = members
        .iter()
        .map(|m| BatchMember {
            pr: m.pr,
            sha: m.sha.clone(),
        })
        .collect();
    let table = Batch::new(s.repo, &listed, s.caller, s.project, Utc::now())
        .context("a PR twice in one batch")?;
    let started = BatchStep::Started {
        repo: s.repo.into(),
        members: listed,
    };
    let id = hub.write(None, Known::MergeBatch(started)).await?;
    let mut r = Runner {
        s,
        hub,
        say,
        id,
        table,
        base: first.base.clone(),
        co,
        stack: BTreeMap::new(),
        expect: None,
        commits: Vec::new(),
        ends: Vec::new(),
        old_runs: Default::default(),
        report: String::new(),
        red: Vec::new(),
        alone: 0,
        ran: Ran::default(),
    };
    let ended = r.drive().await;
    if let Err(e) = &ended {
        let why = crate::cmdline::tail_bytes(&format!("{e:#}"), TEXT_MAX);
        if let Err(w) = r.step(BatchStep::Stopped { why }).await {
            say(format!("the batch's end was not written: {w:#}"));
        }
    }
    // After the batch's end is written: it may wait for GitHub.
    r.end_old_runs(Some(s.tick)).await;
    match ended {
        Ok(()) => {
            r.ran.checks = r.table.round + r.alone;
            r.ran.flakes = r.table.flakes.clone();
            Ok(r.ran)
        }
        Err(e) => Err(e.context(format!(
            "batch stopped after {} checks, merged {:?}",
            r.table.round, r.ran.merged
        ))),
    }
}

async fn batch_lock(co: &Path) -> Result<PathBuf> {
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let common = git(co, &args)
        .await
        .map_err(|e| anyhow!("git rev-parse in {}: {e}", co.display()))?;
    Ok(PathBuf::from(common).join(BATCH_LOCK))
}

impl<H: Hub> Runner<'_, H> {
    /// The table first: a step it refuses is a bug here and is not written.
    async fn step(&mut self, step: BatchStep) -> Result<()> {
        if !self.table.apply(self.s.caller, &step, Utc::now()) {
            bail!("the batch table refuses {step:?} in {:?}", self.table.phase);
        }
        self.hub
            .write(Some(&self.id), Known::MergeBatch(step))
            .await?;
        Ok(())
    }

    async fn drive(&mut self) -> Result<()> {
        loop {
            let ended = self
                .hub
                .state()
                .await?
                .batches
                .get(&self.id)
                .is_some_and(Batch::ended);
            if ended {
                bail!("another writer ended this batch");
            }
            match self.table.next().context("the batch has no next step")? {
                Next::Done => return self.step(BatchStep::Done {}).await,
                Next::Merge(pr) => self.merge(pr).await?,
                Next::Blame(pr) => self.blame(pr).await?,
                Next::Check(n) => self.check(n).await?,
            }
        }
    }

    fn sha_of(&self, pr: u64) -> Result<String> {
        let m = self.table.members.iter().find(|m| m.pr == pr);
        Ok(m.context("not a member")?.sha.clone())
    }

    /// The stack of the first `n` queued PRs on the base as it is, run through the gate.
    async fn check(&mut self, n: usize) -> Result<()> {
        let prs = self.table.queued()[..n].to_vec();
        let Some((state, tip, tree)) = self.build(&prs).await? else {
            return Ok(());
        };
        let round = self.table.round + 1;
        self.step(BatchStep::Checking {
            round,
            prs: prs.clone(),
            tree: tree.clone(),
        })
        .await?;
        (self.say)(format!("batch: check {round}: the stack of {prs:?}"));
        let ok = self.gate(&state, &prs, &tip, &tree).await?;
        if !ok {
            self.red = prs;
        }
        self.step(BatchStep::Checked { round, ok }).await
    }

    /// Stacks `prs` on the base as it is: the state it was built from, its tip and the tip's
    /// tree. `None`: one conflicts, and was left out instead.
    async fn build(&mut self, prs: &[u64]) -> Result<Option<(State, String, String)>> {
        let tip = fetch(&self.co, &self.base, prs).await?;
        let mut prev = tip.clone();
        let mut before = tree_of(&self.co, &tip).await?;
        if self.expect.as_ref().is_some_and(|t| *t != before) {
            bail!(
                "{} moved by a merge that is not the batch's: the proof is void",
                self.base
            );
        }
        self.expect = Some(before.clone());
        let state = self.hub.state().await?;
        self.stack.clear();
        for &pr in prs {
            let sha = self.sha_of(pr)?;
            // Git's answer alone: a PR with built files holds the base's own (`behind`).
            let tree = rebuild::git_merge_tree(&self.co, &sha, &prev).await;
            let tree = match tree.and_then(|(t, conflicts)| match conflicts.as_slice() {
                [] => Ok(t),
                _ => Err(conflicts.join(", ")),
            }) {
                Ok(t) => t,
                Err(e) => {
                    let why = format!("CONFLICTS with {} and the PRs under it: {e}", self.base);
                    self.leave_out(pr, &why).await?;
                    return Ok(None);
                }
            };
            let message = format!("batch: #{pr}");
            prev = stack_commit(&self.co, &tree, &prev, &message).await?;
            self.stack.insert(
                pr,
                Covered {
                    before: before.clone(),
                    after: tree.clone(),
                    ci: self.s.ci.clone(),
                },
            );
            before = tree;
        }
        Ok(Some((state, prev, before)))
    }

    async fn leave_out(&mut self, pr: u64, why: &str) -> Result<()> {
        (self.say)(format!("#{pr} left out: {why}"));
        let why = crate::cmdline::tail_bytes(why, TEXT_MAX);
        self.step(BatchStep::LeftOut { pr, why }).await
    }

    /// Ok(false) only when a step of the gate failed on the stack: everything else that goes
    /// wrong proves nothing about a PR and stops the batch.
    async fn gate(&mut self, state: &State, prs: &[u64], tip: &str, tree: &str) -> Result<bool> {
        let pr = *prs.last().context("an empty stack")?;
        let mut heads = Vec::new();
        for &n in prs {
            heads.push(format!("{n}:{}", self.sha_of(n)?));
        }
        let heads = heads.join(" ");
        let a = self.s.ask(pr, tip, state);
        let cfg = super::base_config(self.s.gh, self.s.repo, &self.base, self.s.machine).await?;
        self.ends = cfg.merge.ends_older_runs;
        let gate = cfg.merge.gate.context("the [merge] gate is gone")?;
        let said = std::sync::Mutex::new(Vec::<String>::new());
        let say = |l: String| {
            (self.say)(l.clone());
            said.lock().unwrap().push(l);
        };
        let out = loop {
            let out = run_gate(&a, &gate, &self.base, tip, Some(&heads), &say, &|_| {}).await;
            match out {
                Err(e) => match e.downcast::<UpdateFirst>() {
                    Ok(first) => {
                        (self.say)(format!("batch: {first}"));
                        first.wait().await;
                    }
                    Err(e) => break Err(e),
                },
                out => break out,
            }
        };
        match out {
            Ok((out, _)) => {
                // A gate that does not know stacks may have checked something else.
                if !out
                    .lines()
                    .any(|l| l.ends_with(&format!("passed tree {tree}")))
                {
                    bail!(
                        "the gate passed without saying `passed tree {tree}`: it did not check the stack"
                    );
                }
                Ok(true)
            }
            Err(e) if step_failed(&format!("{e:#}")) => {
                let said = said.into_inner().unwrap().join("\n");
                self.report = format!("{said}\n{e:#}");
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    async fn merge(&mut self, pr: u64) -> Result<()> {
        let sha = self.sha_of(pr)?;
        let state = self.hub.state().await?;
        let covered = self.stack.get(&pr).context("merging a PR no stack holds")?;
        let a = self.s.ask(pr, &sha, &state);
        let merged = match run_detaching(&a, None, Some(covered), self.say).await {
            // Nothing was issued. The stacks that held it prove nothing now: the table asks for a
            // check of the others without it.
            Err(e) if refuses_one(&e) => return self.leave_out(pr, &format!("{e:#}")).await,
            out => out?,
        };
        let Some(commit) = merged.commit.clone() else {
            bail!("#{pr}: the merge is only queued: a merge queue allows no batch");
        };
        (self.say)(merged_line(self.s.repo, pr, &merged));
        let after = covered.after.clone();
        self.commits.push(commit.clone());
        let commit = Some(commit);
        self.step(BatchStep::Merged { pr, commit }).await?;
        self.ran.merged.push(pr);
        let seen = merged.seen(self.s.repo, pr);
        if let Some(done) = terminal_done(self.s.repo, pr, merged, None) {
            self.hub.write(None, Known::MergeDone(done)).await?;
        }
        // One try: refused, the PR is merged all the same and the batch goes on.
        if let Some(seen) = seen
            && let Err(e) = self.hub.write(None, Known::PrState(seen)).await
        {
            (self.say)(format!(
                "#{pr}: merged, but its title was not logged: {e:#}"
            ));
        }
        self.end_old_runs(None).await;
        let tip = fetch(&self.co, &self.base, &[]).await?;
        if tree_of(&self.co, &tip).await? != after {
            bail!(
                "{} after #{pr} is not the tree the check ran: a merge that is not the batch's went in",
                self.base
            );
        }
        self.expect = Some(after);
        Ok(())
    }

    /// `last`: the batch is over, however it ended.
    async fn end_old_runs(&mut self, last: Option<std::time::Duration>) {
        let look = super::old_runs::Look {
            gh: self.s.gh,
            repo: self.s.repo,
            base: &self.base,
            commits: &self.commits,
            named: &self.ends,
            keep_mac: self.s.ci.mac_red(),
            last,
            say: self.say,
        };
        self.old_runs.end(&look).await;
    }

    /// A red stack that held more PRs than this one proves nothing about it by itself: the
    /// gate compares with the base and asks things of single PRs, so it runs alone first.
    async fn blame(&mut self, pr: u64) -> Result<()> {
        if self.red.len() > 1 {
            let others: Vec<String> = self
                .red
                .iter()
                .filter(|n| **n != pr)
                .map(|n| format!("#{n}"))
                .collect();
            let Some((state, tip, tree)) = self.build(&[pr]).await? else {
                return Ok(());
            };
            (self.say)(format!("batch: #{pr} alone, before it is blamed"));
            self.alone += 1;
            if self.gate(&state, &[pr], &tip, &tree).await? {
                let why = format!("red only together with {}", others.join(" "));
                return self.leave_out(pr, &why).await;
            }
        }
        let report = crate::cmdline::tail_bytes(&self.report, TEXT_MAX);
        let under = self.ran.merged.clone();
        let sha = self.sha_of(pr)?;
        self.step(BatchStep::Broke {
            pr,
            report: report.clone(),
            body: None,
        })
        .await?;
        self.ran.broke.push(pr);
        let state = self.hub.state().await?;
        let to = state.open_pr(self.s.repo, pr).and_then(|o| {
            o.implementer
                .clone()
                .or_else(|| o.ready.as_ref().map(|r| r.worker.clone()))
        });
        let Some(to) = to else {
            (self.say)(format!(
                "#{pr} breaks the check; no implementer is known to tell"
            ));
            return Ok(());
        };
        let on = if under.is_empty() {
            String::new()
        } else {
            format!(" (on top of {under:?}, merged in the same batch)")
        };
        let text = format!(
            "merge gate refused at {sha} in a batch{on}; fix, send READY. The gate said:\n{report}"
        );
        (self.say)(format!("#{pr} breaks the check: telling {to}"));
        let tell = MsgSent {
            to,
            kind: TellKind::Changes.wire().into(),
            reference: format!("{}#{pr}", self.s.repo),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        };
        self.hub.write(None, Known::MsgSent(tell)).await?;
        Ok(())
    }
}

/// The gate's own lines for a step that ran on the stack and failed.
fn step_failed(refusal: &str) -> bool {
    [
        "failed on the merge result",
        "tripped on the merge result",
        "the fold of the event log changed",
    ]
    .iter()
    .any(|m| refusal.contains(m))
}

/// One commit of the stack, as the squash merge of one PR: its tree on the commit before it.
async fn stack_commit(co: &Path, tree: &str, parent: &str, message: &str) -> Result<String> {
    let mut args = rebuild::AS_FLEET.to_vec();
    args.extend(["commit-tree", tree, "-p", parent, "-m", message]);
    git(co, &args)
        .await
        .map_err(|e| anyhow!("git commit-tree: {e}"))
}

/// The host's part: ends each open batch of a runner of this host that is dead. Its lock file
/// is in the checkout and nobody holds it; a batch that ran elsewhere has none here and stays.
pub(super) fn end_dead(host: &std::sync::Arc<crate::host::Host>, state: &State) {
    let open: Vec<(String, String, String)> = state
        .batches
        .iter()
        .filter(|(_, b)| !b.ended())
        .filter(|(_, b)| agent_place(&b.by).is_some_and(|(h, _)| h == host.cfg.host))
        .map(|(id, b)| (id.clone(), b.repo.clone(), b.project.clone()))
        .collect();
    if open.is_empty() {
        return;
    }
    let Ok(mut checkouts) = host.cfg.checkouts_now() else {
        return;
    };
    for (id, repo, project) in open {
        let Some(co) = checkouts.remove(&repo) else {
            continue;
        };
        let host = host.clone();
        tokio::spawn(async move {
            if !dead(&co).await {
                return;
            }
            let why = "its command ended without finishing it".into();
            let stop = Known::MergeBatch(BatchStep::Stopped { why });
            host.publish(Envelope::new(host.actor(), &project, stop).re(&id))
                .await;
        });
    }
}

/// A batch runs from `co` now, between two of its gates too.
pub(crate) async fn batch_running(co: &Path) -> bool {
    match batch_lock(co).await {
        Ok(lock) => crate::lock::is_held(&lock),
        Err(_) => false,
    }
}

/// A batch ran from `co` and none does now.
async fn dead(co: &Path) -> bool {
    match batch_lock(co).await {
        Ok(lock) => lock.exists() && !crate::lock::is_held(&lock),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{BatchPhase, MemberState};
    use crate::event::{Actor, ActorKind, AgentRole, Level, ReviewVerdict, ReviewerNamed, Verdict};
    use serde_json::Value;

    const ME: &str = "agent:h/s/lead";
    const ROOT: &str = "agent:h/s/root";

    fn apply(state: &mut State, by: &str, re: Option<&str>, body: Known) -> String {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: by.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.re = re.map(Into::into);
        let e = e.into_event();
        state.apply(&e);
        e.id
    }

    /// What the root writes of a PR at a head.
    type Late = fn(u64, String) -> Known;

    /// The third: the PR of which the root writes something right after the first green check.
    #[derive(Default)]
    struct Memory(
        std::sync::Mutex<(State, Vec<Known>)>,
        bool,
        Option<(u64, Late)>,
    );

    impl Hub for Memory {
        async fn state(&self) -> Result<State> {
            Ok(self.0.lock().unwrap().0.clone())
        }
        async fn write(&self, re: Option<&str>, body: Known) -> Result<String> {
            let mut hub = self.0.lock().unwrap();
            hub.1.push(body.clone());
            if self.1 && matches!(body, Known::PrState(_)) {
                bail!("refused");
            }
            let green = matches!(body, Known::MergeBatch(BatchStep::Checked { ok: true, .. }));
            let id = apply(&mut hub.0, ME, re, body);
            let checked = hub.0.batches.values().any(|b| b.round == 1);
            if let Some((pr, late)) = self.2.filter(|_| green && checked) {
                let mut of = hub.0.batches.values().flat_map(|b| &b.members);
                let sha = of.find(|m| m.pr == pr).unwrap().sha.clone();
                apply(&mut hub.0, ROOT, None, late(pr, sha));
            }
            Ok(id)
        }
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let out = std::process::Command::new("git")
            .args(id)
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Runs the shell `script` in `dir`.
    fn sh_in(dir: &Path, script: &str) {
        let ran = std::process::Command::new("sh")
            .args(["-c", script])
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(ran.success(), "{script}");
    }

    /// A bare origin, a checkout on main with a gate that fails on a tree with a file `broken`,
    /// and a `gh` that squash-merges into the origin.
    struct Fleet {
        dir: tempfile::TempDir,
        /// The configured gate: `merge-gate.sh` is the one that replays for a reducer PR.
        gate: &'static str,
        /// The gate is the machine-wide one the repository did not have.
        inherited: bool,
        /// `[merge] ends_older_runs` of the machine.
        ends: &'static [&'static str],
        gh: String,
        work: PathBuf,
        hub: Memory,
    }

    impl Fleet {
        /// PR `n` of `prs` adds the file named beside it.
        fn new(prs: &[(u64, &str)]) -> Self {
            Self::with(prs, false)
        }

        /// `built`: main commits `built`, the list of the PRs' files, which every PR rewrites
        /// and `.agent-fleet/rebuild.sh` builds.
        fn with(prs: &[(u64, &str)], built: bool) -> Self {
            Self::with_build(prs, built.then_some("ls src > built\n"))
        }

        /// `build`: how `built` is built, when the PRs have built files.
        fn with_build(prs: &[(u64, &str)], build: Option<&str>) -> Self {
            let built = build.is_some();
            let build = build.unwrap_or_default();
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path().to_path_buf();
            let work = d.join("work");
            sh(&d, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
            sh(&d, &["clone", "-q", "origin.git", "work"]);
            sh(&work, &["checkout", "-q", "-b", "main"]);
            crate::write_script(
                &work.join("gate.sh"),
                &format!(
                    "#!/bin/sh\necho \"$AGENT_FLEET_MERGE_STACK\" >> {d}/gated\n\
                     pair() {{ [ -f {d}/pair ] && case \"$AGENT_FLEET_MERGE_STACK\" in \"1:\"*\" 2:\"*) ;; *) false ;; esac; }}\n\
                     if git cat-file -e \"$1:src/state/differs\" 2>/dev/null; then\n\
                     echo 'MERGE GATE: the fold of the event log changed in paths not named' >&2; exit 1; fi\n\
                     if pair || git cat-file -e \"$1:broken\" 2>/dev/null; then\n\
                     echo 'MERGE GATE: cargo test failed on the merge result' >&2; exit 1; fi\n\
                     echo \"merge gate: passed tree $(git rev-parse \"$1^{{tree}}\")\"\n",
                    d = d.display()
                ),
            );
            if built {
                std::fs::create_dir_all(work.join("src")).unwrap();
                std::fs::create_dir_all(work.join(".agent-fleet")).unwrap();
                std::fs::write(work.join("src/z"), "z\n").unwrap();
                sh_in(&work, build);
                let script =
                    format!("if [ \"${{1:-}}\" = --list ]; then echo built; exit 0; fi\n{build}");
                std::fs::write(work.join(".agent-fleet/rebuild.sh"), script).unwrap();
            }
            sh(&work, &["add", "-A"]);
            sh(&work, &["commit", "-qm", "gate"]);
            sh(&work, &["push", "-q", "origin", "main"]);
            let hub = Memory::default();
            {
                let mut h = hub.0.lock().unwrap();
                let role = |agent: &str, level| {
                    Known::AgentRole(AgentRole {
                        agent: agent.into(),
                        level: Some(level),
                        lead: None,
                        domain: None,
                    })
                };
                apply(&mut h.0, ROOT, None, role(ROOT, Level::RootCoordinator));
                apply(&mut h.0, ME, None, role(ME, Level::DomainLead));
            }
            for &(n, file) in prs {
                sh(&work, &["checkout", "-q", "-b", &format!("pr{n}"), "main"]);
                std::fs::create_dir_all(work.join(file).parent().unwrap()).unwrap();
                if built {
                    std::fs::write(work.join("src").join(file), format!("{n}\n")).unwrap();
                    sh_in(&work, build);
                } else {
                    std::fs::write(work.join(file), format!("{n}\n")).unwrap();
                }
                sh(&work, &["add", "-A"]);
                sh(&work, &["commit", "-qm", file]);
                let head = sh(&work, &["rev-parse", "HEAD"]);
                sh(
                    &work,
                    &["push", "-q", "origin", &format!("HEAD:refs/pull/{n}/head")],
                );
                std::fs::write(d.join(format!("head{n}")), &head).unwrap();
                let changed = sh(&work, &["diff", "--name-only", "main", "HEAD"]);
                std::fs::write(d.join(format!("files{n}")), changed).unwrap();
                sh(
                    &work,
                    &["push", "-q", "origin", &format!("HEAD:refs/heads/pr{n}")],
                );
                sh(&work, &["checkout", "-q", "main"]);
                let mut h = hub.0.lock().unwrap();
                let named = ReviewerNamed {
                    repo: "o/r".into(),
                    pr: n,
                    reviewer: ME.into(),
                };
                apply(&mut h.0, ROOT, None, Known::ReviewerNamed(named));
                let ready = ReviewVerdict {
                    repo: "o/r".into(),
                    pr: n,
                    sha: head,
                    verdict: Verdict::Ready,
                    at_head: None,
                };
                apply(&mut h.0, ME, None, Known::ReviewVerdict(ready));
            }
            let gh = d.join("gh");
            let script = r#"#!/bin/sh
d=@D@
echo "$*" >> $d/calls
g="git -C $d/origin.git -c user.name=t -c user.email=t@example.com"
case "$*" in
  "pr view "*" --json headRefName,isCrossRepository")
    echo "{\"headRefName\":\"pr$3\",\"isCrossRepository\":false}" ;;
  "pr view "*" --json state,headRefOid,"*)
    # A push to the PR's branch moves its head.
    h=$($g rev-parse -q --verify refs/heads/pr$3) && { echo $h > $d/head$3; $g update-ref refs/pull/$3/head $h; }
    st=OPEN; mc=null; [ -f $d/merged$3 ] && { st=MERGED; mc="{\"oid\":\"$(cat $d/merged$3)\"}"; }
    echo "{\"state\":\"$st\",\"headRefOid\":\"$(cat $d/head$3)\",\"baseRefName\":\"main\",\"mergeable\":\"MERGEABLE\",\"mergeCommit\":$mc,\"title\":\"PR $3\"}" ;;
  "pr view "*" --json isDraft") echo '{"isDraft":false}' ;;
  "api -X POST repos/o/r/issues/"*)
    n=${4#repos/o/r/issues/}
    for arg; do case $arg in body=*) echo "\"${arg#body=}\"" >> $d/comments${n%/comments} ;; esac; done ;;
  "api --paginate repos/o/r/issues/"*) n=${3#repos/o/r/issues/}; cat $d/comments${n%/comments} 2>/dev/null; true ;;
  "pr view "*" --json body") echo "{\"body\":\"$(cat $d/body$3 2>/dev/null)\"}" ;;
  "pr checks "*) cat $d/checks 2>/dev/null || echo '[{"name":"build","bucket":"pass"}]' ;;
  "api -H Accept: application/vnd.github.raw+json repos/o/r/contents/.agent-fleet/fleet.toml"*)
    echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
  "api --paginate repos/o/r/pulls/"*previous_filename*) n=${3#repos/o/r/pulls/}; cat $d/files${n%/files} 2>/dev/null; true ;;
  "api --paginate repos/o/r/pulls/"*) cat $d/files 2>/dev/null; true ;;
  "api -H Accept: application/vnd.github.raw+json repos/o/r/contents/.agent-fleet/rebuild.sh"*)
    $g show main:.agent-fleet/rebuild.sh 2>/dev/null || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; } ;;
  "api repos/o/r/branches/main") cat $d/branch 2>/dev/null || echo '{"protection":{"required_status_checks":{"enforcement_level":"everyone","contexts":["build"]}}}' ;;
  "api repos/o/r/rules/branches/main") echo '[]' ;;
  "run list -R o/r --limit 50 --event push "*) cat $d/push 2>/dev/null || echo '[]' ;;
  "api repos/o/r/actions/runs/9/jobs"*) echo '{"total_count":1,"jobs":[{"name":"build","conclusion":"failure"}]}' ;;
  "run list -R o/r --limit 50 --event pull_request "*) echo '[{"workflowName":"ci"}]' ;;
  "pr merge "*)
    tree=$($g merge-tree --write-tree main $(cat $d/head$3)) || exit 1
    c=$($g commit-tree $tree -p main -m "squash $3") || exit 1
    $g update-ref refs/heads/main $c; echo $c > $d/merged$3
    # A run of main turns red right after the merge named in `reds_after`.
    if [ "$(cat $d/reds_after 2>/dev/null)" = "$3" ]; then
      echo "[{\"workflowName\":\"ci\",\"conclusion\":\"failure\",\"status\":\"completed\",\"attempt\":1,\"headSha\":\"$c\",\"databaseId\":9,\"startedAt\":\"t\"}]" > $d/push
    fi
    # Somebody else's push lands right after the merge named in `elsewhere`.
    if [ "$(cat $d/elsewhere 2>/dev/null)" = "$3" ]; then
      blob=$(echo x | $g hash-object -w --stdin)
      tree=$( { $g ls-tree main; printf '100644 blob %s\tother\n' $blob; } | $g mktree )
      $g update-ref refs/heads/main $($g commit-tree $tree -p main -m other)
    fi ;;
  "api repos/o/r/actions/runs?branch=main&per_page=100")
    # Another's merge, and a run of no push.
    l="{\"id\":90,\"head_sha\":\"other\",\"event\":\"push\",\"workflow_id\":1,\"name\":\"Rust\",\"status\":\"queued\"}"
    for n in 1 2 3 4; do
      [ -f $d/merged$n ] || continue
      [ "$(cat $d/unlisted 2>/dev/null)" = "$n" ] && continue
      # `late`: every run is listed from the fourth look at it on.
      [ -f $d/late ] && { echo >> $d/looks$n; [ $(wc -l < $d/looks$n) -le 3 ] && continue; }
      st=in_progress; [ "$(cat $d/over 2>/dev/null)" = "$n" ] && st=completed
      c="\"head_sha\":\"$(cat $d/merged$n)\""
      l="$l,{\"id\":${n}0,$c,\"event\":\"push\",\"workflow_id\":1,\"name\":\"Rust\",\"status\":\"$st\"}"
      l="$l,{\"id\":${n}5,$c,\"event\":\"workflow_dispatch\",\"workflow_id\":1,\"name\":\"Rust\",\"status\":\"queued\"}"
      # A workflow with a `paths` filter, which only this commit started.
      { [ -f $d/two ] || [ "$(cat $d/filtered 2>/dev/null)" = "$n" ]; } &&
        l="$l,{\"id\":${n}1,$c,\"event\":\"push\",\"workflow_id\":2,\"name\":\"Phone app\",\"status\":\"queued\"}"
    done
    echo "{\"workflow_runs\":[$l]}" ;;
  "api repos/o/r/actions/runs/"??/jobs*)
    c=success; case "$2" in */"$(cat $d/job_failed 2>/dev/null)"/jobs*) c=failure ;; esac
    echo "{\"total_count\":1,\"jobs\":[{\"name\":\"test\",\"conclusion\":\"$c\"}]}" ;;
  "api -X POST repos/o/r/actions/runs/"*/cancel)
    [ -f $d/refused ] && { echo "gh: Forbidden (HTTP 403)" >&2; exit 1; }
    r=${4%/cancel}; echo ${r##*/} >> $d/cancelled ;;
  *) echo "fake gh: unexpected $*" >&2; exit 3 ;;
esac
"#;
            crate::write_script(&gh, &script.replace("@D@", &d.display().to_string()));
            Self {
                gh: gh.display().to_string(),
                gate: "gate.sh",
                inherited: false,
                ends: &["Rust"],
                dir,
                work,
                hub,
            }
        }

        async fn run(&self) -> (Result<Ran>, Vec<String>) {
            let machine = Config {
                gate: Some(self.gate.into()),
                gate_inherited: self.inherited,
                ends_older_runs: self.ends.iter().map(|n| n.to_string()).collect(),
                ..Config::default()
            };
            let work = self.work.clone();
            let co = move || Ok(work.clone());
            let now = self.hub.0.lock().unwrap().0.clone();
            let hub_now = move || {
                let now = now.clone();
                Box::pin(async move { Some(now) })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Option<State>> + Send>>
            };
            let setup = Setup {
                gh: &self.gh,
                repo: "o/r",
                caller: ME,
                project: "p",
                machine: &machine,
                ci: Default::default(),
                checkout: &co,
                hub_now: &hub_now,
                tick: std::time::Duration::ZERO,
                place: crate::merge::Place::now(),
            };
            let said = std::sync::Mutex::new(Vec::new());
            let say = |l| said.lock().unwrap().push(l);
            let state = self.hub.state().await.unwrap();
            let Gathered {
                members,
                next,
                after,
            } = gather(&setup, &state, &[], 4, &say).await.unwrap();
            // As the command does.
            if after.is_none() {
                let state = self.hub.state().await.unwrap();
                rebuild_next(&setup, &state, &next, &say).await;
            }
            let ran = match members.is_empty() && !next.is_empty() {
                true => Ok(Ran::default()),
                false => run(&setup, &self.hub, &members, &say).await,
            };
            if let (Ok(ran), Some(first)) = (&ran, after)
                && ran.merged.contains(&first)
            {
                let state = self.hub.state().await.unwrap();
                rebuild_next(&setup, &state, &next, &say).await;
            }
            (ran, said.into_inner().unwrap())
        }

        fn main_files(&self) -> String {
            let origin = self.dir.path().join("origin.git");
            sh(&origin, &["ls-tree", "--name-only", "main"])
        }

        fn phase(&self) -> BatchPhase {
            let h = self.hub.0.lock().unwrap();
            h.0.batches.values().next().unwrap().phase.clone()
        }
    }

    #[tokio::test]
    async fn a_green_batch_merges_every_pr_after_one_check() {
        let f = Fleet::new(&[(1, "a"), (2, "b"), (3, "c")]);
        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!((ran.checks, ran.merged), (1, vec![1, 2, 3]), "{said:?}");
        assert_eq!(f.main_files(), "a\nb\nc\ngate.sh");
        assert_eq!(f.phase(), BatchPhase::Done);
        let written = &f.hub.0.lock().unwrap().1;
        let done = written.iter().filter(|k| matches!(k, Known::MergeDone(_)));
        assert_eq!(done.count(), 3);
        // Main's CI: once to gather, then only right before each merge.
        let calls = std::fs::read_to_string(f.dir.path().join("calls")).unwrap();
        assert_eq!(calls.matches("--event push ").count(), 4, "{calls}");
    }

    fn changes(pr: u64, sha: String) -> Known {
        Known::ReviewVerdict(ReviewVerdict {
            repo: "o/r".into(),
            pr,
            sha,
            verdict: Verdict::Changes,
            at_head: None,
        })
    }

    fn told(to: &str, kind: &str, pr: u64, text: String) -> Known {
        Known::MsgSent(MsgSent {
            to: to.into(),
            kind: kind.into(),
            reference: format!("o/r#{pr}"),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        })
    }

    /// The reviewer `RV` is up, and every PR has a READY of its worker.
    fn asked(f: &Fleet) {
        let mut h = f.hub.0.lock().unwrap();
        for n in 1..=3 {
            let sha = std::fs::read_to_string(f.dir.path().join(format!("head{n}"))).unwrap();
            let ready = told(ME, "READY", n, format!("green at {}", sha.trim()));
            apply(&mut h.0, &format!("agent:h/s/dv-{n}"), None, ready);
        }
        let up = crate::event::AgentUp {
            agent: RV.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: crate::event::AgentState::Working,
            pane: Some("p".into()),
        };
        let mut e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(up),
        );
        e.re = None;
        h.0.apply(&e.into_event());
    }

    const RV: &str = "agent:h/s/rv";

    /// #2830: a member refused right before its merge is left out, and the others go on. The
    /// stacks that held it prove nothing any more: what was above it merges under a check
    /// without it.
    #[tokio::test]
    async fn a_member_refused_right_before_its_merge_is_left_out_and_the_others_merge() {
        let hold: Late = |pr, _| told(ME, "HOLD", pr, format!("not #{pr} yet"));
        let named: Late = |pr, _| {
            Known::ReviewerNamed(ReviewerNamed {
                repo: "o/r".into(),
                pr,
                reviewer: RV.into(),
            })
        };
        for (refused, late, why, merges) in [
            (1, changes as Late, "CHANGES at", [2, 3]),
            (2, changes, "CHANGES at", [1, 3]),
            (3, changes, "CHANGES at", [1, 2]),
            (2, hold, "unread HOLD", [1, 3]),
            (2, named, "waits for the review of agent:h/s/rv", [1, 3]),
        ] {
            let mut f = Fleet::new(&[(1, "a"), (2, "b"), (3, "c")]);
            asked(&f);
            f.hub.2 = Some((refused, late));
            let (ran, said) = f.run().await;
            let ran = ran.unwrap_or_else(|e| panic!("#{refused}: {e:#}: {said:?}"));
            let ended = (ran.merged, ran.broke);
            assert_eq!(ended, (merges.to_vec(), vec![]), "{said:?}");
            assert_eq!(f.phase(), BatchPhase::Done);
            let left = format!("#{refused} left out: ");
            assert!(
                said.iter().any(|l| l.starts_with(&left) && l.contains(why)),
                "{said:?}"
            );
            // Nothing stood above the last one: what is proven under it stays proven.
            let gated = std::fs::read_to_string(f.dir.path().join("gated")).unwrap();
            let stacks: Vec<Vec<&str>> = gated
                .lines()
                .map(|l| l.split(' ').map(|m| m.split_once(':').unwrap().0).collect())
                .collect();
            let again = match refused {
                1 => vec![vec!["1", "2", "3"], vec!["2", "3"]],
                2 => vec![vec!["1", "2", "3"], vec!["3"]],
                _ => vec![vec!["1", "2", "3"]],
            };
            assert_eq!(stacks, again, "{said:?}");
            assert_eq!(ran.checks as usize, again.len());
        }
    }

    /// One that names another pull request too is about more than its own.
    #[tokio::test]
    async fn a_stop_of_several_members_stops_the_batch() {
        let mut f = Fleet::new(&[(1, "a"), (2, "b"), (3, "c")]);
        f.hub.2 = Some((2, |pr, _| told(ME, "STOP", pr, "neither #2 nor #3".into())));
        let (ran, said) = f.run().await;
        let e = format!("{:#}", ran.expect_err("the batch stops"));
        assert!(
            e.contains("unread STOP") && e.contains("merged [1]"),
            "{e}: {said:?}"
        );
        assert!(!f.dir.path().join("merged3").exists());
    }

    /// #2725: the title of a PR no tick saw is one try. A hub that refuses it costs one line and
    /// no merge.
    #[tokio::test]
    async fn a_batch_goes_on_when_the_hub_refuses_a_title() {
        for refuses in [false, true] {
            let mut f = Fleet::new(&[(1, "a"), (2, "b")]);
            f.hub.1 = refuses;
            let (ran, said) = f.run().await;
            let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
            assert_eq!(ran.merged, [1, 2], "{said:?}");
            assert_eq!(f.phase(), BatchPhase::Done);
            let written = &f.hub.0.lock().unwrap().1;
            let titles = written.iter().filter(|k| matches!(k, Known::PrState(_)));
            assert_eq!(titles.count(), 2, "one try each");
            let lines = said.iter().filter(|l| l.contains("title was not logged"));
            assert_eq!(lines.count(), if refuses { 2 } else { 0 }, "{said:?}");
        }
    }

    /// #2823: in a batch too, an inherited gate proves nothing where no check is required.
    #[tokio::test]
    async fn a_batch_under_an_inherited_gate_wants_a_required_check() {
        for (inherited, required, merges) in [
            (true, true, true),
            (true, false, false),
            (false, false, true),
            (false, true, true),
        ] {
            let mut f = Fleet::new(&[(1, "a")]);
            f.inherited = inherited;
            if !required {
                std::fs::write(f.dir.path().join("checks"), "[]").unwrap();
                let none = r#"{"protection":{"required_status_checks":{"contexts":[]}}}"#;
                std::fs::write(f.dir.path().join("branch"), none).unwrap();
            }
            let (ran, said) = f.run().await;
            let merged = ran.map(|r| r.merged).unwrap_or_default();
            let case = format!("inherited={inherited} required={required}: {said:?}");
            assert_eq!(!merged.is_empty(), merges, "{case}");
            let told = said.iter().any(|l| l.contains("only the machine-wide one"));
            assert_eq!(told, !merges, "{case}");
        }
    }

    /// Two PRs that change the reducer, under a gate that replays, its script beside `gate.sh`.
    fn reducers(a: &str, b: &str) -> Fleet {
        let mut f = Fleet::new(&[(1, a), (2, b)]);
        std::fs::copy(f.work.join("gate.sh"), f.work.join("merge-gate.sh")).unwrap();
        sh(&f.work, &["add", "-A"]);
        sh(&f.work, &["commit", "-qm", "merge-gate"]);
        sh(&f.work, &["push", "-q", "origin", "main"]);
        f.gate = "merge-gate.sh";
        f
    }

    #[tokio::test]
    async fn two_reducer_prs_are_checked_by_one_gate_and_both_merged() {
        let f = reducers("src/state/a.rs", "src/state/b.rs");
        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!((ran.checks, ran.merged), (1, vec![1, 2]), "{said:?}");
        let which = "changes the reducer: #1, #2; a replay difference is one of theirs";
        assert!(said.iter().any(|l| l == which), "{said:?}");
    }

    #[tokio::test]
    async fn a_difference_nobody_named_is_found_in_either_order() {
        for (a, b, broke, merged) in [
            ("src/state/differs", "src/state/b.rs", 1, 2),
            ("src/state/a.rs", "src/state/differs", 2, 1),
        ] {
            let f = reducers(a, b);
            let (ran, said) = f.run().await;
            let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
            assert_eq!(
                (ran.merged, ran.broke),
                (vec![merged], vec![broke]),
                "{said:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_reducer_pr_that_expects_a_difference_is_the_only_one_of_its_batch() {
        for expects in [1, 2] {
            let f = reducers("src/state/a.rs", "src/state/b.rs");
            let body = "replay: expected /agents";
            std::fs::write(f.dir.path().join(format!("body{expects}")), body).unwrap();
            let (ran, said) = f.run().await;
            let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
            assert_eq!(ran.merged, vec![1], "{said:?}");
            let why = format!(
                "#2 left out: changes the reducer, and so does #1: #{expects} names differences \
                 with `replay: expected`, so it is the only such PR of its batch"
            );
            assert!(said.contains(&why), "{said:?}");
        }
    }

    /// Main changed the built files after both heads: none is merged, or rebuilt and waited for
    /// (#2006). The first is rebuilt and pushed, conflicting as it is, and a later run takes it.
    #[tokio::test]
    async fn a_pr_behind_the_built_files_is_rebuilt_and_left_for_a_later_batch() {
        let f = Fleet::with(&[(1, "a"), (2, "b")], true);
        std::fs::write(f.work.join("src/c"), "c\n").unwrap();
        std::fs::write(f.work.join("built"), "c\nz\n").unwrap();
        sh(&f.work, &["add", "-A"]);
        sh(&f.work, &["commit", "-qm", "c"]);
        sh(&f.work, &["push", "-q", "origin", "main"]);
        let origin = f.dir.path().join("origin.git");
        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert!(ran.merged.is_empty(), "{said:?}");
        assert_eq!(sh(&origin, &["show", "pr1:built"]), "a\nc\nz", "{said:?}");
        assert_eq!(sh(&origin, &["show", "pr2:built"]), "b\nz");

        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!(ran.merged, vec![1], "{said:?}");
        // #2 is rebuilt once #1's built files are in.
        assert_eq!(sh(&origin, &["show", "pr2:built"]), "a\nb\nc\nz");
    }

    #[tokio::test]
    async fn a_pr_that_cannot_be_rebuilt_is_told_once_and_the_next_one_is_rebuilt() {
        let f = Fleet::with(&[(1, "a"), (2, "b")], true);
        // Main has its own `src/a`: #1 conflicts in a source.
        std::fs::write(f.work.join("src/a"), "main's\n").unwrap();
        std::fs::write(f.work.join("built"), "a\nz\n").unwrap();
        sh(&f.work, &["add", "-A"]);
        sh(&f.work, &["commit", "-qm", "a"]);
        sh(&f.work, &["push", "-q", "origin", "main"]);
        let origin = f.dir.path().join("origin.git");
        let (ran, said) = f.run().await;
        ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!(sh(&origin, &["show", "pr2:built"]), "a\nb\nz", "{said:?}");

        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!(ran.merged, vec![2], "{said:?}");
        let told = std::fs::read_to_string(f.dir.path().join("comments1")).unwrap();
        assert_eq!(told.matches("could not rebuild").count(), 1, "{told}");
        assert!(told.contains("conflicts in src/a"), "{told}");
    }

    /// While an updated PR's checks run, no other with built files is taken or rebuilt, but a
    /// fix of main.
    #[test]
    fn an_updated_pr_whose_checks_run_holds_the_others_with_built_files() {
        let c = |pr: u64, file: &str, updated, waits: bool| Candidate {
            place: usize::MAX,
            pr,
            sha: String::new(),
            base: "main".into(),
            ready: DateTime::UNIX_EPOCH + chrono::Duration::hours(pr as i64),
            fixes_main: false,
            held: false,
            alone: false,
            at: 0,
            files: vec![file.into()],
            reducer: Reducer::Untouched,
            updated,
            waits: waits.then(|| "checks still run: build".into()),
            listed: Vec::new(),
        };
        let built = ["page".to_string()];
        let stale = BTreeSet::from([3]);
        let prs = |v: &[Candidate]| v.iter().map(|c| c.pr).collect::<Vec<_>>();
        let quiet = |_| {};
        let all = vec![
            c(1, "page", false, false),
            c(2, "page", true, true),
            c(3, "page", false, false),
            c(4, "x", false, false),
        ];
        let (ready, rebuild) = one_page(all.clone(), &built, &stale, &quiet);
        assert_eq!(prs(&ready), [4]);
        assert!(rebuild.is_empty());

        let mut fixed = all.clone();
        fixed[2].fixes_main = true;
        let (ready, rebuild) = one_page(fixed, &built, &stale, &quiet);
        assert_eq!(prs(&ready), [4]);
        assert_eq!(prs(&rebuild), [3]);

        // One whose checks run at the head its READY named holds nobody back.
        let mut own = all;
        own[1].updated = false;
        let (ready, rebuild) = one_page(own, &built, &stale, &quiet);
        assert_eq!(prs(&ready), [1, 4]);
        assert_eq!(prs(&rebuild), [3]);
    }

    /// A built file both PRs change the same way: git merges it clean, and it matches neither
    /// source (#2006).
    const COUNT: &str = "ls src | wc -l | tr -d ' ' > built\n";

    #[tokio::test]
    async fn the_next_pr_with_built_files_is_rebuilt_and_merges_in_the_run_after() {
        let f = Fleet::with_build(&[(1, "a"), (2, "b")], Some(COUNT));
        let origin = f.dir.path().join("origin.git");
        let approved = sh(&origin, &["rev-parse", "pr2"]);
        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!(ran.merged, vec![1], "{said:?}");
        // Rebuilt and pushed, not merged: three sources, though git's own merge says two.
        assert_eq!(sh(&origin, &["show", "pr2:built"]), "3", "{said:?}");
        assert_eq!(sh(&origin, &["rev-parse", "pr2^1"]), approved);
        let calls = std::fs::read_to_string(f.dir.path().join("calls")).unwrap();
        assert!(calls.contains("repos/o/r/issues/2/comments"), "{calls}");

        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!(ran.merged, vec![2], "{said:?}");
        assert_eq!(sh(&origin, &["show", "main:built"]), "3");
    }

    #[tokio::test]
    async fn a_built_file_edited_by_hand_in_a_merge_does_not_keep_the_ready() {
        let f = Fleet::with_build(&[(1, "a")], Some(COUNT));
        let origin = f.dir.path().join("origin.git");
        std::fs::write(f.work.join("src/c"), "c\n").unwrap();
        sh_in(&f.work, COUNT);
        sh(&f.work, &["add", "-A"]);
        sh(&f.work, &["commit", "-qm", "c"]);
        sh(&f.work, &["push", "-q", "origin", "main"]);
        sh(&f.work, &["checkout", "-q", "pr1"]);
        sh(&f.work, &["merge", "-q", "--no-commit", "main"]);
        std::fs::write(f.work.join("built"), "9\n").unwrap();
        sh(&f.work, &["add", "-A"]);
        sh(&f.work, &["commit", "-qm", "by hand"]);
        sh(&f.work, &["push", "-q", "origin", "HEAD:pr1"]);
        let (ran, said) = f.run().await;
        assert!(
            said.iter().any(|l| l.contains("does not carry")),
            "{said:?}"
        );
        assert!(ran.is_err(), "nothing left to take");
        assert_eq!(sh(&origin, &["show", "main:built"]), "2");
    }

    #[tokio::test]
    async fn a_red_batch_blames_the_broken_pr_and_merges_the_rest() {
        let f = Fleet::new(&[(1, "a"), (2, "broken"), (3, "c")]);
        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!((ran.merged, ran.broke), (vec![1, 3], vec![2]), "{said:?}");
        assert_eq!(f.main_files(), "a\nc\ngate.sh");
        // [1,2,3] twice, [1] once, merge it; 2 is red twice already; then [3].
        assert_eq!(ran.checks, 6, "{said:?}");
        let h = f.hub.0.lock().unwrap();
        let b = h.0.batches.values().next().unwrap();
        let MemberState::Broke { report, .. } = &b.members[1].state else {
            panic!("{b:?}");
        };
        assert!(report.contains("cargo test failed"), "{report}");
    }

    /// A batch that ended with #1 broken at its head; `body` as its `broke` step had it.
    fn broke_before(f: &Fleet, body: Option<&str>) {
        let sha = std::fs::read_to_string(f.dir.path().join("head1")).unwrap();
        let mut h = f.hub.0.lock().unwrap();
        let mut step = |re: Option<&str>, step| apply(&mut h.0, ME, re, Known::MergeBatch(step));
        let members = vec![BatchMember { pr: 1, sha }];
        let repo = "o/r".into();
        let id = step(None, BatchStep::Started { repo, members });
        let re = Some(id.as_str());
        for round in [1, 2] {
            let (prs, tree) = (vec![1], "t".into());
            step(re, BatchStep::Checking { round, prs, tree });
            step(re, BatchStep::Checked { round, ok: false });
        }
        let (report, body) = ("red".into(), body.map(crate::batch::body_hash));
        step(
            re,
            BatchStep::Broke {
                pr: 1,
                report,
                body,
            },
        );
        step(re, BatchStep::Done {});
    }

    /// #3225: a break for the body alone is lifted by another body, and by nothing else. A
    /// break of the code, or of an unknown cause, names no body and holds.
    #[tokio::test]
    async fn a_break_for_the_body_alone_is_lifted_when_the_body_changed() {
        const OLD: &str = "no line";
        const MENDED: &str = "onboarding: none, no setting changes";
        for (breaks, body, taken) in [
            (&[Some(OLD)][..], MENDED, true),
            (&[Some(OLD)], OLD, false),
            (&[None], MENDED, false),
            // Broken by its body, and later by its code at the same head.
            (&[Some(OLD), None], MENDED, false),
            // Back to a body that was refused before.
            (&[Some(OLD), Some(MENDED)], OLD, false),
        ] {
            let f = Fleet::new(&[(1, "a")]);
            for &b in breaks {
                broke_before(&f, b);
            }
            std::fs::write(f.dir.path().join("body1"), body).unwrap();
            let (ran, said) = f.run().await;
            // With nothing to take there is no batch to run, which is an error of its own.
            let merged = ran.map(|r| r.merged).unwrap_or_default();
            let want = if taken { vec![1] } else { vec![] };
            assert_eq!(merged, want, "{breaks:?} {body:?}: {said:?}");
            let held = |l: &String| l.starts_with("#1 left out: it broke a batch at this head");
            assert_eq!(
                said.iter().any(held),
                !taken,
                "{breaks:?} {body:?}: {said:?}"
            );
        }
    }

    /// The gate judges more than the tree: #1 and #2 are red together, each is green alone.
    #[tokio::test]
    async fn a_pr_red_only_in_company_is_left_out_and_not_blamed() {
        let f = Fleet::new(&[(1, "a"), (2, "b")]);
        std::fs::write(f.dir.path().join("pair"), "").unwrap();
        let (ran, said) = f.run().await;
        let ran = ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!((ran.merged, ran.broke), (vec![1], vec![]), "{said:?}");
        // [1,2] twice, [1] once, then #2 alone.
        assert_eq!(ran.checks, 4, "{said:?}");
        let h = f.hub.0.lock().unwrap();
        let b = h.0.batches.values().next().unwrap();
        let why = "red only together with #1".to_string();
        assert_eq!(b.members[1].state, MemberState::LeftOut { why });
        assert!(!h.1.iter().any(|k| matches!(k, Known::MsgSent(_))));
    }

    #[tokio::test]
    async fn a_hub_that_restarts_is_waited_for_and_only_so_long() {
        // A port nothing is given, so nothing listens on it: the error a restarting hub gives.
        let url = "http://127.0.0.1:1/".to_string();
        let tries = std::sync::atomic::AtomicU32::new(0);
        let read = |up_at: u32| {
            let (url, tries) = (url.clone(), &tries);
            async move {
                if tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < up_at {
                    reqwest::Client::new().get(url).send().await?;
                }
                Ok(())
            }
        };
        let (second, quiet) = (std::time::Duration::from_secs(1), |_| {});
        let pause = std::time::Duration::from_millis(1);
        when_up(second * 30, pause, &quiet, || read(3))
            .await
            .unwrap();
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 4);
        let gone = when_up(second / 50, pause, &quiet, || read(u32::MAX)).await;
        assert!(gone.is_err());
    }

    #[tokio::test]
    async fn a_hub_that_stops_in_the_middle_of_an_answer_is_waited_for() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 4\r\n\r\n";
            // Closed without a word, cut off in the body, then whole.
            for answer in [None, Some("ab"), Some("abcd")] {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0; 4096]);
                if let Some(body) = answer {
                    let _ = stream.write_all(format!("{head}{body}").as_bytes());
                }
            }
        });
        let http = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .build()
            .unwrap();
        let (bound, pause) = (
            std::time::Duration::from_secs(30),
            std::time::Duration::from_millis(1),
        );
        let quiet = |_| {};
        let body = when_up(bound, pause, &quiet, || async {
            Ok(http.get(&url).send().await?.bytes().await?)
        });
        assert_eq!(&body.await.unwrap()[..], b"abcd");

        // A body that does not parse is an answer: it is not asked for again.
        let tries = std::sync::atomic::AtomicU32::new(0);
        let bad = when_up(bound, pause, &quiet, || async {
            tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(serde_json::from_str::<Value>("{")?)
        });
        assert!(bad.await.is_err());
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A lot of `n`, with `file` saying `what` to the fake: the runs it cancelled, and its lines.
    async fn old_runs(n: u64, file: &str, what: &str) -> (Vec<String>, String) {
        let (cancelled, said, _) = old_runs_of(&["Rust", "Phone app"], n, file, what).await;
        (cancelled, said)
    }

    /// [`old_runs`] under `ends_older_runs = ends`, with the calls `gh` got.
    async fn old_runs_of(
        ends: &'static [&'static str],
        n: u64,
        file: &str,
        what: &str,
    ) -> (Vec<String>, String, String) {
        let prs: Vec<(u64, &str)> = [(1, "a"), (2, "b"), (3, "c"), (4, "d")]
            .into_iter()
            .take(n as usize)
            .collect();
        let mut f = Fleet::new(&prs);
        f.ends = ends;
        std::fs::write(f.dir.path().join(file), what).unwrap();
        let (_, said) = f.run().await;
        let calls = std::fs::read_to_string(f.dir.path().join("calls")).unwrap();
        let cancelled = std::fs::read_to_string(f.dir.path().join("cancelled"));
        let cancelled = cancelled.unwrap_or_default();
        let cancelled = cancelled.lines().map(Into::into).collect();
        (cancelled, said.join("\n"), calls)
    }

    #[tokio::test]
    async fn only_the_named_workflows_runs_are_ended_and_none_named_asks_nothing() {
        let (cancelled, _, calls) = old_runs_of(&[], 3, "two", "").await;
        assert_eq!(cancelled, [""; 0]);
        assert!(!calls.contains("actions/runs?branch"), "{calls}");
        assert_eq!(old_runs_of(&["Rust"], 3, "two", "").await.0, ["10", "20"]);
        assert_eq!(old_runs(3, "two", "").await.0, ["10", "11", "20", "21"]);
    }

    /// The fake lists another's run and a dispatched one of each commit too: they stay.
    #[tokio::test]
    async fn a_lot_keeps_the_runs_of_its_newest_merge_alone() {
        assert_eq!(old_runs(4, "none", "").await.0, ["10", "20", "30"]);
        assert_eq!(old_runs(2, "none", "").await.0, ["10"]);
        // A workflow no newer commit started stays: nothing else checks that change.
        assert_eq!(old_runs(3, "filtered", "2").await.0, ["10", "20"]);
        // One that has ended is not asked for.
        assert_eq!(old_runs(3, "over", "1").await.0, ["20"]);
        let (cancelled, _, calls) = old_runs_of(&["Rust"], 1, "none", "").await;
        assert_eq!(cancelled, [""; 0]);
        assert!(!calls.contains("actions/runs?branch"), "{calls}");
    }

    #[tokio::test]
    async fn a_run_listed_late_is_ended_when_the_lot_is_over() {
        let (cancelled, said) = old_runs(3, "late", "").await;
        assert_eq!(cancelled, ["10", "20"], "{said}");
        assert!(!said.contains("is listed"), "{said}");
    }

    #[tokio::test]
    async fn the_last_look_ends_nothing_without_the_newest_merges_run() {
        let mut f = Fleet::new(&[(1, "a"), (2, "b"), (3, "c")]);
        f.ends = &["Rust"];
        // The two older are listed only when the lot is over, the newest never.
        std::fs::write(f.dir.path().join("late"), "").unwrap();
        std::fs::write(f.dir.path().join("unlisted"), "3").unwrap();
        let (ran, said) = f.run().await;
        assert_eq!(ran.unwrap().merged, [1, 2, 3]);
        assert!(!f.dir.path().join("cancelled").exists(), "{said:?}");
        let said = said.join("\n");
        assert!(said.contains("is listed"), "{said}");
        assert!(said.contains("still going go on"), "{said}");
    }

    #[tokio::test]
    async fn a_batch_that_stops_half_way_keeps_the_newest_merges_run() {
        // Another's push after the third merge stops the batch.
        for file in ["none", "late"] {
            let mut f = Fleet::new(&[(1, "a"), (2, "b"), (3, "c"), (4, "d")]);
            f.ends = &["Rust"];
            std::fs::write(f.dir.path().join("elsewhere"), "3").unwrap();
            std::fs::write(f.dir.path().join(file), "").unwrap();
            let (ran, said) = f.run().await;
            assert!(ran.is_err(), "{said:?}");
            let cancelled = std::fs::read_to_string(f.dir.path().join("cancelled")).unwrap();
            assert_eq!(cancelled, "10\n20\n", "{file}: {said:?}");
        }
    }

    #[tokio::test]
    async fn a_run_with_a_failed_job_and_a_refusal_are_only_said() {
        for (file, what, ended, line) in [
            // The first of the lot.
            ("job_failed", "10", &["20"][..], "goes on: a job failed"),
            ("refused", "", &[], "HTTP 403"),
        ] {
            let (cancelled, said) = old_runs(3, file, what).await;
            assert_eq!(cancelled, ended, "{file}: {said}");
            let lines = said.lines().filter(|l| l.contains(line)).count();
            assert_eq!(
                lines,
                if file == "refused" { 2 } else { 1 },
                "{file}: {said}"
            );
            assert!(said.contains("#3"), "{file}: the lot went on: {said}");
        }
    }

    #[tokio::test]
    async fn a_batch_ends_the_open_one_of_its_own_host_and_no_other() {
        let f = Fleet::new(&[(1, "a"), (2, "b")]);
        let [here, there] = [ME, "agent:elsewhere/s/runner"].map(|by| {
            let mut h = f.hub.0.lock().unwrap();
            let step = BatchStep::Started {
                repo: "o/r".into(),
                members: vec![BatchMember {
                    pr: 7,
                    sha: "7".repeat(40),
                }],
            };
            apply(&mut h.0, by, None, Known::MergeBatch(step))
        });
        let (ran, said) = f.run().await;
        ran.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        let h = f.hub.0.lock().unwrap();
        assert!(h.0.batches[&here].ended());
        assert!(!h.0.batches[&there].ended());
    }

    #[tokio::test]
    async fn a_run_that_turns_red_between_two_merges_stops_the_second() {
        let f = Fleet::new(&[(1, "a"), (2, "b")]);
        std::fs::write(f.dir.path().join("reds_after"), "1").unwrap();
        let (ran, said) = f.run().await;
        let e = format!("{:#}", ran.expect_err("main turned red"));
        assert!(e.contains("is red"), "{e}: {said:?}");
        assert!(f.dir.path().join("merged1").exists());
        assert!(!f.dir.path().join("merged2").exists());
    }

    #[tokio::test]
    async fn a_merge_that_is_not_the_batchs_stops_it() {
        let f = Fleet::new(&[(1, "a"), (2, "b")]);
        std::fs::write(f.dir.path().join("elsewhere"), "1").unwrap();
        let (ran, _) = f.run().await;
        let e = format!("{:#}", ran.unwrap_err());
        assert!(e.contains("is not the tree the check ran"), "{e}");
        assert!(!f.dir.path().join("merged2").exists(), "2 merged");
        assert!(matches!(f.phase(), BatchPhase::Stopped { .. }));
    }

    #[tokio::test]
    async fn an_open_batch_is_dead_only_once_its_lock_is_free() {
        let f = Fleet::new(&[]);
        assert!(!dead(&f.work).await, "no batch ever ran from here");
        let lock = batch_lock(&f.work).await.unwrap();
        let held = crate::lock::try_lock(&lock).unwrap().unwrap();
        assert!(!dead(&f.work).await, "its runner lives");
        assert!(batch_running(&f.work).await);
        drop(held);
        assert!(!batch_running(&f.work).await);
        assert!(dead(&f.work).await);
    }

    #[test]
    fn the_order_is_the_fix_then_the_oldest_and_some_prs_go_alone() {
        let c = |pr, ago: i64, fixes_main, alone| Candidate {
            place: usize::MAX,
            pr,
            sha: String::new(),
            base: "main".into(),
            ready: Utc::now() - chrono::Duration::minutes(ago),
            fixes_main,
            held: false,
            alone,
            at: 0,
            files: Vec::new(),
            reducer: Reducer::Untouched,
            updated: false,
            waits: None,
            listed: Vec::new(),
        };
        let prs = |v: Gathered| v.members.iter().map(|c| c.pr).collect::<Vec<_>>();
        let quiet = |_| {};
        let all = || {
            vec![
                c(1, 1, false, false),
                c(2, 9, false, false),
                c(3, 5, false, true),
            ]
        };
        assert_eq!(prs(order(all(), 4, &[], &quiet)), [2, 1]);
        assert_eq!(prs(order(all(), 1, &[], &quiet)), [2]);
        // The place in the order of goals goes before the older READY.
        let mut placed = all();
        placed[0].place = 0;
        assert_eq!(prs(order(placed, 1, &[], &quiet)), [1]);
        let mut first_alone = all();
        first_alone[2].ready = Utc::now() - chrono::Duration::hours(1);
        assert_eq!(prs(order(first_alone, 4, &[], &quiet)), [3]);
        // A red main: what it concerns stays out, but for one fix.
        let mut held = all();
        held.iter_mut().for_each(|c| c.held = true);
        assert!(order(held.clone(), 4, &[], &quiet).members.is_empty());
        held[0].fixes_main = true;
        assert_eq!(prs(order(held.clone(), 4, &[], &quiet)), [1]);
        held[1].held = false;
        assert_eq!(prs(order(held, 4, &[], &quiet)), [1, 2]);
    }

    #[test]
    fn only_names_the_order_and_one_pr_changes_a_built_file_and_the_reducers_are_said() {
        let c = |pr, at, file: &str| Candidate {
            place: usize::MAX,
            pr,
            sha: String::new(),
            base: "main".into(),
            ready: Utc::now(),
            fixes_main: false,
            held: false,
            alone: false,
            at,
            files: vec![file.to_string()],
            reducer: match in_reducer(file) {
                true => Reducer::Changes,
                false => Reducer::Untouched,
            },
            updated: false,
            waits: None,
            listed: Vec::new(),
        };
        let all = vec![
            c(1, 3, "web/x"),
            c(2, 0, "page.html"),
            c(3, 1, "src/state/a.rs"),
            c(4, 2, "page.html"),
            c(5, 4, "src/event.rs"),
            c(6, 5, "src/stateful.rs"),
        ];
        let said = std::sync::Mutex::new(Vec::new());
        let say = |l| said.lock().unwrap().push(l);
        let built = ["page.html".to_string()];
        let Gathered {
            members: taken,
            next,
            after,
        } = order(all, 4, &built, &say);
        assert_eq!(next.iter().map(|c| c.pr).collect::<Vec<_>>(), [4]);
        assert_eq!(after, Some(2));
        // #3 and #5 both change the reducer: one batch takes both.
        assert_eq!(taken.iter().map(|c| c.pr).collect::<Vec<_>>(), [2, 3, 1, 5]);
        assert_eq!(
            said.into_inner().unwrap(),
            [
                "#4 left out: changes the built file page.html, and so does #2: one such PR a batch",
                "#6 left out: over --max 4",
                "changes the reducer: #3, #5; a replay difference is one of theirs",
            ]
        );
    }

    #[test]
    fn the_reducer_paths_are_the_merge_gates() {
        let gate = include_str!("../../scripts/merge-gate.sh");
        assert!(gate.contains("$base_tip:scripts/replay-files.txt"));
        for listed in [
            "src/state.rs",
            "src/state/a.rs",
            "src/handoff/x.rs",
            "src/proof.rs",
        ] {
            assert!(in_reducer(listed), "{listed}");
        }
        assert!(!in_reducer("src/stateful.rs"));
        assert!(!in_reducer("# A change of one of these"));
    }
}
