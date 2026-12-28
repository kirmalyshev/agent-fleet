//! "Save" on the board's Rules screen (#2823): the chosen merge mode as a pull request that
//! changes `[merge] mode` in the repository's `.agent-fleet/fleet.toml` and nothing else, and
//! the press as the person's recorded yes to it, at its head. Nothing is merged by the press.
//! A mode stricter than the one that counts is also written to this machine's own section.
//!
//! The commit is made with git's plumbing on an index of its own: the checkout's files and
//! index are not touched, so no `pre-commit` hook runs. The push runs the repository's
//! `pre-push` hook as any push does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use axum::Extension;
use axum::Json;
use axum::extract::State as AxState;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use super::super::super::{
    PRESS_REF, Scope, Shared, board_operator, checked, error, operator_only, reject,
};
use super::{Others, connected, runs_elsewhere, with_mode};
use crate::event::{
    Actor, ActorKind, AskAnswered, AskRaised, Body, COORDINATOR, Envelope, Event, Known, MsgSent,
};
use crate::fleet_config::{FleetConfig, MergeMode};
use crate::state::AskState;

/// The first published version that reads `[merge] mode` of a repository's own file. `None`
/// until the release's number is known, and Save writes nothing until then.
const FIRST_VERSION: Option<&str> = None;

/// The whole press: git, the repository's hook and the forge.
const LIMIT: Duration = Duration::from_secs(300);

const BRANCH: &str = "agent-fleet/merge-mode";
const FILE: &str = ".agent-fleet/fleet.toml";
const RULE: &str = "merge approval";

pub(crate) use crate::forge::BranchPull as Pull;

/// What Save asks of the server the repository is on.
pub(crate) trait Server {
    /// The pull requests whose source is `branch`.
    fn pulls(&self, branch: &str, limit: Duration) -> Result<Vec<Pull>>;
    /// Whether [`Server::pulls`] also lists closed and merged ones.
    fn lists_closed(&self) -> bool;
    fn open(
        &self,
        branch: &str,
        head: &str,
        base: &str,
        text: (&str, &str),
        limit: Duration,
    ) -> Result<Pull>;
}

struct GitHub {
    gh: String,
    slug: String,
}

impl Server for GitHub {
    fn pulls(&self, branch: &str, limit: Duration) -> Result<Vec<Pull>> {
        crate::forge::pulls_of_branch(&self.gh, &self.slug, branch, limit)
    }

    fn lists_closed(&self) -> bool {
        true
    }

    fn open(
        &self,
        branch: &str,
        _head: &str,
        base: &str,
        (title, body): (&str, &str),
        limit: Duration,
    ) -> Result<Pull> {
        crate::forge::create_pull(&self.gh, &self.slug, branch, base, title, body, limit)
    }
}

/// OneDev and GitLab, through [`crate::forge::Remote`].
struct Other(crate::forge::Remote, tokio::runtime::Handle);

impl Other {
    fn wait<T>(&self, limit: Duration, call: impl Future<Output = Result<T>>) -> Result<T> {
        self.1.block_on(async {
            (tokio::time::timeout(limit, call).await)
                .map_err(|_| anyhow!("the server did not answer in time"))?
        })
    }
}

impl Server for Other {
    fn pulls(&self, branch: &str, limit: Duration) -> Result<Vec<Pull>> {
        let open = self.wait(limit, self.0.open_of_branch(branch))?;
        Ok((open.into_iter())
            .map(|p| Pull {
                number: p.number,
                url: p.url,
                head: None,
                open: true,
            })
            .collect())
    }

    fn lists_closed(&self) -> bool {
        false
    }

    fn open(
        &self,
        branch: &str,
        head: &str,
        base: &str,
        (title, body): (&str, &str),
        limit: Duration,
    ) -> Result<Pull> {
        let made = (self.0).open(branch, head, title, Some(body), Some(base));
        let p = self.wait(limit, made)?;
        Ok(Pull {
            number: p.number,
            url: p.url,
            head: None,
            open: true,
        })
    }
}

/// The time left of the press's one limit.
struct Deadline(Instant);

impl Deadline {
    fn left(&self) -> Result<Duration> {
        let left = self.0.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("this took too long and was stopped");
        }
        Ok(left)
    }

    /// `cmd`'s stdout; what it or its hook said where it fails.
    fn run(&self, mut cmd: Command) -> Result<String> {
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        let out = crate::kill::limited_sync(cmd, self.left()?)?;
        if !out.status.success() {
            let said = [out.stderr, out.stdout].concat();
            let said = String::from_utf8_lossy(&said);
            let lines: Vec<&str> = said.lines().filter(|l| !l.trim().is_empty()).collect();
            let last = lines[lines.len().saturating_sub(5)..].join(" / ");
            bail!("git said: {}", last.trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn git(&self, dir: &Path, args: &[&str]) -> Result<String> {
        self.run(crate::git::untrusted(dir, args))
    }
}

/// `src` with `mode` as `[merge] mode`, every other byte kept.
fn with_top_mode(src: &str, mode: &str) -> Result<String> {
    let by_hand = "cannot set [merge] mode of the repository's file in place; write it by hand";
    let mut want: toml::Table = src.parse().context("the repository's fleet.toml")?;
    let merge = want
        .entry("merge")
        .or_insert_with(|| toml::Table::new().into());
    let merge = merge.as_table_mut().context(by_hand)?;
    merge.insert("mode".into(), mode.into());

    let value = toml::Value::String(mode.into()).to_string();
    let mut lines: Vec<String> = src.split_inclusive('\n').map(String::from).collect();
    let end_of = |l: &str| if l.ends_with("\r\n") { "\r\n" } else { "\n" };
    let newline = lines.first().map_or("\n", |l| end_of(l));
    let is_merge = |l: &String| l.split('#').next().is_some_and(|l| l.trim() == "[merge]");
    match lines.iter().position(is_merge) {
        Some(h) => {
            let end = (h + 1..lines.len())
                .find(|&i| crate::setup::is_header(&lines[i], None))
                .unwrap_or(lines.len());
            let old =
                (h + 1..end).find(|&i| crate::setup::key_of(&lines[i]).as_deref() == Some("mode"));
            match old {
                Some(i) => {
                    let said = src
                        .parse::<toml::Table>()?
                        .get("merge")
                        .and_then(|m| m.get("mode"))
                        .and_then(toml::Value::as_str)
                        .context(by_hand)?
                        .to_string();
                    let quoted = [format!("\"{said}\""), format!("'{said}'")];
                    let found = quoted.iter().find(|q| lines[i].contains(q.as_str()));
                    lines[i] = lines[i].replacen(found.context(by_hand)?.as_str(), &value, 1);
                }
                None => {
                    if !lines[h].ends_with('\n') {
                        lines[h].push_str(newline);
                    }
                    lines.insert(h + 1, format!("mode = {value}{newline}"));
                }
            }
        }
        None => {
            if let Some(last) = lines.last_mut()
                && !last.ends_with('\n')
            {
                last.push_str(newline);
            }
            lines.push(format!("[merge]{newline}"));
            lines.push(format!("mode = {value}{newline}"));
        }
    }
    let out = lines.concat();
    if out.parse::<toml::Table>().ok().as_ref() != Some(&want) {
        bail!(by_hand);
    }
    Ok(out)
}

/// Whether `after` differs from `before` in the mode line, and its header where there was
/// none, and in nothing else.
fn only_the_mode(before: &str, after: &str) -> bool {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    let front = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let back = (a[front..].iter().rev())
        .zip(b[front..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let is_mode = |l: &&str| crate::setup::key_of(l).as_deref() == Some("mode");
    let ours = |l: &&str| is_mode(l) || l.trim() == "[merge]";
    let (was, now) = (&a[front..a.len() - back], &b[front..b.len() - back]);
    was.len() <= 1 && was.iter().all(is_mode) && now.len() <= 2 && now.iter().all(ours)
}

/// Whether brief, profiles and rules stay what they are when the repository's file becomes
/// `after`: a file that only adds to the machine's, or none, turns into one read over it.
fn keeps_the_machines(machine: &Path, checkout: &Path, after: &str) -> Result<()> {
    let why = "a [merge] mode in the repository's file would change which brief, profiles or \
               rules its agents start with; write the whole file by hand";
    let src = std::fs::read_to_string(machine.join("fleet.toml")).context(why)?;
    let before = FleetConfig::parse(&src).context(why)?;
    let (cfg, _, alone) = crate::fleet_config::parse_over(after, Some(machine), checkout)?;
    let said = |dir: &Path, c: &FleetConfig| {
        let review = c.review_brief.as_ref().map(|b| dir.join(b));
        let brief = dir.join(&c.brief);
        format!("{brief:?} {review:?} {:?} {:?}", c.profiles, c.rules)
    };
    let dir = checkout.join(".agent-fleet");
    if alone.is_some() || said(machine, &before) != said(&dir, &cfg) {
        bail!(why);
    }
    Ok(())
}

/// The repository as the press found it on the server.
struct Base {
    branch: String,
    commit: String,
    /// The file there, with its git mode.
    file: Option<(String, String)>,
}

fn base(d: &Deadline, checkout: &Path) -> Result<Base> {
    let branch = crate::git::default_branch(checkout)
        .context("the hub's checkout does not say which branch is the default (origin/HEAD)")?;
    d.git(checkout, &["fetch", "--quiet", "origin", &branch])?;
    let at = format!("refs/remotes/origin/{branch}^{{commit}}");
    let commit = d
        .git(checkout, &["rev-parse", "--verify", &at])?
        .trim()
        .to_string();
    let listed = d.git(checkout, &["ls-tree", &commit, "--", FILE])?;
    let file = match listed.split_whitespace().next() {
        None => None,
        Some(kind @ ("100644" | "100755")) => {
            let text = d.git(checkout, &["show", &format!("{commit}:{FILE}")])?;
            Some((kind.to_string(), text))
        }
        Some(_) => bail!("{FILE} on {branch} is not a plain file"),
    };
    Ok(Base {
        branch,
        commit,
        file,
    })
}

/// A commit on `base` whose one change is `text` in [`FILE`].
fn commit(d: &Deadline, checkout: &Path, base: &Base, text: &str, title: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let (index, file) = (dir.path().join("index"), dir.path().join("fleet.toml"));
    std::fs::write(&file, text)?;
    let indexed = |args: &[&str]| {
        let mut cmd = crate::git::untrusted(checkout, args);
        cmd.env("GIT_INDEX_FILE", &index);
        d.run(cmd)
    };
    let file = file.to_str().context("a temporary path")?;
    let blob = indexed(&["hash-object", "-w", "--no-filters", "--", file])?;
    indexed(&["read-tree", &base.commit])?;
    let kind = base.file.as_ref().map_or("100644", |(kind, _)| kind);
    let entry = format!("{kind},{},{FILE}", blob.trim());
    indexed(&["update-index", "--add", "--cacheinfo", &entry])?;
    let tree = indexed(&["write-tree"])?;
    let made = indexed(&["commit-tree", tree.trim(), "-p", &base.commit, "-m", title])?;
    Ok(made.trim().to_string())
}

/// Whether `head` changes the mode line of [`FILE`] to `mode` against what it parted from
/// `base` at, and nothing else.
fn is_the_change(
    d: &Deadline,
    checkout: &Path,
    base: &Base,
    head: &str,
    mode: &str,
) -> Result<bool> {
    let from = d.git(checkout, &["merge-base", &base.commit, head])?;
    let from = from.trim();
    let args = [
        "diff-tree",
        "-r",
        "--name-only",
        "--no-commit-id",
        from,
        head,
    ];
    if d.git(checkout, &args)?.lines().ne([FILE]) {
        return Ok(false);
    }
    let after = d.git(checkout, &["show", &format!("{head}:{FILE}")])?;
    let had = d.git(checkout, &["ls-tree", from, "--", FILE])?;
    let before = if had.trim().is_empty() {
        String::new()
    } else {
        d.git(checkout, &["show", &format!("{from}:{FILE}")])?
    };
    let said = after.parse::<toml::Table>().ok();
    let said = said
        .as_ref()
        .and_then(|t| t.get("merge")?.get("mode")?.as_str());
    Ok(said == Some(mode) && only_the_mode(&before, &after))
}

/// Branches this hub pushed and could not open a pull request of, for a server that does not
/// list closed ones.
pub(crate) type Unopened = std::collections::HashSet<(String, String)>;

/// The pull request of the change, found or made, and its head.
#[allow(clippy::too_many_arguments)]
fn pull_request(
    d: &Deadline,
    server: &dyn Server,
    machine: &Path,
    checkout: &Path,
    slug: &str,
    mode: &str,
    first: &str,
    unopened: &mut Unopened,
) -> Result<(Pull, String)> {
    let base = base(d, checkout)?;
    let said = base.file.as_ref().map(|(_, text)| text.as_str());
    let title = format!("fleet.toml: [merge] mode = \"{mode}\"");
    let body = format!(
        "Everybody who runs agent-fleet on this repository needs version {first} or newer: an \
         older one knows no `[merge] mode` and starts no agent here.\n\nSaved on the board's \
         Rules page. It changes `[merge] mode` of `{FILE}` and nothing else."
    );
    for n in 1..100 {
        let branch = match n {
            1 => BRANCH.to_string(),
            n => format!("{BRANCH}-{n}"),
        };
        let at = format!("refs/heads/{branch}");
        let there = d.git(checkout, &["ls-remote", "origin", &at])?;
        let there = there.split_whitespace().next().map(str::to_string);
        let key = (slug.to_string(), branch.clone());
        let head = match there {
            None => {
                if said.is_some_and(|s| {
                    let t = s.parse::<toml::Table>().ok();
                    t.and_then(|t| t.get("merge")?.get("mode")?.as_str().map(String::from))
                        .as_deref()
                        == Some(mode)
                }) {
                    bail!("the repository's file on {} says that already", base.branch);
                }
                let text = with_top_mode(said.unwrap_or_default(), mode)?;
                if said.is_none_or(crate::fleet_config::is_addition) {
                    keeps_the_machines(machine, checkout, &text)?;
                }
                let head = commit(d, checkout, &base, &text, &title)?;
                if !is_the_change(d, checkout, &base, &head, mode)? {
                    bail!("the commit would change more than the mode; nothing was pushed");
                }
                let to = format!("{head}:{at}");
                // The one command that runs the repository's hook.
                d.run(crate::git::command(checkout, &["push", "origin", &to]))?;
                head
            }
            Some(head) => {
                let pulls = server.pulls(&branch, d.left()?)?;
                d.git(checkout, &["fetch", "--quiet", "origin", &branch])?;
                if let Some(open) = pulls.iter().find(|p| p.open) {
                    let head = open.head.clone().unwrap_or(head);
                    if !is_the_change(d, checkout, &base, &head, mode)? {
                        bail!("a pull request for this is open already: {}", open.url);
                    }
                    return Ok((open.clone(), head));
                }
                // Left over: ours to take up only if no pull request was ever opened for it.
                let ours = if server.lists_closed() {
                    pulls.is_empty()
                } else {
                    unopened.contains(&key)
                };
                if !ours || !is_the_change(d, checkout, &base, &head, mode)? {
                    continue;
                }
                head
            }
        };
        let made = server.open(&branch, &head, &base.branch, (&title, &body), d.left()?);
        return match made {
            Ok(pull) => {
                unopened.remove(&key);
                Ok((pull, head))
            }
            Err(e) => {
                unopened.insert(key);
                Err(e.context(format!(
                    "{branch} is pushed, the pull request is not opened; press Save again"
                )))
            }
        };
    }
    bail!("too many branches named {BRANCH} are left over on the server")
}

/// What Rules calls the mode on its screen.
fn label(mode: &str) -> &'static str {
    match MergeMode::of(mode) {
        MergeMode::Ask => "Ask me every time",
        MergeMode::Visible => "Ask me about what a user sees",
        MergeMode::Leads => "Leads decide",
        MergeMode::Never => "The fleet does not merge",
    }
}

/// The person's yes to `pull` at `head`: a question of rule "merge approval" that they
/// answered, and one tell to who carries the pull request. `false`: recorded already.
fn record(
    hub: &mut super::super::super::Hub,
    project: &str,
    slug: &str,
    mode: &str,
    pull: &Pull,
    head: &str,
    press: &str,
) -> Result<bool> {
    let (number, url) = (pull.number, pull.url.as_str());
    let has = |a: &crate::state::Ask| {
        a.rule.as_deref() == Some(RULE)
            && a.question.contains(head)
            && (a.reference.as_deref()).is_some_and(|r| hub.state.refers_to_pr(r, slug, number))
    };
    let done = hub.state.asks.values().any(|a| match a {
        AskState::Answered(a) => a.by.is_none() && a.approve && has(&a.ask),
        _ => false,
    });
    if done {
        return Ok(false);
    }
    let question = format!(
        "{} {url} at {head}. Saved on the board's Rules page.",
        saved_for(slug, mode)
    );
    let text = format!(
        "The person opened {url} with Save on the board's Rules page: {slug} merges by \
         \"{}\". Their yes to that setting is recorded at {head}. Its checks and a reader \
         are still owed: carry it to the merge.",
        label(mode)
    );
    let pull = Some((url, number));
    pressed(hub, project, slug, pull, question, true, press, text)?;
    Ok(true)
}

/// How the question of each press begins. [`last_is_yes`] reads the log back by these.
/// A mode's label is part of it: after a change of those words an older Save's yes counts no
/// more, and the box just does not ask.
fn saved_for(slug: &str, mode: &str) -> String {
    format!("Change how {slug} merges to \"{}\":", label(mode))
}

fn kept(slug: &str) -> String {
    format!("Keep how {slug} merges:")
}

/// "Keep mine", recorded as Save's yes is, with a no.
pub(super) fn keep(
    hub: &mut super::super::super::Hub,
    project: &str,
    slug: &str,
    mode: &str,
) -> Result<()> {
    let question = format!(
        "{} \"{}\". Said with Keep mine on the board's Rules page.",
        kept(slug),
        label(mode)
    );
    let text = format!(
        "The person pressed Keep mine on the board's Rules page: {slug} still merges by \"{}\".",
        label(mode)
    );
    let press = crate::event::new_id();
    pressed(hub, project, slug, None, question, false, &press, text)
}

/// Whether the newest of the person's presses for `slug` in `asks`, the log's questions and
/// answers in its order, is Save's yes to `mode`.
pub(super) fn last_is_yes(asks: &[Event], slug: &str, mode: &str) -> bool {
    let (yes, save) = (
        saved_for(slug, mode),
        format!("Change how {slug} merges to "),
    );
    let keep = kept(slug);
    let mut presses = HashMap::new();
    let mut last = false;
    for e in asks {
        let Body::Known(body) = &e.body else { continue };
        match body {
            Known::AskRaised(a) if a.rule.as_deref() == Some(RULE) => {
                if a.question.starts_with(&save) || a.question.starts_with(&keep) {
                    presses.insert(e.id.as_str(), a.question.starts_with(&yes));
                }
            }
            Known::AskAnswered(a) if e.actor == board_operator() => {
                if let Some(is_yes) = e.re.as_deref().and_then(|re| presses.get(re)) {
                    last = *is_yes && a.approve;
                }
            }
            _ => {}
        }
    }
    last
}

/// A press on the Rules page: a question of rule "merge approval" with the person's answer to
/// it, and one tell to who leads the project.
#[allow(clippy::too_many_arguments)]
fn pressed(
    hub: &mut super::super::super::Hub,
    project: &str,
    slug: &str,
    pull: Option<(&str, u64)>,
    question: String,
    approve: bool,
    press: &str,
    text: String,
) -> Result<()> {
    let now = chrono::Utc::now();
    let host = Actor {
        kind: ActorKind::Host,
        id: format!("host:{}", hub.local.host),
    };
    let envelope = |actor: Actor, body: Known| {
        let mut e = Envelope::new(actor, project, body);
        e.ts = now;
        e
    };
    let raised = AskRaised {
        question: question.clone(),
        options: Vec::new(),
        recommendation: None,
        context: pull.map(|(url, _)| url.to_string()),
        cause: None,
        note_options: Vec::new(),
        not_urgent: false,
        lead: None,
        reference: pull.map(|(_, number)| format!("{slug}#pr{number}")),
        rule: Some(RULE.to_string()),
        why: None,
        addressee: None,
        passes: Vec::new(),
    };
    let mut raised = envelope(host, Known::AskRaised(raised));
    // Keep mine has no pull request: a task with no issue, which a question must name.
    let task = || format!("task:{}/merge-mode", crate::state::task_project(slug));
    raised.task = Some(pull.map_or_else(task, |(_, n)| crate::state::task_id(slug, n)));
    let to = (hub.state.project_lead(project))
        .filter(|a| hub.state.agent_gone(a, now).is_none())
        .unwrap_or_else(|| COORDINATOR.to_string());
    let tell = Known::MsgSent(MsgSent {
        to,
        kind: "FYI".into(),
        reference: format!("{PRESS_REF}{press}"),
        text,
        closes: Vec::new(),
        group: None,
    });
    let tell = envelope(board_operator(), tell);
    let answered = AskAnswered {
        answer: if approve { "yes" } else { "no" }.into(),
        approve,
        approves: approve.then_some(question),
        msg: tell.id.clone(),
        avoidable: None,
        rule: None,
        why: None,
    };
    let mut answered = envelope(board_operator(), Known::AskAnswered(answered));
    answered.re = Some(raised.id.clone());
    let events = [raised, tell, answered]
        .into_iter()
        .map(checked)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| anyhow!("{e:?}"))?;
    hub.append_all(events).map_err(|e| anyhow!("{e:?}"))?;
    Ok(())
}

/// The computers that work on `slug` and run another build than the hub, or name none.
fn older(
    hosts: &[(String, Vec<String>, Option<String>)],
    slug: &str,
    mine: Option<&str>,
) -> Vec<String> {
    (hosts.iter())
        .filter(|(_, repos, _)| repos.iter().any(|r| r.eq_ignore_ascii_case(slug)))
        .filter(|(_, _, commit)| commit.is_none() || commit.as_deref() != mine)
        .map(|(name, ..)| name.clone())
        .collect()
}

#[derive(Deserialize)]
pub(crate) struct Saved {
    project: String,
    mode: String,
}

/// What the press reads of the hub before it lets go of the lock.
struct Seen {
    machine: PathBuf,
    local: crate::hub::panes::Local,
    hosts: Vec<(String, Vec<String>, Option<String>)>,
    unopened: Unopened,
}

/// `POST /board/goals/rules/save`. Git and the forge run off the hub's lock, one press at a
/// time.
pub(crate) async fn post_save(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<Saved>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let one = hub.lock().unwrap().saving.clone();
    let _one = one.lock_owned().await;
    let seen = {
        let hub = hub.lock().unwrap();
        hub.machine_dir.clone().map(|machine| Seen {
            machine,
            local: hub.local.clone(),
            hosts: (hub.state.hosts.iter())
                .map(|(name, h)| (name.clone(), h.repos.clone(), h.commit.clone()))
                .collect(),
            unopened: hub.rules_read.unopened.clone(),
        })
    };
    let Some(mut seen) = seen else {
        return error(StatusCode::CONFLICT, "the hub has no settings folder");
    };
    let shared = hub.clone();
    let runtime = tokio::runtime::Handle::current();
    let done = tokio::task::spawn_blocking(move || {
        let on = FIRST_VERSION.filter(|_| crate::writers::WRITERS_ON);
        let first = on.context("this release does not write merge rules yet")?;
        if !MergeMode::known(&b.mode) {
            bail!("{} is no merge mode", b.mode);
        }
        let (slug, checkout) = connected(&seen.machine, &b.project)
            .ok_or_else(|| anyhow!("no repository of {} is connected on the hub", b.project))?;
        let behind = older(&seen.hosts, &slug, crate::cmdline::COMMIT);
        if !behind.is_empty() {
            bail!(
                "update agent-fleet on {} first: it runs another build than the hub",
                behind.join(", ")
            );
        }
        let gh = crate::forge::program();
        let server: Box<dyn Server> = match crate::forge::writes_to(&slug, &gh) {
            Ok(remote) => Box::new(Other(remote, runtime)),
            Err(e) => {
                crate::forge::require_github(&slug).map_err(|_| e)?;
                Box::new(GitHub {
                    gh,
                    slug: slug.clone(),
                })
            }
        };
        let d = Deadline(Instant::now() + LIMIT);
        let made = pull_request(
            &d,
            server.as_ref(),
            &seen.machine,
            &checkout,
            &slug,
            &b.mode,
            first,
            &mut seen.unopened,
        );
        shared.lock().unwrap().rules_read.unopened = seen.unopened.clone();
        let (pull, head) = made?;
        let press = crate::event::new_id();
        let new = {
            let mut hub = shared.lock().unwrap();
            record(&mut hub, &b.project, &slug, &b.mode, &pull, &head, &press).with_context(
                || {
                    format!(
                        "the pull request is open ({}), your yes is not recorded; press Save \
                         again to record it",
                        pull.url
                    )
                },
            )?
        };
        stricter_here(&seen, &slug, &checkout, &b.mode)?;
        shared.lock().unwrap().rules_read.forget(&b.project);
        if !new {
            bail!("a pull request for this is open already: {}", pull.url);
        }
        Ok(())
    })
    .await;
    match done {
        Ok(Ok(())) => Json(serde_json::json!({})).into_response(),
        Ok(Err(e)) => error(StatusCode::CONFLICT, &format!("{e:#}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// A mode stricter than the one that counts is written to this machine's section at the
/// press, where this computer runs the repository's merges. A looser one is not.
fn stricter_here(seen: &Seen, slug: &str, checkout: &Path, mode: &str) -> Result<()> {
    let modes = crate::merge::rules::modes(slug, checkout, &seen.machine)?;
    let counts = modes
        .held
        .as_deref()
        .map_or(MergeMode::Leads, MergeMode::of);
    if MergeMode::of(mode) <= counts {
        return Ok(());
    }
    let others: Others = (seen.hosts.iter())
        .filter(|(name, ..)| !crate::hub::panes::is_here(&seen.local, name))
        .map(|(name, repos, _)| (name.clone(), repos.clone()))
        .collect();
    let here = |name: &str| crate::hub::panes::is_here(&seen.local, name);
    if runs_elsewhere(slug, modes.host.as_deref(), here, &others).is_some() {
        return Ok(());
    }
    crate::setup::edit_machine(&seen.machine, |src| with_mode(src, slug, mode))
        .context("the pull request is open, this machine's settings were not changed")
}

#[cfg(test)]
mod tests;
