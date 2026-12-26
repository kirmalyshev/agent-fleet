//! Who was up under the multiplexer's server, on disk (#2215), and who of them would come back
//! when another one answers. The answer is `crate::comeback`'s; here are its facts. Starts
//! nothing.
//!
//! The state alone does not do: a down drops the pane, and an agent lost to a listing gap of the
//! same server reads like one lost with it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Host;
use super::presence::{Session, read_sessions};
use super::ran::Front;
use super::restart::right::profile_checked_in;
use crate::comeback::{Facts, Line, Rank, Runs, Spot, Verdict, Way, block, decide};
use crate::event::Level;
use crate::mux::{Mux, ServerId, herdr_call};
use crate::presence::Life;
use crate::seat::{MayStart, may_start_coordinator};
use crate::starts::{Read, Record, Source};
use crate::state::State;

/// The server and the agents it listed, each with its pane.
const UP: &str = "mux-up.json";

/// How long after another server is first seen before the answer is given. A multiplexer that
/// resumes by itself had its program up 1.4 s after it started, with one idle agent; many real
/// ones at once on a loaded machine take far longer, and one not yet up reads as not running.
const WAIT: TimeDelta = TimeDelta::seconds(90);

/// How long after that an agent said not to run is still looked at: under load a program may
/// come much later, and the log then has a second line.
const LATE: TimeDelta = TimeDelta::minutes(10);

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Up {
    server: Option<ServerId>,
    agents: BTreeMap<String, String>,
    /// Who was up under a server that ended: until the answer on them is given, then those of
    /// it still looked at.
    before: Option<Before>,
    /// Booked lost at their shells since the last answer.
    at_shell: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Before {
    /// When the other server was seen.
    at: DateTime<Utc>,
    /// The answer is given; `agents` are those not said to run.
    #[serde(default)]
    said: bool,
    agents: BTreeMap<String, Was>,
}

/// An agent as it stood then: its down releases its tasks and drops their blockers.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Was {
    pane: String,
    tasks: Vec<String>,
    /// Its blockers by id, each with its text, which stays out of the log.
    blockers: BTreeMap<String, String>,
    /// The answer did not know whether it runs.
    #[serde(default)]
    unknown: bool,
}

/// Whether the read that fails now was said.
static UNREAD_SAID: AtomicBool = AtomicBool::new(false);

/// The file of who was up; none is nobody. One that was read and does not parse is said and put
/// aside, so that it stays for a person to look at. `None` when it cannot be read just now, as
/// on a machine out of file handles: nothing is changed then, and it is not saved over.
fn load(data: &Path) -> Option<Up> {
    let path = data.join(UP);
    let text = match std::fs::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Up::default()),
        Err(e) => {
            if !UNREAD_SAID.swap(true, Ordering::Relaxed) {
                eprintln!("agent-fleet host: {}: {e}: left as it is", path.display());
            }
            return None;
        }
    };
    UNREAD_SAID.store(false, Ordering::Relaxed);
    let why = match serde_json::from_slice(&text) {
        Ok(up) => return Some(up),
        Err(e) => e,
    };
    let aside = path.with_extension("unread");
    let kept = match std::fs::rename(&path, &aside) {
        Ok(()) => format!("; it is kept as {}", aside.display()),
        Err(_) => String::new(),
    };
    eprintln!(
        "agent-fleet host: {}: {why}: who was up under the last server is not known{kept}",
        path.display()
    );
    Some(Up::default())
}

/// Takes out what sits in no pane of `mux`: a chat does not end with its server (#2421).
fn in_panes(mux: &Mux, agents: &mut BTreeMap<String, String>) {
    agents.retain(|_, pane| mux.has_processes(pane));
}

/// Synced before it takes the old one's place: it is what is left after a crash.
fn save(data: &Path, now: &Up) {
    if load(data).is_none_or(|was| was == *now) {
        return;
    }
    let path = data.join(UP);
    let tmp = path.with_extension("tmp");
    let written = serde_json::to_vec_pretty(now)
        .map_err(std::io::Error::from)
        .and_then(|b| {
            let mut f = std::fs::File::create(&tmp)?;
            std::io::Write::write_all(&mut f, &b)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &path)
        });
    if let Err(e) = written {
        eprintln!("agent-fleet host: {}: {e}", path.display());
    }
}

impl Host {
    /// Before a listing's downs are written: when another server answers than the one that
    /// listed who was up, they are kept aside, with what a down takes from them.
    pub(super) fn comeback_look(&self, state: &State, server: &ServerId) {
        let _file = self.comeback_file.lock().unwrap();
        let Some(mut up) = load(&self.cfg.data_dir) else {
            return;
        };
        if up.server.as_ref().is_none_or(|s| s == server) || up.agents.is_empty() {
            return;
        }
        // A second server before the answer adds to it; after it, the list is made anew.
        let kept = up.before.take().filter(|b| !b.said);
        let mut before = kept.map(|b| b.agents).unwrap_or_default();
        for (agent, pane) in std::mem::take(&mut up.agents) {
            let tasks = open_tasks(state, &agent);
            let blockers = state.blockers.iter().filter(|(_, b)| {
                let task = b.task.as_deref();
                task.is_some_and(|t| tasks.iter().any(|own| own == t))
            });
            let blockers = blockers
                .map(|(id, b)| (id.clone(), b.what.clone()))
                .collect();
            // A second server before the answer: what was read first stands.
            before.entry(agent).or_insert(Was {
                pane,
                tasks,
                blockers,
                unknown: false,
            });
        }
        eprintln!(
            "agent-fleet host: another multiplexer server answers; in {} s the log says who of \
             the {} agents up under the last one would come back",
            WAIT.num_seconds(),
            before.len()
        );
        up.server = Some(server.clone());
        up.before = Some(Before {
            at: Utc::now(),
            said: false,
            agents: before,
        });
        save(&self.cfg.data_dir, &up);
    }

    /// Logs what is new to say of those kept aside.
    pub(super) async fn comeback_due(&self, now: DateTime<Utc>) {
        if let Some(report) = self.comeback_report(now).await {
            eprintln!("agent-fleet host: {report}");
        }
    }

    /// The answer on those kept aside, once `WAIT` is over; then, until `LATE`, a line for each
    /// that runs after all, or turns out not to. A multiplexer that does not answer is asked
    /// again at the next look.
    async fn comeback_report(&self, now: DateTime<Utc>) -> Option<String> {
        let up = load(&self.cfg.data_dir)?;
        let before = up.before?;
        if !before.said && now - before.at < WAIT {
            return None;
        }
        if before.said && now - before.at >= LATE {
            self.comeback_keep(before.at, |_| false);
            return None;
        }
        let state = self.view().ok()?.state.clone();
        let listed = herdr_call(&self.cfg.mux, "agent.list", json!({}))
            .await
            .ok()?;
        let rows: Vec<&Value> = listed["agents"].as_array()?.iter().collect();
        let mut all = Vec::new();
        let mut later = Vec::new();
        // Who is still looked at, and whether it is not known to run.
        let mut watched = BTreeMap::new();
        for (agent, was) in &before.agents {
            let (runs, spot) = self.comeback_runs(agent, &was.pane, &rows).await;
            if before.said {
                match runs {
                    Runs::Yes => later.push(format!("{agent}: runs after all")),
                    Runs::No if was.unknown => {
                        later.push(format!("{agent}: known now not to run"));
                        watched.insert(agent.clone(), false);
                    }
                    Runs::No => {
                        watched.insert(agent.clone(), false);
                    }
                    Runs::Unknown(_) => {
                        watched.insert(agent.clone(), was.unknown);
                    }
                }
                continue;
            }
            let unknown = matches!(runs, Runs::Unknown(_));
            let verdict = self.would_come_back(&state, agent, runs, spot);
            // Whatever keeps the fleet from starting it, the multiplexer may still get it up.
            if !matches!(verdict, Verdict::Stays(_) | Verdict::Back(Way::Runs)) {
                watched.insert(agent.clone(), unknown);
            }
            all.push(Line {
                rank: rank(&state, agent, &was.tasks),
                agent: agent.clone(),
                verdict,
                blockers: was.blockers.keys().cloned().collect(),
                tasks: was.tasks.clone(),
                at_shell: up.at_shell.contains(agent),
            });
        }
        self.comeback_keep(before.at, |b| {
            b.said = true;
            b.agents.retain(|agent, was| {
                watched.get(agent).is_some_and(|unknown| {
                    was.unknown = *unknown;
                    true
                })
            });
            !b.agents.is_empty()
        });
        if before.said {
            return (!later.is_empty()).then(|| later.join("; "));
        }
        Some(format!(
            "who of the {} agents up under the last multiplexer server would come back (nothing \
             is started; whether a session also runs outside its pane is not looked at here):\n{}",
            before.agents.len(),
            block(all)
        ))
    }

    /// Changes what is kept aside since `at`, read anew: an agent may have ended meanwhile.
    /// `change` returns whether it is still wanted.
    fn comeback_keep(&self, at: DateTime<Utc>, change: impl FnOnce(&mut Before) -> bool) {
        let _file = self.comeback_file.lock().unwrap();
        let Some(mut up) = load(&self.cfg.data_dir) else {
            return;
        };
        let Some(mut before) = up.before.take() else {
            return;
        };
        if before.at != at {
            return;
        }
        if before.said {
            up.before = change(&mut before).then_some(before);
        } else {
            let wanted = change(&mut before);
            up.at_shell.clear();
            up.before = wanted.then_some(before);
        }
        save(&self.cfg.data_dir, &up);
    }

    /// Whether `agent`'s session runs, by the processes of its old pane and of any pane the
    /// multiplexer names that session in, and what its old pane holds.
    async fn comeback_runs(&self, agent: &str, pane: &str, rows: &[&Value]) -> (Runs, Spot) {
        let record = match crate::starts::read(&self.cfg.data_dir, agent) {
            Read::Found(r) => r,
            // Its verdict does not get as far as asking.
            _ => return (Runs::No, Spot::Taken),
        };
        let session = record.fleet_session.as_deref();
        let elsewhere = rows.iter().filter_map(|r| {
            let other = r["pane_id"].as_str()?;
            (other != pane && session.is_some() && super::presence::session_of(r) == session)
                .then_some(other)
        });
        let unknown = |why: String| (Runs::Unknown(why), Spot::Taken);
        for other in elsewhere {
            match self.front(other, &record.kind).await {
                Some(Front::Program(_)) => return (Runs::Yes, Spot::Taken),
                Some(Front::Behind) => {
                    return unknown(format!(
                        "a program of its kind is in pane {other} behind another command"
                    ));
                }
                Some(Front::Shell | Front::Other) => {}
                None => return unknown(format!("the processes of pane {other} cannot be read")),
            }
        }
        match self.cfg.mux.lists(pane).await {
            Ok(true) => {}
            Ok(false) => return (Runs::No, Spot::Taken),
            Err(_) => {
                return unknown("the multiplexer does not say whether its pane is there".into());
            }
        }
        let front = self.front(pane, &record.kind).await;
        match front {
            None => return unknown("its pane's processes cannot be read".into()),
            Some(Front::Shell) => return (Runs::No, Spot::Shell),
            Some(Front::Other) => return (Runs::No, Spot::Taken),
            Some(Front::Program(_) | Front::Behind) => {}
        }
        // A program of its kind is there: not its own only if the pane is another agent's.
        let row = rows.iter().find(|r| r["pane_id"] == pane);
        let name = row.and_then(|r| r["name"].as_str().filter(|n| !n.is_empty()));
        if name.is_some_and(|n| self.agent_id(n) != agent) {
            return (Runs::No, Spot::Taken);
        }
        if front == Some(Front::Behind) {
            return unknown("a program of its kind is in its pane behind another command".into());
        }
        let mut said = row.and_then(|r| super::presence::session_of(r).map(str::to_string));
        if said.is_none()
            && let Ok(Some(run)) = self.in_pane(pane).await
        {
            said = crate::program::start::resumed(&run.kind, &run.args).map(str::to_string);
        }
        match said {
            Some(said) if Some(said.as_str()) == session => (Runs::Yes, Spot::Taken),
            // The record takes a new session only on the next scan.
            Some(_) => unknown("its pane runs another session than the record".into()),
            None => unknown("a program runs in its pane and names no session".into()),
        }
    }

    /// What `server` lists as running is who is up under it.
    pub(super) fn comeback_listed(&self, server: ServerId, mut agents: BTreeMap<String, String>) {
        in_panes(&self.cfg.mux, &mut agents);
        let _file = self.comeback_file.lock().unwrap();
        let Some(was) = load(&self.cfg.data_dir) else {
            return;
        };
        // Another server's list the look has not taken, as when its read failed: not to be
        // written over. The next re-read's look takes it.
        if was.server.as_ref().is_some_and(|s| *s != server) && !was.agents.is_empty() {
            return;
        }
        let now = Up {
            server: Some(server),
            agents,
            ..was
        };
        save(&self.cfg.data_dir, &now);
    }

    /// `agent` ended while its server lived: it is not one to come back.
    pub(super) fn comeback_ended(&self, agent: &str) {
        let _file = self.comeback_file.lock().unwrap();
        let Some(mut up) = load(&self.cfg.data_dir) else {
            return;
        };
        let kept = up.before.as_mut().and_then(|b| b.agents.remove(agent));
        if up.agents.remove(agent).is_some() || kept.is_some() {
            save(&self.cfg.data_dir, &up);
        }
    }

    /// `agent` was booked lost at its shell.
    pub(super) fn comeback_at_shell(&self, agent: &str) {
        let _file = self.comeback_file.lock().unwrap();
        let Some(mut up) = load(&self.cfg.data_dir) else {
            return;
        };
        if up.at_shell.insert(agent.to_string()) {
            save(&self.cfg.data_dir, &up);
        }
    }

    /// The files a verdict is read from, as this host has them.
    fn files<R>(&self, ask: impl FnOnce(&Files) -> R) -> R {
        let checkouts = self.cfg.checkouts_now().map_err(|e| format!("{e:#}"));
        let sessions = self.sessions.lock().unwrap().clone();
        ask(&Files {
            data: &self.cfg.data_dir,
            config: self.cfg.config_dir.as_deref(),
            checkouts: &checkouts,
            sessions: &sessions,
        })
    }

    fn would_come_back(&self, state: &State, agent: &str, runs: Runs, spot: Spot) -> Verdict {
        self.files(|f| f.verdict(state, agent, runs, spot))
    }
}

/// What a verdict is read from, besides the log: the host's files, read and never written.
struct Files<'a> {
    data: &'a Path,
    config: Option<&'a Path>,
    checkouts: &'a Result<BTreeMap<String, PathBuf>, String>,
    sessions: &'a BTreeMap<String, Session>,
}

impl Files<'_> {
    /// Whether something else than the proved session was last seen under `agent`'s name: what
    /// the multiplexer named (`sessions.json`), or a status line written since the start.
    fn moved_on(&self, agent: &str, record: &Record) -> bool {
        let Some(proved) = &record.fleet_session else {
            return false;
        };
        self.sessions.get(agent).is_some_and(|s| s.id != *proved)
            || crate::context_snapshot::read_session(self.data, agent)
                .is_some_and(|s| record.at.is_none_or(|at| s.read_at > at) && s.session != *proved)
    }

    fn verdict(&self, state: &State, agent: &str, runs: Runs, spot: Spot) -> Verdict {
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
        let record = crate::starts::read(self.data, agent);
        let found = match &record {
            Read::Found(r) => Some(r),
            _ => None,
        };
        let profile = found.and_then(|r| match &r.source {
            Source::Profile { profile, repo } => match self.checkouts {
                Ok(c) => profile_checked_in(self.config, c, &r.kind, profile, repo).err(),
                Err(e) => Some(format!("its profile cannot be read: {e}")),
            },
            _ => None,
        });
        let seat = match found.map(|r| &r.source) {
            Some(Source::Coordinator) => may_start_coordinator(self.data),
            _ => MayStart::Yes,
        };
        decide(&Facts {
            ended,
            record: &record,
            profile,
            resumes: found.is_some_and(|r| crate::program::start::can_resume(&r.kind)),
            seat,
            runs,
            moved: found.is_some_and(|r| self.moved_on(agent, r)),
            spot,
        })
    }
}

/// `doctor --comeback`: who of the agents up on `host` would come back if the multiplexer's
/// server ended now. The same verdicts and order as the host's block; asked as if nothing ran,
/// each in a new pane. Writes nothing and calls nothing.
pub(crate) fn would_come_back_now(
    data: &Path,
    config: Option<&Path>,
    host: &str,
    state: &State,
) -> String {
    let mut notes = Vec::new();
    let checkouts = crate::fleet_config::served(data, config).map_err(|e| format!("{e:#}"));
    let sessions = read_sessions(data).unwrap_or_else(|e| {
        notes.push(format!(
            "{e}: a session seen after a proved one is noticed by its status line only"
        ));
        BTreeMap::new()
    });
    let files = Files {
        data,
        config,
        checkouts: &checkouts,
        sessions: &sessions,
    };
    let (mut back, mut held, mut left) = (0, 0, 0);
    let mut lines = Vec::new();
    for (agent, up) in state.agents.iter() {
        let chat = up.pane.as_deref().is_some_and(crate::mux::chat_pane);
        if up.host != host || chat {
            continue;
        }
        let verdict = files.verdict(state, agent, Runs::No, Spot::Taken);
        match &verdict {
            Verdict::Back(_) => back += 1,
            Verdict::Cannot(_) => held += 1,
            Verdict::Stays(_) => left += 1,
        }
        let tasks = open_tasks(state, agent);
        let blockers = state.blockers.iter().filter_map(|(id, b)| {
            let of = b.task.as_ref().is_some_and(|t| tasks.contains(t));
            of.then(|| id.clone())
        });
        lines.push(Line {
            rank: rank(state, agent, &tasks),
            agent: agent.clone(),
            verdict,
            blockers: blockers.collect(),
            tasks,
            at_shell: false,
        });
    }
    notes.push(format!(
        "if the multiplexer's server ended now, who of the {} agents up on {host} would come \
         back (nothing is started or written; asked as if nothing ran and each got a new pane):",
        lines.len()
    ));
    if !lines.is_empty() {
        notes.push(block(lines));
    }
    notes.push(format!(
        "sums: {back} come back, {held} held, {left} rightly left"
    ));
    notes.join("\n")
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
fn rank(state: &State, agent: &str, tasks: &[String]) -> Rank {
    match state.roles.get(agent).map(|r| r.level) {
        Some(Level::RootCoordinator) => Rank::Coordinator,
        Some(Level::DomainLead) => Rank::Lead,
        _ if !tasks.is_empty() => Rank::Working,
        _ => Rank::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::*;
    use crate::starts::{Origin, Record};

    const AGENT: &str = "agent:h/s/a";

    #[test]
    fn a_chat_is_not_one_of_those_up_under_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let mux = Mux::herdr("/unused").with_seat(dir.path(), "s", "i");
        let mut agents: BTreeMap<String, String> = [
            ("seat", "t3seat"),
            ("chat", "t3chat-abc"),
            ("pane", "w1:p1"),
        ]
        .map(|(a, p)| (a.to_string(), p.to_string()))
        .into();
        in_panes(&mux, &mut agents);
        assert_eq!(agents.keys().collect::<Vec<_>>(), ["pane"]);
    }

    #[tokio::test]
    async fn another_servers_list_is_not_written_over_before_it_was_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        let of = |a: &str| BTreeMap::from([(a.to_string(), "w:1".to_string())]);
        let last = Up {
            server: Some(ServerId::other()),
            agents: of(AGENT),
            ..Default::default()
        };
        save(&data, &last);
        host.comeback_listed(server.clone(), of("agent:h/s/b"));
        assert_eq!(load(&data), Some(last));
        let state = host.view().unwrap().state.clone();
        host.comeback_look(&state, &server);
        host.comeback_listed(server.clone(), of("agent:h/s/b"));
        let now = load(&data).unwrap();
        assert_eq!((now.server, now.agents), (Some(server), of("agent:h/s/b")));
        assert!(now.before.is_some_and(|b| b.agents.contains_key(AGENT)));
    }

    /// `/clear` and a crash before the new session is proved: the record's is the old one.
    #[tokio::test]
    async fn a_session_seen_after_the_proved_one_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let row = |session: &str| json!({ "name": "a", "agent": "claude", "agent_session": { "value": session } });
        let record = |at| Record {
            fleet_session: Some("old".into()),
            at: Some(at),
            ..Default::default()
        };
        let started = Utc::now() - TimeDelta::hours(1);
        host.agent_up("w:1", &row("old")).await;
        assert!(!host.files(|f| f.moved_on(AGENT, &record(started))));
        host.agent_up("w:1", &row("new")).await;
        assert!(host.files(|f| f.moved_on(AGENT, &record(started))));

        // By the status line alone, and only one written since the start.
        host.agent_up("w:1", &row("old")).await;
        let line = json!({ "session_id": "new" });
        crate::context_snapshot::store_session(&data, AGENT, &line, || Some(1));
        assert!(host.files(|f| f.moved_on(AGENT, &record(started))));
        assert!(!host.files(|f| f.moved_on(AGENT, &record(Utc::now() + TimeDelta::seconds(1)))));
    }

    /// Every file under `dir` with its bytes and time.
    fn files_of(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
        let mut all = BTreeMap::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                all.extend(files_of(&e.path()));
            } else {
                let at = e.metadata().unwrap().modified().unwrap();
                all.insert(e.path(), (std::fs::read(e.path()).unwrap(), at));
            }
        }
        all
    }

    #[tokio::test]
    async fn who_would_come_back_now_is_the_blocks_verdict_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        host.agent_up("w:1", &json!({ "name": "a", "agent": "claude" }))
            .await;
        crate::starts::save(
            &data,
            &Record {
                agent: AGENT.into(),
                kind: "claude".into(),
                origin: Origin::Fleet,
                fleet_session: Some("s".into()),
                mux: "herdr".into(),
                ..Default::default()
            },
        );
        // Files the host would put aside, were it the one reading.
        for name in ["sessions.json", UP] {
            std::fs::write(data.join(name), "torn").unwrap();
        }
        let state = host.view().unwrap().state.clone();
        let was = files_of(&data);
        let got = would_come_back_now(&data, None, "h", &state);
        assert_eq!(files_of(&data), was);
        assert!(got.contains("sessions.json cannot be read"), "{got}");
        let Verdict::Cannot(why) = host.would_come_back(&state, AGENT, Runs::No, Spot::Taken)
        else {
            panic!("its record says not what it was started from");
        };
        assert!(
            got.contains(&format!("{AGENT} (no open work): NOT: {why}")),
            "{got}"
        );
        assert!(
            got.ends_with("sums: 0 come back, 1 held, 0 rightly left"),
            "{got}"
        );
    }

    #[test]
    fn only_a_file_that_does_not_parse_is_put_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UP);
        // A read that fails: a folder in the file's place.
        std::fs::create_dir(&path).unwrap();
        assert_eq!(load(dir.path()), None);
        save(dir.path(), &Up::default());
        assert!(path.is_dir(), "not saved over, not moved");
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "torn").unwrap();
        assert_eq!(load(dir.path()), Some(Up::default()));
        assert!(path.with_extension("unread").exists() && !path.exists());
    }

    #[tokio::test]
    async fn another_server_is_answered_late_with_who_was_up_under_the_last_one() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let up = || load(&data).unwrap().agents;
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

        let state = host.view().unwrap().state.clone();
        host.comeback_look(&state, &server);
        assert_eq!(load(&data).unwrap().before, None);
        host.comeback_look(&state, &ServerId::other());
        let now = Utc::now();
        assert_eq!(host.comeback_report(now).await, None, "too early");
        host.comeback_at_shell(AGENT);
        let got = host.comeback_report(now + WAIT).await.unwrap();
        assert!(
            got.contains("agent:h/s/a (no open work): NOT: it has no start record"),
            "{got}"
        );
        assert!(got.contains("a person may have ended it"), "{got}");
        assert!(got.contains("outside its pane is not looked at"), "{got}");
        // It cannot be started, and may still be brought up: looked at again.
        assert!(load(&data).unwrap().before.is_some_and(|b| b.said));

        // By the processes, whatever the multiplexer calls the pane.
        let record = Record {
            agent: AGENT.into(),
            kind: "claude".into(),
            origin: Origin::Fleet,
            fleet_session: Some("ses".into()),
            ..Default::default()
        };
        crate::starts::save(&data, &record);
        fake.shell_pids.lock().unwrap().insert("w:1".into(), 5);
        let row = json!({ "pane_id": "w:1", "agent_session": { "value": "ses" } });
        let other = json!({ "pane_id": "w:1", "agent_session": { "value": "another" } });
        *fake.bare.lock().unwrap() = vec![json!({ "pane_id": "w:1" })];
        let runs = async |front: Option<u64>, rows: &[&Value]| {
            *fake.front.lock().unwrap() = front;
            host.comeback_runs(AGENT, "w:1", rows).await
        };
        assert_eq!(runs(None, &[&row]).await, (Runs::No, Spot::Shell));
        assert_eq!(runs(Some(7), &[&row]).await, (Runs::Yes, Spot::Taken));
        let unknown = |got: (Runs, Spot), part: &str| {
            let why = matches!(&got.0, Runs::Unknown(why) if why.contains(part));
            assert!(why, "{part}: {got:?}");
        };
        // After a `/clear` the record still says the old session.
        unknown(runs(Some(7), &[&other]).await, "another session");
        let theirs = json!({ "pane_id": "w:1", "name": "b" });
        assert_eq!(runs(Some(7), &[&theirs]).await, (Runs::No, Spot::Taken));
        // Behind a wrapper, in its own pane and in one herdr names its session in.
        *fake.wrapped.lock().unwrap() = true;
        unknown(runs(Some(7), &[&row]).await, "behind another command");
        let moved = json!({ "pane_id": "w:2", "agent_session": { "value": "ses" } });
        unknown(runs(Some(7), &[&moved]).await, "pane w:2 behind");
        *fake.wrapped.lock().unwrap() = false;
        assert!(matches!(runs(Some(7), &[]).await.0, Runs::Unknown(_)));
        fake.shell_pids.lock().unwrap().clear();
        assert!(matches!(runs(None, &[&row]).await.0, Runs::Unknown(_)));

        // Said once, and again when it turns out to run.
        crate::starts::save(
            &data,
            &Record {
                source: Source::Profile {
                    profile: "p".into(),
                    repo: "o/r".into(),
                },
                mux: "herdr".into(),
                ..record.clone()
            },
        );
        host.comeback_listed(server.clone(), listed.clone());
        host.comeback_look(&state, &ServerId::other());
        fake.shell_pids.lock().unwrap().insert("w:1".into(), 5);
        *fake.front.lock().unwrap() = None;
        let now = Utc::now() + WAIT;
        let first = host.comeback_report(now).await.unwrap();
        assert!(first.contains("agent:h/s/a"), "{first}");
        assert!(load(&data).unwrap().before.is_some_and(|b| b.said));
        assert_eq!(host.comeback_report(now).await, None, "nothing new");
        *fake.front.lock().unwrap() = Some(7);
        *fake.list.lock().unwrap() = vec![row.clone()];
        let late = host.comeback_report(now).await.unwrap();
        assert_eq!(late, "agent:h/s/a: runs after all");
        assert_eq!(load(&data).unwrap().before, None);
    }
}
