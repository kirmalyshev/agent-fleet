//! The one card about the worktrees from before the fleet, and the removal on the person's
//! "Delete" (#2968). What it remembers, and the table, are `old_trees`'. Once, 3 days after the
//! fleet began here at the earliest, it asks about every such tree that only its age keeps;
//! a tree that comes to that later is on no card. A project connected later has a card of its
//! own, 3 days after that, for what was in it before (`About::Project`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration as Wait, Instant};

use chrono::{DateTime, Utc};

use super::Stage;
use crate::connected::Ground;
use crate::connected_since::{self as projects, List, When};
use crate::event::{AskRaised, Known, MsgSent};
use crate::host::Host;
use crate::old_trees::{self, About, Card, Move, Raised, Said, Script, Stayed, Tree};
use crate::state::State;
use crate::worktree::{Idle, Ownership};

const PASS_EVERY: Wait = Wait::from_secs(60);
/// How often it looks whether there is something to ask: each look asks git, and the forge, of
/// every old tree.
const LOOK_EVERY: Wait = Wait::from_secs(3600);
/// The room for the trees in the card's text: all of them stand there, and an event holds
/// `MAX_EVENT_BYTES`.
const ROOM: usize = crate::event::MAX_EVENT_BYTES / 2;

#[derive(Default)]
pub struct Seen {
    at: Option<Instant>,
    looked: Option<Instant>,
    running: Option<tokio::task::JoinHandle<()>>,
}

type Owned<'a> = Pin<Box<dyn Future<Output = Option<Ownership>> + Send + 'a>>;

/// What the pass reads of the world; a test has its own.
struct Eyes<'a> {
    about: &'a About,
    host: &'a str,
    dir: &'a Path,
    machine: Option<&'a Path>,
    now: DateTime<Utc>,
    probe: crate::sweep::Prober,
    pr_head: crate::sweep::PrHead,
    /// The fleet as it is now; `None`: it cannot be read, or the hub is away and the person may
    /// have said something else since. Nothing goes then.
    state: &'a (dyn Fn() -> Option<State> + Send + Sync),
    own: &'a (dyn Fn() -> Owned<'a> + Send + Sync),
    /// Which trees are in a repository somebody connected, read now.
    ground: &'a (dyn Fn(&State) -> Ground + Send + Sync),
}

impl Eyes<'_> {
    fn said(&self, card: &Raised) -> Option<Said> {
        Some(old_trees::said(
            &(self.state)()?,
            self.about,
            self.host,
            card,
        ))
    }
}

/// The old trees the person already answered for on `leftovers`' own card.
fn answered(dir: &Path) -> Result<BTreeSet<String>, String> {
    let ledger = super::read_ledger(&dir.join("ownerless.json"))?;
    let said = |s: &Stage| matches!(s, Stage::Kept | Stage::GivenUp { .. });
    let trees = ledger.trees.into_iter().filter(|(_, s)| said(s));
    Ok(trees.map(|(p, _)| p).collect())
}

/// Since when what the card asks about is told from what came later; `None`: in doubt, and
/// nothing goes on it. A later project's own time does not need the fleet's, only that there is
/// a fleet.
fn began(about: &About, list: &List) -> Option<DateTime<Utc>> {
    use crate::since::Line;
    let line = crate::since::here();
    if matches!(list, List::Unknown(_)) {
        return None;
    }
    match about {
        About::Start => line.began(),
        About::Project { folder, .. } => match list.of(Path::new(folder))?.when {
            When::Later { time } => {
                matches!(line, Line::Since { .. } | Line::Existing).then_some(time)
            }
            When::FromStart | When::Away => None,
        },
    }
}

/// Whether the project of the card was taken away since: known, not in doubt.
fn away(about: &About, list: &List) -> bool {
    use crate::since::Line;
    let About::Project { folder, .. } = about else {
        return false;
    };
    matches!(crate::since::here(), Line::Since { .. } | Line::Existing)
        && (list.of(Path::new(folder))).is_some_and(|p| p.when == When::Away)
}

/// Whether the tree at `path` is one this card asks about: each is of one card alone.
fn of_card(about: &About, list: &List, path: &str) -> bool {
    let Some(at) = projects::folder(Path::new(path)) else {
        return false;
    };
    let later = || (list.of(&at)).is_some_and(|p| matches!(p.when, When::Later { .. }));
    match about {
        About::Start => !later(),
        About::Project { folder, .. } => projects::key(&at) == *folder,
    }
}

/// Every tree the card asks about: nothing but its age keeps it. None before the time has come.
async fn look(eyes: &Eyes<'_>) -> Result<Vec<Tree>, String> {
    let idle = chrono::Duration::from_std(crate::worktree::IDLE).expect("3 days");
    let due = |at: DateTime<Utc>| eyes.now - at >= idle;
    let list = projects::here();
    if !began(eyes.about, &list).is_some_and(due) {
        return Ok(Vec::new());
    }
    let state = (eyes.state)().ok_or("the fleet state cannot be read")?;
    let answered = answered(eyes.dir)?;
    let own = (eyes.own)().await.ok_or("nobody can say who owns what")?;
    let ground = (eyes.ground)(&state);
    let mut trees = Vec::new();
    let mut room = ROOM;
    let here: BTreeMap<&str, &str> = (state.worktrees.values())
        .map(|w| &w.state)
        .filter(|w| w.host == eyes.host && w.path != w.repo)
        .map(|w| (w.path.as_str(), w.repo.as_str()))
        .collect();
    for (path, repo) in here {
        if answered.contains(path)
            || path.contains(char::is_control)
            || repo.contains(char::is_control)
            || !of_card(eyes.about, &list, path)
            || crate::retire::old_here(&state, eyes.host, path).is_none()
            || ground.keeps(path).is_some()
        {
            continue;
        }
        let (now, probe, pr_head) = (eyes.now, eyes.probe, eyes.pr_head);
        let at = Path::new(repo);
        // What would remove it cannot be told: the card could not say it.
        let Ok(script) = crate::retire::caller_script(at, eyes.machine)
            .and_then(|run| Script::of(at, run.as_deref()))
        else {
            continue;
        };
        let judged =
            crate::worktree::idle_by(at, path, &own, eyes.host, now, probe, pr_head, true).await;
        // Its line has its name and its path.
        let line = 2 * path.len() + repo.len();
        if let Idle::Ready { tip, .. } = judged
            && let Some(made) = old_trees::made(path)
            && line <= room
        {
            room -= line;
            trees.push(Tree {
                path: path.into(),
                real: crate::scan::real(path),
                repo: repo.into(),
                made,
                tip,
                script,
            });
        }
    }
    Ok(trees)
}

fn still_idle(path: &str, now: DateTime<Utc>) -> bool {
    let idle = chrono::Duration::from_std(crate::worktree::IDLE).expect("3 days");
    crate::worktree::last_used(path).is_some_and(|used| now - used >= idle)
}

fn name(path: &str) -> &str {
    let name = Path::new(path).file_name().and_then(|n| n.to_str());
    name.unwrap_or(path)
}

/// The projects of `trees` whose own cleanup script removes them: it may do more than the card
/// says of the others.
fn scripts(about: &About, trees: &[Tree]) -> Option<String> {
    let with = trees.iter().filter(|t| t.script.is_some());
    let names: BTreeSet<&str> = with
        .map(|t| match about {
            About::Start => name(&t.repo),
            About::Project { name, .. } => name,
        })
        .collect();
    let names: Vec<&str> = names.into_iter().collect();
    let all = match names.as_slice() {
        [] => return None,
        [one] => {
            return Some(format!(
                "{one}'s own cleanup script runs too and may remove more, such as the branch."
            ));
        }
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, c, more @ ..] => format!("{a}, {b}, {c} and {} more", more.len()),
    };
    Some(format!(
        "The own cleanup scripts of {all} run too and may remove more, such as the branch."
    ))
}

/// The card. Its text names every tree with its whole path; the board shows the first three by
/// their names and opens the paths (`OldTrees` in `web/src/tabs/Inbox.tsx`).
pub(crate) fn card(about: &About, host: &str, trees: &[Tree]) -> AskRaised {
    let before = about.before();
    let one = trees.len() == 1;
    let question = match one {
        true => {
            format!("1 worktree from before {before} has not been used for 3 days. Delete it?")
        }
        false => format!(
            "{} worktrees from before {before} have not been used for 3 days. Delete them?",
            trees.len()
        ),
    };
    let whose = if one { "Its" } else { "Their" };
    let mut context =
        format!("{whose} commits are pushed. Files git ignores, such as .env, go too.");
    // On the first line: the board takes each further one for a worktree.
    if let Some(more) = scripts(about, trees) {
        context += &format!(" {more}");
    }
    context.push('\n');
    for t in trees {
        let twice = trees.iter().filter(|o| name(&o.path) == name(&t.path));
        let project = match twice.count() {
            1 => String::new(),
            _ => format!(" ({})", name(&t.repo)),
        };
        context += &format!("\n- {}{project}: {}", name(&t.path), t.path);
    }
    AskRaised {
        goal_yes: None,
        question,
        options: old_trees::options(trees.len()).to_vec(),
        recommendation: None,
        context: Some(context),
        cause: Some(about.cause(host)),
        note_options: vec![],
        not_urgent: false,
        lead: None,
        reference: None,
        rule: None,
        why: None,
        addressee: None,
        passes: vec![],
        merge_yes: None,
        builds: None,
    }
}

/// Also what the fleet's own removal of build output in a tree does to its times.
const USED: &str = "it was used or changed since the card";

const OTHER_SCRIPT: &str = "the project's cleanup script is another one than on the card";

/// Whether a file git ignores in the tree at `path` changed at `at` (milliseconds) or later, or
/// why that cannot be told. An `.env` is edited in place, which `last_used` does not see, and is
/// on no remote. An ignored folder is one entry: a file edited inside it is not seen.
fn ignored_since(path: &str, at: i64) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;
    let list = [
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "-z",
    ];
    let files = crate::worktree::git(Path::new(path), &list)
        .ok_or("git cannot list the files it ignores there")?;
    for file in files.split('\0').filter(|f| !f.is_empty()) {
        match std::fs::symlink_metadata(Path::new(path).join(file)) {
            // The second one also tells of an older file moved over it.
            Ok(m) => {
                let ms = |s: i64, ns: i64| s.saturating_mul(1000).saturating_add(ns / 1_000_000);
                if ms(m.mtime(), m.mtime_nsec()).max(ms(m.ctime(), m.ctime_nsec())) >= at {
                    return Err(USED.into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(USED.into()),
            Err(e) => return Err(format!("{file} cannot be read: {e}")),
        }
    }
    Ok(())
}

/// Judges one tree the person said "Delete" to and removes it. `None`: the answer changed
/// meanwhile, or cannot be read, and nothing is decided about the tree.
async fn remove(eyes: &Eyes<'_>, card: &Raised, t: &Tree) -> Option<Move> {
    let stays = |why: String| {
        Some(Move::Stays(Stayed {
            path: t.path.clone(),
            why: why.replace('\n', " "),
        }))
    };
    // Also after a stop between the removal and its record.
    match std::fs::symlink_metadata(&t.path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Some(Move::Went(t.path.clone()));
        }
        Err(e) => return stays(format!("it cannot be read: {e}")),
        Ok(_) => {}
    }
    if let Some(why) = t.another() {
        return stays(why.into());
    }
    let ground = (eyes.ground)(&(eyes.state)()?);
    if ground.unread() {
        return None;
    }
    if away(eyes.about, &projects::here()) {
        return stays(crate::sweep::Phrase::NotConnected.text().into());
    }
    if let Some(why) = ground.keeps(&t.path) {
        return stays(why.to_string());
    }
    let own = (eyes.own)().await?;
    let changed = AtomicBool::new(false);
    let yes = |tip: &str, script: Option<&str>| {
        if eyes.said(card) != Some(Said::Delete) {
            changed.store(true, Ordering::Relaxed);
            return Err(crate::sweep::Keep::plain("the answer changed"));
        }
        if let Some(why) = t.another() {
            return Err(crate::sweep::Keep::plain(why));
        }
        if tip != t.tip {
            return Err(crate::sweep::Keep::plain("its last commit is another one"));
        }
        // The one that is about to run, not one read anew.
        if Script::of(Path::new(&t.repo), script).as_ref() != Ok(&t.script) {
            return Err(crate::sweep::Keep::plain(OTHER_SCRIPT));
        }
        // The answer may come long after the card. The id tells milliseconds.
        let at = card.at().timestamp_millis();
        match crate::worktree::last_used(&t.path) {
            Some(used) if used.timestamp_millis() < at => {
                ignored_since(&t.path, at).map_err(crate::sweep::Keep::plain)
            }
            _ => Err(crate::sweep::Keep::plain(USED)),
        }
    };
    let (host, now, probe, pr_head) = (eyes.host, eyes.now, eyes.probe, eyes.pr_head);
    let repo = Path::new(&t.repo);
    let yes = Some(&yes as crate::worktree::Yes);
    let went = crate::worktree::reap_by(
        repo,
        &t.path,
        &own,
        host,
        now,
        probe,
        pr_head,
        eyes.machine,
        &Default::default(),
        yes,
    )
    .await;
    let why = match went {
        Ok((_, note)) => {
            let note = note.map_or_else(String::new, |n| format!("; {n}"));
            eprintln!(
                "agent-fleet host: removed {}, last commit {}, on the person's yes{note}",
                t.path, t.tip
            );
            return Some(Move::Went(t.path.clone()));
        }
        Err(_) if changed.into_inner() || eyes.said(card) != Some(Said::Delete) => return None,
        Err(Idle::Waits { .. }) => USED.into(),
        Err(Idle::Owned(why)) => why,
        Err(Idle::Keep(why) | Idle::RanPast(why)) => {
            let why = why.to_string();
            // The rule's own word, said to a person; what was seen follows it.
            match why.strip_prefix("dirty") {
                Some(seen) => format!("it has uncommitted changes{seen}"),
                None => why,
            }
        }
        Err(Idle::Ready { .. }) => return None,
    };
    stays(why)
}

/// Follows the person's answer on `card` as far as it goes now, and saves each step before the
/// next. The state is asked again before each tree. With what the coordinator hears of it.
async fn follow(eyes: &Eyes<'_>, mut card: Card) -> Result<(Card, Option<String>), String> {
    let mut text = None;
    loop {
        // In doubt since when there is a fleet, or the project is connected, nothing goes. One
        // taken away is no doubt: a "Delete" ends, with each tree left as it is.
        let list = projects::here();
        if began(eyes.about, &list).is_none() && !away(eyes.about, &list) {
            return Ok((card, text));
        }
        let id = card.card().clone();
        let Some(said) = eyes.said(&id) else {
            return Ok((card, text));
        };
        let step = match (&card, said) {
            (Card::Deleting { left, .. }, Said::Delete) => match left.first() {
                Some(t) => remove(eyes, &id, t).await,
                None => None,
            },
            (_, Said::Delete) => Some(Move::Delete),
            (_, Said::Keep) => Some(Move::Keep),
            (_, Said::Withdrawn) => Some(Move::Withdraw),
            // An answer nobody has on record is no yes.
            (Card::Deleting { .. }, Said::NoCard) => Some(Move::Withdraw),
            (_, Said::Nothing | Said::NoCard) => None,
        };
        let Some(after) = step.and_then(|m| old_trees::next(&card, &m)) else {
            return Ok((card, text));
        };
        eyes.about.write(eyes.dir, &after)?;
        text = told(eyes.about, eyes.host, &card, &after).or(text);
        card = after;
    }
}

/// The old trees the operator gave up on `leftovers`' own card that still stand, and why.
fn given_up(s: &State, host: &str, ledger: &super::Ledger) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (path, stage) in &ledger.trees {
        let Stage::GivenUp { at } = stage else {
            continue;
        };
        let old = crate::retire::old_here(s, host, path).filter(|_| Path::new(path).exists());
        let Some(old) = old else { continue };
        let old = old.reason();
        let day = at.format("%Y-%m-%d %H:%M UTC");
        let next = match Utc::now() - *at < super::GIVEN_UP_FOR {
            true => format!("`agent-fleet retire --worktree {path} --give-up` takes it for a day"),
            // lint-allow(proof): words for the person, no call
            false => "no agent removed it within a day, and none does now: `git worktree remove` \
                      it yourself"
                .into(),
        };
        let holds = crate::doctor::holds(s, host, path);
        let text = format!(
            "{old}; the operator gave it up on {day}, and it still stands: \
             {next}. It holds: {holds}"
        );
        out.push((path.clone(), text));
    }
    out
}

/// `doctor`: a file nobody can read, what stayed after a "Delete" and why, and how many old trees
/// no card asks about.
pub(crate) fn findings(s: &State, host: &str, dir: &Path) -> Vec<crate::doctor::Finding> {
    let say = |path: &str, text: String| {
        crate::doctor::finding("ownerless", format!("{host}:{path}"), text)
    };
    let ledger = super::read_ledger(&dir.join("ownerless.json")).unwrap_or_default();
    let given = given_up(s, host, &ledger);
    let mut out: Vec<_> = given.iter().map(|(p, text)| say(p, text.clone())).collect();
    let list = projects::here();
    let later = list.all().map(|(folder, p)| About::Project {
        folder: folder.clone(),
        name: p.name.clone(),
    });
    for about in std::iter::once(About::Start).chain(later) {
        out.extend(findings_of(&about, &list, s, host, dir, &ledger, &given));
    }
    out
}

/// The same of one card alone.
fn findings_of(
    about: &About,
    list: &List,
    s: &State,
    host: &str,
    dir: &Path,
    ledger: &super::Ledger,
    given: &[(String, String)],
) -> Vec<crate::doctor::Finding> {
    // One that cannot be read says so below.
    let about = &about.as_raised(dir).unwrap_or_else(|_| about.clone());
    let before = about.before();
    let mut out = Vec::new();
    let say = |path: &str, text: String| {
        crate::doctor::finding("ownerless", format!("{host}:{path}"), text)
    };
    let card = match about.read(dir) {
        Ok(Some(card)) => card,
        Ok(None) => return out,
        Err(why) => {
            let file = about.file(dir).display().to_string();
            let text = format!(
                "{why}. It keeps the person's answer about the worktrees from before {before}: \
                 until it can be read none of them goes and no card asks about them"
            );
            out.push(say(&file, text));
            return out;
        }
    };
    let still = |p: &str| Path::new(p).exists();
    // Those somebody was asked about, or that are named with a reason.
    let mut known: BTreeSet<&str> = given.iter().map(|(p, _)| p.as_str()).collect();
    known.extend((ledger.trees.iter()).filter_map(|(p, s)| (*s == Stage::Kept).then_some(&**p)));
    if let Card::Asked { trees: left, .. } | Card::Deleting { left, .. } | Card::Kept { left, .. } =
        &card
    {
        known.extend(left.iter().map(|t| t.path.as_str()));
    }
    for t in card.judged().iter().flat_map(|j| &j.stayed) {
        known.insert(&t.path);
        if still(&t.path) {
            out.push(say(
                &t.path,
                format!(
                    "from before {before}; the operator said Delete, but it stayed: {}. `git worktree \
                     remove` it yourself",
                    t.why
                ),
            ));
        }
    }
    let others = (s.worktrees.values())
        .map(|w| &w.state)
        .filter(|w| w.host == host && w.path != w.repo && !known.contains(w.path.as_str()))
        .filter(|w| still(&w.path) && of_card(about, list, &w.path))
        .filter(|w| crate::retire::old_here(s, host, &w.path).is_some())
        .count();
    if others > 0 && began(about, list).is_some() {
        let (trees, stay) = match others {
            1 => ("1 worktree", "stays, and no card asks about it"),
            _ => ("worktrees", "stay, and no card asks about them"),
        };
        let n = if others == 1 {
            String::new()
        } else {
            format!("{others} ")
        };
        out.push(say(
            "old-trees",
            format!(
                "{n}{trees} from before {before} {stay}: it was asked once. `git worktree \
                 remove` what you do not need"
            ),
        ));
    }
    out
}

/// What the coordinator hears once the "Delete" is carried out and something stayed, or once it
/// ends before that: the person believes that the folders are gone.
fn told(about: &About, host: &str, before: &Card, after: &Card) -> Option<String> {
    let said = format!(
        "The operator said Delete to the worktrees from before {} on {host}. {} went",
        about.before(),
        after.judged()?.gone.len()
    );
    let stayed = |j: &old_trees::Judged| -> Vec<String> {
        let line = |s: &Stayed| format!("{}: {}", s.path, s.why);
        j.stayed.iter().map(line).collect()
    };
    let (mut text, lines) = match (before, after) {
        (Card::Done { .. }, _) => return None,
        (_, Card::Done { judged, .. }) if !judged.stayed.is_empty() => (
            format!(
                "{said}; these stay, and no card asks about them again. Tell the operator which \
                 and why; no agent removes one:"
            ),
            stayed(judged),
        ),
        (Card::Deleting { left, .. }, Card::Withdrawn { judged, .. }) => {
            let gone = |p: &String| format!("{p}: gone");
            let mut lines: Vec<String> = judged.gone.iter().map(gone).collect();
            lines.extend(stayed(judged));
            lines.extend(left.iter().map(|t| format!("{}: stays", t.path)));
            (
                format!(
                    "{said}, then the removal ended: the card was taken back, or its answer is \
                     on no record any more. The rest stays, and no card asks about it again. Tell \
                     the operator so; no agent removes one:"
                ),
                lines,
            )
        }
        _ => return None,
    };
    for line in lines {
        let line = format!("\n- {line}");
        if text.len() + line.len() > ROOM {
            text += "\n- and more: `agent-fleet doctor` on that computer names them";
            break;
        }
        text += &line;
    }
    Some(text)
}

async fn send(host: &Host, about: &About, card: &Card) -> Result<(), String> {
    let Card::Asked {
        card: raised,
        trees,
        sent: false,
    } = card
    else {
        return Ok(());
    };
    let mut text = self::card(about, &host.cfg.host, trees);
    // As the file has it, whatever version of the program sends it.
    text.options[1] = raised.delete.clone();
    let mut ask = host.presence(Known::AskRaised(text));
    ask.id = raised.id.clone();
    if !host.publish(ask).await {
        let before = about.before();
        return Err(format!(
            "the card about the worktrees from before {before} was not sent"
        ));
    }
    let sent = old_trees::next(card, &Move::Sent).ok_or("the card was sent already")?;
    about.write(&host.cfg.data_dir, &sent)
}

async fn pass(host: &Host, may_look: bool) -> Result<(), String> {
    let dir = host.cfg.data_dir.as_path();
    // Another host agent of this instance is at it.
    let Some(_one) =
        crate::lock::try_lock(&dir.join("old-trees.lock")).map_err(|e| format!("{e:#}"))?
    else {
        return Ok(());
    };
    let list = projects::here();
    let mut cards = vec![About::Start];
    // The list is the whole computer's: a scratch host has no part in it.
    if !projects::file(dir)
        .parent()
        .is_some_and(|b| crate::since::passes_by(dir, b))
    {
        cards.extend(list.all().map(|(folder, p)| About::Project {
            folder: folder.clone(),
            name: p.name.clone(),
        }));
    }
    let mut failed = Vec::new();
    for about in &cards {
        // One that cannot be read stops that project alone.
        if let Err(why) = one(host, about, may_look).await {
            failed.push(why);
        }
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(failed.join("; ")),
    }
}

/// May this instance raise the card about `trees` now? Once for a project on the whole computer,
/// and on disk before the card is.
fn first_to_ask(dir: &Path, about: &About, trees: &[Tree]) -> Result<bool, String> {
    let of = |t: &Tree| Some(projects::key(&projects::folder(Path::new(&t.path))?));
    let folders = trees.iter().filter_map(of).collect();
    let first = projects::ask(&projects::file(dir), &folders)?;
    // The first card is the instance's own, as it was before there was the list.
    Ok(first || *about == About::Start)
}

async fn one(host: &Host, about: &About, may_look: bool) -> Result<(), String> {
    let dir = host.cfg.data_dir.as_path();
    let about = &about.as_raised(dir)?;
    let before = about.read(dir)?;
    if before.is_none()
        && let About::Project { folder, .. } = about
        && !(projects::here().of(Path::new(folder))).is_some_and(|p| !p.asked)
    {
        return Ok(());
    }
    // Asked at every read: with the hub away, or its log read anew, the replica may lack the
    // person's last word.
    let state = || {
        let view = host.following_hub().then(|| host.view().ok())??;
        Some(view.state.clone())
    };
    let none = Default::default();
    let own = || Box::pin(host.ownership(&none)) as Owned;
    let eyes = Eyes {
        about,
        host: &host.cfg.host,
        dir,
        machine: host.cfg.config_dir.as_deref(),
        now: Utc::now(),
        probe: crate::sweep::real_probe,
        pr_head: crate::sweep::real_pr_head,
        state: &state,
        own: &own,
        ground: &|state| host.ground(state),
    };
    let Some(before) = before else {
        if !may_look {
            return Ok(());
        }
        let mut trees = look(&eyes).await?;
        // The card's time. What is used from here on is found by it at the "Delete"; one used
        // while the others were looked at is not on the card.
        let id = crate::event::new_id();
        trees.retain(|t| still_idle(&t.path, eyes.now));
        if trees.is_empty() {
            return Ok(());
        }
        if !first_to_ask(dir, about, &trees)? {
            return Ok(());
        }
        let asked = Card::Asked {
            card: Raised::new(id, trees.len()),
            trees,
            sent: false,
        };
        // Before it is sent: one card ever, whatever stops here.
        about.write(dir, &asked)?;
        return send(host, about, &asked).await;
    };
    if matches!(before, Card::Asked { sent: false, .. }) {
        return send(host, about, &before).await;
    }
    // A restart of the host waits for the removal under way.
    let Some(_busy) = host.busy_guard("the worktrees from before the fleet") else {
        return Ok(());
    };
    let (after, text) = follow(&eyes, before).await?;
    if let Some(text) = text {
        let tell = Known::MsgSent(MsgSent {
            to: crate::event::COORDINATOR.into(),
            kind: "OWNERLESS".into(),
            text,
            reference: after.card().id.clone(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        host.publish(host.presence(tell)).await;
    }
    Ok(())
}

/// Once a minute, in a task of its own: the proofs are slow and the host's loop does not wait.
pub fn serve(host: &Arc<Host>, seen: &mut Seen) {
    if seen.running.as_ref().is_some_and(|t| !t.is_finished())
        || seen.at.is_some_and(|at| at.elapsed() < PASS_EVERY)
        || !host.following_hub()
    {
        return;
    }
    seen.at = Some(Instant::now());
    let may_look = seen.looked.is_none_or(|at| at.elapsed() >= LOOK_EVERY);
    if may_look {
        seen.looked = seen.at;
    }
    let host = host.clone();
    seen.running = Some(tokio::spawn(async move {
        if let Err(why) = pass(&host, may_look).await {
            eprintln!("agent-fleet host: {why}");
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::super::Ledger;
    use super::*;
    use crate::old_trees::tests::{answer, delete, raise};
    use crate::since::{Line, tests as since};
    use std::path::PathBuf;
    use std::sync::Mutex;

    type Later<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

    /// A program runs in the tree `prog` once there is a file `runs` beside it, in no other.
    fn nobody(tree: &Path) -> Later<'_, crate::scan::Probe> {
        let mut probe = crate::scan::Probe::default();
        if tree.ends_with("prog") && tree.with_file_name("runs").exists() {
            probe.holders.push(4_000_000);
        }
        Box::pin(async { Ok(probe) })
    }

    fn no_pr<'a>(_: &'a Path, _: &'a str) -> Later<'a, bool> {
        Box::pin(async { Ok(false) })
    }

    fn git(at: &Path, args: &[&str]) {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(at)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}");
    }

    const HOUR: chrono::Duration = chrono::Duration::hours(1);

    /// A checkout with the pushed linked trees `names`, and a state that knows them.
    struct World {
        _d: tempfile::TempDir,
        root: PathBuf,
        state: Mutex<State>,
        /// The card's id: it was made an hour after the trees.
        card: String,
        /// How many days from now it is.
        days: i64,
        about: About,
    }

    impl World {
        fn new(names: &[&str]) -> Self {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().canonicalize().unwrap();
            let co = root.join("co");
            std::fs::create_dir(&co).unwrap();
            git(&co, &["init", "-q"]);
            git(&co, &["commit", "-q", "--allow-empty", "-m", "a"]);
            git(&co, &["update-ref", "refs/remotes/origin/a", "HEAD"]);
            let mut s = State::default();
            for name in names {
                let tree = root.join(name).display().to_string();
                git(&co, &["worktree", "add", "-q", "-b", name, &tree]);
                let body = serde_json::json!({
                    "host": "h", "path": tree, "repo": co, "head": "a", "unpushed": 0,
                    "dirty": 0, "files": [], "last_commit": "2026-01-01T00:00:00Z",
                });
                let by = crate::event::Actor {
                    kind: crate::event::ActorKind::Host,
                    id: "host:h".into(),
                };
                let seen = Known::WorktreeState(serde_json::from_value(body).unwrap());
                s.apply(&crate::event::Envelope::new(by, "p", seen).into_event());
            }
            World {
                _d: d,
                root,
                state: Mutex::new(s),
                card: ulid::Ulid::from_datetime((Utc::now() + HOUR).into()).to_string(),
                days: 4,
                about: About::Start,
            }
        }

        fn path(&self, name: &str) -> String {
            self.root.join(name).display().to_string()
        }

        fn stands(&self, names: &[&str]) -> Vec<bool> {
            names.iter().map(|n| self.root.join(n).exists()).collect()
        }

        fn say(&self, words: &str) {
            answer(&mut self.state.lock().unwrap(), &self.card, words);
        }

        /// Runs `f` with eyes that look `days` from now and read the state through `see`.
        async fn with<T>(
            &self,
            see: &(dyn Fn(&State) -> Option<State> + Send + Sync),
            f: impl AsyncFnOnce(&Eyes<'_>) -> T,
        ) -> T {
            let state = || see(&self.state.lock().unwrap());
            let own = || -> Owned<'_> {
                Box::pin(async {
                    let none = Ok(Default::default());
                    let mut up = State::default();
                    let agent = serde_json::json!({
                        "host": "h", "kind": null, "pane": null, "state": "idle",
                        "since": Utc::now(),
                    });
                    let agent = serde_json::from_value(agent).unwrap();
                    up.agents.insert("agent:h/s/up".into(), agent);
                    let kept = Ok(BTreeSet::new());
                    Some(Ownership::new(up, Ok(vec![]), none, Ok(vec![]), kept))
                })
            };
            f(&Eyes {
                about: &self.about,
                host: "h",
                dir: &self.root,
                machine: None,
                now: Utc::now() + chrono::Duration::days(self.days),
                probe: nobody,
                pr_head: no_pr,
                state: &state,
                own: &own,
                ground: &|_| match crate::connected::tests::pretended() {
                    Some(list) => Ground::new(list, BTreeSet::new()),
                    None => Ground::every(),
                },
            })
            .await
        }

        async fn look(&self) -> Result<Vec<Tree>, String> {
            self.with(&|s| Some(s.clone()), async |e| look(e).await)
                .await
        }

        async fn follow(&self, card: &Card) -> Card {
            self.with(&|s| Some(s.clone()), async |e| {
                follow(e, card.clone()).await.unwrap().0
            })
            .await
        }

        /// The card about every tree, raised and on the board.
        async fn asked(&self) -> Card {
            let trees = self.look().await.unwrap();
            raise(
                &mut self.state.lock().unwrap(),
                &self.about,
                "h",
                &self.card,
                &trees,
            );
            Card::Asked {
                card: Raised::new(self.card.clone(), trees.len()),
                trees,
                sent: true,
            }
        }
    }

    impl World {
        /// One tree for each owner a lock can have, by its name: what it stays with, `None` where
        /// the lock says nothing against the yes.
        fn owners() -> [(&'static str, String, Option<String>); 7] {
            let me = std::process::id();
            let ours = crate::treelock::reason;
            let of = |s: &str| Some(s.to_string());
            [
                ("by-person", "my demo".into(), of("locked: my demo")),
                ("by-us-down", ours("agent:h/s/gone"), None),
                (
                    "by-us-up",
                    ours("agent:h/s/up"),
                    of("locked by the fleet for agent:h/s/up"),
                ),
                ("by-git", "initializing".into(), of("did not finish")),
                (
                    "by-running",
                    format!("claude agent a (pid {me} start 1)"),
                    of("a program that runs"),
                ),
                (
                    "by-gone",
                    "claude agent a (pid 4000000 start 1)".into(),
                    of("a program that is gone"),
                ),
                (
                    "by-unknown",
                    "agent-fleet: later".into(),
                    of("cannot be told by whom: agent-fleet: later"),
                ),
            ]
        }

        fn lock_all(&self) {
            for (name, reason, _) in Self::owners() {
                let lock = ["worktree", "lock", "--reason", &reason, &self.path(name)];
                git(&self.root.join("co"), &lock);
            }
        }
    }

    fn names(trees: &[Tree]) -> Vec<&str> {
        trees.iter().map(|t| name(&t.path)).collect()
    }

    #[tokio::test]
    async fn the_card_asks_for_every_tree_that_only_its_age_keeps() {
        let _line = since::fleet_comes_later();
        let w = World::new(&["a", "b", "dirty", "locked", "kept", "given-up"]);
        std::fs::write(w.root.join("dirty/new"), "x").unwrap();
        git(&w.root.join("co"), &["worktree", "lock", &w.path("locked")]);
        let mut ledger = Ledger::default();
        ledger.trees.insert(w.path("kept"), Stage::Kept);
        let up = Stage::GivenUp { at: Utc::now() };
        ledger.trees.insert(w.path("given-up"), up);
        let asked = Stage::Card { asked: true };
        ledger.trees.insert(w.path("a"), asked);
        let file = w.root.join("ownerless.json");
        std::fs::write(&file, serde_json::to_string(&ledger).unwrap()).unwrap();
        assert_eq!(names(&w.look().await.unwrap()), ["a", "b"]);
        // One given up that still stands is named with what became of it.
        let named = || {
            let said = findings(&w.state.lock().unwrap(), "h", &w.root);
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(said[0].subject.ends_with("given-up"));
            said[0].detail.clone()
        };
        assert!(named().contains("takes it for a day"));
        let at = Utc::now() - super::super::GIVEN_UP_FOR;
        ledger
            .trees
            .insert(w.path("given-up"), Stage::GivenUp { at });
        std::fs::write(&file, serde_json::to_string(&ledger).unwrap()).unwrap();
        assert!(named().contains("no agent removed it within a day"));
        // Who answered for what cannot be told: nobody is asked again.
        std::fs::write(&file, "{").unwrap();
        assert!(w.look().await.is_err());
    }

    impl World {
        /// The card is the one of the project, connected `hours` from now.
        fn later(&mut self, hours: i64) -> crate::connected_since::tests::Pretend {
            let folder = projects::folder(&self.root.join("co")).unwrap();
            self.about = About::Project {
                folder: projects::key(&folder),
                name: "acme/shop".into(),
            };
            projects::tests::connected(&self.root.join("co"), hours)
        }
    }

    /// Also where there is no record of since when there is a fleet.
    #[tokio::test]
    async fn a_later_project_has_a_card_of_its_own_three_days_after_it_was_connected() {
        for line in [
            Line::Existing,
            Line::Since {
                time: Utc::now() - chrono::Duration::days(30),
            },
        ] {
            let mut w = World::new(&["a", "b"]);
            let _line = since::pretend(line);
            let _list = w.later(1);
            assert_eq!(names(&w.look().await.unwrap()), ["a", "b"]);
            w.days = 2;
            assert!(w.look().await.unwrap().is_empty(), "too early");
            w.days = 4;
            w.about = About::Start;
            assert!(
                w.look().await.unwrap().is_empty(),
                "no tree is on two cards"
            );
        }
        let mut w = World::new(&["a"]);
        let _line = since::fleet_was_first();
        let _list = w.later(1);
        for line in [Line::NoFile, Line::Unknown("x".into())] {
            let _line = since::pretend(line);
            assert!(w.look().await.unwrap().is_empty());
        }
        let _line = since::fleet_comes_later();
        let _list = projects::tests::pretend(List::Unknown("x".into()));
        for about in [About::Start, w.about.clone()] {
            w.about = about;
            assert!(w.look().await.unwrap().is_empty(), "a list nobody can read");
        }
    }

    #[test]
    fn the_card_of_a_later_project_says_which_and_an_older_hub_knows_it() {
        let about = About::Project {
            folder: "/co/.git".into(),
            name: "acme/shop".into(),
        };
        let tree = |name: &str| Tree {
            path: format!("/w/{name}"),
            real: format!("/w/{name}"),
            repo: "/co".into(),
            made: Utc::now(),
            tip: "a".into(),
            script: Some(Script {
                run: "x".into(),
                sha256: String::new(),
            }),
        };
        let two = card(&about, "h", &[tree("a"), tree("b")]);
        assert_eq!(
            two.question,
            "2 worktrees from before acme/shop was connected have not been used for 3 days. \
             Delete them?"
        );
        assert_eq!(
            two.options,
            [
                "Keep — you are not asked about them again",
                "Delete — these 2 only"
            ]
        );
        let words = two.context.unwrap();
        assert!(
            words.contains("acme/shop's own cleanup script runs too"),
            "{words}"
        );
        let one = card(&about, "h", &[tree("a")]);
        assert_eq!(
            one.question,
            "1 worktree from before acme/shop was connected has not been used for 3 days. Delete it?"
        );
        assert_eq!(one.options[0], "Keep — you are not asked about it again");
        // What a hub and a page of before this go by (`Ask::about_old_trees`, `inbox.ts`).
        let cause = one.cause.unwrap();
        assert!(cause.starts_with("ownerless@") && cause.ends_with("/before-fleet"));
        assert_ne!(cause, About::Start.cause("h"));
    }

    #[tokio::test]
    async fn a_yes_to_one_project_deletes_nothing_of_another() {
        let _line = since::fleet_was_first();
        let mut w = World::new(&["a", "b"]);
        let _list = w.later(1);
        let asked = w.asked().await;
        w.say(&delete(2));
        // The answer is on the card of another one.
        let own = std::mem::replace(&mut w.about, About::Start);
        assert_eq!(w.follow(&asked).await, asked);
        let About::Project { folder, .. } = &own else {
            unreachable!()
        };
        let name = "acme/other".into();
        let folder = folder.clone();
        w.about = About::Project { folder, name };
        assert_eq!(w.follow(&asked).await, asked);
        assert_eq!(w.stands(&["a", "b"]), [true, true]);
        w.about = own;
        assert!(matches!(w.follow(&asked).await, Card::Done { .. }));
        assert_eq!(w.stands(&["a", "b"]), [false, false]);
        assert!(!old_trees::file(&w.root).exists(), "the first card's file");
    }

    /// As on the first card: the "Delete" ends, and the project connected again wakes nothing.
    #[tokio::test]
    async fn a_yes_to_a_project_taken_away_since_ends_with_its_trees_left() {
        let line = since::fleet_was_first();
        let mut w = World::new(&["a"]);
        let list = w.later(1);
        let asked = w.asked().await;
        w.say(&delete(1));
        drop(list);
        let co = w.root.join("co");
        let (folder, gone) = projects::tests::project(&co, "acme/shop", When::Away);
        let _list = projects::tests::pretend(List::Known([(folder, gone)].into()));
        drop(line);
        let line = since::pretend(Line::Unknown("x".into()));
        assert_eq!(w.follow(&asked).await, asked, "in doubt it waits");
        drop(line);
        let _line = since::fleet_was_first();
        let done = w.follow(&asked).await;
        assert!(matches!(done, Card::Done { .. }), "{done:?}");
        let text = told(&w.about, "h", &asked, &done).unwrap();
        assert!(text.contains("not connected"), "{text}");
        let said = findings(&w.state.lock().unwrap(), "h", &w.root);
        assert!(said[0].detail.contains("not connected"), "{said:?}");
        let _list = w.later(1);
        assert_eq!(w.follow(&done).await, done);
        assert_eq!(w.stands(&["a"]), [true]);
    }

    /// #3060: nobody is asked about a tree of a repository nobody connected, and one taken away
    /// after the card keeps its trees.
    #[tokio::test]
    async fn a_tree_of_a_repository_nobody_connected_is_on_no_card_and_stays_on_a_yes() {
        let _line = since::fleet_comes_later();
        let w = World::new(&["a"]);
        let connected = crate::connected::tests::pretend;
        let list = connected(Ok(vec![]));
        assert_eq!(w.look().await, Ok(vec![]));
        drop(list);
        let asked = w.asked().await;
        w.say(&delete(1));
        let list = connected(Err("torn".into()));
        assert!(matches!(w.follow(&asked).await, Card::Deleting { .. }));
        assert_eq!(w.stands(&["a"]), [true]);
        drop(list);
        let _list = connected(Ok(vec![]));
        let done = w.follow(&asked).await;
        assert_eq!(w.stands(&["a"]), [true]);
        assert!(
            done.judged().unwrap().stayed[0]
                .why
                .contains("not connected")
        );
    }

    /// A new installation alone knows what was there before it, and asks after 3 days.
    #[tokio::test]
    async fn no_card_before_3_days_nor_without_a_known_beginning() {
        let w = World::new(&["a"]);
        let time = Utc::now() + chrono::Duration::hours(1);
        let days = |n| Utc::now() + chrono::Duration::days(n);
        for line in [
            Line::Existing,
            Line::NoFile,
            Line::Unknown("x".into()),
            Line::SetUp { time },
            Line::TakenAway { time },
            Line::Since { time: days(2) },
        ] {
            let _line = since::pretend(line.clone());
            assert_eq!(w.look().await, Ok(vec![]), "{line:?}");
        }
        let _line = since::pretend(Line::Since { time });
        assert_eq!(names(&w.look().await.unwrap()), ["a"]);
        // What the fleet's own time brought is not asked about.
        let _line = since::fleet_was_first();
        assert_eq!(w.look().await, Ok(vec![]));
    }

    #[tokio::test]
    async fn delete_takes_the_cards_trees_but_one_that_changed_and_no_other() {
        let _line = since::fleet_comes_later();
        let w = World::new(&["a", "b", "c", "d"]);
        let Card::Asked {
            card,
            mut trees,
            sent,
        } = w.asked().await
        else {
            panic!()
        };
        // `d` came to it later: it is on no card.
        trees.pop();
        let asked = Card::Asked { card, trees, sent };
        git(
            &w.root.join("b"),
            &["commit", "-q", "--allow-empty", "-m", "w"],
        );
        git(
            &w.root.join("co"),
            &["update-ref", "refs/remotes/origin/b", "b"],
        );
        assert_eq!(w.follow(&asked).await, asked, "no answer, nothing goes");
        let needs = |name: &str| {
            let s = w.state.lock().unwrap();
            crate::retire::needs_yes(&s, "h", &w.path(name)).is_some()
        };
        assert!(needs("a"));
        w.say(&delete(4));
        // The host alone carries it out: an agent's `retire` is refused as before.
        let deleting = old_trees::next(&asked, &Move::Delete).unwrap();
        About::Start.write(&w.root, &deleting).unwrap();
        assert!(needs("a") && needs("d"));

        let done = w.follow(&asked).await;
        assert_eq!(w.stands(&["a", "b", "c", "d"]), [false, true, false, true]);
        let judged = done.judged().unwrap();
        assert_eq!(judged.gone, [w.path("a"), w.path("c")]);
        assert_eq!(judged.stayed[0].path, w.path("b"));
        assert!(judged.stayed[0].why.contains("last commit"), "{judged:?}");
        assert!(matches!(done, Card::Done { .. }));
        assert_eq!(About::Start.read(&w.root), Ok(Some(done.clone())));
        assert!(needs("b") && needs("d"));
        let text = told(&About::Start, "h", &asked, &done).unwrap();
        assert!(text.contains(&w.path("b")) && text.contains("2 went"));
        assert_eq!(told(&About::Start, "h", &done, &done), None);
        assert_eq!(w.follow(&done).await, done);

        let s = w.state.lock().unwrap();
        let said: Vec<String> = (findings(&s, "h", &w.root).into_iter())
            .map(|f| f.detail)
            .collect();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].contains("last commit"), "{said:?}");
        assert!(
            said[1].starts_with("1 worktree from before the fleet stays"),
            "{said:?}"
        );
    }

    /// Between the card and the yes a tree is used, or its path is another's: it stays, with a
    /// line that says so, and what the path leads to stays as well.
    #[tokio::test]
    async fn a_tree_that_no_longer_fits_the_card_stays_and_says_why() {
        let _line = since::fleet_comes_later();
        let all = ["dirty", "unpushed", "used", "prog", "link", "anew", "fine"];
        let w = World::new(&all);
        let asked = w.asked().await;
        let at = |name: &str| w.root.join(name);
        let co = at("co");
        std::fs::write(at("runs"), "").unwrap();
        std::fs::write(at("dirty/new"), "x").unwrap();
        git(
            &at("unpushed"),
            &["commit", "-q", "--allow-empty", "-m", "w"],
        );
        let later = std::time::SystemTime::now() + Wait::from_secs(3 * 24 * 3600);
        let used = std::fs::File::open(at("used")).unwrap();
        used.set_modified(later).unwrap();
        // Moved, with a link in its place: the path leads to a worktree that is on no card.
        git(
            &co,
            &["worktree", "move", &w.path("link"), &w.path("moved")],
        );
        std::os::unix::fs::symlink(at("moved"), at("link")).unwrap();
        git(&co, &["worktree", "remove", &w.path("anew")]);
        git(&co, &["worktree", "add", "-q", &w.path("anew"), "anew"]);
        w.say(&delete(all.len()));
        let done = w.follow(&asked).await;
        assert!(matches!(done, Card::Done { .. }), "{done:?}");
        assert_eq!(done.judged().unwrap().gone, [w.path("fine")]);
        assert_eq!(w.stands(&["moved", "anew", "link"]), [true; 3]);
        let why = |name: &str| {
            let judged = done.judged().unwrap();
            let s = judged.stayed.iter().find(|s| s.path == w.path(name));
            s.unwrap_or_else(|| panic!("{name}: {judged:?}"))
                .why
                .clone()
        };
        for (name, want) in [
            ("dirty", "uncommitted"),
            ("unpushed", "unpushed"),
            ("used", "used or changed since the card"),
            ("prog", "4000000"),
            ("link", "a link to another place"),
            ("anew", "another worktree"),
        ] {
            assert!(why(name).contains(want), "{name}: {}", why(name));
        }
        let text = told(&About::Start, "h", &asked, &done).unwrap();
        assert!(text.contains("a link to another place"), "{text}");
    }

    /// The answer may come weeks after the card: what was used on its first day stays, though it
    /// has been idle for longer than 3 days again.
    #[tokio::test]
    async fn a_tree_used_an_hour_after_the_card_stays_though_the_answer_comes_10_days_later() {
        let _line = since::fleet_comes_later();
        let mut w = World::new(&["env", "fine"]);
        let asked = w.asked().await;
        w.days = 10;
        // A file git ignores: neither the tip nor the status tells of it.
        std::fs::write(w.root.join("co/.git/info/exclude"), ".env\n").unwrap();
        std::fs::write(w.root.join("env/.env"), "x").unwrap();
        let used = std::fs::File::open(w.root.join("env")).unwrap();
        used.set_modified((asked.card().at() + HOUR).into())
            .unwrap();
        w.say(&delete(2));
        let done = w.follow(&asked).await;
        let judged = done.judged().unwrap();
        assert_eq!(judged.gone, [w.path("fine")]);
        assert_eq!(judged.stayed[0].why, USED);
        assert_eq!(w.stands(&["env", "fine"]), [true, false]);
    }

    /// The card names `.env`, and one is edited in place: only the file's own time tells of it.
    #[tokio::test]
    async fn an_ignored_file_edited_in_place_after_the_card_keeps_the_tree() {
        let _line = since::fleet_comes_later();
        let mut w = World::new(&["top", "below", "alone", "fine"]);
        std::fs::write(w.root.join("co/.git/info/exclude"), ".env\nout/\n").unwrap();
        for tree in ["top", "below", "alone", "fine"] {
            let at = w.root.join(tree);
            for dir in ["app", "conf", "out"] {
                std::fs::create_dir(at.join(dir)).unwrap();
            }
            // `app` has a tracked file beside it, `conf` nothing else.
            std::fs::write(at.join("app/main"), "x").unwrap();
            for env in [".env", "app/.env", "conf/.env", "out/.env"] {
                std::fs::write(at.join(env), "x").unwrap();
            }
            git(&at, &["add", "app/main"]);
            git(&at, &["commit", "-q", "-m", "app"]);
            let pushed = format!("refs/remotes/origin/{tree}");
            git(&at, &["update-ref", &pushed, "HEAD"]);
        }
        let asked = w.asked().await;
        w.days = 10;
        // The folders keep their times, as with every edit in place.
        for (tree, env) in [
            ("top", ".env"),
            ("below", "app/.env"),
            ("alone", "conf/.env"),
            // What it does not see: a file inside an ignored folder.
            ("fine", "out/.env"),
        ] {
            let file = std::fs::File::options()
                .write(true)
                .open(w.root.join(tree).join(env))
                .unwrap();
            file.set_modified((asked.card().at() + HOUR).into())
                .unwrap();
        }
        w.say(&delete(4));
        let done = w.follow(&asked).await;
        let judged = done.judged().unwrap();
        assert_eq!(judged.gone, [w.path("fine")], "{judged:?}");
        assert_eq!(judged.stayed.len(), 3);
        assert!(judged.stayed.iter().all(|s| s.why == USED), "{judged:?}");
        // What git cannot list is not taken for unchanged.
        let none = w.root.join("no-tree").display().to_string();
        assert!(ignored_since(&none, i64::MAX).unwrap_err().contains("git"));
    }

    /// A project's own script removes in the fleet's place and may do more: only the one the card
    /// named runs.
    #[tokio::test]
    async fn only_the_projects_script_the_card_named_removes_a_tree() {
        let _line = since::fleet_comes_later();
        const HOOK: &str = "#!/bin/sh\necho \"$2\" >> ran\ngit worktree remove \"$2\"\n";
        let changed = format!("{HOOK}git branch -D a\n");
        for (before, after, goes) in [
            (Some(HOOK), Some(HOOK), true),
            (Some(HOOK), Some(changed.as_str()), false),
            (None, Some(HOOK), false),
            (Some(HOOK), None, false),
        ] {
            let w = World::new(&["a"]);
            let co = w.root.join("co");
            let hook = co.join(".agent-fleet/hook");
            std::fs::create_dir(co.join(".agent-fleet")).unwrap();
            let put = |body: Option<&str>| match body {
                Some(body) => crate::write_script(&hook, body),
                None => drop(std::fs::remove_file(&hook)),
            };
            put(before);
            let asked = w.asked().await;
            let Card::Asked { trees, .. } = &asked else {
                panic!()
            };
            assert_eq!(trees[0].script.is_some(), before.is_some());
            let words = card(&About::Start, "h", trees).context.unwrap();
            let first = words.lines().next().unwrap();
            assert_eq!(first.contains("co's own cleanup script"), before.is_some());
            put(after);
            w.say(&delete(1));
            let done = w.follow(&asked).await;
            let judged = done.judged().unwrap();
            assert_eq!(w.stands(&["a"]), [!goes], "{judged:?}");
            assert_eq!(co.join("ran").exists(), goes);
            match goes {
                true => assert_eq!(judged.gone, [w.path("a")]),
                false => assert_eq!(judged.stayed[0].why, OTHER_SCRIPT),
            }
        }
        // One the card could not name: the tree is not on it.
        let w = World::new(&["a"]);
        std::fs::create_dir(w.root.join("co/.agent-fleet")).unwrap();
        std::fs::write(w.root.join("co/.agent-fleet/fleet.toml"), "[").unwrap();
        assert_eq!(w.look().await, Ok(vec![]));
    }

    #[test]
    fn the_first_line_of_the_card_names_the_projects_with_a_script_of_their_own() {
        let first = |with: &[&str], without: &[&str]| {
            let tree = |repo: &&str, script| Tree {
                path: format!("/w/{repo}"),
                real: format!("/w/{repo}"),
                repo: format!("/co/{repo}"),
                made: Utc::now(),
                tip: "a".into(),
                script,
            };
            let script = Script {
                run: ".agent-fleet/hook retire".into(),
                sha256: "0".into(),
            };
            let mut trees: Vec<Tree> = with.iter().map(|r| tree(r, Some(script.clone()))).collect();
            trees.extend(without.iter().map(|r| tree(r, None)));
            let text = card(&About::Start, "h", &trees).context.unwrap();
            // Every line but the first is a worktree, for the board.
            assert!(text.lines().skip(2).all(|l| l.starts_with("- ")), "{text}");
            text.lines().next().unwrap().to_string()
        };
        let plain = "Their commits are pushed. Files git ignores, such as .env, go too.";
        assert_eq!(first(&[], &["shop", "blog"]), plain);
        let more = "run too and may remove more, such as the branch.";
        for (with, want) in [
            (
                &["shop", "shop"][..],
                "shop's own cleanup script runs too and may remove more, such as the branch."
                    .to_string(),
            ),
            (
                &["shop", "blog"],
                format!("The own cleanup scripts of blog and shop {more}"),
            ),
            (
                &["a", "b", "c"],
                format!("The own cleanup scripts of a, b and c {more}"),
            ),
            (
                &["a", "b", "c", "d", "e"],
                format!("The own cleanup scripts of a, b, c and 2 more {more}"),
            ),
        ] {
            assert_eq!(first(with, &["api"]), format!("{plain} {want}"));
        }
    }

    /// Only the fleet's own lock, of an agent that is not up, says nothing against a tree: with
    /// any other it is on no card, and one locked since the card stays with whose lock it is.
    #[tokio::test]
    async fn a_lock_keeps_an_old_tree_whoever_made_it_but_our_own_of_an_agent_not_up() {
        let _line = since::fleet_comes_later();
        let all = World::owners().map(|(name, ..)| name);
        let w = World::new(&all);
        w.lock_all();
        assert_eq!(names(&w.look().await.unwrap()), ["by-us-down"]);

        let w = World::new(&all);
        let asked = w.asked().await;
        w.lock_all();
        w.say(&delete(all.len()));
        let done = w.follow(&asked).await;
        let judged = done.judged().unwrap();
        assert_eq!(judged.gone, [w.path("by-us-down")]);
        for (name, _, want) in World::owners() {
            let stayed = judged.stayed.iter().find(|s| s.path == w.path(name));
            let why = stayed.map(|s| s.why.as_str());
            match want {
                Some(want) => assert!(why.unwrap().contains(&want), "{name}: {why:?}"),
                None => assert_eq!(why, None, "{name}"),
            }
            assert_eq!(w.stands(&[name]), [stayed.is_some()], "{name}");
        }
        // The way out is a command that works as it stands.
        let gone = w.path("by-gone");
        let why = &judged.stayed.iter().find(|s| s.path == gone).unwrap().why;
        let out = format!("worktree unlock {gone}`");
        assert!(why.contains(&out), "{why}");
    }

    /// The host stopped after a tree went and before it was written down: the next start goes on
    /// with the card's trees, and with no other.
    #[tokio::test]
    async fn a_host_that_stops_in_the_middle_goes_on_with_the_cards_trees_alone() {
        let _line = since::fleet_comes_later();
        let w = World::new(&["a", "b", "other"]);
        let Card::Asked { card, trees, .. } = w.asked().await else {
            panic!()
        };
        w.say(&delete(3));
        let left = trees[..2].to_vec();
        let judged = Default::default();
        About::Start
            .write(&w.root, &Card::Deleting { card, left, judged })
            .unwrap();
        git(&w.root.join("co"), &["worktree", "remove", &w.path("a")]);
        let again = About::Start.read(&w.root).unwrap().unwrap();
        let done = w.follow(&again).await;
        assert_eq!(done.judged().unwrap().gone, [w.path("a"), w.path("b")]);
        w.say(&delete(3));
        assert_eq!(w.follow(&done).await, done, "a second yes");
        assert_eq!(w.stands(&["a", "b", "other"]), [false, false, true]);
    }

    /// The person changes the answer while the trees go: what still stands stays, and goes when
    /// they change it back. Every proof is made again.
    #[tokio::test]
    async fn an_answer_changed_to_keep_stops_the_removal_and_back_goes_on() {
        let _line = since::fleet_comes_later();
        let w = World::new(&["a", "b", "c"]);
        let asked = w.asked().await;
        w.say(&delete(3));
        let gone = w.path("a");
        let see = |s: &State| {
            let mut s = s.clone();
            if !Path::new(&gone).exists() {
                answer(&mut s, &w.card, "Keep — you are not asked about them again");
            }
            Some(s)
        };
        let kept = w
            .with(&see, async |e| follow(e, asked.clone()).await.unwrap().0)
            .await;
        assert!(matches!(kept, Card::Kept { .. }), "{kept:?}");
        assert_eq!(w.stands(&["a", "b", "c"]), [false, true, true]);
        assert!(findings(&w.state.lock().unwrap(), "h", &w.root).is_empty());
        let done = w.follow(&kept).await;
        assert!(matches!(done, Card::Done { .. }));
        assert_eq!(w.stands(&["b", "c"]), [false, false]);
    }

    /// The last look at the answer is after the proofs, which take a while.
    #[tokio::test]
    async fn an_answer_that_changes_during_the_proofs_keeps_the_tree() {
        let _line = since::fleet_comes_later();
        let w = World::new(&["a"]);
        let asked = w.asked().await;
        w.say(&delete(1));
        let reads = std::sync::atomic::AtomicUsize::new(0);
        // Asked before the move and before the tree: then it is kept, or cannot be read.
        for later in ["Keep — you are not asked about them again", ""] {
            reads.store(0, std::sync::atomic::Ordering::Relaxed);
            let see = |s: &State| {
                let mut s = s.clone();
                if reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 2 {
                    if later.is_empty() {
                        return None;
                    }
                    answer(&mut s, &w.card, later);
                }
                Some(s)
            };
            let got = w
                .with(&see, async |e| follow(e, asked.clone()).await.unwrap().0)
                .await;
            assert!(matches!(got, Card::Deleting { .. }), "{got:?}");
            assert_eq!(w.stands(&["a"]), [true]);
        }
    }

    #[tokio::test]
    async fn keep_own_words_and_a_doubtful_line_delete_nothing() {
        let line = since::fleet_comes_later();
        let w = World::new(&["a"]);
        let asked = w.asked().await;
        for words in [
            "Keep — you are not asked about them again",
            "the old one can go",
        ] {
            w.say(words);
            assert!(matches!(w.follow(&asked).await, Card::Kept { .. }));
        }
        w.say(&delete(1));
        drop(line);
        for doubt in [Line::Unknown("x".into()), Line::Existing] {
            let _line = since::pretend(doubt);
            assert_eq!(w.follow(&asked).await, asked);
        }
        assert_eq!(w.stands(&["a"]), [true]);
        // An answer on no record any more is no yes for what is left.
        let _line = since::fleet_comes_later();
        let deleting = old_trees::next(&asked, &Move::Delete).unwrap();
        w.state.lock().unwrap().asks.clear();
        let over = w.follow(&deleting).await;
        assert!(matches!(over, Card::Withdrawn { .. }), "{over:?}");
        let text = told(&About::Start, "h", &deleting, &over).unwrap();
        assert!(
            text.contains("0 went") && text.contains(&format!("{}: stays", w.path("a"))),
            "{text}"
        );
        // One nobody said Delete to is taken back without a word.
        assert_eq!(told(&About::Start, "h", &asked, &over), None);
        assert_eq!(w.stands(&["a"]), [true]);
    }

    #[test]
    fn the_card_names_every_tree_with_its_path_and_a_twin_with_its_project() {
        let tree = |path: &str, repo: &str| Tree {
            path: path.into(),
            real: path.into(),
            repo: repo.into(),
            made: Utc::now(),
            tip: "a".into(),
            script: None,
        };
        let trees = [
            tree("/w/shop/login", "/code/shop"),
            tree("/w/blog/login", "/code/blog"),
            tree("/w/cart", "/code/shop"),
        ];
        let ask = card(&About::Start, "h", &trees);
        assert_eq!(
            ask.question,
            "3 worktrees from before the fleet have not been used for 3 days. Delete them?"
        );
        assert_eq!(
            ask.context.as_deref().unwrap(),
            "Their commits are pushed. Files git ignores, such as .env, go too.\n\n\
             - login (shop): /w/shop/login\n- login (blog): /w/blog/login\n- cart: /w/cart"
        );
        assert_eq!(
            ask.options,
            [
                "Keep — you are not asked about them again",
                "Delete — these 3 only"
            ]
        );
    }

    fn host(dir: &Path, store: crate::store::Store) -> Host {
        let cfg = crate::host::Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.join("herdr.sock")),
            replica: dir.join("replica.db"),
            data_dir: dir.to_path_buf(),
            repos: Vec::new(),
            checkouts: Default::default(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let spool = dir.join("spool.jsonl");
        let client = crate::client::Client::new("http://127.0.0.1:1", "t".into(), spool);
        Host::new(cfg, client, store)
    }

    fn store(dir: &Path) -> crate::store::Store {
        crate::store::Store::open(&dir.join("replica.db")).unwrap()
    }

    /// With the hub away, or its log read anew, the replica may lack the person's last word:
    /// nothing goes and nothing ends until the host follows the hub again.
    #[tokio::test]
    async fn nothing_goes_while_the_host_does_not_follow_the_hub() {
        let _line = since::fleet_comes_later();
        for answered in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let dir = d.path().canonicalize().unwrap();
            // Gone already, so that no proof is asked: only the record of it is left to do.
            let tree = Tree {
                path: dir.join("a").display().to_string(),
                real: dir.join("a").display().to_string(),
                repo: "/co".into(),
                made: Utc::now(),
                tip: "a".into(),
                script: None,
            };
            let raised = Raised::new(crate::event::new_id(), 1);
            let store = store(&dir);
            if answered {
                let by = |kind, id: &str| crate::event::Actor {
                    kind,
                    id: id.into(),
                };
                use crate::event::{ActorKind, AskAnswered, Envelope};
                let ask = Known::AskRaised(card(&About::Start, "h", std::slice::from_ref(&tree)));
                let mut ask = Envelope::new(by(ActorKind::Host, "host:h"), "p", ask);
                ask.id = raised.id.clone();
                let yes = Known::AskAnswered(AskAnswered {
                    said: None,
                    answer: raised.delete.clone(),
                    approve: false,
                    approves: None,
                    msg: "m".into(),
                    avoidable: None,
                    rule: None,
                    why: None,
                });
                let yes = Envelope::new(by(ActorKind::Human, "human:op"), "p", yes).re(&raised.id);
                store.append(&ask.into_event()).unwrap();
                store.append(&yes.into_event()).unwrap();
            }
            let host = host(&dir, store);
            let deleting = Card::Deleting {
                card: raised,
                left: vec![tree],
                judged: Default::default(),
            };
            About::Start.write(&dir, &deleting).unwrap();
            host.pretend_hub(false);
            pass(&host, true).await.unwrap();
            assert_eq!(About::Start.read(&dir), Ok(Some(deleting)));
            host.pretend_hub(true);
            pass(&host, true).await.unwrap();
            let after = About::Start.read(&dir).unwrap().unwrap();
            match answered {
                true => assert!(matches!(after, Card::Done { .. }), "{after:?}"),
                false => assert!(matches!(after, Card::Withdrawn { .. }), "{after:?}"),
            }
        }
    }

    /// The file is there before the card is sent, and what was not sent goes out again under the
    /// same id; a file nobody can read sends nothing.
    #[tokio::test]
    async fn the_card_is_sent_once_under_the_id_in_the_file() {
        let _line = since::fleet_comes_later();
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let host = host(dir, store(dir));
        let cards = || {
            let view = host.view().unwrap();
            view.state.asks.keys().cloned().collect::<Vec<_>>()
        };
        std::fs::write(old_trees::file(dir), "{").unwrap();
        assert!(pass(&host, true).await.is_err());
        assert!(cards().is_empty());
        let said = findings(&State::default(), "h", dir);
        assert!(said[0].detail.contains("old-trees.json"), "{said:?}");

        let trees = vec![Tree {
            path: "/w/a".into(),
            real: "/w/a".into(),
            repo: "/co".into(),
            made: Utc::now(),
            tip: "a".into(),
            script: None,
        }];
        let raised = Raised::new(crate::event::new_id(), 1);
        let id = raised.id.clone();
        let asked = Card::Asked {
            card: raised,
            trees,
            sent: false,
        };
        About::Start.write(dir, &asked).unwrap();
        for _ in 0..2 {
            pass(&host, true).await.unwrap();
            assert_eq!(cards(), std::slice::from_ref(&id));
        }
        let Ok(Some(Card::Asked { sent: true, .. })) = About::Start.read(dir) else {
            panic!("the file does not say it was sent")
        };
        let asks = host.view().unwrap();
        assert!(asks.state.asks[&id].ask().no_stall());
    }

    /// The list names the project otherwise since then: the card goes out, and is found again,
    /// under the name it was made with.
    #[tokio::test]
    async fn a_delete_is_found_on_the_card_of_a_project_that_got_its_name_since() {
        use crate::event::{Actor, ActorKind, AskAnswered, Envelope};
        let _line = since::fleet_was_first();
        let w = World::new(&["a"]);
        let co = w.root.join("co");
        let time = Utc::now() + HOUR;
        let (folder, named) = projects::tests::project(&co, "acme/shop", When::Later { time });
        let about = About::Project {
            folder: folder.clone(),
            name: "shop".into(),
        };
        let file = w.root.join("repos-since.json");
        let list = std::collections::BTreeMap::from([(folder, named)]);
        std::fs::write(&file, serde_json::to_string(&list).unwrap()).unwrap();
        let _list = projects::tests::pretend_file(file);
        // Gone already, so that no proof is asked.
        let tree = Tree {
            path: w.path("gone"),
            real: w.path("gone"),
            repo: co.display().to_string(),
            made: Utc::now(),
            tip: "a".into(),
            script: None,
        };
        let raised = Raised::new(crate::event::new_id(), 1);
        let (id, answer) = (raised.id.clone(), raised.delete.clone());
        let asked = Card::Asked {
            card: raised,
            trees: vec![tree],
            sent: false,
        };
        about.write(&w.root, &asked).unwrap();
        let host = host(&w.root, store(&w.root));
        host.pretend_hub(true);
        pass(&host, true).await.unwrap();
        let cause = host.view().unwrap().state.asks[&id].ask().cause.clone();
        assert_eq!(cause.as_deref(), Some("ownerless@h/shop/before-fleet"));
        let by = Actor {
            kind: ActorKind::Human,
            id: "human:op".into(),
        };
        let yes = Known::AskAnswered(AskAnswered {
            said: None,
            answer,
            approve: false,
            approves: None,
            msg: "m".into(),
            avoidable: None,
            rule: None,
            why: None,
        });
        let yes = Envelope::new(by, "p", yes).re(&id);
        store(&w.root).append(&yes.into_event()).unwrap();
        pass(&host, true).await.unwrap();
        let done = about.read(&w.root).unwrap().unwrap();
        assert!(matches!(done, Card::Done { .. }), "{done:?}");
        assert_eq!(done.judged().unwrap().gone, [w.path("gone")]);
        assert_eq!(about.as_raised(&w.root), Ok(about.clone()), "the name");
    }

    /// Two instances share the list and the cards' folder. One card's file cannot be read.
    #[tokio::test]
    async fn a_card_nobody_can_read_stops_its_project_alone_and_one_instance_follows_a_card() {
        let _line = since::fleet_was_first();
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let time = Utc::now() + HOUR;
        let list = ["a", "b"].map(|name| {
            std::fs::create_dir_all(root.join(name).join(".git")).unwrap();
            let when = When::Later { time };
            projects::tests::project(&root.join(name), &format!("acme/{name}"), when)
        });
        let abouts = list.clone().map(|(folder, p)| About::Project {
            folder,
            name: p.name,
        });
        let file = root.join("repos-since.json");
        let list = std::collections::BTreeMap::from(list);
        std::fs::write(&file, serde_json::to_string(&list).unwrap()).unwrap();
        let _list = projects::tests::pretend_file(file);
        let dirs = ["one", "two"].map(|n| root.join(n));
        for dir in &dirs {
            std::fs::create_dir(dir).unwrap();
        }
        let raised = Raised::new(crate::event::new_id(), 0);
        let id = raised.id.clone();
        let asked = Card::Asked {
            card: raised,
            trees: vec![],
            sent: false,
        };
        for about in &abouts {
            about.write(&dirs[0], &asked).unwrap();
        }
        let torn = abouts[0].file(&dirs[0]);
        std::fs::write(&torn, "{").unwrap();
        for (dir, sent) in [(&dirs[1], 0), (&dirs[0], 1)] {
            let host = host(dir, store(dir));
            assert!(
                pass(&host, true)
                    .await
                    .unwrap_err()
                    .contains("cannot be read")
            );
            assert_eq!(host.view().unwrap().state.asks.len(), sent);
        }
        let Ok(Some(Card::Asked { sent, card, .. })) = abouts[1].read(&dirs[0]) else {
            panic!("the other project's card")
        };
        assert!(sent && card.id == id);
        let said = findings(&State::default(), "h", &dirs[0]);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].detail.contains("from before acme/a was connected"));
    }
}
