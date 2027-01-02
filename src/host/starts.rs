//! The host's side of the start record (`crate::starts`): the records are kept right on every
//! scan, the session proved the fleet's is followed, and an agent that is up with none gets
//! one if it runs with the fleet's settings.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::*;
use crate::context_snapshot::SessionSeen;
use crate::fleet_config::host_profile;
use crate::mux::NotTaken;
use crate::presence::Life;
use crate::starts::{Origin, Own, Read, Record, Source};

/// The program in a pane, with the session herdr reports for it.
pub(super) struct InPane {
    pub(super) kind: String,
    pub(super) cwd: String,
    pub(super) args: Vec<String>,
    pub(super) session: Option<String>,
    pid: u32,
}

/// herdr gave no answer: the pass stops, so that a hung herdr holds the scan for one call's
/// timeout and not for one of each agent. The next scan goes on.
pub(super) struct Silent;

/// What this process has already looked at.
#[derive(Default)]
pub(in crate::host) struct Looked {
    /// The agents with something said about them.
    said: HashSet<String>,
    /// Agent → the session whose program was read and loads no settings file of the fleet: it
    /// is not read again.
    others: HashMap<String, Option<String>>,
    /// The agents seen running without the fleet's settings and with no good record.
    bare: HashSet<String>,
    /// The agents whose lead was told: also here, for when [`TOLD`] cannot be written.
    told: BTreeSet<String>,
}

/// How often a seen session that its agent's record does not name is taken again: the record
/// was written since, the program was not in front yet, or herdr did not answer.
const PROVE_AGAIN: Duration = Duration::from_secs(30);

/// The sessions to prove at once (#2215): a crash within seconds of a start, or after `/clear`,
/// must not find a record that waits for the next scan. The scan stays as the net.
#[derive(Default)]
pub(in crate::host) struct Proofs {
    due: Mutex<Due>,
    bell: tokio::sync::Notify,
}

#[derive(Default)]
struct Due {
    /// Agent → the session last seen for it, and the pane.
    last: HashMap<String, (String, String)>,
    /// Agent → its pane, and whether the session is new.
    waiting: BTreeMap<String, (String, bool)>,
}

/// The agents whose lead was told they cannot be put right, kept over a restart of the host.
const TOLD: &str = "starts-told.json";

/// Behind an agent's name in [`TOLD`]: that its start was given up was told too. Who heard before
/// that it is held has not heard of that. An older host drops such a name, and keeps the agent's.
const GIVEN_UP: &str = " given up";

impl Host {
    /// Moves and drops records, then looks at each agent up here: its proved session, or a
    /// record where it has none.
    pub(super) async fn keep_starts(self: &Arc<Self>, looked: &mut Looked) {
        let Ok(view) = self.view() else { return };
        let data = &self.cfg.data_dir;
        // What was read of a program says nothing of the one started since.
        for agent in std::mem::take(&mut *self.programs_started.lock().unwrap()) {
            looked.others.remove(&agent);
            looked.bare.remove(&agent);
        }
        let checkouts = self.cfg.checkouts_now().unwrap_or_default();
        crate::starts::reconcile(data, &view.state, &self.cfg.host, &checkouts);
        let panes: Vec<(String, String)> = self
            .panes
            .read()
            .agents()
            .map(|(p, l)| (p.clone(), l.agent.clone()))
            // A coordinator's chat (#2227) has no arguments to read, and the record kept
            // under its name is the one of the coordinator before the move: left as it is.
            .filter(|(p, _)| self.cfg.mux.has_processes(p))
            .collect();
        // Why each agent cannot be put right, and those seen with nothing to put right.
        let mut cannot: BTreeMap<String, String> = BTreeMap::new();
        let mut fine: BTreeSet<String> = BTreeSet::new();
        for (pane, agent) in panes {
            if !view.state.agents.contains_key(&agent) {
                continue;
            }
            let done = match crate::starts::read(data, &agent) {
                Read::Found(mut r) => {
                    self.complete_source(&view.state, &mut r, &pane);
                    match self.follow_session(&r, &pane, looked).await {
                        Ok(()) => {
                            self.right_look(&view.state, &r, &pane)
                                .await
                                .map(|seen| match seen {
                                    Some(Some(why)) => {
                                        cannot.insert(agent.clone(), why);
                                    }
                                    Some(None) => {
                                        fine.insert(agent.clone());
                                    }
                                    None => {}
                                })
                        }
                        e => e,
                    }
                }
                // Left as it is: a newer version may have written it.
                Read::Unreadable(why) => {
                    if looked.said.insert(agent.clone()) {
                        eprintln!("agent-fleet host: the start record of {agent}: {why}");
                    }
                    self.see_bare(&view.state, &agent, &pane, looked).await
                }
                Read::Missing => self.record_up(&view.state, &agent, &pane, looked).await,
            };
            if let Err(Silent) = done {
                eprintln!("agent-fleet host: start records: herdr did not answer; next scan");
                break;
            }
        }
        self.right_given_up(&view.state, &mut cannot);
        let (heard, given_up) = self.comeback_unreturned(&view.state, &mut cannot).await;
        self.tell_unrecorded(&view.state, looked, cannot, &heard, &given_up, &fine)
            .await;
    }

    /// A record made while the spawn record was lost says no source. Once that record is known
    /// again, of the same pane or folder, the profile, repository, model and project go in.
    fn complete_source(&self, state: &State, r: &mut Record, pane: &str) {
        if r.source != Source::Unknown {
            return;
        }
        let spawn = state
            .scratch_names(&r.agent)
            .find_map(|a| crate::state::find_spawn(state, a))
            .filter(|s| !s.adopted && s.request.host == self.cfg.host)
            .filter(|s| {
                s.result().filter(|x| x.ok).is_some_and(|x| {
                    x.pane.as_deref() == Some(pane) || x.worktree.as_deref() == Some(&r.folder)
                })
            });
        let Some(spawn) = spawn else { return };
        let Some(prof) = self.profile_of(&spawn.request) else {
            return;
        };
        r.source = Source::Profile {
            profile: spawn.request.profile.clone(),
            repo: spawn.request.repo.clone(),
        };
        r.model = r
            .model
            .take()
            .or_else(|| crate::starts::model_of(&prof.args));
        // A flag of the profile's is read again from it: not lost.
        r.lost.retain(|flag| !prof.args.contains(flag));
        if !prof.env.contains_key("AGENT_FLEET_PROJECT") {
            let project = crate::state::task_project(&spawn.request.repo);
            r.env
                .entry("AGENT_FLEET_PROJECT".into())
                .or_insert_with(|| project.into());
        }
        crate::starts::update(&self.cfg.data_dir, r);
    }

    /// The profile a spawn of this host asked for, as it reads now.
    fn profile_of(
        &self,
        request: &crate::event::SpawnRequested,
    ) -> Option<crate::fleet_config::Profile> {
        let checkout = self.cfg.checkouts_now().ok()?.remove(&request.repo)?;
        let config = self.cfg.config_dir.as_deref();
        Some(host_profile(&checkout, config, request).ok()?.1)
    }

    /// Marks an agent the fleet spawned that runs without its settings.
    async fn see_bare(
        &self,
        state: &State,
        agent: &str,
        pane: &str,
        looked: &mut Looked,
    ) -> Result<(), Silent> {
        if looked.others.contains_key(agent)
            && looked.others.get(agent) == Some(&self.pane_session(pane).await?)
        {
            return Ok(());
        }
        let Some(run) = self.in_pane(pane).await? else {
            return Ok(());
        };
        looked.others.insert(agent.into(), run.session.clone());
        if self.runs_bare(state, agent, &run) {
            looked.bare.insert(agent.into());
        } else {
            looked.bare.remove(agent);
        }
        Ok(())
    }

    /// Whether `run` is a program the fleet gives a settings file, running without one, in an
    /// agent this host spawned.
    fn runs_bare(&self, state: &State, agent: &str, run: &InPane) -> bool {
        crate::program::start::claude_setup(&run.kind)
            && crate::starts::spawned_here(state, agent, &self.cfg.host)
            && !self.own(state, agent).settings_in(&run.args)
    }

    /// The folders whose files the fleet hands `agent`.
    pub(super) fn own(&self, state: &State, agent: &str) -> Own {
        let mut dirs: Vec<PathBuf> = state
            .scratch_names(agent)
            .filter_map(crate::tmpdir::dir)
            .collect();
        dirs.extend(self.cfg.config_dir.as_ref().map(|d| d.join("lean")));
        Own {
            dirs,
            data: self.cfg.data_dir.clone(),
        }
    }

    /// What one pass has to say to each lead, in one message: the agents that cannot be put
    /// right, for want of a good record (bare, or down with an open task) or for the reason in
    /// `cannot`. An agent counts as told once every message that names it went out. A healthy
    /// one with no record is `doctor`'s line.
    async fn tell_unrecorded(
        &self,
        state: &State,
        looked: &mut Looked,
        cannot: BTreeMap<String, String>,
        heard: &BTreeMap<String, Vec<String>>,
        given_up: &BTreeSet<String>,
        fine: &BTreeSet<String>,
    ) {
        let data = &self.cfg.data_dir;
        let path = data.join(TOLD);
        let mut told: BTreeSet<String> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let before = told.clone();
        told.extend(looked.told.iter().cloned());
        let bare = looked
            .bare
            .iter()
            .filter(|a| state.agents.contains_key(a))
            .map(|a| (a.as_str(), "runs without the fleet's settings"));
        let down = state
            .tasks
            .values()
            .filter_map(|t| t.owner())
            .filter(|a| {
                matches!(
                    state.life(a, Utc::now()),
                    Life::Down { .. } | Life::Gone { .. }
                ) && !state.successors.contains_key(*a)
                    && crate::starts::spawned_here(state, a, &self.cfg.host)
            })
            .map(|a| (a, "is down with an open task"));
        let mut wanted: BTreeMap<String, String> = bare
            .chain(down)
            .filter_map(|(a, how)| {
                let why = crate::starts::wanting(data, a)?;
                let text = format!(
                    "{how}, and there is no good record of how it was started ({why}). Start it \
                     again or hand its task on."
                );
                Some((a.to_string(), text))
            })
            .collect();
        wanted.extend(cannot);
        // A later loss is told again only after it was seen right (a good record, where that
        // was what it wanted), or once it is neither wanted here nor remembered: an agent that
        // never came up is wanted and not remembered.
        told.retain(|a| {
            let a = a.strip_suffix(GIVEN_UP).unwrap_or(a);
            wanted.contains_key(a) || (state.agents.remembers(a) && !fine.contains(a))
        });
        let mark = |a: &str| match given_up.contains(a) {
            true => format!("{a}{GIVEN_UP}"),
            false => a.to_string(),
        };
        let mut by_lead: BTreeMap<String, Vec<(&str, &str)>> = BTreeMap::new();
        for (agent, why) in &wanted {
            if told.contains(&mark(agent)) {
                continue;
            }
            let leads = heard.get(agent).cloned();
            for lead in leads.unwrap_or_else(|| self.at_shell_leads(agent)) {
                by_lead.entry(lead).or_default().push((agent, why));
            }
        }
        let mut unsent: BTreeSet<&str> = BTreeSet::new();
        for (lead, agents) in &by_lead {
            let lines: Vec<String> = agents
                .iter()
                .map(|(agent, why)| format!("{agent}: {why}"))
                .collect();
            let m = Known::MsgSent(MsgSent {
                to: lead.clone(),
                kind: "BLOCKED".into(),
                reference: match agents.as_slice() {
                    [(one, _)] => short(one).into(),
                    _ => "starts".into(),
                },
                text: format!(
                    "the host cannot put right or bring back:\n{}",
                    lines.join("\n")
                ),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            if !self.publish(self.presence(m)).await {
                unsent.extend(agents.iter().map(|(a, _)| *a));
            }
        }
        let named = by_lead.values().flatten().map(|(a, _)| *a);
        let named = named.filter(|a| !unsent.contains(a));
        told.extend(named.flat_map(|a| [a.to_string(), mark(a)]));
        looked.told.clone_from(&told);
        if told != before
            && let Err(e) = serde_json::to_vec(&told)
                .map_err(std::io::Error::from)
                .and_then(|b| crate::files::write_private(data, TOLD, &b))
        {
            eprintln!("agent-fleet host: {}: {e}", data.join(TOLD).display());
        }
    }

    /// `agent` was seen in `pane` with `session`. Only queued, as the caller holds the panes.
    pub(super) fn session_seen(&self, agent: &str, pane: &str, session: &str) {
        let mut due = self.proofs.due.lock().unwrap();
        if due.last.get(agent).is_some_and(|(s, _)| s == session) {
            return;
        }
        due.last.insert(agent.into(), (session.into(), pane.into()));
        due.waiting.insert(agent.into(), (pane.into(), true));
        self.proofs.bell.notify_one();
    }

    /// Proves what is queued, as it comes: a herdr that does not answer holds up only this.
    pub(super) async fn prove_loop(self: Arc<Self>) {
        let mut looked = Looked::default();
        let mut again = tokio::time::interval(PROVE_AGAIN);
        again.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = self.proofs.bell.notified() => {}
                _ = again.tick() => self.queue_unproved(),
            }
            self.prove_waiting(&mut looked).await;
        }
    }

    /// Queues again each agent up whose record does not name the last session seen for it.
    pub(super) fn queue_unproved(&self) {
        let seen = self.proofs.due.lock().unwrap().last.clone();
        for (agent, (session, pane)) in seen {
            let up = self
                .panes
                .read()
                .running(&pane)
                .is_some_and(|l| l.agent == agent);
            if !up {
                continue;
            }
            // A status line may have proved a later one than herdr ever named.
            let latest = self
                .sessions
                .lock()
                .unwrap()
                .get(&agent)
                .map(|s| s.id.clone());
            let latest = latest.unwrap_or(session);
            let wanting = match crate::starts::read(&self.cfg.data_dir, &agent) {
                Read::Found(r) => {
                    r.settings_file().is_some() && r.fleet_session.as_ref() != Some(&latest)
                }
                Read::Missing => true,
                Read::Unreadable(_) => false,
            };
            if wanting {
                let mut due = self.proofs.due.lock().unwrap();
                due.waiting.entry(agent).or_insert((pane, false));
            }
        }
    }

    pub(super) async fn prove_waiting(&self, looked: &mut Looked) {
        let waiting = std::mem::take(&mut self.proofs.due.lock().unwrap().waiting);
        let data = &self.cfg.data_dir;
        for (agent, (pane, new)) in waiting {
            if !self.cfg.mux.has_processes(&pane) {
                continue;
            }
            if new {
                looked.others.remove(&agent);
            }
            // That there is no record is the scan's to say, once.
            looked.said.insert(agent.clone());
            // What herdr did not answer is taken again by `queue_unproved`.
            let _ = match crate::starts::read(data, &agent) {
                Read::Found(r) => self.follow_session(&r, &pane, looked).await,
                Read::Missing => match self.view() {
                    Ok(view) => self.record_up(&view.state, &agent, &pane, looked).await,
                    Err(_) => Ok(()),
                },
                // Left as it is: a newer version may have written it.
                Read::Unreadable(_) => Ok(()),
            };
        }
    }

    /// A program was started for `agent`: what was read of its pane before is forgotten.
    pub(crate) fn program_started(&self, agent: &str) {
        self.proofs.due.lock().unwrap().last.remove(agent);
        self.programs_started.lock().unwrap().insert(agent.into());
        // The last program's word: the new one's first status line must be written at once.
        let file = crate::context_snapshot::session_file(&self.cfg.data_dir, agent);
        let _ = std::fs::remove_file(file);
    }

    /// The record of an agent that is up with none.
    async fn record_up(
        &self,
        state: &State,
        agent: &str,
        pane: &str,
        looked: &mut Looked,
    ) -> Result<(), Silent> {
        if looked.others.contains_key(agent)
            && looked.others.get(agent) == Some(&self.pane_session(pane).await?)
        {
            return Ok(());
        }
        let Some(run) = self.in_pane(pane).await? else {
            return Ok(());
        };
        let session = run.session.clone();
        let bare = self.runs_bare(state, agent, &run);
        match self.running_record(state, agent, pane, run) {
            Some(r) => crate::starts::save(&self.cfg.data_dir, &r),
            None => {
                if bare {
                    looked.bare.insert(agent.into());
                }
                looked.others.insert(agent.into(), session);
                if looked.said.insert(agent.into()) {
                    eprintln!(
                        "agent-fleet host: no record of how {agent} was started: the program in \
                         its pane loads no settings file of the fleet"
                    );
                }
            }
        }
        Ok(())
    }

    /// A restart is a start: its time is the record's from now on. With no good record one is made as for any agent found running.
    pub(super) async fn record_restart(&self, agent: &str, pane: &str) {
        if !self.cfg.mux.has_processes(pane) {
            return;
        }
        let data = &self.cfg.data_dir;
        let record = match crate::starts::read(data, agent) {
            Read::Found(mut r) => {
                r.at = Some(Utc::now());
                Some(*r)
            }
            _ => match (self.view(), self.in_pane(pane).await) {
                (Ok(v), Ok(Some(run))) => self.running_record(&v.state, agent, pane, run),
                _ => None,
            },
        };
        if let Some(r) = record {
            crate::starts::save(data, &r);
        }
    }

    /// `None` when herdr refused the call (the pane is gone).
    async fn ask(&self, method: &str, params: Value) -> Result<Option<Value>, Silent> {
        match herdr_call(&self.cfg.mux, method, params).await {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.is::<NotTaken>() => Ok(None),
            Err(_) => Err(Silent),
        }
    }

    /// The session herdr reports for `pane`'s agent.
    async fn pane_session(&self, pane: &str) -> Result<Option<String>, Silent> {
        let got = self.ask("agent.get", json!({ "target": pane })).await?;
        Ok(got.and_then(|g| session_of(&g["agent"])))
    }

    /// What runs in `pane`. `None` when it cannot be read, or its session changed between the
    /// two looks around the arguments: they would not be one program's.
    pub(super) async fn in_pane(&self, pane: &str) -> Result<Option<InPane>, Silent> {
        // Only herdr says how a program was started.
        if !self.cfg.mux.is_herdr() || !self.cfg.mux.has_processes(pane) {
            return Ok(None);
        }
        let Some(got) = self.ask("agent.get", json!({ "target": pane })).await? else {
            return Ok(None);
        };
        let Some(kind) = got["agent"]["agent"].as_str().map(str::to_string) else {
            return Ok(None);
        };
        let session = session_of(&got["agent"]);
        let target = json!({ "pane_id": pane });
        let Some(info) = self.ask("pane.process_info", target).await? else {
            return Ok(None);
        };
        let procs = super::restart::procs_of(&info["process_info"], &kind);
        let Some((proc, args)) = procs.into_iter().next() else {
            return Ok(None);
        };
        if self.pane_session(pane).await? != session {
            return Ok(None);
        }
        Ok(Some(InPane {
            pid: proc["pid"].as_u64().unwrap_or(0).try_into().unwrap_or(0),
            kind,
            cwd: proc["cwd"].as_str().unwrap_or_default().to_string(),
            args,
            session,
        }))
    }

    /// The session `agent`'s status line last named, when herdr names none: only from the
    /// program `pid` itself, written since it started, and fresh.
    fn named_session(&self, agent: &str, pid: u32) -> Option<String> {
        let seen = crate::context_snapshot::read_session(&self.cfg.data_dir, agent)?;
        is_of(&seen, pid, crate::platform::started(pid), Utc::now()).then_some(seen.session)
    }

    /// Takes a new session id (`/clear`) into `record`, only from a program that runs with the
    /// record's settings file. Where nothing can be read the field stays.
    async fn follow_session(
        &self,
        record: &Record,
        pane: &str,
        looked: &mut Looked,
    ) -> Result<(), Silent> {
        let Some(file) = record.settings_file() else {
            return Ok(());
        };
        let seen = self.pane_session(pane).await?;
        // Where herdr names none, the status line may have named another.
        let new = match &seen {
            Some(_) => seen != record.fleet_session,
            // Also where the record is right and `sessions.json`, which only herdr's word
            // moves, still holds an older one: the agent would be held for ever.
            None => crate::context_snapshot::read_session(&self.cfg.data_dir, &record.agent)
                .is_some_and(|line| {
                    let named = self.sessions.lock().unwrap();
                    Some(&line.session) != record.fleet_session.as_ref()
                        || named
                            .get(&record.agent)
                            .is_some_and(|s| s.id != line.session)
                }),
        };
        if !new || looked.others.get(&record.agent) == Some(&seen) {
            return Ok(());
        }
        let Some(run) = self.in_pane(pane).await? else {
            return Ok(());
        };
        if !crate::starts::loads(&run.args, file) {
            looked.others.insert(record.agent.clone(), run.session);
            return Ok(());
        }
        // Read again: a start meanwhile wrote a record of its own.
        let data = &self.cfg.data_dir;
        let session = run
            .session
            .clone()
            .or_else(|| self.named_session(&record.agent, run.pid));
        if let Some(session) = session
            && let Read::Found(mut now) = crate::starts::read(data, &record.agent)
            && now.settings_file() == Some(file)
        {
            if run.session.is_none() {
                self.remember_session(&record.agent, &run.kind, &session);
            }
            now.fleet_session = Some(session);
            crate::starts::update(data, &now);
        }
        Ok(())
    }

    /// The record of `agent`, running `run` in `pane`, from what it runs with. `None` unless
    /// its arguments load the fleet's own settings: nothing weaker proves it the fleet's.
    fn running_record(
        &self,
        state: &State,
        agent: &str,
        pane: &str,
        run: InPane,
    ) -> Option<Record> {
        let names: Vec<&str> = state.scratch_names(agent).collect();
        let scratch_dirs: Vec<PathBuf> =
            names.iter().filter_map(|a| crate::tmpdir::dir(a)).collect();
        let own = self.own(state, agent);
        if !own.settings_in(&run.args) {
            return None;
        }
        let spawn = names
            .iter()
            .find_map(|a| crate::state::find_spawn(state, a))
            .filter(|s| !s.adopted && s.request.host == self.cfg.host)
            .filter(|s| {
                s.result()
                    .is_some_and(|r| r.ok && r.pane.as_deref() == Some(pane))
            });

        let profile = spawn.and_then(|s| self.profile_of(&s.request));
        let source = match spawn {
            Some(s) => Source::Profile {
                profile: s.request.profile.clone(),
                repo: s.request.repo.clone(),
            },
            None if short(agent) == crate::event::COORDINATOR => Source::Coordinator,
            None => Source::Unknown,
        };
        let theirs = profile.as_ref().map(|p| p.args.clone()).unwrap_or_default();
        let (args, model, lost) = crate::starts::from_running(&run.kind, &run.args, &theirs, &own);
        // As really named: the folder of the settings file it loads, when that is a scratch.
        let loaded = scratch_dirs.iter().find(|d| {
            let file = d.join("fleet-settings.json");
            crate::starts::loads(&run.args, &file.to_string_lossy())
        });
        let scratch = loaded
            .or_else(|| scratch_dirs.iter().find(|d| d.is_dir()))
            .cloned();
        let mut env = BTreeMap::new();
        if let Some(d) = &scratch {
            for name in ["TMPDIR", "TMP", "TEMP"] {
                env.insert(name.to_string(), d.to_string_lossy().into_owned());
            }
        }
        if let (Some(s), Some(p)) = (spawn, &profile)
            && !p.env.contains_key("AGENT_FLEET_PROJECT")
        {
            let project = crate::state::task_project(&s.request.repo);
            env.insert("AGENT_FLEET_PROJECT".into(), project.into());
        }
        let tree = spawn.and_then(|s| s.result()?.worktree.clone());
        Some(Record {
            agent: agent.into(),
            args: Some(args),
            model: model.or_else(|| crate::starts::model_of(&theirs)),
            lost,
            folder: tree.unwrap_or(run.cwd),
            scratch,
            mux: self.cfg.mux.kind().into(),
            source,
            env,
            origin: Origin::Fleet,
            asks_nothing: crate::program::Program::of(&run.kind)
                .is_some_and(|p| p.asking.widest(&run.args)),
            fleet_session: run.session.or_else(|| self.named_session(agent, run.pid)),
            at: Some(Utc::now()),
            kind: run.kind,
        })
    }
}

/// Whether `seen` is the word of the program `pid`, started at `started`.
fn is_of(
    seen: &SessionSeen,
    pid: u32,
    started: Option<chrono::DateTime<Utc>>,
    now: chrono::DateTime<Utc>,
) -> bool {
    seen.program == pid
        && started.is_some_and(|at| seen.read_at >= at)
        && now - seen.read_at <= crate::state::SNAPSHOT_FRESH
}

/// The session an `agent.get` answer's agent reports.
fn session_of(agent: &Value) -> Option<String> {
    let session = agent["agent_session"]["value"].as_str();
    session.filter(|s| !s.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_session_counts_only_from_the_pane_s_own_program_and_fresh() {
        let now = Utc::now();
        let min = chrono::Duration::minutes;
        let seen = |read_at| SessionSeen {
            transcript: None,
            session: "s".into(),
            program: 7,
            read_at,
        };
        assert!(is_of(&seen(now), 7, Some(now - min(1)), now));
        // A `claude` the agent started itself names its own program.
        assert!(!is_of(&seen(now), 8, Some(now - min(1)), now));
        assert!(
            !is_of(&seen(now - min(2)), 7, Some(now - min(1)), now),
            "before this start"
        );
        assert!(
            !is_of(&seen(now - min(11)), 7, Some(now - min(20)), now),
            "stale"
        );
        assert!(
            !is_of(&seen(now), 7, None, now),
            "no start to set it against"
        );
    }
}
