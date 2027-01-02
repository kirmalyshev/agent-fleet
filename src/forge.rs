//! Which forge a repository is on (#2141), and so whether `gh` may be asked about it. The
//! machine's fleet.toml says it in `[forge."owner/repo"]` (`kind = "none"`: no forge, only git);
//! with no entry the checkout's `origin` does. Every `gh` command is made by `github::command`,
//! which asks here.
//!
//! Two questions, not one: [`for_proof`] before anything is deleted, [`to_ask`] for every other
//! call. Asked by name alone, a GitHub repository of the same name (a mirror) would answer for a
//! repository that is elsewhere.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub mod connect;
pub mod github;
#[cfg(test)]
pub(crate) use github::{GH_HERE, NO_GH};
pub mod gitlab;
pub mod onedev;
mod open;
mod reads;
mod remote;
mod server;
mod writes;

pub use github::issues::{close_issue, named as issues_named, open_prs_naming};
pub use github::orphans::{
    close_orphan_pr, open_prs_of_branch, orphan_issues, orphan_merged_prs, orphan_open_prs,
    orphan_pr_now,
};
pub(crate) use open::Landing;
pub use open::{Check, OpenPr, Opened, Pr};
pub use reads::*;
pub use remote::Remote;
pub use writes::*;

/// As many open PRs as [`open_prs`] lists: a list this long may be cut short.
pub const OPEN_PRS_LIMIT: usize = 200;

/// An open PR by its head branch.
#[derive(Debug, Clone, Deserialize)]
pub struct Head {
    pub number: u64,
    #[serde(rename = "headRefName")]
    pub branch: String,
    #[serde(rename = "isCrossRepository")]
    pub fork: bool,
    /// Its head commit; `None` when this list does not ask for it.
    #[serde(rename = "headRefOid", default)]
    pub sha: Option<String>,
    /// What the reviews decided, empty for nothing yet; `None` as for `sha`.
    #[serde(rename = "reviewDecision", default)]
    pub review: Option<String>,
}

/// How a PR ended, and its checks as they then stood: a merge before a tick saw it green.
pub struct Ended {
    pub state: crate::event::PrState,
    pub pr: OpenPr,
}

/// The open PRs of `repo`, at most [`OPEN_PRS_LIMIT`], only the fleet's account's when `mine`.
pub async fn open_prs(gh: &str, repo: &str, mine: bool) -> Result<Vec<OpenPr>> {
    github::open_prs(gh, repo, mine).await
}

/// [`open_prs`] for a command that waits: what `dev prs` shows, so without the head, the review
/// and the base.
pub fn open_prs_now(repo: &str, mine: bool) -> Result<Vec<OpenPr>> {
    github::open_prs_now(&github::bin(), repo, mine)
}

/// The open PRs `dev prs` shows of `repo`: its forge's, none where it has none or one the fleet
/// cannot ask.
pub async fn open_prs_listed(repo: &str, mine: bool) -> Result<Vec<OpenPr>> {
    match to_ask(repo) {
        Forge::GitHub => open_prs_now(repo, mine),
        Forge::None => Ok(Vec::new()),
        Forge::Elsewhere => match sources().remote(repo)? {
            Some(server) => server.open_prs(mine).await,
            None => Ok(Vec::new()),
        },
    }
}

/// The server a pull request or a comment of `repo` is written to. On GitHub the fleet has no
/// command of its own for it, and `gh` is named instead.
pub fn writes_to(repo: &str, gh: &str) -> Result<Remote> {
    if let Some(server) = sources().remote(repo)? {
        return Ok(server);
    }
    match to_ask(repo) {
        Forge::GitHub => bail!("{repo} is on GitHub: use `{gh}`"),
        Forge::None => require_github(repo).map(|()| unreachable!("it has no forge")),
        Forge::Elsewhere => bail!(
            "{repo} names no server the fleet writes to: fleet.toml needs [forge.\"{repo}\"] with kind = \"onedev\" or \"gitlab\""
        ),
    }
}

/// A pull request whose source is one branch.
#[derive(Debug, Clone, PartialEq)]
pub struct BranchPull {
    pub number: u64,
    pub url: String,
    /// `None` where the forge does not say: the branch's commit on the server.
    pub head: Option<String>,
    pub open: bool,
}

/// GitHub's pull requests of `branch`, closed and merged too.
pub fn pulls_of_branch(
    gh: &str,
    repo: &str,
    branch: &str,
    limit: std::time::Duration,
) -> Result<Vec<BranchPull>> {
    github::pulls_of_branch(gh, repo, branch, limit)
}

/// A new pull request on GitHub of the pushed `branch` into `base`.
pub fn create_pull(
    gh: &str,
    repo: &str,
    branch: &str,
    base: &str,
    title: &str,
    body: &str,
    limit: std::time::Duration,
) -> Result<BranchPull> {
    github::create_pull(gh, repo, branch, base, title, body, limit)
}

/// The open PR `n` of `repo`.
pub async fn open_pr(gh: &str, repo: &str, n: u64) -> Result<OpenPr> {
    github::open_pr(gh, repo, n).await
}

/// The head branches of the open PRs of `repo`, anyone's, at most `limit`.
pub async fn open_heads(gh: &str, repo: &str, limit: usize) -> Result<Vec<Head>> {
    github::open_heads(gh, repo, limit).await
}

/// The state and the file of CI workflow `id`; [`NotFound`] when the forge knows none.
pub async fn workflow(gh: &str, repo: &str, id: u64) -> Result<(String, String)> {
    github::workflow(gh, repo, id).await
}

/// The last updated closed PRs of `repo` into `base`, as GitHub lists them.
pub async fn closed_prs(gh: &str, repo: &str, base: &str, n: usize) -> Result<serde_json::Value> {
    github::closed_prs(gh, repo, base, n).await
}

/// The annotations of the CI job `job`, as GitHub lists them.
pub async fn annotations(gh: &str, repo: &str, job: u64) -> Result<serde_json::Value> {
    github::annotations(gh, repo, job).await
}

/// The workflow's name, the conclusion, the event and the branch of run `id`.
pub async fn run_of(gh: &str, repo: &str, id: u64) -> Result<serde_json::Value> {
    github::run_of(gh, repo, id).await
}

/// The name of `repo`'s default branch.
pub async fn default_branch(gh: &str, repo: &str) -> Result<String> {
    github::default_branch(gh, repo).await
}

/// Whether the forge answers for `repo` at all.
pub async fn answers_for(gh: &str, repo: &str) -> Result<()> {
    github::answers_for(gh, repo).await
}

/// The names in folder `dir` of `branch`, `""` the root; [`NotFound`] when there is none.
pub async fn names_in(gh: &str, repo: &str, branch: &str, dir: &str) -> Result<Vec<String>> {
    github::names_in(gh, repo, branch, dir).await
}

/// The newest commit of `branch` that touched `path`, if any did.
pub async fn last_commit_of(
    gh: &str,
    repo: &str,
    branch: &str,
    path: &str,
) -> Result<Option<String>> {
    github::last_commit_of(gh, repo, branch, path).await
}

/// The newest `limit` CI runs of `repo`'s `branch` that `event` started, each with `fields`.
pub async fn runs_started_by(
    gh: &str,
    repo: &str,
    branch: &str,
    event: &str,
    fields: &str,
    limit: usize,
) -> Result<Vec<serde_json::Value>> {
    github::runs_started_by(gh, repo, branch, event, fields, limit).await
}

/// GitHub's time now, and how many REST calls are left this hour, from the headers of a real answer
/// about `repo`. It costs one call: `rate_limit` costs none and gives another count, which said
/// 4,999 left in the second a call was refused with none left.
pub async fn clock_and_calls(gh: &str, repo: &str) -> Result<(chrono::DateTime<chrono::Utc>, u64)> {
    github::clock_and_calls(gh, repo).await
}

/// The newest 100 CI runs of `repo` whose status is `status`.
pub async fn runs_that_are(gh: &str, repo: &str, status: &str) -> Result<Vec<serde_json::Value>> {
    github::runs_that_are(gh, repo, status).await
}

/// The newest 100 CI runs on `branch`.
pub async fn runs_on(gh: &str, repo: &str, branch: &str) -> Result<Vec<serde_json::Value>> {
    github::runs_on(gh, repo, branch).await
}

/// CI run `run` as it is now, with its `status` and `run_attempt`.
pub async fn run_now(gh: &str, repo: &str, run: u64) -> Result<serde_json::Value> {
    github::run_now(gh, repo, run).await
}

/// The jobs of CI run `run`: `jobs`, at most 100 of them, and `total_count`.
pub async fn run_jobs(gh: &str, repo: &str, run: u64) -> Result<serde_json::Value> {
    github::run_jobs(gh, repo, run).await
}

/// Cancels CI run `run`.
pub async fn cancel_run(gh: &str, repo: &str, run: u64) -> Result<()> {
    github::cancel_run(gh, repo, run).await
}

/// How the commit `head` stands to `base`: `ahead`, `behind`, `identical` or `diverged`.
pub async fn compare_status(gh: &str, repo: &str, base: &str, head: &str) -> Result<String> {
    github::compare_status(gh, repo, base, head).await
}

/// The program a repository's forge is asked through, for a caller that hands it on:
/// `AGENT_FLEET_GH`, else `gh`.
pub fn program() -> String {
    github::bin()
}

/// What to say of `gh`'s sign-in; `None` when it is signed in.
pub fn sign_in(gh: &Path, limit: std::time::Duration) -> Option<String> {
    github::sign_in(gh, limit)
}

/// Whether the `gh` program starts at all.
pub fn runs(gh: &str) -> Result<()> {
    github::command(gh, &["--version"])?.output()?;
    Ok(())
}

/// How many closed PRs of `repo` have the commit `sha` as their head. No answer is an `Err`
/// that says why, never a count.
pub async fn closed_prs_headed(
    gh: &str,
    repo: &str,
    sha: &str,
    limit: std::time::Duration,
) -> Result<u32, String> {
    github::closed_prs_headed(gh, repo, sha, limit).await
}

/// Which pull request has a commit as its head, the most that can be said of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Headed {
    Merged,
    /// Closed and not merged: it can be opened again.
    Closed,
    /// None, or an open one.
    No,
}

/// Which pull request of `repo` has the commit `sha` as its head. No answer is an `Err`.
pub async fn headed(
    gh: &str,
    repo: &str,
    sha: &str,
    limit: std::time::Duration,
) -> Result<Headed, String> {
    github::headed(gh, repo, sha, limit).await
}

/// The forge's answer to "what changed among the issues", with what its next question needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Changes {
    /// 200, 304 for no change since the mark, or why it does not say.
    pub status: u16,
    /// The issues and pull requests as the forge words them; `None` when it did not say.
    pub items: Option<Vec<serde_json::Value>>,
    pub mark: Option<String>,
    /// How many calls of the hour are left, and when the next hour begins.
    pub left: Option<i64>,
    pub again: Option<chrono::DateTime<chrono::Utc>>,
}

/// As many as one page of `changed` holds at most.
pub const CHANGES_A_PAGE: usize = github::changes::PAGE;

/// Page `page` of the issues and pull requests of `repo` touched since `since`, or of all open
/// ones; with the `mark` of the same question's last answer an unchanged one costs no call.
pub async fn changed(
    gh: &str,
    repo: &str,
    since: Option<chrono::DateTime<chrono::Utc>>,
    page: usize,
    mark: Option<&str>,
) -> Result<Changes> {
    github::changes::changed(gh, repo, since, page, mark).await
}

/// Where the forge says a record stands, and since when. A reopening has no date of the forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Told {
    pub state: crate::event::RecordState,
    pub at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Told {
    /// The end it gives a task: none while the record is open.
    pub fn task_end(&self) -> Option<crate::event::TaskState> {
        use crate::event::{RecordState, TaskState};
        match self.state {
            RecordState::Open => None,
            RecordState::Completed => Some(TaskState::Completed),
            RecordState::NotPlanned => Some(TaskState::Canceled),
        }
    }
}

/// How many records one query of [`record_states`] asks about.
pub const RECORDS_A_QUERY: usize = 50;

/// Where `repo`'s records (issues or pull requests) stand. One the forge did not answer for is
/// not in the map, and a read that failed is an `Err`.
pub async fn record_states(gh: &str, repo: &str, recs: &[u64]) -> Result<BTreeMap<u64, Told>> {
    github::states::record_states(gh, repo, recs).await
}

/// Every PR of `repo` the fleet's account wrote, the last 1000: one that is missing may still
/// exist, so a list proves only what it holds.
pub fn own_prs(gh: &str, repo: &str, limit: std::time::Duration) -> Result<Vec<Pr>> {
    github::own_prs(gh, repo, limit)
}

/// The merged PRs of `repo` whose head branch is `branch`, anyone's.
pub fn merged_prs_of(
    gh: &str,
    repo: &str,
    branch: &str,
    limit: std::time::Duration,
) -> Result<Vec<Pr>> {
    github::merged_prs_of(gh, repo, branch, limit)
}

/// [`open_heads`] for a command that waits, within `limit`.
pub fn open_heads_now(
    gh: &str,
    repo: &str,
    max: usize,
    limit: std::time::Duration,
) -> Result<Vec<Head>> {
    github::open_heads_now(gh, repo, max, limit)
}

/// How a PR that left the open list ended: `None` while it is still open. A number that is no
/// pull request reads as closed, which ends a lifecycle opened under an issue number.
pub async fn ended_pr(gh: &str, repo: &str, pr: u64) -> Result<Option<Ended>> {
    match sources().remote(repo)? {
        Some(server) => within(15, server.ended_pr(repo, pr)).await,
        None => github::ended_pr(gh, repo, pr).await,
    }
}

/// The server the settings name for `repo`, of either kind, if they do. An entry that cannot be
/// read names none.
pub fn remote_of(repo: &str) -> Option<Remote> {
    sources().remote(repo).ok().flatten()
}

/// The jobs the settings name for merges of `repo`; empty when they name none.
pub fn required_jobs(repo: &str) -> Result<Vec<String>> {
    let Some(dir) = sources().config_dir else {
        return Ok(Vec::new());
    };
    for kind in ["onedev", "gitlab"] {
        let entries = crate::fleet_config::forge_entries(&dir, kind)?;
        if let Some((_, e)) = entries.iter().find(|(n, _)| n.eq_ignore_ascii_case(repo)) {
            return Ok(e.required_jobs.clone().unwrap_or_default());
        }
    }
    Ok(Vec::new())
}

/// The machine's fleet.toml, as a refusal names it.
pub fn settings_file() -> String {
    match sources().config_dir {
        Some(dir) => dir.join("fleet.toml").display().to_string(),
        None => "the machine's fleet.toml".into(),
    }
}

/// Refuses a repository whose pull requests the fleet cannot read: one on neither GitHub nor a
/// server the settings name.
pub fn require_pulls(repo: &str) -> Result<()> {
    match sources().remote(repo)? {
        Some(_) => Ok(()),
        None => require_github(repo),
    }
}

/// The page of the pull request `<repo>#<n>`.
pub fn pr_url(repo: &str, n: u64) -> String {
    match remote_of(repo) {
        Some(server) => server.pr_url(n),
        None => format!("https://github.com/{repo}/pull/{n}"),
    }
}

/// Where the head of a pull request of `slug` is fetched from in a checkout of `repo` whose
/// `origin` is `origin`: the spawn of its reviewer fetches it from there, and the retire that
/// proves that reviewer's tree asks there (#2830).
pub(crate) fn pr_remote(origin: &str, repo: &str, slug: &str) -> String {
    if slug.eq_ignore_ascii_case(repo) {
        "origin".to_string()
    } else {
        fetch_remote(origin.trim(), slug)
    }
}

/// Where to fetch `slug` from: GitHub over the transport `origin` uses (ssh or https).
fn fetch_remote(origin: &str, slug: &str) -> String {
    if origin.starts_with("git@github.com:") {
        format!("git@github.com:{slug}.git")
    } else if origin.starts_with("ssh://git@github.com/") {
        format!("ssh://git@github.com/{slug}.git")
    } else {
        format!("https://github.com/{slug}.git")
    }
}

/// The ref a fetch of the head of the pull request `n` of `repo` asks for.
pub fn pr_ref(repo: &str, n: u64) -> String {
    match remote_of(repo) {
        Some(server) => server.pr_ref(n),
        None => format!("pull/{n}/head"),
    }
}

/// How a tell writes the pull request `n` of `repo`: `#pr<n>` where `#<n>` is an issue.
pub fn pr_name(repo: &str, n: u64) -> String {
    match remote_of(repo) {
        Some(_) => format!("{repo}#pr{n}"),
        None => format!("{repo}#{n}"),
    }
}

/// Of `repos`, those that number issues and pull requests apart; `None` when the settings
/// cannot be read, so nothing is said of any.
pub fn numbered_apart(repos: &[String]) -> Option<Vec<String>> {
    let s = sources();
    let mut apart = Vec::new();
    for repo in repos {
        if s.remote(repo).ok()?.is_some() {
            apart.push(repo.clone());
        }
    }
    Some(apart)
}

/// What a forge says of an issue. A caller that needs one field leaves the others.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Issue {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
}

/// What of `<repo>#<n>` the forge does not know.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NotAPr {
    /// The number is no pull request.
    Number,
    Repository,
}

/// The head of a pull request and the commits the forge lists for it.
#[derive(Debug, Clone, PartialEq)]
pub struct PrCommits {
    pub head: String,
    pub commits: Vec<String>,
    /// The forge cut the list short: a commit missing from it may still be the PR's.
    pub cut: bool,
}

/// Whether the forge says `<repo>#<n>` is not a pull request, and why. No answer is not a yes.
pub async fn not_a_pr(gh: &str, repo: &str, n: u64) -> Option<NotAPr> {
    match sources().remote(repo).ok()? {
        Some(server) => within(15, async { Ok(server.not_a_pr(n).await) })
            .await
            .ok()?,
        None => github::not_a_pr(gh, repo, n).await,
    }
}

/// Whether `<repo>#<pr>` is still open, within 10 s; an unreadable one is no proof either way.
pub async fn pr_open(gh: &str, repo: &str, pr: u64) -> Result<bool> {
    match sources().remote(repo)? {
        Some(server) => within(10, server.pr_open(pr)).await,
        None => github::pr_open(gh, repo, pr).await,
    }
}

/// The head and commits of `<repo>#<pr>`, within 10 s.
pub async fn pr_commits(gh: &str, repo: &str, pr: u64) -> Result<PrCommits> {
    match sources().remote(repo)? {
        Some(server) => within(10, server.pr_commits(pr)).await,
        None => github::pr_commits(gh, repo, pr).await,
    }
}

/// The head of `<repo>#<pr>` where a server of the settings has it; `None` for every other repository.
async fn server_head(repo: &str, pr: u64) -> Result<Option<String>> {
    match sources().remote(repo)? {
        Some(server) => Ok(Some(within(10, server.pr_commits(pr)).await?.head)),
        None => Ok(None),
    }
}

/// `read`, which may be several requests, within `secs` in all.
async fn within<T>(secs: u64, read: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(std::time::Duration::from_secs(secs), read)
        .await
        .with_context(|| format!("the server did not answer within {secs} s"))?
}

/// Whether `error`, of a call above, says there is no such repository, or none this account
/// may see.
pub fn says_no_such_repo(error: &str) -> bool {
    github::no_such_repo(error)
}

/// The issue `n` of `repo`.
pub async fn issue(repo: &str, n: u64) -> Result<Issue> {
    github::issue(&github::bin(), repo, n).await
}

/// Whether the issue `n` of `repo` is closed, within 20 s; `None` when the forge says nothing
/// usable. `gh` is the program to run for a repository on GitHub.
pub async fn issue_closed(gh: &str, repo: &str, n: &str) -> Option<bool> {
    github::issue_closed(gh, repo, n).await
}

/// What the forge's CLI says about a `github.com` URL that answered 404 anonymously (#2351).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkCheck {
    /// Confirmed to exist via authenticated API.
    Exists,
    /// Confirmed missing (authenticated API answered 404).
    Missing(String),
    /// Cannot tell (unsupported URL shape, `gh` missing or not signed in, 401/403, or other error).
    Unknown,
    /// Network or timeout error from `gh`.
    Offline,
}

/// Checks whether a `github.com` URL exists using the host's `gh` login, within `limit` (#2351).
pub async fn check_github_link(url: &str, limit: std::time::Duration) -> LinkCheck {
    github::check_link(&github::bin(), url, limit).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forge {
    GitHub,
    /// fleet.toml says `none`: the repository has no pull requests and no issues.
    None,
    /// Not GitHub, as far as this machine can tell: `gh` is not asked, and nothing is known.
    Elsewhere,
}

/// Where this process reads the entries and the checkouts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sources {
    /// The machine's config dir: `fleet.toml`.
    pub config_dir: Option<PathBuf>,
    /// The data dir, where the host noted its `--repo` flags.
    pub data_dir: Option<PathBuf>,
}

static SOURCES: OnceLock<Sources> = OnceLock::new();

/// Said once, when the process knows its instance.
pub(crate) fn read_from(config_dir: Option<PathBuf>, data_dir: PathBuf) {
    let _ = SOURCES.set(Sources {
        config_dir,
        data_dir: Some(data_dir),
    });
}

fn sources() -> Sources {
    SOURCES.get().cloned().unwrap_or_default()
}

/// **Never a proof.** For a call that deletes nothing: the entry, else the `origin` of this
/// machine's checkout, else (no checkout here to read) GitHub, as before there were entries.
pub fn to_ask(repo: &str) -> Forge {
    sources().to_ask(repo)
}

/// For what proves work safe to delete: GitHub only when `tree`'s own `origin` is a github.com
/// address. An entry that names no GitHub overrides it.
pub fn for_proof(repo: &str, tree: &Path) -> Forge {
    sources().for_proof(repo, tree)
}

/// Refuses what needs a pull request or an issue of a repository that is not on GitHub.
pub fn require_github(repo: &str) -> Result<()> {
    match to_ask(repo) {
        Forge::GitHub => Ok(()),
        Forge::None => bail!(
            "{repo} has no forge: it has no issues and no pull requests. Start work with `--title`; a worker reports `tell <lead> DONE <ref> \"... branch <branch>, sha <pushed head>\"`, and the lead merges exactly that sha with git"
        ),
        Forge::Elsewhere => bail!(
            "{repo} is not on GitHub as far as this machine can tell (its checkout's origin, or [forge.\"{repo}\"] in fleet.toml), so `gh` is not asked about it"
        ),
    }
}

/// Whether a repository connected on this machine is on GitHub: only then is `gh` needed.
pub fn any_connected_on_github() -> bool {
    let s = sources();
    s.connected().keys().any(|r| s.to_ask(r) == Forge::GitHub)
}

/// Whether repositories are connected here and `gh` is of no use to any of them.
pub fn no_connected_repo_on_github() -> bool {
    !sources().connected().is_empty() && !any_connected_on_github()
}

/// What is said of one repository's entry now, by `doctor` and by `repo add`: `(broken,
/// repository, what)`.
pub async fn entry_findings(
    repo: &str,
    entry: crate::fleet_config::ForgeServer,
) -> Vec<(bool, String, String)> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let gitlab = entry.kind == "gitlab";
    if let Some(file) = missing_token(&entry, home.as_deref()) {
        let what = format!(
            "no token yet in {}. In your own terminal, not in an agent's chat: {}  Then `agent-fleet doctor`. {}",
            file.display(),
            connect::token_command(&file),
            connect::rights(&entry.kind)
        );
        return vec![(true, repo.into(), what)];
    }
    match gitlab {
        true => gitlab_looked(repo.into(), entry, home.as_deref()).await,
        false => onedev_looked(repo.into(), entry, home.as_deref()).await,
    }
}

/// Whether a server can be worked with as it stands.
pub enum Reach {
    Answers,
    NoToken(PathBuf),
    Refused(PathBuf),
    Silent,
    /// Anything else, in the server check's words.
    Other(String),
}

/// Asks the server of `entry` to sign the token in, and nothing more than `doctor` asks.
pub async fn reach(entry: &crate::fleet_config::ForgeServer) -> Reach {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let home = home.as_deref();
    if let Some(file) = missing_token(entry, home) {
        return Reach::NoToken(file);
    }
    let checked = async {
        match entry.kind == "gitlab" {
            true => {
                let server = gitlab_server(entry, home)?;
                let file = server.token_file().to_path_buf();
                Ok::<_, anyhow::Error>((file, server.check().await.map(drop)))
            }
            false => {
                let server = onedev_server(entry, home)?;
                let file = server.token_file().to_path_buf();
                Ok((file, server.check().await.map(drop)))
            }
        }
    };
    match tokio::time::timeout(onedev::LIMIT, checked).await {
        Err(_) => Reach::Silent,
        Ok(Err(e)) => Reach::Other(format!("{e:#}")),
        Ok(Ok((_, Ok(())))) => Reach::Answers,
        Ok(Ok((file, Err(e)))) if e.downcast_ref::<server::TokenRefused>().is_some() => {
            Reach::Refused(file)
        }
        Ok(Ok((_, Err(e)))) if e.chain().any(|c| c.is::<reqwest::Error>()) => Reach::Silent,
        Ok(Ok((_, Err(e)))) => Reach::Other(format!("{e:#}")),
    }
}

/// The token's file `entry` names, when it is not there.
fn missing_token(entry: &crate::fleet_config::ForgeServer, home: Option<&Path>) -> Option<PathBuf> {
    let (url, token_file) = (entry.url.as_deref()?, entry.token_file.as_deref()?);
    let (.., file) = server::address(url, token_file, home).ok()?;
    // Only a file that is not there: one that cannot be read is said by the check.
    matches!(file.try_exists(), Ok(false)).then_some(file)
}

/// What `doctor` says of each repository of this machine whose `[forge]` entry names a server:
/// `(broken, repository, what)`, `broken` when a person has something to put right. It asks the
/// servers only to read.
pub async fn server_findings(config_dir: &Path) -> Vec<(bool, String, String)> {
    let entries = |kind| crate::fleet_config::forge_entries(config_dir, kind);
    let (onedev, gitlab) = match (entries("onedev"), entries("gitlab")) {
        (Ok(o), Ok(g)) => (o, g),
        (Err(e), _) | (_, Err(e)) => {
            return vec![(true, "fleet.toml".into(), format!("[forge]: {e:#}"))];
        }
    };
    let looked = onedev
        .into_iter()
        .chain(gitlab)
        .map(|(repo, entry)| async move { entry_findings(&repo, entry).await });
    futures_util::future::join_all(looked).await.concat()
}

/// The lines of one repository, within [`onedev::LIMIT`] for all its calls together.
async fn onedev_looked(
    repo: String,
    entry: crate::fleet_config::ForgeServer,
    home: Option<&Path>,
) -> Vec<(bool, String, String)> {
    let checked = tokio::time::timeout(onedev::LIMIT, onedev_checked(&entry, home)).await;
    let checked = checked.unwrap_or_else(|_| {
        let url = entry.url.as_deref().unwrap_or_default();
        Err(anyhow::anyhow!(
            "{url} did not answer within {} s",
            onedev::LIMIT.as_secs()
        ))
    });
    let mut out = Vec::new();
    let jobs = jobs_line(&entry);
    let (broken, what) = match checked {
        Ok((branch, warning)) => {
            out.extend(warning.map(|w| (true, repo.clone(), w)));
            let what = format!(
                "OneDev answers and the token signs in{branch}. `dev prs` lists its pull requests, agents open, review and merge them. {jobs}. Whether the token may push is not checked: the first merge shows it. The fleet merges only with a merge commit: a pull request set to squash or rebase is merged by a person. OneDev has no merge queue, and a branch that requires a review is merged by a person"
            );
            (false, what)
        }
        Err(e) => (true, format!("{e:#}")),
    };
    out.push((broken, repo, what));
    out
}

fn onedev_server(
    entry: &crate::fleet_config::ForgeServer,
    home: Option<&Path>,
) -> Result<onedev::Server> {
    let (Some(url), Some(token_file)) = (&entry.url, &entry.token_file) else {
        bail!("its [forge] entry needs url (server and project) and token_file");
    };
    onedev::Server::new(url, token_file, home)
}

/// Said once per repository, by `doctor`: the list is not compared with the server's.
fn jobs_line(entry: &crate::fleet_config::ForgeServer) -> String {
    match entry.required_jobs.as_deref() {
        Some(jobs) if !jobs.is_empty() => format!(
            "A merge wants a green build of {} (required_jobs, a person's word: it is not compared with the server's) and of every other job of the commit",
            jobs.join(", ")
        ),
        _ => "No required_jobs is named, so `agent-fleet merge` merges nothing there".into(),
    }
}

/// The warning for a token's file that others on this computer can read.
fn open_to_others(file: &Path) -> Option<String> {
    std::fs::metadata(file)
        .is_ok_and(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o077 != 0)
        .then(|| {
            format!(
                "others on this computer can read {}: chmod 600 it",
                file.display()
            )
        })
}

fn gitlab_server(
    entry: &crate::fleet_config::ForgeServer,
    home: Option<&Path>,
) -> Result<gitlab::Server> {
    let (Some(url), Some(token_file)) = (&entry.url, &entry.token_file) else {
        bail!("its [forge] entry needs url (server and project) and token_file");
    };
    gitlab::Server::new(url, token_file, home)
}

/// The lines of one repository on GitLab.
async fn gitlab_looked(
    repo: String,
    entry: crate::fleet_config::ForgeServer,
    home: Option<&Path>,
) -> Vec<(bool, String, String)> {
    let checked = match gitlab_server(&entry, home) {
        Ok(server) => {
            let found = tokio::time::timeout(onedev::LIMIT, server.check()).await;
            let found = found.unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "the server did not answer within {} s",
                    onedev::LIMIT.as_secs()
                ))
            });
            found.map(|f| (f, open_to_others(server.token_file())))
        }
        Err(e) => Err(e),
    };
    let (found, warning) = match checked {
        Ok(c) => c,
        Err(e) => return vec![(true, repo, format!("{e:#}"))],
    };
    let mut out: Vec<_> = warning
        .map(|w| (true, repo.clone(), w))
        .into_iter()
        .collect();
    let branch = found
        .default_branch
        .map_or_else(|| "no commit yet".into(), |b| format!("default branch {b}"));
    let push = match found.can_push {
        Some(true) => "The token may push to the default branch".to_string(),
        Some(false) => format!(
            "The token may not push to the default branch: agents open and review, and a merge there will be refused. {}",
            connect::rights("gitlab")
        ),
        None => "Whether the token may push was not answered".into(),
    };
    let cannot = match found.cannot.is_empty() {
        true => String::new(),
        false => format!(
            ". The fleet will not merge this project as it is set: {}",
            found.cannot.join(", ")
        ),
    };
    out.push((
        false,
        repo,
        format!(
            "GitLab answers and the token signs in as {}; {branch}. `dev prs` lists its merge requests, agents open, review and merge them. {}. A merge takes a branch of this project that holds its base. {push}{cannot}",
            found.user,
            jobs_line(&entry)
        ),
    ));
    out
}

async fn onedev_checked(
    entry: &crate::fleet_config::ForgeServer,
    home: Option<&Path>,
) -> Result<(String, Option<String>)> {
    let server = onedev_server(entry, home)?;
    let found = server.check().await?;
    let warning = open_to_others(server.token_file());
    let branch = found
        .default_branch
        .map_or_else(|| "no commit yet".into(), |b| format!("default branch {b}"));
    Ok((format!(" as {}; {branch}", found.user), warning))
}

/// What the entry says; `None` when there is none.
type Entry = Option<Forge>;

impl Sources {
    fn entry(&self, repo: &str) -> Entry {
        let dir = self.config_dir.as_deref()?;
        match crate::fleet_config::forge_kinds(dir) {
            Ok(kinds) => kinds
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(repo))
                .map(|(_, kind)| match kind.as_str() {
                    "github" => Forge::GitHub,
                    "none" => Forge::None,
                    _ => Forge::Elsewhere,
                }),
            // An entry that cannot be read is not no entry.
            Err(_) => Some(Forge::Elsewhere),
        }
    }

    /// The server of `repo`'s entry of kind `onedev`, when it has one.
    fn onedev(&self, repo: &str) -> Result<Option<onedev::Server>> {
        let Some(dir) = self.config_dir.as_deref() else {
            return Ok(None);
        };
        let entries = crate::fleet_config::forge_entries(dir, "onedev")?;
        let Some((_, entry)) = entries.iter().find(|(n, _)| n.eq_ignore_ascii_case(repo)) else {
            return Ok(None);
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        onedev_server(entry, home.as_deref()).map(Some)
    }

    /// The server of `repo`'s entry, of whichever kind it is.
    fn remote(&self, repo: &str) -> Result<Option<Remote>> {
        if let Some(server) = self.onedev(repo)? {
            return Ok(Some(Remote::OneDev(server)));
        }
        Ok(self.gitlab(repo)?.map(Remote::GitLab))
    }

    /// The server of `repo`'s entry of kind `gitlab`, when it has one.
    fn gitlab(&self, repo: &str) -> Result<Option<gitlab::Server>> {
        let Some(dir) = self.config_dir.as_deref() else {
            return Ok(None);
        };
        let entries = crate::fleet_config::forge_entries(dir, "gitlab")?;
        let Some((_, entry)) = entries.iter().find(|(n, _)| n.eq_ignore_ascii_case(repo)) else {
            return Ok(None);
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        gitlab_server(entry, home.as_deref()).map(Some)
    }

    fn connected(&self) -> BTreeMap<String, PathBuf> {
        let dir = self.config_dir.as_deref();
        let all = match &self.data_dir {
            Some(data) => crate::fleet_config::served(data, dir),
            None => dir.map_or_else(|| Ok(Default::default()), crate::fleet_config::registered),
        };
        all.unwrap_or_default()
    }

    fn checkout(&self, repo: &str) -> Option<PathBuf> {
        self.connected()
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(repo))
            .map(|(_, path)| path)
    }

    pub(crate) fn to_ask(&self, repo: &str) -> Forge {
        if let Some(said) = self.entry(repo) {
            return said;
        }
        match self.checkout(repo).and_then(|dir| origin(&dir)) {
            Some(url) => by_url(&url),
            None => Forge::GitHub,
        }
    }

    pub(crate) fn for_proof(&self, repo: &str, tree: &Path) -> Forge {
        match self.entry(repo) {
            Some(Forge::GitHub) | None => origin(tree).map_or(Forge::Elsewhere, |url| by_url(&url)),
            Some(other) => other,
        }
    }
}

fn by_url(url: &str) -> Forge {
    match crate::fleet_config::slug_from_url(url) {
        Some(_) => Forge::GitHub,
        None => Forge::Elsewhere,
    }
}

/// The address git would use for `origin`, any `insteadOf` of the machine applied.
pub(crate) fn origin(dir: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn a_cross_repository_fetch_uses_the_transport_of_origin() {
        assert_eq!(
            fetch_remote("git@github.com:o/a.git", "o/b"),
            "git@github.com:o/b.git"
        );
        assert_eq!(
            fetch_remote("ssh://git@github.com/o/a", "o/b"),
            "ssh://git@github.com/o/b.git"
        );
        assert_eq!(
            fetch_remote("https://github.com/o/a", "o/b"),
            "https://github.com/o/b.git"
        );
        assert_eq!(fetch_remote("", "o/b"), "https://github.com/o/b.git");
    }

    use super::*;

    pub(crate) fn checkout(dir: &Path, url: &str) {
        for args in [&["init", "-q"][..], &["remote", "add", "origin", url][..]] {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap();
            assert!(ok.success());
        }
    }

    #[test]
    fn the_entry_overrides_the_origin_and_no_checkout_is_not_a_proof() {
        let t = tempfile::tempdir().unwrap();
        let (cfg, gh, bare) = (
            t.path().join("cfg"),
            t.path().join("gh"),
            t.path().join("b"),
        );
        for d in [&cfg, &gh, &bare] {
            std::fs::create_dir(d).unwrap();
        }
        checkout(&gh, "git@github.com:o/r.git");
        checkout(&bare, "/srv/git/o/r.git");
        std::fs::write(
            cfg.join("fleet.toml"),
            format!(
                "[repos]\n\"o/bare\" = {bare:?}\n\"o/gh\" = {gh:?}\n\n[forge.\"o/none\"]\nkind = \"none\"\n\n[forge.\"o/later\"]\nkind = \"onedev\"\nurl = \"x\"\n"
            ),
        )
        .unwrap();
        let s = Sources {
            config_dir: Some(cfg.clone()),
            data_dir: None,
        };
        assert_eq!(s.to_ask("o/gh"), Forge::GitHub);
        assert_eq!(s.to_ask("o/bare"), Forge::Elsewhere);
        assert_eq!(s.to_ask("O/None"), Forge::None);
        assert_eq!(s.to_ask("o/later"), Forge::Elsewhere);
        assert_eq!(s.to_ask("o/unconnected"), Forge::GitHub);

        assert_eq!(s.for_proof("o/gh", &gh), Forge::GitHub);
        assert_eq!(s.for_proof("o/none", &gh), Forge::None);
        // A machine with no entry and no checkout in `[repos]` cannot prove by a mirror.
        assert_eq!(s.for_proof("o/unconnected", &bare), Forge::Elsewhere);
        assert_eq!(
            s.for_proof("o/unconnected", &t.path().join("no")),
            Forge::Elsewhere
        );

        std::fs::write(cfg.join("fleet.toml"), "forge = 3\n").unwrap();
        assert_eq!(s.to_ask("o/gh"), Forge::Elsewhere);
        assert_eq!(s.for_proof("o/gh", &gh), Forge::Elsewhere);
    }
}
