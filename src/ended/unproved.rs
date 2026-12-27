//! The sessions of a coordinator whose end is not proved (#2409). No second coordinator is
//! started while one of them may still hold its conversation: the gates of `crate::seat` ask
//! here. An entry goes only on the program's word, [`ask`], or on a person's.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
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
    sessions: Vec<Held>,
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

fn change(data_dir: &Path, what: impl FnOnce(&mut Vec<Held>)) -> Result<()> {
    let _held = crate::lock::lock_blocking(&data_dir.join(LOCK))?;
    let mut list = read(data_dir)?;
    what(&mut list.sessions);
    write(data_dir, &list)
}

/// Kept before anything that could leave the end of `held` unproved. A list that cannot be read
/// is not written over.
pub(crate) fn add(data_dir: &Path, held: &Held) -> Result<()> {
    change(data_dir, |list| {
        if !list.iter().any(|h| same(h, held)) {
            list.push(held.clone());
        }
    })
}

/// For the writer of an entry, after its own proof that `held` ended.
pub(crate) fn remove(data_dir: &Path, held: &Held) -> Result<()> {
    change(data_dir, |list| list.retain(|h| !same(h, held)))
}

/// Whether `held` is in its own pane and nowhere else: the coordinator as it sits, of which the
/// list has nothing to say.
fn in_its_pane(answer: &Answer) -> bool {
    matches!(answer, Answer::Still { pane: true, elsewhere } if elsewhere.is_empty())
}

/// Why no coordinator may be started, `None` where nothing stands in the way. What ended is
/// taken off; what sits in its own pane stays and says nothing.
pub(crate) fn refusal(data_dir: &Path) -> Option<String> {
    refusal_but(data_dir, |_| false)
}

/// [`refusal`] for a rotation of the session `ours` in the pane: a note of that session or of its
/// lineage is what the rotation ends itself. Any other one stays in its way, or it would end the
/// coordinator and then be refused its successor, with nobody left in charge.
pub(crate) fn refusal_beside(data_dir: &Path, ours: Option<&Held>) -> Option<String> {
    refusal_but(data_dir, |noted| {
        ours.is_some_and(|ours| one_lineage(noted, ours))
    })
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

fn refusal_but(data_dir: &Path, passes: impl Fn(&Held) -> bool) -> Option<String> {
    if !path(data_dir).exists() {
        return None;
    }
    let mut blocked = Vec::new();
    let looked = change(data_dir, |list| {
        list.retain(|h| {
            let answer = ask(h, false);
            match &answer {
                Answer::Ended => return false,
                a if in_its_pane(a) || passes(h) => {}
                a => blocked.push(says(h, a)),
            }
            true
        })
    });
    if let Err(e) = looked {
        blocked.push(format!(
            "the record of an earlier coordinator cannot be read or written: {e:#}"
        ));
    }
    (!blocked.is_empty()).then(|| {
        format!(
            "no second coordinator is started: {}; {LOOK_FIRST}. A record that stays wrong is \
             taken off by a person, in their own terminal: {FORGET}",
            blocked.join("; ")
        )
    })
}

/// What holds one entry's conversation, and the command that ends it.
fn says(held: &Held, answer: &Answer) -> String {
    match answer {
        Answer::Still { elsewhere, .. } if !elsewhere.is_empty() => {
            let stop = detaching(held).map(|d| d.stop);
            let ends: Vec<String> = elsewhere
                .iter()
                .map(|o| match (&stop, &o.live.job) {
                    (Ok(stop), Some(job)) => format!("`{} {stop} {job}`", held.kind),
                    // No command of its program takes it: its process is named.
                    _ => format!("closing process {}", o.live.pid),
                })
                .collect();
            format!(
                "the conversation of an earlier coordinator still runs: end it with {}",
                ends.join(", ")
            )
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
