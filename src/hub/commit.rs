//! One commit for all that waits (#2649). Under the hub's lock a write is checked, folded and
//! put in the store's list; a thread of its own commits the list with its sync, outside the
//! lock, and only then is it sent to the stream and answered. What arrives during a commit is
//! the next one. A read of the state may run one commit ahead of the log.
//!
//! A commit that fails closes the list: every write is refused until one of the committer's
//! own goes through.

use std::collections::HashSet;
use std::fmt::Arguments;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::{Request, State as AxState};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use tokio::sync::watch;

use super::{Hub, Shared, book, error};
use crate::store::{Deferred, Held, Said, Store};

/// How far the committer got. `done`: every ticket up to it is committed or dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Progress {
    pub(super) done: u64,
    /// Commits that failed since the hub started.
    pub(super) failed: u64,
}

/// What runs before each commit: nothing, or a test's hold or failure. `true`: a commit of
/// waiting writes; `false`: the committer's own try.
pub(super) type Before = Box<dyn Fn(bool) -> Result<()> + Send + Sync>;

/// The wait before the first try, the longest one, and how long the list has to stay open for
/// the next failure to count as a new one.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);
const SETTLED: Duration = Duration::from_secs(60);

/// How long a closed list waits between the committer's tries. A small write can go through
/// where a batch does not: each failure soon after an opening doubles it, so that the state is
/// not read again every second.
#[derive(Default)]
struct Pause {
    last: Duration,
    opened: Option<Instant>,
}

impl Pause {
    fn closed(&mut self, now: Instant) -> Duration {
        let soon = self.opened.is_some_and(|t| now.duration_since(t) < SETTLED);
        self.last = if soon {
            (self.last * 2).min(LONGEST_PAUSE)
        } else {
            FIRST_PAUSE
        };
        self.last
    }
}

pub(super) struct Committer {
    waiting: Arc<Deferred>,
    /// The connection that writes. Held for a commit, never while the hub's lock is waited for.
    writer: Mutex<Store>,
    before: Before,
}

impl Committer {
    /// Commits what waits, after at most `limit` for the first: the newest ticket taken and how
    /// it went. `None` with nothing to commit.
    fn write(&self, limit: Duration) -> Option<(u64, Result<()>)> {
        if self.waiting.batch(limit).is_empty() {
            return None;
        }
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        // Taken again under the writer's lock: `drain` may have committed the first one.
        let batch = self.waiting.batch(Duration::ZERO);
        let through = batch.last()?.0;
        let went = (self.before)(true).and_then(|()| writer.commit(&batch));
        Some((through, went))
    }

    /// Forgets the texts `which` picks, committed and waiting, and says how many. Under the
    /// writer's lock no batch is on its way, so none brings one back.
    pub(super) fn forget_said(&self, which: &Said) -> Result<usize> {
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        // A committed text stays in the list until the hub's lock is taken: counted once.
        let mut gone: HashSet<String> = self.waiting.forget_said(which).into_iter().collect();
        gone.extend(writer.forget_said(which)?);
        Ok(gone.len())
    }

    /// [`Store::clear_wal`] on the connection that writes.
    pub(super) fn clear_wal(&self) -> Result<bool> {
        self.writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear_wal()
    }

    /// A commit of the committer's own, of a value that changes: whether the log takes writes.
    fn probe(&self) -> Result<()> {
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        (self.before)(false)?;
        writer.set_meta("commit.probe", &chrono::Utc::now().to_rfc3339())
    }
}

/// Turns the hub's writes to wait and starts the thread that commits them to the log at `db`.
/// It ends with the hub.
pub(super) fn start(shared: &Shared, db: &Path, before: Before) -> Result<()> {
    let writer = Mutex::new(Store::open(db)?);
    let mut hub = shared.lock().unwrap_or_else(|e| e.into_inner());
    let waiting = hub.store.defer();
    let committer = Arc::new(Committer {
        waiting,
        writer,
        before,
    });
    hub.committer = Some(committer.clone());
    drop(hub);
    let (hub, db) = (Arc::downgrade(shared), db.to_path_buf());
    std::thread::spawn(move || run(&committer, &hub, &db));
    Ok(())
}

/// How often, and how far apart, the log is asked for again after a failed commit before the
/// hub ends: a disk that is full for a moment answers within this.
const READ_TRIES: u32 = 5;
const READ_PAUSE: Duration = Duration::from_millis(2500);

/// The hub cannot go on. A service manager starts it again (exit 75); in a bare pane a person
/// does.
fn end(why: &str) -> ! {
    eprintln!("agent-fleet hub: {why}; ending");
    std::process::exit(75);
}

/// With the committer gone nothing would be committed and every write would wait for ever.
struct EndsWithItsThread;

impl Drop for EndsWithItsThread {
    fn drop(&mut self) {
        if std::thread::panicking() {
            end("the committer failed");
        }
    }
}

fn run(committer: &Committer, hub: &Weak<Mutex<Hub>>, db: &Path) {
    let _ends = EndsWithItsThread;
    let mut pause = Pause::default();
    let mut wait = None;
    loop {
        if committer.waiting.closed_since().is_some() {
            std::thread::sleep(*wait.get_or_insert_with(|| pause.closed(Instant::now())));
            if hub.upgrade().is_none() {
                return;
            }
            if committer.probe().is_ok() {
                committer.waiting.open();
                pause.opened = Some(Instant::now());
                wait = None;
                eprintln!("agent-fleet hub: the log takes writes again");
            }
            continue;
        }
        let went = committer.write(Duration::from_millis(100));
        let Some(shared) = hub.upgrade() else { return };
        let Some((through, went)) = went else {
            continue;
        };
        let read_the_book = {
            let mut hub = shared.lock().unwrap_or_else(|e| e.into_inner());
            match went {
                Ok(()) => {
                    hub.committed(through);
                    false
                }
                Err(e) => hub.commit_failed(&e),
            }
        };
        if read_the_book {
            book::start(&shared, db);
        }
    }
}

impl Hub {
    /// One line on stderr for a write of the hub's own that failed; none while the list is
    /// closed, which was said once and would be met on every pass.
    pub(super) fn complain(&self, line: Arguments) {
        if self.store.closed_since().is_none() {
            eprintln!("agent-fleet hub: {line}");
        }
    }

    /// Sends what is committed up to `through` to the followers and wakes who waits for it.
    fn committed(&mut self, through: u64) {
        let Some(committer) = &self.committer else {
            return;
        };
        for held in committer.waiting.take_through(through) {
            if let Held::Event(e) = held {
                let _ = self.tx.send((e.0.id.clone(), e.1.clone()));
            }
        }
        self.progress.send_modify(|p| p.done = p.done.max(through));
        self.waiters.changed();
    }

    /// The commit rolled back: nothing of it, or of what queued behind it, is in the log, and
    /// nothing of it was sent. What was folded from it goes: the state is read from the log
    /// anew, all under the lock, so that nobody is answered from half of it. That read took
    /// 0.16 s on a log of 1.16 million events; the list stays closed after it, so an outage
    /// costs it once.
    /// Returns whether the decision book is to be read again: not while a reader is at it,
    /// which reads committed rows only and stays right.
    fn commit_failed(&mut self, why: &anyhow::Error) -> bool {
        let Some(committer) = self.committer.clone() else {
            return false;
        };
        committer.waiting.close();
        eprintln!(
            "agent-fleet hub: COMMIT FAILED, the writes that waited are refused, no write is taken until one \
             goes through, and the state is read from the log again: {why:#}"
        );
        let read = || {
            let state = crate::checkpoint::state_of(&self.store)?;
            Ok::<_, anyhow::Error>((state, self.store.len()?))
        };
        let mut tries = 1;
        (self.state, self.events) = loop {
            match read() {
                Ok(read) => break read,
                Err(e) if tries < READ_TRIES => {
                    eprintln!("agent-fleet hub: the log cannot be read yet: {e:#}");
                    tries += 1;
                    std::thread::sleep(READ_PAUSE);
                }
                // Its state holds events no log has: a fresh start is the only honest one.
                Err(e) => end(&format!("the log cannot be read: {e:#}")),
            }
        };
        self.goal_presses.forget_taken();
        let read_the_book = !self.book.being_read();
        self.book.step(book::Step::Again);
        self.board_cache = [None, None, None];
        let last = committer.waiting.last();
        self.progress.send_modify(|p| {
            p.done = last;
            p.failed += 1;
        });
        self.waiters.changed();
        read_the_book
    }

    /// Commits what waits now, with the hub's lock held: before the process is replaced.
    pub(super) fn drain(&mut self) {
        let Some(committer) = self.committer.clone() else {
            return;
        };
        match committer.write(Duration::ZERO) {
            Some((through, Ok(()))) => self.committed(through),
            // No reader is started: the process is about to be replaced.
            Some((_, Err(e))) => {
                self.commit_failed(&e);
            }
            None => {}
        }
    }
}

/// Holds the answer to a write until the commit its decision rests on: that of every write
/// held up to now, a refusal and a duplicate too. A commit that failed meanwhile is a 500,
/// which a client takes as "send it again".
pub(super) async fn committed(AxState(hub): AxState<Shared>, req: Request, next: Next) -> Response {
    if req.method() == Method::GET {
        return next.run(req).await;
    }
    let since = Since::now(&hub);
    let response = next.run(req).await;
    if since.committed(&hub).await {
        response
    } else {
        error(StatusCode::INTERNAL_SERVER_ERROR, NOT_WRITTEN)
    }
}

pub(super) const NOT_WRITTEN: &str = "the hub could not write its log: send it again";

/// Taken before a write, to ask after it whether it is in the log.
pub(super) struct Since {
    progress: watch::Receiver<Progress>,
    failed: u64,
}

impl Since {
    pub(super) fn now(hub: &Shared) -> Self {
        let hub = hub.lock().unwrap_or_else(|e| e.into_inner());
        let progress = hub.progress.subscribe();
        let failed = progress.borrow().failed;
        Self { progress, failed }
    }

    /// Waits for the commit of every write held up to now. `false`: a commit failed meanwhile.
    pub(super) async fn committed(mut self, hub: &Shared) -> bool {
        let mark = {
            let hub = hub.lock().unwrap_or_else(|e| e.into_inner());
            hub.committer.as_ref().map_or(0, |c| c.waiting.last())
        };
        let done = self.progress.wait_for(|p| p.done >= mark).await;
        done.is_ok_and(|p| p.failed == self.failed)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use serde_json::Value;

    use super::*;
    use crate::event::{
        Actor, ActorKind, AgentRole, AgentState, AgentUp, Envelope, Known, Level, TaskAssigned,
    };
    use crate::hub::{Scope, Tokens, router_shared};

    /// A hub over a log on disk, whose commit a test holds, slows or fails.
    pub(in crate::hub) struct Bed {
        _dir: tempfile::TempDir,
        db: std::path::PathBuf,
        pub(in crate::hub) hub: Shared,
        pub(in crate::hub) closed: Arc<AtomicBool>,
        pub(in crate::hub) fail: Arc<AtomicBool>,
        /// Commits of waiting writes fail, the committer's tries do not.
        bad_batches: Arc<AtomicBool>,
        /// Commits begun, a held one too.
        commits: Arc<AtomicUsize>,
    }

    pub(in crate::hub) fn bed() -> Bed {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let hub = Hub::new(Store::open(&db).unwrap()).unwrap();
        let hub: Shared = Arc::new(Mutex::new(hub));
        let (closed, fail) = (Arc::new(AtomicBool::new(false)), Arc::default());
        let bad_batches: Arc<AtomicBool> = Arc::default();
        let commits = Arc::new(AtomicUsize::new(0));
        let before: Before = {
            let (closed, fail, commits): (_, Arc<AtomicBool>, _) =
                (closed.clone(), Arc::clone(&fail), commits.clone());
            let bad_batches = bad_batches.clone();
            Box::new(move |batch| {
                commits.fetch_add(1, Ordering::SeqCst);
                while closed.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                anyhow::ensure!(!fail.load(Ordering::SeqCst), "disk full");
                let bad = batch && bad_batches.load(Ordering::SeqCst);
                anyhow::ensure!(!bad, "disk nearly full");
                Ok(())
            })
        };
        start(&hub, &db, before).unwrap();
        Bed {
            _dir: dir,
            db,
            hub,
            closed,
            fail,
            bad_batches,
            commits,
        }
    }

    fn assign(agent: &str, task: &str) -> Value {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: agent.into(),
        };
        let body = Known::TaskAssigned(TaskAssigned {
            expect: None,
            agent: agent.into(),
            lead: None,
        });
        serde_json::to_value(Envelope::new(actor, "p", body).task(task)).unwrap()
    }

    /// The bed's hub over HTTP, at the address returned.
    async fn served(bed: &Bed) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router_shared(bed.hub.clone(), Tokens::new("tok".into()));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    async fn state(base: &str) -> StatusCode {
        let got = reqwest::Client::new()
            .get(format!("{base}/state"))
            .bearer_auth("tok");
        got.send().await.unwrap().status()
    }

    fn post(base: &str, event: &Value) -> tokio::task::JoinHandle<StatusCode> {
        let sent = reqwest::Client::new()
            .post(format!("{base}/events"))
            .bearer_auth("tok")
            .json(event)
            .send();
        tokio::spawn(async move { sent.await.unwrap().status() })
    }

    async fn until_folded(bed: &Bed, id: &Value) {
        let id = id.as_str().unwrap();
        while !bed.hub.lock().unwrap().store.contains(id).unwrap() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    pub(in crate::hub) async fn until_open(bed: &Bed) {
        while bed.hub.lock().unwrap().store.closed_since().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn a_text_waits_with_its_event_and_can_be_forgotten_before_the_commit() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let mut hub = Hub::new(Store::open(&db).unwrap()).unwrap();
        // No thread: the test commits.
        let waiting = hub.store.defer();
        let committer = Committer {
            waiting: waiting.clone(),
            writer: Mutex::new(Store::open(&db).unwrap()),
            before: Box::new(|_| Ok(())),
        };
        let say = |hub: &mut Hub, text: &str| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            };
            let body = Known::SaidKept(crate::event::SaidKept {
                speaker: crate::event::Speaker::Person,
                chars: 0,
                text: Some(text.into()),
            });
            let raw = serde_json::to_value(Envelope::new(actor, "p", body)).unwrap();
            hub.submit_as(&raw, &Scope::Shared(Arc::default()))
        };
        say(&mut hub, "one").unwrap();
        say(&mut hub, "two").unwrap();
        let rows = waiting.batch(Duration::ZERO);
        assert_eq!(rows.len(), 4, "each text beside its event");
        let Held::Event(first) = &rows[0].1 else {
            panic!("the event comes first");
        };
        let one = Said {
            id: Some(first.0.id.clone()),
            ..Default::default()
        };
        assert_eq!(committer.forget_said(&one).unwrap(), 1);
        assert_eq!(committer.forget_said(&one).unwrap(), 0);
        let (through, went) = committer.write(Duration::ZERO).unwrap();
        went.unwrap();
        assert_eq!(through, waiting.last(), "nobody is left waiting");
        let read = Store::open_readonly(&db).unwrap();
        let texts: Vec<_> = read.said(&Said::default(), 10).unwrap();
        let texts: Vec<_> = texts.into_iter().map(|(_, text)| text).collect();
        assert_eq!(texts, [None, Some("two".to_string())]);
        // Committed and still in the list: counted once.
        let day = Said {
            agent: Some("agent:h/s/a".into()),
            ..Default::default()
        };
        assert_eq!(committer.forget_said(&day).unwrap(), 1);
        waiting.take_through(through);
        waiting.close();
        assert!(say(&mut hub, "three").is_err());
        assert!(waiting.batch(Duration::ZERO).is_empty(), "both or neither");
    }

    fn logged(bed: &Bed) -> usize {
        Store::open_readonly(&bed.db).unwrap().all().unwrap().len()
    }

    #[tokio::test]
    async fn a_write_is_checked_against_what_waits_and_shown_and_answered_after_its_commit() {
        let bed = bed();
        let base = served(&bed).await;
        let mut stream = bed.hub.lock().unwrap().tx.subscribe();
        bed.closed.store(true, Ordering::SeqCst);
        let first = assign("agent:h/s/a", "task:p/1");
        let held = post(&base, &first);
        until_folded(&bed, &first["id"]).await;
        // The same id and a claim that excludes it, while the first waits.
        let again = post(&base, &first);
        let other = post(&base, &assign("agent:h/s/b", "task:p/1"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        for waiting in [&held, &again, &other] {
            assert!(!waiting.is_finished(), "answered before the commit");
        }
        assert!(stream.try_recv().is_err(), "sent before the commit");
        assert_eq!(logged(&bed), 0);
        // Nothing made from the log sees it, the saved state file neither.
        let read = Store::open_readonly(&bed.db).unwrap();
        let mut none = crate::state::State::default();
        none.stages_off = !crate::writers::STAGES_ON;
        assert_eq!(crate::checkpoint::state_of(&read).unwrap(), none);
        // A read of the hub does not wait for the commit.
        assert_eq!(state(&base).await, StatusCode::OK);
        bed.closed.store(false, Ordering::SeqCst);
        assert_eq!(held.await.unwrap(), StatusCode::OK);
        assert_eq!(again.await.unwrap(), StatusCode::OK);
        assert_eq!(other.await.unwrap(), StatusCode::CONFLICT);
        assert_eq!(stream.recv().await.unwrap().0, first["id"]);
        assert!(stream.try_recv().is_err(), "sent once");
        assert_eq!(logged(&bed), 1);
    }

    #[tokio::test]
    async fn two_writes_of_one_note_of_the_hub_both_stay_while_they_wait() {
        let bed = bed();
        bed.closed.store(true, Ordering::SeqCst);
        let mut hub = bed.hub.lock().unwrap();
        hub.clear_notes(&["one".into()]).unwrap();
        hub.clear_notes(&["two".into()]).unwrap();
        assert_eq!(hub.cleared_notes().len(), 2);
        // A board press twice, with a coordinator to take it.
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/root".into(),
        };
        let role = Known::AgentRole(AgentRole {
            agent: actor.id.clone(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        let role = serde_json::to_value(Envelope::new(actor, "p", role)).unwrap();
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let up = Known::AgentUp(AgentUp {
            agent: "agent:h/s/root".into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        let up = serde_json::to_value(Envelope::new(host, "p", up)).unwrap();
        for event in [up, role] {
            hub.submit_as(&event, &Scope::Shared(Arc::default()))
                .unwrap();
        }
        let now = chrono::Utc::now();
        let first = hub.give("do it", "p1", now).unwrap();
        let second = hub.give("do it", "p1", now).unwrap();
        assert!(!first.duplicate && second.duplicate);
        assert_eq!(second.id, first.id);
        drop(hub);
        bed.closed.store(false, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn a_failed_commit_refuses_all_in_it_and_the_state_is_read_from_the_log_anew() {
        let bed = bed();
        let base = served(&bed).await;
        let mut stream = bed.hub.lock().unwrap().tx.subscribe();
        let kept = assign("agent:h/s/a", "task:p/1");
        assert_eq!(post(&base, &kept).await.unwrap(), StatusCode::OK);
        assert_eq!(stream.recv().await.unwrap().0, kept["id"]);
        let before = bed.hub.lock().unwrap().state.clone();
        bed.closed.store(true, Ordering::SeqCst);
        bed.fail.store(true, Ordering::SeqCst);
        let lost = assign("agent:h/s/b", "task:p/2");
        let first = post(&base, &lost);
        until_folded(&bed, &lost["id"]).await;
        // Queued behind it, and checked against it.
        let behind = post(&base, &assign("agent:h/s/c", "task:p/2"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        bed.closed.store(false, Ordering::SeqCst);
        for refused in [first, behind] {
            assert_eq!(refused.await.unwrap(), StatusCode::INTERNAL_SERVER_ERROR);
        }
        assert!(stream.try_recv().is_err(), "nothing of it was sent");
        assert_eq!(logged(&bed), 1);
        assert!(bed.hub.lock().unwrap().state == before);
        assert_eq!(bed.hub.lock().unwrap().events, 1);
        bed.fail.store(false, Ordering::SeqCst);
        until_open(&bed).await;
        // Sent again, it is taken as new.
        assert_eq!(post(&base, &lost).await.unwrap(), StatusCode::OK);
        assert_eq!(logged(&bed), 2);
    }

    #[tokio::test]
    async fn a_disk_that_stays_full_closes_the_list_after_one_read_of_the_state() {
        let bed = bed();
        let base = served(&bed).await;
        let kept = assign("agent:h/s/k", "task:p/k");
        assert_eq!(post(&base, &kept).await.unwrap(), StatusCode::OK);
        bed.fail.store(true, Ordering::SeqCst);
        let events: Vec<_> = (0..3)
            .map(|n| assign(&format!("agent:h/s/a{n}"), &format!("task:p/{n}")))
            .collect();
        let refused = StatusCode::INTERNAL_SERVER_ERROR;
        assert_eq!(post(&base, &events[0]).await.unwrap(), refused);
        // Writers go on over two tries of the committer's.
        let tried = bed.commits.load(Ordering::SeqCst);
        while bed.commits.load(Ordering::SeqCst) < tried + 2 {
            for event in &events {
                assert_eq!(post(&base, event).await.unwrap(), refused);
            }
            // What the log already has is a duplicate as ever.
            assert_eq!(post(&base, &kept).await.unwrap(), StatusCode::OK);
            assert_eq!(state(&base).await, StatusCode::OK);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        {
            let mut hub = bed.hub.lock().unwrap();
            hub.drain();
            assert_eq!(hub.progress.borrow().failed, 1, "one read of the state");
            assert!(hub.clear_notes(&["x".into()]).is_err());
            assert!(hub.stats_hub().unwrap()["cannot_write_since"].is_string());
        }
        bed.fail.store(false, Ordering::SeqCst);
        until_open(&bed).await;
        for event in &events {
            assert_eq!(post(&base, event).await.unwrap(), StatusCode::OK);
        }
        assert_eq!(logged(&bed), 4);
    }

    /// The committer's try goes through and the batches do not: the tries get further apart.
    #[tokio::test]
    async fn a_list_that_closes_again_right_after_it_opened_waits_longer() {
        let bed = bed();
        let base = served(&bed).await;
        bed.bad_batches.store(true, Ordering::SeqCst);
        let began = Instant::now();
        let mut n = 0;
        while bed.hub.lock().unwrap().progress.borrow().failed < 3 {
            n += 1;
            let event = assign(&format!("agent:h/s/a{n}"), &format!("task:p/{n}"));
            post(&base, &event).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // 1 s before the first try and 2 s before the second; without the doubling 2 s in all.
        assert!(began.elapsed() >= Duration::from_secs(3));
    }

    #[test]
    fn the_pause_doubles_up_to_a_minute_and_starts_over_after_a_quiet_one() {
        let mut pause = Pause::default();
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..8 {
            let wait = pause.closed(now);
            waits.push(wait.as_secs());
            now += wait;
            pause.opened = Some(now);
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(pause.closed(now + SETTLED), FIRST_PAUSE);
    }

    /// With a full disk every batch fails: one reader of the book, not one more for each.
    #[test]
    fn failed_commits_start_one_reader_of_the_book_while_it_reads() {
        let bed = bed();
        let mut hub = bed.hub.lock().unwrap();
        let state = hub.state.clone();
        hub.take_book(state, Default::default(), None).unwrap();
        let why = anyhow::anyhow!("disk full");
        let readers = (0..3).filter(|_| hub.commit_failed(&why)).count();
        assert_eq!(readers, 1);
    }

    /// The test bed of #2649: fifty writers and a reader while a commit is held.
    #[tokio::test(flavor = "multi_thread")]
    async fn fifty_writers_share_their_commits_and_a_reader_does_not_wait() {
        let bed = bed();
        let base = served(&bed).await;
        let write = |n: usize| {
            let event = assign(&format!("agent:h/s/a{n}"), &format!("task:p/{n}"));
            post(&base, &event)
        };
        let folded = async |n: u64| {
            while bed.hub.lock().unwrap().events < n {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        bed.closed.store(true, Ordering::SeqCst);
        let mut writers = vec![write(0)];
        while bed.commits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        writers.extend((1..50).map(write));
        folded(50).await;
        // Answered with the commit still held.
        assert_eq!(state(&base).await, StatusCode::OK);
        bed.closed.store(false, Ordering::SeqCst);
        for w in writers {
            assert_eq!(w.await.unwrap(), StatusCode::OK);
        }
        // The one held, and the rest together.
        assert_eq!(bed.commits.load(Ordering::SeqCst), 2);
        assert_eq!(logged(&bed), 50);
    }

    async fn batch(base: &str, body: Value) -> (StatusCode, Value) {
        let sent = reqwest::Client::new()
            .post(format!("{base}/events/batch"))
            .bearer_auth("tok")
            .json(&body);
        let got = sent.send().await.unwrap();
        let status = got.status();
        (status, got.json().await.unwrap())
    }

    fn statuses(results: &[Value]) -> Vec<u64> {
        results
            .iter()
            .map(|r| r["status"].as_u64().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_batch_answers_each_line_in_order_after_one_commit_and_a_refused_one_stops_nothing() {
        let bed = bed();
        let base = served(&bed).await;
        let first = assign("agent:h/s/a", "task:p/1");
        // Refused only because the line before it was taken.
        let claimed = assign("agent:h/s/b", "task:p/1");
        let lines = [
            first.clone(),
            claimed.clone(),
            "no event".into(),
            first.clone(),
            assign("agent:h/s/b", "task:p/2"),
        ];
        bed.closed.store(true, Ordering::SeqCst);
        let held = tokio::spawn({
            let (base, body) = (base.clone(), serde_json::json!({ "events": lines }));
            async move { batch(&base, body).await }
        });
        while bed.hub.lock().unwrap().events < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(!held.is_finished(), "answered before the commit");
        bed.closed.store(false, Ordering::SeqCst);
        let (status, answer) = held.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        let results = answer["results"].as_array().unwrap();
        assert_eq!(statuses(results), [200, 409, 400, 200, 200]);
        assert_eq!(results[0]["id"], first["id"]);
        assert_eq!(results[0]["duplicate"], false);
        assert_eq!(results[1]["id"], claimed["id"]);
        assert!(results[1]["error"].is_string());
        assert_eq!(results[2]["id"], Value::Null);
        assert_eq!(results[3]["duplicate"], true);
        assert_eq!(logged(&bed), 2);
        assert!(bed.commits.load(Ordering::SeqCst) <= 2);
        let hub = bed.hub.lock().unwrap();
        assert_eq!(hub.post_us.len(), 5);
        assert_eq!(
            (hub.outcomes["accepted"], hub.outcomes["duplicate"]),
            (2, 1)
        );
        assert_eq!((hub.outcomes["409"], hub.outcomes["400"]), (1, 1));
    }

    #[tokio::test]
    async fn a_batch_stops_before_a_line_the_hub_cannot_write_and_a_failed_commit_refuses_it_all() {
        let bed = bed();
        let base = served(&bed).await;
        let kept = assign("agent:h/s/k", "task:p/k");
        assert_eq!(post(&base, &kept).await.unwrap(), StatusCode::OK);
        let new = [1, 2].map(|n| assign(&format!("agent:h/s/a{n}"), &format!("task:p/{n}")));
        bed.fail.store(true, Ordering::SeqCst);
        let refused = batch(&base, serde_json::json!({ "events": new })).await;
        assert_eq!(refused.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(refused.1["error"].is_string());
        // With the list closed: what the log has is answered, and the hub stops at the rest.
        let lines = [&kept, &new[0], &kept];
        let (status, answer) = batch(&base, serde_json::json!({ "events": lines })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(statuses(answer["results"].as_array().unwrap()), [200]);
        assert_eq!(logged(&bed), 1);
        bed.fail.store(false, Ordering::SeqCst);
        until_open(&bed).await;
        let (_, answer) = batch(&base, serde_json::json!({ "events": new })).await;
        assert_eq!(statuses(answer["results"].as_array().unwrap()), [200, 200]);
        assert_eq!(logged(&bed), 3);
    }

    #[tokio::test]
    async fn a_batch_is_answered_short_after_its_time_or_its_lines_and_needs_a_list() {
        let bed = bed();
        let base = served(&bed).await;
        let scope = Scope::Shared(Arc::default());
        let lines: Vec<_> = (0..101)
            .map(|n| assign(&format!("agent:h/s/a{n}"), &format!("task:p/{n}")))
            .collect();
        let none = Duration::ZERO;
        let short = crate::hub::take_batch(&bed.hub, "gh", lines.clone(), &scope, none).await;
        assert_eq!(statuses(&short), [200]);
        let (_, answer) = batch(&base, serde_json::json!({ "events": lines })).await;
        assert_eq!(answer["results"].as_array().unwrap().len(), 100);
        assert_eq!(bed.hub.lock().unwrap().events, 100);
        let (status, answer) = batch(&base, serde_json::json!({ "events": 1 })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(answer["error"].is_string());
    }
}
