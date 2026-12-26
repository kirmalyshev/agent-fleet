//! The host's copies of the files tells name (#1713): brought before the text that names them is
//! typed, on tasks of their own so one slow file holds no other tell, and removed after 7 days.

use super::*;
use crate::client::Refused;
use crate::files::{self, Miss};

/// The tries at a file that has not come before its tell rings without it.
const TRIES: u8 = 5;
/// How long after a failed try the next one waits.
const AGAIN: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 30 });
/// How often the old copies are removed, and at the first health tick.
const PRUNE_EVERY: Duration = Duration::from_secs(3600);
const NOT_BROUGHT: &str = "A file the operator attached could not be brought to this host.";

/// One file that is not here yet; once here it has no entry, the file on disk says so.
#[derive(Debug, PartialEq)]
pub(super) enum Fetch {
    Running { tries: u8 },
    Waiting { tries: u8, since: Instant },
    Lost { why: String },
}

#[derive(Debug)]
pub(super) enum Move {
    Start,
    Came,
    Failed { why: String, at: Instant },
    Gone { why: &'static str },
}

/// The one table: the entry after `event`, or `None` for a move it does not list.
pub(super) fn next(from: Option<&Fetch>, event: Move) -> Option<Option<Fetch>> {
    Some(match (from, event) {
        (None, Move::Start) => Some(Fetch::Running { tries: 0 }),
        (Some(&Fetch::Waiting { tries, .. }), Move::Start) => Some(Fetch::Running { tries }),
        (Some(Fetch::Running { .. }), Move::Came) => None,
        (Some(&Fetch::Running { tries }), Move::Failed { why, at }) => Some(match tries + 1 {
            TRIES => Fetch::Lost { why },
            tries => Fetch::Waiting { tries, since: at },
        }),
        (Some(Fetch::Running { .. }), Move::Gone { why }) => Some(Fetch::Lost { why: why.into() }),
        _ => return None,
    })
}

impl Host {
    fn received(&self) -> PathBuf {
        files::received(&self.cfg.data_dir)
    }

    fn fetched(&self, file: &str, event: Move) -> bool {
        let mut fetches = self.fetches.lock().unwrap();
        let Some(to) = next(fetches.get(file), event) else {
            return false;
        };
        match to {
            Some(to) => fetches.insert(file.into(), to),
            None => fetches.remove(file),
        };
        true
    }

    /// `text` with its files named on this machine, or `None` while one is still to come: it is
    /// asked for, and the delivery loop is woken when it came or will not.
    pub(super) fn brought(self: &Arc<Self>, text: &str) -> Option<String> {
        let dir = self.received();
        let now = Utc::now();
        let found = files::found(text);
        let mut waits = false;
        let mut lost: Vec<(&str, String)> = Vec::new();
        for f in &found {
            if files::here(&dir, f.file) {
                continue;
            }
            let start = match self.fetches.lock().unwrap().get(f.file) {
                Some(Fetch::Lost { why }) => {
                    lost.push((f.file, why.clone()));
                    continue;
                }
                Some(Fetch::Running { .. }) => false,
                Some(Fetch::Waiting { since, .. }) => since.elapsed() >= AGAIN,
                None => true,
            };
            waits = true;
            if start && self.fetched(f.file, Move::Start) {
                tokio::spawn(self.clone().fetch(f.file.to_string()));
            }
        }
        (!waits).then(|| {
            files::swap(text, |f| {
                let why = lost.iter().find(|(file, _)| *file == f.file);
                files::said(&dir, f, why.map(|l| l.1.as_str()), now)
            })
        })
    }

    async fn fetch(self: Arc<Self>, file: String) {
        let got = files::bring(&self.client, &self.received(), &file, self.fs, Utc::now()).await;
        let at = Instant::now();
        let event = match got {
            Ok(()) => Move::Came,
            Err(Miss::Gone(why)) => Move::Gone { why },
            Err(Miss::Later(why)) => Move::Failed { why, at },
        };
        self.fetched(&file, event);
        let lost = match self.fetches.lock().unwrap().get(&file) {
            Some(Fetch::Lost { why }) => Some(why.clone()),
            _ => None,
        };
        if let Some(why) = lost {
            self.failed(Counted::Ring, format!("file {file}"), NOT_BROUGHT);
            eprintln!("agent-fleet host: file {file}: {why}; its tell says so");
        }
        self.wake.notify_one();
    }

    /// Every health tick: says this host brings files, and once an hour removes the old copies.
    pub(super) async fn files_tick(&self, pruned: &mut Option<Instant>) {
        // A hub from before files answers 404: nothing to say about it.
        let old_hub = |e: &anyhow::Error| {
            e.downcast_ref::<Refused>()
                .is_some_and(|r| r.status.as_u16() == 404)
        };
        if let Err(e) = self.client.brings_files(&self.cfg.host).await
            && !old_hub(&e)
        {
            eprintln!("agent-fleet host: the hub did not hear that this host takes files: {e:#}");
        }
        if pruned.is_some_and(|at| at.elapsed() < PRUNE_EVERY) {
            return;
        }
        *pruned = Some(Instant::now());
        let now = Utc::now();
        let n = files::prune(&self.received(), now);
        if n > 0 {
            eprintln!("agent-fleet host: removed {n} files older than 7 days");
        }
        // Nothing asks for a file this old again.
        self.fetches
            .lock()
            .unwrap()
            .retain(|file, _| files::made(file).is_some_and(|at| now - at <= files::KEEP));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{fake_host, tell, until};

    #[test]
    fn a_fetch_moves_only_as_the_table_says() {
        let at = Instant::now();
        let failed = || Move::Failed {
            why: "down".into(),
            at,
        };
        let mut entry = next(None, Move::Start).unwrap();
        for tries in 1..TRIES {
            entry = next(entry.as_ref(), failed()).unwrap();
            assert_eq!(entry, Some(Fetch::Waiting { tries, since: at }));
            assert_eq!(next(entry.as_ref(), Move::Came), None);
            entry = next(entry.as_ref(), Move::Start).unwrap();
        }
        let lost = next(entry.as_ref(), failed()).unwrap();
        assert_eq!(lost, Some(Fetch::Lost { why: "down".into() }));
        for refused in [Move::Start, Move::Came, failed()] {
            assert_eq!(next(lost.as_ref(), refused), None);
        }
        assert_eq!(next(None, Move::Came), None);
        assert_eq!(next(entry.as_ref(), Move::Came), Some(None));
    }

    fn told(host: &Host, text: &str) -> String {
        let mut e = tell("OK");
        if let Known::MsgSent(m) = &mut e.body {
            m.text = text.into();
        }
        let e = e.into_event();
        host.replica.lock().unwrap().append(&e).unwrap();
        e.id
    }

    #[tokio::test]
    async fn a_tell_is_typed_with_the_files_path_on_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let file = files::new_name("png");
        let path = files::write_private(&files::received(dir.path()), &file, b"x").unwrap();
        told(&host, &format!("look {}", files::marker("shot", &file)));
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        assert!(until(|| !fake.prompts.lock().unwrap().is_empty()).await);
        let typed = fake.prompts.lock().unwrap()[0].clone();
        assert!(
            typed.contains(&format!("af:{file} at {}]", path.display())),
            "{typed}"
        );
    }

    /// The hub is unreachable: another tell rings at once, and the one with the file rings once
    /// its tries are over, saying so and naming no path.
    #[tokio::test]
    async fn a_file_that_cannot_be_brought_is_said_so_and_holds_no_other_tell() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let file = files::new_name("png");
        told(&host, &files::marker("shot", &file));
        let other = told(&host, "no file here");
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        let typed = |what: &str| {
            fake.prompts
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.contains(what))
        };
        assert!(until(|| typed("no file here")).await);
        assert!(!typed("shot"), "typed before its file came or was given up");
        // Read: it is not rung again, which would hold each pass for its prompt's wait.
        let me = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/a".into(),
        };
        let read = crate::read_ack(&me, "p", &other).into_event();
        host.replica.lock().unwrap().append(&read).unwrap();
        // Its five tries, a pass of the loop each.
        let said = async {
            while !typed("did not arrive: the hub did not answer") {
                host.wake.notify_one();
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        let in_time = tokio::time::timeout(Duration::from_secs(60), said).await;
        assert!(in_time.is_ok(), "{:?}", fake.prompts.lock().unwrap());
        assert!(!typed(dir.path().to_str().unwrap()));
        let listed = host.stats().recent;
        assert!(listed.iter().any(|e| e.text == NOT_BROUGHT), "{listed:?}");
    }
}
