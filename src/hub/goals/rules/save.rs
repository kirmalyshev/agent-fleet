//! "Save" on the board's Rules screen (#2823): the chosen merge mode, or who decides one row,
//! as a pull request that changes that one key of the repository's `.agent-fleet/fleet.toml`
//! and nothing else, and the press as the person's recorded yes to it, at its head. Nothing is
//! merged by the press. A mode stricter than the one that counts is also written to this
//! machine's own section.
//!
//! The commit is made with git's plumbing on an index of its own: the checkout's files and
//! index are not touched, so no `pre-commit` hook runs. The push runs the repository's
//! `pre-push` hook as any push does.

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
use super::{Others, asks_in_log, connected, readable, runs_elsewhere, with_mode};
use crate::decide::{Row, Who};
use crate::event::Level;
use crate::event::{
    Actor, ActorKind, AskAnswered, AskRaised, COORDINATOR, Envelope, Event, Known, MsgSent,
};
use crate::fleet_config::{FleetConfig, MergeMode};
use crate::state::AskState;

/// The first published version that reads `[merge] mode` and `[decide]` of a repository's own
/// file: an older one starts no agent in a repository that has either. The number is about
/// reading, not about the switch. With `None` Save writes nothing.
const FIRST_VERSION: Option<&str> = Some("0.1.11");

/// The last published version without the switch: it reads `[decide]` and does not follow it.
/// `[merge] mode` is followed from [`FIRST_VERSION`] on.
const LAST_UNSWITCHED: &str = "0.1.17";

/// The whole press: git, the repository's hook and the forge.
const LIMIT: Duration = Duration::from_secs(300);

const BRANCH: &str = "agent-fleet/merge-mode";
pub(super) const FILE: &str = ".agent-fleet/fleet.toml";
const RULE: &str = crate::decide::PRESS_RULE;

/// What one Save changes in the repository's file.
#[derive(Debug, Clone, Copy)]
enum Change<'a> {
    Mode(&'a str),
    Decide(&'static Row, Who),
}

impl Change<'_> {
    fn table(&self) -> &'static str {
        match self {
            Self::Mode(_) => "merge",
            Self::Decide(..) => "decide",
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Mode(_) => "mode",
            // Only a row with a key is ever saved.
            Self::Decide(row, _) => row.key.unwrap_or_default(),
        }
    }

    fn value(&self) -> &str {
        match self {
            Self::Mode(mode) => mode,
            Self::Decide(_, Who::Person) => "you",
            Self::Decide(_, Who::GoalLead) => "lead",
        }
    }

    fn branch(&self) -> String {
        match self {
            Self::Mode(_) => BRANCH.to_string(),
            Self::Decide(..) => format!("agent-fleet/decide-{}", self.key()),
        }
    }

    /// How the question of its press begins; [`last_is_yes`] and [`crate::decide::saved_lead`]
    /// read the log back by these.
    fn saved(&self, slug: &str) -> String {
        match self {
            Self::Mode(mode) => saved_for(slug, mode),
            Self::Decide(row, who) => format!(
                "{}\"{}\":",
                crate::decide::press_begins(slug, row),
                who.words()
            ),
        }
    }

    /// What whoever carries the pull request is told the person did.
    fn told(&self, slug: &str) -> String {
        match self {
            Self::Mode(mode) => format!("{slug} merges by \"{}\"", label(mode)),
            // Not yet where it was taken back: the merge puts it into the file.
            Self::Decide(row, who) => format!(
                "in {slug}, \"{}\" is {} by \"{}\"",
                row.decision,
                match who {
                    Who::Person => "to be decided",
                    Who::GoalLead => "decided",
                },
                who.words()
            ),
        }
    }
}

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

/// What `src` says with `value` as `[table] key`.
fn with_value(src: &str, table: &str, key: &str, value: &str) -> Option<toml::Table> {
    let mut want: toml::Table = src.parse().ok()?;
    let held = want
        .entry(table)
        .or_insert_with(|| toml::Table::new().into());
    held.as_table_mut()?.insert(key.into(), value.into());
    Some(want)
}

/// `src` with `value` as `[table] key`, every other byte kept.
fn with_key(src: &str, table: &str, key: &str, value: &str) -> Result<String> {
    let by_hand =
        format!("cannot set [{table}] {key} of the repository's file in place; write it by hand");
    let had: toml::Table = src.parse().context("the repository's fleet.toml")?;
    let want = with_value(src, table, key, value).context(by_hand.clone())?;

    let written = toml::Value::String(value.into()).to_string();
    let header = format!("[{table}]");
    let mut lines: Vec<String> = src.split_inclusive('\n').map(String::from).collect();
    let end_of = |l: &str| if l.ends_with("\r\n") { "\r\n" } else { "\n" };
    let newline = lines.first().map_or("\n", |l| end_of(l));
    let is_ours = |l: &String| l.split('#').next().is_some_and(|l| l.trim() == header);
    match lines.iter().position(is_ours) {
        Some(h) => {
            let end = (h + 1..lines.len())
                .find(|&i| crate::setup::is_header(&lines[i], None))
                .unwrap_or(lines.len());
            let old =
                (h + 1..end).find(|&i| crate::setup::key_of(&lines[i]).as_deref() == Some(key));
            match old {
                Some(i) => {
                    let said = (had.get(table).and_then(|t| t.get(key)))
                        .and_then(toml::Value::as_str)
                        .context(by_hand.clone())?;
                    let quoted = [format!("\"{said}\""), format!("'{said}'")];
                    let found = quoted.iter().find(|q| lines[i].contains(q.as_str()));
                    let found = found.context(by_hand.clone())?.as_str();
                    lines[i] = lines[i].replacen(found, &written, 1);
                }
                None => {
                    if !lines[h].ends_with('\n') {
                        lines[h].push_str(newline);
                    }
                    lines.insert(h + 1, format!("{key} = {written}{newline}"));
                }
            }
        }
        None => {
            if let Some(last) = lines.last_mut()
                && !last.ends_with('\n')
            {
                last.push_str(newline);
            }
            lines.push(format!("{header}{newline}"));
            lines.push(format!("{key} = {written}{newline}"));
        }
    }
    let out = lines.concat();
    if out.parse::<toml::Table>().ok() != Some(want) {
        bail!(by_hand);
    }
    Ok(out)
}

/// Whether `after` differs from `before` in the line of `key`, and the header of `table` where
/// there was none, and in nothing else.
fn only_the_key(before: &str, after: &str, table: &str, key: &str) -> bool {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    let front = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let back = (a[front..].iter().rev())
        .zip(b[front..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let header = format!("[{table}]");
    let is_key = |l: &&str| crate::setup::key_of(l).as_deref() == Some(key);
    let ours = |l: &&str| is_key(l) || l.trim() == header;
    let (was, now) = (&a[front..a.len() - back], &b[front..b.len() - back]);
    was.len() <= 1 && was.iter().all(is_key) && now.len() <= 2 && now.iter().all(ours)
}

/// Whether brief, profiles and rules stay what they are when the repository's file becomes
/// `after`: a file that only adds to the machine's, or none, turns into one read over it.
fn keeps_the_machines(
    machine: &Path,
    checkout: &Path,
    after: &str,
    (table, key): (&str, &str),
) -> Result<()> {
    let why = || {
        format!(
            "a [{table}] {key} in the repository's file would change which brief, profiles or \
             rules its agents start with; write the whole file by hand"
        )
    };
    let src = std::fs::read_to_string(machine.join("fleet.toml")).with_context(why)?;
    let before = FleetConfig::parse(&src).with_context(why)?;
    let (cfg, _, alone) = crate::fleet_config::parse_over(after, Some(machine), checkout)?;
    let said = |dir: &Path, c: &FleetConfig| {
        let review = c.review_brief.as_ref().map(|b| dir.join(b));
        let brief = dir.join(&c.brief);
        format!("{brief:?} {review:?} {:?} {:?}", c.profiles, c.rules)
    };
    let dir = checkout.join(".agent-fleet");
    if alone.is_some() || said(machine, &before) != said(&dir, &cfg) {
        bail!(why());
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
    let listed = d.git(checkout, &["ls-tree", "--full-tree", &commit, "--", FILE])?;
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

/// Whether `head` makes `change` to [`FILE`] against what it parted from
/// `base` at, and nothing else.
fn is_the_change(
    d: &Deadline,
    checkout: &Path,
    base: &Base,
    head: &str,
    change: Change,
) -> Result<bool> {
    let from = d.git(checkout, &["merge-base", &base.commit, head])?;
    let from = from.trim();
    let args = ["diff-tree", "-r", "--no-commit-id", from, head];
    let changed = d.git(checkout, &args)?;
    let mut lines = changed.lines();
    // One line, of the one file: `:<old mode> <new mode> <old> <new> <what>\t<path>`. A file made
    // executable, or a link, is more than the line asked for.
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Ok(false);
    };
    let Some((modes, path)) = line.trim_start_matches(':').split_once('\t') else {
        return Ok(false);
    };
    let mut modes = modes.split(' ');
    let kept = match (modes.next(), modes.next()) {
        (Some("000000"), Some(new)) => new == "100644",
        (Some(old), Some(new)) => old == new,
        _ => false,
    };
    if path != FILE || !kept {
        return Ok(false);
    }
    let after = d.git(checkout, &["show", &format!("{head}:{FILE}")])?;
    let had = d.git(checkout, &["ls-tree", "--full-tree", from, "--", FILE])?;
    let before = if had.trim().is_empty() {
        String::new()
    } else {
        d.git(checkout, &["show", &format!("{from}:{FILE}")])?
    };
    let (table, key) = (change.table(), change.key());
    let want = with_value(&before, table, key, change.value());
    Ok(after
        .parse::<toml::Table>()
        .ok()
        .is_some_and(|t| Some(t) == want)
        && only_the_key(&before, &after, table, key))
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
    change: Change,
    first: &str,
    unopened: &mut Unopened,
) -> Result<(Pull, String)> {
    let base = base(d, checkout)?;
    let said = base.file.as_ref().map(|(_, text)| text.as_str());
    let (table, key, value) = (change.table(), change.key(), change.value());
    let title = format!("fleet.toml: [{table}] {key} = \"{value}\"");
    let named = match change {
        Change::Mode(_) => "[merge] mode".to_string(),
        Change::Decide(..) => format!("[{table}] {key}"),
    };
    let unknown = match change {
        Change::Mode(_) => "[merge] mode",
        Change::Decide(..) => "[decide]",
    };
    let unfollowed = match change {
        Change::Mode(_) => String::new(),
        Change::Decide(..) => format!(
            " A version that is not newer than {LAST_UNSWITCHED} reads the line and does not \
             follow it: it goes on asking the person."
        ),
    };
    let body = format!(
        "Everybody who runs agent-fleet on this repository needs version {first} or newer: an \
         older one knows no `{unknown}` and starts no agent here.{unfollowed}\n\nSaved on the board's \
         Rules page. It changes `{named}` of `{FILE}` and nothing else."
    );
    let ours_branch = change.branch();
    for n in 1..100 {
        let branch = match n {
            1 => ours_branch.clone(),
            n => format!("{ours_branch}-{n}"),
        };
        let at = format!("refs/heads/{branch}");
        let there = d.git(checkout, &["ls-remote", "origin", &at])?;
        let there = there.split_whitespace().next().map(str::to_string);
        let left = (slug.to_string(), branch.clone());
        let head = match there {
            None => {
                if said.is_some_and(|s| {
                    let t = s.parse::<toml::Table>().ok();
                    t.and_then(|t| t.get(table)?.get(key)?.as_str().map(String::from))
                        .as_deref()
                        == Some(value)
                }) {
                    bail!("the repository's file on {} says that already", base.branch);
                }
                let text = with_key(said.unwrap_or_default(), table, key, value)?;
                if said.is_none_or(crate::fleet_config::is_addition) {
                    let kept = keeps_the_machines(machine, checkout, &text, (table, key));
                    // With no file there, the one line would be all of it: said in plain words.
                    if said.is_none() && kept.is_err() {
                        bail!(
                            "Not saved: {slug} has no settings file of its own ({FILE}), and this \
                             one line would become all of it. Add the whole file first, with its \
                             brief and profiles, then press Save again."
                        );
                    }
                    kept?;
                }
                let head = commit(d, checkout, &base, &text, &title)?;
                if !is_the_change(d, checkout, &base, &head, change)? {
                    bail!("the commit would change more than {key}; nothing was pushed");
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
                    if !is_the_change(d, checkout, &base, &head, change)? {
                        bail!(
                            "a pull request for this is open already and holds another change \
                             than this one: {}. Look at it, close it there, then press Save again",
                            open.url
                        );
                    }
                    return Ok((open.clone(), head));
                }
                // Left over: ours to take up only if no pull request was ever opened for it.
                let ours = if server.lists_closed() {
                    pulls.is_empty()
                } else {
                    unopened.contains(&left)
                };
                if !ours || !is_the_change(d, checkout, &base, &head, change)? {
                    continue;
                }
                head
            }
        };
        let made = server.open(&branch, &head, &base.branch, (&title, &body), d.left()?);
        return match made {
            Ok(pull) => {
                unopened.remove(&left);
                Ok((pull, head))
            }
            Err(e) => {
                unopened.insert(left);
                Err(e.context(format!(
                    "{branch} is pushed, the pull request is not opened; press Save again"
                )))
            }
        };
    }
    bail!("too many branches named {ours_branch} are left over on the server")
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

const LINE_GOES: &str =
    " With it, their settings on the hub's computer keep it theirs no longer, for any project.";

/// The person's yes to `pull` at `head`: a question of rule "merge approval" that they
/// answered, and one tell to who carries the pull request. `false`: recorded already.
#[allow(clippy::too_many_arguments)]
fn record(
    hub: &mut super::super::super::Hub,
    project: &str,
    slug: &str,
    change: Change,
    pull: &Pull,
    head: &str,
    taken: bool,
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
        change.saved(slug)
    );
    // A row taken back is not in force until the merge: the way that is open is said, to the
    // one the press tells and to every other lead of the repository.
    let back = matches!(change, Change::Decide(_, Who::Person));
    let open = match change {
        Change::Decide(row, Who::Person) => format!(
            " From now on ask them about it; until {url} is merged, with --rule \"{}\".",
            crate::decide::until_in_force(row)
        ),
        _ => String::new(),
    };
    let text = format!(
        "The person opened {url} with Save on the board's Rules page: {}.{open}{} Their yes to \
         that setting is recorded at {head}. Its checks and a reader are still owed: carry it \
         to the merge.",
        change.told(slug),
        if taken { LINE_GOES } else { "" }
    );
    let also = back.then(|| {
        let said = format!(
            "The person took a row back with Save on the board's Rules page: {}.{open}",
            change.told(slug)
        );
        (other_leads(hub, project, slug), said)
    });
    let pull = Some((url, number));
    pressed(hub, project, slug, pull, question, true, press, text, also)?;
    Ok(true)
}

/// The default branch and its commit, where the file there says `change` already and only the
/// person's yes puts it in force: a row of theirs given to the goal lead. Read as a Save reads
/// it, freshly fetched.
fn said_already(
    d: &Deadline,
    checkout: &Path,
    change: Change,
    // The line of this computer goes: then a lead's row the file gives away needs none either.
    take: bool,
) -> Result<Option<(String, String)>> {
    if !matches!(change, Change::Decide(row, Who::GoalLead) if row.who == Who::Person || take) {
        return Ok(None);
    }
    let base = base(d, checkout)?;
    let said = base.file.as_ref().and_then(|(_, text)| {
        let t = text.parse::<toml::Table>().ok()?;
        t.get(change.table())?
            .get(change.key())?
            .as_str()
            .map(String::from)
    });
    Ok((said.as_deref() == Some(change.value())).then_some((base.branch, base.commit)))
}

/// The person's yes to what the file on `branch` says at `commit`: no pull request, so no
/// checks and no merge are owed.
fn record_said(
    hub: &mut super::super::super::Hub,
    project: &str,
    slug: &str,
    change: Change,
    (branch, commit): (&str, &str),
    taken: bool,
    press: &str,
) -> Result<()> {
    let question = format!(
        "{} {FILE} on {branch} at {commit}. Saved on the board's Rules page.",
        change.saved(slug)
    );
    let text = format!(
        "The person said yes on the board's Rules page to what {slug}'s file on {branch} says \
         already: {}.{}",
        change.told(slug),
        if taken { LINE_GOES } else { "" }
    );
    pressed(hub, project, slug, None, question, true, press, text, None)
}

/// Who hears of a press on the Rules page: the project lead, else the coordinator.
fn hears(
    hub: &super::super::super::Hub,
    project: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    (hub.state.project_lead(project))
        .filter(|a| hub.state.agent_gone(a, now).is_none())
        .unwrap_or_else(|| COORDINATOR.to_string())
}

/// Each standing lead that works on `slug`, besides the one [`hears`]: one told earlier that
/// a row is a lead's would go on deciding it.
fn other_leads(hub: &super::super::super::Hub, project: &str, slug: &str) -> Vec<String> {
    let now = chrono::Utc::now();
    let repos = (hub.machine_dir.as_deref()).map(crate::fleet_config::registered);
    let repos = repos.and_then(Result::ok).unwrap_or_default();
    let told = hears(hub, project, now);
    let state = &hub.state;
    let works_here = |id: &str, level: Level| {
        match level {
            // It stands in no repository; told by its alias already, where that was the one.
            Level::RootCoordinator => told != COORDINATOR,
            _ => crate::broadcast::repo_of(state, id, &repos)
                .is_some_and(|r| r.eq_ignore_ascii_case(slug)),
        }
    };
    (state.roles.iter())
        .filter(|(id, role)| {
            role.level != Level::Implementer
                && **id != told
                && state.agents.contains_key(id)
                && state.agent_gone(id, now).is_none()
                && works_here(id, role.level)
        })
        .map(|(id, _)| id.clone())
        .collect()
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
    pressed(
        hub, project, slug, None, question, false, &press, text, None,
    )
}

/// Whether the newest of the person's presses for `slug` in `asks`, the log's questions and
/// answers in its order, is Save's yes to `mode`.
pub(super) fn last_is_yes(asks: &[Event], slug: &str, mode: &str) -> bool {
    let (yes, save) = (
        saved_for(slug, mode),
        format!("Change how {slug} merges to "),
    );
    let keep = kept(slug);
    crate::decide::newest_press_is_yes(asks, |q| {
        (q.starts_with(&save) || q.starts_with(&keep)).then(|| q.starts_with(&yes))
    })
}

/// The newest Save of one key in the log; no `key`: the merge mode's.
pub(super) struct Newest {
    pub key: Option<&'static str>,
    pub value: &'static str,
    /// None where the file said it already.
    pub pull: Option<(u64, String)>,
    /// The commit the yes is at.
    pub head: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

/// The newest Save of the mode and of each row of `slug`, from the log's questions and answers
/// in its order.
pub(super) fn newest_saves(log: &[Event], slug: &str) -> Vec<Newest> {
    let modes = format!("Change how {slug} merges to ");
    let rows: Vec<(&'static str, String)> = (crate::decide::rows().iter())
        .filter_map(|r| Some((r.key?, crate::decide::press_begins(slug, r))))
        .collect();
    let says = |rest: &str, word: &str| rest.starts_with(&format!("\"{word}\":"));
    let asked = |q: &str| -> Option<(Option<&'static str>, &'static str)> {
        if let Some(rest) = q.strip_prefix(&modes) {
            let mode = ["ask", "visible", "leads", "never"];
            return Some((None, mode.into_iter().find(|m| says(rest, label(m)))?));
        }
        let (key, rest) = rows
            .iter()
            .find_map(|(key, begins)| Some((*key, q.strip_prefix(begins.as_str())?)))?;
        let who = [(Who::Person, "you"), (Who::GoalLead, "lead")];
        let (_, value) = who.into_iter().find(|(w, _)| says(rest, w.words()))?;
        Some((Some(key), value))
    };
    let mut raised = std::collections::HashMap::new();
    let mut newest = std::collections::BTreeMap::new();
    for e in log {
        let crate::event::Body::Known(body) = &e.body else {
            continue;
        };
        match body {
            // As [`crate::decide::newest_press_is_yes`] tells a press from a card.
            Known::AskRaised(a)
                if e.actor.kind == ActorKind::Host && a.rule.as_deref() == Some(RULE) =>
            {
                if let Some((key, value)) = asked(&a.question) {
                    let number = (a.reference.as_deref())
                        .and_then(|r| r.rsplit_once("#pr"))
                        .and_then(|(_, n)| n.parse().ok());
                    // As [`record`] writes it: "… at <head>. Saved on …".
                    let head = (a.question.rsplit_once(" at "))
                        .and_then(|(_, rest)| Some(rest.split_once('.')?.0.to_string()));
                    let pull = number.zip(a.context.clone());
                    raised.insert(e.id.as_str(), (key, value, pull, head.unwrap_or_default()));
                }
            }
            Known::AskAnswered(a)
                if e.actor.kind == ActorKind::Human
                    && e.actor.id == crate::event::BOARD_ACTOR
                    && a.approve =>
            {
                if let Some((key, value, pull, head)) =
                    e.re.as_deref().and_then(|re| raised.get(re))
                {
                    let (key, value, pull, head) = (*key, *value, pull.clone(), head.clone());
                    let at = e.ts;
                    newest.insert(
                        key,
                        Newest {
                            key,
                            value,
                            pull,
                            head,
                            at,
                        },
                    );
                }
            }
            _ => {}
        }
    }
    newest.into_values().collect()
}

/// The default branch of `checkout`, fetched with a short limit: a reading waits for it.
pub(super) fn fetch(checkout: &Path) -> Result<()> {
    base(&Deadline(Instant::now() + Duration::from_secs(5)), checkout).map(drop)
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
    also: Option<(Vec<String>, String)>,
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
        goal_yes: None,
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
        merge_yes: None,
        builds: None,
    };
    let mut raised = envelope(host, Known::AskRaised(raised));
    // Keep mine has no pull request: a task with no issue, which a question must name.
    let task = || format!("task:{}/merge-mode", crate::state::task_project(slug));
    raised.task = Some(pull.map_or_else(task, |(_, n)| crate::state::task_id(slug, n)));
    let to = hears(hub, project, now);
    let tell = Known::MsgSent(MsgSent {
        to,
        kind: "FYI".into(),
        reference: format!("{PRESS_REF}{press}"),
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    });
    let tell = envelope(board_operator(), tell);
    let answered = AskAnswered {
        said: None,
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
    let more = also.into_iter().flat_map(|(leads, text)| {
        leads.into_iter().map(move |to| {
            Known::MsgSent(MsgSent {
                to,
                kind: "FYI".into(),
                reference: format!("{PRESS_REF}{press}"),
                text: text.clone(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        })
    });
    let more = more.map(|tell| envelope(board_operator(), tell));
    let events = [raised, tell, answered]
        .into_iter()
        .chain(more)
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
    /// The merge mode's Save.
    mode: Option<String>,
    /// A row's Save: its key of `[decide]`, and `you` or `lead`.
    key: Option<String>,
    who: Option<String>,
    /// The person's tick: take this computer's line that keeps the row theirs.
    #[serde(default)]
    unkeep: bool,
}

/// `src` without `key`'s line of `[decide]`, every other byte kept. The result is read again
/// and must say exactly that, or nothing is changed.
fn without_key(src: &str, key: &str) -> Result<String> {
    let by_hand = "cannot take the line out of fleet.toml; remove it by hand";
    let mut want: toml::Table = src.parse()?;
    let decide = want.get_mut("decide").and_then(toml::Value::as_table_mut);
    decide.and_then(|t| t.remove(key)).context(by_hand)?;
    let mut lines: Vec<&str> = src.split_inclusive('\n').collect();
    let is_header = crate::setup::is_header;
    let h = lines.iter().position(|l| is_header(l, Some("decide")));
    let h = h.context(by_hand)?;
    let at = (h + 1..lines.len())
        .take_while(|&i| !is_header(lines[i], None))
        .find(|&i| crate::setup::key_of(lines[i]).as_deref() == Some(key));
    lines.remove(at.context(by_hand)?);
    let out = lines.concat();
    if out.parse::<toml::Table>().ok().as_ref() != Some(&want) {
        bail!(by_hand);
    }
    Ok(out)
}

/// The last step of a Save with the tick: any step before it that fails leaves the row theirs.
fn take_line(machine: &Path, key: &str) -> Result<()> {
    crate::setup::edit_machine(machine, |src| without_key(src, key))
        .context("your yes is recorded, your settings still keep this one yours; press Save again")
}

/// The one change `saved` asks for. "lead" over this computer's "you" would change nothing, so
/// it is refused.
fn change_of<'a>(saved: &'a Saved, machine: &Path) -> Result<Change<'a>> {
    match (&saved.mode, &saved.key, &saved.who) {
        (Some(mode), None, None) if MergeMode::known(mode) => Ok(Change::Mode(mode)),
        (Some(mode), None, None) => bail!("{mode} is no merge mode"),
        (None, Some(key), Some(who)) => {
            let row = (crate::decide::rows().iter())
                .find(|r| r.key == Some(key.as_str()))
                .ok_or_else(|| anyhow!("{key} is no row that can be changed"))?;
            let who = match who.as_str() {
                "you" => Who::Person,
                "lead" => Who::GoalLead,
                _ => bail!("{who} is neither you nor lead"),
            };
            readable(machine)?;
            let mine = crate::decide::said(Some(machine), None, true);
            if mine.machine.is_none() {
                bail!("fleet.toml cannot be read: [decide] is no table");
            }
            if who == Who::GoalLead && mine.machine_keeps(row) && !saved.unkeep {
                bail!("your settings keep this one yours. Change it there");
            }
            Ok(Change::Decide(row, who))
        }
        _ => bail!("one Save changes the merge mode, or who decides one row"),
    }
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
        let change = change_of(&b, &seen.machine)?;
        // The row whose line leaves this computer's file, on the person's tick.
        let take = match change {
            Change::Decide(row, Who::GoalLead) if b.unkeep => {
                let mine = crate::decide::said(Some(&seen.machine), None, true);
                mine.machine_keeps(row).then_some(row)
            }
            _ => None,
        };
        if let Some(row) = take {
            // Before anything is pushed: a line that cannot be taken out stops the press here.
            let src = std::fs::read_to_string(seen.machine.join("fleet.toml"))?;
            without_key(&src, row.key.unwrap_or_default())?;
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
        let d = Deadline(Instant::now() + LIMIT);
        if let Some((branch, commit)) = said_already(&d, &checkout, change, take.is_some())? {
            // Said once: a second press after it has nothing to add.
            let yes = asks_in_log(&shared).is_ok_and(|log| match change {
                Change::Decide(row, _) => crate::decide::saved_lead(&log, &slug, row),
                Change::Mode(_) => false,
            });
            let mut hub = shared.lock().unwrap();
            if !yes {
                let press = crate::event::new_id();
                let at = (branch.as_str(), commit.as_str());
                record_said(
                    &mut hub,
                    &b.project,
                    &slug,
                    change,
                    at,
                    take.is_some(),
                    &press,
                )?;
            }
            drop(hub);
            if let Some(row) = take {
                take_line(&seen.machine, row.key.unwrap_or_default())?;
                shared.lock().unwrap().rules_read.forget_all();
            }
            shared.lock().unwrap().rules_read.forget(&b.project);
            return Ok(());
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
        let made = pull_request(
            &d,
            server.as_ref(),
            &seen.machine,
            &checkout,
            &slug,
            change,
            first,
            &mut seen.unopened,
        );
        shared.lock().unwrap().rules_read.unopened = seen.unopened.clone();
        let (pull, head) = made?;
        let press = crate::event::new_id();
        let new = {
            let mut hub = shared.lock().unwrap();
            let taken = take.is_some();
            let done = record(
                &mut hub, &b.project, &slug, change, &pull, &head, taken, &press,
            );
            done.with_context(|| {
                format!(
                    "the pull request is open ({}), your yes is not recorded; press Save \
                         again to record it",
                    pull.url
                )
            })?
        };
        if let Change::Mode(mode) = change {
            stricter_here(&seen, &slug, &checkout, mode)?;
        }
        shared.lock().unwrap().rules_read.forget(&b.project);
        if let Some(row) = take {
            take_line(&seen.machine, row.key.unwrap_or_default())
                .with_context(|| format!("the pull request is open ({})", pull.url))?;
            // It stands for every project of this computer.
            shared.lock().unwrap().rules_read.forget_all();
        } else if !new {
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
