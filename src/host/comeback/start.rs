//! The return itself (#2215): behind `[comeback] start` in the machine's fleet.toml, one agent
//! of the list after another is started from its record. One to a crash for each: a start whose
//! line may have been typed is never typed again. The verdict, the order and the list are the
//! parent's; nothing here closes a pane that has a program in it.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::Ordering;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use super::{LIST, List, load, rank, save};
use crate::comeback::{Verdict, Way};
use crate::context_snapshot::SessionSeen;
use crate::event::{
    AskRaised, AskWithdrawn, BlockerRaised, Envelope, Known, Level, MsgSent, TaskAssigned,
};
use crate::heavy::Measure;
use crate::host::Host;
use crate::host::delivery::dead_letter_id;
use crate::host::restart::right::Outcome;
use crate::mux::herdr_call;
use crate::platform::Proc;
use crate::returns::{Entry, STARTING_AT_MOST, State as Return};
use crate::starts::{Read, Record, Source};
use crate::state::{AskState, State};

/// How long a start that typed nothing waits for its next try.
const AGAIN_AFTER: TimeDelta = TimeDelta::minutes(5);

/// How long after the list is made the coordinator waits while the hub does not say whether
/// another is up. Then it starts: a fleet with none is the worse case.
const ROOT_UNKNOWN_FOR: TimeDelta = TimeDelta::minutes(10);

/// How long the return waits for room, or an agent stays held, before somebody is told.
const TELL_AFTER: TimeDelta = TimeDelta::minutes(15);

/// What the return waits for, since when: in the list, for the log and `doctor`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Waiting {
    pub(super) since: DateTime<Utc>,
    pub(super) why: String,
}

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
                .is_some_and(|args| marks.iter().flatten().any(|m| args.contains(m)))
    });
    if let Some((pid, _)) = named {
        return Some(format!(
            "process {pid} names its session or its settings file, so it may run already"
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
                "the program its status line named (process {}) still runs",
                seen.program
            )
        })
}

impl Host {
    fn comeback_switch(&self) -> bool {
        let dir = self.cfg.config_dir.as_deref();
        dir.is_some_and(crate::fleet_config::comeback_start)
    }

    fn heavy_rule(&self) -> crate::heavy::Rule {
        let dir = self.cfg.config_dir.as_deref();
        let set = dir.and_then(|d| crate::fleet_config::heavy_config(d).ok().flatten());
        set.unwrap_or(crate::heavy::Rule {
            max_load_per_core: f64::INFINITY,
            min_memory_free: crate::state::Limits::default().min_memory_free,
        })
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
        if self.comeback_switch() {
            self.comeback_give_back().await;
            self.comeback_next(&measure(), now).await;
        } else {
            self.comeback_list(|l| l.waiting = None);
        }
        self.comeback_busy.store(false, Ordering::SeqCst);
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
        due.sort_by_key(|(a, e)| (rank(&state, a, &e.holds.tasks), *a));
        if due.is_empty() {
            self.comeback_list(|l| l.waiting = None);
            return;
        }
        if let Err(why) = crate::heavy::room(&self.heavy_rule(), measure) {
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
        let settle = TimeDelta::seconds(crate::heavy::settle_secs(measure));
        if list.last_start.is_some_and(|t| now - t < settle) {
            return;
        }
        for (agent, e) in due {
            if self.comeback_one(&state, agent, e, list.at).await {
                self.comeback_list(|l| l.last_start = Some(Utc::now()));
                return;
            }
        }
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
                self.comeback_entry(agent, attempt, Some(Return::Back), |_| {});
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
            coordinator
                .then(|| self.comeback_other_root(agent, since))
                .flatten()
        };
        if let Some(why) = self.comeback_elsewhere(&record).or_else(second) {
            hold(why);
            return false;
        }
        let (pane, made) = match way {
            Way::NewPane => match self.comeback_pane(state, agent, &record).await {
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
        let mut elsewhere = None;
        let mut typed = false;
        let about_to_type = || {
            // Right before the line: the setup takes seconds.
            elsewhere = self.comeback_elsewhere(&record).or_else(second);
            typed = elsewhere.is_none()
                && self
                    .comeback_entry(agent, attempt, None, |e| e.typed = true)
                    .is_some();
            typed
        };
        let start = self.start_recorded(&record, &pane, about_to_type);
        let limit = (STARTING_AT_MOST - TimeDelta::seconds(10)).to_std();
        let outcome = tokio::time::timeout(limit.unwrap_or_default(), start).await;
        let again = Some(Utc::now() + AGAIN_AFTER);
        let (to, not_before) = match outcome {
            Ok(Outcome::Up) => (Return::Back, None),
            Ok(Outcome::Later) => (Return::Wanted, None),
            Ok(Outcome::Failed(why)) => (Return::GivenUp(why), None),
            Ok(Outcome::NotTyped(why)) => (Return::Held(elsewhere.unwrap_or(why)), again),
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
        } else if to == Return::Back {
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
        state: &State,
        agent: &str,
        record: &Record,
    ) -> Result<(String, String), String> {
        let folder = &record.folder;
        if !Path::new(folder).is_dir() {
            return Err(format!("its folder {folder} is gone"));
        }
        let name = crate::agent_id::short(agent);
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
        // herdr may answer with a workspace already open on the folder.
        let taken = state
            .agents
            .iter()
            .any(|(id, a)| id != agent && a.pane.as_deref() == Some(pane));
        if taken {
            return Err(format!("the pane in {folder} is another agent's"));
        }
        if let Err(e) = crate::pane_setup::pane_ready(&self.cfg.mux, pane, name).await {
            self.comeback_close(Some(workspace.to_string())).await;
            return Err(format!("the shell of a new pane did not answer: {e:#}"));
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
    /// on with and nothing else wakes it.
    async fn comeback_give_back(&self) {
        let Some(list) = load::<List>(&self.cfg.data_dir, LIST) else {
            return;
        };
        for (agent, e) in &list.agents {
            if e.state != Return::Back || e.gave {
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
            for task in &holds.tasks {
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
                all &= self.publish(event).await;
            }
            for (id, b) in &holds.blockers {
                if state.blockers.contains_key(id) {
                    continue;
                }
                let body = Known::BlockerRaised(BlockerRaised {
                    what: b.what.clone(),
                    owner: b.owner.clone(),
                    unblocks_when: b.until.clone(),
                    wake_at: b.wake_at,
                    pid: None,
                    started: None,
                });
                let event = self.comeback_event(&list, agent, id, body).task(&b.task);
                all &= self.publish(event).await;
            }
            if all && e.typed {
                all = self.comeback_turn(&list, agent, &holds.tasks).await;
            }
            if all {
                self.comeback_entry(agent, e.attempt, None, |e| e.gave = true);
            }
        }
    }

    /// An event of this list, the same however often it is written.
    fn comeback_event(&self, list: &List, agent: &str, what: &str, body: Known) -> Envelope<Known> {
        let ids = ["comeback", agent, what, &list.at.to_rfc3339()].map(String::from);
        let mut e = self.presence(body);
        e.id = dead_letter_id(&ids);
        e
    }

    /// Coming back is no turn. One message, only to an agent with an open task that waits on
    /// no question or blocker, and none where unread tells are still to ring: they ring it.
    async fn comeback_turn(&self, list: &List, agent: &str, tasks: &[String]) -> bool {
        let Ok(state) = self.view().map(|v| v.state.clone()) else {
            return false;
        };
        let to_me = |to: &str| state.recipient(to).is_some_and(|r| r == agent);
        if state.msgs().values().any(|m| to_me(&m.to))
            || state
                .unread()
                .values()
                .any(|u| u.rings < u.msg.max_rings() && to_me(&u.msg.to))
        {
            return true;
        }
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
            state
                .blockers
                .values()
                .any(|b| b.task.as_ref() == Some(task))
        };
        let free: Vec<&str> = tasks
            .iter()
            .filter(|t| {
                state
                    .tasks
                    .get(*t)
                    .is_some_and(|x| !x.state().is_terminal())
            })
            .filter(|t| !asked(t) && !blocked(t))
            .map(String::as_str)
            .collect();
        if free.is_empty() {
            return true;
        }
        let body = Known::MsgSent(MsgSent {
            to: agent.to_string(),
            kind: "INFO".into(),
            reference: crate::agent_id::short(agent).into(),
            text: format!(
                "you were brought back after a crash. Your open task: {}. What you ran in the \
                 background before is gone: look before you go on.",
                free.join(", ")
            ),
            closes: Vec::new(),
            group: None,
        });
        let event = self.comeback_event(list, agent, "turn", body);
        self.publish(event).await
    }

    /// The agents the return does not bring back, into what this pass tells the leads; and a
    /// card for the person while the coordinator is among them and no lead is up to hear it.
    pub(in crate::host) async fn comeback_unreturned(
        &self,
        state: &State,
        cannot: &mut BTreeMap<String, String>,
    ) {
        let on = self.comeback_switch();
        let Some(list) = load::<List>(&self.cfg.data_dir, LIST) else {
            return;
        };
        let now = Utc::now();
        let mut held = Vec::new();
        for (agent, e) in list.agents.iter().filter(|_| on && list.said) {
            let why = match &e.state {
                Return::GivenUp(why) => why.clone(),
                Return::Held(why) if now - list.at >= TELL_AFTER => why.clone(),
                Return::Wanted => match &list.waiting {
                    Some(w) if now - w.since >= TELL_AFTER => format!("waits for {}", w.why),
                    _ => continue,
                },
                _ => continue,
            };
            held.push((agent.clone(), why.clone()));
            cannot.insert(
                agent.clone(),
                format!("not brought back after a crash: {why}"),
            );
        }
        self.comeback_card(state, &list, held).await;
    }

    /// One card for a crash, by the host's own way for what only a person can clear, while some
    /// are not brought back and neither the coordinator nor a lead of theirs is up to hear it.
    async fn comeback_card(&self, state: &State, list: &List, held: Vec<(String, String)>) {
        let cause = format!("comeback:{}@{}", list.at.timestamp(), self.cfg.host);
        let open = state.asks.iter().find(|(_, a)| {
            a.open()
                .is_some_and(|a| a.cause.as_deref() == Some(cause.as_str()))
        });
        if held.is_empty() {
            if let Some((id, _)) = open {
                let body = Known::AskWithdrawn(AskWithdrawn {
                    answer: None,
                    reason: "nobody waits to come back any more".into(),
                });
                self.publish(self.presence(body).re(id)).await;
            }
            return;
        }
        let root_up = state
            .roles
            .iter()
            .any(|(id, r)| r.level == Level::RootCoordinator && state.agents.contains_key(id));
        let heard = root_up
            || held.iter().any(|(agent, _)| {
                let leads = self.at_shell_leads(agent);
                leads.iter().any(|l| state.agents.contains_key(l))
            });
        if list.carded || heard {
            return;
        }
        let lines: Vec<String> = held
            .iter()
            .map(|(agent, why)| format!("{agent}: {why}"))
            .collect();
        let card = Known::AskRaised(AskRaised {
            addressee: None,
            passes: vec![],
            note_options: vec![],
            not_urgent: false,
            rule: Some("only a person can clear it".into()),
            why: Some("No coordinator or lead is up to hear of it.".into()),
            lead: None,
            reference: None,
            question: format!(
                "{} agents are not back on {} after a crash",
                held.len(),
                self.cfg.host
            ),
            options: Vec::new(),
            recommendation: Some(
                "see `agent-fleet doctor --comeback` there and start what you need".into(),
            ),
            context: Some(lines.join("\n")),
            cause: Some(cause),
        });
        if self.publish(self.presence(card)).await {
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
