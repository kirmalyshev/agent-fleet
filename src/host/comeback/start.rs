//! The return itself (#2215): behind `[comeback] start` in the machine's fleet.toml, one agent
//! of the list after another is started from its record. One start to a crash for each, which may
//! type its line again while no program comes up; a start cut off with its line maybe typed is
//! never made again. The verdict, the order and the list are the
//! parent's; nothing here closes a pane that has a program in it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use super::{LIST, List, can_go_on, load, rank, save};
use crate::comeback::{Verdict, Way};
use crate::context_snapshot::SessionSeen;
use crate::event::{
    AskRaised, AskWithdrawn, BlockerRaised, Envelope, Known, Level, MsgSent, TaskAssigned, TellKind,
};
use crate::heavy::Measure;
use crate::host::delivery::dead_letter_id;
use crate::host::restart::right::Outcome;
use crate::host::{Host, PublishOutcome};
use crate::mux::herdr_call;
use crate::platform::Proc;
use crate::returns::{Entry, Holds, STARTING_AT_MOST, State as Return};
use crate::starts::{Read, Record, Source};
use crate::state::{AskState, EpisodeCause, State};

/// How long a start that typed nothing waits for its next try.
const AGAIN_AFTER: TimeDelta = TimeDelta::minutes(5);

/// How long after the list is made the coordinator waits while the hub does not say whether
/// another is up. Then it starts: a fleet with none is the worse case.
const ROOT_UNKNOWN_FOR: TimeDelta = TimeDelta::minutes(10);

/// How long the return waits for room, or an agent stays held, before the person is told, and
/// before anybody is told of a coordinator.
const TELL_AFTER: TimeDelta = TimeDelta::minutes(15);

/// How long after the list one that is up hears of an agent that is held. The pass that tells
/// comes every 5 minutes, so it is under 10 in all.
const HELD_TELL_AFTER: TimeDelta = TimeDelta::minutes(4);

/// The least between the end of one start and the next while nothing speaks for going slowly: the
/// host looks every 10 s, so one start every 10 s. The queue's own gaps stay as they are.
const START_GAP: TimeDelta = TimeDelta::seconds(3);

/// How long an agent just started has not shown in the machine's load and memory, and what it
/// counts for until then. Guesses: idle Claude programs hold about a quarter of that memory, and
/// the load of one that begins a turn was not measured.
const FRESH_FOR: TimeDelta = TimeDelta::seconds(60);
const START_LOAD: f64 = 1.0;
const START_BYTES: u64 = 1 << 30;

/// How many of the last starts the list keeps: more than fit in `FRESH_FOR`.
const STARTS_KEPT: usize = 20;

/// One start: whose, and when it began.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Started {
    pub(super) agent: String,
    pub(super) at: DateTime<Utc>,
}

/// What the return waits for, since when: in the list, for the log and `doctor`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Waiting {
    pub(super) since: DateTime<Utc>,
    pub(super) why: String,
}

/// Whether `args` holds `mark` as a word of its own, or after `=`: a path that holds a
/// session's id, as of a task's output, names no session.
fn names(args: &str, mark: &str) -> bool {
    let edge = |c: Option<char>| {
        c.is_none_or(|c| c.is_whitespace() || matches!(c, '=' | '\'' | '"' | ';' | '\0'))
    };
    args.match_indices(mark).any(|(i, _)| {
        let after = args[i + mark.len()..].chars().next();
        edge(args[..i].chars().next_back()) && edge(after)
    })
}

/// Behind the process that holds an agent. Nobody hears that the agent is back, so who hears that
/// it is held must know to wait. Other holds need a person, and say what to do instead.
const ENDS_BY_ITSELF: &str = "look at it, do not end it for this. The host looks again by itself, \
     and starts the agent once that process has ended, usually within about 6 minutes, later while \
     there is no room: do not start it anew or hand its task on before, unless you see that the \
     process will not end";

/// Why `record`'s session may run somewhere, by every process there is. A hit only holds: it
/// never proves, as an editor or a search may name the session too.
///
/// Three marks, as a program that outlived its server need not name the session it is in: one
/// started new names none, and after `/clear` it names the old one. So the session's id, the
/// agent's own settings file, which every start by the fleet names, and the program the last
/// status line named, if it is the same process still.
fn outside(
    procs: &HashMap<u32, Proc>,
    me: u32,
    record: &Record,
    seen: Option<&SessionSeen>,
) -> Option<String> {
    // Not even this process is there: the list was not read.
    if !procs.contains_key(&me) {
        return Some("the processes cannot be listed".into());
    }
    let marks = [record.fleet_session.as_deref(), record.settings_file()];
    let named = procs.iter().find(|(pid, p)| {
        **pid != me
            && !p.zombie
            && p.args
                .as_deref()
                .is_some_and(|args| marks.iter().flatten().any(|m| names(args, m)))
    });
    if let Some((pid, p)) = named {
        return Some(format!(
            "process {pid} ({}) names its session or its settings file, so it may run already: \
             {ENDS_BY_ITSELF}",
            p.name
        ));
    }
    let seen = seen?;
    let program = procs.get(&seen.program).filter(|p| !p.zombie)?;
    // A process that took the pid later began after the status line was written.
    program
        .started
        .is_none_or(|at| at <= seen.read_at)
        .then(|| {
            format!(
                "the program its status line named, process {} ({}), still runs: {ENDS_BY_ITSELF}",
                seen.program, program.name
            )
        })
}

/// Whether `agent` stopped on its account or a limit at `since` or after, and that still stands.
fn stopped_since(state: &State, agent: &str, since: DateTime<Utc>) -> bool {
    let Some(stop) = state.episodes.get(agent) else {
        return false;
    };
    let worked = state.agents.get(agent).and_then(|a| a.worked);
    let said = stop.program.as_ref().map(|p| (p.cause, p.since));
    [Some((stop.cause, stop.since)), said]
        .into_iter()
        .flatten()
        .any(|(cause, at)| {
            let stands = match cause {
                EpisodeCause::Account => true,
                EpisodeCause::Quota { until } | EpisodeCause::RateLimit { until } => {
                    until.is_none_or(|t| t > Utc::now())
                }
                _ => false,
            };
            stands && at >= since && worked.is_none_or(|w| at >= w)
        })
}

/// Frees the step's one place also when the step panics.
struct Busy<'a>(&'a AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Host {
    fn comeback_switch(&self) -> bool {
        let dir = self.cfg.config_dir.as_deref();
        dir.is_some_and(crate::fleet_config::comeback_start)
    }

    fn heavy_rule(&self) -> crate::heavy::Rule {
        let dir = self.cfg.config_dir.as_deref();
        let set = dir.and_then(|d| crate::fleet_config::heavy_config(d).ok().flatten());
        let mut rule = set.unwrap_or(crate::heavy::Rule {
            update_last: false,
            max_load_per_core: f64::INFINITY,
            min_memory_free: crate::state::Limits::default().min_memory_free,
            // A return never waits for the battery.
            min_battery: 0,
        });
        // 0 lets the queue's jobs run one at a time. The return starts one at a time anyway, and
        // no load is under 0.
        if rule.max_load_per_core == 0.0 {
            rule.max_load_per_core = f64::INFINITY;
        }
        rule
    }

    /// Why the coordinator `agent` is not to be started beside another: a root coordinator
    /// up under another name or on another host, by the folded state. Nothing else refuses
    /// two (#2494). While this host does not follow the hub that is not known, and it waits
    /// for `ROOT_UNKNOWN_FOR` of the list made at `since`.
    fn comeback_other_root(&self, agent: &str, since: DateTime<Utc>) -> Option<String> {
        let Ok(view) = self.view() else {
            return Some("whether another coordinator is up cannot be read".into());
        };
        let state = &view.state;
        // Itself under an older name, after a rename or a handoff, is no other.
        let own: Vec<&str> = state.scratch_names(agent).collect();
        let now = Utc::now();
        let others = state.roles.iter().filter(|(id, r)| {
            r.level == Level::RootCoordinator
                && !own.contains(&id.as_str())
                && state.successors.get(id.as_str()).map(String::as_str) != Some(agent)
        });
        let mut silent = Vec::new();
        for (other, _) in others {
            let Some(up) = state.agents.get(other) else {
                continue;
            };
            // A machine gone for good would leave the fleet with no coordinator.
            let heard = state.hosts.get(&up.host);
            if up.host == self.cfg.host
                || heard.is_some_and(|h| crate::doctor::host_live(h.ts, now))
            {
                return Some(format!("another coordinator is up: {other}"));
            }
            silent.push(format!("{other} on the silent host {}", up.host));
        }
        if !self.following_hub() && now - since < ROOT_UNKNOWN_FOR {
            return Some("whether another coordinator is up is not known: the hub is away".into());
        }
        if !silent.is_empty() {
            eprintln!(
                "agent-fleet host: {agent} is started beside {}",
                silent.join(", ")
            );
        }
        None
    }

    fn comeback_elsewhere(&self, record: &Record) -> Option<String> {
        let seen = crate::context_snapshot::read_session(&self.cfg.data_dir, &record.agent);
        let procs = crate::platform::processes();
        outside(&procs, std::process::id(), record, seen.as_ref())
    }

    /// Changes `agent`'s entry, made for `attempt`, and writes it. The attempt after, or `None`
    /// when it was refused or is not on disk.
    fn comeback_entry(
        &self,
        agent: &str,
        attempt: u32,
        to: Option<Return>,
        change: impl FnOnce(&mut Entry),
    ) -> Option<u32> {
        let _file = self.comeback_file.lock().unwrap();
        let mut list = load::<List>(&self.cfg.data_dir, LIST)?;
        let e = list.agents.get_mut(agent)?;
        if e.attempt != attempt {
            return None;
        }
        if let Some(to) = to
            && let Err(why) = e.to(to, attempt, Utc::now())
        {
            eprintln!("agent-fleet host: the return of {agent}: a move not taken ({why:?})");
            return None;
        }
        change(e);
        let now = e.attempt;
        save(&self.cfg.data_dir, LIST, &list).then_some(now)
    }

    fn comeback_list(&self, change: impl FnOnce(&mut List)) {
        let _file = self.comeback_file.lock().unwrap();
        if let Some(mut list) = load::<List>(&self.cfg.data_dir, LIST) {
            change(&mut list);
            save(&self.cfg.data_dir, LIST, &list);
        }
    }

    /// One look of the return, beside the report: gives back to those back what they held, and
    /// starts the next one there is room for. One look at a time.
    pub(in crate::host) async fn comeback_step(
        &self,
        measure: impl Fn() -> Measure,
        now: DateTime<Utc>,
    ) {
        if self.comeback_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let _busy = Busy(&self.comeback_busy);
        if self.comeback_switch() {
            self.comeback_give_back().await;
            self.comeback_next(&measure(), now).await;
        } else {
            self.comeback_list(|l| l.waiting = None);
        }
    }

    async fn comeback_next(&self, measure: &Measure, now: DateTime<Utc>) {
        let Some(list) = load::<List>(&self.cfg.data_dir, LIST) else {
            return;
        };
        // Not before the first answer on the list is given.
        if !list.said {
            return;
        }
        let Ok(state) = self.view().map(|v| v.state.clone()) else {
            return;
        };
        let mut due: Vec<(&String, &Entry)> = list
            .agents
            .iter()
            .filter(|(_, e)| {
                e.state == Return::Wanted && !e.typed && e.not_before.is_none_or(|t| t <= now)
            })
            .collect();
        due.sort_by_cached_key(|(a, e)| {
            let mut holds = e.holds.clone();
            self.unresolved(&mut holds);
            (rank(&state, a, &holds), *a)
        });
        if due.is_empty() {
            self.comeback_list(|l| l.waiting = None);
            return;
        }
        // Those just started count, as the machine does not show them yet. The next one does not:
        // on a small machine it alone would be over the line for ever.
        let fresh = list.starts.iter().map(|s| now - s.at);
        let fresh = fresh.filter(|t| (TimeDelta::zero()..FRESH_FOR).contains(t));
        let fresh = u32::try_from(fresh.count()).unwrap_or(u32::MAX);
        let counted = measure.plus(fresh, START_LOAD, START_BYTES);
        if let Err(mut why) = crate::heavy::room(&self.heavy_rule(), &counted) {
            if fresh > 0 {
                why.push_str(&format!(", {fresh} just started counted in"));
            }
            let since = list.waiting.as_ref().map_or(now, |w| w.since);
            if list.waiting.is_none() {
                eprintln!("agent-fleet host: the return waits for {why}; nothing is started");
            }
            self.comeback_list(|l| l.waiting = Some(Waiting { since, why }));
            return;
        }
        if list.waiting.is_some() {
            self.comeback_list(|l| l.waiting = None);
        }
        let too_soon = |gap| list.last_start.is_some_and(|t| now - t < gap);
        if too_soon(START_GAP) {
            return;
        }
        let brake = self.comeback_brake(&state, &list, now).await;
        if brake != list.braked {
            if let (Some(why), None) = (&brake, &list.braked) {
                eprintln!("agent-fleet host: the return goes on slowly: {why}");
            }
            self.comeback_list(|l| l.braked.clone_from(&brake));
        }
        // By the machine as it reads: with the fresh ones in it the gap could be longer than it was.
        let quick = brake.is_none() && measure.roomy();
        if !quick && too_soon(TimeDelta::seconds(crate::heavy::settle_secs(measure))) {
            return;
        }
        for (agent, e) in due {
            if self.comeback_one(&state, agent, e, list.at).await {
                self.comeback_list(|l| l.last_start = Some(Utc::now()));
                return;
            }
        }
    }

    /// Why the next start is not to come quickly: one of the last two, or of those in `FRESH_FOR`,
    /// came to nothing, or one this return started stands stopped on its account or a limit. What
    /// is broken for one, a sign-in say, is broken for all, and each gets only one start.
    async fn comeback_brake(
        &self,
        state: &State,
        list: &List,
        now: DateTime<Utc>,
    ) -> Option<String> {
        // One that typed nothing says nothing of the programs, and hides no other.
        let typed = list.starts.iter().rev().filter_map(|s| {
            let e = list.agents.get(&s.agent)?;
            e.typed.then_some((s, e))
        });
        // A program may end only some time after it came up, with others started since.
        let looked_at = typed
            .enumerate()
            .filter(|(i, (s, _))| *i < 2 || now - s.at < FRESH_FOR);
        for (_, (s, e)) in looked_at {
            match &e.state {
                Return::GivenUp(why) => {
                    return Some(format!("{} did not come back: {why}", s.agent));
                }
                Return::Left(why) => return Some(format!("{} ended again: {why}", s.agent)),
                // No answer says nothing of the program.
                Return::Unlisted | Return::Back
                    if matches!(self.in_pane(&e.pane).await, Ok(None)) =>
                {
                    return Some(format!("the program of {} ended again", s.agent));
                }
                _ => {}
            }
        }
        let started = list.agents.iter().filter(|(_, e)| e.typed);
        let mut names = started.map(|(a, _)| a);
        let stopped = names.find(|a| stopped_since(state, a, list.at))?;
        Some(format!(
            "{stopped} stands stopped on its account or a limit"
        ))
    }

    /// Starts `agent` if, looked at anew, it should be. Whether a start was made.
    async fn comeback_one(
        &self,
        state: &State,
        agent: &str,
        e: &Entry,
        since: DateTime<Utc>,
    ) -> bool {
        let attempt = e.attempt;
        let hold = |why: String| {
            let again = Some(Utc::now() + AGAIN_AFTER);
            let to = Some(Return::Held(why));
            self.comeback_entry(agent, attempt, to, |e| e.not_before = again);
        };
        let Read::Found(record) = crate::starts::read(&self.cfg.data_dir, agent) else {
            hold("its start record cannot be read".into());
            return false;
        };
        let Ok(listed) = herdr_call(&self.cfg.mux, "agent.list", json!({})).await else {
            return false;
        };
        let Some(rows) = listed["agents"].as_array() else {
            return false;
        };
        let rows: Vec<&Value> = rows.iter().collect();
        let (runs, spot) = self.comeback_runs(agent, &e.pane, &rows).await;
        let way = match self.would_come_back(state, agent, runs, spot) {
            Verdict::Back(Way::Runs) => {
                self.comeback_entry(agent, attempt, Some(Return::Unlisted), |_| {});
                return false;
            }
            Verdict::Back(way) => way,
            Verdict::Stays(why) => {
                self.comeback_entry(agent, attempt, Some(Return::Left(why)), |_| {});
                return false;
            }
            Verdict::Cannot(why) => {
                hold(why);
                return false;
            }
        };
        let coordinator = record.source == Source::Coordinator;
        let second = || {
            if !coordinator {
                return None;
            }
            let dir = self.cfg.config_dir.as_deref();
            if dir.is_some_and(crate::rotate::vacant) {
                return Some("a rotation left no coordinator, and its look starts one".into());
            }
            self.comeback_other_root(agent, since)
        };
        if let Some(why) = self.comeback_elsewhere(&record).or_else(second) {
            hold(why);
            return false;
        }
        let (pane, made) = match way {
            Way::NewPane => match self.comeback_pane(agent, &record).await {
                Ok((pane, workspace)) => (pane, Some(workspace)),
                Err(why) => {
                    hold(why);
                    return false;
                }
            },
            _ => (e.pane.clone(), None),
        };
        // On disk before anything: a host that ends from here finds a start under way.
        let Some(attempt) = self.comeback_entry(agent, attempt, Some(Return::Starting), |e| {
            e.pane.clone_from(&pane)
        }) else {
            self.comeback_close(made).await;
            return false;
        };
        self.comeback_list(|l| {
            l.starts.push(Started {
                agent: agent.to_string(),
                at: Utc::now(),
            });
            let over = l.starts.len().saturating_sub(STARTS_KEPT);
            l.starts.drain(..over);
        });
        // Why the line is not to be typed, when it is not.
        let mut stop = None;
        let mut typed = false;
        let may_type = || {
            // Right before each line: the setup, and a try that came to nothing, take a while.
            stop = self.comeback_elsewhere(&record).or_else(second);
            if stop.is_none() && !self.comeback_switch() {
                stop = Some("the switch of the return is off".into());
            }
            if stop.is_some() {
                return false;
            }
            // Asked of the entry each time: minutes may lie between two tries.
            let mut under_way = false;
            let written = self
                .comeback_entry(agent, attempt, None, |e| {
                    under_way = e.state == Return::Starting;
                    e.typed |= under_way;
                })
                .is_some();
            typed |= written && under_way;
            written && under_way
        };
        let start = self.start_recorded(&record, &pane, may_type);
        let limit = (STARTING_AT_MOST - TimeDelta::seconds(10)).to_std();
        let outcome = tokio::time::timeout(limit.unwrap_or_default(), start).await;
        let again = Some(Utc::now() + AGAIN_AFTER);
        let (to, not_before) = match outcome {
            Ok(Outcome::Up) => (Return::Unlisted, None),
            Ok(Outcome::Later) => (Return::Wanted, None),
            Ok(Outcome::Failed(why)) => {
                // Found between two tries: its line was typed, so it is not typed again.
                let why = match stop.take() {
                    Some(stop) => format!("{stop}; its line is not typed again"),
                    None => why,
                };
                (Return::GivenUp(why), None)
            }
            Ok(Outcome::NotTyped(why)) => (Return::Held(stop.unwrap_or(why)), again),
            Err(_) if typed => {
                let why = format!("not up {} min after", STARTING_AT_MOST.num_minutes());
                (Return::GivenUp(why), None)
            }
            Err(_) => (
                Return::Held("its shell was not set up in time".into()),
                again,
            ),
        };
        if let Return::GivenUp(why) | Return::Held(why) = &to {
            eprintln!("agent-fleet host: the return of {agent}: {why}");
        } else if to == Return::Unlisted {
            eprintln!("agent-fleet host: {agent} is back");
        }
        let nothing_typed = !typed;
        self.comeback_entry(agent, attempt, Some(to), |e| e.not_before = not_before);
        // A pane made for a start that typed nothing is not left behind.
        if nothing_typed {
            self.comeback_close(made).await;
        }
        true
    }

    /// A pane in the record's folder, its shell ready: the pane and its workspace.
    async fn comeback_pane(
        &self,
        agent: &str,
        record: &Record,
    ) -> Result<(String, String), String> {
        // Only herdr lists them; the return was never tried on the others.
        if !self.cfg.mux.is_herdr() {
            return Err("the multiplexer does not list its workspaces".into());
        }
        let name = crate::agent_id::short(agent);
        let (pane, workspace) = self.fresh_workspace(name, &record.folder).await?;
        if let Err(e) = crate::pane_setup::pane_ready(&self.cfg.mux, &pane, name).await {
            self.comeback_close(Some(workspace)).await;
            return Err(format!("the shell of a new pane did not answer: {e:#}"));
        }
        Ok((pane, workspace))
    }

    /// Whether the return is on and brings `agent` back: it is on its list, and not given up.
    pub(in crate::host) fn comeback_brings(&self, agent: &str) -> bool {
        let list = self
            .comeback_switch()
            .then(|| load::<List>(&self.cfg.data_dir, LIST));
        list.flatten().is_some_and(|l| {
            let e = l.agents.get(agent);
            e.is_some_and(|e| {
                matches!(e.state, Return::Wanted | Return::Starting | Return::Held(_))
            })
        })
    }

    /// Whether the return is starting `agent` now.
    pub(in crate::host) fn comeback_starting(&self, agent: &str) -> bool {
        let list = load::<List>(&self.cfg.data_dir, LIST);
        list.is_some_and(|l| {
            let e = l.agents.get(agent);
            e.is_some_and(|e| e.state == Return::Starting)
        })
    }

    /// A workspace of its own in `folder`, labelled `name`, which nobody typed into: its pane
    /// and its id. Its shell may still be starting.
    pub(in crate::host) async fn fresh_workspace(
        &self,
        name: &str,
        folder: &str,
    ) -> Result<(String, String), String> {
        if !Path::new(folder).is_dir() {
            return Err(format!("its folder {folder} is gone"));
        }
        // tmux, Orca and T3 Code list none, and open a new terminal at each call.
        let open = match self.cfg.mux.is_herdr() {
            true => {
                let open = herdr_call(&self.cfg.mux, "workspace.list", json!({})).await;
                open.ok().and_then(|l| l["workspaces"].as_array().cloned())
            }
            false => Some(Vec::new()),
        };
        let Some(open) = open else {
            return Err("the multiplexer does not list its workspaces".into());
        };
        let asked = json!({ "cwd": folder, "label": name, "focus": false });
        let made = herdr_call(&self.cfg.mux, "workspace.create", asked)
            .await
            .map_err(|e| format!("no pane could be made: {e:#}"))?;
        let (Some(pane), Some(workspace)) = (
            made["root_pane"]["pane_id"].as_str(),
            made["workspace"]["workspace_id"].as_str(),
        ) else {
            return Err("no pane could be made".into());
        };
        // herdr 0.9.5 makes a new workspace for each call. Should one answer with a workspace
        // already open, a person may sit in it: nothing is typed there and it is not closed.
        if open.iter().any(|w| w["workspace_id"] == workspace) {
            return Err(format!("a workspace is already open on {folder}"));
        }
        Ok((pane.to_string(), workspace.to_string()))
    }

    async fn comeback_close(&self, workspace: Option<String>) {
        if let Some(workspace) = workspace {
            let asked = json!({ "workspace_id": workspace });
            if let Err(e) = herdr_call(&self.cfg.mux, "workspace.close", asked).await {
                eprintln!("agent-fleet host: the return: close {workspace}: {e:#}");
            }
        }
    }

    /// What those back held goes back to them: each task still left by them, and its blockers
    /// that were not resolved. Then a turn for the one this host started, if it has work to go
    /// on with.
    async fn comeback_give_back(&self) {
        let Some(list) = load::<List>(&self.cfg.data_dir, LIST) else {
            return;
        };
        for (agent, e) in &list.agents {
            if !matches!(e.state, Return::Unlisted | Return::Back) || e.gave {
                continue;
            }
            let Ok(state) = self.view().map(|v| v.state.clone()) else {
                return;
            };
            if !state.agents.contains_key(agent) {
                continue;
            }
            let mut all = true;
            let mut holds = e.holds.clone();
            self.unresolved(&mut holds);
            let fresh = |id: &&String| !e.settled.contains(id);
            let mut events = Vec::new();
            for task in holds.tasks.iter().filter(fresh) {
                let left = state.tasks.get(task).filter(|t| {
                    t.owner().is_none()
                        && !t.state().is_terminal()
                        && t.owner_or_last_owner() == Some(agent)
                });
                let Some(left) = left else { continue };
                let body = Known::TaskAssigned(TaskAssigned {
                    agent: agent.clone(),
                    lead: None,
                    expect: None,
                });
                let mut event = self.comeback_event(&list, agent, task, body).task(task);
                event.re = left.attempt().map(str::to_string);
                events.push((task, event));
            }
            for (id, b) in holds.blockers.iter().filter(|(id, _)| fresh(id)) {
                if state.blockers.contains_key(id) {
                    continue;
                }
                let body = Known::BlockerRaised(BlockerRaised {
                    agent: None,
                    what: b.what.clone(),
                    owner: b.owner.clone(),
                    unblocks_when: b.until.clone(),
                    wake_at: b.wake_at,
                    pid: None,
                    started: None,
                });
                let event = self.comeback_event(&list, agent, id, body).task(&b.task);
                events.push((id, event));
            }
            for (id, event) in events {
                all &= self.comeback_give(agent, e.attempt, id, event).await;
            }
            if all && e.typed {
                // Given back above, so the log has them.
                holds.blockers.clear();
                all = self.comeback_turn(&list, agent, &holds).await;
            }
            if all {
                self.comeback_entry(agent, e.attempt, None, |e| e.gave = true);
            }
        }
    }

    /// Writes one thing given back. A refusal of the hub is final and said once; only what was
    /// not written is tried again. Whether it is done with.
    async fn comeback_give(
        &self,
        agent: &str,
        attempt: u32,
        what: &str,
        event: Envelope<Known>,
    ) -> bool {
        match self.publish_outcome(event).await {
            PublishOutcome::Written { .. } => {}
            PublishOutcome::Refused(why) => {
                eprintln!("agent-fleet host: {agent} does not get {what} back: {why}");
            }
            PublishOutcome::Unwritten(_) => return false,
        }
        self.comeback_entry(agent, attempt, None, |e| e.settled.push(what.to_string()));
        true
    }

    /// An event of this list, the same however often it is written.
    fn comeback_event(&self, list: &List, agent: &str, what: &str, body: Known) -> Envelope<Known> {
        let ids = ["comeback", agent, what, &list.at.to_rfc3339()].map(String::from);
        let mut e = self.presence(body);
        e.id = dead_letter_id(&ids);
        e
    }

    /// Coming back is no turn. One message, only to an agent with an open task that waits on
    /// no question or blocker, whatever unread tells it has: one rung before may be due again
    /// only in an hour, and none says that there was a crash. A kind of its own, as a host's
    /// `INFO` never rings.
    async fn comeback_turn(&self, list: &List, agent: &str, holds: &Holds) -> bool {
        let Ok(state) = self.view().map(|v| v.state.clone()) else {
            return false;
        };
        let free = can_go_on(&state, agent, holds);
        if free.is_empty() {
            return true;
        }
        let body = Known::MsgSent(MsgSent {
            to: agent.to_string(),
            kind: TellKind::Back.wire().into(),
            reference: crate::agent_id::short(agent).into(),
            text: format!(
                "you were brought back after a crash. Your open task: {}. What you ran in the \
                 background before is gone: look before you go on.",
                free.join(", ")
            ),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let event = self.comeback_event(list, agent, "turn", body);
        !matches!(
            self.publish_outcome(event).await,
            PublishOutcome::Unwritten(_)
        )
    }

    /// The agents the return does not bring back, into what this pass tells, and who hears of
    /// each: one that is up, or nobody and it is on the card for the person. So is a coordinator
    /// that is not back though its program is there, whoever is up: it counts as up for the card
    /// that there is none (#3163), and what it waits for, a dialog say, is a person's. Beside that
    /// the agents whose start was given up.
    pub(in crate::host) async fn comeback_unreturned(
        &self,
        state: &State,
        cannot: &mut BTreeMap<String, String>,
    ) -> (BTreeMap<String, Vec<String>>, BTreeSet<String>) {
        let mut heard = BTreeMap::new();
        let mut given_up = BTreeSet::new();
        let on = self.comeback_switch();
        let list = load::<List>(&self.cfg.data_dir, LIST).filter(|_| on);
        let Some(list) = list else {
            self.comeback_withdraw(state, None).await;
            return (heard, given_up);
        };
        let root =
            |a: &str| (state.roles.get(a)).is_some_and(|r| r.level == Level::RootCoordinator);
        // One not back itself hears nothing, though its program may be there.
        let stuck = |a: &str| {
            let e = list.agents.get(a);
            e.is_some_and(|e| matches!(e.state, Return::GivenUp(_) | Return::Held(_)))
        };
        let up = |a: &String| state.agents.contains_key(a) && !stuck(a);
        let first_root = state.roles.keys().find(|a| root(a) && up(a));
        // Who hears of `agent`; `None` leaves it to the rule for any coordinator that is gone.
        let hearer = |agent: &str| match root(agent) {
            true => state.agents.contains_key(agent).then(Vec::new),
            false => {
                let lead = self.at_shell_leads(agent).into_iter().find(|l| up(l));
                Some(lead.or(first_root.cloned()).into_iter().collect())
            }
        };
        // While the card that none is up still stands, a coordinator's line waits, and only that.
        let here = format!("@{}", self.cfg.host);
        let none_up = (state.asks.values())
            .filter_map(|a| a.open()?.cause.as_deref())
            .any(|c| crate::host::vacancy::is_ours(c) && c.ends_with(&here));
        let now = Utc::now();
        let mut for_card = Vec::new();
        // While one that may need it is on its way, the card stays.
        let mut keep = false;
        for (agent, e) in &list.agents {
            if matches!(e.state, Return::Unlisted | Return::Back | Return::Left(_)) {
                continue;
            }
            let hears = hearer(agent);
            let nobody = hears.as_ref().is_some_and(Vec::is_empty);
            keep |= nobody;
            // A hold may clear itself soon, so early only one that is up hears of it.
            let held_for = match nobody || root(agent) {
                true => TELL_AFTER,
                false => HELD_TELL_AFTER,
            };
            let why = match &e.state {
                _ if !list.said => continue,
                Return::GivenUp(why) => format!("{why}, in pane {}", e.pane),
                Return::Held(why) if now - list.at >= held_for => why.clone(),
                Return::Wanted => match &list.waiting {
                    Some(w) if now - w.since >= TELL_AFTER => format!("waits for {}", w.why),
                    _ => continue,
                },
                _ => continue,
            };
            if nobody && !(none_up && root(agent)) {
                for_card.push(format!("{agent}: {why}"));
            }
            cannot.insert(
                agent.clone(),
                format!("not brought back after a crash: {why}"),
            );
            heard.extend(hears.map(|h| (agent.clone(), h)));
            if matches!(e.state, Return::GivenUp(_)) {
                given_up.insert(agent.clone());
            }
        }
        let cause = format!("comeback:{}@{}", list.at.timestamp(), self.cfg.host);
        self.comeback_withdraw(state, keep.then_some(&*cause)).await;
        if !for_card.is_empty() {
            self.comeback_card(state, cause, list.carded, for_card)
                .await;
        }
        (heard, given_up)
    }

    /// Takes back every open card of this host's returns but `current`: the slow pass leaves
    /// them alone, so nothing else does.
    async fn comeback_withdraw(&self, state: &State, current: Option<&str>) {
        let mine = format!("@{}", self.cfg.host);
        let stale = state.asks.iter().filter(|(_, a)| {
            a.open().and_then(|a| a.cause.as_deref()).is_some_and(|c| {
                c.starts_with("comeback:")
                    && !crate::host::vacancy::is_ours(c)
                    && c.ends_with(&mine)
                    && Some(c) != current
            })
        });
        for (id, _) in stale {
            let body = Known::AskWithdrawn(AskWithdrawn {
                answer: None,
                reason: "no agent of that crash is left to a person, or a newer card says it"
                    .into(),
                standing: None,
                quoted: None,
            });
            self.publish(self.presence(body).re(id)).await;
        }
    }

    /// One card for a crash, by the host's own way for what only a person can clear: those that
    /// are not back and of whom nobody up hears. One more of them makes it anew, with all.
    async fn comeback_card(&self, state: &State, cause: String, said: bool, lines: Vec<String>) {
        let mine = Some(cause.as_str());
        let all = state.asks.values();
        let cards: Vec<_> = all.filter(|a| a.ask().cause.as_deref() == mine).collect();
        let agent = |line: &str| line.split(": ").next().map(str::to_string);
        let named: Vec<_> = cards
            .iter()
            .filter(|a| !matches!(a, AskState::Withdrawn(_)))
            .flat_map(|a| a.ask().context.iter().flat_map(|c| c.lines()))
            .map(agent)
            .collect();
        let all_named = lines.iter().all(|l| named.contains(&agent(l)));
        // One raised that the log does not show yet is not raised again.
        let unseen = said && cards.is_empty();
        if all_named || unseen {
            return;
        }
        self.comeback_withdraw(state, None).await;
        let card = Known::AskRaised(AskRaised {
            goal_yes: None,
            addressee: None,
            passes: vec![],
            merge_yes: None,
            builds: None,
            note_options: vec![],
            not_urgent: false,
            rule: Some("only a person can clear it".into()),
            why: Some("Nobody else who is up hears of it.".into()),
            lead: None,
            reference: None,
            question: format!(
                "{} agents are not back on {} after a crash",
                lines.len(),
                self.cfg.host
            ),
            options: Vec::new(),
            recommendation: Some(
                "look in the pane a line names, its program may wait at a dialog; see \
                 `agent-fleet doctor --comeback` there and start what else you need"
                    .into(),
            ),
            context: Some(lines.join("\n")),
            cause: Some(cause),
        });
        let sent = self.publish_outcome(self.presence(card)).await;
        if !matches!(sent, PublishOutcome::Unwritten(_)) {
            self.comeback_list(|l| l.carded = true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 1;

    fn record() -> Record {
        Record {
            fleet_session: Some("sess-old".into()),
            args: Some(vec!["--settings".into(), "/s/fleet-settings.json".into()]),
            ..Default::default()
        }
    }

    fn table(args: &str, started: DateTime<Utc>) -> HashMap<u32, Proc> {
        let other = Proc {
            args: Some(args.into()),
            started: Some(started),
            ..Proc::default()
        };
        HashMap::from([(ME, Proc::default()), (7, other)])
    }

    #[test]
    fn a_survivor_is_found_by_its_session_its_settings_or_the_named_program() {
        let now = Utc::now();
        let found = |args: &str, seen: Option<&SessionSeen>| {
            outside(&table(args, now), ME, &record(), seen)
        };
        // Resumed by hand or by the multiplexer: it names the session.
        assert!(found("claude --resume sess-old", None).is_some());
        assert!(found("claude --resume=sess-old", None).is_some());
        assert!(found("sh -c 'claude --resume sess-old; :'", None).is_some());
        // A path that holds the id is no name of the session.
        let path = "zsh -c tail -f /tmp/claude-1/sess-old/tasks/a.output";
        assert_eq!(found(path, None), None);
        assert_eq!(found("claude --resume sess-older", None), None);
        // After `/clear` it names the old or no id; started new, none: the settings file.
        assert!(found("claude --settings /s/fleet-settings.json", None).is_some());
        assert_eq!(
            found("claude --settings /t/fleet-settings.json", None),
            None
        );
        let seen = |program, read_at| SessionSeen {
            session: "sess-new".into(),
            program,
            transcript: None,
            read_at,
        };
        let later = now + TimeDelta::seconds(5);
        assert!(found("claude", Some(&seen(7, later))).is_some());
        assert_eq!(found("claude", Some(&seen(8, later))), None);
        // The pid is another process now.
        let before = now - TimeDelta::seconds(5);
        assert_eq!(found("claude", Some(&seen(7, before))), None);
        // No list at all proves nothing.
        assert!(outside(&HashMap::new(), ME, &record(), None).is_some());
    }
}
