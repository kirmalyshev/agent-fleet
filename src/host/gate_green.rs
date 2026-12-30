//! The host's pass that ends the root-cause task of a red release gate once the same gate has
//! passed at its commit or a descendant (#3030). Only the host of the root coordinator does it.
//! It ends a task nobody holds; the owner of a taken one is told, once, and ends it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::Host;
use crate::TellKind;
use crate::event::{Envelope, Known, MsgSent, TaskState, TaskStateChanged};
use crate::hub::{FNV_START, fnv1a};
use crate::state::{Green, RedAgain, State};

const PASS_EVERY: Duration = Duration::from_secs(60);
const GIT_LIMIT: Duration = Duration::from_secs(30);

/// What the last pass found, for the offers of free leads.
#[derive(Debug, Default)]
pub struct Found {
    /// The open tasks whose gate is green again, and at which commit.
    pub green: BTreeMap<String, String>,
    /// The tasks it ended.
    pub ended: BTreeSet<String>,
}

#[derive(Default)]
pub struct Seen {
    at: Option<Instant>,
    /// Git's answer by (red run, green run). Only an answer is kept: a commit that is not there
    /// yet is asked about again.
    asked: BTreeMap<(String, String), bool>,
    told: HashSet<String>,
    pub found: Found,
}

pub(crate) async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    if seen.at.is_some_and(|at| at.elapsed() < PASS_EVERY) {
        return;
    }
    seen.at = Some(Instant::now());
    seen.found = Found::default();
    let root_is_here = s
        .coordinator()
        .is_some_and(|r| s.agents.get(r).is_some_and(|a| a.host == host.cfg.host));
    if !root_is_here {
        return;
    }
    let due = s.red_again();
    if due.is_empty() {
        return;
    }
    let config = host.cfg.config_dir.as_deref();
    let served = match crate::fleet_config::served(&host.cfg.data_dir, config) {
        Ok(served) => served,
        Err(err) => return eprintln!("agent-fleet host: red gate tasks stay: {err:#}"),
    };
    let kept = |run: &String| s.gates.contains_key(run);
    seen.asked
        .retain(|(red, green), _| kept(red) && kept(green));
    for red in due {
        let checkouts: Vec<&PathBuf> = (served.iter())
            .filter(|(repo, _)| crate::state::task_project(repo).eq_ignore_ascii_case(&red.project))
            .map(|(_, dir)| dir)
            .collect();
        let Some(green) = holding(&red, &checkouts, &mut seen.asked).await else {
            continue;
        };
        seen.found.green.insert(red.task.clone(), green.sha.clone());
        let Some(task) = s.tasks.get(&red.task) else {
            continue;
        };
        if let Some(owner) = task.owner() {
            tell(host, owner, &red, green, &mut seen.told).await;
        } else if task.state() == TaskState::Submitted {
            let e = end(host, &red, green);
            if let Some(why) = s.refuses_task_event(&e.clone().into_event()) {
                eprintln!("agent-fleet host: {} stays open ({why})", red.task);
            } else if host.publish(e).await {
                eprintln!(
                    "agent-fleet host: {} ended: the gate is green at {}",
                    red.task, green.sha
                );
                seen.found.ended.insert(red.task.clone());
            }
        }
    }
}

/// The first green run whose commit is the red one or a descendant of it.
async fn holding<'a>(
    red: &'a RedAgain,
    checkouts: &[&PathBuf],
    asked: &mut BTreeMap<(String, String), bool>,
) -> Option<&'a Green> {
    for green in &red.greens {
        let pair = (red.run.clone(), green.run.clone());
        let mut answer = asked.get(&pair).copied();
        if answer.is_none() {
            for dir in checkouts {
                let args = [
                    "--no-replace-objects",
                    "merge-base",
                    "--is-ancestor",
                    &red.sha,
                    &green.sha,
                ];
                let cmd = crate::git::command_async(dir, &args);
                let code = match crate::kill::limited(cmd, GIT_LIMIT).await {
                    Ok(out) => out.status.code(),
                    Err(_) => None,
                };
                // 0 and 1 are git's yes and no; anything else is no answer.
                if let Some(code @ (0 | 1)) = code {
                    answer = Some(code == 0);
                    asked.insert(pair.clone(), code == 0);
                }
                if answer == Some(true) {
                    break;
                }
            }
        }
        if answer == Some(true) {
            return Some(green);
        }
    }
    None
}

/// The end of a task nobody holds. It names no assignment, so the hub refuses it on a task that
/// an agent has taken since: a state change of an owned task must name the assignment.
fn end(host: &Host, red: &RedAgain, green: &Green) -> Envelope<Known> {
    let cause = if red.cause_named {
        ""
    } else {
        ", cause not named"
    };
    let body = Known::TaskState(TaskStateChanged {
        state: TaskState::Canceled,
        reason: Some(format!(
            "green later at {}{cause} ({} gate run {})",
            green.sha, red.gate, green.run
        )),
    });
    Envelope::new(host.actor(), red.project.clone(), body).task(red.task.clone())
}

/// One tell to the owner of a taken task. The id is made of the task and the green run, so the
/// hub takes it once, also from a restarted host.
async fn tell(host: &Host, owner: &str, red: &RedAgain, green: &Green, told: &mut HashSet<String>) {
    let hash = fnv1a(FNV_START, format!("{} {}", red.task, green.run).as_bytes());
    let at = u64::try_from(green.at.timestamp_millis()).unwrap_or_default();
    let id = ulid::Ulid::from_parts(at, hash.into()).to_string();
    if told.contains(&id) {
        return;
    }
    let mut env = host.presence(Known::MsgSent(MsgSent {
        to: owner.to_string(),
        kind: TellKind::Fyi.wire().into(),
        reference: red.task.clone(),
        text: format!(
            "the {} gate is green again at {} (run {}). The task stays yours to end: \
             `agent-fleet task done {}` once the cause is named.",
            red.gate, green.sha, green.run, red.task
        ),
        closes: Vec::new(),
        group: None,
        answer_by: None,
    }));
    env.id.clone_from(&id);
    if host.publish(env).await {
        told.insert(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::host::tests::fake_host_with_hub;
    use std::path::Path;

    const ROOT: &str = "agent:h/s/root";
    const A: &str = "agent:h/s/a";

    /// A host with a hub, the root coordinator on it, and a checkout of `o/r` with a commit, a
    /// descendant of it and a commit beside it.
    struct Fleet {
        dir: tempfile::TempDir,
        host: Arc<Host>,
        base: String,
        later: String,
        beside: String,
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = crate::git::command(dir, args)
            .envs([
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@example.com"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@example.com"),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn commit(dir: &Path, what: &str) -> String {
        git(dir, &["commit", "-q", "--allow-empty", "-m", what]);
        git(dir, &["rev-parse", "HEAD"])
    }

    impl Fleet {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let checkout = dir.path().join("checkout");
            std::fs::create_dir(&checkout).unwrap();
            git(&checkout, &["init", "-q"]);
            commit(&checkout, "root");
            let base = commit(&checkout, "base");
            git(&checkout, &["checkout", "-q", "-b", "side", "HEAD~1"]);
            let beside = commit(&checkout, "beside");
            git(&checkout, &["checkout", "-q", "-"]);
            let later = commit(&checkout, "later");
            let served = serde_json::json!({"o/r": checkout});
            std::fs::write(dir.path().join("served-repos.json"), served.to_string()).unwrap();
            let (host, _fake) = fake_host_with_hub(dir.path()).await;
            let fleet = Self {
                dir,
                host,
                base,
                later,
                beside,
            };
            for (agent, level, lead) in [
                (ROOT, Level::RootCoordinator, None),
                (A, Level::Implementer, Some(ROOT)),
            ] {
                let up = serde_json::json!({"agent": agent, "host": "h", "state": "idle"});
                fleet.write_as("host:h", "agent.up", up).await;
                let role = serde_json::json!({"agent": agent, "level": level, "lead": lead});
                fleet.write_as("host:h", "agent.role", role).await;
            }
            fleet
        }

        async fn write_as(&self, by: &str, kind: &str, data: serde_json::Value) {
            let actor = by.split(':').next().unwrap();
            let e = serde_json::json!({"id": crate::event::new_id(), "v": 1, "ts": chrono::Utc::now(),
                "actor": {"kind": actor, "id": by}, "project": "r", "type": kind, "data": data});
            let e: Envelope<Known> = serde_json::from_value(e).unwrap();
            self.host.client.write(&e).await.unwrap();
        }

        async fn send(&self, e: Envelope<Known>) -> String {
            let id = e.id.clone();
            self.host.client.write(&e).await.unwrap();
            id
        }

        fn by_root(body: Known) -> Envelope<Known> {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: ROOT.into(),
            };
            Envelope::new(actor, "r", body)
        }

        /// A finished run; a red one opens its task, as `gate finished` does.
        async fn gate(&self, gate: &str, sha: &str, red: bool) -> (String, String) {
            let started = GateStarted { gate: gate.into() };
            let run = self.send(Self::by_root(Known::GateStarted(started))).await;
            let done = GateFinished {
                sha: sha.into(),
                verdict: if red {
                    GateVerdict::Red
                } else {
                    GateVerdict::Green
                },
            };
            self.send(Self::by_root(Known::GateFinished(done)).re(&run))
                .await;
            let task = format!("task:r/{}", crate::state::red_task(&run));
            if red {
                let title = crate::state::red_title(sha, &[]);
                let created = Known::TaskCreated(TaskCreated { title, url: None });
                self.send(Self::by_root(created).task(&task)).await;
            }
            (run, task)
        }

        async fn claim(&self, task: &str) {
            let to = Known::TaskAssigned(TaskAssigned {
                agent: A.into(),
                lead: None,
                expect: None,
            });
            let claim = Self::by_root(to).task(task);
            self.host.client.write_exclusive(&claim).await.unwrap();
        }

        async fn state(&self) -> State {
            self.host.client.state().await.unwrap()
        }

        /// One pass, as the first of a host that has just started unless `seen` says otherwise.
        async fn pass(&self, seen: &mut Seen) -> State {
            seen.at = None;
            serve(&self.host, &self.state().await, seen).await;
            self.state().await
        }

        fn tells(&self, s: &State) -> Vec<String> {
            (s.mail.values())
                .filter(|m| m.msg.to == A)
                .map(|m| m.msg.text.clone())
                .collect()
        }
    }

    #[tokio::test]
    async fn a_green_run_at_a_descendant_ends_the_task_and_names_the_run() {
        let f = Fleet::new().await;
        let (_, task) = f.gate("release", &f.base, true).await;
        let mut seen = Seen::default();
        f.gate("nightly", &f.later, false).await;
        f.gate("release", &f.beside, false).await;
        let s = f.pass(&mut seen).await;
        assert_eq!(s.tasks[&task].state(), TaskState::Submitted);
        assert!(seen.found.green.is_empty(), "{:?}", seen.found);

        let (green, _) = f.gate("release", &f.later, false).await;
        let s = f.pass(&mut seen).await;
        assert_eq!(s.tasks[&task].state(), TaskState::Canceled);
        assert!(seen.found.ended.contains(&task));
        let events = f
            .host
            .client
            .events_of(&["task.state"], None)
            .await
            .unwrap();
        let reason = events
            .iter()
            .find_map(|e| match &e.body {
                Body::Known(Known::TaskState(c)) => c.reason.clone(),
                _ => None,
            })
            .unwrap();
        let said = format!("green later at {}, cause not named", f.later);
        assert!(
            reason.starts_with(&said) && reason.contains(&green),
            "{reason}"
        );
    }

    #[tokio::test]
    async fn only_the_host_of_the_root_coordinator_ends_it() {
        let f = Fleet::new().await;
        let (_, task) = f.gate("release", &f.base, true).await;
        f.gate("release", &f.base, false).await;
        let mut away = f.state().await;
        away.agents.remove(ROOT);
        serve(&f.host, &away, &mut Seen::default()).await;
        assert_eq!(f.state().await.tasks[&task].state(), TaskState::Submitted);
        // The same commit, and the root here.
        let s = f.pass(&mut Seen::default()).await;
        assert_eq!(s.tasks[&task].state(), TaskState::Canceled);
    }

    #[tokio::test]
    async fn a_task_taken_between_the_look_and_the_write_is_not_ended() {
        let f = Fleet::new().await;
        let (_, task) = f.gate("release", &f.base, true).await;
        f.gate("release", &f.later, false).await;
        let looked = f.state().await;
        f.claim(&task).await;
        let mut seen = Seen::default();
        serve(&f.host, &looked, &mut seen).await;
        assert!(seen.found.ended.is_empty());
        assert_eq!(f.state().await.tasks[&task].owner(), Some(A));
    }

    #[tokio::test]
    async fn the_owner_of_a_taken_task_is_told_once_and_keeps_it() {
        let f = Fleet::new().await;
        let (_, task) = f.gate("release", &f.base, true).await;
        f.claim(&task).await;
        f.gate("release", &f.later, false).await;
        let mut seen = Seen::default();
        f.pass(&mut seen).await;
        f.pass(&mut seen).await;
        // A restarted host remembers nothing; the hub knows the id.
        let s = f.pass(&mut Seen::default()).await;
        assert_eq!(s.tasks[&task].owner(), Some(A));
        let tells = f.tells(&s);
        assert_eq!(tells.len(), 1, "{tells:?}");
        assert!(tells[0].contains(&f.later), "{tells:?}");
    }

    #[tokio::test]
    async fn no_checkout_or_an_unknown_commit_leaves_the_task_open_and_asks_again() {
        let f = Fleet::new().await;
        let (_, task) = f.gate("release", &f.base, true).await;
        let checkout = f.dir.path().join("checkout");
        // A commit this checkout does not have yet.
        let other = f.dir.path().join("other");
        git(
            f.dir.path(),
            &["clone", "-q", checkout.to_str().unwrap(), "other"],
        );
        let unfetched = commit(&other, "elsewhere");
        f.gate("release", &unfetched, false).await;
        let mut seen = Seen::default();
        let s = f.pass(&mut seen).await;
        assert_eq!(s.tasks[&task].state(), TaskState::Submitted);
        assert!(seen.asked.is_empty(), "no answer is not kept");

        let served = f.dir.path().join("served-repos.json");
        let was = std::fs::read_to_string(&served).unwrap();
        std::fs::write(&served, was.replace("o/r", "o/elsewhere")).unwrap();
        git(&checkout, &["fetch", "-q", other.to_str().unwrap(), "HEAD"]);
        let s = f.pass(&mut seen).await;
        assert_eq!(s.tasks[&task].state(), TaskState::Submitted);
        std::fs::write(&served, was).unwrap();
        let s = f.pass(&mut seen).await;
        assert_eq!(s.tasks[&task].state(), TaskState::Canceled);
    }

    #[tokio::test]
    async fn git_is_asked_once_for_a_pair_of_runs() {
        let f = Fleet::new().await;
        let (_, task) = f.gate("release", &f.base, true).await;
        f.claim(&task).await;
        f.gate("release", &f.later, false).await;
        let mut seen = Seen::default();
        f.pass(&mut seen).await;
        assert_eq!(seen.asked.values().collect::<Vec<_>>(), [&true]);
        std::fs::remove_dir_all(f.dir.path().join("checkout")).unwrap();
        f.pass(&mut seen).await;
        assert_eq!(seen.found.green.get(&task), Some(&f.later));
    }
}
