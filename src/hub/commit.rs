//! One commit for all that waits (#2649). Under the hub's lock a write is checked, folded and
//! put in the store's list; a thread of its own commits the list with its sync, outside the
//! lock, and only then is it sent to the stream and answered. What arrives during a commit is
//! the next one. A read of the state may run one commit ahead of the log.

use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::Result;
use axum::extract::{Request, State as AxState};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use tokio::sync::watch;

use super::{Hub, Shared, book, error};
use crate::store::{Deferred, Held, Store};

/// How far the committer got. `done`: every ticket up to it is committed or dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Progress {
    pub(super) done: u64,
    /// Commits that failed since the hub started.
    pub(super) failed: u64,
}

/// What runs before each commit: nothing, or a test's hold or failure.
pub(super) type Before = Box<dyn Fn() -> Result<()> + Send + Sync>;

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
        let went = (self.before)().and_then(|()| writer.commit(&batch));
        Some((through, went))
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

fn run(committer: &Committer, hub: &Weak<Mutex<Hub>>, db: &Path) {
    loop {
        let went = committer.write(Duration::from_millis(100));
        let Some(shared) = hub.upgrade() else { return };
        let Some((through, went)) = went else {
            continue;
        };
        let failed = {
            let mut hub = shared.lock().unwrap_or_else(|e| e.into_inner());
            match went {
                Ok(()) => {
                    hub.committed(through);
                    false
                }
                Err(e) => {
                    hub.commit_failed(&e);
                    true
                }
            }
        };
        if failed {
            book::start(&shared, db);
        }
    }
}

impl Hub {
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
    /// anew, all under the lock, so that nobody is answered from half of it.
    fn commit_failed(&mut self, why: &anyhow::Error) {
        eprintln!(
            "agent-fleet hub: COMMIT FAILED, the writes that waited are refused and the state \
             is read from the log again: {why:#}"
        );
        let Some(committer) = self.committer.clone() else {
            return;
        };
        committer.waiting.drop_all();
        match crate::checkpoint::state_of(&self.store).and_then(|s| Ok((s, self.store.len()?))) {
            Ok((state, events)) => {
                self.state = state;
                self.events = events;
            }
            // Its state holds events no log has: a fresh start is the only honest one.
            Err(e) => {
                eprintln!("agent-fleet hub: the log cannot be read: {e:#}; ending");
                std::process::exit(75);
            }
        }
        self.goal_presses = Default::default();
        self.book.step(book::Step::Again);
        self.board_cache = [None, None];
        let last = committer.waiting.last();
        self.progress.send_modify(|p| {
            p.done = last;
            p.failed += 1;
        });
        self.waiters.changed();
    }

    /// Commits what waits now, with the hub's lock held: before the process is replaced.
    pub(super) fn drain(&mut self) {
        let Some(committer) = self.committer.clone() else {
            return;
        };
        match committer.write(Duration::ZERO) {
            Some((through, Ok(()))) => self.committed(through),
            Some((_, Err(e))) => self.commit_failed(&e),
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
    let (mut progress, failed): (watch::Receiver<Progress>, u64) = {
        let hub = hub.lock().unwrap_or_else(|e| e.into_inner());
        let progress = hub.progress.subscribe();
        let failed = progress.borrow().failed;
        (progress, failed)
    };
    let response = next.run(req).await;
    let mark = {
        let hub = hub.lock().unwrap_or_else(|e| e.into_inner());
        hub.committer.as_ref().map_or(0, |c| c.waiting.last())
    };
    match progress.wait_for(|p| p.done >= mark).await {
        Ok(p) if p.failed == failed => response,
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the hub could not write its log: send it again",
        ),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;

    use serde_json::Value;

    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known, TaskAssigned};
    use crate::hub::{Tokens, router_shared};

    /// A hub over a log on disk, whose commit a test holds, slows or fails.
    pub(in crate::hub) struct Bed {
        _dir: tempfile::TempDir,
        db: std::path::PathBuf,
        pub(in crate::hub) hub: Shared,
        pub(in crate::hub) closed: Arc<AtomicBool>,
        pub(in crate::hub) fail: Arc<AtomicBool>,
        commits: Arc<AtomicUsize>,
    }

    pub(in crate::hub) fn bed(delay: Duration) -> Bed {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let hub = Hub::new(Store::open(&db).unwrap()).unwrap();
        let hub: Shared = Arc::new(Mutex::new(hub));
        let (closed, fail) = (Arc::new(AtomicBool::new(false)), Arc::default());
        let commits = Arc::new(AtomicUsize::new(0));
        let before: Before = {
            let (closed, fail, commits): (_, Arc<AtomicBool>, _) =
                (closed.clone(), Arc::clone(&fail), commits.clone());
            Box::new(move || {
                std::thread::sleep(delay);
                while closed.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                commits.fetch_add(1, Ordering::SeqCst);
                anyhow::ensure!(!fail.load(Ordering::SeqCst), "disk full");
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

    fn logged(bed: &Bed) -> usize {
        Store::open_readonly(&bed.db).unwrap().all().unwrap().len()
    }

    #[tokio::test]
    async fn a_write_is_checked_against_what_waits_and_shown_and_answered_after_its_commit() {
        let bed = bed(Duration::ZERO);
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
        assert_eq!(
            crate::checkpoint::state_of(&read).unwrap(),
            Default::default()
        );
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
        let bed = bed(Duration::ZERO);
        bed.closed.store(true, Ordering::SeqCst);
        let mut hub = bed.hub.lock().unwrap();
        hub.clear_note("one").unwrap();
        hub.clear_note("two").unwrap();
        assert_eq!(hub.cleared_notes().len(), 2);
        let now = chrono::Utc::now();
        let press = |hub: &mut Hub| hub.give("do it", "p1", now);
        // Refused or taken, the second press sees what the first left.
        let first = press(&mut hub);
        let second = press(&mut hub);
        if let Ok(first) = first {
            let second = second.unwrap();
            assert!(second.duplicate);
            assert_eq!(second.id, first.id);
        }
        drop(hub);
        bed.closed.store(false, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn a_failed_commit_refuses_all_in_it_and_the_state_is_read_from_the_log_anew() {
        let bed = bed(Duration::ZERO);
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
        // Sent again, it is taken as new.
        assert_eq!(post(&base, &lost).await.unwrap(), StatusCode::OK);
        assert_eq!(logged(&bed), 2);
    }

    /// The test bed of #2649: a commit of one second, fifty writers and a reader.
    #[tokio::test(flavor = "multi_thread")]
    async fn fifty_writers_share_their_commits_and_a_reader_does_not_wait() {
        let bed = bed(Duration::from_secs(1));
        let base = served(&bed).await;
        let began = Instant::now();
        let writers: Vec<_> = (0..50)
            .map(|n| {
                let event = assign(&format!("agent:h/s/a{n}"), &format!("task:p/{n}"));
                let posted = post(&base, &event);
                tokio::spawn(async move { (posted.await.unwrap(), began.elapsed()) })
            })
            .collect();
        let mut reads = Vec::new();
        while !writers.iter().all(|w| w.is_finished()) {
            let asked = Instant::now();
            assert_eq!(state(&base).await, StatusCode::OK);
            reads.push(asked.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut took = Vec::new();
        for w in writers {
            let (status, at) = w.await.unwrap();
            assert_eq!(status, StatusCode::OK);
            took.push(at);
        }
        took.sort();
        reads.sort();
        let commits = bed.commits.load(Ordering::SeqCst);
        eprintln!(
            "50 writers: p95 {:?}, longest {:?}; reader: p99 {:?}, longest {:?}; {commits} commits",
            took[47],
            took[49],
            reads[reads.len() * 99 / 100],
            reads[reads.len() - 1],
        );
        assert!(commits <= 4, "{commits}");
        assert!(reads[reads.len() - 1] < Duration::from_millis(700));
    }
}
