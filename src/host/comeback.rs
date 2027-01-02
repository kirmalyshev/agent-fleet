//! Who was up under the multiplexer's server and what each held, on disk (#2215), and the list
//! of those to come back when another server answers: `return.json`, each entry a state of
//! `crate::returns`. The answers are `crate::comeback`'s; here are their facts. Starts nothing.
//!
//! The state alone does not do: a down drops the pane and the blockers, and an agent lost to a
//! listing gap of the same server reads like one lost with it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

mod start;

use super::Host;
use super::presence::{Session, read_sessions};
use super::ran::Front;
use super::restart::right::profile_checked_in;
use crate::comeback::{Facts, Line, Rank, Runs, Spot, Verdict, Way, block, decide};
use crate::event::Level;
use crate::mux::{Mux, ServerId, herdr_call};
use crate::presence::Life;
use crate::returns::{Blocked, Entry, Holds, State as Return, anew};
use crate::seat::{MayStart, may_start_coordinator};
use crate::starts::{Read, Record, Source};
use crate::state::{AskState, State};

/// The server, the agents it listed, each with its pane, and what each held.
const UP: &str = "mux-up.json";
/// Those to come back.
const LIST: &str = "return.json";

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
    holds: BTreeMap<String, Holds>,
    /// Booked lost at their shells, for the list still to be made.
    at_shell: BTreeSet<String>,
    /// Ended while the server lived, each with the log's session of it, until its down is in the
    /// log or it is up anew: the log still has it as up when the hub was away.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    ended: BTreeMap<String, String>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct List {
    /// When the server it was made for was seen.
    at: DateTime<Utc>,
    server: Option<ServerId>,
    /// The first answer is given.
    said: bool,
    agents: BTreeMap<String, Entry>,
    /// What the return waits for before its next start.
    waiting: Option<start::Waiting>,
    /// When the last start was made.
    last_start: Option<DateTime<Utc>>,
    /// The last starts, the newest last: a host that restarts in the middle still counts them.
    starts: Vec<start::Started>,
    /// Why the return starts slowly now, when it does for a start that came to nothing.
    braked: Option<String>,
    /// The one card of this crash was raised.
    carded: bool,
}

/// Whether the read that fails now was said.
static UNREAD_SAID: AtomicBool = AtomicBool::new(false);

/// A file of these; none is empty. One that was read and does not parse is said and put aside,
/// so that it stays for a person to look at. `None` when it cannot be read just now, as on a
/// machine out of file handles: nothing is changed then, and it is not saved over.
fn load<T: DeserializeOwned + Default>(data: &Path, file: &str) -> Option<T> {
    let path = data.join(file);
    let text = match std::fs::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(T::default()),
        Err(e) => {
            if !UNREAD_SAID.swap(true, Ordering::Relaxed) {
                eprintln!("agent-fleet host: {}: {e}: left as it is", path.display());
            }
            return None;
        }
    };
    UNREAD_SAID.store(false, Ordering::Relaxed);
    let why = match serde_json::from_slice(&text) {
        Ok(read) => return Some(read),
        Err(e) => e,
    };
    let aside = path.with_extension("unread");
    let kept = match std::fs::rename(&path, &aside) {
        Ok(()) => format!("; it is kept as {}", aside.display()),
        Err(_) => String::new(),
    };
    eprintln!(
        "agent-fleet host: {}: {why}: what it held is not known{kept}",
        path.display()
    );
    Some(T::default())
}

/// Synced before it takes the old one's place: it is what is left after a crash. Its owner's
/// only, as it holds what blockers say. Whether the file now holds `now`.
fn save<T: Serialize + DeserializeOwned + Default + PartialEq>(
    data: &Path,
    file: &str,
    now: &T,
) -> bool {
    match load::<T>(data, file) {
        None => return false,
        Some(was) if was == *now => return true,
        Some(_) => {}
    }
    let path = data.join(file);
    let tmp = path.with_extension("tmp");
    let written = serde_json::to_vec_pretty(now)
        .map_err(std::io::Error::from)
        .and_then(|b| {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            std::io::Write::write_all(&mut f, &b)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &path)
        });
    if let Err(e) = &written {
        eprintln!("agent-fleet host: {}: {e}", path.display());
    }
    written.is_ok()
}

/// Takes out what sits in no pane of `mux`: a chat does not end with its server (#2421).
fn in_panes(mux: &Mux, agents: &mut BTreeMap<String, String>) {
    agents.retain(|_, pane| mux.has_processes(pane));
}

/// After `LATE`, how often an entry that is still open is looked at: it ends when its agent
/// runs again, also when a person started it.
const LOOK_AGAIN: TimeDelta = TimeDelta::minutes(1);

/// How long an entry of an agent the log has forgotten stays, to be said.
const FORGOTTEN_KEPT: TimeDelta = TimeDelta::days(7);

/// Why the log says `agent` is not one to come back, however it got onto a list.
fn ended(state: &State, agent: &str, now: DateTime<Utc>) -> Option<&'static str> {
    if state.life(agent, now) == Life::Retired {
        Some("retired")
    } else if !state.agents.contains_key(agent) && state.agents.ended_otherwise(agent) {
        Some("it ended before the server did")
    } else {
        None
    }
}

/// The log's session of `agent`, while the log has it as up.
fn logged_session(state: &State, agent: &str) -> Option<String> {
    state.agents.get(agent).map(|a| a.session.clone())
}

/// A move the look came to, for the attempt it saw.
struct Found {
    agent: String,
    attempt: u32,
    to: Return,
    unknown: bool,
}

impl Host {
    /// What `agent` holds now: its open tasks and their open blockers.
    fn comeback_holds(&self, state: &State, agent: &str) -> Holds {
        let tasks = open_tasks(state, agent);
        let blockers = state.blockers.iter().filter_map(|(id, b)| {
            let task = b.task.clone().filter(|t| tasks.contains(t))?;
            let blocked = Blocked {
                task,
                what: b.what.clone(),
                by: b.by.clone(),
                owner: b.owner.clone(),
                until: b.unblocks_when.clone(),
                wake_at: b.wake_at,
            };
            Some((id.clone(), blocked))
        });
        Holds {
            blockers: blockers.collect(),
            tasks,
        }
    }

    /// A blocker that was resolved does not come back with the list; one a down dropped does.
    fn unresolved(&self, holds: &mut Holds) {
        let resolved = self.resolved.lock().unwrap();
        holds.blockers.retain(|id, _| !resolved.contains(id));
    }

    /// Before a listing's downs are written: when another server answers than the one that
    /// listed who was up, the list is made anew from them.
    pub(super) fn comeback_look(&self, server: &ServerId) {
        // Folds what is new, so that a blocker resolved since the last listing is known.
        let view = self.view().ok();
        let _file = self.comeback_file.lock().unwrap();
        let data = &self.cfg.data_dir;
        let (Some(mut up), Some(mut list)) = (load::<Up>(data, UP), load::<List>(data, LIST))
        else {
            return;
        };
        if up.server.as_ref().is_none_or(|s| s == server) {
            return;
        }
        if let Some(view) = &view {
            self.comeback_unwritten(&view.state, server, &mut up, &mut list);
        }
        if up.agents.is_empty() && list.agents.is_empty() {
            return;
        }
        let under = std::mem::take(&mut up.agents).into_iter();
        let under = under.map(|(agent, pane)| {
            let mut holds = up.holds.remove(&agent).unwrap_or_default();
            self.unresolved(&mut holds);
            (agent, (pane, holds))
        });
        let mut agents = anew(list.agents, under.collect(), Utc::now());
        for (agent, entry) in &mut agents {
            entry.at_shell |= up.at_shell.contains(agent);
        }
        eprintln!(
            "agent-fleet host: another multiplexer server answers; in {} s the log says who of \
             the {} agents on the list would come back",
            WAIT.num_seconds(),
            agents.len()
        );
        // The list first: a host that ends between the two makes it again.
        let list = List {
            at: Utc::now(),
            server: Some(server.clone()),
            said: false,
            agents,
            ..List::default()
        };
        // Not on disk: who is up stays as it was, and the next re-read makes the list.
        if !save(data, LIST, &list) {
            return;
        }
        up.server = Some(server.clone());
        up.holds.clear();
        up.at_shell.clear();
        save(data, UP, &up);
    }

    /// Adds to `up` those the log has as up here and no listing has written there yet: one that
    /// came up since the last listing, or was renamed since. Their downs are not written yet.
    /// One seen under `server`, the new one, was not lost with the old.
    fn comeback_unwritten(&self, state: &State, server: &ServerId, up: &mut Up, list: &mut List) {
        let prefix = self.agent_id("");
        let now = Utc::now();
        let here = state.agents.iter().filter(|(agent, a)| {
            a.host == self.cfg.host
                && agent.starts_with(&prefix)
                && ended(state, agent, now).is_none()
                && up.ended.get(*agent) != Some(&a.session)
        });
        let mut logged: BTreeMap<String, String> = here
            .filter_map(|(agent, a)| Some((agent.clone(), a.pane.clone()?)))
            .collect();
        in_panes(&self.cfg.mux, &mut logged);
        logged.retain(|agent, pane| {
            let servers = self.pane_servers.lock().unwrap();
            let anew = servers.get(pane) == Some(server);
            drop(servers);
            !anew
                || self
                    .panes
                    .read()
                    .running(pane)
                    .is_none_or(|l| l.agent != *agent)
        });
        for (agent, pane) in logged {
            // Under its name of now alone, also where a file still has the one before.
            // A pane's own id as a name leaves no trace in the log: the same pane says it.
            let listed = up.agents.iter().filter(|(_, at)| **at == pane);
            let gone = listed.filter(|(old, _)| !state.agents.contains_key(old));
            let mut olds: BTreeSet<String> = gone.map(|(old, _)| old.clone()).collect();
            olds.extend(state.scratch_names(&agent).map(String::from));
            olds.remove(&agent);
            for old in &olds {
                if up.agents.remove(old).is_some() {
                    up.holds.remove(old);
                }
                if up.at_shell.remove(old) {
                    up.at_shell.insert(agent.clone());
                }
                if let Some(entry) = list.agents.remove(old) {
                    list.agents.entry(agent.clone()).or_insert(entry);
                }
            }
            if !up.agents.contains_key(&agent) {
                let holds = self.comeback_holds(state, &agent);
                up.holds.insert(agent.clone(), holds);
                up.agents.insert(agent, pane);
            }
        }
    }

    /// Logs what is new to say of the list.
    pub(super) async fn comeback_due(&self, now: DateTime<Utc>) {
        if let Some(report) = self.comeback_report(now).await {
            eprintln!("agent-fleet host: {report}");
        }
    }

    /// Looks at each entry and writes where it stands now. The answer on the whole list once
    /// `WAIT` is over; then, until `LATE`, a line for each that runs after all, or turns out not
    /// to. A multiplexer that does not answer is asked again at the next look.
    async fn comeback_report(&self, now: DateTime<Utc>) -> Option<String> {
        let data = &self.cfg.data_dir;
        let list = load::<List>(data, LIST)?;
        if list.agents.is_empty() {
            return None;
        }
        let state = self.view().ok()?.state.clone();
        // The log's end of an agent holds at every look, whenever it came.
        let mut found: Vec<Found> = Vec::new();
        for (agent, e) in &list.agents {
            if let Some(why) = ended(&state, agent, now)
                && !matches!(e.state, Return::Back | Return::Left(_))
            {
                found.push(Found {
                    agent: agent.clone(),
                    attempt: e.attempt,
                    to: Return::Left(why.into()),
                    unknown: false,
                });
            }
        }
        let first = !list.said && now - list.at >= WAIT;
        let again = list.said && self.comeback_look_due(list.at, now);
        let mut all = Vec::new();
        let mut later = Vec::new();
        if first || again {
            let listed = herdr_call(&self.cfg.mux, "agent.list", json!({}))
                .await
                .ok()?;
            let rows: Vec<&Value> = listed["agents"].as_array()?.iter().collect();
            let named = self.cfg.mux.server().await.is_ok();
            for (agent, e) in &list.agents {
                // The first answer names everybody, so that a wrong end is seen.
                let now_in = found.iter().find(|f| f.agent == *agent);
                if let Return::Left(why) = now_in.map_or(&e.state, |f| &f.to) {
                    if first {
                        let verdict = Verdict::Cannot(why.clone());
                        all.push(self.comeback_line(&state, agent, e, verdict));
                    }
                    continue;
                }
                let lost = e.start_lost(self.up_since, now);
                let open = lost || matches!(e.state, Return::Wanted | Return::Held(_));
                let given = matches!(e.state, Return::GivenUp(_));
                if !open && !given {
                    if first {
                        let verdict = match e.state {
                            Return::Unlisted | Return::Back => Verdict::Back(Way::Runs),
                            _ => Verdict::Cannot("a start of it is under way".into()),
                        };
                        all.push(self.comeback_line(&state, agent, e, verdict));
                    }
                    continue;
                }
                let (runs, spot) = if named {
                    self.comeback_runs(agent, &e.pane, &rows).await
                } else {
                    (Runs::Unknown("server not known".into()), Spot::Taken)
                };
                let unknown = matches!(runs, Runs::Unknown(_));
                // One given up runs at a dialog, say: back only once its prompt is seen.
                let away = given && (runs != Runs::Yes || self.comeback_no_prompt(&e.pane).await);
                if again {
                    match runs {
                        Runs::Yes if !away => later.push(format!("{agent}: runs after all")),
                        Runs::No if e.unknown => {
                            later.push(format!("{agent}: known now not to run"))
                        }
                        _ => {}
                    }
                }
                let verdict = match &e.state {
                    Return::GivenUp(why) if away => Verdict::Cannot(format!("given up: {why}")),
                    _ => self.would_come_back(&state, agent, runs, spot),
                };
                let to = match &verdict {
                    // One this list started is back by its own pane's proof alone.
                    Verdict::Back(Way::Runs)
                        if e.typed && !self.comeback_proved(agent, &e.pane).await =>
                    {
                        Some(Return::Held(
                            "its session runs outside the pane it was started in, or without \
                             the fleet's settings"
                                .into(),
                        ))
                    }
                    Verdict::Back(Way::Runs) => Some(Return::Unlisted),
                    _ if given => None,
                    Verdict::Back(_) if e.typed => Some(Return::GivenUp(
                        "its line was typed and nothing runs; it is not typed again".into(),
                    )),
                    // A start that typed nothing waits its while, with its reason.
                    Verdict::Back(_) if e.not_before.is_some_and(|t| t > now) => None,
                    Verdict::Back(_) => Some(Return::Wanted),
                    Verdict::Cannot(why) => Some(Return::Held(why.clone())),
                    Verdict::Stays(why) => Some(Return::Left(why.clone())),
                };
                if let Some(to) = to {
                    found.push(Found {
                        agent: agent.clone(),
                        attempt: e.attempt,
                        to,
                        unknown,
                    });
                }
                if first {
                    all.push(self.comeback_line(&state, agent, e, verdict));
                }
            }
        }
        self.comeback_write(&state, &list, found, first, now);
        if first {
            let count = all.len();
            return Some(format!(
                "who of the {count} agents on the list would come back (nothing is started; \
                 whether a session also runs outside its pane is not looked at here):\n{}",
                block(all)
            ));
        }
        (!later.is_empty()).then(|| later.join("; "))
    }

    /// Whether the open entries of the list made at `at` are to be looked at now.
    fn comeback_look_due(&self, at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        let mut last = self.comeback_looked.lock().unwrap();
        let due = now - at < LATE || last.is_none_or(|t| now - t >= LOOK_AGAIN);
        if due {
            *last = Some(now);
        }
        due
    }

    /// Whether an agent's program is in `pane` and not seen at its prompt, or the pane does not
    /// say. One that runs in another pane is not asked.
    async fn comeback_no_prompt(&self, pane: &str) -> bool {
        match self.in_pane(pane).await {
            Ok(Some(run)) => !self.prompt_shows(pane, &run.kind).await,
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// The pane's program resumes the record's session with the fleet's settings.
    async fn comeback_proved(&self, agent: &str, pane: &str) -> bool {
        let Read::Found(r) = crate::starts::read(&self.cfg.data_dir, agent) else {
            return false;
        };
        let Ok(Some(run)) = self.in_pane(pane).await else {
            return false;
        };
        r.fleet_session.is_some()
            && run.session == r.fleet_session
            && r.settings_file()
                .is_some_and(|f| crate::starts::loads(&run.args, f))
    }

    fn comeback_line(&self, state: &State, agent: &str, e: &Entry, verdict: Verdict) -> Line {
        let mut holds = e.holds.clone();
        self.unresolved(&mut holds);
        Line {
            rank: rank(state, agent, &holds),
            agent: agent.to_string(),
            verdict,
            blockers: holds.blockers.into_keys().collect(),
            tasks: holds.tasks,
            at_shell: e.at_shell,
        }
    }

    /// Writes what a look found into the list as it is now, `seen` being the one it looked at,
    /// and drops the entries that are over.
    fn comeback_write(
        &self,
        state: &State,
        seen: &List,
        found: Vec<Found>,
        said: bool,
        now: DateTime<Utc>,
    ) {
        let _file = self.comeback_file.lock().unwrap();
        let Some(mut list) = load::<List>(&self.cfg.data_dir, LIST) else {
            return;
        };
        for f in found {
            let Some(e) = list.agents.get_mut(&f.agent) else {
                continue;
            };
            if e.state == f.to && e.attempt == f.attempt {
                e.unknown = f.unknown;
                continue;
            }
            match e.to(f.to, f.attempt, now) {
                Ok(()) => {
                    e.unknown = f.unknown;
                    // As one the step gives up: found by a look, it is said here alone.
                    if let Return::GivenUp(why) = &e.state {
                        eprintln!("agent-fleet host: the return of {}: {why}", f.agent);
                    }
                }
                Err(why) => eprintln!(
                    "agent-fleet host: the return of {}: a move not taken ({why:?})",
                    f.agent
                ),
            }
        }
        list.agents.retain(|agent, e| {
            self.unresolved(&mut e.holds);
            let kept = state.agents.contains_key(agent)
                || state.agents.lost_kept(agent, now)
                || (!state.agents.ended_otherwise(agent) && now - e.since < FORGOTTEN_KEPT);
            !e.over(kept, now)
        });
        // A list made anew while this one was looked at is still to be answered.
        list.said |= said && list.at == seen.at;
        save(&self.cfg.data_dir, LIST, &list);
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

    /// What `server` lists as running is who is up under it, with what each holds.
    pub(super) fn comeback_listed(&self, server: ServerId, mut agents: BTreeMap<String, String>) {
        in_panes(&self.cfg.mux, &mut agents);
        let Ok(view) = self.view() else { return };
        let _file = self.comeback_file.lock().unwrap();
        let Some(was) = load::<Up>(&self.cfg.data_dir, UP) else {
            return;
        };
        // Another server's list the look has not taken, as when its read failed: not to be
        // written over. The next re-read's look takes it.
        if was.server.as_ref().is_some_and(|s| *s != server) && !was.agents.is_empty() {
            return;
        }
        let holds = agents
            .keys()
            .map(|a| (a.clone(), self.comeback_holds(&view.state, a)));
        let holds = holds.collect();
        let mut at_shell = was.at_shell;
        at_shell.retain(|a| !agents.contains_key(a));
        let mut ended = was.ended;
        let quit = at_shell.iter();
        ended.extend(quit.filter_map(|a| Some((a.clone(), logged_session(&view.state, a)?))));
        ended.retain(|a, session| {
            !agents.contains_key(a) && logged_session(&view.state, a).as_ref() == Some(session)
        });
        let mut now = Up {
            server: Some(server),
            holds,
            agents,
            at_shell,
            ended,
        };
        // Who is up is on disk before an entry stops being one on its way.
        if save(&self.cfg.data_dir, UP, &now) {
            self.comeback_named(&view.state, &mut now);
        }
    }

    /// Takes what a listing of the list's own server says of those back and not yet listed.
    /// One it does not name may only not be there yet, unless it was booked at its shell.
    fn comeback_named(&self, state: &State, up: &mut Up) {
        let data = &self.cfg.data_dir;
        let Some(mut list) = load::<List>(data, LIST) else {
            return;
        };
        if list.server != up.server {
            return;
        }
        for (agent, e) in &mut list.agents {
            if e.state != Return::Unlisted {
                continue;
            }
            let to = if up.agents.contains_key(agent) {
                Return::Back
            } else if e.at_shell {
                let session = logged_session(state, agent);
                up.ended.extend(session.map(|s| (agent.clone(), s)));
                Return::Left("it ended at its shell while the server lived".into())
            } else {
                continue;
            };
            let _ = e.to(to, e.attempt, Utc::now());
        }
        save(data, UP, up);
        save(data, LIST, &list);
    }

    /// Just before the host writes `agent`'s down: what it holds, while it still does.
    pub(super) fn comeback_down(&self, agent: &str) {
        let Ok(view) = self.view() else { return };
        if !view.state.agents.contains_key(agent) {
            return;
        }
        let _file = self.comeback_file.lock().unwrap();
        let Some(mut up) = load::<Up>(&self.cfg.data_dir, UP) else {
            return;
        };
        if up.agents.contains_key(agent) {
            let holds = self.comeback_holds(&view.state, agent);
            up.holds.insert(agent.to_string(), holds);
            save(&self.cfg.data_dir, UP, &up);
        }
    }

    /// `agent` ended while its server lived: it is not one to come back.
    pub(super) fn comeback_ended(&self, agent: &str) {
        let view = self.view().ok();
        let session = view.and_then(|v| logged_session(&v.state, agent));
        let _file = self.comeback_file.lock().unwrap();
        let data = &self.cfg.data_dir;
        if let Some(mut up) = load::<Up>(data, UP) {
            up.agents.remove(agent);
            up.holds.remove(agent);
            up.ended.extend(session.map(|s| (agent.to_string(), s)));
            save(data, UP, &up);
        }
        if let Some(mut list) = load::<List>(data, LIST)
            && let Some(e) = list.agents.get_mut(agent)
        {
            let why = "it ended while its server lived";
            // Refused for one that was back or had left: it stays so.
            let _ = e.to(Return::Left(why.into()), e.attempt, Utc::now());
            save(data, LIST, &list);
        }
    }

    /// `agent` was booked lost at its shell.
    pub(super) fn comeback_at_shell(&self, agent: &str) {
        let _file = self.comeback_file.lock().unwrap();
        let data = &self.cfg.data_dir;
        // An entry still on its way takes the mark with it; one that is over is of an earlier
        // crash, and the next list takes the mark from `UP`.
        let mut over = true;
        if let Some(mut list) = load::<List>(data, LIST)
            && let Some(e) = list.agents.get_mut(agent)
        {
            e.at_shell = true;
            // One not yet listed takes it in both, as a listed one does.
            over = matches!(e.state, Return::Unlisted | Return::Back | Return::Left(_));
            save(data, LIST, &list);
        }
        if over
            && let Some(mut up) = load::<Up>(data, UP)
            && up.at_shell.insert(agent.to_string())
        {
            save(data, UP, &up);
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

/// Why herdr would not start `agent` again under its name (#2512), with all it takes to do it by
/// hand: only a name the fleet gave a pane that had none is one, and no rename reaches an agent
/// that is down.
fn name_by_hand(agent: &str, record: &Record) -> Option<String> {
    let why = (record.mux == "herdr")
        .then(|| crate::mux::herdr_name_problem(crate::agent_id::short(agent)))
        .flatten()?;
    let session = record.fleet_session.as_deref()?;
    let fleet = record.args.as_deref().unwrap_or_default();
    let args = crate::program::start::resume_args(&record.kind, session, fleet)?;
    let quote = crate::cmdline::sh_quote;
    let args: Vec<String> = args.iter().map(|a| quote(a)).collect();
    Some(format!(
        "{why}. So it is not started. By hand, in a herdr pane: `cd {} && {} {}`, then \
         `agent-fleet adopt <pane> <new-name>`. In another pane than before that is a new agent: its \
         role and tasks stay with {agent}: hand them over",
        quote(&record.folder),
        record.kind,
        args.join(" ")
    ))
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
        let ended = ended(state, agent, Utc::now());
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
        // Where its program said it keeps this very session; anything else is not known.
        let transcript = found.and_then(|r| {
            let seen = crate::context_snapshot::read_session(self.data, agent)?;
            let kept = seen
                .transcript
                .filter(|_| Some(&seen.session) == r.fleet_session.as_ref())?;
            kept.try_exists().ok()
        });
        let seat = match found.map(|r| &r.source) {
            Some(Source::Coordinator) => may_start_coordinator(self.data),
            _ => MayStart::Yes,
        };
        let name = found.and_then(|r| name_by_hand(agent, r));
        let verdict = decide(&Facts {
            name,
            ended,
            record: &record,
            profile,
            resumes: found.is_some_and(|r| crate::program::start::can_resume(&r.kind)),
            transcript,
            seat,
            runs,
            moved: found.is_some_and(|r| self.moved_on(agent, r)),
            spot,
            gone: matches!(record, Read::Missing)
                .then(|| gone_folder(state, agent))
                .flatten(),
        });
        // An open retire is not an end: it can be refused or withdrawn. It holds meanwhile.
        match verdict {
            v @ (Verdict::Back(Way::Runs) | Verdict::Stays(_)) => v,
            // As when the server comes back only after days: said, not started and not left.
            _ if !state.agents.contains_key(agent)
                && !state.agents.lost_kept(agent, Utc::now()) =>
            {
                Verdict::Cannot("it was lost too long ago for the log to say how it ended".into())
            }
            _ if state.retires_of(agent).any(|r| r.open()) => {
                Verdict::Cannot("a retire of it is open".into())
            }
            v => v,
        }
    }
}

/// The folder `agent` was spawned into or first worked in, when it is proved gone: not there,
/// with the folder above it there.
fn gone_folder(state: &State, agent: &str) -> Option<String> {
    let spawned = crate::state::find_spawn(state, agent)
        .and_then(|s| s.result().filter(|r| r.ok)?.worktree.clone());
    let folder = spawned.or_else(|| state.first_cwd.get(agent).cloned())?;
    let path = Path::new(&folder);
    let above = path
        .parent()
        .is_some_and(|p| matches!(p.try_exists(), Ok(true)));
    (above && matches!(path.try_exists(), Ok(false))).then_some(folder)
}

/// What the return after a crash waits for, if it waits. Reads only.
pub(crate) fn waits(data: &Path) -> Option<String> {
    let list: List = serde_json::from_slice(&std::fs::read(data.join(LIST)).ok()?).ok()?;
    let w = list.waiting?;
    Some(format!(
        "the return after a crash waits for {} since {}",
        w.why,
        w.since.format("%H:%M UTC")
    ))
}

/// Who the return after a crash still means to bring back here. Reads only.
pub(crate) fn still_coming(data: &Path) -> BTreeSet<String> {
    let list = std::fs::read(data.join(LIST)).ok();
    let list: List = list
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let coming =
        |e: &Entry| !matches!(e.state, Return::Back | Return::Left(_) | Return::GivenUp(_));
    (list.agents.into_iter())
        .filter_map(|(agent, e)| coming(&e).then_some(agent))
        .collect()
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
    if let Some(waits) = waits(data) {
        notes.push(waits);
    }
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
        let blockers = blockers.collect();
        let holds = Holds {
            tasks,
            ..Holds::default()
        };
        lines.push(Line {
            rank: rank(state, agent, &holds),
            agent: agent.clone(),
            verdict,
            blockers,
            tasks: holds.tasks,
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
fn rank(state: &State, agent: &str, holds: &Holds) -> Rank {
    match state.roles.get(agent).map(|r| r.level) {
        Some(Level::RootCoordinator) => Rank::Coordinator,
        Some(Level::DomainLead) => Rank::Lead,
        Some(Level::ImplementationLead) => Rank::ImplementationLead,
        _ if !can_go_on(state, agent, holds).is_empty() => Rank::Working,
        _ if !holds.tasks.is_empty() => Rank::Waiting,
        _ => Rank::Other,
    }
}

/// The tasks of `holds` that `agent` can go on with: open, its own, and waiting on no question
/// and no blocker. The one answer for the order of the return and for the turn one back gets.
/// While it is down the log has its tasks without an owner and its blockers not at all, so those
/// in `holds` count: a caller that has given them back leaves them out.
fn can_go_on<'a>(state: &State, agent: &str, holds: &'a Holds) -> Vec<&'a str> {
    let down = !state.agents.contains_key(agent);
    let its_own = |task: &String| {
        state.tasks.get(task).is_some_and(|t| {
            let own = match t.owner() {
                Some(owner) => owner == agent,
                None => down && t.owner_or_last_owner() == Some(agent),
            };
            own && !t.state().is_terminal()
        })
    };
    let asked = |task: &String| {
        state.asks.values().any(|a| {
            let open = match a {
                AskState::Open(a) => a,
                AskState::Passed(p) => &p.ask,
                AskState::Pending(p) => &p.ask,
                AskState::Answered(_) | AskState::Withdrawn(_) => return false,
            };
            open.task.as_ref() == Some(task)
        })
    };
    let blocked = |task: &String| {
        let mut given = state.blockers.values();
        given.any(|b| b.task.as_ref() == Some(task))
            || holds.blockers.values().any(|b| b.task == *task)
    };
    let tasks = holds.tasks.iter();
    tasks
        .filter(|t| its_own(t) && !asked(t) && !blocked(t))
        .map(String::as_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        Actor, ActorKind, AgentDown, AgentRenamed, AgentState, AgentUp, BlockerRaised,
        BlockerResolved, Envelope, Known, RetireRequested, TaskAssigned, TaskCreated,
    };
    use crate::host::tests::*;
    use crate::starts::{Origin, Record};

    const AGENT: &str = "agent:h/s/a";

    fn said(body: Known) -> Envelope<Known> {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: AGENT.into(),
        };
        Envelope::new(actor, "p", body).task("task:r/1")
    }

    #[test]
    fn the_return_still_holds_what_it_has_not_brought_back_or_given_up() {
        let dir = tempfile::tempdir().unwrap();
        assert!(still_coming(dir.path()).is_empty());
        let states = [
            ("wanted", Return::Wanted),
            ("starting", Return::Starting),
            ("held", Return::Held("quota".into())),
            ("unlisted", Return::Unlisted),
            ("back", Return::Back),
            ("left", Return::Left("retired".into())),
            ("given-up", Return::GivenUp("w".into())),
        ];
        let entry = |(name, state): (&str, Return)| {
            let entry = Entry {
                state,
                ..Default::default()
            };
            (name.to_string(), entry)
        };
        let list = List {
            agents: states.into_iter().map(entry).collect(),
            ..Default::default()
        };
        assert!(save(dir.path(), LIST, &list));
        let held = still_coming(dir.path()).into_iter().collect::<Vec<_>>();
        assert_eq!(held, ["held", "starting", "unlisted", "wanted"]);
    }

    #[test]
    fn those_who_can_go_on_come_before_those_who_wait() {
        // Named against the order, as the name decides between two of one rank.
        let order = [
            ("g", Some("root-coordinator"), Rank::Coordinator),
            ("f", Some("domain-lead"), Rank::Lead),
            ("e", Some("implementation-lead"), Rank::ImplementationLead),
            ("d", None, Rank::Working),
            ("c", None, Rank::Waiting),
            ("b", None, Rank::Waiting),
            ("a", None, Rank::Other),
        ];
        let id = |name: &str| format!("agent:h/s/{name}");
        let mut events = Vec::new();
        let mut put = |by: (ActorKind, String), task: Option<&str>, body: Value| {
            let body: Known = serde_json::from_value(body).unwrap();
            let by = Actor {
                kind: by.0,
                id: by.1,
            };
            let mut e = Envelope::new(by, "p", body);
            e.task = task.map(|t| format!("task:r/{t}"));
            events.push(e.into_event());
        };
        let host = || (ActorKind::Host, "host:h".to_string());
        let up = |name: &str| {
            json!({ "type": "agent.up", "data": { "agent": id(name), "host": "h",
                "kind": "claude", "pane": format!("w:{name}"), "state": "idle" } })
        };
        for (name, level, _) in order {
            put(host(), None, up(name));
            if let Some(level) = level {
                let role = json!({ "agent": id(name), "level": level });
                let role = json!({ "type": "agent.role", "data": role });
                put((ActorKind::Agent, id(name)), None, role);
            }
            if name != "a" {
                let made = json!({ "type": "task.created", "data": { "title": "t" } });
                put(host(), Some(name), made);
                let given = json!({ "type": "task.assigned", "data": { "agent": id(name) } });
                put(host(), Some(name), given);
            }
        }
        // `b` asked; what blocks `c` is in its list alone, as the log drops it with the agent.
        let ask = json!({ "type": "ask.raised", "data": { "question": "which?" } });
        put((ActorKind::Agent, id("b")), Some("b"), ask);
        for (name, ..) in order {
            let down = json!({ "agent": id(name), "reason": "gone from herdr" });
            put(host(), None, json!({ "type": "agent.down", "data": down }));
        }
        let holds = |name: &str| {
            let task = format!("task:r/{name}");
            let blocked = Blocked {
                task: task.clone(),
                ..Default::default()
            };
            Holds {
                tasks: (name != "a").then_some(task).into_iter().collect(),
                blockers: (name == "c")
                    .then(|| ("x".to_string(), blocked))
                    .into_iter()
                    .collect(),
            }
        };
        let state = State::fold(&events);
        for (name, _, want) in order {
            assert_eq!(rank(&state, &id(name), &holds(name)), want, "{name}");
        }
        assert!(order.is_sorted_by_key(|o| o.2));
        // The same question once it is up: a task that is not its own again is none.
        let state_up = |name: &str| {
            let body: Known = serde_json::from_value(up(name)).unwrap();
            let by = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let mut state = state.clone();
            state.apply(&Envelope::new(by, "p", body).into_event());
            state
        };
        assert_eq!(can_go_on(&state, &id("d"), &holds("d")), ["task:r/d"]);
        let mut others = state_up("d");
        let given = json!({ "type": "task.assigned", "data": { "agent": id("e") } });
        let given: Known = serde_json::from_value(given).unwrap();
        let by = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let given = Envelope::new(by, "p", given).task("task:r/d");
        others.apply(&given.into_event());
        assert!(can_go_on(&others, &id("d"), &holds("d")).is_empty());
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

    fn blocked(what: &str) -> Envelope<Known> {
        said(Known::BlockerRaised(BlockerRaised {
            agent: None,
            what: what.into(),
            owner: None,
            unblocks_when: None,
            wake_at: None,
            pid: None,
            started: None,
        }))
    }

    fn up(data: &Path) -> Up {
        load(data, UP).unwrap()
    }

    fn list(data: &Path) -> List {
        load(data, LIST).unwrap()
    }

    fn of(agent: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(agent.to_string(), "w:1".to_string())])
    }

    fn proved() -> Record {
        Record {
            agent: AGENT.into(),
            kind: "claude".into(),
            origin: Origin::Fleet,
            fleet_session: Some("ses".into()),
            source: Source::Profile {
                profile: "p".into(),
                repo: "o/r".into(),
            },
            mux: "herdr".into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn another_server_makes_a_list_that_is_answered_late_and_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        let info = json!({ "name": "a", "agent": "claude" });

        // Ended while its server lived: not one to come back. Lost: still one.
        for (reason, kept) in [("pane closed", false), ("gone from herdr", true)] {
            host.agent_up("w:1", &info).await;
            host.comeback_listed(server.clone(), of(AGENT));
            host.agent_down("w:1", reason).await;
            assert_eq!(up(&data).agents.contains_key(AGENT), kept, "{reason}");
        }

        host.comeback_look(&server);
        assert_eq!(list(&data), List::default());
        host.comeback_look(&ServerId::other());
        assert_eq!(list(&data).agents[AGENT].state, Return::Wanted);
        assert!(up(&data).agents.is_empty() && up(&data).holds.is_empty());
        host.comeback_at_shell(AGENT);
        let now = Utc::now();
        assert_eq!(host.comeback_report(now).await, None, "too early");
        let got = host.comeback_report(now + WAIT).await.unwrap();
        assert!(
            got.contains("agent:h/s/a (no open work): NOT: it has no start record"),
            "{got}"
        );
        assert!(got.contains("a person may have ended it"), "{got}");
        assert!(got.contains("outside its pane is not looked at"), "{got}");
        let e = &list(&data).agents[AGENT];
        assert!(matches!(&e.state, Return::Held(why) if why.contains("no start record")));
        assert_eq!(host.comeback_report(now + WAIT).await, None, "nothing new");
        use std::os::unix::fs::PermissionsExt;
        for file in [UP, LIST] {
            let mode = std::fs::metadata(data.join(file)).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o600, "{file}");
        }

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
        crate::starts::save(&data, &proved());
        fake.shell_pids.lock().unwrap().insert("w:1".into(), 5);
        *fake.front.lock().unwrap() = None;
        host.comeback_listed(ServerId::other(), of(AGENT));
        host.comeback_look(&server);
        let now = Utc::now() + WAIT;
        let first = host.comeback_report(now).await.unwrap();
        assert!(first.contains("agent:h/s/a"), "{first}");
        assert!(list(&data).said);
        assert_eq!(host.comeback_report(now).await, None, "nothing new");
        *fake.front.lock().unwrap() = Some(7);
        *fake.list.lock().unwrap() = vec![row.clone()];
        let late = host.comeback_report(now).await.unwrap();
        assert_eq!(late, "agent:h/s/a: runs after all");
        assert_eq!(list(&data).agents[AGENT].state, Return::Unlisted);
    }

    /// A tmux crash writes the downs before any new server answers: what the agent held is
    /// read while it is up, and a blocker resolved since does not come back.
    #[tokio::test]
    async fn blockers_are_kept_over_the_down_and_a_resolved_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        host.agent_up("w:1", &json!({ "name": "a", "agent": "claude" }))
            .await;
        // Straight into the replica: with its hub down the host writes no `task.assigned`
        // while earlier writes wait.
        let log = |e: Envelope<Known>| {
            let replica = host.replica.lock().unwrap();
            replica.append(&e.into_event()).unwrap();
        };
        let by_host = |body| Envelope::new(host.actor(), "p", body).task("task:r/1");
        log(by_host(Known::TaskCreated(TaskCreated {
            title: "work".into(),
            url: None,
        })));
        log(by_host(Known::TaskAssigned(TaskAssigned {
            expect: None,
            agent: AGENT.into(),
            lead: None,
        })));
        let (kept, resolved) = (blocked("kept"), blocked("resolved"));
        let ids = (kept.id.clone(), resolved.id.clone());
        log(kept);
        log(resolved);
        host.comeback_listed(server.clone(), of(AGENT));
        assert_eq!(up(&data).holds[AGENT].blockers.len(), 2);
        let mut done = said(Known::BlockerResolved(BlockerResolved { note: None }));
        done.re = Some(ids.1);
        log(done);
        host.agent_down("w:1", "gone from herdr").await;
        assert!(
            host.view().unwrap().state.blockers.is_empty(),
            "the down drops them"
        );

        host.comeback_look(&ServerId::other());
        let holds = &list(&data).agents[AGENT].holds;
        assert_eq!(holds.tasks, ["task:r/1"]);
        assert_eq!(holds.blockers.keys().collect::<Vec<_>>(), [&ids.0]);
        assert_eq!(holds.blockers[&ids.0].what, "kept");
    }

    /// However it got onto the list, the log's end of an agent takes it off the way back.
    #[tokio::test]
    async fn one_the_log_ended_is_left_also_when_it_ended_before_the_list_was_made() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        host.agent_up("w:1", &json!({ "name": "a", "agent": "claude" }))
            .await;
        host.comeback_listed(server, of(AGENT));
        // Closed by a person, the file not reached: only the log has it.
        let session = host.view().unwrap().state.session_of(AGENT);
        let down = Known::AgentDown(AgentDown {
            session,
            agent: AGENT.into(),
            reason: Some("pane closed".into()),
        });
        host.publish(host.presence(down)).await;
        host.comeback_look(&ServerId::other());
        host.comeback_report(Utc::now()).await;
        let e = &list(&data).agents[AGENT];
        assert!(matches!(e.state, Return::Left(_)), "{e:?}");
        // Left before the answer is due, and still named in it.
        let first = host.comeback_report(Utc::now() + WAIT).await.unwrap();
        assert!(first.contains("who of the 1 agents"), "{first}");
        assert!(
            first.contains("NOT: it ended before the server did"),
            "{first}"
        );
    }

    #[tokio::test]
    async fn an_open_retire_holds_and_does_not_end() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        host.agent_up("w:1", &json!({ "name": "a", "agent": "claude" }))
            .await;
        crate::starts::save(&data, &proved());
        host.comeback_listed(server, of(AGENT));
        let asked = Known::RetireRequested(RetireRequested {
            agent: AGENT.into(),
            host: "h".into(),
            decide: None,
            rule: None,
            replace_lead: None,
        });
        let asked = Envelope::new(host.actor(), "p", asked).into_event();
        host.replica.lock().unwrap().append(&asked).unwrap();
        assert!(host.view().unwrap().state.retire_open(AGENT));
        host.comeback_look(&ServerId::other());
        host.comeback_report(Utc::now() + WAIT).await.unwrap();
        let e = &list(&data).agents[AGENT];
        assert_eq!(e.state, Return::Held("a retire of it is open".into()));
    }

    #[tokio::test]
    async fn who_is_up_stays_on_disk_while_the_list_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        host.comeback_listed(server, of(AGENT));
        let was = up(&data);
        // A folder where the new file is written first: the write fails.
        let tmp = data.join(LIST).with_extension("tmp");
        std::fs::create_dir(&tmp).unwrap();
        host.comeback_look(&ServerId::other());
        assert_eq!(up(&data), was);
        std::fs::remove_dir(&tmp).unwrap();
        host.comeback_look(&ServerId::other());
        assert!(list(&data).agents.contains_key(AGENT));
        assert!(up(&data).agents.is_empty());
    }

    /// The mark of the last crash's shell goes to the next list, also past an entry that is over.
    #[tokio::test]
    async fn a_shell_mark_is_not_lost_to_an_entry_of_an_earlier_crash() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        host.comeback_listed(server, of(AGENT));
        let back = Entry {
            state: Return::Back,
            since: Utc::now(),
            ..Entry::default()
        };
        let old = List {
            agents: BTreeMap::from([(AGENT.to_string(), back)]),
            ..List::default()
        };
        save(&data, LIST, &old);
        host.comeback_at_shell(AGENT);
        host.comeback_look(&ServerId::other());
        assert!(list(&data).agents[AGENT].at_shell);
    }

    /// A list of this server with `AGENT` wanted, and a claude of its record running in its
    /// pane: the next report finds it back. Nothing has listed it yet.
    async fn found_back(dir: &Path) -> (std::sync::Arc<Host>, std::sync::Arc<FakeHerdr>, ServerId) {
        let (host, fake, _) = fake_host(dir, "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        host.agent_up("w:1", &json!({ "name": "a", "agent": "claude" }))
            .await;
        crate::starts::save(&data, &proved());
        fake.shell_pids.lock().unwrap().insert("w:1".into(), 5);
        *fake.bare.lock().unwrap() = vec![json!({ "pane_id": "w:1" })];
        *fake.front.lock().unwrap() = Some(7);
        *fake.list.lock().unwrap() =
            vec![json!({ "pane_id": "w:1", "name": "a", "agent": "claude",
            "agent_session": { "value": "ses" } })];
        let entry = Entry {
            pane: "w:1".into(),
            ..Entry::default()
        };
        let under = Up {
            server: Some(server.clone()),
            ..Default::default()
        };
        save(&data, UP, &under);
        let stored = List {
            at: Utc::now() - WAIT,
            server: Some(server.clone()),
            agents: BTreeMap::from([(AGENT.to_string(), entry)]),
            ..List::default()
        };
        save(&data, LIST, &stored);
        host.comeback_report(Utc::now()).await;
        let got = serde_json::to_value(&list(&data).agents[AGENT].state).unwrap();
        assert_eq!(got["name"], "back");
        (host, fake, server)
    }

    /// #2787: the server ends again before a listing has named the one brought back.
    #[tokio::test]
    async fn one_back_and_not_yet_listed_is_on_the_next_crashs_list() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = found_back(dir.path()).await;
        host.comeback_look(&ServerId::other());
        let got = list(&host.cfg.data_dir).agents;
        assert_eq!(got.get(AGENT).map(|e| &e.state), Some(&Return::Wanted));
    }

    /// What the host writes into the log where `AGENT` ends.
    async fn log_down(host: &Host, reason: &str) {
        let down = Known::AgentDown(AgentDown {
            session: host.view().unwrap().state.session_of(AGENT),
            agent: AGENT.into(),
            reason: Some(reason.into()),
        });
        host.publish(host.presence(down)).await;
    }

    /// `AGENT` up in `w:1` since the last listing of a server, which named nobody.
    async fn young(dir: &Path) -> (std::sync::Arc<Host>, std::sync::Arc<FakeHerdr>) {
        let (host, fake, _) = fake_host(dir, "idle", "claude", ("> ", true)).await;
        let server = host.cfg.mux.server().await.unwrap();
        host.comeback_listed(server, BTreeMap::new());
        host.agent_up("w:1", &json!({ "name": "a", "agent": "claude" }))
            .await;
        assert!(up(&host.cfg.data_dir).agents.is_empty());
        (host, fake)
    }

    async fn log_up(host: &Host, agent: &str, on: &str, pane: &str) {
        let up = Known::AgentUp(AgentUp {
            agent: agent.into(),
            host: on.into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some(pane.into()),
        });
        host.publish(host.presence(up)).await;
    }

    /// #2548: all of them came up after the last listing, and the file names nobody.
    #[tokio::test]
    async fn one_up_since_the_last_listing_is_on_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        let e = after_a_crash(&host).unwrap();
        assert_eq!((e.state, e.pane.as_str()), (Return::Wanted, "w:1"));
        assert!(up(&host.cfg.data_dir).agents.is_empty());
    }

    #[tokio::test]
    async fn one_that_came_up_under_the_new_server_was_not_lost_with_the_old() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        let seen = |by: ServerId| host.pane_servers.lock().unwrap().insert("w:1".into(), by);
        seen(ServerId::other());
        assert_eq!(after_a_crash(&host), None);
        // The pane's id handed out again, to another agent: this one is lost all the same.
        log_up(&host, "agent:h/s/b", "h", "w:1").await;
        host.comeback_look(&ServerId::other());
        let got = list(&host.cfg.data_dir).agents;
        assert_eq!(got.keys().collect::<Vec<_>>(), ["agent:h/s/b"]);
    }

    #[tokio::test]
    async fn only_this_sessions_agents_that_have_not_ended_are_added_from_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        log_up(&host, "agent:h/other/b", "h", "w:2").await;
        log_up(&host, "agent:x/s/c", "x", "w:3").await;
        log_down(&host, "pane closed").await;
        assert_eq!(after_a_crash(&host), None);
        assert!(list(&host.cfg.data_dir).agents.is_empty());
    }

    #[tokio::test]
    async fn one_renamed_since_the_last_listing_is_on_the_list_once_under_its_name_of_now() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        let data = host.cfg.data_dir.clone();
        let server = host.cfg.mux.server().await.unwrap();
        let names = || list(&data).agents.into_keys().collect::<Vec<_>>();
        // Listed by its pane's id, and named since.
        host.comeback_listed(server.clone(), of("agent:h/s/w:1"));
        host.comeback_look(&ServerId::other());
        assert_eq!(names(), [AGENT]);

        // Renamed, which the log follows only with a host that says it can.
        let mut state = host.view().unwrap().state.clone();
        state.follows_renames("h");
        let mut renamed = said(Known::AgentRenamed(AgentRenamed {
            agent: "agent:h/s/new".into(),
            pane: "w:1".into(),
            from: Some(AGENT.into()),
            rule: crate::state::RENAME.into(),
            prev: None,
        }));
        renamed.task = None;
        state.apply(&renamed.into_event());
        assert!(state.renamed.contains_key(AGENT));
        let entry = Entry {
            state: Return::Unlisted,
            tries: 2,
            ..Entry::default()
        };
        let mut was_up = Up {
            server: Some(server),
            agents: of(AGENT),
            ..Up::default()
        };
        let mut old = List {
            agents: BTreeMap::from([(AGENT.to_string(), entry)]),
            ..List::default()
        };
        host.comeback_unwritten(&state, &ServerId::other(), &mut was_up, &mut old);
        assert_eq!(was_up.agents, of("agent:h/s/new"));
        let tries = old.agents.iter().map(|(a, e)| (a.as_str(), e.tries));
        assert_eq!(tries.collect::<Vec<_>>(), [("agent:h/s/new", 2)]);
    }

    /// The file has nothing of what it holds: the log does.
    #[tokio::test]
    async fn one_up_since_the_last_listing_keeps_its_task_and_its_blocker() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        let log = |e: Envelope<Known>| {
            let replica = host.replica.lock().unwrap();
            replica.append(&e.into_event()).unwrap();
        };
        let by_host = |body| Envelope::new(host.actor(), "p", body).task("task:r/1");
        log(by_host(Known::TaskCreated(TaskCreated {
            title: "work".into(),
            url: None,
        })));
        log(by_host(Known::TaskAssigned(TaskAssigned {
            expect: None,
            agent: AGENT.into(),
            lead: None,
        })));
        log(blocked("an answer"));
        let holds = after_a_crash(&host).unwrap().holds;
        assert_eq!(holds.tasks, ["task:r/1"]);
        let whats = holds.blockers.values().map(|b| b.what.as_str());
        assert_eq!(whats.collect::<Vec<_>>(), ["an answer"]);
    }

    #[tokio::test]
    async fn one_up_since_the_last_listing_with_no_proved_session_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        let record = Record {
            fleet_session: None,
            ..proved()
        };
        crate::starts::save(&host.cfg.data_dir, &record);
        assert!(after_a_crash(&host).is_some());
        let got = host.comeback_report(Utc::now() + WAIT).await.unwrap();
        assert!(
            got.contains(&format!("{AGENT} (no open work): NOT: no session of it")),
            "{got}"
        );
    }

    /// Where `AGENT` stands on the list of the crash that now follows; `None`: not on it.
    fn after_a_crash(host: &Host) -> Option<Entry> {
        host.comeback_look(&ServerId::other());
        list(&host.cfg.data_dir).agents.get(AGENT).cloned()
    }

    #[tokio::test]
    async fn a_listing_that_names_it_makes_it_back_and_it_is_up_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, server) = found_back(dir.path()).await;
        let data = host.cfg.data_dir.clone();
        host.comeback_listed(server, of(AGENT));
        assert_eq!(list(&data).agents[AGENT].state, Return::Back);
        assert!(up(&data).agents.contains_key(AGENT));
        assert_eq!(after_a_crash(&host).unwrap().state, Return::Wanted);
    }

    #[tokio::test]
    async fn one_not_named_and_not_at_its_shell_stays_on_its_way() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, server) = found_back(dir.path()).await;
        let data = host.cfg.data_dir.clone();
        host.comeback_listed(server, of("agent:h/s/b"));
        assert_eq!(list(&data).agents[AGENT].state, Return::Unlisted);
        assert_eq!(after_a_crash(&host).unwrap().state, Return::Wanted);
    }

    #[tokio::test]
    async fn one_quit_at_its_shell_before_it_was_listed_does_not_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, server) = found_back(dir.path()).await;
        host.comeback_at_shell(AGENT);
        host.comeback_listed(server, of("agent:h/s/b"));
        let e = &list(&host.cfg.data_dir).agents[AGENT];
        assert!(matches!(&e.state, Return::Left(why) if why.contains("shell")));
        assert_eq!(after_a_crash(&host), None);
    }

    /// As for a listed one: no listing of the living server has left it out.
    #[tokio::test]
    async fn a_crash_before_the_listing_brings_the_one_at_its_shell_back_with_its_mark() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = found_back(dir.path()).await;
        host.comeback_at_shell(AGENT);
        let e = after_a_crash(&host).unwrap();
        assert_eq!((e.state, e.at_shell), (Return::Wanted, true));
    }

    #[tokio::test]
    async fn one_closed_before_it_was_listed_does_not_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = found_back(dir.path()).await;
        host.comeback_ended(AGENT);
        assert_eq!(after_a_crash(&host), None);
    }

    /// A host that updates reads the file of before, and one rolled back the file of now.
    #[test]
    fn who_is_up_is_read_by_the_build_before_and_the_one_after() {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Before {
            server: Option<ServerId>,
            agents: BTreeMap<String, String>,
            holds: BTreeMap<String, Holds>,
            at_shell: BTreeSet<String>,
        }
        let old = json!({ "server": "s", "agents": { AGENT: "w:1" }, "holds": {}, "at_shell": [] });
        let mut now: Up = serde_json::from_value(old.clone()).unwrap();
        assert!(now.ended.is_empty());
        assert_eq!(serde_json::to_value(&now).unwrap(), old);
        now.ended.insert("agent:h/s/b".into(), "01".into());
        let text = serde_json::to_vec(&now).unwrap();
        let back: Before = serde_json::from_slice(&text).unwrap();
        assert_eq!((back.server, back.agents), (now.server, now.agents));
        assert!(back.holds.is_empty() && back.at_shell.is_empty());
    }

    /// The hub was away as it ended: the log has it as up over more than one crash.
    #[tokio::test]
    async fn one_that_ended_is_remembered_until_its_down_is_in_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        let data = host.cfg.data_dir.clone();
        host.comeback_ended(AGENT);
        assert_eq!(after_a_crash(&host), None);
        host.comeback_listed(ServerId::other(), BTreeMap::new());
        host.comeback_look(&host.cfg.mux.server().await.unwrap());
        assert!(list(&data).agents.is_empty());
        log_down(&host, "pane closed").await;
        host.comeback_listed(host.cfg.mux.server().await.unwrap(), BTreeMap::new());
        assert!(up(&data).ended.is_empty());
    }

    #[tokio::test]
    async fn one_that_ended_and_came_up_anew_is_on_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        host.comeback_ended(AGENT);
        log_up(&host, AGENT, "h", "w:1").await;
        assert_eq!(after_a_crash(&host).unwrap().state, Return::Wanted);
    }

    /// In no list and no listing: its mark at the shell is all there is of its end.
    #[tokio::test]
    async fn a_young_one_quit_at_its_shell_does_not_come_back_once_a_listing_left_it_out() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _) = young(dir.path()).await;
        host.comeback_at_shell(AGENT);
        host.comeback_listed(host.cfg.mux.server().await.unwrap(), BTreeMap::new());
        assert_eq!(after_a_crash(&host), None);
    }

    /// A retire's end is in the log alone.
    #[tokio::test]
    async fn one_the_log_ended_before_it_was_listed_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _, _) = found_back(dir.path()).await;
        let session = host.view().unwrap().state.session_of(AGENT);
        let down = Known::AgentDown(AgentDown {
            session,
            agent: AGENT.into(),
            reason: Some("retired".into()),
        });
        host.publish(host.presence(down)).await;
        host.comeback_report(Utc::now()).await;
        let e = &list(&host.cfg.data_dir).agents[AGENT];
        assert!(matches!(e.state, Return::Left(_)), "{e:?}");
        assert_eq!(after_a_crash(&host), None);
    }

    #[tokio::test]
    async fn a_host_restart_keeps_each_state_and_ends_a_start_that_was_under_way() {
        let dir = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(dir.path(), "idle", "claude", ("> ", true)).await;
        let data = host.cfg.data_dir.clone();
        host.agent_up("w:1", &json!({ "name": "a", "agent": "claude" }))
            .await;
        crate::starts::save(&data, &proved());
        fake.shell_pids.lock().unwrap().insert("w:1".into(), 5);
        *fake.bare.lock().unwrap() = vec![json!({ "pane_id": "w:1" })];
        let why = || "why".to_string();
        // Begun by an earlier host, however long this one took to set up.
        let before = host.up_since - TimeDelta::seconds(1);
        for (state, want) in [
            (Return::Wanted, "held"),
            (Return::Held(why()), "held"),
            // Proved not running: a failed start, and then the profile holds it.
            (Return::Starting, "held"),
            (Return::Back, "back"),
            (Return::Left(why()), "left"),
            (Return::GivenUp(why()), "given_up"),
        ] {
            let entry = Entry {
                state: state.clone(),
                since: before,
                attempt: 1,
                pane: "w:1".into(),
                ..Entry::default()
            };
            let stored = List {
                at: Utc::now() - WAIT,
                agents: BTreeMap::from([(AGENT.to_string(), entry)]),
                ..List::default()
            };
            save(&data, LIST, &stored);
            assert_eq!(list(&data), stored, "read as written");
            host.comeback_report(Utc::now()).await;
            let got = serde_json::to_value(&list(&data).agents[AGENT].state).unwrap();
            assert_eq!(got["name"], want, "{state:?}");
        }
    }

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
        let last = Up {
            server: Some(ServerId::other()),
            agents: of(AGENT),
            ..Default::default()
        };
        save(&data, UP, &last);
        host.comeback_listed(server.clone(), of("agent:h/s/b"));
        assert_eq!(up(&data), last);
        host.comeback_look(&server);
        host.comeback_listed(server.clone(), of("agent:h/s/b"));
        let now = up(&data);
        assert_eq!((now.server, now.agents), (Some(server), of("agent:h/s/b")));
        assert!(list(&data).agents.contains_key(AGENT));
    }

    /// Every file under `dir` with its bytes and time.
    fn files_of(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
        let mut all = BTreeMap::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                all.extend(files_of(&e.path()));
            } else if e.file_type().unwrap().is_file() {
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
        for name in ["sessions.json", UP, LIST] {
            std::fs::write(data.join(name), "torn").unwrap();
        }
        let state = host.view().unwrap().state.clone();
        let was = files_of(&data);
        let got = would_come_back_now(&data, None, "h", &state);
        assert_eq!(files_of(&data), was);
        assert!(got.contains("sessions.json cannot be read"), "{got}");
        let verdict = host.would_come_back(&state, AGENT, Runs::No, Spot::Taken);
        let Verdict::Cannot(why) = verdict else {
            panic!("its record says not what it was started from");
        };
        let line = format!("{AGENT} (no open work): NOT: {why}");
        assert!(got.contains(&line), "{got}");
        assert!(
            got.ends_with("sums: 0 come back, 1 held, 0 rightly left"),
            "{got}"
        );
    }

    #[tokio::test]
    async fn a_session_is_held_when_the_path_its_program_named_has_no_transcript() {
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
                source: Source::Coordinator,
                mux: "herdr".into(),
                ..Default::default()
            },
        );
        let state = host.view().unwrap().state.clone();
        let file = dir.path().join("s.jsonl");
        let said = |session: &str| {
            let line = json!({ "session_id": session, "transcript_path": file });
            crate::context_snapshot::store_session(&data, AGENT, &line, || Some(1));
            host.would_come_back(&state, AGENT, Runs::No, Spot::Taken)
        };
        let none = Verdict::Cannot(
            "its session has no transcript (one with no first message yet has none), so it cannot be resumed".into(),
        );
        assert_eq!(said("s"), none);
        // A path said for another session says nothing of this one (the moved name holds it).
        assert_ne!(said("other"), none);
        std::fs::write(&file, "").unwrap();
        assert_eq!(said("s"), Verdict::Back(Way::NewPane));
    }

    #[test]
    fn only_a_file_that_does_not_parse_is_put_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UP);
        // A read that fails: a folder in the file's place.
        std::fs::create_dir(&path).unwrap();
        assert_eq!(load::<Up>(dir.path(), UP), None);
        save(dir.path(), UP, &Up::default());
        assert!(path.is_dir(), "not saved over, not moved");
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "torn").unwrap();
        assert_eq!(load::<Up>(dir.path(), UP), Some(Up::default()));
        assert!(path.with_extension("unread").exists() && !path.exists());
    }
}
