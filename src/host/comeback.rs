//! Who was up under the multiplexer's server, on disk (#2215), and who of them would come back
//! when another one answers. The answer is `crate::comeback`'s; here are its facts. Starts
//! nothing.
//!
//! The state alone does not do: a down drops the pane, and an agent lost to a listing gap of the
//! same server reads like one lost with it.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::Host;
use crate::comeback::{Facts, Line, Rank, Spot, Verdict, block, decide};
use crate::event::Level;
use crate::mux::ServerId;
use crate::presence::Life;
use crate::seat::{MayStart, may_start_coordinator};
use crate::starts::{Read, Source};
use crate::state::State;

/// The server and the agents it listed, each with its pane.
const UP: &str = "mux-up.json";
/// Who of the agents up now could come back, for `doctor`.
const COULD: &str = "comeback.json";

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Up {
    server: Option<ServerId>,
    agents: BTreeMap<String, String>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Could {
    pub(crate) of: usize,
    /// Who could not, with why.
    pub(crate) not: BTreeMap<String, String>,
}

/// What `doctor` reads.
pub(crate) fn could_come_back(data: &Path) -> Could {
    load(data, COULD)
}

fn load<T: DeserializeOwned + Default>(data: &Path, file: &str) -> T {
    let read = std::fs::read(data.join(file)).ok();
    read.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save<T: Serialize + DeserializeOwned + Default + PartialEq>(data: &Path, file: &str, now: &T) {
    if load::<T>(data, file) == *now {
        return;
    }
    let path = data.join(file);
    let tmp = path.with_extension("tmp");
    let written = serde_json::to_vec_pretty(now)
        .map_err(std::io::Error::from)
        .and_then(|b| std::fs::write(&tmp, b))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        eprintln!("agent-fleet host: {}: {e}", path.display());
    }
}

impl Host {
    /// Before a listing's downs are written: when another server answers than the one that
    /// listed who was up, the log says who would come back.
    pub(super) async fn comeback_look(&self, state: &State, server: &ServerId, listed: &[&Value]) {
        if let Some(report) = self.comeback_report(state, server, listed).await {
            eprintln!("agent-fleet host: {report}");
        }
    }

    async fn comeback_report(
        &self,
        state: &State,
        server: &ServerId,
        listed: &[&Value],
    ) -> Option<String> {
        let up: Up = load(&self.cfg.data_dir, UP);
        if up.server.is_none_or(|s| s == *server) || up.agents.is_empty() {
            return None;
        }
        // The sessions that run: herdr's word, else the program's own `--resume`.
        let mut running = HashSet::new();
        for row in listed.iter().filter(|a| !a["agent"].is_null()) {
            if let Some(s) = super::presence::session_of(row) {
                running.insert(s.to_string());
            } else if let Some(pane) = row["pane_id"].as_str()
                && let Ok(Some(run)) = self.in_pane(pane).await
                && let Some(s) = crate::program::start::resumed(&run.kind, &run.args)
            {
                running.insert(s.to_string());
            }
        }
        let mut all = Vec::new();
        for (agent, pane) in &up.agents {
            // A pane at its shell is on herdr's list of panes and not on its list of agents.
            let program = listed
                .iter()
                .any(|a| a["pane_id"] == pane.as_str() && !a["agent"].is_null());
            let there = matches!(self.cfg.mux.lists(pane).await, Ok(true));
            let spot = if there && !program {
                Spot::Shell
            } else {
                Spot::Taken
            };
            let verdict = self.would_come_back(state, agent, &running, spot);
            let tasks = open_tasks(state, agent);
            // Gone from the state already where the agent's down is written.
            let blockers = state.blockers.values().filter(|b| {
                let task = b.task.as_deref();
                task.is_some_and(|t| tasks.iter().any(|own| own == t))
            });
            all.push(Line {
                rank: rank(state, agent),
                agent: agent.clone(),
                verdict,
                blockers: blockers.map(|b| b.what.clone()).collect(),
                tasks,
            });
        }
        Some(format!(
            "another multiplexer server answers. Who of the {} agents up under the last one would \
             come back (nothing is started):\n{}",
            up.agents.len(),
            block(all)
        ))
    }

    /// What `server` lists as running is who is up under it.
    pub(super) fn comeback_listed(&self, server: ServerId, agents: BTreeMap<String, String>) {
        let now = Up {
            server: Some(server),
            agents,
        };
        save(&self.cfg.data_dir, UP, &now);
    }

    /// `agent` ended while its server lived: it is not one to come back.
    pub(super) fn comeback_ended(&self, agent: &str) {
        let mut up: Up = load(&self.cfg.data_dir, UP);
        if up.agents.remove(agent).is_some() {
            save(&self.cfg.data_dir, UP, &up);
        }
    }

    /// Who of `up` could come back were the server to end now, kept for `doctor`: the same
    /// question as the return's, with no pane left.
    pub(super) fn comeback_could(&self, state: &State, up: &[String]) {
        let mut could = Could::default();
        for agent in up {
            match self.would_come_back(state, agent, &HashSet::new(), Spot::Taken) {
                Verdict::Back(_) => could.of += 1,
                Verdict::Cannot(why) => {
                    could.of += 1;
                    could.not.insert(agent.clone(), why);
                }
                Verdict::Stays(_) => {}
            }
        }
        save(&self.cfg.data_dir, COULD, &could);
    }

    fn would_come_back(
        &self,
        state: &State,
        agent: &str,
        running: &HashSet<String>,
        spot: Spot,
    ) -> Verdict {
        let now = Utc::now();
        let ended = if state.life(agent, now) == Life::Retired {
            Some("retired")
        } else if state.retires_of(agent).any(|r| r.open()) {
            Some("a retire of it is open")
        } else if !state.agents.contains_key(agent) && !state.agents.lost_kept(agent, now) {
            Some("it ended before the server did")
        } else {
            None
        };
        let record = crate::starts::read(&self.cfg.data_dir, agent);
        let found = match &record {
            Read::Found(r) => Some(r),
            _ => None,
        };
        let profile = found.and_then(|r| match &r.source {
            Source::Profile { profile, repo } => self.profile_checked(&r.kind, profile, repo).err(),
            _ => None,
        });
        let seat = match found.map(|r| &r.source) {
            Some(Source::Coordinator) => may_start_coordinator(&self.cfg.data_dir),
            _ => MayStart::Yes,
        };
        decide(&Facts {
            ended,
            record: &record,
            profile,
            resumes: found.is_some_and(|r| crate::program::start::can_resume(&r.kind)),
            seat,
            running: found
                .and_then(|r| r.fleet_session.as_ref())
                .is_some_and(|s| running.contains(s)),
            spot,
        })
    }
}

/// The open tasks that are `agent`'s. They may be released by the time it is asked.
fn open_tasks(state: &State, agent: &str) -> Vec<String> {
    let own = state
        .tasks
        .iter()
        .filter(|(_, t)| !t.state().is_terminal() && t.owner_or_last_owner() == Some(agent));
    own.map(|(id, _)| id.clone()).collect()
}

/// Where `agent` stands in the order.
fn rank(state: &State, agent: &str) -> Rank {
    match state.roles.get(agent).map(|r| r.level) {
        Some(Level::RootCoordinator) => Rank::Coordinator,
        Some(Level::DomainLead) => Rank::Lead,
        _ if !open_tasks(state, agent).is_empty() => Rank::Working,
        _ => Rank::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::*;
    use serde_json::json;

    const AGENT: &str = "agent:h/s/a";

    #[tokio::test]
    async fn another_server_is_answered_with_who_was_up_under_the_last_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let up = || load::<Up>(&data, UP).agents;
        let server = host.cfg.mux.server().await.unwrap();
        let listed = BTreeMap::from([(AGENT.to_string(), "w:1".to_string())]);
        let info = json!({ "name": "a", "agent": "claude" });

        // Ended while its server lived: not one to come back. Lost: still one.
        for (reason, kept) in [("pane closed", false), ("gone from herdr", true)] {
            host.agent_up("w:1", &info).await;
            host.comeback_listed(server.clone(), listed.clone());
            host.agent_down("w:1", reason).await;
            assert_eq!(up().contains_key(AGENT), kept, "{reason}");
        }

        let view = host.view().unwrap();
        let same = host.comeback_report(&view.state, &server, &[]).await;
        assert_eq!(same, None);
        let shell = json!({ "pane_id": "w:1", "agent": null });
        let got = host
            .comeback_report(&view.state, &ServerId::other(), &[&shell])
            .await
            .unwrap();
        assert!(
            got.contains("agent:h/s/a (no open work): NOT: it has no start record"),
            "{got}"
        );

        host.comeback_could(&view.state, &[AGENT.to_string()]);
        let could = could_come_back(&data);
        assert_eq!((could.of, could.not.len()), (1, 1), "{could:?}");
        assert_eq!(crate::doctor::comeback_findings(&data).len(), 1);
    }
}
