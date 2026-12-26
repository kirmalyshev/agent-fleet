//! The host's side of the start record (`crate::starts`): the records are kept right on every
//! scan, and an agent that is up with none gets one, if it is proved the fleet's own.

use std::collections::HashSet;

use super::*;
use crate::fleet_config::host_profile;
use crate::starts::{Origin, Own, Read, Record, Source};

impl Host {
    /// Moves and drops records, then records each agent up here that has none. `said` holds
    /// the unreadable records already reported.
    pub(super) async fn keep_starts(&self, said: &mut HashSet<String>) {
        let Ok(view) = self.view() else { return };
        let data = &self.cfg.data_dir;
        crate::starts::reconcile(data, &view.state, &self.cfg.host);
        let panes: Vec<(String, String)> = self
            .panes
            .read()
            .agents()
            .map(|(p, l)| (p.clone(), l.agent.clone()))
            .collect();
        for (pane, agent) in panes {
            if !view.state.agents.contains_key(&agent) {
                continue;
            }
            match crate::starts::read(data, &agent) {
                Read::Found(_) => {}
                // Left as it is: a newer version may have written it.
                Read::Unreadable(why) => {
                    if said.insert(agent.clone()) {
                        eprintln!("agent-fleet host: the start record of {agent}: {why}");
                    }
                }
                Read::Missing => {
                    if let Some(r) = self.running_record(&view.state, &agent, &pane).await {
                        crate::starts::save(data, &r);
                    }
                }
            }
        }
    }

    /// A restart is a start: its time, and its model, are the record's from now on. With no
    /// good record one is made as for any agent found running.
    pub(super) async fn record_restart(&self, agent: &str, pane: &str) {
        let data = &self.cfg.data_dir;
        let record = match crate::starts::read(data, agent) {
            Read::Found(mut r) => {
                r.at = Some(Utc::now());
                Some(*r)
            }
            _ => match self.view() {
                Ok(v) => self.running_record(&v.state, agent, pane).await,
                Err(_) => None,
            },
        };
        if let Some(r) = record {
            crate::starts::save(data, &r);
        }
    }

    /// The record of `agent`, running in `pane`, from what it runs with. `None` when it is not
    /// proved the fleet's own: its arguments load the fleet's settings, or this host spawned it
    /// into this pane and it runs the session last seen under its name.
    async fn running_record(&self, state: &State, agent: &str, pane: &str) -> Option<Record> {
        // Only herdr says how a program was started.
        if !matches!(self.cfg.mux, crate::mux::Mux::Herdr(_)) {
            return None;
        }
        let got = herdr_call(&self.cfg.mux, "agent.get", json!({ "target": pane }))
            .await
            .ok()?;
        let kind = got["agent"]["agent"].as_str()?.to_string();
        let procs = self.restart_procs(pane, &kind).await.ok()?;
        let (proc, running) = procs.first()?;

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

        let spawn = names
            .iter()
            .find_map(|a| crate::state::find_spawn(state, a))
            .filter(|s| !s.adopted && s.request.host == self.cfg.host)
            .filter(|s| s.result().is_some_and(|r| r.ok));
        if !own.settings_in(running) {
            let here = spawn?.result()?.pane.as_deref() == Some(pane);
            let session = got["agent"]["agent_session"]["value"].as_str()?;
            let saved = self.sessions.lock().unwrap().get(agent).cloned()?;
            if !here || saved.id != session || saved.kind != kind {
                return None;
            }
        }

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
        let (args, model, lost) = crate::starts::from_running(&kind, running, &theirs, &own);
        let scratch = scratch_dirs.into_iter().find(|d| d.is_dir());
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
        let cwd = proc["cwd"].as_str().unwrap_or_default().to_string();
        Some(Record {
            agent: agent.into(),
            args: own.settings_in(running).then_some(args),
            model: model.or_else(|| crate::starts::model_of(&theirs)),
            lost,
            folder: tree.unwrap_or(cwd),
            scratch,
            mux: self.cfg.mux.kind().into(),
            source,
            env,
            origin: Origin::Fleet,
            at: Some(Utc::now()),
            kind,
        })
    }
}
