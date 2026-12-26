//! The host's side of the start record (`crate::starts`): the records are kept right on every
//! scan, the session proved the fleet's is followed, and an agent that is up with none gets
//! one if it runs with the fleet's settings.

use std::collections::{HashMap, HashSet};

use super::*;
use crate::fleet_config::host_profile;
use crate::mux::NotTaken;
use crate::starts::{Origin, Own, Read, Record, Source};

/// The program in a pane, with the session herdr reports for it.
struct InPane {
    kind: String,
    cwd: String,
    args: Vec<String>,
    session: Option<String>,
}

/// herdr gave no answer: the pass stops, so that a hung herdr holds the scan for one call's
/// timeout and not for one of each agent. The next scan goes on.
struct Silent;

/// What this process has already looked at.
#[derive(Default)]
pub(super) struct Looked {
    /// The agents with something said about them.
    said: HashSet<String>,
    /// Agent → the session whose program was read and loads no settings file of the fleet: it
    /// is not read again.
    others: HashMap<String, Option<String>>,
}

impl Host {
    /// Moves and drops records, then looks at each agent up here: its proved session, or a
    /// record where it has none.
    pub(super) async fn keep_starts(&self, looked: &mut Looked) {
        let Ok(view) = self.view() else { return };
        let data = &self.cfg.data_dir;
        crate::starts::reconcile(data, &view.state, &self.cfg.host);
        let panes: Vec<(String, String)> = self
            .panes
            .read()
            .agents()
            .map(|(p, l)| (p.clone(), l.agent.clone()))
            // A coordinator's chat (#2227) has no arguments to read, and the record kept
            // under its name is the one of the coordinator before the move: left as it is.
            .filter(|(p, _)| self.cfg.mux.has_processes(p))
            .collect();
        for (pane, agent) in panes {
            if !view.state.agents.contains_key(&agent) {
                continue;
            }
            let done = match crate::starts::read(data, &agent) {
                Read::Found(r) => self.follow_session(&r, &pane, looked).await,
                // Left as it is: a newer version may have written it.
                Read::Unreadable(why) => {
                    if looked.said.insert(agent.clone()) {
                        eprintln!("agent-fleet host: the start record of {agent}: {why}");
                    }
                    Ok(())
                }
                Read::Missing => self.record_up(&view.state, &agent, &pane, looked).await,
            };
            if let Err(Silent) = done {
                eprintln!("agent-fleet host: start records: herdr did not answer; next scan");
                break;
            }
        }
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
        match self.running_record(state, agent, pane, run) {
            Some(r) => crate::starts::save(&self.cfg.data_dir, &r),
            None => {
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
    async fn in_pane(&self, pane: &str) -> Result<Option<InPane>, Silent> {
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
            kind,
            cwd: proc["cwd"].as_str().unwrap_or_default().to_string(),
            args,
            session,
        }))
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
        if seen.is_none()
            || seen == record.fleet_session
            || looked.others.get(&record.agent) == Some(&seen)
        {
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
        if run.session.is_some()
            && let Read::Found(mut now) = crate::starts::read(data, &record.agent)
            && now.settings_file() == Some(file)
        {
            now.fleet_session = run.session;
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
        let data = &self.cfg.data_dir;
        let names: Vec<&str> = state.scratch_names(agent).collect();
        let scratch_dirs: Vec<PathBuf> =
            names.iter().filter_map(|a| crate::tmpdir::dir(a)).collect();
        let mut dirs = scratch_dirs.clone();
        dirs.extend(self.cfg.config_dir.as_ref().map(|d| d.join("lean")));
        let own = Own {
            dirs,
            data: data.clone(),
        };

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

        let profile = spawn.and_then(|s| {
            let checkout = self.cfg.checkouts_now().ok()?.remove(&s.request.repo)?;
            let config = self.cfg.config_dir.as_deref();
            Some(host_profile(&checkout, config, &s.request).ok()?.1)
        });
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
            fleet_session: run.session,
            at: Some(Utc::now()),
            kind: run.kind,
        })
    }
}

/// The session an `agent.get` answer's agent reports.
fn session_of(agent: &Value) -> Option<String> {
    let session = agent["agent_session"]["value"].as_str();
    session.filter(|s| !s.is_empty()).map(str::to_string)
}
