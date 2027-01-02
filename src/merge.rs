//! `agent-fleet merge <owner/repo>#<pr> <sha>`: the one way an approved PR merges. The PR
//! lifecycle's kept `review.verdict` must be READY at the head still named by `sha`; no pin may
//! move backwards; the repository's own gate (fleet.toml `[merge] gate`) or its required CI
//! checks must pass; then `gh pr merge --squash --match-head-commit`, never `--admin`. A PR
//! seen merged (or no longer open) ends with `merge.done` in the log; one only issued to a
//! merge queue is not terminal and spends no verdict.
//!
//! The host's side of `merge.requested` is in `merge/serve.rs`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::forge::Via;
pub(crate) use crate::forge::enc;
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::agent_id::agent_place;
use crate::fleet_config::MergeConfig as Config;
use crate::fleet_config::ReviewAsks;
use crate::fleet_config::layers::{self, Under};
// In `git`: what a host asks of them too.
pub(crate) use crate::git::gate_running;
use crate::git::{GATE_LOCK, answer as git, scrub_git_env};
use crate::run_mode::{UPDATE_LOCK, merge_work, update_lock};
use crate::state::{REVIEW_WAIT, Reading};

mod gate_trees;
mod labels;
mod line;
mod mode;
mod readers;
pub use line::Place;
pub(crate) use mode::no_card_here;
pub(crate) use mode::nothing_could_prove;
mod old_runs;
mod rebuild;
pub(crate) mod rules;
mod serve;
pub(crate) mod server;
pub(crate) mod stack;

pub(crate) use serve::serve;

/// The profiles' review routing in fleet.toml, parsed without validating the rest of the file:
/// a worker profile's `review`, and the reviewer profile's prefix and host pin for naming the
/// reviewer a fresh READY is about to spawn.
#[derive(Debug, Clone, Default)]
struct ReviewConfig {
    profiles: BTreeMap<String, ReviewProfile>,
    /// Other repositories' configs by slug, read for the worker's repository when it is not the
    /// PR's: the profiles `review::want` resolves from there (#623).
    others: BTreeMap<String, BTreeMap<String, ReviewProfile>>,
    /// Other repositories whose fleet.toml could not be fetched or parsed, with why: the review
    /// they owe is unknown, so the gate refuses it as misplaced instead of finding none due.
    unreadable: BTreeMap<String, String>,
}

impl ReviewConfig {
    /// The profiles of `slug`'s config, the PR repository's own or a fetched other one.
    fn of(&self, pr_repo: &str, slug: &str) -> Option<&BTreeMap<String, ReviewProfile>> {
        if slug.eq_ignore_ascii_case(pr_repo) {
            Some(&self.profiles)
        } else {
            self.others
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(slug))
                .map(|(_, p)| p)
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ReviewProfile {
    #[serde(default)]
    kind: String,
    #[serde(default, deserialize_with = "crate::fleet_config::one_or_many")]
    review: Vec<String>,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    host: Option<String>,
}

fn review_config_of(src: &str) -> Result<ReviewConfig> {
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        profiles: BTreeMap<String, ReviewProfile>,
    }
    Ok(ReviewConfig {
        profiles: toml::from_str::<File>(src)?.profiles,
        ..Default::default()
    })
}

/// The `[merge]` table of a fleet.toml's text; the rest of the file is not this command's.
pub fn config_of(src: &str) -> Result<Config> {
    let c = file_merge(src)?;
    if !c.repos.is_empty() {
        bail!("[merge.repos] is read only from the machine fleet.toml");
    }
    Ok(c)
}

fn file_merge(src: &str) -> Result<Config> {
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        merge: Config,
    }
    let c = toml::from_str::<File>(src)?.merge;
    if let Some(g) = &c.gate {
        crate::fleet_config::check_ready(g).map_err(|e| anyhow!("[merge] gate {g:?}: {e}"))?;
    }
    Ok(c)
}

/// The kept `review.verdict` for `<repo>#<pr>`, `READY`: its sha and writer. Err says why not:
/// none on the hub, one whose writer the fold refused (the PR's own implementer is named), or
/// a `CHANGES`. The comments the command posts are the human-readable trail only: every fleet
/// agent posts under one GitHub account, so a `VERDICT:` comment's author cannot say whose
/// verdict it is (#434).
fn verdict<'a>(
    repo: &str,
    pr: u64,
    state: Option<&'a crate::state::State>,
) -> Result<(&'a str, &'a str), String> {
    let Some(state) = state else {
        return Err("the hub is unreadable, so no `review.verdict` proves anything; retry".into());
    };
    let key = crate::state::State::verdict_key(repo, pr);
    let missing = || {
        format!(
            "no verdict on the hub: the PR's reviewer or a lead writes one with `agent-fleet verdict {key} READY <sha>`"
        )
    };
    let Some(v) = state.verdict_of(repo, pr) else {
        return Err(missing());
    };
    use crate::pr_lifecycle::VerdictState;
    match v {
        VerdictState::None => Err(missing()),
        VerdictState::Refused { by, why, .. } => {
            Err(format!("the verdict by {by} is refused: {why}"))
        }
        VerdictState::Changes { sha, .. } => {
            let open = state.open_pr(repo, pr);
            let changes = open.map(|o| o.open_changes()).unwrap_or_default();
            let named: Vec<String> = changes
                .iter()
                .map(|(by, at)| format!("by {by}, written {}", at.format("%Y-%m-%d %H:%M:%S UTC")))
                .collect();
            let mut why = format!("CHANGES at {} {}", sha8(sha), named.join("; "));
            // Each open one, by what lifts that one: its writer may be up, or gone.
            for (by, _) in &changes {
                if let Some(o) = open {
                    why.push_str(&format!("; next: {}", state.how_lifted(o, by, &key)));
                }
            }
            why.push_str("; a READY counts only after the time named");
            Err(why)
        }
        VerdictState::Ready { sha, by, .. } => Ok((sha.as_str(), by.as_str())),
    }
}

/// The (old, new) pins of a submodule change, from its patch in the PR's file list.
pub fn pin_change(patch: &str) -> Option<(String, String)> {
    let mut l = patch.lines();
    (l.next()? == "@@ -1 +1 @@").then_some(())?;
    let old = l.next()?.strip_prefix("-Subproject commit ")?;
    let new = l.next()?.strip_prefix("+Subproject commit ")?;
    Some((old.trim().into(), new.trim().into()))
}

/// `owner/repo` of a submodule URL on GitHub; a relative URL resolves against `repo`'s owner.
pub fn github_slug(url: &str, repo: &str) -> Option<String> {
    let path = if let Some(rel) = url.strip_prefix("../") {
        format!("{}/{rel}", repo.split('/').next()?)
    } else {
        [
            "https://github.com/",
            "ssh://git@github.com/",
            "git@github.com:",
        ]
        .iter()
        .find_map(|p| url.strip_prefix(p))?
        .to_string()
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(o), Some(r), None) if !o.is_empty() && !r.is_empty() => Some(format!("{o}/{r}")),
        _ => None,
    }
}

/// What `gh pr checks --required --json name,bucket,link` says: Ok(None) all passed (`skipping`
/// counts, but at least one must `pass`), Ok(Some) still running (their names), Err the ones
/// that did not pass: `fail`, `cancel`, or any bucket this does not know. Err(empty): nothing
/// passed at all.
pub fn checks(v: &serde_json::Value) -> Result<Option<Vec<String>>, Vec<String>> {
    let all = v.as_array().map(Vec::as_slice).unwrap_or_default();
    let bucket = |c: &Value| c["bucket"].as_str().unwrap_or_default().to_string();
    let named = |keep: &dyn Fn(&str) -> bool| -> Vec<String> {
        all.iter()
            .filter(|c| keep(&bucket(c)))
            .map(|c| c["name"].as_str().unwrap_or("?").to_string())
            .collect()
    };
    let failed = named(&|b| !matches!(b, "pass" | "skipping" | "pending"));
    if !failed.is_empty() {
        return Err(failed);
    }
    let running = named(&|b| b == "pending");
    if !running.is_empty() {
        return Ok(Some(running));
    }
    if named(&|b| b == "pass").is_empty() {
        return Err(vec![]);
    }
    Ok(None)
}

/// The job id a check's `link` names (`…/actions/runs/<run>/job/<job>`).
pub fn job_of(link: &str) -> Option<&str> {
    let (_, job) = link.split_once("/actions/runs/")?.1.split_once("/job/")?;
    Some(job).filter(|j| !j.is_empty() && j.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a job (`GET repos/<repo>/actions/jobs/<id>`) never ran, so it proved nothing:
/// cancelled before any step of its own finished, in the runner queue or while the runner set
/// up (#320), or refused (`refused`).
pub fn never_ran(job: &Value) -> bool {
    refused(job) || cancelled_unrun(job)
}

/// A job GitHub failed without giving it a runner or a step: what it does when the account's
/// Actions billing refuses the job (#1433). A re-run is refused the same way.
fn refused(job: &Value) -> bool {
    job["conclusion"] == "failure"
        && job["runner_name"] == ""
        && job["steps"].as_array().is_some_and(Vec::is_empty)
}

pub(crate) fn cancelled_unrun(job: &Value) -> bool {
    job["conclusion"] == "cancelled"
        && job["steps"].as_array().into_iter().flatten().all(|st| {
            st["name"] == "Set up job"
                || !matches!(st["conclusion"].as_str(), Some("success" | "failure"))
        })
}

/// The approved `sha` (7 to 40 hex digits) against the PR's head.
pub fn head_matches(head: &str, sha: &str) -> Result<(), String> {
    if !(7..=40).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{sha:?} is not a sha (7 to 40 hex digits)"));
    }
    if !head
        .to_ascii_lowercase()
        .starts_with(&sha.to_ascii_lowercase())
    {
        return Err(format!("head moved: {head} (approved {sha})"));
    }
    Ok(())
}

/// A fresh read of the hub's state (`Ask::hub_now`). The returned future owns what it reads
/// with, so it is `'static`.
pub type HubNow = dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<crate::state::State>> + Send>>
    + Sync;

/// One merge to run on this host.
#[derive(Clone)]
pub struct Ask<'a> {
    /// The `gh` binary (`AGENT_FLEET_GH`, else `gh`).
    pub gh: &'a str,
    pub repo: &'a str,
    pub pr: u64,
    pub sha: &'a str,
    pub allow_pin_rewind: Option<&'a str>,
    /// `--skip-review`: why a due independent review may be missing.
    pub skip_review: Option<&'a str>,
    /// Who asked: only an unread STOP or HOLD to it (or a role it holds) brakes the merge
    /// (#855). `None` has no mail, so no brake.
    pub caller: Option<&'a str>,
    /// The hub's state: the `review.verdict` the gate reads, reviewer spawns and the READYs
    /// that cause them. `None` means it is unreadable, which refuses the merge unless
    /// `--skip-review` overrides.
    pub hub: Option<&'a crate::state::State>,
    /// A fresh hub read for after the gate: `hub`'s snapshot is minutes old by then, and a
    /// verdict written meanwhile (a CHANGES, a READY at another sha) must still refuse. `None`
    /// reuses `hub` for those, but never merges: the brake takes only a fresh read
    /// (`last_state`). A read that fails refuses.
    pub hub_now: Option<&'a HubNow>,
    /// The machine fleet.toml's `[merge]`: used only when `repo`'s base branch has no fleet.toml.
    pub machine: &'a Config,
    /// This machine's checkout of `repo`, asked for when a gate is configured or a READY
    /// must be carried across merges of the base.
    pub checkout: &'a (dyn Fn() -> Result<PathBuf> + Sync),
    /// The unit of every wait (1 s; the tests use 0): `mergeable` 5 × 6, checks 27 × 20, the
    /// merge's landing 5 × 3.
    pub tick: Duration,
    /// How long one `gh` of the merge may run (`crate::forge::LIMIT`; a test uses less). One that
    /// gives no answer refuses the merge.
    pub gh_limit: Duration,
    /// Its place in the line for the gate's lock, the same for its rebuild and each new try.
    pub place: Place,
}

impl Ask<'_> {
    fn via(&self) -> Via<'_> {
        Via {
            program: self.gh,
            limit: self.gh_limit,
        }
    }
}

/// The forge asked through `gh`, with the usual time limit.
fn forge_of(gh: &str) -> Via<'_> {
    Via {
        program: gh,
        limit: crate::forge::LIMIT,
    }
}

/// A merged PR.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub head: String,
    /// The merge commit; `None` when `gh pr merge` answered but the PR was not seen `MERGED`
    /// (a merge queue, or GitHub lagging).
    pub commit: Option<String>,
    /// It was merged at this head before this run (a repeated request): nothing was done.
    pub already: bool,
    /// The PR's title, when the hub never saw the PR (`unseen_title`).
    pub title: Option<crate::event::ForgeTitle>,
}

impl Merged {
    /// Seen merged, not merely issued to a queue.
    fn landed(&self) -> bool {
        self.already || self.commit.is_some()
    }

    /// The `pr.state` of a merged PR no tick saw (#2725): without it the log has no title of
    /// one opened and merged between two ticks. Written after `merge.done`, once, and nothing
    /// hangs on it: refused, the PR is merged all the same.
    pub(crate) fn seen(&self, repo: &str, pr: u64) -> Option<crate::event::PrState> {
        let title = self.title.clone().filter(|_| self.landed())?;
        Some(crate::event::PrState {
            repo: repo.into(),
            pr,
            state: crate::event::PrPhase::Merged,
            head: Some(self.head.clone()),
            checks: None,
            review: None,
            mergeable: None,
            ci: None,
            title: Some(title),
        })
    }
}

/// The title of `p` when `state` has no observation of it. One the tick saw has its title in the
/// log already, and the tick still owes its end and its check times: an end written here would
/// take the PR out of its hands.
fn unseen_title(
    a: &Ask<'_>,
    state: Option<&crate::state::State>,
    p: &Pr,
) -> Option<crate::event::ForgeTitle> {
    let key = crate::state::State::verdict_key(a.repo, a.pr);
    let unseen = !state?.pr_states.contains_key(&key);
    p.title.clone().filter(|_| unseen)
}

use crate::forge::MergeView as Pr;

async fn pr_view(a: &Ask<'_>) -> Result<Pr> {
    crate::forge::merge_view(a.via(), a.repo, a.pr).await
}

/// fleet.toml on `base` (the default branch when `base` is empty); `None` only when GitHub says
/// it is not there.
async fn fleet_toml(gh_bin: &str, repo: &str, base: &str) -> Result<Option<String>> {
    let path = ".agent-fleet/fleet.toml";
    match crate::forge::file(forge_of(gh_bin), repo, path, base).await {
        // One that only adds to the machine's file has no `[merge]` or routing to win with.
        Ok(found) => Ok(found.filter(|s| !crate::fleet_config::is_addition(s))),
        Err(e) => Err(e.context(format!("read {repo}'s fleet.toml on {base}"))),
    }
}

/// The `[merge]` `repo` merges by, as far as the machine's own fleet.toml in `dir` says it: per
/// key, its `[merge.repos."owner/repo"]` table (slug compared case-insensitively, #1062), then
/// the machine-wide `[merge]` keys. Absent file or table: the default. What a repository's own
/// file says goes between the two (`of_base`, #2823).
pub fn machine_config(dir: Option<&Path>, repo: &str) -> Result<Config> {
    let Some(file) = dir.map(|d| d.join("fleet.toml")).filter(|f| f.exists()) else {
        return Ok(Config::default());
    };
    let src = std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
    machine_config_of(&src, repo).with_context(|| file.display().to_string())
}

fn machine_config_of(src: &str, repo: &str) -> Result<Config> {
    let mut c = file_merge(src)?;
    let listed = c
        .repos
        .keys()
        .find(|k| k.eq_ignore_ascii_case(repo))
        .cloned();
    if let Some(k) = &listed {
        let own = c.repos.remove(k).unwrap_or_default();
        if !own.repos.is_empty() {
            bail!("[merge.repos.{k:?}] cannot hold [merge.repos]");
        }
        if let Some(g) = &own.gate {
            crate::fleet_config::check_ready(g)
                .map_err(|e| anyhow!("[merge.repos.{k:?}] gate {g:?}: {e}"))?;
        }
    }
    let mut wide = merge_table(src)?;
    let section = match (wide.remove("repos"), &listed) {
        (Some(toml::Value::Table(mut all)), Some(k)) => match all.remove(k) {
            Some(toml::Value::Table(t)) => Some(t),
            _ => None,
        },
        _ => None,
    };
    let under = Under { section, wide };
    let (keys, found) = layers::merge_layers(under.section.as_ref(), None, &under.wide);
    let mut c: Config = keys.try_into()?;
    c.gate_inherited = inherits_the_gate(&found);
    c.under = under;
    c.review = ReviewAsks::of(src)?;
    Ok(c)
}

/// The `[merge]` table as written.
pub(crate) fn merge_table(src: &str) -> Result<toml::Table> {
    let mut file: toml::Table = src.parse()?;
    Ok(match file.remove("merge") {
        Some(toml::Value::Table(t)) => t,
        _ => toml::Table::new(),
    })
}

/// The `[merge]` of a repository whose base branch has the fleet.toml `src`, over the machine's.
pub(crate) fn of_base(src: &str, machine: &Config) -> Result<Config> {
    config_of(src)?;
    let under = &machine.under;
    let (keys, found) = layers::merge_layers(
        under.section.as_ref(),
        Some(&merge_table(src)?),
        &under.wide,
    );
    let mut c: Config = keys.try_into()?;
    c.gate_inherited = inherits_the_gate(&found);
    c.review = machine.review.and(&ReviewAsks::of(src)?);
    Ok(c)
}

/// Whether the gate is one the repository did not have: the machine-wide one, over a
/// `[merge.repos]` section or a repository's file that sets none. One the section names counts.
fn inherits_the_gate(found: &[layers::Difference]) -> bool {
    found
        .iter()
        .any(|d| d.key == "merge.gate" && d.from == layers::Source::Machine && d.held.is_none())
}

/// fleet.toml's `[merge]` on the PR's base branch over `machine`'s, per key; `machine`'s alone
/// when the file is not there. Neither file comes from the PR head.
pub async fn config(gh_bin: &str, repo: &str, base: &str, machine: &Config) -> Result<Config> {
    match fleet_toml(gh_bin, repo, base).await? {
        Some(src) => of_base(&src, machine)
            .with_context(|| format!("{repo}'s .agent-fleet/fleet.toml on {base}")),
        None => Ok(machine.clone()),
    }
}

/// What one read of the base fleet.toml tells a merge: its merge config and review routing.
#[derive(Default)]
struct BaseConfig {
    merge: Config,
    review: ReviewConfig,
}

async fn base_config(gh_bin: &str, repo: &str, base: &str, machine: &Config) -> Result<BaseConfig> {
    let Some(src) = fleet_toml(gh_bin, repo, base).await? else {
        return Ok(BaseConfig {
            merge: machine.clone(),
            ..BaseConfig::default()
        });
    };
    let at = || format!("{repo}'s .agent-fleet/fleet.toml on {base}");
    Ok(BaseConfig {
        merge: of_base(&src, machine).with_context(at)?,
        review: review_config_of(&src).with_context(at)?,
    })
}

/// The PR's base branch and its `[merge]`: where `agent-fleet merge` decides which host runs.
pub async fn plan(gh_bin: &str, repo: &str, pr: u64, machine: &Config) -> Result<Config> {
    let base = crate::forge::base_branch(forge_of(gh_bin), repo, pr).await?;
    config(gh_bin, repo, &base, machine).await
}

/// The verdict check: the hub's kept `review.verdict` (a comment never proves one, #434). Ok
/// is the sha the READY named — the head itself, or the ancestor a clean base-merge chain
/// carried it from — and `say` has already printed who gave it.
async fn approved(
    a: &Ask<'_>,
    state: Option<&crate::state::State>,
    base: &str,
    head: &str,
    proven: &mut HashSet<String>,
    say: &(dyn Fn(String) + Sync),
) -> Result<String> {
    let (x, by) = verdict(a.repo, a.pr, state).map_err(|e| OfThisPr(format!("#{}: {e}", a.pr)))?;
    // A READY still counts when the head only moved by clean merges of the base.
    let at = if x.eq_ignore_ascii_case(head) {
        head.to_string()
    } else {
        let x = x.to_string();
        carried(a, base, head, &x, proven, say).await?;
        x
    };
    say(format!("#{}: READY at {} by {}", a.pr, sha8(&at), by));
    Ok(at)
}

/// The first 9 chars of a sha, for messages.
fn short(s: &str) -> &str {
    &s[..9.min(s.len())]
}

/// The first 8 chars of a sha, as reviewer names and titles use it.
fn sha8(s: &str) -> &str {
    &s[..8.min(s.len())]
}

/// A due review's state once the hub evidence is read.
#[derive(Debug, PartialEq)]
enum ReviewDue {
    /// The reviewer is still accountable for the review: its agent, the sha it reviews and
    /// when the run began.
    Waiting {
        agent: String,
        sha: String,
        since: DateTime<Utc>,
        /// False while the lifecycle is `Due`: the worker host owes the spawn, nothing runs yet.
        spawned: bool,
    },
    /// The reviewer is gone without posting one, with why.
    Gone { sha: String, why: String },
    /// No reviewer can be placed: a pin or trust configuration mistake, not an unavailable
    /// reviewer, so the review is not waived (#629).
    Misplaced { sha: String, why: String },
    /// `host` has not reported its repositories since it started, so nothing says yet whether a
    /// reviewer can be placed: ask again shortly (#1332).
    Unreported { sha: String, host: String },
    /// The reviewer wrote `review.posted` at this sha, with this findings count.
    Reviewed { sha: String, findings: u64 },
}

/// Whether nobody on `host` can write any more at `now`: its last report is older than
/// `HOST_LIVE`. A host with no record may have just started and not reported yet, so its silence
/// counts from `since`.
fn silent(
    state: &crate::state::State,
    host: &str,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    let last = state.hosts.get(host).map_or(since, |h| h.ts);
    !crate::doctor::host_live(last, now)
}

/// The reviewer a READY whose spawn is not folded yet will become, or why none can start. The
/// READY itself is durable lifecycle evidence, so this no longer expires with `State.reports`.
#[allow(clippy::too_many_arguments)]
fn reviewer_candidate(
    state: &crate::state::State,
    repo: &str,
    pr: u64,
    sha: &str,
    worker: &str,
    since: DateTime<Utc>,
    worker_repo: &str,
    reviewer_profile: &str,
    cfg: &ReviewConfig,
    now: DateTime<Utc>,
) -> ReviewDue {
    let Some((worker_host, session)) = agent_place(worker) else {
        return ReviewDue::Gone {
            sha: sha.into(),
            why: format!("the worker id {worker} does not name its host and session"),
        };
    };
    let host = state.hosts.get(worker_host);
    if silent(state, worker_host, since, now) {
        return ReviewDue::Gone {
            sha: sha.into(),
            why: format!(
                "the worker host {worker_host} is not live, so it cannot write this reviewer spawn"
            ),
        };
    }
    // `review::route` is the one resolver of the reviewer's checkout and profile; what the
    // writer has loaded is what the PR's and the worker's fleet.toml, read here, define for the
    // repositories its host reports connected. A repository whose file could not be read here
    // counts as not loaded (#623).
    let connected = |host: &str, slug: &str| {
        state.hosts.get(host).and_then(|h| {
            h.repos
                .iter()
                .find(|r| r.eq_ignore_ascii_case(slug))
                .map(String::as_str)
        })
    };
    let loaded = |slug: &str| {
        let p = cfg.of(repo, slug)?.get(reviewer_profile)?;
        let at = connected(worker_host, slug)?;
        Some((
            at,
            crate::review::RouteProfile {
                kind: p.kind.clone(),
                prefix: p.prefix.clone(),
                host: p.host.clone(),
                review_ready: false,
            },
        ))
    };
    let Some(route) = crate::review::route(state, (worker_host, worker_repo), repo, loaded) else {
        let defined = |slug: &str| {
            cfg.of(repo, slug)
                .is_some_and(|p| p.contains_key(reviewer_profile))
        };
        let why = if !defined(repo) && !defined(worker_repo) {
            format!("no reviewer profile {reviewer_profile:?} in {worker_repo}'s fleet.toml")
        } else if !host.is_some_and(|h| h.repos_known()) {
            return ReviewDue::Unreported {
                sha: sha.into(),
                host: worker_host.into(),
            };
        } else {
            format!("{worker_host} does not connect {worker_repo}")
        };
        return ReviewDue::Misplaced {
            sha: sha.into(),
            why,
        };
    };
    let name = crate::review::reviewer_name(state, &route.profile.prefix, worker, repo, pr, sha);
    let pin = route.profile.host.as_deref();
    // A pin that never reported at all may be a wrong name: `reviewer_place` refuses that one.
    if let Some(pin) = pin
        && state.hosts.get(pin).is_some_and(|h| !h.repos_known())
    {
        return ReviewDue::Unreported {
            sha: sha.into(),
            host: pin.into(),
        };
    }
    let checkout_repo = route.repo.as_str();
    match crate::review::reviewer_place(
        state,
        (route.profile.kind.as_str(), pin),
        worker_host,
        checkout_repo,
        // Whether it borrows the worker's tree decides where on the host it works, never which
        // host, and the gate predicts only the host.
        false,
    ) {
        Ok(place) => ReviewDue::Waiting {
            agent: format!("agent:{}/{session}/{name}", place.host),
            sha: sha.into(),
            since,
            spawned: false,
        },
        Err(why) => ReviewDue::Misplaced {
            sha: sha.into(),
            why: format!("no reviewer host: {why}"),
        },
    }
}

/// The independent review due for `<repo>#<pr>` at its newest durable READY, if the worker's
/// profile names a reviewer. The PR lifecycle is the evidence: a later ordinary tell cannot
/// erase the READY, and the reviewer spawn/report events move that one value. `merge` never
/// recomputes this from last reports, free-text spawns or PR comments.
fn review_due(
    state: &crate::state::State,
    repo: &str,
    pr: u64,
    cfg: &ReviewConfig,
    now: DateTime<Utc>,
) -> Option<ReviewDue> {
    use crate::pr_lifecycle::{ReviewState, same_sha};
    let open = state.open_pr(repo, pr)?;
    let ready = open.ready.as_ref()?;
    match &open.review {
        ReviewState::Reviewed {
            sha: at, findings, ..
        } if same_sha(at, &ready.sha) => Some(ReviewDue::Reviewed {
            sha: at.clone(),
            findings: *findings,
        }),
        ReviewState::Gone { sha: at, why, .. } if same_sha(at, &ready.sha) => {
            Some(ReviewDue::Gone {
                sha: at.clone(),
                why: why.clone(),
            })
        }
        ReviewState::Requested {
            sha: at,
            reviewer,
            since,
            ..
        }
        | ReviewState::Running {
            sha: at,
            reviewer,
            since,
            ..
        } if same_sha(at, &ready.sha) => {
            if let Some((host, _)) = agent_place(reviewer)
                && silent(state, host, *since, now)
            {
                return Some(ReviewDue::Gone {
                    sha: at.clone(),
                    why: format!("its host {host} is not live"),
                });
            }
            let down_since = match &open.review {
                ReviewState::Requested { down_since, .. }
                | ReviewState::Running { down_since, .. } => down_since,
                _ => &None,
            };
            if let Some(down) = down_since
                && now - *down >= crate::state::GONE_AFTER
            {
                return Some(ReviewDue::Gone {
                    sha: at.clone(),
                    why: format!("its agent is down since {} UTC", down.format("%H:%M")),
                });
            }
            Some(ReviewDue::Waiting {
                agent: reviewer.clone(),
                sha: at.clone(),
                since: *since,
                spawned: true,
            })
        }
        _ => {
            let sp = crate::state::find_spawn(state, &ready.worker);
            let profile = crate::review::worker_profile(sp, ready)?;
            let wr = worker_repo_of(state, repo, ready);
            if let Some(why) = cfg.unreadable.get(&wr) {
                return Some(ReviewDue::Misplaced {
                    sha: ready.sha.clone(),
                    why: format!("{wr}'s .agent-fleet/fleet.toml cannot be read: {why}"),
                });
            }
            let reviewer_profile = cfg.of(repo, &wr)?.get(profile)?.review.first()?;
            Some(reviewer_candidate(
                state,
                repo,
                pr,
                &ready.sha,
                &ready.worker,
                ready.at,
                &wr,
                reviewer_profile,
                cfg,
                now,
            ))
        }
    }
}

/// The repository the READY's worker was spawned in (`review::worker_repo`), else the PR's.
fn worker_repo_of(
    state: &crate::state::State,
    repo: &str,
    ready: &crate::pr_lifecycle::Ready,
) -> String {
    let sp = crate::state::find_spawn(state, &ready.worker);
    crate::review::worker_repo(sp, ready)
        .unwrap_or(repo)
        .to_string()
}

/// `7m`, `1h2m` or `45s`: how long a review has run, compact enough for a refusal line.
fn ran_for(now: DateTime<Utc>, since: DateTime<Utc>) -> String {
    let secs = (now - since).num_seconds().max(0);
    if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// The independent-review gate. `approved_sha` is the verdict's sha, which carries across clean
/// base merges; the review itself is due at the lifecycle's newest durable worker READY, so a
/// newer READY cannot silently retire the second check. Nothing changes when the worker's
/// profile names no reviewer; an unreadable hub refuses. PR comments are the human-readable
/// trail only: the durable evidence is the lifecycle's `review.posted`.
///
/// Once that review is there, or none is due, everybody else asked at the READY's sha is waited
/// for (`StillRead`, #2830). `head` is the commit about to be merged.
async fn review_gate(
    a: &Ask<'_>,
    approved_sha: &str,
    head: &str,
    state: Option<&crate::state::State>,
    cfg: &ReviewConfig,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let approved_at = sha8(approved_sha);
    if let Some(reason) = a.skip_review {
        say(format!(
            "#{p}: review skipped at {approved_at}: {reason}",
            p = a.pr
        ));
        return Ok(());
    }
    let Some(state) = state else {
        bail!(
            "#{}: cannot read the hub to check the due review; retry or --skip-review <reason>",
            a.pr
        );
    };
    let now = Utc::now();
    // The worker's host writes the spawn even when the reviewer itself is pinned elsewhere:
    // that host's log is the one that says why no request landed.
    let owed_by = state
        .open_pr(a.repo, a.pr)
        .and_then(|open| open.ready.as_ref())
        .and_then(|ready| agent_place(&ready.worker))
        .map(|(host, _)| host);
    // Who reads, as a refusal names them: the reviewer of the attempt is not the only one asked.
    let reading = |agent: String| {
        let asked = state.reviewing(a.repo, a.pr, head, now);
        let mut names: Vec<String> = asked
            .map(|(_, r)| r.into_iter().map(|r| r.agent).collect())
            .unwrap_or_default();
        if names.is_empty() {
            names.push(agent);
        }
        names.join(", ")
    };
    match review_due(state, a.repo, a.pr, cfg, now) {
        None => {}
        Some(ReviewDue::Reviewed { sha, findings }) => {
            say(format!(
                "#{p}: review at {}: {findings} findings",
                sha8(&sha),
                p = a.pr
            ));
        }
        Some(ReviewDue::Gone { sha, why }) => {
            say(format!(
                "#{p}: review missing at {}: {why}",
                sha8(&sha),
                p = a.pr
            ));
        }
        Some(ReviewDue::Misplaced { sha, why }) => bail!(
            "#{p}: review at {} cannot be placed: {why}; fix the configuration, or use --skip-review <reason>",
            sha8(&sha),
            p = a.pr
        ),
        Some(ReviewDue::Unreported { sha, host }) => bail!(
            "#{p}: review at {} cannot be judged yet: host {host} has not reported its repositories since it started; try again shortly",
            sha8(&sha),
            p = a.pr
        ),
        Some(ReviewDue::Waiting {
            agent,
            sha,
            since,
            spawned: true,
        }) => bail!(
            "#{p}: review at {} is due from {agent} (running {ran}); wait for its review or use --skip-review <reason>",
            sha8(&sha),
            p = a.pr,
            agent = reading(agent),
            ran = ran_for(now, since)
        ),
        Some(ReviewDue::Waiting {
            agent,
            sha,
            since,
            spawned: false,
        }) => {
            let named = reading(agent.clone());
            if named != agent {
                bail!(
                    "#{p}: review at {} is due from {named}, asked and not posted yet; wait for its review or use --skip-review <reason>",
                    sha8(&sha),
                    p = a.pr
                );
            }
            bail!(
                "#{p}: review at {} is due from {agent}, but no reviewer spawn written since the READY {ago} ago; host {h} owes it (its log says why if it cannot); wait for its review or use --skip-review <reason>",
                sha8(&sha),
                p = a.pr,
                ago = ran_for(now, since),
                h = owed_by.unwrap_or("?")
            )
        }
    }
    match still_read(a, head, state, say) {
        Some(read) => Err(read.into()),
        None => Ok(()),
    }
}

/// A READY at `x` still counts at `head` when every commit on head's first-parent chain down
/// to `x` is a two-parent merge nothing was hand-edited into: the other parent an ancestor of
/// `origin/<base>` and the merge's tree equal to [`rebuild::merge_tree`]'s answer (git's own
/// clean merge, or one that only rebuilds the built files, #1459). Up to 50 merges; Err says
/// why the carry refuses. `proven` keeps the merges this run has proved, so none builds twice.
async fn carried(
    a: &Ask<'_>,
    base: &str,
    head: &str,
    x: &str,
    proven: &mut HashSet<String>,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let n = a.pr;
    let no = |m: String| {
        anyhow!(
            "#{n}: READY at {} does not carry to {}: {m}",
            short(x),
            short(head)
        )
    };
    let co = (a.checkout)().map_err(|e| no(format!("no checkout to prove it: {e:#}")))?;
    let remote = format!("refs/remotes/origin/{base}");
    let refspec = format!("+refs/heads/{base}:{remote}");
    let pull = crate::forge::pr_ref(a.repo, n);
    let args = ["fetch", "-q", "origin", &refspec, &pull];
    crate::update::retry_fetch(|| git(&co, &args))
        .await
        .map_err(|e| no(format!("git fetch in {}: {e}", co.display())))?;
    if git(&co, &["cat-file", "-e", &format!("{x}^{{commit}}")])
        .await
        .is_err()
        || git(&co, &["merge-base", "--is-ancestor", x, head])
            .await
            .is_err()
    {
        return Err(no(format!("{x} is not an ancestor of {head}")));
    }
    let mut c = head.to_string();
    let mut count = 0u32;
    while c != *x {
        count += 1;
        if count > 50 {
            return Err(no("more than 50 commits between them".into()));
        }
        let line = git(&co, &["rev-list", "--parents", "-n", "1", &c])
            .await
            .map_err(|e| no(format!("rev-list {c}: {e}")))?;
        let p: Vec<&str> = line.split_whitespace().collect();
        if p.len() != 3 {
            return Err(no(format!("{} is not a two-parent merge", short(&c))));
        }
        let (p1, p2) = (p[1].to_string(), p[2].to_string());
        if git(&co, &["merge-base", "--is-ancestor", &p2, &remote])
            .await
            .is_err()
        {
            return Err(no(format!(
                "{}'s other parent {} is not on origin/{base}",
                short(&c),
                short(&p2)
            )));
        }
        if !proven.contains(&c) {
            let t = rebuild::merge_tree(a, &co, base, &p1, &p2, say)
                .await
                .map_err(|e| {
                    let e = if e.is_empty() { "conflicts" } else { &e };
                    no(format!("{} does not merge clean: {e}", short(&c)))
                })?;
            let ct = git(&co, &["rev-parse", &format!("{c}^{{tree}}")])
                .await
                .map_err(|e| no(format!("rev-parse {c}: {e}")))?;
            // Where git merges clean, the built files may also be what the build gives (#2006).
            if t != ct
                && !rebuild::is_rebuild(
                    a,
                    &co,
                    base,
                    (p1.as_str(), p2.as_str()),
                    (t.as_str(), ct.as_str()),
                    say,
                )
                .await
                .map_err(|e| no(format!("{} cannot be built: {e}", short(&c))))?
            {
                return Err(no(format!(
                    "{} is not the clean auto-merge (its tree is not merge-tree's answer)",
                    short(&c)
                )));
            }
            proven.insert(c.clone());
        }
        c = p1;
    }
    say(format!(
        "#{n} READY at {} carried to {} ({count} clean merge(s) of {base}, each the auto-merge or its rebuild)",
        short(x),
        short(head)
    ));
    Ok(())
}

/// Every submodule pin the PR moves must move forward from the base branch's: the base's pin
/// is an ancestor of the PR's. A pin that cannot be proved forward is refused like a rewind.
async fn pins(a: &Ask<'_>, base: &str, say: &(dyn Fn(String) + Sync)) -> Result<()> {
    let moved = crate::forge::submodule_patches(a.via(), a.repo, a.pr)
        .await
        .context("the PR's files are unreadable, so its pins are")?;
    for (path, patch) in moved {
        let Some((_, new)) = pin_change(&patch) else {
            bail!(
                "#{}: {path} looks like a submodule change, but its patch does not parse: {patch:?}",
                a.pr
            );
        };
        // A `-1 +1` patch is a pin the merge base had: one the base branch lacks (removed there,
        // or a token that cannot read it) is not provably forward, so it refuses too.
        let (kind, old, url) = crate::forge::entry_at(a.via(), a.repo, &path, base)
            .await
            .with_context(|| format!("#{}: {path}'s pin on {base} is unreadable", a.pr))?;
        if kind != "submodule" || old == new {
            continue;
        }
        let forward = match github_slug(&url, a.repo) {
            None => Err(format!("{url} is not on GitHub")),
            Some(sub) => crate::forge::compare(a.via(), &sub, &old, &new)
                .await
                .map_err(|e| format!("{e:#}"))
                .and_then(|st| match st.trim() {
                    "ahead" | "identical" => Ok(()),
                    st => Err(format!("{sub} says the PR's pin is {st} of {base}'s")),
                }),
        };
        if let Err(why) = forward {
            let what = format!("{path} moves from {base}'s {old} to {new}, not forward ({why})");
            match a.allow_pin_rewind {
                Some(reason) => say(format!("#{}: ALLOWED pin rewind: {what} — {reason}", a.pr)),
                None => bail!(
                    "#{}: refused: {what}. Rebase onto {base} or restore the pin; a deliberate rewind: --allow-pin-rewind=<reason>",
                    a.pr
                ),
            }
        }
    }
    Ok(())
}

/// Where a gate and a rebuild run: a scratch worktree detached at the commit they judge, never
/// the connected checkout, which an update or a person may move under them (#2374).
struct GateTree(PathBuf);

impl GateTree {
    /// Remove the scratch tree and, when git cannot, its administrative entry too. The entry is
    /// unique to this run, so deleting it directly is safe; `worktree prune` would keep one fresh
    /// entry for months. Err names what is left, because a leftover base tree must never be silent.
    /// A directory left is noted in `GATE_LEFT`: without its entry no listing names it. The caller
    /// holds `GATE_LOCK`.
    async fn cleanup(self, checkout: &Path) -> Result<(), String> {
        let Self(path) = self;
        let name = path.display().to_string();
        if git(checkout, &["worktree", "remove", "--force", &name])
            .await
            .is_ok()
        {
            return Ok(());
        }
        let mut problems = Vec::new();
        match tokio::fs::remove_dir_all(&path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => problems.push(format!("remove {}: {e}", path.display())),
        }
        if path.exists() {
            problems.push(format!("{} still exists", path.display()));
        }
        let common = git(
            checkout,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await;
        if path.exists()
            && let Ok(common) = &common
        {
            let note = PathBuf::from(common).join(GATE_LEFT);
            let mut left = left_trees(&note);
            if !left.contains(&path) {
                left.push(path.clone());
                if let Err(e) = write_left(&note, &left) {
                    problems.push(format!("note it in {}: {e}", note.display()));
                }
            }
        }
        match (common, path.file_name()) {
            (Ok(common), Some(leaf)) => {
                let admin = PathBuf::from(common).join("worktrees").join(leaf);
                if admin.exists() {
                    match tokio::fs::remove_dir_all(&admin).await {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => problems.push(format!("remove {}: {e}", admin.display())),
                    }
                    if admin.exists() {
                        problems.push(format!("{} still exists", admin.display()));
                    }
                }
            }
            (Err(e), _) => problems.push(format!("read the git common dir: {e}")),
            (_, None) => problems.push(format!("{} has no leaf name", path.display())),
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("; "))
        }
    }
}

/// Beside `GATE_LOCK`: the base trees whose directory could not be removed, one path a line.
const GATE_LEFT: &str = "agent-fleet-merge.left";

fn left_trees(note: &Path) -> Vec<PathBuf> {
    let note = std::fs::read_to_string(note).unwrap_or_default();
    note.lines().map(PathBuf::from).collect()
}

fn write_left(note: &Path, left: &[PathBuf]) -> std::io::Result<()> {
    let lines: String = left.iter().map(|p| format!("{}\n", p.display())).collect();
    std::fs::write(note, lines)
}

/// Tries the noted trees again. One that still cannot be removed stays noted and stops no gate.
/// Only a path this program made is removed: a `merge-gate.base.*` beside the checkout.
async fn reap_left(checkout: &Path, note: &Path) {
    let mut left = Vec::new();
    for path in left_trees(note) {
        let made_here = path.parent() == checkout.parent()
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("merge-gate.base."));
        if !made_here {
            continue;
        }
        // lint-allow(proof): a base tree this program made and noted when it could not remove it
        let _ = tokio::fs::remove_dir_all(&path).await;
        if path.exists() {
            left.push(path);
        }
    }
    // Unwritten, a removed tree stays noted: the next gate finds it gone and drops it.
    let _ = write_left(note, &left);
}

/// The worktrees `scripts/merge-gate.sh` keeps warm beside the checkout, from merge to merge.
const GATE_TREES: [&str; 2] = ["merge-gate.result", "merge-gate.replay"];

/// Whether `path` is a warm tree of the gate of the checkout `repo`: that exact path, not any
/// tree with such a name.
pub(crate) fn is_gate_tree(repo: &str, path: &str) -> bool {
    let repo = PathBuf::from(crate::scan::real(repo));
    let path = PathBuf::from(crate::scan::real(path));
    repo.parent()
        .is_some_and(|beside| GATE_TREES.iter().any(|name| path == beside.join(name)))
}

/// Every `merge-gate.base.*` worktree still registered once the repository lock is held is a
/// crashed gate's, never a live one's. Remove it before making this run's own. Then the gate
/// script's own temporary trees that nothing uses (`gate_trees`).
async fn reap_scratch(checkout: &Path) -> Result<()> {
    let list = git(checkout, &["worktree", "list", "--porcelain"])
        .await
        .map_err(|e| anyhow!("git worktree list in {}: {e}", checkout.display()))?;
    let mut paths = Vec::new();
    for line in list.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            paths.push(PathBuf::from(path));
        }
    }
    for path in paths {
        let scratch = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("merge-gate.base."));
        if scratch {
            GateTree(path.clone())
                .cleanup(checkout)
                .await
                .map_err(|e| anyhow!("a previous merge gate's {} is left: {e}", path.display()))?;
        }
    }
    let common = git(
        checkout,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    .map_err(|e| anyhow!("git rev-parse in {}: {e}", checkout.display()))?;
    reap_left(checkout, &PathBuf::from(common).join(GATE_LEFT)).await;
    gate_trees::reap_all(
        checkout,
        crate::sweep::real_probe,
        std::time::SystemTime::now(),
    )
    .await;
    Ok(())
}

/// The gate tree for `base`: a fresh detached worktree of `origin/<base>` as just fetched, clean
/// by construction. A checkout on `base` that is ahead or aside, or has local changes of the
/// gate, is refused. Ok is the tree and the short commit the gate script comes from.
async fn gate_tree(checkout: &Path, base: &str, gate: &str) -> Result<(GateTree, String)> {
    let remote = format!("refs/remotes/origin/{base}");
    let refspec = format!("+refs/heads/{base}:{remote}");
    let args = ["fetch", "-q", "origin", &refspec];
    crate::update::retry_fetch(|| git(checkout, &args))
        .await
        .map_err(|e| anyhow!("git fetch origin {base} in {}: {e}", checkout.display()))?;
    reap_scratch(checkout).await?;
    let branch = git(checkout, &["symbolic-ref", "-q", "--short", "HEAD"])
        .await
        .ok()
        .filter(|b| !b.is_empty());
    if branch.as_deref() == Some(base) {
        let at = git(checkout, &["rev-parse", "--short", "HEAD"])
            .await
            .map_err(|e| anyhow!("{} has no HEAD: {e}", checkout.display()))?;
        if git(checkout, &["merge-base", "--is-ancestor", "HEAD", &remote])
            .await
            .is_err()
        {
            bail!(
                "{} is at {at}, which is not on origin/{base} (a PR's branch?): its {gate} is not the base branch's, so it does not judge this PR",
                checkout.display()
            );
        }
        let dirty = git(checkout, &["status", "--porcelain", "--", gate])
            .await
            .map_err(|e| anyhow!("git status in {}: {e}", checkout.display()))?;
        if !dirty.is_empty() {
            bail!(
                "{gate} has local changes in {}: {dirty}",
                checkout.display()
            );
        }
    }

    let parent = checkout.parent().unwrap_or_else(|| Path::new("/"));
    let path = parent.join(format!(
        "merge-gate.base.{}",
        ulid::Ulid::new().to_string().to_lowercase()
    ));
    let name = path.display().to_string();
    if let Err(e) = git(checkout, &["worktree", "add", "--detach", &name, &remote]).await {
        // lint-allow(proof): what a failed `worktree add` left at the path this run made up
        let _ = tokio::fs::remove_dir_all(&path).await;
        bail!("git worktree add {remote} in {}: {e}", checkout.display());
    }
    let at = match git(&path, &["rev-parse", "--short", "HEAD"]).await {
        Ok(at) => at,
        Err(e) => {
            let cleanup = GateTree(path).cleanup(checkout).await;
            if let Err(c) = cleanup {
                bail!("the detached base worktree has no HEAD: {e}; cleanup: {c}");
            }
            bail!("the detached base worktree has no HEAD: {e}");
        }
    };
    Ok((GateTree(path), at))
}

/// The gate process itself, in its own process group. The caller owns any worktree cleanup,
/// so an error here cannot skip it.
#[allow(clippy::too_many_arguments)] // one process spawn: each is a distinct argument or env
async fn gate_output(
    script: &Path,
    cwd: &Path,
    gate: &str,
    head: &str,
    base_sha: &str,
    merge_pr: &str,
    allow_pin_rewind: Option<&str>,
    stack: Option<&str>,
    pr: u64,
    say: &(dyn Fn(String) + Sync),
    note: &Path,
    limit: Option<&crate::limits::Gate>,
) -> Result<std::process::Output> {
    // A gate builds and tests: below the person's own programs (#2367). The limit's wrap goes
    // inside the lower class, which all it starts inherits.
    let lower = crate::fleet_config::lowers();
    let mut cmd = match limit.and_then(|l| l.wrap.split_first()) {
        Some((first, rest)) => {
            let mut c = tokio::process::Command::from(crate::platform::class_command(
                first.as_ref(),
                lower,
            ));
            c.args(rest).arg(script);
            c
        }
        None => {
            tokio::process::Command::from(crate::platform::class_command(script.as_os_str(), lower))
        }
    };
    cmd.arg(head)
        .current_dir(cwd)
        .env("AGENT_FLEET_MERGE_PR", merge_pr)
        .env("AGENT_FLEET_MERGE_BASE", base_sha);
    if let Some(r) = allow_pin_rewind {
        cmd.env("AGENT_FLEET_ALLOW_PIN_REWIND", r);
    }
    match stack {
        Some(s) => cmd.env("AGENT_FLEET_MERGE_STACK", s),
        None => cmd.env_remove("AGENT_FLEET_MERGE_STACK"),
    };
    scrub_git_env(&mut cmd);
    let before = limit.map(|l| (l.ended)());
    let out = grouped(cmd, &format!("the merge gate {gate}"), pr, say, Some(note)).await?;
    // A gate the kernel ended part of for memory has said nothing about the PR.
    if !out.status.success() && limit.map(|l| (l.ended)()) > before {
        bail!(
            "#{pr}: merge gate {gate} {}: the kernel ended a process of it; run the merge again",
            crate::limits::UNFINISHED
        );
    }
    Ok(out)
}

/// `cmd` in a process group of its own, which is killed after `GATE_MAX`. Its end is the answer:
/// a process it left with its output is waited on for `DRAIN`, not for as long as it lives
/// (#1487), then named to `say`. The group is killed only when one of them is still in it: the
/// reaped leader's pid is free, so the number alone proves no group of ours (#902).
async fn grouped(
    mut cmd: tokio::process::Command,
    what: &str,
    pr: u64,
    say: &(dyn Fn(String) + Sync),
    note: Option<&Path>,
) -> Result<std::process::Output> {
    use tokio::io::AsyncReadExt;
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // Its own group, so a timeout stops what it started (a test run) too.
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("{what} did not start"))?;
    let pgid = child.id();
    if let (Some(note), Some(group)) = (note, pgid)
        && let Some(started) = crate::platform::started(group)
    {
        // Unwritten, the gate is as unnoted as one of an older binary: it still runs.
        let _ = std::fs::write(note, format!("{group} {} {pr}", started.timestamp()));
    }
    // Only where the gate's end is seen: a runner that is dropped or killed leaves the note.
    let ended = || {
        if let Some(note) = note {
            let _ = std::fs::write(note, "");
        }
    };
    let (mut out, mut err) = (
        child.stdout.take().context("stdout")?,
        child.stderr.take().context("stderr")?,
    );
    let pipes = [pipe_name(&out), pipe_name(&err)];
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let ran = {
        let mut read = std::pin::pin!(async {
            tokio::join!(out.read_to_end(&mut o), err.read_to_end(&mut e))
        });
        tokio::time::timeout(GATE_MAX, async {
            tokio::select! {
                _ = &mut read => Ok::<_, std::io::Error>((child.wait().await?, true)),
                status = child.wait() => {
                    let status = status?;
                    Ok((status, tokio::time::timeout(drain(), &mut read).await.is_ok()))
                }
            }
        })
        .await
    };
    // kill(-g, 0) probes first: a leader that died cleanly — with its whole group — does not
    // lend its pgid a SIGKILL a reuser could catch.
    let kill_group = || {
        if let Some(g) = pgid
            // lint-allow(proof): signal 0, to the group of the child started here
            && unsafe { libc::kill(-(g as i32), 0) } == 0
        {
            // SAFETY: killpg only sends a signal.
            // lint-allow(proof): the group of the child started here, still with a member
            unsafe { libc::killpg(g as libc::pid_t, libc::SIGKILL) };
        }
    };
    let Ok(ran) = ran else {
        kill_group();
        ended();
        bail!("#{pr}: {what} timed out (60 min); its process group was killed");
    };
    let (status, drained) = ran.with_context(|| what.to_string())?;
    if !drained {
        // Named before the kill, while they are still there.
        let holders = pipe_holders(&pipes);
        let ours = holders.iter().any(|&(pid, _)| {
            // SAFETY: getpgid only reads.
            pgid.is_some_and(|g| unsafe { libc::getpgid(pid as libc::pid_t) } == g as i32)
        });
        if ours {
            kill_group();
        }
        let who = if holders.is_empty() {
            "a process".to_string()
        } else {
            let named: Vec<String> = holders
                .iter()
                .map(|(pid, args)| format!("{pid} ({args})"))
                .collect();
            named.join(", ")
        };
        say(format!(
            "#{pr}: {what} ended, but {who} still held its output after {} s; {}",
            drain().as_secs(),
            if ours {
                "its process group was killed"
            } else {
                "nothing was killed"
            }
        ));
    }
    ended();
    Ok(std::process::Output {
        status,
        stdout: o,
        stderr: e,
    })
}

/// How long a command's output is read once the command itself has ended.
const DRAIN: Duration = Duration::from_secs(5);
// A test that sits this wait out shortens it, for its own thread only: every other test waits
// as the product does, so a slow machine misses no answer (#1563).
#[cfg(test)]
thread_local!(pub(crate) static SHORT_DRAIN: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) });
fn drain() -> Duration {
    #[cfg(test)]
    if let Some(short) = SHORT_DRAIN.get() {
        return short;
    }
    DRAIN
}

/// The `pipe:[inode]` `/proc` calls the pipe behind `end`; `None` where there is no `/proc`.
fn pipe_name(end: &impl std::os::fd::AsRawFd) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/self/fd/{}", end.as_raw_fd())).ok()
}

/// Every other process that holds one of `pipes`, with its command line.
fn pipe_holders(pipes: &[Option<PathBuf>]) -> Vec<(u32, String)> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|p| p.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != std::process::id())
        .filter(|pid| {
            std::fs::read_dir(format!("/proc/{pid}/fd"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|fd| std::fs::read_link(fd.path()).ok())
                .any(|to| pipes.iter().any(|p| p.as_ref() == Some(&to)))
        })
        .map(|pid| {
            let args = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let args = String::from_utf8_lossy(&args).replace('\0', " ");
            (pid, args.trim().to_string())
        })
        .collect()
}

/// [`Ask::tick`] of a merge: 1 s, or the shorter one a test sets, so that it need not sit through
/// the reads of a preview that stays wrong, or of a reviewer that has not answered.
pub(crate) fn tick() -> Duration {
    let set = std::env::var("AGENT_FLEET_TEST_TICK_MS").ok();
    let set = set.and_then(|ms| ms.parse().ok());
    set.map_or(Duration::from_secs(1), Duration::from_millis)
}

/// How far a gate got: what holds it back, or that it has started.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GateStep {
    Waits(crate::event::MergeWait),
    Starts,
}

/// `GATE_LOCK` in the turn of `place`, with `on` told each second whose gate holds it while another's does. Its holder
/// writes `<pr> <pid>` into the file and takes it out when it lets go.
async fn gate_lock(
    lock: &Path,
    pr: u64,
    place: &Place,
    say: &(dyn Fn(String) + Sync),
    on: &(dyn Fn(GateStep) + Sync),
) -> Result<Holding> {
    let stands = AtomicU32::new(0);
    let locked = line::take(lock, pr, place, GATE_MAX, say, &stands);
    tokio::pin!(locked);
    let mut every = tokio::time::interval(Duration::from_secs(1));
    let held = loop {
        tokio::select! {
            biased;
            held = &mut locked => break held?,
            _ = every.tick() => {
                let why = in_line(holder(lock), stands.load(Ordering::Relaxed), place.at());
                on(GateStep::Waits(why));
            }
        }
    };
    // A note only: a lock no one can name is still a lock.
    let _ = std::fs::write(lock, format!("{pr} {}", std::process::id()));
    Ok(Holding {
        lock: lock.to_path_buf(),
        _held: held,
    })
}

/// `why` with the place in the line of a merge asked for at `since`; `place` 0 is not known.
/// Only a wait behind the gate of a named PR has one (#2979).
fn in_line(
    why: crate::event::MergeWait,
    place: u32,
    since: DateTime<Utc>,
) -> crate::event::MergeWait {
    use crate::event::MergeWait;
    match why {
        MergeWait::Gate { pr, .. } if place > 0 => MergeWait::Gate {
            pr,
            place: Some(place),
            since: Some(since),
        },
        why => why,
    }
}

/// A held `GATE_LOCK`.
struct Holding {
    lock: PathBuf,
    _held: crate::lock::Held,
}

impl Drop for Holding {
    fn drop(&mut self) {
        // While still held, so it is never the next holder's note that goes.
        let _ = std::fs::write(&self.lock, "");
    }
}

/// Whose gate holds `lock`. A note whose writer is gone names nobody: a gate of an older binary
/// writes none, and would otherwise be taken for the one that last did.
fn holder(lock: &Path) -> crate::event::MergeWait {
    let note = std::fs::read_to_string(lock).unwrap_or_default();
    let mut words = note.split_whitespace();
    let pr = words.next().and_then(|w| w.parse().ok());
    let pid = words.next().and_then(|w| w.parse().ok());
    match (pr, pid.and_then(crate::scan::started_of)) {
        (Some(pr), Some(_)) => crate::event::MergeWait::gate(pr),
        _ => crate::event::MergeWait::Other {
            text: "another merge gate runs first".into(),
        },
    }
}

/// The repository's gate, `<base tree>/<gate> <head>`. A checkout already on the base branch is
/// proven and used in place; any other checkout only lends its git objects to a detached
/// worktree of the base, so neither its branch nor its local edits can judge the PR.
/// `stack`: `head` is a batch's stack of these `<pr>:<head>`. Ok is the end of its output and
/// the base commit it ran against.
async fn run_gate(
    a: &Ask<'_>,
    gate: &str,
    base: &str,
    head: &str,
    stack: Option<&str>,
    say: &(dyn Fn(String) + Sync),
    on: &(dyn Fn(GateStep) + Sync),
) -> Result<(String, String)> {
    let checkout = (a.checkout)()?;
    let checkout = checkout
        .canonicalize()
        .with_context(|| format!("canonicalize {}", checkout.display()))?;
    // One gate at a time per repository on this machine, the checkout read only once it is
    // held: gates share the checkout, and one that moved it would otherwise hand this one a
    // tree (and a gate script) nobody checked.
    let common = git(
        &checkout,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    .map_err(|e| anyhow!("git rev-parse in {}: {e}", checkout.display()))?;
    let lock = PathBuf::from(&common).join(GATE_LOCK);
    let _held = gate_lock(&lock, a.pr, &a.place, say, on).await?;
    let note = PathBuf::from(&common).join(GATE_NOTE);
    if let Some((group, other)) = ownerless(&note) {
        bail!(
            "#{}: the gate of #{other} still runs though its merge is gone (process group {group}, noted in {}): wait for it, or end its processes with `agent-fleet kill <pid>`",
            a.pr,
            note.display()
        );
    }
    // Looked at only once `GATE_LOCK` is held: a host that takes it after this look sees this
    // gate running. Returning gives `GATE_LOCK` back.
    let update = PathBuf::from(common).join(UPDATE_LOCK);
    if crate::lock::is_held(&update) {
        return Err(UpdateFirst(update).into());
    }
    on(GateStep::Starts);
    let (tree, at) = gate_tree(&checkout, base, gate)
        .await
        .map_err(|e| e.context(format!("#{}: refused", a.pr)))?;
    for left in left_trees(&update.with_file_name(GATE_LEFT)) {
        say(format!(
            "#{}: an earlier gate's base worktree {} still cannot be removed",
            a.pr,
            left.display()
        ));
    }
    let gate_root = tree.0.clone();
    let script = gate_root.join(gate);
    if !script.is_file() {
        let missing = format!(
            "#{}: the merge gate {gate} is not in {}",
            a.pr,
            gate_root.display()
        );
        if let Err(c) = tree.cleanup(&checkout).await {
            bail!("{missing}; base worktree cleanup: {c}");
        }
        bail!(missing);
    }
    say(format!(
        "#{}: merge gate {gate} at {head} (in {}, at {at})",
        a.pr,
        gate_root.display()
    ));
    let merge_pr = format!("{}#{}", a.repo, a.pr);
    // The fetched base tip, not the tree's HEAD: a checkout on the base branch may lag it.
    let mut ran_on = String::new();
    let out = match git(
        &checkout,
        &["rev-parse", &format!("refs/remotes/origin/{base}")],
    )
    .await
    {
        Ok(base_sha) => {
            ran_on.clone_from(&base_sha);
            gate_output(
                &script,
                &gate_root,
                gate,
                head,
                &base_sha,
                &merge_pr,
                a.allow_pin_rewind,
                stack,
                a.pr,
                say,
                &note,
                crate::limits::gate().as_ref(),
            )
            .await
        }
        Err(e) => Err(anyhow!("git rev-parse origin/{base}: {e}")),
    };
    let cleanup = tree.cleanup(&checkout).await;
    // A gate's verdict stands whatever became of its tree.
    let (out, left) = match (out, cleanup) {
        (Err(gate), Err(c)) => bail!("{gate:#}; base worktree cleanup: {c}"),
        (Err(gate), Ok(())) => return Err(gate),
        (Ok(out), cleanup) => (out, cleanup.err()),
    };
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let said = crate::cmdline::tail(said.trim());
    // The gate's own last `MERGE GATE:` line names the failing step. `said` goes to the
    // terminal only; the bail is what reaches `merge.result`, and the implementer's CHANGES (#454).
    let step = said
        .lines()
        .rev()
        .find(|l| l.starts_with("MERGE GATE:"))
        .map(|l| format!(": {l}"))
        .unwrap_or_default();
    if !said.is_empty() {
        say(said.clone());
    }
    if !out.status.success() {
        let left = left.map(|c| format!("; base worktree cleanup: {c}"));
        bail!(
            "#{}: MERGE GATE FAILED ({}){step}{}",
            a.pr,
            out.status,
            left.unwrap_or_default()
        );
    }
    if let Some(c) = left {
        say(format!(
            "#{}: the merge gate passed, and its base worktree {} is left: {c}; a later gate removes it",
            a.pr,
            gate_root.display()
        ));
    }
    Ok((said, ran_on))
}

/// The gate of one `agent-fleet job-run` (#1412): Ok is the base commit it ran against.
pub(crate) async fn gate_job(
    s: &crate::job::Spec,
    on: &(dyn Fn(GateStep) + Sync),
) -> Result<String> {
    let gh = crate::forge::program();
    let checkout = || Ok(s.checkout.clone());
    let ask = Ask {
        gh: &gh,
        repo: &s.repo,
        pr: s.pr,
        sha: &s.head,
        allow_pin_rewind: s.allow_pin_rewind.as_deref(),
        skip_review: None,
        caller: None,
        hub: None,
        hub_now: None,
        machine: &Config::default(),
        checkout: &checkout,
        tick: Duration::from_secs(1),
        gh_limit: crate::forge::LIMIT,
        // None from a host of an older binary.
        place: Place::asked(s.asked.unwrap_or_else(Utc::now), &s.request),
    };
    // Not `println!`: a job goes on when its log cannot be written (#2272).
    let say = |l| {
        let _ = std::io::Write::write_fmt(&mut std::io::stdout(), format_args!("{l}\n"));
    };
    run_gate(&ask, &s.gate, &s.base, &s.head, None, &say, on)
        .await
        .map(|(_, ran_on)| ran_on)
}

/// Where the host runs a gate apart from itself: its data dir and the request it serves.
pub(crate) struct Detach<'a> {
    pub host: &'a crate::host::Host,
    pub request: &'a str,
    /// Told how far the gate got, again and again while it waits.
    pub on: &'a (dyn Fn(GateStep) + Sync),
}

impl Detach<'_> {
    async fn run_gate(
        &self,
        a: &Ask<'_>,
        gate: &str,
        base: &str,
        head: &str,
        say: &(dyn Fn(String) + Sync),
    ) -> Result<()> {
        let checkout = (a.checkout)()?;
        let checkout = checkout
            .canonicalize()
            .with_context(|| format!("canonicalize {}", checkout.display()))?;
        let survives = crate::job::can_survive().await;
        let spec = crate::job::Spec {
            request: self.request.to_string(),
            checkout,
            repo: a.repo.to_string(),
            pr: a.pr,
            base: base.to_string(),
            gate: gate.to_string(),
            head: head.to_string(),
            allow_pin_rewind: a.allow_pin_rewind.map(str::to_string),
            asked: Some(a.place.at()),
            survives,
            joined: Vec::new(),
            begun: None,
        };
        // A kept result was proved against the base of then (#2852): a host that stopped before
        // the merge may come back hours later. Where the base's tree moved since, or nothing
        // names it, the gate runs again. A server's gate runs on its merge commit, which holds
        // the base's tip and so names another job once the base moves.
        while crate::forge::remote_of(a.repo).is_none()
            && let Some(ran_on) = crate::job::kept_green(&self.host.cfg.data_dir, &spec)
            && let Err(why) = still_covers(a, base, head, &spec.checkout, ran_on.as_deref()).await
        {
            say(format!(
                "#{}: the gate's kept result does not cover {base} as it is now ({why:#}): the gate runs again",
                a.pr
            ));
            // Its answer keeps only the end of what was said, and comes when all is over.
            eprintln!("{}", not_taken(a, head, ran_on.as_deref(), &why));
            crate::job::forget(&self.host.cfg.data_dir, &spec, ran_on.as_deref()).await?;
        }
        // The same label `serve` guards this merge with.
        let _parked = survives.then(|| self.host.park(merge_work(a.repo, a.pr)));
        let update = update_lock(&spec.checkout).await?;
        // Asked only for a new job: a running one is followed over a due update.
        let start = |dir: &Path| {
            if crate::lock::is_held(&update) {
                return Err(UpdateFirst(update.clone()).into());
            }
            crate::job::start(dir, survives)
        };
        crate::job::run(
            &self.host.cfg.data_dir,
            &spec,
            &start,
            say,
            self.on,
            Duration::from_secs(1),
        )
        .await
    }
}

/// The host's log line for a kept result that does not count: only the outermost words of `why`,
/// as what git said under them can hold a path or an address.
fn not_taken(a: &Ask<'_>, head: &str, ran_on: Option<&str>, why: &anyhow::Error) -> String {
    format!(
        "agent-fleet host: {}: the gate's kept result is not taken: {why} (head {}, the gate ran on base {})",
        merge_work(a.repo, a.pr),
        sha8(head),
        ran_on.map_or("unknown", sha8)
    )
}

/// Whether a gate that ran `head` against `ran_on` still covers its merge into `base`, by the
/// question a batch asks. A result that names no base covers nothing, and neither does one whose
/// base or head cannot be fetched now. The outermost words of an Err go to the host's log.
async fn still_covers(
    a: &Ask<'_>,
    base: &str,
    head: &str,
    checkout: &Path,
    ran_on: Option<&str>,
) -> Result<()> {
    let ran_on = ran_on.context("it names no base commit")?;
    // First, as the gate may have fetched the head elsewhere (#3019).
    let tip = stack::fetch(checkout, base, &[a.pr])
        .await
        .context("the base and the head could not be fetched")?;
    git(checkout, &["cat-file", "-e", &format!("{head}^{{commit}}")])
        .await
        .map_err(|e| anyhow!("{head} is not in {}: {e}", checkout.display()))
        .context("the head is not in the checkout")?;
    // The very commits the gate ran: nothing to merge and compare.
    if tip == ran_on {
        return Ok(());
    }
    stack::Covered::of_gate(checkout, ran_on, head)
        .await
        .context("the base moved, and git could not say what the gate ran")?
        .holds(a, base, head)
        .await
        .context("the base moved, and the merge is not proven to be what the gate ran")
}

/// The lock a batch's runner holds in its checkout's git common dir for as long as it lives.
const BATCH_LOCK: &str = "agent-fleet-batch.lock";

/// Beside `GATE_LOCK`: the process group of the gate that runs, `<pgid> <leader's start> <pr>`,
/// taken out when it ends. The lock is its runner's and goes free with it; a gate is in a group
/// of its own and runs on.
const GATE_NOTE: &str = "agent-fleet-merge.group";

/// The group and PR of a noted gate that still runs. Asked while `GATE_LOCK` is held, so its
/// runner is gone. A group with members keeps its number from being handed out, so only a
/// leader that lives but started at another time is a stranger's.
fn ownerless(note: &Path) -> Option<(u32, u64)> {
    let note = std::fs::read_to_string(note).ok()?;
    let mut words = note.split_whitespace();
    let group: u32 = words.next()?.parse().ok()?;
    let started: i64 = words.next()?.parse().ok()?;
    let pr = words.next()?.parse().ok()?;
    let reused =
        crate::platform::started(group).is_some_and(|t| (t.timestamp() - started).abs() > 2);
    // lint-allow(proof): signal 0 only asks whether the group has a member
    let lives = group > 1 && unsafe { libc::kill(-(group as i32), 0) } == 0;
    (lives && !reused).then_some((group, pr))
}

/// A gate not started because a host holds `UPDATE_LOCK` at this path.
#[derive(Debug)]
pub struct UpdateFirst(pub(crate) PathBuf);

impl std::fmt::Display for UpdateFirst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a self-update of this host goes before the next merge gate; waiting for it")
    }
}

impl std::error::Error for UpdateFirst {}

impl UpdateFirst {
    /// Returns once no host holds the lock; the caller runs its merge again.
    pub(crate) async fn wait(&self) {
        while crate::lock::is_held(&self.0) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

/// How long a gate may run, and wait for another gate on this machine.
pub(crate) const GATE_MAX: Duration = Duration::from_secs(60 * 60);

/// While `base` is red only its fix merges (#1433), and a PR that the red workflows cannot
/// concern (#2254, `red_main::holding`); CI that cannot be read proves nothing.
/// Asked only for a repository with a `[merge] gate`: there a merge goes ahead on the gate and
/// CI it did not wait for runs on the base after.
async fn main_gate(
    a: &Ask<'_>,
    base: &str,
    head: &str,
    // The jobs of ended runs, shared by the looks of a merge and by the merges of a batch.
    cache: &crate::red_main::Cache,
    // What was said of a red that lets it past: asked twice in a run, said once.
    told: &mut std::collections::BTreeSet<String>,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let n = a.pr;
    let ci = crate::red_main::read(a.gh, a.repo, base, cache)
        .await
        .with_context(|| format!("#{n}: cannot tell whether {base} is red"))?;
    for note in &ci.unread {
        say(format!("#{n}: CI of {base}: {note}"));
    }
    for lifted in &ci.lifted {
        say(format!("#{n}: {base}: {}", lifted.says()));
    }
    let reds = ci.red;
    if reds.is_empty() {
        return Ok(());
    }
    let (holds, past) = crate::red_main::holding(a.gh, a.repo, base, head, &reds).await;
    for line in past {
        if told.insert(line.clone()) {
            say(format!("#{n}: {line}"));
        }
    }
    let Some(red) = holds.first() else {
        return Ok(());
    };
    let body = crate::forge::pr_body(a.via(), a.repo, n)
        .await
        .with_context(|| format!("#{n}: {base} is red and the PR body is unreadable"))?;
    if crate::red_main::fix_named(&body, &reds) {
        say(format!("#{n}: {base} is red; merging as its fix"));
        return Ok(());
    }
    bail!(
        "#{n}: {base} is red: {}; only its fix merges, or a PR its paths cannot reach: add a line `Fixes-main: {}` to the fix's body, or, for a flake, `gh run rerun {} --failed -R {}`{}",
        red.says(),
        short(&red.failed[0]),
        red.run,
        a.repo,
        red.awaits()
    )
}

/// Why the machine-wide gate alone merges nothing in a repository that had no gate (#2823).
pub(crate) const NO_PROOF_BY_AN_INHERITED_GATE: &str = "no required checks, and the [merge] gate \
    is only the machine-wide one: nothing proves the head. To merge by the gate alone, write `gate` \
    into [merge.repos.\"owner/repo\"] of the machine's fleet.toml, or into [merge] of the \
    repository's";

/// The required checks, waited on while they run. All that `base` requires must be listed:
/// GitHub lists a check once its job exists, and one that needs other jobs comes late.
///
/// `merge`: whether a `[merge] gate` of the repository's own already proved the merge result, so a repository with no required
/// checks merges on the gate alone; without a gate, none refuses.
///
/// `pushed`: this run just pushed the head (#1459). Its checks take a moment to appear and run
/// from the start, so none yet is waited on and they get longer.
async fn required_checks(
    a: &Ask<'_>,
    base: &str,
    merge: &Config,
    pushed: bool,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    // Checks re-run because they were cancelled before any step ran (once each per merge), and
    // the jobs re-run: a poll still showing one of those jobs is the old attempt, not news.
    let mut rerun = Rerun::default();
    let polls = if pushed { PUSHED_POLLS } else { 27 };
    // Read once, and only when all that is listed passed.
    let mut required = None;
    let mut unlisted: Vec<String> = Vec::new();
    for poll in 0..polls {
        let out = match crate::forge::required_checks(a.via(), a.repo, a.pr).await {
            Ok(out) => out,
            // A repository with no checks at all: gh exits 1, empty stdout, and says so on stderr.
            Err(e)
                if {
                    let e = format!("{e:#}");
                    e.contains("no checks reported") || e.contains("no required checks reported")
                } =>
            {
                "[]".to_string()
            }
            Err(e) => bail!(
                "#{}: the required checks are unreadable ({e:#}); nothing proves the head",
                a.pr
            ),
        };
        let v: Value = serde_json::from_str(&out).context("gh pr checks: bad JSON")?;
        let mut passed = false;
        match checks(&v) {
            Ok(None) => passed = true,
            Ok(Some(_)) => {}
            Err(f) if f.is_empty() && pushed && poll < 9 => {}
            Err(f) if f.is_empty() && merge.gate_proves() => passed = true,
            Err(f) if f.is_empty() && merge.gate_inherited => {
                bail!("#{}: {NO_PROOF_BY_AN_INHERITED_GATE}", a.pr)
            }
            Err(f) if f.is_empty() => bail!(
                "#{}: no [merge] gate and no required checks: nothing proves the head",
                a.pr
            ),
            Err(f) => match rerun.plan(&v) {
                Plan::Refuse => bail!("#{}: REQUIRED CHECK FAILED: {}", a.pr, f.join(", ")),
                Plan::Wait => {}
                Plan::Rerun(jobs) => {
                    if !rerun_unrun(a, jobs, &mut rerun, say).await? {
                        bail!("#{}: REQUIRED CHECK FAILED: {}", a.pr, f.join(", "))
                    }
                }
            },
        }
        if passed {
            if required.is_none() {
                let names = crate::red_main::required_names(a.gh, a.repo, base).await;
                required =
                    Some(names.with_context(|| {
                        format!("#{}: what {base} requires is unreadable", a.pr)
                    })?);
            }
            let listed = |name: &str| {
                let all = v.as_array().into_iter().flatten();
                all.into_iter().any(|c| c["name"] == name)
            };
            unlisted = required
                .iter()
                .flatten()
                .filter(|n| !listed(n))
                .cloned()
                .collect();
            if unlisted.is_empty() {
                return Ok(());
            }
        }
        tokio::time::sleep(a.tick * 20).await;
    }
    let never = if unlisted.is_empty() {
        String::new()
    } else {
        format!(" (never listed: {})", unlisted.join(", "))
    };
    bail!(
        "#{}: required checks still running after {} min{never}",
        a.pr,
        polls / 3
    )
}

/// The 20 s polls of the checks of a head this run pushed: 30 min.
const PUSHED_POLLS: u32 = 90;

/// What `required_checks` re-ran, per merge (#320).
#[derive(Default)]
struct Rerun {
    names: std::collections::HashSet<String>,
    jobs: std::collections::HashSet<String>,
}

/// What to do about required checks that did not pass.
#[derive(Debug, PartialEq)]
enum Plan {
    Refuse,
    /// A re-run is not visible yet, or other checks still run (a job cannot be re-run while
    /// its run goes on): poll again.
    Wait,
    /// Each `(check, job)` was cancelled and not re-run yet: read its job, then maybe re-run.
    Rerun(Vec<(String, String)>),
}

impl Rerun {
    /// Judged per failing entry, not per name: two checks may share one.
    fn plan(&self, v: &Value) -> Plan {
        let all = v.as_array().map(Vec::as_slice).unwrap_or_default();
        let mut fresh = Vec::new();
        let mut stale = false;
        for c in all {
            let bucket = c["bucket"].as_str().unwrap_or_default();
            if matches!(bucket, "pass" | "skipping" | "pending") {
                continue;
            }
            let name = c["name"].as_str().unwrap_or("?").to_string();
            let Some(job) = c["link"].as_str().and_then(job_of).map(str::to_string) else {
                return Plan::Refuse;
            };
            if bucket != "cancel" {
                return Plan::Refuse;
            }
            if self.jobs.contains(&job) {
                stale = true;
            } else if self.names.contains(&name) {
                // Cancelled again after its re-run.
                return Plan::Refuse;
            } else {
                fresh.push((name, job));
            }
        }
        let pending = all.iter().any(|c| c["bucket"] == "pending");
        if stale || pending || fresh.is_empty() {
            Plan::Wait
        } else {
            Plan::Rerun(fresh)
        }
    }
}

/// When every job in `jobs` was cancelled before any step of its own ran, re-runs each once
/// and says so: true. One that ran, or whose job cannot be read, keeps the refusal: false.
/// Branch protection counts a cancelled check as failed, so a re-run is the only way it can
/// stop blocking without `--admin` (#320).
async fn rerun_unrun(
    a: &Ask<'_>,
    jobs: Vec<(String, String)>,
    rerun: &mut Rerun,
    say: &(dyn Fn(String) + Sync),
) -> Result<bool> {
    for (_, job) in &jobs {
        let read = crate::forge::job(a.via(), a.repo, job).await;
        let ran = read
            .ok()
            .and_then(|o| serde_json::from_str::<Value>(&o).ok())
            .is_none_or(|j| !never_ran(&j));
        if ran {
            return Ok(false);
        }
    }
    for (name, job) in jobs {
        crate::forge::rerun_job(a.via(), a.repo, &job)
            .await
            .with_context(|| format!("#{}: re-run the job of {name}", a.pr))?;
        say(format!(
            "#{}: required check {name} was cancelled before any step ran: re-running its job once",
            a.pr
        ));
        rerun.names.insert(name);
        rerun.jobs.insert(job);
    }
    Ok(true)
}

/// Post the `--skip-review` reason on the PR. This is part of the override's audit trail, so a
/// failure refuses the merge rather than silently losing it.
async fn post_skip_review(a: &Ask<'_>, sha: &str, reason: &str) -> Result<()> {
    let body = format!(
        "agent-fleet merge: review at {} skipped: {}",
        sha8(sha),
        reason
    );
    crate::forge::post_comment(a.via(), a.repo, a.pr, &body)
        .await
        .with_context(|| format!("#{}: could not post the skip-review reason", a.pr))?;
    Ok(())
}

/// Whether `sha` is the PR's head on GitHub right now. Err: why the head could not be read.
pub async fn is_live_head(gh_bin: &str, repo: &str, pr: u64, sha: &str) -> Result<bool, String> {
    let head = live_head(gh_bin, repo, pr).await?;
    Ok(head.eq_ignore_ascii_case(sha))
}

/// The PR's head sha on GitHub right now. Err: why it could not be read.
pub async fn live_head(gh_bin: &str, repo: &str, pr: u64) -> Result<String, String> {
    // Well inside the client's 10 s write timeout.
    match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::forge::head_sha(forge_of(gh_bin), repo, pr),
    )
    .await
    {
        Ok(Ok(head)) if !head.trim().is_empty() => Ok(head.trim().to_string()),
        Ok(Ok(_)) => Err("gh answered no head sha".into()),
        Ok(Err(e)) => Err(format!("{e:#}")),
        Err(_) => Err("gh pr view timed out".into()),
    }
}

/// Post the `VERDICT:` trail comment `agent-fleet verdict` leaves on the PR. It proves nothing —
/// the gate reads the `review.verdict` event — so it names its writer for the humans reading it.
/// The `VERDICT:` line stays last, as readers that still scan comments expect it.
pub async fn post_verdict(
    gh_bin: &str,
    repo: &str,
    pr: u64,
    v: crate::event::Verdict,
    sha: &str,
    by: &str,
) -> Result<()> {
    let v = match v {
        crate::event::Verdict::Ready => "READY",
        crate::event::Verdict::Changes => "CHANGES",
    };
    let body = format!("by {by}\n\nVERDICT: {v} {sha}");
    crate::forge::post_comment(forge_of(gh_bin), repo, pr, &body)
        .await
        .with_context(|| format!("#{pr}: could not post the verdict comment"))?;
    Ok(())
}

/// A refusal that says something of this one pull request and nothing of the others: a batch goes
/// on without it (`refuses_one`).
#[derive(Debug)]
struct OfThisPr(String);

impl std::fmt::Display for OfThisPr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OfThisPr {}

/// Whether `e` is about its one pull request: its verdict, a reviewer who still reads it, or a
/// STOP or HOLD of it alone.
fn refuses_one(e: &anyhow::Error) -> bool {
    e.is::<OfThisPr>() || e.is::<StillRead>()
}

/// A merge that waits for reviewers asked at the READY's sha who have not answered (#2830).
#[derive(Debug)]
pub struct StillRead {
    pr: u64,
    /// The READY's sha.
    sha: String,
    reading: Vec<Reading>,
    /// Before the gate the caller waits (`wait`) and runs its merge again. After it, false: a
    /// refusal.
    waits: bool,
}

impl StillRead {
    /// Whether the caller waits, not refuses.
    pub(crate) fn waits(&self) -> bool {
        self.waits
    }

    /// Whom the merge waits for and until when: the same words until one of them changes.
    fn text(&self) -> String {
        let names = (self.reading.iter())
            .map(|r| match r.starting {
                true => format!("{} (starting)", r.agent),
                false => r.agent.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let until = self.reading.iter().map(|r| r.until).max();
        let until = until.map_or_else(String::new, |t| t.format("%H:%M").to_string());
        let more = match self.reading.iter().any(|r| r.starting) {
            true => format!(
                "; one that starts has {} minutes once it is up",
                REVIEW_WAIT.num_minutes()
            ),
            false => String::new(),
        };
        format!(
            "waits for the review of {names} at {}, until {until} UTC at the latest{more}",
            sha8(&self.sha)
        )
    }

    /// Waits until nobody is waited for any more, or the merge is to be judged anew for another
    /// reason: a verdict that refuses it, a brake, another READY, the end of the pull request.
    /// Returns the hub's state as last read; `tell` gets whom it waits for, each time that changes.
    pub(crate) async fn wait(
        self,
        a: &Ask<'_>,
        tell: &(dyn Fn(String) + Sync),
    ) -> Option<crate::state::State> {
        let mut now = self;
        let mut state = None;
        let mut told = String::new();
        loop {
            let text = now.text();
            if text != told {
                tell(text.clone());
                told = text;
            }
            let left = now.reading.iter().map(|r| r.until).max();
            let left = left.and_then(|t| (t - Utc::now()).to_std().ok());
            let Some(left) = left else {
                return state;
            };
            tokio::time::sleep(left.min(a.tick * 60)).await;
            let fresh = match &a.hub_now {
                Some(f) => f().await,
                None => None,
            };
            // A hub that does not answer changes nothing: the times already read still end it.
            let Some(fresh) = fresh else {
                continue;
            };
            let head = a.sha.to_string();
            let next = still_read(a, &head, &fresh, &|_| {});
            let anew = verdict(a.repo, a.pr, Some(&fresh)).is_err()
                || brake(a, Some(&fresh)).is_err()
                || (next.as_ref()).is_none_or(|n| !n.sha.eq_ignore_ascii_case(&now.sha));
            state = Some(fresh);
            match next {
                Some(next) if !anew => now = next,
                _ => return state,
            }
        }
    }
}

impl std::fmt::Display for StillRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}: {}", self.pr, self.text())?;
        match self.waits {
            true => Ok(()),
            false => f.write_str(
                "; asked while the merge was checked, so nothing merged: ask again, or use --skip-review <reason>",
            ),
        }
    }
}

impl std::error::Error for StillRead {}

/// A `StillRead` after the gate waits no more.
fn after_gate(e: anyhow::Error) -> anyhow::Error {
    match e.downcast::<StillRead>() {
        Ok(read) => StillRead {
            waits: false,
            ..read
        }
        .into(),
        Err(e) => e,
    }
}

/// Who is still to be waited for before `head` merges; `say` names each one whose time is over.
/// Never who asks for the merge, nor whose READY verdict it rests on: they have said yes.
fn still_read(
    a: &Ask<'_>,
    head: &str,
    state: &crate::state::State,
    say: &(dyn Fn(String) + Sync),
) -> Option<StillRead> {
    let now = Utc::now();
    let (sha, reading) = state.reviewing(a.repo, a.pr, head, now)?;
    let by = verdict(a.repo, a.pr, Some(state)).ok().map(|(_, by)| by);
    let (reading, over): (Vec<_>, Vec<_>) = reading
        .into_iter()
        .filter(|r| a.caller != Some(r.agent.as_str()) && by != Some(r.agent.as_str()))
        .partition(|r| r.until > now);
    for r in over {
        say(format!(
            "#{}: not waited any longer for the review of {} at {}: its time ended at {} UTC",
            a.pr,
            r.agent,
            sha8(&sha),
            r.until.format("%H:%M")
        ));
    }
    (!reading.is_empty()).then_some(StillRead {
        pr: a.pr,
        sha,
        reading,
        waits: true,
    })
}

/// `run`'s refusal when the PR's lifecycle already ended — `CLOSED`, or `MERGED` at another
/// head — so there is nothing to merge. The caller writes `merge.done` for it (`done`),
/// spending the PR's kept verdict and implementer binding.
#[derive(Debug)]
pub struct NotOpen {
    pub pr: u64,
    pub state: String,
    /// What was merged, of a `MERGED` one.
    pub merged: Option<Merged>,
}

impl NotOpen {
    /// `Merged::seen` of a merged one.
    pub(crate) fn seen(&self, repo: &str) -> Option<crate::event::PrState> {
        self.merged.as_ref()?.seen(repo, self.pr)
    }

    /// The `merge.done` of this end: of a merged PR at its own head, else of a close.
    pub(crate) fn done(&self, repo: &str, asked: &str) -> crate::event::MergeDone {
        match &self.merged {
            Some(m) => done(repo, self.pr, m.clone(), None),
            None => crate::event::MergeDone {
                repo: repo.into(),
                pr: self.pr,
                sha: asked.into(),
                commit: None,
                skip_review: None,
            },
        }
    }
}

impl std::fmt::Display for NotOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{} is {}, not open", self.pr, self.state)
    }
}

impl std::error::Error for NotOpen {}

/// What `admit` proved of an open PR.
struct Admitted {
    head: String,
    cfg: BaseConfig,
    /// The base merges between the READY and the head, proven once.
    proven: HashSet<String>,
}

/// Whether `text` names a number (`#12`, `#pr12`) that is not `pr`.
fn names_another(text: &str, pr: u64) -> bool {
    text.split('#').skip(1).any(|rest| {
        let rest = rest.strip_prefix("pr").unwrap_or(rest);
        let end = rest.find(|c: char| !c.is_ascii_digit());
        rest[..end.unwrap_or(rest.len())]
            .parse::<u64>()
            .is_ok_and(|n| n != pr)
    })
}

/// An unread STOP or HOLD to the caller about this PR.
fn brake(a: &Ask<'_>, state: Option<&crate::state::State>) -> Result<()> {
    if let (Some(s), Some(me)) = (state, a.caller)
        && let Some((id, m)) = s.unread_brake(a.repo, a.pr, me)
    {
        let why = format!(
            "#{}: an unread {} from {} stops this merge ({id}): `agent-fleet read` it, then retry",
            a.pr, m.kind, m.from
        );
        // One that names another pull request too is not about this one alone.
        if names_another(&m.text, a.pr) {
            bail!("{why}");
        }
        return Err(OfThisPr(why).into());
    }
    Ok(())
}

/// The state right before a merge goes out (#2714). `hub` is as old as the gate took, so it
/// never stands in: a merge with a hub and no way to read it again is refused.
async fn last_state(a: &Ask<'_>) -> Result<Option<crate::state::State>> {
    let fresh = match &a.hub_now {
        Some(f) => f().await,
        None if a.hub.is_none() => return Ok(None),
        None => None,
    };
    fresh.map(Some).ok_or_else(|| {
        anyhow!(
            "#{}: no fresh state right before the merge, so a STOP would not show: run it again",
            a.pr
        )
    })
}

/// Every rule of one PR that needs no gate: the head asked for, no brake, the verdict, the
/// review due and the pins.
async fn admit(a: &Ask<'_>, pr: &Pr, say: &(dyn Fn(String) + Sync)) -> Result<Admitted> {
    let n = a.pr;
    head_matches(&pr.head, a.sha).map_err(|e| anyhow!("#{n}: {e}"))?;
    brake(a, a.hub)?;
    let head = pr.head.clone();
    let mut cfg = base_config(a.gh, a.repo, &pr.base, a.machine).await?;
    // The worker's repository defines the worker and reviewer profiles `review::want` reads;
    // one that cannot be read counts as not loaded, so the gate refuses it as misplaced.
    if let Some(open) = a.hub.and_then(|s| s.open_pr(a.repo, a.pr))
        && let Some(ready) = &open.ready
        && let Some(wr) = a.hub.map(|s| worker_repo_of(s, a.repo, ready))
        && !wr.eq_ignore_ascii_case(a.repo)
    {
        match fleet_toml(a.gh, &wr, "").await {
            Ok(Some(src)) => match review_config_of(&src) {
                Ok(other) => {
                    cfg.review.others.insert(wr, other.profiles);
                }
                Err(e) => {
                    cfg.review.unreadable.insert(wr, format!("{e:#}"));
                }
            },
            // No file: the worker's repository has no routing of its own, as before.
            Ok(None) => {
                let own = cfg.review.profiles.clone();
                cfg.review.others.insert(wr, own);
            }
            Err(e) => {
                cfg.review.unreadable.insert(wr, format!("{e:#}"));
            }
        }
    }
    let mut proven = HashSet::new();
    let approved_sha = approved(a, a.hub, &pr.base, &head, &mut proven, say).await?;
    review_gate(a, &approved_sha, &head, a.hub, &cfg.review, say).await?;
    labels::hold(a, &head, false, &cfg.merge.label_checks).await?;
    pins(a, &pr.base, say).await?;
    Ok(Admitted { head, cfg, proven })
}

/// Every check, then `gh pr merge`. Err is the refusal, as `agent-fleet merge` prints it.
pub async fn run(a: &Ask<'_>, say: &(dyn Fn(String) + Sync)) -> Result<Merged> {
    run_detaching(a, None, None, say).await
}

/// `run`, with the gate run as a job of its own when `detach` says where (#1412).
pub(crate) async fn run_detaching(
    a: &Ask<'_>,
    detach: Option<&Detach<'_>>,
    covered: Option<&stack::Covered>,
    say: &(dyn Fn(String) + Sync),
) -> Result<Merged> {
    let n = a.pr;
    if let Some(server) = crate::forge::remote_of(a.repo) {
        if covered.is_some() {
            bail!(
                "#{n}: no batch on {}: merge one pull request at a time",
                server.forge()
            );
        }
        return server::run(a, &server, detach, say).await;
    }
    let pr = pr_view(a).await?;
    let title = unseen_title(a, a.hub, &pr);
    // A repeated request (a host restarted before its answer went out) finds its own merge.
    if pr.state == "MERGED" && head_matches(&pr.head, a.sha).is_ok() {
        return Ok(Merged {
            head: pr.head,
            commit: pr.commit,
            already: true,
            title,
        });
    }
    if pr.state != "OPEN" {
        let merged = (pr.state == "MERGED").then_some(Merged {
            head: pr.head,
            commit: pr.commit,
            already: true,
            title,
        });
        return Err(NotOpen {
            pr: n,
            state: pr.state,
            merged,
        }
        .into());
    }
    let Admitted {
        mut head,
        cfg,
        mut proven,
        ..
    } = admit(a, &pr, say).await?;
    // Before the gate, so that a merge nobody may make costs none.
    mode::hold(a, &cfg.merge, a.hub, &pr.base, &head, &mut proven, say).await?;
    let gated = cfg.merge.gate.is_some();
    let mut mergeable = pr.mergeable;
    for _ in 0..5 {
        // A batch works conflicts out here, so GitHub's answer is not waited for.
        if mergeable != "UNKNOWN" || covered.is_some() {
            break;
        }
        tokio::time::sleep(a.tick * 6).await;
        mergeable = pr_view(a).await?.mergeable;
    }
    // A batch never rebuilds here: what it merges was checked against its base, GitHub may still
    // answer for the base as it was before the batch's last merge, and `holds` refuses a conflict.
    let pushed = covered.is_none() && mergeable == "CONFLICTING";
    let mut told = std::collections::BTreeSet::new();
    let ci = covered.map(|c| c.ci.clone()).unwrap_or_default();
    // Early, so that a red base costs no gate and no push. A batch read it for its stack; it is
    // asked here only before a push, and always again right before the merge.
    if gated && (covered.is_none() || pushed) {
        main_gate(a, &pr.base, &head, &ci, &mut told, say).await?;
    }
    if pushed {
        head = rebuild_head(a, &pr.base, &head, say).await?;
        proven.insert(head.clone());
    }
    // The gate adds to the head's required checks and does not replace them (#1051).
    // A batch ran it on the stack; what it covered is proven right before the merge.
    if let Some(g) = &cfg.merge.gate
        && covered.is_none()
    {
        match detach {
            Some(d) => d.run_gate(a, g, &pr.base, &head, say).await,
            None => run_gate(a, g, &pr.base, &head, None, say, &|_| {})
                .await
                .map(drop),
        }
        .map_err(|e| with_retry(e, a, pushed, &head))?;
    }
    required_checks(a, &pr.base, &cfg.merge, pushed, say)
        .await
        .map_err(|e| with_retry(e, a, pushed, &head))?;
    // The head's CI proved the head, not its merge with the base as it is now: two PRs green on
    // their own can break each other (#595). So the base must not have moved past the head.
    // The base can still move between this read and `gh pr merge`; the check narrows the window.
    if cfg.merge.up_to_date {
        let st = crate::forge::compare(a.via(), a.repo, &pr.base, &head)
            .await
            .with_context(|| format!("#{n}: cannot tell whether the head contains {}", pr.base))?;
        if !matches!(st.trim(), "ahead" | "identical") {
            bail!(
                "#{n}: {} moved since the head ({}); update the branch from {} and let its checks run again",
                pr.base,
                st.trim(),
                pr.base
            );
        }
    }
    // Again right before the merge: the gate takes minutes, and a push, a verdict or a fresh
    // READY written meanwhile must still stop it.
    let now = pr_view(a).await?;
    if now.head != head {
        bail!(
            "#{n}: head moved during the gate: {} (approved {head})",
            now.head
        );
    }
    let fresh = match &a.hub_now {
        Some(f) => f().await,
        None => a.hub.cloned(),
    };
    let approved_sha = approved(a, fresh.as_ref(), &pr.base, &head, &mut proven, say).await?;
    review_gate(a, &approved_sha, &head, fresh.as_ref(), &cfg.review, say)
        .await
        .map_err(after_gate)?;
    labels::hold(a, &head, pushed, &cfg.merge.label_checks)
        .await
        .map_err(|e| with_retry(e, a, pushed, &head))?;
    if gated {
        main_gate(a, &pr.base, &head, &ci, &mut told, say).await?;
    }
    if let Some(c) = covered {
        c.holds(a, &pr.base, &head).await?;
    }
    // The mode as the base branch has it now (#2823).
    let latest = mode::again(a, &pr.base, &cfg.merge).await?;
    // The last read before GitHub (#2714): a STOP or HOLD sent while the gate ran, or since,
    // stops the merge, and so does a verdict or a READY that folded since they were judged
    // above (#2852), as the road of an own server does. What was said of them is not repeated.
    let latest_state = last_state(a)
        .await
        .map_err(|e| with_retry(e, a, pushed, &head))?;
    brake(a, latest_state.as_ref()).map_err(|e| with_retry(e, a, pushed, &head))?;
    let approved_sha = approved(
        a,
        latest_state.as_ref(),
        &pr.base,
        &head,
        &mut proven,
        &|_| {},
    )
    .await
    .map_err(|e| with_retry(e, a, pushed, &head))?;
    mode::hold(
        a,
        &latest,
        latest_state.as_ref(),
        &pr.base,
        &head,
        &mut proven,
        say,
    )
    .await
    .map_err(|e| with_retry(e, a, pushed, &head))?;
    review_gate(
        a,
        &approved_sha,
        &head,
        latest_state.as_ref(),
        &cfg.review,
        &|_| {},
    )
    .await
    .map_err(|e| with_retry(after_gate(e), a, pushed, &head))?;
    // Only the approved head: a push since then fails it.
    let issued = crate::forge::squash_merge(a.via(), a.repo, n, &head).await;
    // One that failed or gave no answer may still have merged it: only the forge showing that
    // counts. No answer is waited on, a failure is read once.
    let (failed, reads) = match issued {
        Ok(()) => (None, 5),
        Err(e) if crate::forge::timed_out(&e) => {
            say(format!("#{n}: {e:#}: reading whether GitHub merged it"));
            (Some((e, true)), 5)
        }
        Err(e) => (Some((e, false)), 1),
    };
    // From here the merge is issued: a read that fails or lags is not a refusal.
    for _ in 0..reads {
        tokio::time::sleep(a.tick * 3).await;
        match pr_view(a).await {
            Ok(p) if p.state == "MERGED" && (failed.is_none() || p.head == head) => {
                if let Some(reason) = a.skip_review
                    && let Err(e) = post_skip_review(a, &approved_sha, reason).await
                {
                    say(format!(
                        "#{n}: merged, but the skip-review reason was not posted: {e:#}"
                    ));
                }
                return Ok(Merged {
                    head,
                    title: unseen_title(a, latest_state.as_ref(), &p),
                    commit: p.commit,
                    already: false,
                });
            }
            Ok(_) => {}
            Err(e) => say(format!("#{n}: reading the merged PR: {e:#}")),
        }
    }
    match failed {
        Some((e, true)) => {
            bail!("#{n}: gh pr merge gave no answer and the PR is not MERGED: ask again ({e:#})")
        }
        Some((e, false)) => return Err(e),
        None => {}
    }
    say(format!(
        "#{n}: gh pr merge answered, but the PR is not MERGED after 15 s (a merge queue, or GitHub lagging): check it"
    ));
    if let Some(reason) = a.skip_review
        && let Err(e) = post_skip_review(a, &approved_sha, reason).await
    {
        say(format!(
            "#{n}: merge issued, but the skip-review reason was not posted: {e:#}"
        ));
    }
    Ok(Merged {
        head,
        commit: None,
        already: false,
        title: None,
    })
}

/// The head a conflicting PR merges at: its built files rebuilt and pushed (#1459), once GitHub
/// shows it. Any other conflict refuses.
async fn rebuild_head(
    a: &Ask<'_>,
    base: &str,
    head: &str,
    say: &(dyn Fn(String) + Sync),
) -> Result<String> {
    let new = rebuild::push(a, base, head, false, say)
        .await
        // One line: the last line of a refusal is what reaches the implementer.
        .map_err(|e| anyhow!("#{} CONFLICTS with {base}: {}", a.pr, e.replace('\n', " ")))?;
    for _ in 0..10 {
        let at = pr_view(a).await?.head;
        if at == new {
            return Ok(new);
        }
        if at != head {
            bail!("#{}: head moved after the rebuild: {at}", a.pr);
        }
        tokio::time::sleep(a.tick * 6).await;
    }
    let e = anyhow!("#{}: GitHub does not show the pushed head yet", a.pr);
    Err(with_retry(e, a, true, &new))
}

/// A refusal after this run moved the head also says which sha to ask with again, on its own
/// last line's end.
fn with_retry(e: anyhow::Error, a: &Ask<'_>, pushed: bool, head: &str) -> anyhow::Error {
    if !pushed {
        return e;
    }
    anyhow!(
        "{e:#} (the built files were rebuilt and pushed: retry `agent-fleet merge {}#{} {head}`)",
        a.repo,
        a.pr
    )
}

/// What `agent-fleet merge` prints for a merged PR.
pub fn merged_line(repo: &str, pr: u64, m: &Merged) -> String {
    match (&m.commit, m.already) {
        (Some(c), false) => format!("{repo}#{pr} MERGED at {c} (head {})", m.head),
        (Some(c), true) => format!("{repo}#{pr} was already MERGED at {c} (head {})", m.head),
        // A server says it is merged and not at which commit.
        (None, true) => format!("{repo}#{pr} was already MERGED (head {})", m.head),
        (None, false) => format!(
            "{repo}#{pr} merge issued at head {}, not seen MERGED yet",
            m.head
        ),
    }
}

/// The `merge.done` a terminal run owes, if it is terminal: a PR seen merged (whether this
/// run merged it or a repeated request found it so) ends the lifecycle. A merge merely issued
/// to a queue is not terminal, so it owes none yet.
pub(crate) fn terminal_done(
    repo: &str,
    pr: u64,
    m: Merged,
    skip_review: Option<&str>,
) -> Option<crate::event::MergeDone> {
    if !m.landed() {
        return None;
    }
    Some(done(repo, pr, m, skip_review))
}

/// What a local `agent-fleet merge` says when it only queued the merge: no host watches it, so
/// its PR lifecycle stays open until a run finds the PR merged and writes `merge.done`.
pub(crate) fn queued_note(repo: &str, pr: u64, sha: &str) -> String {
    format!(
        "{repo}#{pr}: merge.done is not written while the merge is queued; once GitHub shows it MERGED, run `agent-fleet merge {repo}#{pr} {sha}` again to end its PR lifecycle"
    )
}

/// The `merge.done` of a merged PR. It always names a commit: readers take one without for a
/// close (#2714). Where the server names no merge commit, the head.
pub fn done(repo: &str, pr: u64, m: Merged, skip_review: Option<&str>) -> crate::event::MergeDone {
    crate::event::MergeDone {
        repo: repo.into(),
        pr,
        commit: m.commit.or_else(|| Some(m.head.clone())),
        sha: m.head,
        skip_review: skip_review.map(str::to_string),
    }
}

/// How long a `merge.requested` waits for its host: a gate takes minutes.
pub(crate) const WAIT: Duration = crate::state::MERGE_WAIT;

/// What holds `merge` back, when that is not what `said` holds already.
fn news(
    said: &mut Option<crate::event::MergeWait>,
    merge: Option<&crate::state::Merge>,
) -> Option<crate::event::MergeWait> {
    let why = merge.and_then(crate::state::Merge::waiting).cloned();
    if *said == why {
        return None;
    }
    said.clone_from(&why);
    why
}

/// That the host says nothing of the merge (#1388), once, and again when what is known of the
/// host changes; the minutes alone are no news.
fn no_word(
    said: &mut Option<crate::state::AskedHost>,
    s: &crate::state::State,
    id: &str,
) -> Option<String> {
    let untaken = s.untaken.get(id);
    let host = untaken.map(crate::state::Untaken::host);
    if *said == host {
        return None;
    }
    *said = host;
    Some(untaken?.says(s.merges.get(id)?))
}

/// Follows the hub until the request's `merge.result` arrives.
pub async fn wait_result(
    client: &crate::client::Client,
    id: &str,
) -> Result<crate::event::MergeResult> {
    let mut waits = None;
    let mut wordless = None;
    let mut left = Unanswered::default();
    let result = |s: crate::state::State| {
        let merge = s.merges.get(id);
        let done = merge.and_then(|m| m.result.clone());
        left.look(&s, merge, Utc::now());
        // Said when it appears and when it changes, not at each poll.
        if done.is_none()
            && let Some(why) = news(&mut waits, merge)
        {
            eprintln!("waiting for the merge result: {why}");
        }
        if done.is_none()
            && let Some(why) = no_word(&mut wordless, &s, id)
        {
            eprintln!("waiting for the merge result: {why}");
        }
        done
    };
    let poll = Duration::from_secs(2);
    let done = crate::client::follow(|| client.state(), "merge result", poll, WAIT, result).await?;
    done.map_err(|last| anyhow!("{}{last}", left.says(id)))
}

/// What the asker last saw of its request: said when its own time ends first (#2830).
#[derive(Debug, Default)]
struct Unanswered {
    host: String,
    /// The request's own pull request.
    pr: u64,
    /// Since when its gate was seen to run.
    gate: Option<DateTime<Utc>>,
    waits: Option<String>,
    host_live: bool,
}

impl Unanswered {
    fn look(
        &mut self,
        s: &crate::state::State,
        merge: Option<&crate::state::Merge>,
        now: DateTime<Utc>,
    ) {
        let Some(m) = merge else { return };
        self.host.clone_from(&m.request.host);
        self.pr = m.request.pr;
        self.gate = (m.run == crate::state::MergeRun::Running).then(|| self.gate.unwrap_or(now));
        self.waits = m.waiting().map(ToString::to_string);
        self.host_live = !silent(s, &m.request.host, m.since, now);
    }

    fn says(&self, id: &str) -> String {
        let none = format!("no merge.result for {id} within 75 min");
        if !self.host_live {
            return format!(
                "{none}: the host may be down (or too old an agent-fleet to answer merge requests)"
            );
        }
        let (pr, host) = (self.pr, &self.host);
        let runs = match (&self.gate, &self.waits) {
            (Some(at), _) => format!(
                "the gate of #{pr} runs on {host} since {} UTC",
                at.format("%H:%M")
            ),
            (None, Some(why)) => format!("on {host} it waits: {why}"),
            (None, None) => {
                return format!(
                    "{none}, and {host}, which is up, said nothing of it: `agent-fleet ps` shows whether it runs"
                );
            }
        };
        format!(
            "not merged yet after 75 min: {runs}. It goes on without you; `agent-fleet ps` shows it"
        )
    }
}

/// This machine's checkout of `repo` for its gate: the connected one (`agent-fleet repo add`,
/// in `machine`), else `here` when its `origin` is `repo`.
pub fn checkout(repo: &str, machine: Option<&Path>, here: Option<PathBuf>) -> Result<PathBuf> {
    let registered = machine
        .map(crate::fleet_config::registered)
        .transpose()?
        .and_then(|mut r| r.remove(repo));
    crate::retire::checkout_for(repo, registered, here)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2216: a gate the kernel ended for memory is no red gate. Its refusal carries none of
    /// the words that make one, so it rings nobody to change the PR and drops none from a batch.
    #[tokio::test]
    async fn a_gate_ended_for_memory_did_not_finish() {
        let dir = tempfile::tempdir().unwrap();
        let ran = async |body: &str| {
            let script = dir.path().join("gate.sh");
            let _ = std::fs::remove_file(&script);
            crate::write_script(&script, &format!("#!/bin/sh\n{body}\n"));
            let count = dir.path().join("ended");
            std::fs::write(&count, "0").unwrap();
            let limit = crate::limits::Gate {
                wrap: vec!["env".into()],
                ended: Box::new(move || {
                    std::fs::read_to_string(&count)
                        .unwrap()
                        .trim()
                        .parse()
                        .unwrap()
                }),
            };
            let note = dir.path().join("note");
            gate_output(
                &script,
                dir.path(),
                "gate.sh",
                "head",
                "base",
                "1",
                None,
                None,
                1,
                &|_| {},
                &note,
                Some(&limit),
            )
            .await
        };
        let red = ran("exit 1").await.unwrap();
        assert!(!red.status.success());
        let e = format!("{:#}", ran("echo 1 >ended; exit 1").await.unwrap_err());
        assert!(e.contains(crate::limits::UNFINISHED), "{e}");
        for word in [
            "MERGE GATE FAILED",
            "REQUIRED CHECK FAILED",
            "CONFLICTS",
            "on the merge result",
        ] {
            assert!(!e.contains(word), "{e}");
        }
        // A gate that passed although one process of it was ended has its own say.
        assert!(ran("echo 1 >ended; exit 0").await.unwrap().status.success());
    }

    /// #1607: a gate behind another names it, and only while the holder that noted it lives.
    #[tokio::test]
    async fn a_gate_behind_another_names_whose_it_is() {
        use super::{GateStep, Place, gate_lock, holder};
        use crate::event::MergeWait;
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("gate.lock");
        let first = gate_lock(&lock, 6, &Place::now(), &|_| {}, &|_| {})
            .await
            .unwrap();
        let told = std::sync::Mutex::new(Vec::new());
        let on = |step| told.lock().unwrap().push(step);
        let wait = Duration::from_millis(500);
        assert!(
            tokio::time::timeout(wait, gate_lock(&lock, 8, &Place::now(), &|_| {}, &on))
                .await
                .is_err()
        );
        // The next in line behind the gate of #6.
        assert!(matches!(
            told.lock().unwrap().first(),
            Some(GateStep::Waits(MergeWait::Gate {
                pr: 6,
                place: Some(1),
                since: Some(_)
            }))
        ));
        drop(first);
        assert_eq!(
            std::fs::read_to_string(&lock).unwrap(),
            "",
            "let go, unnamed"
        );
        told.lock().unwrap().clear();
        drop(
            gate_lock(&lock, 8, &Place::now(), &|_| {}, &on)
                .await
                .unwrap(),
        );
        assert!(told.lock().unwrap().is_empty(), "a free lock is no wait");
        // A note left by a gate that died, over a holder that writes none.
        std::fs::write(&lock, "6 4294967294").unwrap();
        assert!(matches!(holder(&lock), MergeWait::Other { .. }));
    }

    /// #2979: three merges wait in the order they were asked for, and move up when one ends.
    #[tokio::test(start_paused = true)]
    async fn merges_that_wait_know_their_places_and_move_up_when_one_ends() {
        use super::{GateStep, Place, gate_lock};
        use crate::event::MergeWait;
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("gate.lock");
        let _gate = crate::lock::try_lock(&lock).unwrap().unwrap();
        std::fs::write(&lock, format!("5 {}", std::process::id())).unwrap();
        let places = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let note = |pr: u64| {
            let places = &places;
            move |step: GateStep| {
                if let GateStep::Waits(MergeWait::Gate { place, .. }) = step {
                    places.lock().unwrap().insert(pr, place);
                }
            }
        };
        let asked = |ago, id| Place::asked(Utc::now() - chrono::Duration::seconds(ago), id);
        let (p7, p8, p9) = (asked(30, "a"), asked(20, "b"), asked(10, "c"));
        let (on7, on8, on9) = (note(7), note(8), note(9));
        let say = |_: String| {};
        let now = || {
            places
                .lock()
                .unwrap()
                .clone()
                .into_iter()
                .collect::<Vec<_>>()
        };
        let look = Duration::from_secs(3);
        let rest = async {
            tokio::join!(
                gate_lock(&lock, 9, &p9, &say, &on9),
                gate_lock(&lock, 8, &p8, &say, &on8),
            )
        };
        tokio::pin!(rest);
        {
            let first = gate_lock(&lock, 7, &p7, &say, &on7);
            tokio::select! {
                _ = first => panic!("the gate is held"),
                _ = &mut rest => panic!("the gate is held"),
                _ = tokio::time::sleep(look) => {}
            }
            assert_eq!(now(), [(7, Some(1)), (8, Some(2)), (9, Some(3))]);
        }
        places.lock().unwrap().clear();
        tokio::select! {
            _ = &mut rest => panic!("the gate is held"),
            _ = tokio::time::sleep(look) => {}
        }
        assert_eq!(now(), [(8, Some(1)), (9, Some(2))]);
    }

    #[test]
    fn a_wait_is_said_when_it_appears_and_when_it_changes() {
        use crate::event::MergeWait;
        let mut merge: crate::state::Merge = serde_json::from_value(serde_json::json!({
            "request": {"repo": "o/r", "pr": 7, "sha": "abcdef1", "host": "box"},
            "by": "a", "project": "p", "since": "2026-01-01T00:00:00Z",
            "run": {"state": "requested", "why": {"kind": "gate", "pr": 6}}}))
        .unwrap();
        let mut said = None;
        assert_eq!(news(&mut said, Some(&merge)), Some(MergeWait::gate(6)));
        assert_eq!(news(&mut said, Some(&merge)), None);
        merge.run = crate::state::MergeRun::Requested {
            why: Some(MergeWait::SelfUpdate {
                target: "0123456789abcdef".into(),
            }),
        };
        let why = news(&mut said, Some(&merge)).unwrap();
        assert_eq!(
            why.to_string(),
            "a self-update of its host to 0123456789ab goes first"
        );
        let mut state = crate::state::State::default();
        state.merges.insert("m".into(), merge.clone());
        let ps = crate::ui::ps(&state, Utc::now(), &Default::default());
        assert!(
            ps.contains("merge o/r#7 on box waits: a self-update of its host"),
            "{ps}"
        );
        merge.run = crate::state::MergeRun::Running;
        assert_eq!(news(&mut said, Some(&merge)), None);
    }

    /// `review_due` as the writer would see it: the worker's repository is connected on the
    /// worker's host and defines the same profiles as the PR's, unless a test sets it itself.
    fn due_t(
        state: &crate::state::State,
        repo: &str,
        pr: u64,
        cfg: &ReviewConfig,
        now: DateTime<Utc>,
    ) -> Option<ReviewDue> {
        let mut state = state.clone();
        let mut cfg = cfg.clone();
        if let Some(ready) = state.open_pr(repo, pr).and_then(|o| o.ready.clone()) {
            let wr = worker_repo_of(&state, repo, &ready);
            if !wr.eq_ignore_ascii_case(repo) && cfg.of(repo, &wr).is_none() {
                cfg.others.insert(wr.clone(), cfg.profiles.clone());
            }
            if let Some((wh, _)) = agent_place(&ready.worker)
                && let Some(h) = state.hosts.get_mut(wh)
                && !h.repos.iter().any(|r| r.eq_ignore_ascii_case(&wr))
            {
                h.repos.push(wr);
            }
        }
        review_due(&state, repo, pr, &cfg, now)
    }
    use serde_json::json;

    pub(super) const H: &str = "0123456789abcdef0123456789abcdef01234567";

    /// How long a test waits for a `gh` that hangs; the others of that test must end within it.
    const HANG: Duration = Duration::from_secs(5);

    /// A fake `gh` answering from files in its own directory, logging every call to `calls`.
    pub(super) struct Fake {
        pub(super) dir: tempfile::TempDir,
        machine: Config,
    }

    impl Fake {
        pub(super) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path().display();
            let script = format!(
                r#"#!/bin/sh
d={d}
echo "$*" >> $d/calls
if [ -f $d/hang ]; then
  case "$*" in
    "$(cat $d/hang)"*) [ -f $d/hang_merges ] && touch $d/merged; sleep 600 ;;
  esac
fi
base=$(cat $d/base 2>/dev/null || echo main)
case "$*" in
  "pr view 7 -R o/r --json state,headRefOid,baseRefName,mergeable,mergeCommit,title")
    h=$(cat $d/head); [ -f $d/head2 ] && [ -f $d/gated ] && h=$(cat $d/head2)
    st=OPEN; mc=null; [ -f $d/merged ] && {{ st=MERGED; mc='{{"oid":"m1"}}'; }}
    echo "{{\"state\":\"$st\",\"headRefOid\":\"$h\",\"baseRefName\":\"$base\",\"mergeable\":\"MERGEABLE\",\"mergeCommit\":$mc,\"title\":\"A title\"}}" ;;
  "api -H Accept: application/vnd.github.raw+json repos/o/r/contents/.agent-fleet/fleet.toml?ref="*)
    [ -f $d/config_err ] && {{ cat $d/config_err >&2; exit 1; }}
    [ -f $d/fleet.toml ] && cat $d/fleet.toml || {{ echo "gh: Not Found (HTTP 404)" >&2; exit 1; }} ;;
  "api -H Accept: application/vnd.github.raw+json repos/o/super/contents/.agent-fleet/fleet.toml")
    [ -f $d/super_err ] && {{ cat $d/super_err >&2; exit 1; }}
    [ -f $d/super.toml ] && cat $d/super.toml || {{ echo "gh: Not Found (HTTP 404)" >&2; exit 1; }} ;;
  "api --paginate repos/o/r/issues/7/comments"*) cat $d/comment ;;
  "api --paginate repos/o/r/pulls/7/files --jq .[] | .filename"*) cat $d/paths 2>/dev/null; true ;;
  "api --paginate repos/o/r/pulls/7/files"*) cat $d/files 2>/dev/null; true ;;
  "api repos/o/r/contents/sub?ref="*) cat $d/sub ;;
  "api repos/o/r/compare/"*.files*) cat $d/changed 2>/dev/null; true ;;
  "api repos/o/r/contents/.github/workflows?ref="*) echo ci.yml ;;
  "api -H Accept: application/vnd.github.raw+json repos/o/r/contents/.github/workflows/ci.yml?ref="*) cat $d/workflow ;;
  "api repos/o/r/compare/"*) cat $d/base_compare 2>/dev/null || echo ahead ;;
  "api repos/o/sub/compare/"*) [ -f $d/compare ] && cat $d/compare || {{ echo "gh: No commit found (HTTP 404)" >&2; exit 1; }} ;;
  "pr checks 7 -R o/r --required --json name,bucket,link")
    if [ -f $d/rerun ] && [ -f $d/checks2 ]; then
      n=$(($(cat $d/polls 2>/dev/null || echo 0) + 1)); echo $n > $d/polls
      [ $n -ge 2 ] && mv $d/checks2 $d/checks
    fi
    [ -f $d/checks_err ] && cat $d/checks_err >&2
    cat $d/checks; exit $(cat $d/checks_rc 2>/dev/null || echo 0) ;;
  "api repos/o/r/actions/jobs/"*) cat $d/job ;;
  "pr view 7 -R o/r --json baseRefName") echo '{{"baseRefName":"main"}}' ;;
  "api repos/o/r/branches/"*) cat $d/branch 2>/dev/null || echo '{{"protection":{{"required_status_checks":{{"enforcement_level":"everyone","contexts":["build"]}}}}}}' ;;
  "api repos/o/r/rules/branches/"*) cat $d/rules 2>/dev/null || echo '[]' ;;
  "run list -R o/r --limit 50 --event push "*) cat $d/push_runs 2>/dev/null || echo '[]' ;;
  "run list -R o/r --limit 50 --event pull_request "*) echo '[{{"workflowName":"ci"}}]' ;;
  "pr view 7 -R o/r --json body --jq .body") cat $d/body 2>/dev/null; true ;;
  "api -X POST repos/o/r/actions/jobs/"*"/rerun") touch $d/rerun; rm -f $d/polls; echo '{{}}' ;;
  "api -X POST repos/o/r/issues/7/comments"*) echo "$*" >> $d/comment_posts; echo '{{}}' ;;
  "pr view 7 -R o/r --json labels --jq .labels[].name")
    if [ -f $d/labels_read ] && [ -f $d/labels2 ]; then cat $d/labels2; else cat $d/labels; fi
    touch $d/labels_read ;;
  "api repos/o/r/commits/"*"/check-runs?per_page=100&check_name="*)
    p=${{2#repos/o/r/commits/}}
    cat "$d/${{2##*=}}@${{p%%/*}}" 2>/dev/null || cat "$d/${{2##*=}}" ;;
  "pr merge 7"*)
    if [ -f $d/merge_fails ]; then
      [ -f $d/merge_lands ] && touch $d/merged; echo "gh: HTTP 502" >&2; exit 1
    fi
    touch $d/merged; echo merged ;;
  *) echo "fake gh: unexpected $*" >&2; exit 3 ;;
esac
"#
            );
            let gh = dir.path().join("gh");
            crate::write_script(&gh, &script);
            let f = Self {
                dir,
                machine: Config::default(),
            };
            f.put("head", H);
            f.comment(&format!("ok\nVERDICT: READY {H}"), "OWNER");
            f.put("checks", r#"[{"name":"build","bucket":"pass"}]"#);
            f.put(
                "fleet.toml",
                "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
            );
            f
        }
        /// The PR's comments, oldest first: one line per `(body, author association)`.
        fn comments(&self, pages: &[(&str, &str)]) {
            let lines: Vec<String> = pages
                .iter()
                .map(|p| serde_json::to_string(p).unwrap())
                .collect();
            self.put("comment", &lines.join("\n"));
        }
        fn comment(&self, body: &str, who: &str) {
            self.comments(&[(body, who)]);
        }
        pub(super) fn put(&self, name: &str, body: &str) {
            std::fs::write(self.dir.path().join(name), body).unwrap();
        }
        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir.path().join(name)).unwrap()
        }
        pub(super) fn calls(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default()
        }
        fn head(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("head")).unwrap()
        }
        pub(super) async fn run(
            &self,
            sha: &str,
            allow: Option<&str>,
        ) -> (Result<Merged>, Vec<String>) {
            let state = verdict_state(&self.head());
            self.run_review(sha, allow, None, Some(&state)).await
        }

        pub(super) async fn run_review(
            &self,
            sha: &str,
            allow: Option<&str>,
            skip_review: Option<&str>,
            hub: Option<&crate::state::State>,
        ) -> (Result<Merged>, Vec<String>) {
            self.run_inner(sha, allow, skip_review, hub, None).await
        }

        async fn run_inner(
            &self,
            sha: &str,
            allow: Option<&str>,
            skip_review: Option<&str>,
            hub: Option<&crate::state::State>,
            hub_now: Option<&HubNow>,
        ) -> (Result<Merged>, Vec<String>) {
            let gh = self.dir.path().join("gh").display().to_string();
            // Only a call that hangs is waited out: no other test depends on the machine's speed.
            let hangs = self.dir.path().join("hang").exists();
            let gh_limit = if hangs { HANG } else { crate::forge::LIMIT };
            let checkout = self.dir.path().join("checkout");
            let said = std::sync::Mutex::new(vec![]);
            let co = move || Ok(checkout.clone());
            let kept = hub.cloned();
            let again = move || {
                let s = kept.clone();
                Box::pin(async move { s })
                    as std::pin::Pin<
                        Box<dyn std::future::Future<Output = Option<crate::state::State>> + Send>,
                    >
            };
            let hub_now = match hub_now {
                None if hub.is_some() => Some(&again as &HubNow),
                given => given,
            };
            let a = Ask {
                gh: &gh,
                repo: "o/r",
                pr: 7,
                sha,
                allow_pin_rewind: allow,
                skip_review,
                caller: Some("agent:h/s/lead"),
                hub,
                hub_now,
                machine: &self.machine,
                checkout: &co,
                tick: Duration::ZERO,
                gh_limit,
                place: Place::now(),
            };
            let r = run(&a, &|l| said.lock().unwrap().push(l)).await;
            (r, said.into_inner().unwrap())
        }
    }

    #[tokio::test]
    async fn a_gh_that_gives_no_answer_refuses_the_merge() {
        let hangs = [
            "pr view 7 -R o/r --json state",
            "api --paginate repos/o/r/pulls/7/files",
            "pr checks 7",
        ];
        let run = async |call: &str| {
            let f = Fake::new();
            f.put("hang", call);
            let (r, _) = f.run(H, None).await;
            let e = format!("{:#}", r.expect_err(call));
            assert!(e.contains("timed out after 5s"), "{call}: {e}");
            assert!(f.calls().contains(call), "{call}: {}", f.calls());
            assert!(!f.calls().contains("pr merge"), "{call}: merged");
        };
        futures_util::future::join_all(hangs.map(run)).await;
    }

    /// A `gh pr merge` that fails may have merged all the same: the PR is read before the
    /// failure is said.
    #[tokio::test]
    async fn a_failed_merge_is_read_back_before_it_is_said() {
        let f = Fake::new();
        f.put("merge_fails", "");
        f.put("merge_lands", "");
        let (r, _) = f.run(H, None).await;
        assert_eq!(r.unwrap().commit.as_deref(), Some("m1"));

        let f = Fake::new();
        f.put("merge_fails", "");
        let (r, _) = f.run(H, None).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("HTTP 502"), "{e}");
        let calls = f.calls();
        let after = calls.split_once("pr merge").unwrap().1;
        assert_eq!(after.matches("pr view 7").count(), 1, "{calls}");
    }

    /// `gh pr merge` that gave no answer: GitHub may have merged the PR or not, and only the PR
    /// says which.
    #[tokio::test]
    async fn a_merge_without_an_answer_counts_only_when_the_pr_is_merged() {
        let run = async |merges: bool| {
            let f = Fake::new();
            f.put("hang", "pr merge 7");
            if merges {
                f.put("hang_merges", "");
            }
            f.run(H, None).await
        };
        let ((not, _), (merged, said)) = tokio::join!(run(false), run(true));
        let e = format!("{:#}", not.unwrap_err());
        assert!(e.contains("gave no answer and the PR is not MERGED"), "{e}");
        let m = merged.unwrap();
        assert_eq!((m.head.as_str(), m.commit.as_deref()), (H, Some("m1")));
        assert!(said.iter().any(|l| l.contains("timed out")), "{said:?}");
    }

    fn apply_agent(state: &mut crate::state::State, id: &str, body: crate::event::Known) {
        let e = crate::event::Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: id.into(),
            },
            "r",
            body,
        );
        state.apply(&e.into_event());
    }

    fn tell(_worker: &str, kind: &str, text: &str) -> crate::event::Known {
        crate::event::Known::MsgSent(crate::event::MsgSent {
            to: "agent:h/s/lead".into(),
            kind: kind.into(),
            reference: "o/r#7".into(),
            text: text.into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        })
    }

    fn apply_lead_verdict(state: &mut crate::state::State, v: crate::event::Verdict, sha: &str) {
        let lead = "agent:h/s/lead";
        apply_agent(
            state,
            lead,
            crate::event::Known::AgentRole(crate::event::AgentRole {
                agent: lead.into(),
                level: Some(crate::event::Level::DomainLead),
                lead: None,
                domain: None,
            }),
        );
        apply_agent(
            state,
            lead,
            crate::event::Known::ReviewVerdict(crate::event::ReviewVerdict {
                repo: "o/r".into(),
                pr: 7,
                sha: sha.into(),
                verdict: v,
                at_head: None,
            }),
        );
    }

    /// A hub state whose kept verdict for o/r#7 is `v` at `sha`, written by a lead. Nobody sent a
    /// READY tell on it, so the root names that lead its reviewer first (#1265).
    fn verdict_state_at(v: crate::event::Verdict, sha: &str) -> crate::state::State {
        let mut state = crate::state::State::default();
        let root = "agent:h/s/root";
        let role = crate::event::Known::AgentRole(crate::event::AgentRole {
            agent: root.into(),
            level: Some(crate::event::Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        let named = crate::event::Known::ReviewerNamed(crate::event::ReviewerNamed {
            repo: "o/r".into(),
            pr: 7,
            reviewer: "agent:h/s/lead".into(),
        });
        for body in [role, named] {
            apply_agent(&mut state, root, body);
        }
        apply_lead_verdict(&mut state, v, sha);
        state
    }

    /// A hub state whose kept verdict for o/r#7 is a lead's READY at `sha`.
    pub(super) fn verdict_state(sha: &str) -> crate::state::State {
        verdict_state_at(crate::event::Verdict::Ready, sha)
    }

    /// A parent checkout with `src/platform` initialized as an `o/sub` gitlink submodule, and
    /// the submodule HEAD's sha.
    fn submodule_tree() -> (tempfile::TempDir, PathBuf, PathBuf, String) {
        let d = tempfile::tempdir().unwrap();
        let tree = d.path().join("tree");
        let sub = tree.join("src/platform");
        std::fs::create_dir_all(&sub).unwrap();
        sh(&tree, &["init", "-q", "-b", "main"]);
        sh(&tree, &["config", "maintenance.auto", "false"]);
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

    /// The worker's READY in `o/sub#7`, with its spawn of `o/super` answered at `tree`.
    fn submodule_ready(tree: &Path, sha: &str) -> crate::state::State {
        let mut state = worker_ready(sha);
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/super".into();
                sp.result_mut_for_test().unwrap().worktree =
                    Some(tree.to_string_lossy().into_owned());
            }
        }
        let open = state.prs.remove("o/r#7").unwrap();
        state.prs.insert("o/sub#7".into(), open);
        match state.prs.get_mut("o/sub#7").unwrap() {
            crate::pr_lifecycle::PrLifecycle::Open(open) => {
                open.as_mut().ready.as_mut().unwrap().repo = Some("o/super".into());
            }
            crate::pr_lifecycle::PrLifecycle::Ended(_) => panic!("the PR lifecycle ended"),
        }
        state
    }

    /// A worker spawn of profile devin, up and folded through its READY at `sha`, before any
    /// verdict is written.
    fn worker_ready_unjudged(sha: &str) -> crate::state::State {
        let mut state = crate::state::State::default();
        let worker = "agent:h/s/dv-7";
        state.spawns.insert(
            "worker-spawn".into(),
            crate::state::Spawn::requested(
                serde_json::from_value(json!({
                    "name": "dv-7", "agent": worker, "host": "h", "session": "s",
                    "repo": "o/r", "branch": "dv-7", "profile": "devin", "brief": "",
                    "why": "issue"
                }))
                .unwrap(),
                "agent:h/s/lead".into(),
                "r".into(),
                chrono::Utc::now(),
            )
            .with_answer_for_test(
                Some(crate::event::SpawnResult {
                    branch: None,
                    agent: worker.into(),
                    ok: true,
                    pane: None,
                    worktree: Some("/w/dv-7".into()),
                    error: None,
                    model: None,
                }),
                Some(chrono::Utc::now()),
            ),
        );
        state.hosts.insert(
            "h".into(),
            serde_json::from_value(json!({
                "disk_free": 1, "disk_total": 1, "agents": 1, "repos": ["o/r"],
                "ts": chrono::Utc::now(),
            }))
            .unwrap(),
        );
        state.agents.insert(
            worker.into(),
            crate::state::Agent {
                bg_job: false,
                host: "h".into(),
                kind: None,
                pane: None,
                state: crate::event::AgentState::Working,
                since: chrono::Utc::now(),
                worked: None,
                finished: None,
                session: "s".into(),
                usage: None,
                life: String::new(),
            },
        );
        apply_agent(
            &mut state,
            worker,
            tell(worker, "READY", &format!("gates green at {sha}")),
        );
        state
    }

    /// The worker's READY plus the lead's kept READY verdict at the same sha.
    fn worker_ready(sha: &str) -> crate::state::State {
        let mut state = worker_ready_unjudged(sha);
        apply_lead_verdict(&mut state, crate::event::Verdict::Ready, sha);
        state
    }

    /// A hub state folded from a worker's READY at `sha`, then a later ordinary tell: the
    /// last-report projection no longer holds the READY, while the PR lifecycle must.
    fn ready_then_talked_state(sha: &str) -> crate::state::State {
        let mut state = worker_ready(sha);
        let worker = "agent:h/s/dv-7";
        apply_agent(
            &mut state,
            worker,
            tell(worker, "NOTE", "one more fix in the same PR"),
        );
        state
    }

    #[tokio::test]
    async fn a_later_tell_does_not_erase_the_ready_that_makes_review_due() {
        let f = Fake::new();
        f.put(
            "fleet.toml",
            "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        );
        let state = ready_then_talked_state(H);
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("review at 01234567 is due"), "{e}");
        assert!(
            !e.contains("running")
                && e.contains("no reviewer spawn written")
                && e.contains("host h owes it"),
            "a reviewer never spawned is not running: {e}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
    }

    #[test]
    fn a_newer_ready_reopens_the_review_gate_when_the_verdict_is_at_the_old_sha() {
        let new = "ffffffffffffffffffffffffffffffffffffffff";
        let mut state = worker_ready(H);
        let worker = "agent:h/s/dv-7";
        apply_agent(
            &mut state,
            worker,
            tell(worker, "READY", &format!("gates green at {new}")),
        );
        let cfg = review_config_of(
            "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "the newer READY's review must gate even though the verdict names the old sha"
        );
    }

    /// #855: an unread STOP or HOLD on the PR refuses the merge before any gate runs; reading
    /// it releases the merge.
    #[tokio::test]
    async fn an_unread_stop_on_the_pr_refuses_the_merge_until_it_is_read() {
        let f = Fake::new();
        let mut state = verdict_state(&f.head());
        apply_agent(&mut state, "agent:h/s/lead", tell("lead", "STOP", "wait"));
        let (r, _) = f.run_review(&H[..9], None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("unread STOP") && e.contains("agent-fleet read"),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        // A STOP to another agent (a retired implementer) does not brake this caller.
        let mut other = verdict_state(&f.head());
        let mut stop = tell("lead", "STOP", "wait");
        if let crate::event::Known::MsgSent(m) = &mut stop {
            m.to = "agent:h/s/gone".into();
        }
        apply_agent(&mut other, "agent:h/s/lead", stop);
        let (r, _) = f.run_review(&H[..9], None, None, Some(&other)).await;
        assert!(r.is_ok(), "{r:?}");
        let id = state.queued().next().map(|(id, _)| id.clone()).unwrap();
        let read = crate::event::Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            },
            "r",
            crate::event::Known::MsgRead(crate::event::MsgRead {}),
        )
        .re(id);
        state.apply(&read.into_event());
        let (r, _) = f.run_review(&H[..9], None, None, Some(&state)).await;
        assert!(r.is_ok(), "{r:?}");
    }

    /// #2714: a STOP that comes after the merge's own look, while the gate runs, is seen right
    /// before the merge; and with no state to ask then, nothing is merged.
    #[tokio::test]
    async fn a_stop_that_comes_while_the_gate_runs_merges_nothing() {
        type Read = std::pin::Pin<
            Box<dyn std::future::Future<Output = Option<crate::state::State>> + Send>,
        >;
        let f = Fake::new();
        let clean = verdict_state(&f.head());
        let mut stopped = clean.clone();
        apply_agent(&mut stopped, "agent:h/s/lead", tell("lead", "STOP", "wait"));
        for (later, says) in [(Some(stopped), "unread STOP"), (None, "no fresh state")] {
            let f = Fake::new();
            // The look after the gate still answers; the one before the merge is what differs.
            let (first, asked) = (clean.clone(), std::sync::atomic::AtomicUsize::new(0));
            let hub_now = move || {
                let before = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                let s = if before {
                    Some(first.clone())
                } else {
                    later.clone()
                };
                Box::pin(async move { s }) as Read
            };
            let (r, _) = f
                .run_inner(&H[..9], None, None, Some(&clean), Some(&hub_now))
                .await;
            let e = format!("{:#}", r.unwrap_err());
            assert!(e.contains(says), "{e}");
            assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        }
    }

    /// #2852: the labels, the base's CI and a batch are asked after the verdict and the review
    /// were judged, and take up to minutes. What folds meanwhile stops the merge.
    #[tokio::test]
    async fn a_verdict_or_review_that_changes_after_it_was_judged_merges_nothing() {
        type Read = std::pin::Pin<
            Box<dyn std::future::Future<Output = Option<crate::state::State>> + Send>,
        >;
        for (clean, later, says) in [
            (
                verdict_state(H),
                verdict_state_at(crate::event::Verdict::Changes, H),
                "CHANGES",
            ),
            (verdict_state(H), worker_ready(H), "review at"),
        ] {
            let f = Fake::new();
            // The read after the gate still answers clean; the last one does not.
            let (first, asked) = (clean.clone(), std::sync::atomic::AtomicUsize::new(0));
            let hub_now = move || {
                let before = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                let s = if before { first.clone() } else { later.clone() };
                Box::pin(async move { Some(s) }) as Read
            };
            let (r, _) = f
                .run_inner(H, None, None, Some(&clean), Some(&hub_now))
                .await;
            let e = format!("{:#}", r.unwrap_err());
            assert!(e.contains(says), "{e}");
            assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        }
    }

    /// #2852: a host that stopped between the gate and the merge comes back to the gate's kept
    /// result. It counts only for the base it ran against; else a new job is started (which this
    /// test binary does not run as `job-run`, so it says the gate did not start).
    #[tokio::test]
    async fn a_kept_gate_result_counts_only_for_the_base_it_ran_against() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, co) = (tmp.path(), tmp.path().join("repo"));
        sh(root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let origin = root.join("origin.git");
        sh(root, &["clone", "-q", origin.to_str().unwrap(), "repo"]);
        let commit = |file: &str| {
            std::fs::write(co.join(file), file).unwrap();
            sh(&co, &["add", file]);
            sh(&co, &["commit", "-qm", file]);
            sh(&co, &["rev-parse", "HEAD"])
        };
        let base = commit("base");
        sh(&co, &["push", "-q", "origin", "HEAD:main"]);
        sh(&co, &["checkout", "-qb", "pr"]);
        let head = commit("pr");
        sh(&co, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let cfg = crate::host::Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(root.join("sock")),
            replica: data.join("replica.db"),
            data_dir: data.clone(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: Some(root.join("config")),
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let client =
            crate::client::Client::new("http://127.0.0.1:1", "t".into(), data.join("spool.jsonl"));
        let store = crate::store::Store::open(&data.join("replica.db")).unwrap();
        let host = crate::host::Host::new(cfg, client, store);
        let checkout = || Ok(co.clone());
        let a = Ask {
            gh: "false",
            repo: "o/r",
            pr: 7,
            sha: &head,
            allow_pin_rewind: None,
            skip_review: None,
            caller: None,
            hub: None,
            hub_now: None,
            machine: &Config::default(),
            checkout: &checkout,
            tick: Duration::ZERO,
            gh_limit: crate::forge::LIMIT,
            place: Place::now(),
        };
        let on = |_| {};
        let detach = Detach {
            host: &host,
            request: "r1",
            on: &on,
        };
        let spec = crate::job::Spec {
            request: "r1".into(),
            checkout: co.clone(),
            repo: "o/r".into(),
            pr: 7,
            base: "main".into(),
            gate: "gate.sh".into(),
            head: head.clone(),
            allow_pin_rewind: None,
            asked: None,
            survives: false,
            joined: Vec::new(),
            begun: None,
        };
        let dir = crate::job::dir(&data, &spec);
        // What the job left, then the host's next look at it.
        let kept = async |result: serde_json::Value| {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("spec.json"), serde_json::to_vec(&spec).unwrap()).unwrap();
            std::fs::write(dir.join("result.json"), result.to_string()).unwrap();
            let ran = detach.run_gate(&a, "gate.sh", "main", &head, &|_| {}).await;
            ran.map_err(|e| format!("{e:#}"))
        };
        let again = |r: Result<(), String>| {
            let e = r.expect_err("the old result was taken again");
            assert!(e.contains("did not start"), "{e}");
        };
        assert_eq!(kept(json!({ "base": base })).await, Ok(()));
        // A result that names no base is an older binary's: nothing says what it covers.
        again(kept(json!({})).await);
        // A red one stays the answer.
        let red = kept(json!({ "error": "MERGE GATE FAILED" })).await;
        assert_eq!(red, Err("MERGE GATE FAILED".to_string()));
        // Nothing says where the base is now.
        let url = origin.to_str().unwrap();
        sh(&co, &["remote", "set-url", "origin", "/nowhere"]);
        again(kept(json!({ "base": base })).await);
        sh(&co, &["remote", "set-url", "origin", url]);
        // What each doubt puts in the host's log: words and short shas, no path, nothing git said.
        let logged = async |ran_on: Option<&str>, head: &str| {
            let why = still_covers(&a, "main", head, &co, ran_on)
                .await
                .unwrap_err();
            let line = not_taken(&a, head, ran_on, &why);
            assert!(!line.contains(root.to_str().unwrap()), "{line}");
            assert!(
                line.contains("o/r#7") && line.contains(sha8(head)),
                "{line}"
            );
            assert_eq!(line.lines().count(), 1, "{line}");
            line
        };
        assert!(logged(None, &head).await.contains("names no base commit"));
        let absent = "9".repeat(40);
        let line = logged(Some(&base), &absent).await;
        assert!(line.contains("not in the checkout"), "{line}");
        assert!(line.contains(&format!("base {})", sha8(&base))), "{line}");
        let line = logged(Some(&absent), &head).await;
        assert!(line.contains("git could not say"), "{line}");
        sh(&co, &["remote", "set-url", "origin", "/nowhere"]);
        let line = logged(Some(&base), &head).await;
        assert!(line.contains("could not be fetched"), "{line}");
        assert!(!line.contains("nowhere"), "{line}");
        sh(&co, &["remote", "set-url", "origin", url]);
        // The base gets a commit that leaves its tree as it was: still covered.
        sh(&co, &["checkout", "-q", "main"]);
        sh(&co, &["commit", "-qm", "empty", "--allow-empty"]);
        sh(&co, &["push", "-q", "origin", "HEAD:main"]);
        assert_eq!(kept(json!({ "base": base })).await, Ok(()));
        // And then one that changes it.
        commit("other");
        sh(&co, &["push", "-q", "origin", "HEAD:main"]);
        again(kept(json!({ "base": base })).await);
        let line = logged(Some(&base), &head).await;
        assert!(line.contains("not proven to be what"), "{line}");
        // Such a result that cannot be removed refuses the merge, once, and is not taken.
        use std::os::unix::fs::PermissionsExt;
        let rights = |mode| {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("spec.json"), serde_json::to_vec(&spec).unwrap()).unwrap();
        std::fs::write(dir.join("result.json"), json!({ "base": base }).to_string()).unwrap();
        rights(0o555);
        // Root removes it all the same.
        let bound = std::fs::write(dir.join("probe"), "").is_err();
        let ran = detach.run_gate(&a, "gate.sh", "main", &head, &|_| {});
        let ran = tokio::time::timeout(Duration::from_secs(60), ran).await;
        if bound {
            rights(0o755);
            let e = format!("{:#}", ran.expect("it went on for ever").unwrap_err());
            assert!(e.contains(dir.to_str().unwrap()), "{e}");
        }
    }

    /// What else is so when a gate ends while its host is away.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Meanwhile {
        Nothing,
        /// Another request asked for the same head while the gate ran.
        Joined,
        /// The gate fetched the PR's head elsewhere, not into the checkout.
        HeadElsewhere,
        /// So, and the PR has another head now.
        HeadGone,
    }

    /// #3019: the gate ends green while its host is away. The runs of the gate, and what
    /// the new host's side said.
    async fn gate_ends_while_the_host_is_away(now: Meanwhile) -> (usize, String) {
        let tmp = tempfile::tempdir().unwrap();
        let (root, co) = (tmp.path(), tmp.path().join("repo"));
        sh(root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let origin = root.join("origin.git");
        sh(root, &["clone", "-q", origin.to_str().unwrap(), "repo"]);
        sh(root, &["clone", "-q", origin.to_str().unwrap(), "author"]);
        let author = root.join("author");
        let commit = |at: &Path, file: &str| {
            std::fs::write(at.join(file), file).unwrap();
            sh(at, &["add", file]);
            sh(at, &["commit", "-qm", file]);
            sh(at, &["rev-parse", "HEAD"])
        };
        let base = commit(&author, "base");
        sh(&author, &["push", "-q", "origin", "HEAD:main"]);
        let head = commit(&author, "pr");
        sh(&author, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        sh(&co, &["fetch", "-q", "origin", "main"]);
        match now {
            Meanwhile::Nothing | Meanwhile::Joined => {
                sh(&co, &["fetch", "-q", "origin", "refs/pull/7/head"]);
            }
            Meanwhile::HeadElsewhere => {}
            Meanwhile::HeadGone => {
                sh(
                    &author,
                    &["push", "-qf", "origin", "main~1:refs/pull/7/head"],
                );
            }
        }
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let runs = root.join("runs");
        let spec = |request: &str| crate::job::Spec {
            request: request.into(),
            checkout: co.clone(),
            repo: "o/r".into(),
            pr: 7,
            base: "main".into(),
            gate: "gate.sh".into(),
            head: head.clone(),
            allow_pin_rewind: None,
            asked: None,
            survives: true,
            joined: Vec::new(),
            begun: None,
        };
        let start = |dir: &Path| {
            let script = format!(
                "echo run >> '{}'; sleep 2; echo '{{\"base\":\"{base}\"}}' > \"$0/result.tmp\"; mv \"$0/result.tmp\" \"$0/result.json\"",
                runs.display()
            );
            let child = tokio::process::Command::new("sh")
                .args(["-c", &script])
                .arg(dir)
                .spawn()?;
            let pid = child.id().unwrap();
            let owner = json!({ "pid": pid, "started": crate::scan::started_of(pid).unwrap() });
            std::fs::write(dir.join("owner.json"), owner.to_string())?;
            Ok(child)
        };
        let poll = Duration::from_millis(20);
        // Each is asked again after the restart, the first one too.
        let asking: &[&str] = match now {
            Meanwhile::Joined => &["r1", "r2"],
            _ => &["r1"],
        };
        for request in asking {
            let spec = spec(request);
            let old = crate::job::run(&data, &spec, &start, &|_| {}, &|_| {}, poll);
            let cut = tokio::time::timeout(Duration::from_millis(300), old).await;
            assert!(cut.is_err(), "the gate still ran when its host went");
        }
        let dir = crate::job::dir(&data, &spec("r1"));
        for _ in 0..500 {
            if dir.join("result.json").is_file() {
                break;
            }
            tokio::time::sleep(poll).await;
        }
        let cfg = crate::host::Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(root.join("sock")),
            replica: data.join("replica.db"),
            data_dir: data.clone(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: Some(root.join("config")),
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let client =
            crate::client::Client::new("http://127.0.0.1:1", "t".into(), data.join("spool.jsonl"));
        let store = crate::store::Store::open(&data.join("replica.db")).unwrap();
        let host = crate::host::Host::new(cfg, client, store);
        let checkout = || Ok(co.clone());
        let a = Ask {
            gh: "false",
            repo: "o/r",
            pr: 7,
            sha: &head,
            allow_pin_rewind: None,
            skip_review: None,
            caller: None,
            hub: None,
            hub_now: None,
            machine: &Config::default(),
            checkout: &checkout,
            tick: Duration::ZERO,
            gh_limit: crate::forge::LIMIT,
            place: Place::now(),
        };
        let on = |_| {};
        let said = std::sync::Mutex::new(Vec::new());
        // A new job is this test binary, which runs no gate and says that it did not start.
        let mut again = 0;
        for request in asking {
            let detach = Detach {
                host: &host,
                request,
                on: &on,
            };
            let say = |l| said.lock().unwrap().push(l);
            if let Err(e) = detach.run_gate(&a, "gate.sh", "main", &head, &say).await {
                again += 1;
                say(format!("{request}: {e:#}"));
            }
        }
        let before = std::fs::read_to_string(&runs).unwrap().lines().count();
        (before + again, said.into_inner().unwrap().join("\n"))
    }

    #[tokio::test]
    async fn a_gate_that_ends_while_its_host_is_away_is_not_run_again() {
        for now in [
            Meanwhile::Nothing,
            Meanwhile::Joined,
            Meanwhile::HeadElsewhere,
        ] {
            let (runs, said) = gate_ends_while_the_host_is_away(now).await;
            assert_eq!(runs, 1, "{now:?}: {said}");
        }
        // In doubt it runs again.
        let (runs, said) = gate_ends_while_the_host_is_away(Meanwhile::HeadGone).await;
        assert_eq!(runs, 2, "{said}");
        assert!(said.contains("does not cover main"), "{said}");
    }

    /// A git before 2.38 has no `merge-tree --write-tree`: the same commits need none.
    #[tokio::test]
    async fn an_old_git_takes_up_a_result_of_the_same_commits() {
        const ME: &str = "merge::tests::an_old_git_takes_up_a_result_of_the_same_commits";
        if std::env::var_os("AGENT_FLEET_TEST_OLD_GIT").is_some() {
            let (runs, said) = gate_ends_while_the_host_is_away(Meanwhile::Nothing).await;
            assert_eq!(runs, 1, "{said}");
            return;
        }
        let bin = tempfile::tempdir().unwrap();
        let path = std::env::var("PATH").unwrap();
        crate::write_script(
            &bin.path().join("git"),
            &format!(
                "#!/bin/sh\nfor a; do [ \"$a\" = merge-tree ] && exit 129; done\nPATH='{path}' exec git \"$@\"\n"
            ),
        );
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([ME, "--exact", "--nocapture"])
            .env("AGENT_FLEET_TEST_OLD_GIT", "1")
            .env("PATH", format!("{}:{path}", bin.path().display()))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}{err}");
        assert!(said.contains("1 passed"), "{said}");
    }

    /// Stops the process a test's gate left, however the test ends.
    struct Left(i32);

    impl Left {
        fn runs(&self) -> bool {
            !crate::gone(self.0 as u32)
        }
    }

    impl Drop for Left {
        fn drop(&mut self) {
            if self.runs() {
                // SAFETY: kill only sends a signal; the pid is the sleep this test's gate left.
                unsafe { libc::kill(self.0, libc::SIGKILL) };
            }
        }
    }

    /// Merges with a gate that leaves `start` running with its output and exits `exit`; returns
    /// that process, the merge's result and the line that names it.
    async fn merge_past_a_leftover(start: &str, exit: u8) -> (Left, Result<Merged>, String) {
        // What the gate leaves never lets go of its output: the merge waits the whole bound.
        SHORT_DRAIN.set(Some(Duration::from_secs(2)));
        let mut f = Fake::new();
        f.machine = config_of("[merge]\ngate = \"gate.sh\"\n").unwrap();
        let co = f.dir.path().join("checkout");
        std::fs::create_dir(&co).unwrap();
        let left = f.dir.path().join("left");
        crate::write_script(
            &co.join("gate.sh"),
            &format!(
                "#!/bin/sh\necho said\n{start} &\necho $! > {}\nexit {exit}\n",
                left.display()
            ),
        );
        // No repository file: the machine's gate runs.
        std::fs::remove_file(f.dir.path().join("fleet.toml")).unwrap();
        git_checkout(&co);
        let t = std::time::Instant::now();
        let (r, said) = f.run(H, None).await;
        assert!(t.elapsed() < Duration::from_secs(120), "{:?}", t.elapsed());
        assert!(t.elapsed() >= drain(), "the output was not read out");
        let pid = std::fs::read_to_string(&left).unwrap();
        let left = Left(pid.trim().parse().unwrap());
        assert!(said.iter().any(|l| l == "said"), "{said:?}");
        let named = said.iter().find(|l| l.contains("still held its output"));
        let named = named.unwrap_or_else(|| panic!("{said:?}")).clone();
        (left, r, named)
    }

    /// #1563: the shipped wait for an ended command's output.
    #[test]
    fn a_gates_output_is_read_for_five_seconds_after_it_ended() {
        assert_eq!(DRAIN, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_process_a_gate_leaves_with_its_output_holds_no_merge_and_no_verdict() {
        for exit in [0, 1] {
            let (left, r, named) = merge_past_a_leftover("sleep 600", exit).await;
            assert_eq!(r.is_ok(), exit == 0, "{r:?}");
            // Only where holders are found is the group proven, and killed.
            if cfg!(target_os = "linux") {
                assert!(
                    named.contains(&format!("{} (sleep 600)", left.0)),
                    "{named}"
                );
                assert!(named.ends_with("its process group was killed"), "{named}");
                crate::wait_gone(left.0 as u32);
            } else {
                assert!(named.ends_with("nothing was killed"), "{named}");
            }
        }
    }

    #[tokio::test]
    async fn a_holder_that_left_the_gates_group_is_named_and_not_killed() {
        let away = "perl -MPOSIX -e 'POSIX::setsid(); exec \"sleep\", \"600\"'";
        let (left, r, named) = merge_past_a_leftover(away, 0).await;
        r.unwrap();
        assert!(named.ends_with("nothing was killed"), "{named}");
        if cfg!(target_os = "linux") {
            assert!(
                named.contains(&format!("{} (sleep 600)", left.0)),
                "{named}"
            );
        }
        assert!(left.runs(), "{} was stopped", left.0);
    }

    /// `co` as a checkout on `main` whose origin is itself, its `gate.sh` committed.
    fn git_checkout(co: &Path) {
        sh(co, &["init", "-q", "-b", "main"]);
        sh(co, &["config", "maintenance.auto", "false"]);
        sh(co, &["add", "gate.sh"]);
        sh(co, &["commit", "-qm", "gate"]);
        sh(co, &["remote", "add", "origin", co.to_str().unwrap()]);
    }

    #[tokio::test]
    async fn a_red_base_stops_every_merge_but_its_fix_where_a_gate_is_set() {
        let run = |c: &str, sha: &str| {
            format!(
                r#"{{"workflowName":"ci","conclusion":"{c}","headSha":"{sha}","databaseId":9}}"#
            )
        };
        let red = format!(
            "[{},{}]",
            run("failure", "cccccccccc"),
            run("success", "aaaaaaaaaa")
        );
        // No gate: the merge waited for its checks, so the base's runs are not even read.
        let f = Fake::new();
        f.put("push_runs", &red);
        let (out, _) = f.run(H, None).await;
        out.unwrap();
        assert!(!f.calls().contains("run list"), "{}", f.calls());

        let f = Fake::new();
        f.put(
            "fleet.toml",
            &format!("[merge]\ngate = \"gate.sh\"\n{}", f.read("fleet.toml")),
        );
        f.put("push_runs", &red);
        let (out, _) = f.run(H, None).await;
        let e = format!("{:#}", out.unwrap_err());
        assert!(
            e.contains("main is red: ci failed at cccccccc, waiting for a green run")
                && e.contains("green last at aaaaaaaa"),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        // A branch that requires no check is judged by the gate alone, whatever its runs say.
        f.put(
            "branch",
            r#"{"protection":{"required_status_checks":{"enforcement_level":"off","contexts":[]}}}"#,
        );
        let (out, _) = f.run(H, None).await;
        let e = format!("{:#}", out.unwrap_err());
        assert!(!e.contains("is red"), "{e}");
        std::fs::remove_file(f.dir.path().join("branch")).unwrap();
        f.put("push_runs", "not json");
        let (out, _) = f.run(H, None).await;
        let e = format!("{:#}", out.unwrap_err());
        assert!(e.contains("cannot tell whether main is red"), "{e}");
        // The fix gets past to the gate, which has no checkout here.
        f.put("push_runs", &red);
        f.put("body", "Fixes-main: cccccccc\n");
        let (out, said) = f.run(H, None).await;
        let e = format!("{:#}", out.unwrap_err());
        assert!(!e.contains("is red"), "{e}");
        assert!(
            said.iter().any(|l| l.contains("merging as its fix")),
            "{said:?}"
        );
        // #2254: a red whose workflow would not run on these files lets the PR past, and the
        // line is in what `merge.result` carries (`merge/serve.rs`).
        f.put("body", "no fix\n");
        f.put("changed", "[\"src/a.rs\",null]\n");
        f.put(
            "workflow",
            "name: ci\non:\n  push:\n    paths: &p\n    - 'app/**'\n  pull_request:\n    paths: *p\n",
        );
        let (out, said) = f.run(H, None).await;
        let e = format!("{:#}", out.unwrap_err());
        assert!(!e.contains("is red"), "{e}");
        let text = crate::cmdline::tail(&said.join("\n"));
        assert!(text.contains("goes past the red ci (run 9)"), "{text}");
    }

    #[tokio::test]
    async fn an_approved_head_with_green_required_checks_squash_merges_without_admin() {
        let f = Fake::new();
        let (r, _) = f.run(&H[..9], None).await;
        assert_eq!(
            r.unwrap(),
            Merged {
                head: H.into(),
                commit: Some("m1".into()),
                already: false,
                title: crate::event::ForgeTitle::said("A title"),
            }
        );
        let calls = f.calls();
        assert!(
            calls.contains(&format!(
                "pr merge 7 -R o/r --squash --match-head-commit {H}"
            )),
            "{calls}"
        );
        assert!(!calls.contains("--admin"), "{calls}");
    }

    #[tokio::test]
    async fn only_the_live_head_is_the_live_head() {
        let dir = tempfile::tempdir().unwrap();
        let gh = |name: &str, body: &str| {
            let p = dir.path().join(name);
            crate::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
            p.to_str().unwrap().to_string()
        };
        let answers = gh("ok", "echo abc123");
        assert_eq!(is_live_head(&answers, "o/r", 7, "ABC123").await, Ok(true));
        assert_eq!(is_live_head(&answers, "o/r", 7, "def456").await, Ok(false));
        assert!(
            is_live_head(&gh("empty", "true"), "o/r", 7, "")
                .await
                .is_err()
        );
        assert!(
            is_live_head(&gh("fails", "exit 1"), "o/r", 7, "abc123")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_comment_is_trail_only_the_hub_verdict_decides() {
        // #434: a `VERDICT: READY` comment is no verdict — the PR the issue saw merged on the
        // implementer's own comment. Only the hub's `review.verdict` counts.
        let f = Fake::new();
        f.comment(&format!("ok\nVERDICT: READY {H}"), "OWNER");
        let (r, _) = f
            .run_review(H, None, None, Some(&crate::state::State::default()))
            .await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("no verdict on the hub"), "{e}");
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        // Any comment mix is fine once the hub's verdict is there: it is the trail.
        let f = Fake::new();
        f.comments(&[
            ("lgtm", "NONE"),
            ("hold: found a bug", "NONE"),
            (&format!("VERDICT: BLOCK {H} flaky"), "NONE"),
        ]);
        let (r, _) = f.run(H, None).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(f.calls().contains("pr merge"), "{}", f.calls());
        // A CHANGES the hub keeps refuses, and says who asked for them.
        let f = Fake::new();
        let state = verdict_state_at(crate::event::Verdict::Changes, H);
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains(&format!(
                "CHANGES at {} by agent:h/s/lead, written ",
                &H[..8]
            )),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        // A refused verdict names its writer: the fold kept the implementer's verdict as
        // refused, with why.
        let f = Fake::new();
        let mut state = worker_ready_unjudged(H);
        apply_agent(
            &mut state,
            "agent:h/s/dv-7",
            crate::event::Known::ReviewVerdict(crate::event::ReviewVerdict {
                repo: "o/r".into(),
                pr: 7,
                sha: H.into(),
                verdict: crate::event::Verdict::Ready,
                at_head: None,
            }),
        );
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("the verdict by agent:h/s/dv-7 is refused")
                && e.contains("o/r#7's implementer"),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
    }

    /// #2830: the refusal names, for each open CHANGES, what lifts that one.
    #[test]
    fn a_changes_refusal_names_only_what_works() {
        const LEAD: &str = "agent:h/s/lead";
        const READER: &str = "agent:h/s/rv";
        const OTHER: &str = "agent:h/s/rv2";
        let refusal = |writers: &[&str], up: &[&str]| {
            let mut state = worker_ready_unjudged(H);
            let pane = state.agents.values().next().unwrap().clone();
            for who in [LEAD, READER, OTHER] {
                state.agents.remove(who);
            }
            for who in up {
                state.agents.insert(who.to_string(), pane.clone());
            }
            let Some(crate::pr_lifecycle::PrLifecycle::Open(o)) = state.prs.get_mut("o/r#7") else {
                panic!("open")
            };
            o.ready.as_mut().unwrap().lead = Some(LEAD.into());
            let at = chrono::Utc::now();
            o.verdict = crate::pr_lifecycle::VerdictState::Changes {
                sha: H.into(),
                by: writers[0].into(),
                at,
                at_head: Some(true),
            };
            o.other_changes = writers[1..].iter().map(|w| (w.to_string(), at)).collect();
            verdict("o/r", 7, Some(&state)).unwrap_err()
        };
        let runs = "runs `agent-fleet verdict o/r#7 READY <sha>`";
        let spawn = "start a new reviewer with `agent-fleet spawn <owner/repo> --reviews o/r#7`, or push a new head";

        let up = refusal(&[READER], &[READER]);
        assert!(
            up.contains(&format!("answer it, then {READER} {runs}")),
            "{up}"
        );
        assert!(!up.contains("gone") && !up.contains("spawn"), "{up}");

        let gone = refusal(&[READER], &[]);
        assert!(
            gone.contains(&format!("{READER} is gone: {spawn}")),
            "{gone}"
        );
        assert!(!gone.contains(runs), "{gone}");

        let lead = refusal(&[LEAD], &[LEAD]);
        let both = format!("answer it, then {LEAD} or the root {runs}; nobody else lifts it");
        assert!(lead.contains(&both), "{lead}");
        // No new reviewer lifts a lead's, so none is named, its writer gone or not.
        let lead_gone = refusal(&[LEAD], &[]);
        let root = format!("{LEAD} is gone: the root {runs}, or push a new head");
        assert!(lead_gone.contains(&root), "{lead_gone}");
        assert!(!lead_gone.contains("spawn"), "{lead_gone}");

        let mix = refusal(&[READER, OTHER, LEAD], &[OTHER, LEAD]);
        for part in [
            format!("{READER} is gone: {spawn}"),
            format!("answer it, then {OTHER} {runs}"),
            both,
        ] {
            assert!(mix.contains(&part), "{part}: {mix}");
        }
        assert_eq!(mix.matches("written ").count(), 3, "{mix}");
    }

    /// A spawn as `review::serve` writes it for this PR at `sha`.
    fn reviewer_spawn(sha: &str, result: Option<crate::event::SpawnResult>) -> crate::state::Spawn {
        let sha8 = &sha[..8];
        let name = format!("s-rv7-{sha8}");
        let agent = format!("agent:h/s/{name}");
        crate::state::Spawn::requested(
            crate::event::SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                name: name.clone(),
                agent,
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: None,
                branch: name,
                profile: "sonnet".into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                in_place: false,
                replaces: None,
                handoff: None,
                takes_name: None,
                expect: None,
                mcp: Vec::new(),
                needs: None,
                why: format!(
                    "agent:h/s/dv-7 READY o/r#7 at {sha8}; profile devin has review = \"sonnet\""
                ),
            },
            "host:h".into(),
            "r".into(),
            chrono::Utc::now() - chrono::Duration::minutes(7),
        )
        .with_answer_for_test(result, None)
    }

    fn reviewer_running(sha: &str) -> crate::state::Spawn {
        let mut sp = reviewer_spawn(sha, None);
        sp.set_result_for_test(Some(crate::event::SpawnResult {
            branch: None,
            agent: sp.request.agent.clone(),
            ok: true,
            pane: Some("w:rv".into()),
            worktree: None,
            error: None,
            model: None,
        }));
        sp
    }

    /// The canonical review state this spawn represents, for merge-gate test setup.
    fn review_state_of(sp: &crate::state::Spawn, sha: &str) -> crate::pr_lifecycle::ReviewState {
        use crate::pr_lifecycle::ReviewState;
        let task = crate::state::task_of(sp);
        let reviewer = sp.request.agent.clone();
        match sp.result() {
            None => ReviewState::Requested {
                sha: sha.into(),
                worker: "agent:h/s/dv-7".into(),
                spawn: "sp".into(),
                task,
                reviewer,
                since: sp.since,
                down_since: None,
            },
            Some(r) if r.ok => ReviewState::Running {
                sha: sha.into(),
                worker: "agent:h/s/dv-7".into(),
                spawn: "sp".into(),
                task,
                reviewer,
                since: sp.since,
                down_since: None,
            },
            Some(r) => ReviewState::Gone {
                sha: sha.into(),
                why: format!(
                    "its spawn failed{}",
                    r.error
                        .as_deref()
                        .map(|e| format!(": {e}"))
                        .unwrap_or_default()
                ),
                at: sp.since,
            },
        }
    }

    fn lifecycle_mut(state: &mut crate::state::State) -> &mut crate::pr_lifecycle::OpenPr {
        match state.prs.get_mut("o/r#7").expect("a PR lifecycle") {
            crate::pr_lifecycle::PrLifecycle::Open(open) => open.as_mut(),
            crate::pr_lifecycle::PrLifecycle::Ended(_) => panic!("the PR lifecycle ended"),
        }
    }

    /// A hub state with the lead's READY verdict, the worker's durable READY and `sp` on top.
    fn with_spawn_at(sp: crate::state::Spawn, sha: &str) -> crate::state::State {
        let mut state = worker_ready(sha);
        lifecycle_mut(&mut state).review = review_state_of(&sp, sha);
        state.spawns.insert("sp".into(), sp);
        state
    }

    fn with_spawn(sp: crate::state::Spawn) -> crate::state::State {
        with_spawn_at(sp, H)
    }

    #[tokio::test]
    async fn an_unreadable_hub_refuses_the_verdict_first() {
        let f = Fake::new();
        let (r, _) = f.run_review(H, None, None, None).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("the hub is unreadable, so no `review.verdict` proves anything"),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        // --skip-review excuses a missing review, never a verdict the hub cannot prove.
        let f = Fake::new();
        let (r, _) = f
            .run_review(H, None, Some("lead reviewed it by hand"), None)
            .await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("the hub is unreadable"), "{e}");
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
    }

    #[tokio::test]
    async fn a_due_review_without_its_comment_refuses_and_names_the_reviewer() {
        let f = Fake::new();
        let state = with_spawn(reviewer_spawn(H, None));
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("agent:h/s/s-rv7-01234567"), "{e}");
        assert!(e.contains("7m"), "{e}");
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
    }

    #[tokio::test]
    async fn a_review_at_the_head_merges_and_prints_its_findings() {
        let f = Fake::new();
        let mut state = with_spawn(reviewer_running(H));
        let ready = format!("ok\nVERDICT: READY {H}");
        let review = format!("1. nit\n\nREVIEW: {} 3 findings", &H[..8]);
        f.comments(&[(&ready, "OWNER"), (&review, "MEMBER")]);
        apply_agent(
            &mut state,
            "agent:h/s/s-rv7-01234567",
            crate::event::Known::ReviewPosted(crate::event::ReviewPosted {
                repo: "o/r".into(),
                pr: 7,
                sha: H.into(),
                findings: 3,
            }),
        );
        let (r, said) = f.run_review(H, None, None, Some(&state)).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(
            said.iter()
                .any(|l| l.contains("review at 01234567: 3 findings")),
            "{said:?}"
        );
        assert!(
            said.iter()
                .any(|l| l.contains("READY at 01234567 by agent:h/s/lead")),
            "merge says who gave the verdict: {said:?}"
        );
        assert!(f.calls().contains("pr merge"), "{}", f.calls());
    }

    const RV: [&str; 2] = ["agent:h/s/rv-1", "agent:h/s/rv-2"];

    fn post(state: &mut crate::state::State, by: &str, sha: &str) {
        let body = crate::event::Known::ReviewPosted(crate::event::ReviewPosted {
            repo: "o/r".into(),
            pr: 7,
            sha: sha.into(),
            findings: 0,
        });
        apply_agent(state, by, body);
    }

    /// The lead names `who`, which is up, the reviewer.
    fn name_up(state: &mut crate::state::State, who: &str) {
        let up = state.agents.get("agent:h/s/dv-7").unwrap().clone();
        state.agents.insert(who.into(), up);
        let body = crate::event::Known::ReviewerNamed(crate::event::ReviewerNamed {
            repo: "o/r".into(),
            pr: 7,
            reviewer: who.into(),
        });
        apply_agent(state, "agent:h/s/lead", body);
    }

    /// A READY at `ready`, the lead's verdict at the head, and two reviewers of whom the second
    /// has posted at the READY's sha.
    fn one_still_reads(ready: &str) -> crate::state::State {
        let mut state = worker_ready_unjudged(ready);
        apply_lead_verdict(&mut state, crate::event::Verdict::Ready, H);
        for rv in RV {
            name_up(&mut state, rv);
        }
        post(&mut state, RV[1], ready);
        state
    }

    type Read =
        std::pin::Pin<Box<dyn std::future::Future<Output = Option<crate::state::State>> + Send>>;

    /// A hub that answers `states` one after the other, then the last for good.
    fn answers(states: Vec<Option<crate::state::State>>) -> impl Fn() -> Read + Sync {
        let asked = std::sync::atomic::AtomicUsize::new(0);
        move || {
            let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let s = states[n.min(states.len() - 1)].clone();
            Box::pin(async move { s }) as Read
        }
    }

    /// #2830: with one review there, the merge waits for the other reviewer before the gate, says
    /// for whom and until when, and is judged anew once that one has answered.
    #[tokio::test]
    async fn a_merge_waits_for_the_second_reviewer_and_heeds_what_it_says() {
        let state = one_still_reads(H);
        let f = Fake::new();
        let read = async || {
            let (r, _) = f.run_review(H, None, None, Some(&state)).await;
            r.unwrap_err().downcast::<StillRead>().unwrap()
        };
        let first = read().await;
        assert!(first.waits(), "{first}");
        let until = first.reading[0].until.format("%H:%M");
        assert_eq!(
            first.to_string(),
            format!(
                "#7: waits for the review of agent:h/s/rv-1 at 01234567, until {until} UTC at the latest"
            )
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());

        let mut posted = state.clone();
        post(&mut posted, RV[0], H);
        let mut changes = state.clone();
        let body = crate::event::Known::ReviewVerdict(crate::event::ReviewVerdict {
            repo: "o/r".into(),
            pr: 7,
            sha: H.into(),
            verdict: crate::event::Verdict::Changes,
            at_head: None,
        });
        apply_agent(&mut changes, RV[0], body);
        let mut stopped = state.clone();
        apply_agent(&mut stopped, "agent:h/s/root", tell("", "STOP", "wait"));
        for (end, refused) in [
            (posted, None),
            (changes, Some("CHANGES at 01234567")),
            (stopped, Some("unread STOP")),
        ] {
            // The hub is away once meanwhile: that ends nothing.
            let hub_now = answers(vec![Some(state.clone()), None, Some(end)]);
            let co = || bail!("no checkout");
            let a = Ask {
                gh: "false",
                repo: "o/r",
                pr: 7,
                sha: H,
                allow_pin_rewind: None,
                skip_review: None,
                caller: Some("agent:h/s/lead"),
                hub: Some(&state),
                hub_now: Some(&hub_now),
                machine: &Config::default(),
                checkout: &co,
                tick: Duration::ZERO,
                gh_limit: crate::forge::LIMIT,
                place: Place::now(),
            };
            let told = std::sync::Mutex::new(Vec::new());
            let tell = |l| told.lock().unwrap().push(l);
            let now = read().await.wait(&a, &tell).await.unwrap();
            let told = told.into_inner().unwrap();
            assert_eq!(told.len(), 1, "said once: {told:?}");
            let f = Fake::new();
            let (r, _) = f.run_review(H, None, None, Some(&now)).await;
            match refused {
                None => assert!(r.is_ok(), "{r:?}"),
                Some(why) => {
                    let e = format!("{:#}", r.unwrap_err());
                    assert!(e.contains(why), "{e}");
                    assert!(!f.calls().contains("pr merge"), "{}", f.calls());
                }
            }
        }
    }

    /// #2830: on the merge host no guard is held while it waits, so a self-update need not wait
    /// for the reviewer; it is held again after, and a host that drains meanwhile goes no further.
    #[tokio::test]
    async fn the_merge_host_holds_no_guard_while_it_waits_for_a_reviewer() {
        const WORK: &str = "merge of o/r#7";
        let state = one_still_reads(H);
        let mut posted = state.clone();
        post(&mut posted, RV[0], H);
        for drains in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let host = std::sync::Arc::new(crate::host::Host::new(
                crate::spawn::tests::host_cfg(dir.path(), dir.path().join("sock"), false),
                crate::client::Client::new(
                    "http://127.0.0.1:9",
                    "t".into(),
                    dir.path().join("spool.jsonl"),
                ),
                crate::store::Store::open(&dir.path().join("replica.db")).unwrap(),
            ));
            let (seen, end) = (
                std::sync::Arc::new(std::sync::Mutex::new(vec![])),
                posted.clone(),
            );
            let hub_now = {
                let (host, seen) = (host.clone(), seen.clone());
                move || {
                    seen.lock().unwrap().push(host.busy_work());
                    if drains {
                        let until = tokio::time::Instant::now() + Duration::from_secs(60);
                        assert!(host.drain_unless_merging("abc".into(), until));
                    }
                    let end = end.clone();
                    Box::pin(async move { Some(end) }) as Read
                }
            };
            let co = || bail!("no checkout");
            let a = Ask {
                gh: "false",
                repo: "o/r",
                pr: 7,
                sha: H,
                allow_pin_rewind: None,
                skip_review: None,
                caller: Some("agent:h/s/lead"),
                hub: Some(&state),
                hub_now: Some(&hub_now),
                machine: &Config::default(),
                checkout: &co,
                tick: Duration::ZERO,
                gh_limit: crate::forge::LIMIT,
                place: Place::now(),
            };
            let (r, _) = Fake::new().run_review(H, None, None, Some(&state)).await;
            let read = r.unwrap_err().downcast::<StillRead>().unwrap();
            let busy = host.busy_guard(WORK).unwrap();
            assert_eq!(host.busy_work(), [WORK]);
            let on = |_| {};
            let after = serve::wait_unguarded(&host, busy, WORK.into(), read, &a, &on).await;
            assert_eq!(
                *seen.lock().unwrap(),
                [Vec::<String>::new()],
                "while it waits"
            );
            assert_eq!(after.is_none(), drains);
            if let Some((busy, now)) = after {
                assert_eq!(host.busy_work(), [WORK], "the gate is guarded");
                assert!(now.is_some());
                drop(busy);
            }
        }
    }

    /// Past its time the merge goes on and names it.
    #[tokio::test]
    async fn a_reviewer_past_its_time_is_named_and_not_waited_for() {
        let mut state = one_still_reads(H);
        lifecycle_mut(&mut state).asked[0].at -= REVIEW_WAIT;
        let f = Fake::new();
        let (r, said) = f.run_review(H, None, None, Some(&state)).await;
        assert!(r.is_ok(), "{r:?}");
        let line = "#7: not waited any longer for the review of agent:h/s/rv-1 at 01234567";
        assert!(said.iter().any(|l| l.starts_with(line)), "{said:?}");
    }

    /// Asked while the gate ran: a refusal, at the look after it and at the last one.
    #[tokio::test]
    async fn a_reviewer_asked_during_the_gate_refuses_the_merge() {
        let mut clean = worker_ready(H);
        name_up(&mut clean, RV[1]);
        post(&mut clean, RV[1], H);
        let mut late = clean.clone();
        name_up(&mut late, RV[0]);
        for reads in [
            vec![Some(late.clone())],
            vec![Some(clean.clone()), Some(late.clone())],
        ] {
            let f = Fake::new();
            let hub_now = answers(reads);
            let (r, _) = f
                .run_inner(H, None, None, Some(&clean), Some(&hub_now))
                .await;
            let read = r.unwrap_err().downcast::<StillRead>().unwrap();
            assert!(!read.waits());
            assert!(
                read.to_string().contains("nothing merged: ask again"),
                "{read}"
            );
            assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        }
    }

    /// Who has said yes to this merge, by a verdict at a head past the READY or by asking for it,
    /// is not waited for; nor is a reviewer that posted at that head. The review that is due
    /// stays due.
    #[tokio::test]
    async fn nobody_is_waited_for_who_has_answered_for_what_goes_in() {
        let old = "ffffffffffffffffffffffffffffffffffffffff";
        let lead = "agent:h/s/lead";
        let root = crate::event::Known::AgentRole(crate::event::AgentRole {
            agent: "agent:h/s/root".into(),
            level: Some(crate::event::Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        // The lead, which asks and whose verdict it rests on, is a named reviewer itself.
        let mut own = worker_ready_unjudged(old);
        apply_agent(&mut own, "agent:h/s/root", root);
        apply_lead_verdict(&mut own, crate::event::Verdict::Ready, H);
        name_up(&mut own, RV[1]);
        post(&mut own, RV[1], old);
        let up = own.agents.get(RV[1]).unwrap().clone();
        own.agents.insert(lead.into(), up);
        let mut none_posted = worker_ready_unjudged(old);
        let named = crate::event::Known::ReviewerNamed(crate::event::ReviewerNamed {
            repo: "o/r".into(),
            pr: 7,
            reviewer: lead.into(),
        });
        apply_agent(&mut own, "agent:h/s/root", named.clone());
        assert!(
            lifecycle_mut(&mut own)
                .asked
                .iter()
                .any(|a| a.agent == lead),
            "the lead is asked"
        );
        // The same with a verdict of another: it is the one who asks for the merge.
        let mut asks = own.clone();
        match &mut lifecycle_mut(&mut asks).verdict {
            crate::pr_lifecycle::VerdictState::Ready { by, .. } => *by = "agent:h/s/root".into(),
            v => panic!("{v:?}"),
        }
        lifecycle_mut(&mut asks)
            .asked
            .iter_mut()
            .for_each(|a| a.said.retain(|s| s != H));
        let mut at_head = one_still_reads(old);
        post(&mut at_head, RV[0], H);
        let mut elsewhere = one_still_reads(old);
        post(&mut elsewhere, RV[0], &"e".repeat(40));
        for (state, merges) in [
            (own, true),
            (asks, true),
            (at_head, true),
            (elsewhere, false),
        ] {
            let f = Fake::new();
            let (r, _) = f.run_review(H, None, None, Some(&state)).await;
            assert_eq!(r.is_ok(), merges, "{r:?}");
        }
        // Its verdict is no review: the one that is due still refuses, and names who was asked.
        apply_lead_verdict(&mut none_posted, crate::event::Verdict::Ready, H);
        for rv in RV {
            name_up(&mut none_posted, rv);
        }
        let f = Fake::new();
        let (r, _) = f.run_review(H, None, None, Some(&none_posted)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("review at ffffffff is due from agent:h/s/rv-1, agent:h/s/rv-2, asked"),
            "{e}"
        );
    }

    #[test]
    fn a_brake_is_about_one_pull_request_unless_it_names_another() {
        for (text, another) in [
            ("wait", false),
            ("not #7 yet", false),
            ("o/r#pr7, please", false),
            ("neither #7 nor #8", true),
            ("#pr8 first", true),
            ("# 8", false),
        ] {
            assert_eq!(names_another(text, 7), another, "{text}");
        }
    }

    /// #1388: who waits reads once that the host is silent, and again once it is known to be off.
    #[test]
    fn who_waits_reads_once_that_the_host_says_nothing() {
        let mut s = crate::state::State::default();
        let merge = serde_json::from_value(json!({
            "request": {"repo": "o/r", "pr": 7, "sha": "abcdef1", "host": "h"},
            "by": "a", "project": "p", "since": Utc::now()}))
        .unwrap();
        s.merges.insert("m".into(), merge);
        let mut said = None;
        let mut at = |asked_s, heard_s| {
            s.untaken.clear();
            if let Some(asked_s) = asked_s {
                let u = crate::state::Untaken {
                    asked_s,
                    heard_s: Some(heard_s),
                };
                s.untaken.insert("m".into(), u);
            }
            no_word(&mut said, &s, "m")
        };
        assert_eq!(at(None, 0), None, "under five minutes");
        assert!(at(Some(300), 10).unwrap().contains("h is up"));
        assert_eq!(at(Some(360), 20), None, "not at each poll");
        assert!(at(Some(540), 200).unwrap().contains("h is off or cut off"));
        assert_eq!(at(None, 0), None, "it took the merge up");
    }

    /// #2830: when the asker's time ends first it reads what still runs, never a bare time-out.
    #[test]
    fn an_asker_whose_time_ends_reads_what_still_runs() {
        use crate::event::MergeWait;
        use crate::state::MergeRun;
        let now = Utc::now();
        let mut merge: crate::state::Merge = serde_json::from_value(json!({
            "request": {"repo": "o/r", "pr": 7, "sha": "abcdef1", "host": "h"},
            "by": "a", "project": "p", "since": now}))
        .unwrap();
        let mut state = worker_ready(H);
        let mut left = Unanswered::default();
        left.look(&state, Some(&merge), now);
        assert!(left.says("m").contains("h, which is up, said nothing"));
        merge.run = MergeRun::Requested {
            why: Some(MergeWait::Other { text: "x".into() }),
        };
        left.look(&state, Some(&merge), now);
        assert!(left.says("m").contains("on h it waits: x. It goes on"));
        merge.run = MergeRun::Running;
        left.look(&state, Some(&merge), now);
        left.look(&state, Some(&merge), now + chrono::Duration::minutes(1));
        let says = left.says("m");
        let at = now.format("%H:%M");
        assert_eq!(
            says,
            format!(
                "not merged yet after 75 min: the gate of #7 runs on h since {at} UTC. It goes on without you; `agent-fleet ps` shows it"
            )
        );
        state.hosts.get_mut("h").unwrap().ts = now - chrono::Duration::hours(1);
        left.look(&state, Some(&merge), now);
        assert!(left.says("m").contains("the host may be down"));
    }

    #[tokio::test]
    async fn a_retire_older_than_the_reviewers_spawn_does_not_make_it_gone() {
        let f = Fake::new();
        let sp = reviewer_spawn(H, None);
        let agent = sp.request.agent.clone();
        let since = sp.since;
        let mut state = with_spawn(sp);
        let old = crate::state::Retire::requested(
            crate::event::RetireRequested {
                agent,
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            },
            "agent:h/s/me".into(),
            "p".into(),
            since - chrono::Duration::hours(1),
            None,
        )
        .answered(crate::event::RetireOutcome::Retired);
        state.retires.insert("r".into(), old);
        let (r, said) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("is due from"), "{e} {said:?}");
    }

    /// A reviewer whose pane closed, never retired and never back past `GONE_AFTER`, does not
    /// hold the merge forever; while it may still come back, it does.
    #[tokio::test]
    async fn a_reviewer_down_past_gone_after_merges_with_the_missing_note() {
        let f = Fake::new();
        let sp = reviewer_spawn(
            H,
            Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/s-rv7-01234567".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        );
        let task = crate::state::task_of(&sp);
        let mut state = with_spawn(sp);
        state.spawns.get_mut("sp").unwrap().since = chrono::Utc::now() - chrono::Duration::hours(1);
        let down = chrono::Utc::now() - crate::state::GONE_AFTER + chrono::Duration::minutes(1);
        if let crate::pr_lifecycle::ReviewState::Running { down_since, .. } =
            &mut lifecycle_mut(&mut state).review
        {
            *down_since = Some(down);
        }
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("is due from agent:h/s/s-rv7-01234567"), "{e}");
        if let crate::pr_lifecycle::ReviewState::Running { down_since, .. } =
            &mut lifecycle_mut(&mut state).review
        {
            *down_since = Some(down - chrono::Duration::minutes(2));
        }
        let (r, said) = f.run_review(H, None, None, Some(&state)).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(
            said.iter()
                .any(|l| l.contains("review missing") && l.contains("its agent is down")),
            "{said:?}"
        );
        assert!(f.calls().contains("pr merge"), "{}", f.calls());
        // A handoff moved its task to a replacement that is up: that one still reviews.
        let (f, mut state) = (Fake::new(), state);
        let next = "agent:h/s/cx-rv7-01234567";
        state.agents.insert(
            next.into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "kind": null, "pane": null, "state": "working",
                "since": chrono::Utc::now(), "worked": null, "finished": null,
                "session": "x", "usage": null
            }))
            .unwrap(),
        );
        state.tasks.insert(
            task.clone(),
            serde_json::from_value(serde_json::json!({
                "project": "r", "title": "review", "url": null,
                "phase": {
                    "kind": "owned", "owner": next, "assignment": "h1",
                    "assigned_at": chrono::Utc::now(), "sub": "working"
                },
                "since": chrono::Utc::now(), "lead": null,
                "blocked_by": [], "handoffs": ["h1"]
            }))
            .unwrap(),
        );
        let replacement: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "cx-rv7-01234567", "agent": next, "host": "h", "session": "s",
            "repo": "o/r", "branch": "cx-rv7-01234567", "profile": "sonnet", "brief": "",
            "replaces": "agent:h/s/s-rv7-01234567", "why": "handoff"
        }))
        .unwrap();
        let spawn = crate::event::Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            crate::event::Known::SpawnRequested(Box::new(replacement)),
        );
        let spawn_id = spawn.id.clone();
        state.apply(&spawn.into_event());
        let result = crate::event::Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            crate::event::Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: next.into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&spawn_id)
        .into_event();
        state.apply(&result);
        let assignment = crate::event::Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            },
            "r",
            crate::event::Known::TaskAssigned(crate::event::TaskAssigned {
                agent: next.into(),
                lead: None,
                expect: None,
            }),
        )
        .task(&task)
        .into_event();
        state.apply(&assignment);
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains(&format!("is due from {next}")), "{e}");
    }

    #[tokio::test]
    async fn a_failed_reviewer_spawn_merges_with_the_missing_note() {
        let f = Fake::new();
        let mut sp = reviewer_spawn(H, None);
        sp.set_result_for_test(Some(crate::event::SpawnResult {
            branch: None,
            agent: sp.request.agent.clone(),
            ok: false,
            pane: None,
            worktree: None,
            error: Some("no pane".into()),
            model: None,
        }));
        let state = with_spawn(sp);
        let (r, said) = f.run_review(H, None, None, Some(&state)).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(
            said.iter()
                .any(|l| l.contains("review missing") && l.contains("spawn failed")),
            "{said:?}"
        );
        assert!(f.calls().contains("pr merge"), "{}", f.calls());
    }

    #[tokio::test]
    async fn skip_review_merges_posts_the_reason_and_logs_it_on_merge_done() {
        let f = Fake::new();
        let state = with_spawn(reviewer_spawn(H, None));
        let (r, said) = f
            .run_review(H, None, Some("lead reviewed it by hand"), Some(&state))
            .await;
        assert!(r.is_ok(), "{r:?}");
        assert!(
            said.iter()
                .any(|l| l.contains("review skipped") && l.contains("lead reviewed it by hand")),
            "{said:?}"
        );
        let posts = std::fs::read_to_string(f.dir.path().join("comment_posts")).unwrap();
        assert!(posts.contains("lead reviewed it by hand"), "{posts}");
        assert!(f.calls().contains("pr merge"), "{}", f.calls());
        let done = done(
            "o/r",
            7,
            Merged {
                head: H.into(),
                commit: Some("m1".into()),
                already: false,
                title: None,
            },
            Some("lead reviewed it by hand"),
        );
        assert_eq!(
            done.skip_review.as_deref(),
            Some("lead reviewed it by hand")
        );
    }

    /// A worker spawn, its fresh READY and a lead's verdict at `H` in the hub state.
    fn worker_ready_state(profile_toml: &str) -> (Fake, crate::state::State) {
        let f = Fake::new();
        f.put("fleet.toml", profile_toml);
        let mut state = worker_ready(H);
        let age = chrono::Duration::minutes(2);
        {
            let open = lifecycle_mut(&mut state);
            if let Some(ready) = &mut open.ready {
                ready.at -= age;
            }
            if let crate::pr_lifecycle::ReviewState::Due { since, .. } = &mut open.review {
                *since -= age;
            }
        }
        (f, state)
    }

    #[tokio::test]
    async fn a_fresh_ready_whose_reviewer_spawn_is_not_written_yet_refuses() {
        let (f, state) = worker_ready_state(
            "brief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        );
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("agent:h/s/s-rv7-01234567"), "{e}");
        assert!(e.contains("2m"), "{e}");
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
    }

    /// #616: a worker whose tree is of another repository than the PR's cannot lend that tree,
    /// so the reviewer is a fresh one on the worker's host and the gate waits for it.
    #[tokio::test]
    async fn a_fresh_ready_from_a_tree_of_another_repository_waits_for_a_fresh_reviewer() {
        let (f, mut state) = worker_ready_state(
            "brief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        );
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/super".into();
            }
        }
        state
            .hosts
            .get_mut("h")
            .unwrap()
            .repos
            .push("o/super".into());
        f.put("super.toml", "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n");
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("review at 01234567 is due from agent:h/s/s-rv7-01234567"),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
    }

    /// #623: the worker repository's fleet.toml decides the review that is due. One that cannot
    /// be fetched or parsed refuses the merge as misplaced instead of finding no review due; none
    /// at all leaves the PR repository's profiles, as before.
    #[tokio::test]
    async fn a_worker_repository_whose_fleet_toml_is_unreadable_refuses_and_a_missing_one_falls_back()
     {
        const PR_CFG: &str = "brief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n";
        for (file, name, due) in [
            ("super.toml", "not [ valid toml", false),
            ("super_err", "gh: HTTP 500", false),
            ("", "", true),
        ] {
            let (f, mut state) = worker_ready_state(PR_CFG);
            for sp in state.spawns.values_mut() {
                if sp.request.name == "dv-7" {
                    sp.request.repo = "o/super".into();
                }
            }
            state
                .hosts
                .get_mut("h")
                .unwrap()
                .repos
                .push("o/super".into());
            if !file.is_empty() {
                f.put(file, name);
            }
            let (r, _) = f.run_review(H, None, None, Some(&state)).await;
            let e = format!("{:#}", r.unwrap_err());
            if due {
                assert!(e.contains("is due from agent:h/s/s-rv7-01234567"), "{e}");
            } else {
                assert!(e.contains("cannot be placed"), "{file}: {e}");
                assert!(
                    e.contains("o/super's .agent-fleet/fleet.toml cannot be read"),
                    "{e}"
                );
            }
            assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        }
    }

    /// #756: the merge gate judges the same fresh tree as the reviewer spawn: a PR in a submodule
    /// repository of the worker's tree is not reviewed in that checkout, so the trust of the
    /// submodule's path does not decide.
    #[test]
    fn a_due_review_in_a_worktree_submodule_waits_for_its_reviewer() {
        let (_d, tree, _sub, sha) = submodule_tree();
        let mut state = submodule_ready(&tree, &sha);
        let cfg = review_config_of(
            "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/sub", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "the host can spawn the reviewer in a fresh tree"
        );
        state.hosts.get_mut("h").unwrap().claude_untrusted = Some(vec!["o/sub".into()]);
        assert!(
            matches!(
                due_t(&state, "o/sub", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "the reviewer opens a fresh tree, not the submodule checkout"
        );
    }

    /// The gate mirrors the spawn's stale-checkout fallback: a submodule at another commit is
    /// not borrowed, so the fresh placement decides instead.
    #[test]
    fn a_due_review_whose_submodule_checkout_is_stale_keeps_the_fresh_judgment() {
        let (_d, tree, _sub, sha) = submodule_tree();
        assert_ne!(
            sha, H,
            "the fixture must not accidentally use the READY sha"
        );
        let mut state = submodule_ready(&tree, H);
        let cfg = review_config_of(
            "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/sub", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "a fresh tree can start while its checkout repository is trusted"
        );
        state.hosts.get_mut("h").unwrap().claude_untrusted = Some(vec!["o/super".into()]);
        assert!(
            matches!(
                due_t(&state, "o/sub", 7, &cfg, Utc::now()),
                Some(ReviewDue::Misplaced { .. })
            ),
            "the fresh tree would be of untrusted o/super here, so no reviewer can start"
        );
    }

    /// A pin away cannot use the worker's local submodule checkout. Even with that checkout at
    /// the PR commit, the gate predicts the pinned fresh reviewer.
    #[test]
    fn a_due_review_pinned_elsewhere_does_not_borrow_a_worktree_submodule() {
        let (_d, tree, _sub, sha) = submodule_tree();
        let mut state = submodule_ready(&tree, &sha);
        state.hosts.insert(
            "h2".into(),
            serde_json::from_value(json!({
                "disk_free": 1, "disk_total": 1, "agents": 0, "repos": ["o/super"],
                "claude_untrusted": [], "ts": chrono::Utc::now(),
            }))
            .unwrap(),
        );
        let cfg = review_config_of(
            "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\nhost = \"h2\"\n",
        )
        .unwrap();
        match due_t(&state, "o/sub", 7, &cfg, Utc::now()) {
            Some(ReviewDue::Waiting { agent, spawned, .. }) => {
                assert_eq!(agent, format!("agent:h2/s/s-rv7-{}", &sha[..8]));
                assert!(!spawned);
            }
            got => panic!("{got:?}"),
        }
    }

    /// A merge running away from the worker cannot inspect the worker's tree for a borrowed
    /// submodule checkout. It still judges the fresh cross-repository placement, so a placement
    /// that can never start is missing rather than waiting without a bound.
    #[test]
    fn a_due_review_in_a_foreign_workers_tree_keeps_the_fresh_missing_judgment() {
        let mut state = worker_ready(H);
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/super".into();
            }
        }
        let open = state.prs.remove("o/r#7").unwrap();
        state.prs.insert("o/sub#7".into(), open);
        let cfg = review_config_of(
            "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/sub", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "a fresh tree can start while it is trusted"
        );
        state.hosts.get_mut("h").unwrap().claude_untrusted = Some(vec!["o/super".into()]);
        assert!(
            matches!(
                due_t(&state, "o/sub", 7, &cfg, Utc::now()),
                Some(ReviewDue::Misplaced { .. })
            ),
            "the fresh tree would be of untrusted o/super here, so no reviewer can start"
        );
    }

    /// #616: a review profile's pin is honored by giving the reviewer its own tree on that host,
    /// not by refusing because the author's tree is elsewhere.
    #[test]
    fn a_due_review_whose_profile_is_pinned_elsewhere_waits_on_that_host() {
        let mut state = worker_ready(H);
        state.hosts.insert(
            "h2".into(),
            serde_json::from_value(json!({
                "disk_free": 1, "disk_total": 1, "agents": 0, "repos": ["o/r"],
                "claude_untrusted": [], "ts": chrono::Utc::now(),
            }))
            .unwrap(),
        );
        let cfg = review_config_of(
            "[profiles.devin]
kind = \"devin\"
review = \"sonnet\"
[profiles.sonnet]
kind = \"claude\"
prefix = \"s-\"
host = \"h2\"
",
        )
        .unwrap();
        match due_t(&state, "o/r", 7, &cfg, Utc::now()) {
            Some(ReviewDue::Waiting { agent, spawned, .. }) => {
                assert_eq!(agent, "agent:h2/s/s-rv7-01234567");
                assert!(!spawned);
            }
            got => panic!("{got:?}"),
        }
    }

    /// `review::want` chooses the checkout by the host that will run the reviewer, not by the
    /// host that writes its spawn; the gate's prediction must make the same choice.
    #[test]
    fn a_pinned_cross_repository_review_is_predicted_in_the_repository_its_pin_connects() {
        let mut state = worker_ready(H);
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/super".into();
            }
        }
        lifecycle_mut(&mut state).ready.as_mut().unwrap().repo = Some("o/super".into());
        for (host, repos) in [("h", vec!["o/r"]), ("h2", vec!["o/super"])] {
            state.hosts.insert(
                host.into(),
                serde_json::from_value(json!({
                    "disk_free": 1, "disk_total": 1, "agents": 0, "repos": repos,
                    "claude_untrusted": [], "ts": chrono::Utc::now(),
                }))
                .unwrap(),
            );
        }
        let cfg = review_config_of(
            "[profiles.devin]
kind = \"devin\"
review = \"sonnet\"
[profiles.sonnet]
kind = \"claude\"
prefix = \"s-\"
host = \"h2\"
",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "h2 can open o/super and fetch o/r there"
        );
    }

    /// #623: the reviewer `merge` names comes from the same `review::route` as the spawn: the PR
    /// repository's profile when the writer has it connected, else the worker's repository's,
    /// even when the two define the profile differently.
    #[test]
    fn the_predicted_reviewer_profile_follows_the_checkout_review_want_spawns_in() {
        let mut state = worker_ready(H);
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/super".into();
            }
        }
        lifecycle_mut(&mut state).ready.as_mut().unwrap().repo = Some("o/super".into());
        let profiles = |prefix: &str| {
            format!(
                "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"{prefix}\"\n"
            )
        };
        let mut cfg = review_config_of(&profiles("p-")).unwrap();
        cfg.others.insert(
            "o/super".into(),
            review_config_of(&profiles("w-")).unwrap().profiles,
        );
        for (repos, want) in [
            (vec!["o/super"], "w-rv7-"),
            (vec!["o/super", "o/r"], "p-rv7-"),
        ] {
            state.hosts.insert(
                "h".into(),
                serde_json::from_value(json!({
                    "disk_free": 1, "disk_total": 1, "agents": 0, "repos": repos,
                    "ts": chrono::Utc::now(),
                }))
                .unwrap(),
            );
            let Some(ReviewDue::Waiting { agent, .. }) = due_t(&state, "o/r", 7, &cfg, Utc::now())
            else {
                panic!("a reviewer is due");
            };
            assert!(agent.starts_with(&format!("agent:h/s/{want}")), "{agent}");
        }
    }

    /// The PR repository is a choice only when the writer can read its fleet.toml and the
    /// reviewer host can open it; otherwise the fresh tree is of the worker's repository.
    #[test]
    fn a_cross_repository_review_needs_the_pr_repo_connected_on_both_hosts() {
        let mut state = worker_ready(H);
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/super".into();
            }
        }
        lifecycle_mut(&mut state).ready.as_mut().unwrap().repo = Some("o/super".into());
        for (host, repos, untrusted) in [
            ("h", vec!["o/super"], vec![]),
            ("h2", vec!["o/super", "o/r"], vec!["o/r"]),
        ] {
            state.hosts.insert(
                host.into(),
                serde_json::from_value(json!({
                    "disk_free": 1, "disk_total": 1, "agents": 0, "repos": repos,
                    "claude_untrusted": untrusted, "ts": chrono::Utc::now(),
                }))
                .unwrap(),
            );
        }
        let cfg = review_config_of(
            "[profiles.devin]
kind = \"devin\"
review = \"sonnet\"
[profiles.sonnet]
kind = \"claude\"
prefix = \"s-\"
host = \"h2\"
",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "o/super is trusted on h2 even though o/r is not"
        );
    }

    /// GitHub slugs compare case-insensitively, and the spawn is written in the executing
    /// host's own spelling (#629), so a pin that spells the repository differently still places.
    #[test]
    fn a_cross_repository_checkout_takes_the_executing_hosts_spelling() {
        let mut state = worker_ready(H);
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/super".into();
            }
        }
        lifecycle_mut(&mut state).ready.as_mut().unwrap().repo = Some("o/super".into());
        for (host, repos) in [("h", vec!["O/R"]), ("h2", vec!["o/r"])] {
            state.hosts.insert(
                host.into(),
                serde_json::from_value(json!({
                    "disk_free": 1, "disk_total": 1, "agents": 0, "repos": repos,
                    "claude_untrusted": [], "ts": chrono::Utc::now(),
                }))
                .unwrap(),
            );
        }
        let cfg = review_config_of(
            "[profiles.devin]
kind = \"devin\"
review = \"sonnet\"
[profiles.sonnet]
kind = \"claude\"
prefix = \"s-\"
host = \"h2\"
",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "h2 connects the repository, spelled its own way"
        );
    }

    /// #616: the worker's host writes the reviewer spawn even when the reviewer will run on the
    /// pinned host; the pre-spawn refusal must send the operator to the writer's log.
    #[tokio::test]
    async fn a_pinned_reviews_missing_spawn_names_the_worker_host_as_owing_it() {
        let (f, mut state) = worker_ready_state(
            "brief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\nhost = \"h2\"\n",
        );
        state.hosts.insert(
            "h2".into(),
            serde_json::from_value(json!({
                "disk_free": 1, "disk_total": 1, "agents": 0, "repos": ["o/r"],
                "claude_untrusted": [], "ts": chrono::Utc::now(),
            }))
            .unwrap(),
        );
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("agent:h2/s/s-rv7-01234567"), "{e}");
        assert!(e.contains("host h owes it"), "{e}");
        assert!(!e.contains("host h2 owes it"), "{e}");
    }

    /// Once any reviewer spawn is written, that lifecycle evidence gates the merge even when
    /// this PR repository's fleet.toml is too old to explain the review routing again.
    #[test]
    fn a_written_reviewer_gates_even_when_the_pr_config_no_longer_names_it() {
        let state = with_spawn(reviewer_spawn(H, None));
        let cfg = review_config_of(
            "[profiles.devin]
kind = \"devin\"
",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { spawned: true, .. })
            ),
            "the written spawn is the evidence"
        );
    }

    /// #569: a worker with no tree of its own gets no reviewer (`review::want`), so the gate
    /// says so at once.
    #[tokio::test]
    /// #713: the light form is the universal fallback, so a worker whose tree is unknown no
    /// longer makes the review impossible — it is owed like any other, and the gate waits.
    async fn a_fresh_ready_from_a_worker_with_no_tree_waits_for_the_light_reviewer() {
        let (f, mut state) = worker_ready_state(
            "brief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        );
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.set_result_for_test(None);
            }
        }
        let (r, said) = f.run_review(H, None, None, Some(&state)).await;
        assert!(r.is_err(), "{r:?}");
        assert!(
            format!("{said:?}{r:?}").contains("review at"),
            "{said:?} {r:?}"
        );
    }

    /// #487: a claude reviewer no host can take never starts, so the gate says so at once
    /// instead of waiting the READY's hour on an agent that will not exist.
    #[tokio::test]
    async fn a_fresh_ready_whose_claude_reviewer_has_no_host_refuses_as_misplaced_not_waived() {
        let (f, mut state) = worker_ready_state(
            "brief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        );
        let host = serde_json::json!({
            "disk_free": 1, "disk_total": 1, "agents": 0, "repos": ["o/r"],
            "claude_untrusted": ["o/r"], "ts": chrono::Utc::now(),
        });
        state
            .hosts
            .insert("h".into(), serde_json::from_value(host).unwrap());
        let (r, said) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("cannot be placed") && e.contains("no reviewer host"),
            "{e} {said:?}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());
    }

    /// #1332: a host that has not said which repositories it serves is asked again shortly; a
    /// missing profile or a repository it does not connect is the configuration's.
    #[tokio::test]
    async fn a_host_that_has_not_reported_its_repos_is_no_missing_profile() {
        const WORKER: &str = "brief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\nreview = \"sonnet\"\n";
        const REVIEWER: &str = "[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n";
        let both = format!("{WORKER}{REVIEWER}");
        let pinned = format!("{both}host = \"h2\"\n");
        let known = json!({ "repos": ["o/r"], "claude_untrusted": [] });
        let silent = json!({});
        for (toml, h, h2, says, later) in [
            (
                &both,
                &silent,
                None,
                "host h has not reported its repositories",
                true,
            ),
            (
                &pinned,
                &known,
                Some(&silent),
                "host h2 has not reported its repositories",
                true,
            ),
            (
                &WORKER.to_string(),
                &silent,
                None,
                "no reviewer profile \"sonnet\" in o/r's fleet.toml",
                false,
            ),
            (
                &both,
                &json!({ "claude_untrusted": [] }),
                None,
                "h does not connect o/r",
                false,
            ),
        ] {
            let (f, mut state) = worker_ready_state(toml);
            for (name, more) in [("h", Some(h)), ("h2", h2)] {
                let Some(more) = more else { continue };
                let mut host = json!({
                    "disk_free": 1, "disk_total": 1, "agents": 0, "ts": chrono::Utc::now(),
                });
                for (k, v) in more.as_object().unwrap() {
                    host[k] = v.clone();
                }
                state
                    .hosts
                    .insert(name.into(), serde_json::from_value(host).unwrap());
            }
            let (r, _) = f.run_review(H, None, None, Some(&state)).await;
            let e = format!("{:#}", r.unwrap_err());
            assert!(e.contains(says), "{says}: {e}");
            assert_eq!(e.contains("try again shortly"), later, "{e}");
            assert_eq!(e.contains("fix the configuration"), !later, "{e}");
            assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        }
    }

    /// #616: when a cross-repository PR's own repository is connected and knows the reviewer,
    /// `review::want` makes the fresh tree there. Claude's trust question is therefore about
    /// that checkout, not about the worker repository the reviewer never opens.
    #[test]
    fn a_cross_repository_claude_review_is_trusted_by_the_tree_it_checks_out() {
        let mut state = worker_ready(H);
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/super".into();
            }
        }
        lifecycle_mut(&mut state).ready.as_mut().unwrap().repo = Some("o/super".into());
        let host = serde_json::json!({
            "disk_free": 1, "disk_total": 1, "agents": 0, "repos": ["o/r", "o/super"],
            "claude_untrusted": ["o/super"], "ts": chrono::Utc::now(),
        });
        state
            .hosts
            .insert("h".into(), serde_json::from_value(host).unwrap());
        let cfg = review_config_of(
            "[profiles.devin]
kind = \"devin\"
review = \"sonnet\"
[profiles.sonnet]
kind = \"claude\"
prefix = \"s-\"
",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "o/r is trusted on h even though the worker's o/super is not"
        );
    }

    #[test]
    fn a_due_review_falls_back_to_the_workers_repo_when_the_pr_repo_lacks_the_reviewer_profile() {
        let mut state = worker_ready(H);
        lifecycle_mut(&mut state).ready.as_mut().unwrap().repo = Some("o/worker".into());
        for sp in state.spawns.values_mut() {
            if sp.request.name == "dv-7" {
                sp.request.repo = "o/worker".into();
            }
        }
        let host = serde_json::json!({
            "disk_free": 1, "disk_total": 1, "agents": 0, "repos": ["o/r"],
            "claude_untrusted": ["o/r"], "ts": chrono::Utc::now(),
        });
        state
            .hosts
            .insert("h".into(), serde_json::from_value(host).unwrap());
        let cfg = review_config_of(
            "[profiles.devin]
kind = \"devin\"
review = \"sonnet\"
",
        )
        .unwrap();
        let mut cfg = cfg;
        cfg.others.insert(
            "o/worker".into(),
            review_config_of(
                "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\n",
            )
            .unwrap()
            .profiles,
        );
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Waiting { .. })
            ),
            "review::want places the reviewer in the worker's repo here"
        );
    }

    #[test]
    fn a_running_review_whose_reviewer_host_is_stale_is_missing_not_waiting_forever() {
        let sp = reviewer_spawn(
            H,
            Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/s-rv7-01234567".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        );
        let mut state = with_spawn(sp);
        state.hosts.get_mut("h").unwrap().ts =
            chrono::Utc::now() - crate::doctor::HOST_LIVE - chrono::Duration::seconds(1);
        let cfg = review_config_of(
            "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Gone { .. })
            ),
            "a reviewer host silent past its liveness window cannot still post the review"
        );
    }

    #[test]
    fn a_running_review_whose_reviewer_host_never_reported_is_missing_after_the_window() {
        let sp = reviewer_spawn(
            H,
            Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/s-rv7-01234567".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: None,
                error: None,
                model: None,
            }),
        );
        let mut state = with_spawn(sp);
        state.hosts.clear();
        let older = chrono::Utc::now() - crate::doctor::HOST_LIVE - chrono::Duration::seconds(1);
        match &mut lifecycle_mut(&mut state).review {
            crate::pr_lifecycle::ReviewState::Running { since, .. } => *since = older,
            _ => panic!("not running"),
        }
        let cfg = review_config_of(
            "[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Gone { .. })
            ),
            "a reviewer host with no liveness evidence at all cannot be waited on forever"
        );
    }

    #[test]
    fn a_due_review_whose_worker_host_is_stale_is_missing_not_waiting_forever() {
        let mut state = worker_ready(H);
        let host = serde_json::json!({
            "disk_free": 1, "disk_total": 1, "agents": 0, "repos": ["o/r"],
            "ts": chrono::Utc::now() - chrono::Duration::minutes(11),
        });
        state
            .hosts
            .insert("h".into(), serde_json::from_value(host).unwrap());
        let cfg = review_config_of(
            "[profiles.devin]
kind = \"devin\"
review = \"sonnet\"
[profiles.sonnet]
kind = \"claude\"
prefix = \"s-\"
",
        )
        .unwrap();
        assert!(
            matches!(
                due_t(&state, "o/r", 7, &cfg, Utc::now()),
                Some(ReviewDue::Gone { .. })
            ),
            "a dead worker host cannot ever write this reviewer"
        );
    }

    #[tokio::test]
    async fn a_fresh_ready_from_a_profile_without_review_changes_nothing() {
        let (f, state) = worker_ready_state(
            "brief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\n",
        );
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(f.calls().contains("pr merge"), "{}", f.calls());
    }

    #[tokio::test]
    async fn a_moved_head_a_missing_verdict_or_red_checks_refuse_and_merge_nothing() {
        async fn refused(f: Fake, sha: &str, says: &str) {
            let e = format!("{:#}", f.run(sha, None).await.0.unwrap_err());
            assert!(e.contains(says), "{e}");
            assert!(!f.calls().contains("pr merge"), "{}", f.calls());
        }
        refused(Fake::new(), "abcdef12", "head moved").await;
        refused(Fake::new(), "xyz", "not a sha").await;

        // No verdict on the hub: comments are the trail only, whatever they say (#434).
        let f = Fake::new();
        let (r, _) = f
            .run_review(H, None, None, Some(&crate::state::State::default()))
            .await;
        assert!(format!("{:#}", r.unwrap_err()).contains("no verdict on the hub"));
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());

        // A kept CHANGES — a veto anyone may write — stops the merge (#434).
        let f = Fake::new();
        let (r, _) = f
            .run_review(
                H,
                None,
                None,
                Some(&verdict_state_at(crate::event::Verdict::Changes, H)),
            )
            .await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("CHANGES at") && e.contains("by agent:h/s/lead"),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"), "{}", f.calls());

        let f = Fake::new();
        f.put("config_err", "gh: Server Error (HTTP 500)");
        refused(f, H, "HTTP 500").await;

        let f = Fake::new();
        f.put("checks", r#"[{"name":"build","bucket":"skipping"}]"#);
        refused(f, H, "no required checks").await;

        let f = Fake::new();
        f.put(
            "checks",
            r#"[{"name":"build","bucket":"pass"},{"name":"x","bucket":"weird"}]"#,
        );
        refused(f, H, "REQUIRED CHECK FAILED: x").await;

        let f = Fake::new();
        f.put("checks", r#"[{"name":"build","bucket":"fail"}]"#);
        f.put("checks_rc", "1");
        refused(f, H, "REQUIRED CHECK FAILED: build").await;

        let f = Fake::new();
        f.put("checks", r#"[{"name":"build","bucket":"pending"}]"#);
        f.put("checks_rc", "8");
        refused(f, H, "still running").await;

        let f = Fake::new();
        f.put("checks", "[]");
        refused(f, H, "no required checks").await;

        let f = Fake::new();
        f.put("checks", "");
        f.put("checks_rc", "1");
        refused(f, H, "unreadable").await;

        // gh's real answer for a repository with no checks: exit 1, empty stdout, stderr only.
        for said in [
            "no checks reported on the 'main' branch",
            "no required checks reported on the 'main' branch",
        ] {
            let f = Fake::new();
            f.put("checks", "");
            f.put("checks_rc", "1");
            f.put("checks_err", said);
            refused(f, H, "no [merge] gate and no required checks").await;
        }
    }

    #[tokio::test]
    async fn a_required_check_cancelled_before_any_step_ran_is_rerun_once() {
        let cancelled = r#"[{"name":"build","bucket":"cancel","link":"https://github.com/o/r/actions/runs/8/job/9"}]"#;
        let queued = r#"{"conclusion":"cancelled","steps":[]}"#;
        // Cancelled in the queue (#320): its job is re-run once, and its pass merges.
        let f = Fake::new();
        f.put("checks", cancelled);
        f.put("checks_rc", "1");
        f.put("job", queued);
        f.put("checks2", r#"[{"name":"build","bucket":"pass"}]"#);
        let (r, said) = f.run(H, None).await;
        r.unwrap();
        assert!(
            f.calls()
                .contains("api -X POST repos/o/r/actions/jobs/9/rerun")
        );
        assert!(
            said.iter()
                .any(|l| l.contains("build was cancelled before any step ran")),
            "{said:?}"
        );
        // Only once: its new attempt (job 10) cancelled again, it blocks.
        let f = Fake::new();
        f.put("checks", cancelled);
        f.put("checks_rc", "1");
        f.put("job", queued);
        f.put("checks2", &cancelled.replace("job/9", "job/10"));
        let e = format!("{:#}", f.run(H, None).await.0.unwrap_err());
        assert!(e.contains("REQUIRED CHECK FAILED: build"), "{e}");
        assert_eq!(f.calls().matches("/rerun").count(), 1, "{}", f.calls());
        // No re-run while another required check still runs (GitHub refuses one mid-run).
        let f = Fake::new();
        f.put(
            "checks",
            r#"[{"name":"build","bucket":"cancel","link":"https://github.com/o/r/actions/runs/8/job/9"},{"name":"test","bucket":"pending","link":"https://github.com/o/r/actions/runs/8/job/11"}]"#,
        );
        f.put("checks_rc", "1");
        f.put("job", queued);
        let e = format!("{:#}", f.run(H, None).await.0.unwrap_err());
        assert!(e.contains("still running"), "{e}");
        assert!(!f.calls().contains("/rerun"), "{}", f.calls());
        // Two checks named alike, one failed for real: refused, nothing re-run.
        let f = Fake::new();
        f.put(
            "checks",
            r#"[{"name":"build","bucket":"cancel","link":"https://github.com/o/r/actions/runs/8/job/9"},{"name":"build","bucket":"fail","link":"https://github.com/o/r/actions/runs/7/job/5"}]"#,
        );
        f.put("checks_rc", "1");
        f.put("job", queued);
        let e = format!("{:#}", f.run(H, None).await.0.unwrap_err());
        assert!(e.contains("REQUIRED CHECK FAILED"), "{e}");
        assert!(!f.calls().contains("/rerun"), "{}", f.calls());
        // A job whose own steps ran and was then cancelled is a real signal: no re-run.
        let f = Fake::new();
        f.put("checks", cancelled);
        f.put("checks_rc", "1");
        f.put(
            "job",
            r#"{"conclusion":"cancelled","steps":[{"name":"Set up job","conclusion":"success"},{"name":"cargo test","conclusion":"cancelled"},{"name":"checkout","conclusion":"success"}]}"#,
        );
        let e = format!("{:#}", f.run(H, None).await.0.unwrap_err());
        assert!(e.contains("REQUIRED CHECK FAILED: build"), "{e}");
        assert!(!f.calls().contains("/rerun"), "{}", f.calls());
    }

    #[test]
    fn a_job_never_ran_when_no_step_of_its_own_finished() {
        let job = |steps: &str| -> Value {
            serde_json::from_str(&format!(r#"{{"conclusion":"cancelled","steps":{steps}}}"#))
                .unwrap()
        };
        assert!(never_ran(&job("[]")));
        assert!(never_ran(&job(
            r#"[{"name":"Set up job","conclusion":"success"},{"name":"checkout","conclusion":null}]"#
        )));
        assert!(!never_ran(&job(
            r#"[{"name":"checkout","conclusion":"success"}]"#
        )));
        assert!(!never_ran(&job(
            r#"[{"name":"test","conclusion":"failure"}]"#
        )));
        let failed: Value = serde_json::from_str(r#"{"conclusion":"failure","steps":[]}"#).unwrap();
        assert!(
            !never_ran(&failed),
            "a failed job with no word on its runner ran"
        );
        // As the API gives a job that billing refused (#1433).
        let billing = r#"{"status":"completed","conclusion":"failure",
            "started_at":"2026-01-01T21:13:31Z","completed_at":"2026-01-01T21:13:39Z",
            "steps":[],"runner_id":0,"runner_name":"","runner_group_name":""}"#;
        let billing: Value = serde_json::from_str(billing).unwrap();
        assert!(never_ran(&billing));
        for (key, value) in [
            ("runner_name", serde_json::json!("ubuntu-1")),
            (
                "steps",
                serde_json::json!([{"name":"test","conclusion":"failure"}]),
            ),
            ("conclusion", serde_json::json!("timed_out")),
        ] {
            let mut ran = billing.clone();
            ran[key] = value;
            assert!(!never_ran(&ran), "{key}");
        }
        assert_eq!(
            job_of("https://github.com/o/r/actions/runs/8/job/9"),
            Some("9")
        );
        assert_eq!(job_of("https://example.com/status/1"), None);
    }

    /// #1285: a gate is running exactly while its lock is held.
    #[tokio::test]
    async fn a_gate_runs_while_its_checkouts_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        sh(dir.path(), &["init", "-q"]);
        assert!(!gate_running(dir.path()).await, "no lock file");
        let lock = dir.path().join(".git").join(GATE_LOCK);
        let held = crate::lock::lock_file(&lock, Duration::ZERO, "test")
            .await
            .unwrap();
        assert!(gate_running(dir.path()).await);
        drop(held);
        assert!(!gate_running(dir.path()).await, "the file stays, unheld");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        assert!(
            !gate_running(dir.path()).await,
            "no lock to hold is no gate"
        );
    }

    /// A `git` call in `dir` with a throwaway identity; returns stdout, panics on failure.
    fn sh(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    /// A required check that needs other jobs is listed only once they end: the ones listed
    /// having passed is not all of them.
    #[tokio::test]
    async fn a_required_check_that_appears_late_is_waited_for_by_name() {
        let branch = r#"{"protection":{"required_status_checks":{"enforcement_level":"everyone","contexts":["build","web"]}}}"#;
        let early = r#"[{"name":"build","bucket":"pass","link":""}]"#;
        let late = r#"[{"name":"build","bucket":"pass","link":""},{"name":"web","bucket":"pass","link":""}]"#;

        let f = Fake::new();
        f.put("branch", branch);
        f.put("checks", early);
        // The fake lists `checks2` from the second poll on, once `rerun` exists.
        f.put("checks2", late);
        f.put("rerun", "");
        let (r, said) = f.run_review(H, None, None, Some(&verdict_state(H))).await;
        assert!(r.is_ok(), "{r:?} {said:?}");
        let calls = f.calls();
        assert_eq!(calls.matches("pr checks").count(), 2, "{calls}");

        let f = Fake::new();
        f.put("branch", branch);
        f.put("checks", early);
        let (r, _) = f.run_review(H, None, None, Some(&verdict_state(H))).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("never listed: web"), "{e}");
        assert!(!f.calls().contains("pr merge"));
    }

    fn pair(f: &Fake) -> PathBuf {
        let dir = f.dir.path();
        let co = dir.join("checkout");
        sh(dir, &["init", "-q", "--bare", "origin"]);
        std::fs::create_dir(&co).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["config", "maintenance.auto", "false"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        sh(&co, &["commit", "-q", "--allow-empty", "-m", "m0"]);
        sh(&co, &["push", "-q", "origin", "main"]);
        co
    }
    // On feat: commit the approved sha, advance main, merge it back, push the PR head.
    fn approved_at_x(f: &Fake, co: &Path, build: &dyn Fn(&Path)) -> (String, String) {
        let x = {
            sh(co, &["checkout", "-q", "-B", "feat", "main"]);
            sh(co, &["commit", "-q", "--allow-empty", "-m", "x"]);
            sh(co, &["rev-parse", "HEAD"])
        };
        sh(co, &["checkout", "-q", "main"]);
        sh(co, &["commit", "-q", "--allow-empty", "-m", "m1"]);
        sh(co, &["push", "-q", "-f", "origin", "main"]);
        sh(co, &["checkout", "-q", "feat"]);
        build(co);
        let h = sh(co, &["rev-parse", "HEAD"]);
        sh(co, &["push", "-q", "-f", "origin", "HEAD:refs/pull/7/head"]);
        sh(co, &["checkout", "-q", "main"]);
        f.put("head", &h);
        (h, x)
    }

    #[tokio::test]
    async fn a_ready_at_another_sha_carries_only_across_clean_merges_of_the_base() {
        // `checkout` is a working clone of the bare `origin`: `main` and the PR head
        // (`pull/7/head`) are pushed to it, so `carried` has real objects to walk.
        // A READY at X counts at a head that is only X plus a clean merge of main.
        let f = Fake::new();
        let co = pair(&f);
        let (h, x) = approved_at_x(&f, &co, &|co| {
            sh(co, &["merge", "-q", "--no-edit", "main"]);
        });
        let state = with_spawn_at(reviewer_running(&x), &x);
        let ready = format!("ok\nVERDICT: READY {x}");
        let review = format!("looks good\nREVIEW: {x} 0 findings");
        f.comments(&[(&ready, "OWNER"), (&review, "OWNER")]);
        let mut state = state;
        apply_agent(
            &mut state,
            &format!("agent:h/s/s-rv7-{}", &x[..8]),
            crate::event::Known::ReviewPosted(crate::event::ReviewPosted {
                repo: "o/r".into(),
                pr: 7,
                sha: x.clone(),
                findings: 0,
            }),
        );
        let (r, said) = f.run_review(&h, None, None, Some(&state)).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(said.iter().any(|l| l.contains("carried")), "{said:?}");
        assert!(
            said.iter()
                .any(|l| l.contains(&format!("review at {}: 0 findings", &x[..8]))),
            "{said:?}"
        );
        assert!(f.calls().contains("pr merge"));

        // A label's checks are asked at the head that merges, not at the verdict's (#1563).
        let ran = |c: &str| {
            format!(r#"{{"check_runs":[{{"id":1,"status":"completed","conclusion":"{c}"}}]}}"#)
        };
        for (at_x, at_head, merges) in [
            ("success", "failure", false),
            ("cancelled", "success", true),
        ] {
            let f = Fake::new();
            let co = pair(&f);
            let (h, x) = approved_at_x(&f, &co, &|co| {
                sh(co, &["merge", "-q", "--no-edit", "main"]);
            });
            f.put(
                "fleet.toml",
                "[merge]\nlabel_checks = [{ label = \"mac\", check = \"build-macos\" }]\n",
            );
            f.put("labels", "mac\n");
            f.put(&format!("build-macos@{x}"), &ran(at_x));
            f.put(&format!("build-macos@{h}"), &ran(at_head));
            let (r, _) = f.run_review(&h, None, None, Some(&verdict_state(&x))).await;
            assert_eq!(
                r.is_ok(),
                merges,
                "{at_x} at x, {at_head} at the head: {r:?}"
            );
            assert_eq!(f.calls().contains("pr merge"), merges);
        }

        // ... and across a chain of them.
        let f = Fake::new();
        let co = pair(&f);
        let (h, x) = approved_at_x(&f, &co, &|co| {
            for _ in 0..3 {
                sh(co, &["merge", "-q", "--no-edit", "main"]);
                sh(co, &["checkout", "-q", "main"]);
                sh(co, &["commit", "-q", "--allow-empty", "-m", "more"]);
                sh(co, &["push", "-q", "-f", "origin", "main"]);
                sh(co, &["checkout", "-q", "feat"]);
                sh(co, &["merge", "-q", "--no-edit", "main"]);
            }
        });
        let (r, _) = f.run_review(&h, None, None, Some(&verdict_state(&x))).await;
        assert!(r.is_ok(), "{r:?}");

        // A hand-edited merge (its tree is not merge-tree's) does not carry.
        let f = Fake::new();
        let co = pair(&f);
        let (h, x) = approved_at_x(&f, &co, &|co| {
            sh(co, &["merge", "-q", "--no-commit", "main"]);
            std::fs::write(co.join("edited"), "by hand").unwrap();
            sh(co, &["add", "edited"]);
            sh(co, &["commit", "-q", "-m", "merged, and touched"]);
        });
        let (r, _) = f.run_review(&h, None, None, Some(&verdict_state(&x))).await;
        assert!(
            format!("{:#}", r.as_ref().unwrap_err()).contains("not the clean auto-merge"),
            "{r:?}"
        );
        assert!(!f.calls().contains("pr merge"));

        // A plain commit on top of X is not a merge to carry over.
        let f = Fake::new();
        let co = pair(&f);
        let (h, x) = approved_at_x(&f, &co, &|co| {
            sh(co, &["commit", "-q", "--allow-empty", "-m", "not a merge"]);
        });
        let (r, _) = f.run_review(&h, None, None, Some(&verdict_state(&x))).await;
        assert!(
            format!("{:#}", r.as_ref().unwrap_err()).contains("not a two-parent merge"),
            "{r:?}"
        );

        // A merge whose other parent never landed on the base does not carry.
        let f = Fake::new();
        let co = pair(&f);
        let (h, x) = approved_at_x(&f, &co, &|co| {
            sh(co, &["checkout", "-q", "-b", "topic"]);
            sh(co, &["commit", "-q", "--allow-empty", "-m", "topic"]);
            sh(co, &["checkout", "-q", "feat"]);
            sh(co, &["merge", "-q", "--no-ff", "--no-edit", "topic"]);
        });
        let (r, _) = f.run_review(&h, None, None, Some(&verdict_state(&x))).await;
        assert!(
            format!("{:#}", r.as_ref().unwrap_err()).contains("not on origin/main"),
            "{r:?}"
        );

        // A READY at a sha that is not an ancestor of the head does not carry.
        let f = Fake::new();
        pair(&f);
        let (r, _) = f
            .run_review(H, None, None, Some(&verdict_state(&"f".repeat(40))))
            .await;
        assert!(
            format!("{:#}", r.as_ref().unwrap_err()).contains("does not carry"),
            "{r:?}"
        );

        // More than 50 commits between the verdict and the head refuse to be walked.
        let f = Fake::new();
        let co = pair(&f);
        let (h, x) = approved_at_x(&f, &co, &|co| {
            for _ in 0..51 {
                sh(co, &["checkout", "-q", "main"]);
                sh(co, &["commit", "-q", "--allow-empty", "-m", "m"]);
                sh(co, &["checkout", "-q", "feat"]);
                sh(co, &["merge", "-q", "--no-ff", "--no-edit", "main"]);
            }
            sh(co, &["push", "-q", "-f", "origin", "main"]);
        });
        let (r, _) = f.run_review(&h, None, None, Some(&verdict_state(&x))).await;
        assert!(
            format!("{:#}", r.as_ref().unwrap_err()).contains("more than 50"),
            "{r:?}"
        );

        // A CHANGES the hub keeps is never carried past.
        let f = Fake::new();
        let co = pair(&f);
        let (h, _) = approved_at_x(&f, &co, &|co| {
            sh(co, &["merge", "-q", "--no-edit", "main"]);
        });
        let (r, _) = f
            .run_review(
                &h,
                None,
                None,
                Some(&verdict_state_at(crate::event::Verdict::Changes, &h)),
            )
            .await;
        assert!(r.is_err());
        assert!(!f.calls().contains("pr merge"));
    }

    /// #2823: `[review] readers` asks for posted reviews of that many agents; unset, none.
    #[tokio::test]
    async fn readers_asks_for_that_many_posted_reviews() {
        let posted = |by: &[&str]| {
            let mut state = verdict_state(H);
            for (n, agent) in by.iter().enumerate() {
                let e = serde_json::json!({"id": format!("p{n}"), "v": 1,
                    "ts": "2026-12-01T00:00:00Z", "project": "p",
                    "actor": {"kind": "agent", "id": agent}, "type": "review.posted",
                    "data": {"repo": "o/r", "pr": 7, "sha": H, "findings": 0}});
                state.apply(&serde_json::from_value(e).unwrap());
            }
            state
        };
        let merged = async |toml: &str, by: &[&str]| {
            let f = Fake::new();
            let kept = std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap();
            f.put("fleet.toml", &format!("{kept}[review]\n{toml}\n"));
            f.put("paths", "src/auth/token.rs\n");
            let (r, _) = f.run_review(H, None, None, Some(&posted(by))).await;
            r.map(|_| ()).map_err(|e| format!("{e:#}"))
        };
        let (a, b) = ("agent:h/s/rv-a", "agent:h/s/rv-b");
        assert_eq!(merged("", &[]).await, Ok(()));
        let e = merged("readers = 2", &[a, a]).await.unwrap_err();
        assert!(
            e.contains("1 more posted review(s)") && e.contains(a),
            "{e}"
        );
        assert_eq!(merged("readers = 2", &[a, b]).await, Ok(()));
        let more = "one_more_for = [\"src/auth/*\"]";
        assert!(merged(more, &[a]).await.is_err());
        assert_eq!(merged(more, &[a, b]).await, Ok(()));
        assert_eq!(merged("one_more_for = [\"web/*\"]", &[]).await, Ok(()));
    }

    /// `state` with the operator's answer to a card of `rule` about o/r#7 at `head`.
    fn with_card(
        mut state: crate::state::State,
        head: &str,
        approve: bool,
        rule: &str,
    ) -> crate::state::State {
        let question = format!("Merge o/r#7 at {head}?");
        let events = [
            serde_json::json!({"id": "a1", "actor": {"kind": "agent", "id": "agent:h/s/lead"},
                "type": "ask.raised",
                "data": {"question": question, "reference": "o/r#7", "rule": rule}}),
            serde_json::json!({"id": "a2", "re": "a1",
                "actor": {"kind": "human", "id": "human:op"}, "type": "ask.answered",
                "data": {"answer": "yes", "approve": approve, "approves": question, "msg": "m1"}}),
        ];
        for mut e in events {
            e["v"] = 1.into();
            e["ts"] = "2026-12-01T00:00:00Z".into();
            e["project"] = "p".into();
            state.apply(&serde_json::from_value(e).unwrap());
        }
        state
    }

    /// #2823: under `visible` a merge card marks the change: a commit of the PR's own after it
    /// needs a new yes; a clean merge of the base carries the yes.
    #[tokio::test]
    async fn a_merge_card_under_visible_holds_the_later_heads() {
        let own: &[&str] = &["commit", "-q", "--allow-empty", "-m", "own"];
        let clean: &[&str] = &["merge", "-q", "--no-edit", "main"];
        for (step, approve, passes) in
            [(own, false, false), (own, true, false), (clean, true, true)]
        {
            let f = Fake::new();
            let kept = std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap();
            f.put(
                "fleet.toml",
                &format!("{kept}[merge]\nmode = \"visible\"\n"),
            );
            let co = pair(&f);
            let (h, x) = approved_at_x(&f, &co, &|co| {
                sh(co, step);
            });
            let state = with_card(verdict_state(&h), &x, approve, "merge approval");
            let (r, said) = f.run_review(&h, None, None, Some(&state)).await;
            assert_eq!(
                r.is_ok(),
                passes,
                "{step:?} {approve}: {:?} {said:?}",
                r.err()
            );
        }
    }

    /// #2823: the author and the lead who wrote READY are no readers; a post at a sha the head
    /// is carried from is one; a lead names a second reviewer and its post counts while the
    /// lead's READY stands.
    #[tokio::test]
    async fn who_counts_as_a_reader() {
        let under = |n: u32| {
            let f = Fake::new();
            let kept = std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap();
            f.put("fleet.toml", &format!("{kept}[review]\nreaders = {n}\n"));
            f
        };
        let (a, b, dv) = ("agent:h/s/rv-a", "agent:h/s/rv-b", "agent:h/s/dv-7");
        let post = |state: &mut crate::state::State, by: &str, sha: &str| {
            let body = crate::event::Known::ReviewPosted(crate::event::ReviewPosted {
                repo: "o/r".into(),
                pr: 7,
                sha: sha.into(),
                findings: 0,
            });
            apply_agent(state, by, body);
        };
        let name = |state: &mut crate::state::State, reviewer: &str| {
            let body = crate::event::Known::ReviewerNamed(crate::event::ReviewerNamed {
                repo: "o/r".into(),
                pr: 7,
                reviewer: reviewer.into(),
            });
            apply_agent(state, "agent:h/s/root", body);
        };

        let mut state = verdict_state(H);
        apply_agent(&mut state, dv, tell(dv, "READY", &format!("o/r#7 {H}")));
        apply_lead_verdict(&mut state, crate::event::Verdict::Ready, H);
        let lead = verdict("o/r", 7, Some(&state)).unwrap().1.to_string();
        post(&mut state, dv, H);
        post(&mut state, &lead, H);
        let f = under(1);
        let (r, _) = f.run_review(H, None, None, Some(&state)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("read by nobody"), "{e}");
        assert!(e.contains("--reviews o/r#7 --name rv7-reader1"), "{e}");

        name(&mut state, a);
        post(&mut state, a, H);
        name(&mut state, b);
        post(&mut state, b, H);
        let f = under(2);
        let (r, said) = f.run_review(H, None, None, Some(&state)).await;
        assert!(r.is_ok(), "{:?} {said:?}", r.err());

        let f = under(1);
        let co = pair(&f);
        let (h, x) = approved_at_x(&f, &co, &|co| {
            sh(co, &["merge", "-q", "--no-edit", "main"]);
        });
        let mut state = verdict_state(&h);
        post(&mut state, a, &x);
        let (r, said) = f.run_review(&h, None, None, Some(&state)).await;
        assert!(r.is_ok(), "{:?} {said:?}", r.err());
    }

    #[test]
    fn a_repositorys_readers_do_not_lower_the_machines() {
        let machine = machine_config_of("[review]\nreaders = 2\n", "o/r").unwrap();
        let both = of_base("[review]\nreaders = 1\n", &machine).unwrap();
        assert_eq!(both.review.readers, Some(2));
    }

    /// #2823: an answer on a merge card is not forgotten while the PR is open: 25 hours later a
    /// no still holds the merge and a yes at the head still passes it.
    #[tokio::test]
    async fn a_merge_cards_answer_still_counts_25_hours_later() {
        for approve in [false, true] {
            let f = Fake::new();
            let kept = std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap();
            f.put(
                "fleet.toml",
                &format!("{kept}[merge]\nmode = \"visible\"\n"),
            );
            let mut state = with_card(verdict_state(H), H, approve, "merge approval");
            let later = serde_json::json!({"id": "a3", "v": 1, "ts": "2026-12-02T01:00:00Z",
                "project": "p", "actor": {"kind": "agent", "id": "agent:h/s/lead"},
                "type": "ask.raised", "data": {"question": "Another?"}});
            state.apply(&serde_json::from_value(later).unwrap());
            assert!(state.asks.contains_key("a1"), "the card is kept");
            let (r, said) = f.run_review(H, None, None, Some(&state)).await;
            assert_eq!(r.is_ok(), approve, "{:?} {said:?}", r.err());
        }
    }

    /// #2823: a card withdrawn with the operator's words marks a visible change; one the lead
    /// withdrew by itself leaves nothing.
    #[tokio::test]
    async fn a_withdrawn_merge_card_marks_only_with_the_operators_words() {
        for (answer, passes) in [(Some("not now"), false), (None, true)] {
            let f = Fake::new();
            let kept = std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap();
            f.put(
                "fleet.toml",
                &format!("{kept}[merge]\nmode = \"visible\"\n"),
            );
            let mut state = verdict_state(H);
            let events = [
                serde_json::json!({"id": "a1", "type": "ask.raised", "data":
                    {"question": format!("Merge o/r#7 at {H}?"), "reference": "o/r#7",
                     "rule": "merge approval"}}),
                serde_json::json!({"id": "a2", "re": "a1", "type": "ask.withdrawn",
                    "data": {"reason": "settled", "answer": answer}}),
            ];
            for mut e in events {
                e["v"] = 1.into();
                e["ts"] = "2026-12-01T00:00:00Z".into();
                e["project"] = "p".into();
                e["actor"] = serde_json::json!({"kind": "agent", "id": "agent:h/s/lead"});
                state.apply(&serde_json::from_value(e).unwrap());
            }
            assert!(state.asks["a1"].open().is_none(), "withdrawn");
            let (r, said) = f.run_review(H, None, None, Some(&state)).await;
            assert_eq!(r.is_ok(), passes, "{answer:?}: {:?} {said:?}", r.err());
        }
    }

    #[tokio::test]
    async fn no_merge_card_where_nothing_could_prove_the_merge() {
        let off = r#"{"protection":{"required_status_checks":{"enforcement_level":"off","contexts":[]}}}"#;
        let why = async |branch: Option<&str>, toml: &str| {
            let f = Fake::new();
            if let Some(b) = branch {
                f.put("branch", b);
            }
            let kept = std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap();
            f.put("fleet.toml", &(kept + toml));
            let gh = f.dir.path().join("gh").display().to_string();
            no_card_here(&gh, "o/r", 7, &f.machine).await
        };
        assert!(
            why(Some(off), "")
                .await
                .unwrap()
                .contains("requires no status check")
        );
        assert_eq!(why(Some(off), "[merge]\ngate = \"gate.sh\"\n").await, None);
        assert_eq!(why(None, "").await, None);
        let f = Fake::new();
        f.put("branch", off);
        let empty =
            r#"[{"type":"required_status_checks","parameters":{"required_status_checks":[]}}]"#;
        f.put("rules", empty);
        let gh = f.dir.path().join("gh").display().to_string();
        assert!(nothing_could_prove(&gh, "o/r", "main", &f.machine).await);
        assert_eq!(why(Some("not json"), "").await, None);
    }

    /// #2823: the mode of the base adds the operator's yes, and `never` merges nothing.
    #[tokio::test]
    async fn the_merge_mode_asks_for_the_operators_yes() {
        let under = |mode: &str| {
            let f = Fake::new();
            let kept = std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap();
            f.put("fleet.toml", &format!("{kept}[merge]\nmode = \"{mode}\"\n"));
            f
        };
        let answered = |head: &str, approve: bool| {
            with_card(verdict_state(H), head, approve, "merge approval")
        };
        for (mode, says) in [
            ("never", "does not merge"),
            ("ask", "needs the operator's yes"),
            ("someday", "needs the operator's yes"),
        ] {
            let f = under(mode);
            let (r, _) = f.run(H, None).await;
            let e = format!("{:#}", r.unwrap_err());
            assert!(e.contains(says), "{mode}: {e}");
            assert!(!f.calls().contains("pr merge"), "{mode}: {}", f.calls());
        }
        for (mode, state) in [
            ("leads", verdict_state(H)),
            ("visible", verdict_state(H)),
            ("ask", answered(H, true)),
        ] {
            let f = under(mode);
            let (r, said) = f.run_review(H, None, None, Some(&state)).await;
            assert!(r.is_ok(), "{mode}: {:?} {said:?}", r.err());
        }
        for (mode, state) in [
            ("ask", answered(H, false)),
            ("visible", answered(H, false)),
            ("ask", answered(&"9".repeat(40), true)),
            ("ask", with_card(verdict_state(H), H, true, "a picture")),
        ] {
            let f = under(mode);
            let (r, _) = f.run_review(H, None, None, Some(&state)).await;
            assert!(r.is_err(), "{mode}");
            assert!(!f.calls().contains("pr merge"), "{mode}: {}", f.calls());
        }
    }

    #[tokio::test]
    async fn a_base_that_moved_past_the_head_refuses() {
        for st in ["diverged", "behind"] {
            let f = Fake::new();
            f.put(
                "fleet.toml",
                &(std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap()
                    + "[merge]\nup_to_date = true\n"),
            );
            f.put("base_compare", &format!("{st}\n"));
            let (r, _) = f.run(H, None).await;
            let e = format!("{:#}", r.unwrap_err());
            assert!(e.contains("moved since the head"), "{e}");
            assert!(!f.calls().contains("pr merge"));
        }
        let f = Fake::new();
        f.put("base_compare", "diverged\n");
        assert!(f.run(H, None).await.0.is_ok(), "off by default");
        let f = Fake::new();
        f.put(
            "fleet.toml",
            &(std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap()
                + "[merge]\nup_to_date = true\n"),
        );
        f.put("base_compare", "identical\n");
        assert!(f.run(H, None).await.0.is_ok());
    }

    #[tokio::test]
    async fn a_pin_rewind_refuses_unless_allowed_with_a_reason() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let rewind = || {
            let f = Fake::new();
            let patch = format!("@@ -1 +1 @@\n-Subproject commit {a}\n+Subproject commit {b}");
            f.put("files", &serde_json::to_string(&("sub", patch)).unwrap());
            f.put(
                "sub",
                &serde_json::to_string(&("submodule", "c".repeat(40), "../sub.git")).unwrap(),
            );
            f.put("compare", "behind\n");
            f
        };
        let f = rewind();
        let (r, _) = f.run(H, None).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.contains("sub moves from main's") && e.contains("--allow-pin-rewind"),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"));

        let f = rewind();
        let (r, said) = f.run(H, Some("revert of a bad bump")).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(
            said.iter()
                .any(|l| l.contains("ALLOWED pin rewind") && l.contains("revert of a bad bump"))
        );

        let f = rewind();
        f.put("compare", "ahead\n");
        assert!(f.run(H, None).await.0.is_ok(), "a forward pin merges");

        let f = rewind();
        std::fs::remove_file(f.dir.path().join("compare")).unwrap();
        let e = format!("{:#}", f.run(H, None).await.0.unwrap_err());
        assert!(e.contains("not forward"), "an unprovable pin refuses: {e}");
        assert!(!f.calls().contains("pr merge"));

        let f = rewind();
        f.put(
            "sub",
            &serde_json::to_string(&("submodule", "c".repeat(40), "https://gitlab.com/o/sub.git"))
                .unwrap(),
        );
        let e = format!("{:#}", f.run(H, None).await.0.unwrap_err());
        assert!(e.contains("not on GitHub"), "{e}");
        assert!(!f.calls().contains("pr merge"));

        let f = rewind();
        f.put("compare", "identical\n");
        assert!(f.run(H, None).await.0.is_ok(), "a forward pin merges");
    }

    /// #2823: a machine-wide gate the repository did not have adds to the checks and proves
    /// nothing alone; one its section names does.
    #[tokio::test]
    async fn an_inherited_gate_does_not_stand_for_required_checks() {
        const WIDE: &str = "[merge]\ngate = \"gate.sh\"\n";
        let listed = format!("{WIDE}[merge.repos.\"o/r\"]\nup_to_date = false\n");
        let named = "[merge.repos.\"o/r\"]\ngate = \"gate.sh\"\n";
        for (machine, own_file, proves) in [
            (listed.as_str(), false, false),
            (WIDE, true, false),
            (WIDE, false, true),
            (named, true, true),
        ] {
            for required in [true, false] {
                let mut f = Fake::new();
                f.machine = machine_config_of(machine, "o/r").unwrap();
                // The fake's own fleet.toml on the base goes, or is one without a gate.
                if own_file {
                    f.put("fleet.toml", "[merge]\nup_to_date = false\n");
                } else {
                    let _ = std::fs::remove_file(f.dir.path().join("fleet.toml"));
                }
                if !required {
                    f.put("checks", "[]");
                    f.put("branch", "{}");
                }
                let co = f.dir.path().join("checkout");
                std::fs::create_dir(&co).unwrap();
                crate::write_script(&co.join("gate.sh"), "#!/bin/sh\nexit 0\n");
                for args in [
                    vec!["init", "-q", "-b", "main"],
                    vec!["config", "maintenance.auto", "false"],
                    vec!["add", "gate.sh"],
                    vec!["commit", "-qm", "gate"],
                    vec!["remote", "add", "origin", co.to_str().unwrap()],
                ] {
                    let ok = std::process::Command::new("git")
                        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
                        .arg(&co)
                        .args(&args)
                        .status()
                        .unwrap()
                        .success();
                    assert!(ok, "git {args:?}");
                }
                let r = f.run(H, None).await.0;
                let case = format!("{machine:?} own_file={own_file} required={required}");
                if required || proves {
                    assert!(r.is_ok(), "{case}: {r:?}");
                } else {
                    let e = format!("{:#}", r.unwrap_err());
                    assert!(e.contains("only the machine-wide one"), "{case}: {e}");
                    assert!(!f.calls().contains("pr merge"), "{case}");
                }
            }
        }
    }

    #[tokio::test]
    async fn only_the_base_branchs_gate_judges_and_a_red_gate_or_a_push_during_it_refuses() {
        let git = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        let gated = |exit: u8| {
            let f = Fake::new();
            f.put(
                "fleet.toml",
                "[merge]\ngate = \"gate.sh\"\n[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n",
            );
            let co = f.dir.path().join("checkout");
            std::fs::create_dir(&co).unwrap();
            let g = co.join("gate.sh");
            crate::write_script(
                &g,
                &format!(
                    "#!/bin/sh\necho \"gate $1 $AGENT_FLEET_MERGE_PR\"\ntouch {d}/gated\n[ {exit} = 0 ] || echo \"MERGE GATE: cargo test failed (rc {exit})\" >&2\nexit {exit}\n",
                    d = f.dir.path().display()
                ),
            );
            // A checkout on main whose origin is itself: its gate is the base branch's.
            git(&co, &["init", "-q", "-b", "main"]);
            git(&co, &["config", "maintenance.auto", "false"]);
            git(
                &co,
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "add",
                    "gate.sh",
                ],
            );
            git(
                &co,
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-qm",
                    "gate",
                ],
            );
            git(&co, &["remote", "add", "origin", co.to_str().unwrap()]);
            f
        };
        let f = gated(0);
        let (r, said) = f.run(H, None).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(
            said.iter().any(|l| l == &format!("gate {H} o/r#7")),
            "{said:?}"
        );
        assert!(f.calls().contains("pr checks"), "a gate adds to the checks");

        let f = gated(1);
        let (r, _) = f.run(H, None).await;
        // The refusal that reaches `merge.result` carries the gate's failing step (#454).
        let e = format!("{:#}", r.unwrap_err());
        assert!(
            e.ends_with("MERGE GATE FAILED (exit status: 1): MERGE GATE: cargo test failed (rc 1)"),
            "{e}"
        );
        assert!(!f.calls().contains("pr merge"));

        let f = gated(0);
        f.put("head2", &"9".repeat(40));
        let (r, _) = f.run(H, None).await;
        assert!(format!("{:#}", r.unwrap_err()).contains("head moved during the gate"));
        assert!(!f.calls().contains("pr merge"));

        // A CHANGES written while the gate runs stops the merge: the verdict is re-read.
        let f = gated(0);
        let changes = verdict_state_at(crate::event::Verdict::Changes, H);
        let hub_now = move || {
            let s = changes.clone();
            Box::pin(async move { Some(s) })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = Option<crate::state::State>> + Send>,
                >
        };
        let (r, _) = f
            .run_inner(H, None, None, Some(&verdict_state(H)), Some(&hub_now))
            .await;
        assert!(format!("{:#}", r.unwrap_err()).contains("CHANGES"));
        assert!(!f.calls().contains("pr merge"));

        // A fresh durable READY written while the gate runs reopens the independent review:
        // the review evidence is re-read with the verdict, not only before the long gate.
        let f = gated(0);
        let mut initial = worker_ready(H);
        if let Some(crate::pr_lifecycle::PrLifecycle::Open(open)) = initial.prs.get_mut("o/r#7") {
            open.review = crate::pr_lifecycle::ReviewState::Reviewed {
                sha: H.into(),
                findings: 0,
                by: "agent:h/s/rv".into(),
                at: Utc::now(),
            };
        }
        let mut reopened = initial.clone();
        let new_ready = "ffffffffffffffffffffffffffffffffffffffff";
        apply_agent(
            &mut reopened,
            "agent:h/s/dv-7",
            tell(
                "agent:h/s/dv-7",
                "READY",
                &format!("gates green at {new_ready}"),
            ),
        );
        let hub_now = move || {
            let s = reopened.clone();
            Box::pin(async move { Some(s) })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = Option<crate::state::State>> + Send>,
                >
        };
        let (r, _) = f
            .run_inner(H, None, None, Some(&initial), Some(&hub_now))
            .await;
        assert!(format!("{:#}", r.unwrap_err()).contains("review at ffffffff is due"));
        assert!(!f.calls().contains("pr merge"));

        // The PR's own branch rewrote the gate: a checkout off the base branch still does not
        // judge. The merge runs the base branch's gate from a detached worktree instead.
        let f = gated(0);
        let co = f.dir.path().join("checkout");
        git(&co, &["checkout", "-q", "-b", "pr"]);
        std::fs::write(co.join("gate.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        git(
            &co,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qam",
                "pass",
            ],
        );
        let (r, said) = f.run(H, None).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(
            f.dir.path().join("gated").exists(),
            "the base gate did not run"
        );
        assert!(
            said.iter().any(|l| l == &format!("gate {H} o/r#7")),
            "{said:?}"
        );
        assert!(f.calls().contains("pr merge"));

        let f = gated(0);
        std::fs::write(f.dir.path().join("checkout/gate.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let (r, _) = f.run(H, None).await;
        assert!(format!("{:#}", r.unwrap_err()).contains("local changes"));
    }

    #[tokio::test]
    async fn git_children_do_not_inherit_repository_environment() {
        const CHILD: &str = "AGENT_FLEET_TEST_GIT_ENV_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = tokio::process::Command::new(std::env::current_exe().unwrap())
                .arg("merge::tests::git_children_do_not_inherit_repository_environment")
                .arg("--exact")
                .env(CHILD, "1")
                .env("GIT_DIR", "elsewhere")
                .env("GIT_WORK_TREE", "elsewhere")
                .env("GIT_INDEX_FILE", "elsewhere")
                .env("GIT_COMMON_DIR", "elsewhere")
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_7", "core.hooksPath")
                .env("GIT_CONFIG_VALUE_7", "elsewhere")
                .output()
                .await
                .unwrap();
            assert!(
                out.status.success(),
                "child: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg("[ -z \"$GIT_DIR\" ] && [ -z \"$GIT_WORK_TREE\" ] && [ -z \"$GIT_INDEX_FILE\" ] && [ -z \"$GIT_COMMON_DIR\" ] && [ -z \"$GIT_CONFIG_COUNT\" ] && [ -z \"$GIT_CONFIG_KEY_7\" ] && [ -z \"$GIT_CONFIG_VALUE_7\" ]");
        scrub_git_env(&mut cmd);
        assert!(cmd.status().await.unwrap().success());
    }

    #[tokio::test]
    async fn the_machines_merge_table_gates_only_a_repository_with_no_fleet_toml() {
        let sh = |dir: &Path, args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        let fx = |exit: u8, repo_file: Option<&str>| {
            let mut f = Fake::new();
            let d = f.dir.path().canonicalize().unwrap();
            match repo_file {
                Some(t) => f.put("fleet.toml", t),
                None => std::fs::remove_file(d.join("fleet.toml")).unwrap(),
            }
            f.machine = config_of("[merge]\ngate = \"gate.sh\"\n").unwrap();
            let co = d.join("checkout");
            std::fs::create_dir(&co).unwrap();
            crate::write_script(
                &co.join("gate.sh"),
                &format!("#!/bin/sh\necho \"gate $1\"\nexit {exit}\n"),
            );
            sh(&co, &["init", "-q", "-b", "main"]);
            sh(&co, &["config", "maintenance.auto", "false"]);
            sh(&co, &["add", "gate.sh"]);
            sh(&co, &["commit", "-qm", "gate"]);
            sh(&co, &["remote", "add", "origin", co.to_str().unwrap()]);
            f
        };
        // No repository file: the machine's gate runs, and a failing one refuses.
        let (r, said) = fx(3, None).run(H, None).await;
        assert!(format!("{:#}", r.unwrap_err()).contains("MERGE GATE FAILED"));
        assert!(said.iter().any(|l| l == &format!("gate {H}")), "{said:?}");
        // A passing one merges.
        let (r, _) = fx(0, None).run(H, None).await;
        assert!(r.is_ok(), "{r:?}");
        // The gate adds to the required checks: a red one refuses a passing gate...
        let f = fx(0, None);
        f.put("checks", r#"[{"name":"build","bucket":"fail"}]"#);
        f.put("checks_rc", "1");
        let (r, _) = f.run(H, None).await;
        assert!(format!("{:#}", r.unwrap_err()).contains("REQUIRED CHECK FAILED"));
        // ...and a repository with none merges on the gate alone.
        let f = fx(0, None);
        f.put("branch", "{}");
        f.put("checks", "[]");
        f.put("checks_rc", "1");
        let (r, _) = f.run(H, None).await;
        assert!(r.is_ok(), "{r:?}");
        // ...also when gh says so the way it really does: exit 1, empty stdout, words on stderr.
        let f = fx(0, None);
        f.put("branch", "{}");
        f.put("checks", "");
        f.put("checks_rc", "1");
        f.put("checks_err", "no checks reported on the 'main' branch");
        let (r, _) = f.run(H, None).await;
        assert!(r.is_ok(), "{r:?}");
        // One that only adds to the machine's file leaves its gate standing.
        let f = fx(3, Some("ready = \"./dev ready\"\n"));
        let (r, _) = f.run(H, None).await;
        assert!(format!("{:#}", r.unwrap_err()).contains("MERGE GATE FAILED"));
        // A repository file without a gate wins: the machine's failing gate never runs.
        let f = fx(3, Some("[merge]\nup_to_date = false\n"));
        let (r, said) = f.run(H, None).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(!said.iter().any(|l| l.starts_with("gate")), "{said:?}");
    }

    #[test]
    fn machine_config_reads_only_the_merge_table_and_an_absent_file_is_the_default() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            machine_config(Some(d.path()), "o/r").unwrap(),
            Config::default()
        );
        assert_eq!(machine_config(None, "o/r").unwrap(), Config::default());
        std::fs::write(
            d.path().join("fleet.toml"),
            "brief = \"b.md\"\n[merge]\ngate = \"g.sh\"\nhost = \"box\"\n",
        )
        .unwrap();
        let c = machine_config(Some(d.path()), "o/r").unwrap();
        assert_eq!(c.gate.as_deref(), Some("g.sh"));
        assert_eq!(c.host.as_deref(), Some("box"));
    }

    #[test]
    fn the_example_fleet_toml_with_its_merge_repos_lines_uncommented_parses() {
        let ex = include_str!("../docs/fleet.example.toml").replace(
            "# [merge.repos.\"owner/repo\"]\n# gate",
            "[merge.repos.\"owner/repo\"]\ngate",
        );
        let c = crate::fleet_config::FleetConfig::parse(&ex).unwrap();
        assert!(c.merge.repos.contains_key("owner/repo"));
    }

    #[test]
    fn a_listed_repository_has_its_own_machine_keys_over_the_machine_wide_ones() {
        let src = "[merge]\nhost = \"box\"\n[merge.repos.\"Own/Repo\"]\ngate = \"g.sh\"\n";
        let listed = machine_config_of(src, "own/repo").unwrap();
        assert_eq!(listed.gate.as_deref(), Some("g.sh"));
        // Per key: what the listed table leaves out comes from the machine-wide keys (#2823).
        assert_eq!(listed.host.as_deref(), Some("box"));
        let other = machine_config_of(src, "own/other").unwrap();
        assert_eq!((other.gate, other.host.as_deref()), (None, Some("box")));
        assert!(machine_config_of("[merge.repos.\"o/r\"]\nbogus = 1\n", "o/r").is_err());
        assert!(machine_config_of("[merge]\nrepos = 3\n", "o/r").is_err());
        assert!(
            config_of(src).is_err(),
            "a repository file refuses [merge.repos]"
        );
    }

    /// #2552: the gate or a script it calls must be the base branch's as it is now.
    #[tokio::test]
    async fn a_checkout_behind_its_base_is_judged_from_a_detached_base_worktree() {
        let f = Fake::new();
        f.put("fleet.toml", "[merge]\ngate = \"gate.sh\"\n");
        let dir = &f.dir.path().canonicalize().unwrap();
        let d = dir.display();
        let co = dir.join("checkout");
        std::fs::create_dir(&co).unwrap();
        sh(dir, &["init", "-q", "--bare", "origin"]);
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["config", "maintenance.auto", "false"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        let gate = format!(
            "#!/bin/sh\npwd > {d}/gate-pwd\n[ ! -f {d}/gate-stays ] || {{ touch {d}/started; exec sleep 60; }}\n[ ! -f {d}/update-moves ] || git -C {d}/checkout merge -q --ff-only origin/next\nexec ./step.sh\n"
        );
        let step =
            |name: &str| format!("#!/bin/sh\necho {name} > {d}/step\n[ ! -f {d}/gate-red ]\n");
        crate::write_script(&co.join("gate.sh"), &gate);
        crate::write_script(&co.join("step.sh"), &step("old"));
        sh(&co, &["add", "gate.sh", "step.sh"]);
        sh(&co, &["commit", "-qm", "gate"]);
        crate::write_script(&co.join("step.sh"), &step("new"));
        sh(&co, &["commit", "-qam", "only the script the gate calls"]);
        sh(&co, &["push", "-q", "origin", "main"]);
        sh(&co, &["reset", "-q", "--hard", "HEAD~1"]);

        let merge = async || {
            for name in ["merged", "step", "gate-pwd"] {
                let _ = std::fs::remove_file(dir.join(name));
            }
            f.run(H, None).await
        };
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        let left = || {
            let listed = sh(&co, &["worktree", "list", "--porcelain"]);
            let there = std::fs::read_dir(dir).unwrap().any(|e| {
                let name = e.unwrap().file_name();
                name.to_string_lossy().starts_with("merge-gate.base.")
            });
            there || listed.contains("merge-gate.base.")
        };

        // Behind: passing and failing, the base tip's script judges, and no tree is left.
        let tip = sh(&co, &["rev-parse", "--short", "origin/main"]);
        let (r, said) = merge().await;
        assert!(r.is_ok(), "{r:?}; said {said:?}");
        assert_eq!(read("step"), "new\n");
        assert!(read("gate-pwd").contains("merge-gate.base."));
        assert!(
            said.iter()
                .any(|l| l.contains(&format!("at {})", tip.trim()))),
            "{said:?}"
        );
        assert!(!left());
        f.put("gate-red", "");
        let (r, _) = merge().await;
        assert!(format!("{:#}", r.unwrap_err()).contains("MERGE GATE FAILED"));
        assert!(!left());
        std::fs::remove_file(dir.join("gate-red")).unwrap();

        // Stopped with its gate running: the next gate removes the tree.
        f.put("gate-stays", "");
        let started = async {
            while !dir.join("started").exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            out = merge() => panic!("the gate ended: {out:?}"),
            () = started => {}
        }
        assert!(left());
        std::fs::remove_file(dir.join("gate-stays")).unwrap();
        while ownerless(&co.join(".git").join(GATE_NOTE)).is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (r, said) = merge().await;
        assert!(r.is_ok(), "{r:?}; said {said:?}");
        assert!(!left());

        // Behind with the gate changed here: refused, not judged from another tree.
        crate::write_script(&co.join("gate.sh"), "#!/bin/sh\nexit 0\n");
        let (r, _) = merge().await;
        assert!(format!("{:#}", r.unwrap_err()).contains("local changes"));
        sh(&co, &["checkout", "-q", "gate.sh"]);

        // At the base tip, a tree of its own too: an update that moves the checkout during the
        // gate changes no script the gate still has to call (#2374).
        sh(&co, &["merge", "-q", "--ff-only", "origin/main"]);
        crate::write_script(&co.join("step.sh"), &step("newer"));
        sh(&co, &["commit", "-qam", "newer"]);
        sh(&co, &["push", "-q", "origin", "HEAD:next"]);
        sh(&co, &["reset", "-q", "--hard", "HEAD~1"]);
        f.put("update-moves", "");
        let (r, said) = merge().await;
        assert!(r.is_ok(), "{r:?}; said {said:?}");
        assert!(sh(&co, &["show", "HEAD:step.sh"]).contains("newer"));
        assert_eq!(read("step"), "new\n");
        assert!(read("gate-pwd").contains("merge-gate.base."));
        assert!(!left());
        std::fs::remove_file(dir.join("update-moves")).unwrap();
        sh(&co, &["reset", "-q", "--hard", "HEAD~1"]);

        // Ahead, then aside: refused, and no gate runs.
        for back in ["HEAD", "HEAD~1"] {
            sh(&co, &["reset", "-q", "--hard", back]);
            sh(&co, &["commit", "-q", "--allow-empty", "-m", "own"]);
            let (r, _) = merge().await;
            assert!(format!("{:#}", r.unwrap_err()).contains("is not on origin/main"));
            assert_eq!(read("gate-pwd"), "");
            assert!(!left());
        }
    }

    /// #2552: a tree that cannot be removed changes no verdict, and is not forgotten.
    #[tokio::test]
    async fn a_base_worktree_that_cannot_be_removed_keeps_the_verdict_and_goes_later() {
        use std::os::unix::fs::PermissionsExt;
        // Root removes what permissions protect.
        // SAFETY: geteuid only reads.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let f = Fake::new();
        f.put("fleet.toml", "[merge]\ngate = \"gate.sh\"\n");
        let dir = &f.dir.path().canonicalize().unwrap();
        let d = dir.display();
        let co = dir.join("checkout");
        std::fs::create_dir(&co).unwrap();
        crate::write_script(
            &co.join("gate.sh"),
            &format!(
                "#!/bin/sh\n[ ! -f {d}/stuck ] || {{ mkdir -p locked/in; chmod 500 locked; pwd >> {d}/trees; }}\n[ ! -f {d}/red ]\n"
            ),
        );
        git_checkout(&co);
        sh(&co, &["checkout", "-q", "-b", "other"]);
        let merge = async || {
            for name in ["merged", "gated"] {
                let _ = std::fs::remove_file(dir.join(name));
            }
            f.run(H, None).await
        };
        let trees = || -> Vec<PathBuf> {
            let listed = std::fs::read_to_string(dir.join("trees")).unwrap();
            listed.lines().map(PathBuf::from).collect()
        };
        let note = co.join(".git").join(GATE_LEFT);

        f.put("stuck", "");
        let (r, said) = merge().await;
        assert!(r.is_ok(), "{r:?}; said {said:?}");
        let first = trees().remove(0);
        assert!(first.exists());
        let why = format!("base worktree {} is left: ", first.display());
        assert!(said.iter().any(|l| l.contains(&why)), "{said:?}");
        assert_eq!(left_trees(&note), std::slice::from_ref(&first));

        f.put("red", "");
        let (r, _) = merge().await;
        let e = format!("{:#}", r.unwrap_err());
        let second = trees().remove(1);
        assert!(e.contains("MERGE GATE FAILED"), "{e}");
        assert!(e.contains(&second.display().to_string()), "{e}");
        std::fs::remove_file(dir.join("red")).unwrap();

        // Still unremovable: named, and no gate is stopped by them.
        std::fs::remove_file(dir.join("stuck")).unwrap();
        let (r, said) = merge().await;
        assert!(r.is_ok(), "{r:?}; said {said:?}");
        for tree in [&first, &second] {
            let named = format!("{} still cannot be removed", tree.display());
            assert!(said.iter().any(|l| l.contains(&named)), "{said:?}");
        }

        for tree in [&first, &second] {
            let locked = tree.join("locked");
            std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let (r, said) = merge().await;
        assert!(r.is_ok(), "{r:?}; said {said:?}");
        assert!(!first.exists() && !second.exists());
        assert!(left_trees(&note).is_empty());
    }

    #[tokio::test]
    async fn a_non_main_base_is_judged_from_a_detached_base_worktree() {
        let f = Fake::new();
        f.put("fleet.toml", "[merge]\ngate = \"gate.sh\"\n");
        f.put("base", "feat/calai-meals");
        // Canonical: a macOS tempdir is /var/folders/… while a shell's $PWD resolves /private/var.
        let dir = &f.dir.path().canonicalize().unwrap();
        let co = dir.join("checkout");
        std::fs::create_dir(&co).unwrap();
        sh(dir, &["init", "-q", "--bare", "origin"]);
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["config", "maintenance.auto", "false"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        crate::write_script(&co.join("gate.sh"), "#!/bin/sh\nexit 3\n");
        sh(&co, &["add", "gate.sh"]);
        sh(&co, &["commit", "-qm", "main gate"]);
        sh(&co, &["push", "-q", "origin", "main"]);
        sh(&co, &["checkout", "-q", "-b", "feat/calai-meals"]);
        std::fs::write(
            co.join("gate.sh"),
            format!(
                "#!/bin/sh\ngit worktree lock .\necho \"gate $1 $PWD\"\nprintf %s \"$PWD\" > {d}/gate-pwd\nexit 0\n",
                d = dir.display()
            ),
        )
        .unwrap();
        sh(&co, &["add", "gate.sh"]);
        sh(&co, &["commit", "-qm", "feat gate"]);
        sh(&co, &["push", "-q", "origin", "feat/calai-meals"]);
        sh(&co, &["checkout", "-q", "main"]);
        let stale = dir.join("merge-gate.base.stale");
        sh(
            &co,
            &[
                "worktree",
                "add",
                "--detach",
                stale.to_str().unwrap(),
                "origin/main",
            ],
        );
        let orphan = dir.join("merge-gate.base.orphan");
        std::fs::create_dir(&orphan).unwrap();

        let (r, said) = f.run(H, None).await;
        assert!(r.is_ok(), "{r:?}; said {said:?}");
        let used = std::fs::read_to_string(dir.join("gate-pwd")).unwrap();
        assert_ne!(used, co.display().to_string());
        assert!(
            used.contains("merge-gate.base."),
            "the gate ran outside a detached base worktree: {used}"
        );
        assert!(
            said.iter()
                .any(|l| l.contains("merge gate gate.sh") && l.contains(&used)),
            "{said:?}"
        );
        assert!(
            !Path::new(&used).exists(),
            "the base worktree was not cleaned up"
        );
        assert!(
            !sh(&co, &["worktree", "list", "--porcelain"]).contains(&used),
            "the base worktree is still registered"
        );
        assert!(
            !stale.exists(),
            "the crashed gate's worktree was not reaped"
        );
        assert!(
            !sh(&co, &["worktree", "list", "--porcelain"]).contains("merge-gate.base.stale"),
            "the crashed gate's worktree is still registered"
        );
        assert!(
            orphan.exists(),
            "an unregistered sibling is not this repository's to remove"
        );
    }

    #[tokio::test]
    async fn a_checkout_moved_under_another_gate_still_cannot_inject_its_gate() {
        let f = Fake::new();
        f.put("fleet.toml", "[merge]\ngate = \"gate.sh\"\n");
        let co = f.dir.path().join("checkout");
        std::fs::create_dir(&co).unwrap();
        crate::write_script(&co.join("gate.sh"), "#!/bin/sh\nexit 0\n");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "maintenance.auto", "false"]);
        git(&["add", "gate.sh"]);
        git(&["commit", "-qm", "gate"]);
        git(&["remote", "add", "origin", co.to_str().unwrap()]);
        // Another gate holds the lock, then moves the checkout to a PR branch with a red gate.
        // The waiting merge must still use origin/main's gate, never that checkout's.
        let lock = co.join(".git/agent-fleet-merge.lock");
        let held = crate::lock::lock_file(&lock, Duration::ZERO, "test")
            .await
            .unwrap();
        let other = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            git(&["checkout", "-q", "-b", "pr"]);
            std::fs::write(co.join("gate.sh"), "#!/bin/sh\nexit 1\n").unwrap();
            git(&["commit", "-qam", "red gate"]);
            drop(held);
        };
        let ((r, _), ()) = tokio::join!(f.run(H, None), other);
        assert!(r.is_ok(), "{r:?}");
        assert!(f.calls().contains("pr merge"));
    }

    /// #1468: the order holds across processes, as a second file description of the lock does.
    #[tokio::test]
    async fn a_gate_does_not_start_while_an_update_goes_first() {
        let f = Fake::new();
        f.put("fleet.toml", "[merge]\ngate = \"gate.sh\"\n");
        let co = f.dir.path().join("checkout");
        std::fs::create_dir(&co).unwrap();
        crate::write_script(&co.join("gate.sh"), "#!/bin/sh\ntouch ../ran\n");
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["config", "maintenance.auto", "false"]);
        sh(&co, &["add", "gate.sh"]);
        sh(&co, &["commit", "-qm", "gate"]);
        sh(&co, &["remote", "add", "origin", "."]);
        let lock = update_lock(&co).await.unwrap();
        let held = crate::lock::lock_file(&lock, Duration::ZERO, "test")
            .await
            .unwrap();
        let (r, _) = f.run(H, None).await;
        let err = r.unwrap_err();
        let first = err.downcast_ref::<UpdateFirst>().expect("waits its turn");
        assert!(!f.dir.path().join("ran").exists(), "no gate");
        assert!(!gate_running(&co).await, "the gate lock was given back");
        let wait = Duration::from_millis(100);
        assert!(tokio::time::timeout(wait, first.wait()).await.is_err());
        // Let go: the update is through, its bound passed, or the host is gone.
        drop(held);
        first.wait().await;
        let (r, _) = f.run(H, None).await;
        assert!(r.is_ok(), "{r:?}");
        assert!(f.dir.path().join("ran").exists());
    }

    #[test]
    fn merge_done_is_owed_for_a_merged_pr_never_for_one_only_issued() {
        let merged = |commit, already| Merged {
            head: H.into(),
            commit,
            already,
            title: None,
        };
        assert!(
            terminal_done("o/r", 7, merged(Some("m1".into()), false), None).is_some(),
            "a merge seen landed is terminal"
        );
        assert!(
            terminal_done("o/r", 7, merged(None, true), None).is_some(),
            "a repeated request that finds the PR merged is terminal even without a commit id"
        );
        assert!(
            terminal_done("o/r", 7, merged(None, false), None).is_none(),
            "a merge merely issued to a queue is not terminal: its verdict is not spent"
        );
    }

    /// #2725: a merge the tick never saw open brings its title from the read it makes anyway; one
    /// the tick saw is left to the tick, which still reads its check times.
    #[tokio::test]
    async fn a_merge_carries_the_title_of_a_pr_no_tick_saw() {
        for seen in [false, true] {
            let f = Fake::new();
            let mut state = verdict_state(H);
            if seen {
                let open = serde_json::from_value(json!({
                    "state": {"repo": "o/r", "pr": 7, "state": "open", "title": "A title"},
                    "by": "host:h", "at": chrono::Utc::now(),
                }));
                state.pr_states.insert("o/r#7".into(), open.unwrap());
            }
            let (r, _) = f.run_review(H, None, None, Some(&state)).await;
            let wrote = r.unwrap().seen("o/r", 7);
            assert_eq!(wrote.is_some(), !seen);
            if let Some(o) = wrote {
                assert_eq!(o.state, crate::event::PrPhase::Merged);
                assert_eq!(o.head.as_deref(), Some(H));
                assert_eq!(o.title, crate::event::ForgeTitle::said("A title"));
            }
            // A repeated request finds it merged and says the same.
            let (r, _) = f.run_review(H, None, None, Some(&state)).await;
            assert_eq!(r.unwrap().seen("o/r", 7).is_some(), !seen);
        }
        // Only issued to a queue: not merged, so nothing is said of it.
        let issued = Merged {
            head: H.into(),
            commit: None,
            already: false,
            title: crate::event::ForgeTitle::said("A title"),
        };
        assert_eq!(issued.seen("o/r", 7), None);
    }

    #[test]
    fn a_merged_pr_is_never_written_as_a_close() {
        let gone = |merged| NotOpen {
            pr: 7,
            state: "MERGED".into(),
            merged,
        };
        let merged = |commit| {
            Some(Merged {
                head: "h2".into(),
                commit,
                already: true,
                title: None,
            })
        };
        let other_head = gone(merged(Some("m1".into()))).done("o/r", H);
        assert_eq!(
            (other_head.sha.as_str(), other_head.commit.as_deref()),
            ("h2", Some("m1"))
        );
        let unnamed = gone(merged(None)).done("o/r", H);
        assert_eq!(unnamed.commit.as_deref(), Some("h2"));
        let closed = gone(None).done("o/r", H);
        assert_eq!((closed.sha.as_str(), closed.commit), (H, None));
    }

    /// No host watches a merge the CLI only queued (#509): the note says how its lifecycle ends.
    #[test]
    fn a_locally_queued_merge_says_how_to_write_its_merge_done() {
        let n = queued_note("o/r", 7, H);
        assert!(n.contains("merge.done is not written"), "{n}");
        assert!(n.contains(&format!("agent-fleet merge o/r#7 {H}")), "{n}");
    }

    #[tokio::test]
    async fn a_pr_already_merged_at_the_approved_head_is_reported_not_merged_again() {
        let f = Fake::new();
        f.put("merged", "");
        let (r, _) = f.run(H, None).await;
        let m = r.unwrap();
        assert!(m.already && m.commit.as_deref() == Some("m1"), "{m:?}");
        assert!(!f.calls().contains("pr merge"));
    }

    #[test]
    fn the_merge_table_is_read_and_the_rest_ignored() {
        let c = config_of("brief = \"b.md\"\n[merge]\ngate = \"scripts/merge-gate.sh\"\nhost = \"box\"\n[profiles.x]\nkind = \"claude\"\n").unwrap();
        assert_eq!(c.gate.as_deref(), Some("scripts/merge-gate.sh"));
        assert_eq!(c.host.as_deref(), Some("box"));
        assert_eq!(config_of("brief = \"b.md\"\n").unwrap(), Config::default());
        assert!(
            config_of("[merge]\ngates = \"x\"\n").is_err(),
            "unknown key"
        );
        assert!(
            config_of("[merge]\ngate = \"../x.sh\"\n").is_err(),
            "outside the repo"
        );
        assert!(
            config_of("[merge]\ngate = \"/bin/true\"\n").is_err(),
            "absolute"
        );
        let full = "brief = \"b.md\"\n[merge]\ngate = \"g.sh\"\n[profiles.x]\nkind = \"claude\"\n[[rules]]\nprofile = \"x\"\n";
        crate::fleet_config::FleetConfig::parse(full)
            .expect("spawn reads a fleet.toml with [merge]");
    }

    #[test]
    fn a_submodule_patch_gives_both_pins_and_a_file_patch_none() {
        let a = "5762a54520a35acae97c676c68c7306f9d27d330";
        let b = "b5500707cad7da0f8fb8736bcfa09a0206872d2c";
        let p = format!("@@ -1 +1 @@\n-Subproject commit {a}\n+Subproject commit {b}");
        assert_eq!(pin_change(&p), Some((a.into(), b.into())));
        assert_eq!(
            pin_change(&format!("@@ -0,0 +1 @@\n+Subproject commit {b}")),
            None
        );
        assert_eq!(pin_change("@@ -1 +1 @@\n-a\n+b"), None);
    }

    #[test]
    fn submodule_urls_on_github_name_their_repo() {
        for u in [
            "https://github.com/o/sub.git",
            "https://github.com/o/sub",
            "git@github.com:o/sub.git",
            "ssh://git@github.com/o/sub.git",
            "../sub.git",
        ] {
            assert_eq!(github_slug(u, "o/r").as_deref(), Some("o/sub"), "{u}");
        }
        assert_eq!(github_slug("https://gitlab.com/o/sub.git", "o/r"), None);
        assert_eq!(github_slug("https://github.com/o", "o/r"), None);
    }

    #[test]
    fn required_checks_pass_wait_or_fail() {
        let v = |b: &[(&str, &str)]| {
            json!(
                b.iter()
                    .map(|(n, b)| json!({"name": n, "bucket": b}))
                    .collect::<Vec<_>>()
            )
        };
        assert_eq!(
            checks(&v(&[("build", "pass"), ("lint", "skipping")])),
            Ok(None)
        );
        assert_eq!(
            checks(&v(&[("build", "pass"), ("mac", "pending")])),
            Ok(Some(vec!["mac".into()]))
        );
        assert_eq!(
            checks(&v(&[
                ("build", "fail"),
                ("mac", "pending"),
                ("x", "cancel")
            ])),
            Err(vec!["build".into(), "x".into()])
        );
        assert_eq!(
            checks(&v(&[])),
            Err(vec![]),
            "no required checks proves nothing"
        );
    }
}

#[cfg(test)]
mod ownerless_tests {
    use super::*;
    use std::os::unix::process::CommandExt as _;

    #[test]
    fn a_noted_gate_counts_while_its_group_lives_and_is_no_strangers() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join(GATE_NOTE);
        assert_eq!(ownerless(&note), None, "no gate ever ran");
        let mut gate = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let group = gate.id();
        let started = crate::platform::started(group).unwrap().timestamp();
        std::fs::write(&note, format!("{group} {started} 7")).unwrap();
        assert_eq!(ownerless(&note), Some((group, 7)));
        std::fs::write(&note, format!("{group} {} 7", started - 600)).unwrap();
        assert_eq!(ownerless(&note), None, "the number went to another process");
        std::fs::write(&note, format!("{group} {started} 7")).unwrap();
        gate.kill().unwrap();
        gate.wait().unwrap();
        assert_eq!(ownerless(&note), None, "it ended");
    }

    #[tokio::test]
    async fn a_gate_that_ends_takes_its_note_out() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join(GATE_NOTE);
        let cmd = tokio::process::Command::new("true");
        grouped(cmd, "a gate", 7, &|_| {}, Some(&note))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&note).unwrap_or_default(), "");
    }
}
