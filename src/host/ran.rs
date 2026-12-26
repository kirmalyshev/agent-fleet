//! The multiplexer server each agent was last seen running under, kept on disk, so that a host
//! that restarts still knows it (#2215). A pane back at its shell under another server is a lost
//! agent, not one that left its pane.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;

use super::Host;
use crate::mux::{ServerId, herdr_call};

const FILE: &str = "ran-under.json";

/// How long an agent's program stays in front of its shell under another server before that
/// server is its own. A multiplexer restores a pane and types a resume into it, and a resume
/// that ends at once is up for under a second: that agent was still taken by the crash. The
/// price: a `/exit` typed this soon after a crash counts as lost.
const RAN_FOR: Duration = Duration::from_secs(30);

/// How often the host looks, on a loop of its own so that a long scan delays no look: an agent
/// is noted within this of coming up, and a new server takes the note `RAN_FOR` to
/// `RAN_FOR + LOOK_EVERY` after its program is up.
const LOOK_EVERY: Duration = Duration::from_secs(10);

/// What is in front of a pane's shell.
#[derive(Debug, PartialEq)]
pub(super) enum Front {
    /// The shell itself: nothing runs.
    Shell,
    /// The agent's program, by its pid.
    Program(u64),
    /// The agent's program, behind another command that leads the group.
    Behind,
    /// No program of the agent's kind.
    Other,
}

#[derive(Serialize, Deserialize)]
struct Under {
    agent: String,
    server: ServerId,
}

#[derive(Default)]
pub(super) struct Ran {
    /// pane → whose program was seen there, and under which server. On disk.
    under: BTreeMap<String, Under>,
    /// A program seen under another server, not yet for `RAN_FOR`: its pid and first look.
    newer: HashMap<String, (u64, ServerId, Instant)>,
}

/// What `save` wrote. None, or unreadable, is nothing known, said in one line.
pub(super) fn load(dir: &Path) -> Ran {
    let file = dir.join(FILE);
    let under = match std::fs::read(&file) {
        Ok(text) => serde_json::from_slice(&text).unwrap_or_else(|e| {
            eprintln!(
                "agent-fleet host: {}: {e}: an exit is booked as before until the agents are seen",
                file.display()
            );
            BTreeMap::new()
        }),
        Err(e) => {
            eprintln!(
                "agent-fleet host: {}: {e}: an exit is booked as before until the agents are seen",
                file.display()
            );
            BTreeMap::new()
        }
    };
    Ran {
        under,
        newer: HashMap::new(),
    }
}

fn save(dir: &Path, under: &BTreeMap<String, Under>) -> Result<()> {
    let tmp = dir.join(format!(".{FILE}.tmp"));
    let mut f = std::fs::File::create(&tmp)?;
    std::io::Write::write_all(&mut f, &serde_json::to_vec_pretty(under)?)?;
    f.sync_all()?;
    std::fs::rename(&tmp, dir.join(FILE))?;
    Ok(())
}

impl Host {
    pub(super) async fn ran_loop(self: Arc<Self>) {
        let mut tick = tokio::time::interval(LOOK_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            self.note_who_runs(Instant::now()).await;
            self.comeback_due(chrono::Utc::now()).await;
            // A start takes minutes: the looks go on beside it.
            let host = self.clone();
            tokio::spawn(async move {
                host.comeback_step(crate::heavy::measure, chrono::Utc::now())
                    .await;
            });
        }
    }

    /// Notes, for each agent whose program is in front of its pane's shell, the server it runs
    /// under. The multiplexer's own word for the pane is not enough: herdr names a restored
    /// agent before its program runs, and goes on naming one whose resume ended at once.
    pub(super) async fn note_who_runs(&self, at: Instant) {
        let (Ok(view), Ok(server)) = (self.view(), self.cfg.mux.server().await) else {
            return;
        };
        let panes: Vec<(String, String)> = self
            .panes
            .read()
            .agents()
            .map(|(p, l)| (p.clone(), l.agent.clone()))
            .filter(|(p, _)| self.cfg.mux.has_processes(p))
            .collect();
        // An agent no longer up has no return to keep it for.
        let mut changed = {
            let mut ran = self.ran.lock().unwrap();
            let before = ran.under.len();
            ran.under
                .retain(|_, u| view.state.agents.contains_key(&u.agent));
            ran.under.len() != before
        };
        for (pane, agent) in panes {
            let noted = self
                .ran
                .lock()
                .unwrap()
                .under
                .get(&pane)
                .filter(|u| u.agent == agent)
                .map(|u| u.server.clone());
            if noted.as_ref() == Some(&server) {
                continue;
            }
            let kind = view.state.agents.get(&agent).and_then(|a| a.kind.clone());
            let pid = match kind {
                Some(kind) => match self.front(&pane, &kind).await {
                    Some(Front::Program(pid)) => Some(pid),
                    _ => None,
                },
                None => None,
            };
            // Who answered may have changed while the pane was read.
            let same = self.cfg.mux.server().await.is_ok_and(|s| s == server);
            let mut ran = self.ran.lock().unwrap();
            let Some(pid) = pid.filter(|_| same) else {
                ran.newer.remove(&pane);
                continue;
            };
            // Another server than the noted one waits `RAN_FOR`; a first note does not.
            if noted.is_some() {
                match ran.newer.get(&pane) {
                    Some((p, s, since)) if (*p, s) == (pid, &server) => {
                        if at.duration_since(*since) < RAN_FOR {
                            continue;
                        }
                    }
                    _ => {
                        ran.newer.insert(pane, (pid, server.clone(), at));
                        continue;
                    }
                }
            }
            ran.newer.remove(&pane);
            let server = server.clone();
            ran.under.insert(pane, Under { agent, server });
            changed = true;
        }
        if changed {
            self.save_ran();
        }
    }

    /// What is in front in `pane`, for an agent of `kind`. `None` when the processes cannot be
    /// read.
    pub(super) async fn front(&self, pane: &str, kind: &str) -> Option<Front> {
        let target = json!({ "pane_id": pane });
        let got = herdr_call(&self.cfg.mux, "pane.process_info", target)
            .await
            .ok()?;
        let info = &got["process_info"];
        let group = info["foreground_process_group_id"].as_u64()?;
        let procs = super::restart::procs_of(info, kind);
        Some(
            if procs.iter().any(|(p, _)| p["pid"].as_u64() == Some(group)) {
                Front::Program(group)
            } else if !procs.is_empty() {
                Front::Behind
            } else if info["shell_pid"].as_u64() == Some(group) {
                Front::Shell
            } else {
                Front::Other
            },
        )
    }

    /// Whether another server answers now than the one `agent` was last seen running under in
    /// `pane`. Only a proof says yes: nothing noted, or a server with no id, says no.
    pub(super) async fn ran_elsewhere(&self, pane: &str, agent: &str) -> bool {
        let noted = self
            .ran
            .lock()
            .unwrap()
            .under
            .get(pane)
            .filter(|u| u.agent == agent)
            .map(|u| u.server.clone());
        match noted {
            Some(noted) => self.cfg.mux.server().await.is_ok_and(|now| now != noted),
            None => false,
        }
    }

    /// The agent of `pane` is down: what was noted of it is over.
    pub(super) fn forget_ran(&self, pane: &str) {
        let had = {
            let mut ran = self.ran.lock().unwrap();
            ran.newer.remove(pane);
            ran.under.remove(pane).is_some()
        };
        if had {
            self.save_ran();
        }
    }

    fn save_ran(&self) {
        let ran = self.ran.lock().unwrap();
        if let Err(e) = save(&self.cfg.data_dir, &ran.under) {
            eprintln!("agent-fleet host: who runs under which server: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{FakeHerdr, host_on_fake};

    const ID: &str = "agent:h/s/a";

    /// Notes `a` as run under another server than the one that answers now, as before a crash.
    async fn crashed(host: &Host, fake: &FakeHerdr) {
        *fake.front.lock().unwrap() = Some(7);
        host.note_who_runs(Instant::now()).await;
        for under in host.ran.lock().unwrap().under.values_mut() {
            under.server = ServerId::other();
        }
        assert_eq!(host.ran.lock().unwrap().under.len(), 1);
        *fake.front.lock().unwrap() = None;
    }

    /// `looks`: the program's pid at each look, and the seconds after the first.
    async fn look(host: &Host, fake: &FakeHerdr, looks: &[(Option<u64>, u64)]) {
        let start = Instant::now();
        for (pid, after) in looks {
            *fake.front.lock().unwrap() = *pid;
            host.note_who_runs(start + Duration::from_secs(*after))
                .await;
        }
    }

    /// The pane is back at its shell, as the watcher reads it; whether the agent left or was lost.
    async fn at_shell(host: &Arc<Host>, fake: &FakeHerdr) -> (bool, bool) {
        *fake.left.lock().unwrap() = true;
        let epoch = host.panes.read().running("w:1").unwrap().epoch;
        host.watch("w:1", epoch).await.unwrap();
        let agents = host.view().unwrap().state.agents.clone();
        (
            agents.returning(ID),
            agents.lost_kept(ID, chrono::Utc::now()),
        )
    }

    const LEFT: (bool, bool) = (true, false);
    const LOST: (bool, bool) = (false, true);

    /// #2215, seen on herdr 0.9.5: after its server is killed it names the restored pane before
    /// the program runs, and when the resume ends it goes on naming it, with no agent.
    #[tokio::test]
    async fn an_agent_whose_resume_did_not_last_is_lost_and_one_seen_running_left() {
        let ran = RAN_FOR.as_secs();
        type Looks = Vec<(Option<u64>, u64)>;
        let cases: [(&str, Looks, _); 5] = [
            ("the resume ended at once", vec![(None, 0)], LOST),
            (
                "it ran and was seen once",
                vec![(Some(8), 0), (None, 5)],
                LOST,
            ),
            (
                "it was seen twice too soon",
                vec![(Some(8), 0), (Some(8), ran - 1)],
                LOST,
            ),
            (
                "another program was there at the second look",
                vec![(Some(8), 0), (Some(9), ran)],
                LOST,
            ),
            (
                "it was seen running over the stretch",
                vec![(Some(8), 0), (Some(8), ran)],
                LEFT,
            ),
        ];
        for (what, looks, want) in cases {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
            crashed(&host, &fake).await;
            look(&host, &fake, &looks).await;
            assert_eq!(at_shell(&host, &fake).await, want, "{what}");
        }
    }

    /// Without a proof of another server, a shell is booked as before.
    #[tokio::test]
    async fn an_exit_on_the_same_server_or_with_nothing_noted_left() {
        for noted in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
            if noted {
                look(&host, &fake, &[(Some(7), 0)]).await;
            }
            assert_eq!(host.ran.lock().unwrap().under.len(), usize::from(noted));
            assert_eq!(at_shell(&host, &fake).await, LEFT, "noted: {noted}");
            assert!(host.ran.lock().unwrap().under.is_empty(), "noted: {noted}");
        }
    }

    /// A host that restarts between the crash and the resume reads what it noted from disk.
    #[tokio::test]
    async fn a_host_started_after_the_crash_still_knows_the_server_it_ran_under() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = host_on_fake(dir.path(), "idle").await;
        crashed(&host, &fake).await;
        host.save_ran();
        // The next host, in a folder of its own for its socket and log, given only the file.
        let next = tempfile::tempdir().unwrap();
        std::fs::copy(dir.path().join(FILE), next.path().join(FILE)).unwrap();
        let (host, fake, _) = host_on_fake(next.path(), "idle").await;
        assert_eq!(at_shell(&host, &fake).await, LOST);
    }
}
