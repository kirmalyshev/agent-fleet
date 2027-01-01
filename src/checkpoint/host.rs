//! A host's saved state (#3019): what `Host::view` starts from, and the fold the new program makes
//! of it while the old host still serves (`host --check`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{File, Folded, PAGE, load, restore, save, sweep_parts, this_build};
use crate::event::{AgentState, Body, Event, Known};
use crate::state::State;
use crate::store::{Standing, Store};

/// The most events a host keeps beside the state. Its scans dedupe over an episode, a report's
/// life or `orphanpr::RETELL` and this fleet's mail is hundreds of events a day, so the tail still
/// reaches weeks back, while a hard cap is what bounds the host's RSS (#228).
pub(crate) const EVENTS_MAX: usize = if cfg!(test) { 64 } else { 32_768 };

/// What a host's loops read beside the state.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Kept {
    /// The share of the log their dedupe scans read (`dedupe_worthy`), in arrival order: the last
    /// `EVENTS_MAX`.
    pub(crate) events: Vec<Event>,
    /// The ids of the blockers the log resolved.
    pub(crate) resolved: BTreeSet<String>,
    /// The ids of the refusals known when the fold began, in the order of their file.
    pub(crate) refused: Vec<String>,
}

impl Kept {
    pub(crate) fn apply(&mut self, e: &Event) {
        note(e, &mut self.events, |id| {
            self.resolved.insert(id);
        });
    }

    /// Refuses a page with an event the hub refused before the fold began: its row came in late
    /// (`publish` writes it last), and the host drops it. One the hub accepted since is no such.
    pub(super) fn hold_no_refused(&self, store: &Store, page: &[Event]) -> Result<()> {
        for e in page.iter().filter(|e| self.refused.contains(&e.id)) {
            ensure!(
                store.standing_of(&e.id)? == Some(Standing::Accepted),
                "a refused event has just come in"
            );
        }
        Ok(())
    }

    /// After each page, not at each event: it moves them all.
    pub(super) fn trim(&mut self) {
        trim(&mut self.events);
    }
}

/// What a host keeps of `e` beside the state: the one rule for a running host's view and for the
/// log read ahead.
pub(crate) fn note(e: &Event, events: &mut Vec<Event>, resolved: impl FnOnce(String)) {
    if let (Body::Known(Known::BlockerResolved(_)), Some(re)) = (&e.body, &e.re) {
        resolved(re.clone());
    }
    if dedupe_worthy(e) {
        events.push(e.clone());
    }
}

/// Keeps the last `EVENTS_MAX`.
pub(crate) fn trim(events: &mut Vec<Event>) {
    events.drain(..events.len().saturating_sub(EVENTS_MAX));
}

/// What the dedupe scans keep from the log: `msg.sent` and `msg.delivered`
/// (`unsent`, `stuck`'s escalation index), `agent.renamed` (`adopt::serve`), `agent.up` /
/// `agent.state` sightings of `working` (`reached_working`), `agent.signal` `prompt`
/// (`Host::took_turn`) and `turn_end` (`stuck::account_resumes`). The rest, health, usage and
/// other signals, is the bulk of the log and none of the scans'.
pub(crate) fn dedupe_worthy(e: &Event) -> bool {
    match &e.body {
        Body::Known(Known::MsgSent(_) | Known::MsgDelivered(_) | Known::AgentRenamed(_)) => true,
        Body::Known(Known::AgentState(d)) => d.state == AgentState::Working,
        Body::Known(Known::AgentUp(u)) => u.state == AgentState::Working,
        Body::Known(Known::AgentSeen(u)) => u.state == AgentState::Working,
        // A program's own `prompt` proves a ring started its turn (#349).
        Body::Known(Known::AgentSignal(d)) => matches!(d.signal.as_str(), "prompt" | "turn_end"),
        _ => false,
    }
}

/// Room a save wants over the floor: the file and its part, each some 20 MB on a log of 1.4
/// million events.
const ROOM: usize = 100_000_000;

/// Whether the disk of `file` is under the fleet's floor: a file that only saves time is not
/// written then.
pub(super) fn short_of_disk(file: &Path) -> bool {
    let dir = file.parent().unwrap_or(file);
    crate::files::short_of_disk(crate::sweep::real_fs, dir, ROOM)
}

/// The saved state's file of the replica in `store`.
pub(crate) fn file_of(store: &Store) -> Option<PathBuf> {
    store
        .path()
        .map(|p| p.with_extension(File::Host.extension()))
}

/// The state this very build saved of the log in `store`, and what goes with it. The error says
/// why there is none; the whole log is folded then.
pub(crate) fn saved(store: &Store) -> Result<(State, Kept)> {
    let file = file_of(store).context("no saved state")?;
    let f = load(&file, store, this_build)?;
    let kept = f.kept.context("the saved state is no host's")?;
    Ok((f.state, kept))
}

/// Saves what a host folded, up to its last event at `seq`.
pub(crate) fn keep(file: &Path, seq: i64, state: State, mut kept: Kept) -> Result<()> {
    ensure!(!short_of_disk(file), "the disk is short");
    kept.trim();
    let f = Folded {
        last: state.last.clone(),
        state,
        book: None,
        kept: Some(kept),
    };
    save(file, seq, this_build, &f)
}

/// Removes what a killed save of the replica at `db` left.
pub(crate) fn sweep(db: &Path) {
    sweep_parts(&db.with_extension(File::Host.extension()));
}

/// `host --check`: folds the replica at `db` and saves the state beside it, for this build's own
/// start. Only reads the log, which a host may write meanwhile; `refused` are the ids of the
/// refusals known now. How many events the log holds. Fewer than a page after the last saved state
/// are not worth a new one.
pub(crate) fn ahead(db: &Path, refused: Vec<String>) -> Result<u64> {
    ahead_by(db, refused, PAGE)
}

fn ahead_by(db: &Path, refused: Vec<String>, page: usize) -> Result<u64> {
    ensure!(
        !short_of_disk(db),
        "the disk is short: no state would be saved"
    );
    let store = Store::open_replica_readonly(db)?;
    let mut empty = Folded::new(File::Host);
    empty.kept = Some(Kept {
        refused,
        ..Kept::default()
    });
    let read = restore(&store, empty, File::Host, this_build, page)?;
    // A save that failed only said so.
    let kept = saved(&store).ok().and_then(|(state, _)| state.last);
    ensure!(
        reaches(&store, kept.as_deref(), read.last.as_deref(), page)?,
        "the state could not be saved"
    );
    store.len()
}

/// Whether fewer than `page` events are missing in a state saved at `kept` to the one at `last`,
/// so that `restore` saved no newer one. Counted in events, as there: the log's row numbers have
/// gaps.
fn reaches(store: &Store, kept: Option<&str>, last: Option<&str>, page: usize) -> Result<bool> {
    if kept == last {
        return Ok(true);
    }
    let rest = store.after(kept, page - 1)?;
    Ok(rest.iter().any(|e| Some(e.id.as_str()) == last))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;

    fn ev(n: u64, ty: &str, data: Value) -> Event {
        let ts = chrono::DateTime::from_timestamp_millis(1_760_000_000_000 + n as i64).unwrap();
        serde_json::from_value(json!({
            "id": ulid::Ulid::from_parts(ts.timestamp_millis() as u64, 1).to_string(),
            "v": 1, "ts": ts, "actor": { "kind": "host", "id": "host:h" }, "project": "p",
            "type": ty, "data": data,
        }))
        .unwrap()
    }

    fn tell(n: u64) -> Event {
        let data = json!({ "to": "agent:h/s/a", "kind": "FYI", "ref": "x", "text": "secret" });
        ev(n, "msg.sent", data)
    }

    fn refused() -> Standing {
        Standing::Refused {
            status: 409,
            why: "no".into(),
        }
    }

    /// A replica of 100 tells and a resolved blocker.
    fn replica(dir: &Path) -> (PathBuf, Store) {
        let db = dir.join("replica.db");
        let store = Store::open(&db).unwrap();
        for n in 0..100 {
            store.append(&tell(n)).unwrap();
        }
        let mut done = ev(100, "blocker.resolved", json!({}));
        done.re = Some("b1".into());
        store.append(&done).unwrap();
        (db, store)
    }

    fn whole(store: &Store, refused: &[String]) -> (State, Kept) {
        let all = store.all().unwrap();
        let mut kept = Kept {
            refused: refused.to_vec(),
            ..Kept::default()
        };
        all.iter().for_each(|e| kept.apply(e));
        kept.trim();
        let mut state = State::fold(&all);
        state.stages_off = !crate::writers::STAGES_ON;
        (state, kept)
    }

    /// The saved state, gone on with the rest of the log as `Host::view` does.
    fn gone_on(store: &Store) -> (State, Kept) {
        let (mut state, mut kept) = saved(store).unwrap();
        let rest = store.after(state.last.as_deref(), PAGE).unwrap();
        for e in &rest {
            state.apply(e);
            kept.apply(e);
        }
        kept.trim();
        (state, kept)
    }

    #[test]
    fn what_is_read_ahead_and_the_rest_are_the_whole_log_also_with_refused_rows() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = replica(dir.path());
        // Refused before the fold: marked, so never read.
        let before = tell(101);
        store.append_local(&before).unwrap();
        store.advance(&before.id, refused()).unwrap();
        let known = vec![before.id.clone()];
        assert_eq!(
            ahead_by(&db, known.clone(), 1).unwrap(),
            store.len().unwrap()
        );
        let (state, kept) = saved(&store).unwrap();
        assert_eq!((state, kept.clone()), whole(&store, &known));
        assert_eq!(kept.events.len(), EVENTS_MAX);
        assert!(kept.resolved.contains("b1"));

        // The tail: rows as usual, a refused one, and one this build does not know.
        let late = tell(103);
        store.append(&tell(102)).unwrap();
        store.append_local(&late).unwrap();
        store.advance(&late.id, refused()).unwrap();
        store.append(&ev(104, "no.such", json!({}))).unwrap();
        store.append(&tell(105)).unwrap();
        let (state, kept) = gone_on(&store);
        assert!(!state.msgs().contains_key(&late.id) && state.unknown == 1);
        assert_eq!((state, kept), whole(&store, &known));

        // Read ahead once more: from the saved state, with the unknown one in it.
        ahead_by(&db, known.clone(), 1).unwrap();
        assert_eq!(saved(&store).unwrap(), whole(&store, &known));
        // Another list of refusals: nothing of the saved state is trusted.
        let more = vec![before.id, late.id];
        ahead_by(&db, more.clone(), 1).unwrap();
        assert_eq!(saved(&store).unwrap(), whole(&store, &more));
    }

    #[test]
    fn a_refused_row_that_is_not_marked_yet_is_never_saved() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = replica(dir.path());
        let late = tell(101);
        store.append_local(&late).unwrap();
        let said = ahead_by(&db, vec![late.id.clone()], 1)
            .unwrap_err()
            .to_string();
        assert!(said.contains("refused event"), "{said}");
        let (before, _) = saved(&store).unwrap();
        assert!(!before.msgs().contains_key(&late.id), "up to it only");
        // The hub has it after all.
        store.advance(&late.id, Standing::Accepted).unwrap();
        ahead_by(&db, vec![late.id.clone()], 1).unwrap();
        assert!(saved(&store).unwrap().0.msgs().contains_key(&late.id));
    }

    #[test]
    fn a_file_of_another_build_or_log_or_half_of_one_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = replica(dir.path());
        assert!(saved(&store).unwrap_err().to_string().contains("no saved"));
        ahead_by(&db, Vec::new(), 1).unwrap();
        let file = file_of(&store).unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "it holds texts of tells");

        let other = tempfile::tempdir().unwrap();
        let another = Store::open(&other.path().join("replica.db")).unwrap();
        another.append(&tell(7)).unwrap();
        std::fs::copy(&file, file_of(&another).unwrap()).unwrap();
        let why = saved(&another).unwrap_err().to_string();
        assert!(why.contains("another log"), "{why}");

        let json = std::fs::read(&file).unwrap();
        std::fs::write(&file, &json[..json.len() / 2]).unwrap();
        let why = saved(&store).unwrap_err().to_string();
        assert!(why.contains("cannot be read"), "{why}");
        // A log this short is read at the start itself: no file, and no fault.
        std::fs::remove_file(&file).unwrap();
        ahead(&db, Vec::new()).unwrap();
        assert!(!file.exists());
        // The next one read ahead puts a good one there.
        ahead_by(&db, Vec::new(), 1).unwrap();
        assert_eq!(saved(&store).unwrap(), whole(&store, &[]));

        let mut v: Value = serde_json::from_slice(&json).unwrap();
        v["key"]["build"] = json!("another");
        std::fs::write(&file, v.to_string()).unwrap();
        let why = saved(&store).unwrap_err().to_string();
        assert!(why.contains("another build"), "{why}");
    }

    /// Two of three row numbers are of no event, as rows that were taken out leave them.
    fn with_gaps(db: &Path) {
        let c = rusqlite::Connection::open(db).unwrap();
        c.execute("UPDATE events SET seq = -3 * seq", []).unwrap();
        c.execute("UPDATE events SET seq = -seq", []).unwrap();
    }

    #[test]
    fn a_rest_under_a_page_is_no_fault_however_far_its_row_numbers_go() {
        const P: usize = 10;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("replica.db");
        let store = Store::open(&db).unwrap();
        // The last save of a long fold, and all but one event of a page after it.
        let saved_at = super::super::SAVE_EVERY * P;
        for n in 0..saved_at + P - 1 {
            store.append(&tell(n as u64)).unwrap();
        }
        with_gaps(&db);
        ahead_by(&db, Vec::new(), P).unwrap();
        let last = saved(&store).unwrap().0.last;
        assert_eq!(last, Some(tell(saved_at as u64 - 1).id));
        assert_eq!(gone_on(&store), whole(&store, &[]));
    }

    #[test]
    fn a_state_reaches_the_end_with_fewer_events_than_a_page_missing() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("replica.db");
        let store = Store::open(&db).unwrap();
        let ids: Vec<_> = (0..12).map(tell).map(|e| e.id).collect();
        for n in 0..12 {
            store.append(&tell(n)).unwrap();
        }
        with_gaps(&db);
        let good = |kept: Option<usize>, last: usize| {
            let kept = kept.map(|n| ids[n].as_str());
            reaches(&store, kept, Some(&ids[last]), 5).unwrap()
        };
        // Four events after the saved one, five, and none.
        assert_eq!([good(Some(2), 6), good(Some(2), 7)], [true, false]);
        assert!(good(Some(6), 6));
        // No saved state: a log of four events, and of five.
        assert_eq!([good(None, 3), good(None, 4)], [true, false]);
        // What came in since the end was read counts for nothing.
        assert!(good(Some(0), 4));
        assert!(reaches(&store, None, None, 5).unwrap(), "an empty log");
    }

    #[test]
    fn a_state_that_could_not_be_saved_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = replica(dir.path());
        std::fs::create_dir(file_of(&store).unwrap()).unwrap();
        let why = ahead_by(&db, Vec::new(), 1).unwrap_err().to_string();
        assert!(why.contains("could not be saved"), "{why}");
        let left = std::fs::read_dir(dir.path()).unwrap().flatten();
        let left: Vec<_> = left.map(|e| e.file_name()).collect();
        assert!(
            !left.iter().any(|n| n.to_string_lossy().ends_with(".part")),
            "{left:?}"
        );
    }

    #[test]
    fn what_a_killed_save_left_is_removed_and_a_running_ones_stays() {
        let dir = tempfile::tempdir().unwrap();
        let mut ended = std::process::Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        let part = |pid: u32| {
            dir.path()
                .join(format!(".replica.state.json.{pid}.x1.part"))
        };
        let (dead, ours) = (part(ended.id()), part(std::process::id()));
        let other = dir.path().join(".hub.state.json.1.x1.part");
        for f in [&dead, &ours, &other] {
            std::fs::write(f, "x").unwrap();
        }
        sweep(&dir.path().join("replica.db"));
        assert!(!dead.exists() && ours.exists() && other.exists());
    }

    /// The old host writes on, also in the middle of a write, while the log is read ahead.
    #[test]
    fn the_old_host_writes_while_the_log_is_read_ahead() {
        let dir = tempfile::tempdir().unwrap();
        let (db, store) = replica(dir.path());
        let open = rusqlite::Connection::open(&db).unwrap();
        open.execute_batch("BEGIN IMMEDIATE").unwrap();
        ahead_by(&db, Vec::new(), 1).unwrap();
        open.execute_batch("COMMIT").unwrap();

        let stop = std::sync::atomic::AtomicBool::new(false);
        let wrote = std::thread::scope(|s| {
            let writer = s.spawn(|| {
                let own = Store::open(&db).unwrap();
                let mut n = 200;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) || n < 210 {
                    assert!(own.append(&tell(n)).unwrap());
                    n += 1;
                    // Slower than the fold, as a host is: it reads to the end of the log.
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                n
            });
            for _ in 0..3 {
                ahead_by(&db, Vec::new(), 100).unwrap();
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            writer.join().unwrap()
        });
        assert!(wrote >= 210);
        assert_eq!(gone_on(&store), whole(&store, &[]));
    }
}
