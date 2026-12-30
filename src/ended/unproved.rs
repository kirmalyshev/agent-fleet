//! The sessions of a coordinator whose end is not proved (#2409). No second coordinator is
//! started while one of them may still hold its conversation: the gates of `crate::seat` ask
//! here. An entry goes only on the program's word, [`ask`], or on a person's.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{Answer, Held, ask, detaching, lineage};

const FILE: &str = "unproved-coordinators.json";
const LOCK: &str = "unproved-coordinators.lock";

/// The start command, where nothing proved that the old session ended: one that runs in the
/// background would be a second coordinator beside the new one.
pub(crate) const LOOK_FIRST: &str = "look first with: claude agents; end what is left of the old \
    coordinator; only then start it with: agent-fleet coordinator claude";

/// The command by which a person takes a record off that can never be read again.
pub(crate) const FORGET: &str = "agent-fleet coordinator forget";

#[derive(Default, Serialize, Deserialize)]
struct List {
    sessions: Vec<Entry>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    held: Held,
    /// Noted by the host's look, not left by a rotation or a move: records that cannot be read,
    /// as a later program may write them, refuse no start on its account. Absent: the strict
    /// kind, and [`add`] sets it so for good.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    seen: bool,
}

pub(crate) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

fn read(data_dir: &Path) -> Result<List> {
    let file = path(data_dir);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(List::default()),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    serde_json::from_str(&text).with_context(|| format!("read {}", file.display()))
}

/// Whole, for the owner only; no file where the list is empty.
fn write(data_dir: &Path, list: &List) -> Result<()> {
    let file = path(data_dir);
    if list.sessions.is_empty() {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("remove {}", file.display()))
            }
            _ => Ok(()),
        };
    }
    crate::files::write_private(data_dir, FILE, &serde_json::to_vec(list)?)
        .with_context(|| format!("write {}", file.display()))?;
    Ok(())
}

fn same(a: &Held, b: &Held) -> bool {
    (a.pid, a.started, &a.session) == (b.pid, b.started, &b.session)
}

/// Written only where `what` changed it.
fn change(data_dir: &Path, what: impl FnOnce(&mut Vec<Entry>)) -> Result<()> {
    let _held = crate::lock::lock_blocking(&data_dir.join(LOCK))?;
    let mut list = read(data_dir)?;
    let before = list.sessions.clone();
    what(&mut list.sessions);
    match list.sessions == before {
        true => Ok(()),
        false => write(data_dir, &list),
    }
}

/// What a look at the coordinator's pane found: `now` is noted, and what ended goes. A note of
/// the same process is replaced only where its session runs nowhere else: after a left arrow one
/// process holds a new conversation while the old one goes on in the background.
///
/// A look that is not done by `until` changes nothing.
pub(crate) fn seen(data_dir: &Path, now: Option<&Held>, until: Instant) -> Result<()> {
    if now.is_none() && !path(data_dir).exists() {
        return Ok(());
    }
    let mut late = false;
    change(data_dir, |list| {
        let before = list.clone();
        list.retain(|e| {
            let h = &e.held;
            let answer = ask(h, false);
            let replaced = now.is_some_and(|n| {
                (n.pid, n.started) == (h.pid, h.started) && n.session != h.session
            });
            // A seen one that cannot be told and whose process left refuses nothing: it goes,
            // or one would pile up with every start.
            let stale = e.seen
                && matches!(answer, Answer::Unknown(_))
                && crate::platform::started_exact(h.pid) != Some(h.started);
            answer != Answer::Ended && !(replaced && in_its_pane(&answer)) && !stale
        });
        if let Some(now) = now
            && !list.iter().any(|e| same(&e.held, now))
        {
            list.push(Entry {
                held: now.clone(),
                seen: true,
            });
        }
        late = Instant::now() > until;
        if late {
            *list = before;
        }
    })?;
    if late {
        bail!("the look took too long; the list is as it was");
    }
    Ok(())
}

/// Kept before anything that could leave the end of `held` unproved. A list that cannot be read
/// is not written over.
pub(crate) fn add(data_dir: &Path, held: &Held) -> Result<()> {
    change(data_dir, |list| {
        match list.iter_mut().find(|e| same(&e.held, held)) {
            Some(e) => e.seen = false,
            None => list.push(Entry {
                held: held.clone(),
                seen: false,
            }),
        }
    })
}

/// For the writer of an entry, after its own proof that `held` ended.
pub(crate) fn remove(data_dir: &Path, held: &Held) -> Result<()> {
    change(data_dir, |list| list.retain(|e| !same(&e.held, held)))
}

/// Whether `held` is in its own pane and nowhere else: the coordinator as it sits, of which the
/// list has nothing to say.
fn in_its_pane(answer: &Answer) -> bool {
    matches!(answer, Answer::Still { pane: true, elsewhere } if elsewhere.is_empty())
}

/// Why no coordinator may be started, `None` where nothing stands in the way. What ended is
/// taken off; what sits in its own pane stays and says nothing.
pub(crate) fn refusal(data_dir: &Path) -> Option<String> {
    blocks_but(data_dir, |_| false).map(|what| no_start(&what))
}

/// [`refusal`] for a rotation of the session `ours` in the pane: a note of that session or of its
/// lineage is what the rotation ends itself. Any other one stays in its way, or it would end the
/// coordinator and then be refused its successor, with nobody left in charge.
pub(crate) fn refusal_beside(data_dir: &Path, ours: Option<&Held>) -> Option<String> {
    blocks_beside(data_dir, ours).map(|what| no_start(&what))
}

/// What [`refusal_beside`] refuses for, with the command that ends it, for a caller where a
/// coordinator sits and stays: the words of a start would tell the person to start one.
pub(crate) fn blocks_beside(data_dir: &Path, ours: Option<&Held>) -> Option<String> {
    blocks_but(data_dir, |noted| {
        ours.is_some_and(|ours| one_lineage(noted, ours))
    })
}

fn no_start(what: &str) -> String {
    format!(
        "no second coordinator is started: {what}; {LOOK_FIRST}. A record that stays wrong is \
         taken off by a person, in their own terminal: {FORGET}"
    )
}

fn one_lineage(a: &Held, b: &Held) -> bool {
    if a.folder != b.folder {
        return false;
    }
    let records = detaching(a).and_then(|d| (d.records)(&a.folder));
    a.session == b.session
        || records.is_ok_and(|r| {
            lineage(&a.session, &r).contains(&b.session)
                || lineage(&b.session, &r).contains(&a.session)
        })
}

fn blocks_but(data_dir: &Path, passes: impl Fn(&Held) -> bool) -> Option<String> {
    let found = look(data_dir, passes);
    if !found.unread.is_empty() {
        eprintln!(
            "agent-fleet: whether an earlier coordinator runs is not known: {}; it was only seen \
             at work, so a start goes on",
            found.unread.join("; ")
        );
    }
    let blocked = found.blocked;
    (!blocked.is_empty()).then(|| blocked.join("; "))
}

/// What of the list cannot be told and refuses no start: a note the host's look took.
pub(crate) fn unread(data_dir: &Path) -> Option<String> {
    let unread = look(data_dir, |_| false).unread;
    (!unread.is_empty()).then(|| unread.join("; "))
}

#[derive(Default)]
struct Found {
    blocked: Vec<String>,
    unread: Vec<String>,
}

/// Asks about every entry and takes off what ended.
fn look(data_dir: &Path, passes: impl Fn(&Held) -> bool) -> Found {
    let mut found = Found::default();
    if !path(data_dir).exists() {
        return found;
    }
    let looked = change(data_dir, |list| {
        list.retain(|e| {
            let answer = ask(&e.held, false);
            match &answer {
                Answer::Ended => return false,
                a if in_its_pane(a) || passes(&e.held) => {}
                Answer::Unknown(why) if e.seen => found.unread.push(why.clone()),
                a => found.blocked.push(says(&e.held, a)),
            }
            true
        })
    });
    if let Err(e) = looked {
        found.blocked.push(format!(
            "the record of an earlier coordinator cannot be read or written: {e:#}"
        ));
    }
    found
}

/// What holds one entry's conversation, and the command that ends it.
fn says(held: &Held, answer: &Answer) -> String {
    match answer {
        Answer::Still { elsewhere, .. } if !elsewhere.is_empty() => {
            let what = match elsewhere.iter().all(|o| o.stranger) {
                true => "a program the earlier coordinator started still runs",
                false => "the conversation of an earlier coordinator still runs",
            };
            let stop = detaching(held).map(|d| d.stop);
            let ends: Vec<String> = elsewhere
                .iter()
                .map(|o| match (&stop, &o.live.job) {
                    (Ok(stop), Some(job)) => format!("`{} {stop} {job}`", held.kind),
                    // No command of its program takes it: its process is named.
                    _ => format!("closing process {}", o.live.pid),
                })
                .collect();
            format!("{what}: end it with {}", ends.join(", "))
        }
        Answer::Unknown(why) => format!("whether an earlier coordinator runs is not known: {why}"),
        _ => "an earlier coordinator still runs".to_string(),
    }
}

/// A person's word that nothing of the list runs. Answers how many entries went; an unreadable
/// file goes too.
pub(crate) fn forget(data_dir: &Path) -> Result<usize> {
    let _held = crate::lock::lock_blocking(&data_dir.join(LOCK))?;
    let n = read(data_dir).map_or(1, |l| l.sessions.len());
    write(data_dir, &List::default())?;
    Ok(n)
}
