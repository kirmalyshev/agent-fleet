//! Who may type into a pane now (#2714). Two things typed at once are one line, so a look at a
//! pane and the typing that follows it are one step: under the host's lock in memory, and under
//! [`crate::lock::TYPING`] against the coordinator's rotation, another process. And a pane whose
//! agent is being briefed takes nothing else.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::Host;
use crate::lock::Held;

/// How long the host waits for another program's typing: its one lock in memory waits with it.
const WAIT: Duration = match cfg!(test) {
    true => Duration::from_millis(300),
    false => Duration::from_secs(3),
};
/// A call that types and then waits has typed by now.
const TYPED: Duration = Duration::from_secs(2);

/// The right to type into a pane, until it is dropped.
pub(crate) struct Typing<'a> {
    _memory: tokio::sync::MutexGuard<'a, ()>,
    file: Option<Held>,
}

impl Typing<'_> {
    /// Runs `call`, which types and may then wait long for what follows: another process need not
    /// wait that out.
    pub(crate) async fn over<T>(&mut self, call: impl Future<Output = T>) -> T {
        tokio::pin!(call);
        tokio::select! {
            out = &mut call => out,
            () = tokio::time::sleep(TYPED) => {
                self.file = None;
                call.await
            }
        }
    }
}

/// Keeps a pane marked as being briefed until it is dropped.
pub(crate) struct Briefing<'a> {
    host: &'a Host,
    pane: String,
}

impl Drop for Briefing<'_> {
    fn drop(&mut self) {
        self.host.briefed.lock().unwrap().remove(&self.pane);
        self.host.wake.notify_one();
    }
}

impl Host {
    /// `None` while another process of this machine types: nothing is typed then. A lock file
    /// that cannot be used is said once and typed past, or one bad file would silence every ring.
    pub(crate) async fn typing_lock(&self) -> Option<Typing<'_>> {
        let _memory = self.typing.lock().await;
        let path = self.cfg.data_dir.join(crate::lock::TYPING);
        let poll = Duration::from_millis(50);
        let file = match crate::lock::lock_within(&path, WAIT, poll).await {
            Ok(Some(held)) => Some(held),
            Ok(None) => return None,
            Err(e) => {
                if !self.typing_file_said.swap(true, Ordering::Relaxed) {
                    eprintln!("agent-fleet host: typing without the lock file: {e:#}");
                }
                None
            }
        };
        Some(Typing { _memory, file })
    }

    /// [`Self::briefing`] for a start left open, which no guard outlives: until
    /// [`Self::release_briefing`].
    pub(crate) fn hold_briefing(&self, pane: &str) {
        self.briefed.lock().unwrap().insert(pane.into());
    }

    pub(crate) fn release_briefing(&self, pane: &str) {
        self.briefed.lock().unwrap().remove(pane);
    }

    /// Marks `pane` for as long as its agent is being briefed: no doorbell or nudge goes there.
    pub(crate) fn briefing(&self, pane: &str) -> Briefing<'_> {
        self.briefed.lock().unwrap().insert(pane.into());
        Briefing {
            host: self,
            pane: pane.into(),
        }
    }

    pub(crate) fn being_briefed(&self, pane: &str) -> bool {
        self.briefed.lock().unwrap().contains(pane)
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufRead as _;
    use std::process::{Command, Stdio};

    use super::*;
    use crate::host::tests::{coordinator_role, fake_host, tell};

    /// A host with an idle claude in `w:1`, its delivery loop not started.
    async fn quiet(dir: &std::path::Path) -> std::sync::Arc<Host> {
        fake_host(dir, "idle", "claude", ("> ", true)).await.0
    }

    #[tokio::test]
    async fn an_agent_being_briefed_is_rung_once_after_the_brief() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let brief = host.briefing("w:1");
        let lead = coordinator_role("agent:h/s/lead").into_event();
        host.replica.lock().unwrap().append(&lead).unwrap();
        let msg = tell("FYI").into_event();
        host.replica.lock().unwrap().append(&msg).unwrap();
        tokio::spawn(host.clone().delivery_loop());
        host.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(fake.prompts.lock().unwrap().is_empty());
        // Take-up ended, or the brief failed: the guard goes either way.
        drop(brief);
        for _ in 0..100 {
            if !fake.prompts.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.prompts.lock().unwrap().len(), 1);
    }

    const HOLD: &str = "AGENT_FLEET_TEST_HOLD";

    /// The other process of the test below; does nothing in an ordinary run.
    #[test]
    fn hold_the_typing_lock_for_the_other_process() {
        let Ok(path) = std::env::var(HOLD) else {
            return;
        };
        let _held = crate::lock::try_lock(std::path::Path::new(&path))
            .unwrap()
            .unwrap();
        println!("held");
        std::thread::sleep(Duration::from_secs(60));
    }

    #[tokio::test]
    async fn another_process_holds_off_typing_until_it_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let host = quiet(dir.path()).await;
        let path = host.cfg.data_dir.join(crate::lock::TYPING);
        std::fs::create_dir_all(&host.cfg.data_dir).unwrap();
        let mut other = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("host::typing::tests::hold_the_typing_lock_for_the_other_process")
            .env(HOLD, &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = std::io::BufReader::new(other.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().ends_with("held")));
        assert!(host.typing_lock().await.is_none());
        // Killed with the lock in hand: the kernel frees it.
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(host.typing_lock().await.is_some_and(|t| t.file.is_some()));
    }

    #[tokio::test]
    async fn a_lock_file_that_cannot_be_opened_stops_no_typing() {
        let dir = tempfile::tempdir().unwrap();
        let host = quiet(dir.path()).await;
        std::fs::create_dir_all(host.cfg.data_dir.join(crate::lock::TYPING)).unwrap();
        assert!(host.typing_lock().await.is_some_and(|t| t.file.is_none()));
    }

    #[tokio::test]
    async fn a_call_that_waits_lets_go_of_the_file_once_it_has_typed() {
        let dir = tempfile::tempdir().unwrap();
        let host = quiet(dir.path()).await;
        std::fs::create_dir_all(&host.cfg.data_dir).unwrap();
        let path = host.cfg.data_dir.join(crate::lock::TYPING);
        let mut typing = host.typing_lock().await.unwrap();
        typing.over(async {}).await;
        assert!(crate::lock::try_lock(&path).unwrap().is_none());
        // Looks until it is free: on a machine that stood still, this call may run before `over`
        // has let go, however late it is.
        let looked = async {
            let end = tokio::time::Instant::now() + Duration::from_secs(20);
            while tokio::time::Instant::now() < end {
                if crate::lock::try_lock(&path).unwrap().is_some() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            false
        };
        assert!(typing.over(looked).await);
    }
}
