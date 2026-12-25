//! #1968: the pass that says which of this host's agents behind their program's installed version
//! it would restart. It types nothing and asks for no restart.

use super::restart::Stop;
use super::*;
use crate::update_restart::{FILE, Facts, waits};

impl Host {
    /// Writes a line per agent that is behind to `restart-dry.json`, and logs each new one.
    pub(crate) async fn restart_dry(self: &Arc<Self>, procs: &scan::Procs) {
        let Ok(view) = self.view() else { return };
        let state = &view.state;
        let looked = crate::behind::look_full(state, &self.cfg.host, procs);
        // Never two at once, on this host or any other.
        let under_way = state
            .restarts
            .values()
            .find(|r| r.result.is_none() && Utc::now() - r.since <= crate::state::REQUEST_MAX_AGE);
        let mut next: Option<String> = None;
        let mut lines = BTreeMap::new();
        for (id, seen) in &looked {
            let (Some(behind), Some(agent)) = (&seen.behind, state.agents.get(id)) else {
                continue;
            };
            // Another session's host on this machine says its own.
            if !id.starts_with(&self.agent_id("")) {
                continue;
            }
            let why = match self.pane_of(id) {
                None => Some("it is not up in a pane of this host".to_string()),
                Some(pane) => {
                    let facts = Facts {
                        state: agent.state,
                        since: agent.since,
                        installed: seen.installed_at,
                        typed: self.pane_typed(&pane).await,
                    };
                    match waits(&facts, Utc::now()) {
                        Some(why) => Some(why.to_string()),
                        None => self.restart_refuses(id, &pane).await,
                    }
                }
            };
            let why = why
                .or_else(|| {
                    under_way.map(|r| format!("a restart is under way on {}", r.request.host))
                })
                .or_else(|| next.as_ref().map(|n| format!("one at a time: {n} first")));
            let line = match why {
                Some(why) => format!("no restart: {why}"),
                None => {
                    next = Some(short(id).to_string());
                    format!("would restart ({} to {})", behind.running, behind.installed)
                }
            };
            lines.insert(id.clone(), line);
        }
        let was = crate::update_restart::read(&self.cfg.data_dir);
        for (id, line) in lines.iter().filter(|(id, l)| was.get(*id) != Some(l)) {
            eprintln!(
                "agent-fleet host: restart (dry) {}: {}: {line}",
                Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
                short(id)
            );
        }
        let file = self.cfg.data_dir.join(FILE);
        let saved = if lines.is_empty() {
            std::fs::remove_file(&file).or_else(|e| {
                (e.kind() == std::io::ErrorKind::NotFound)
                    .then_some(())
                    .ok_or(e)
            })
        } else {
            serde_json::to_vec(&lines)
                .map_err(std::io::Error::other)
                .and_then(|b| std::fs::write(&file, b))
        };
        if let Err(e) = saved {
            eprintln!("agent-fleet host: {FILE}: {e}");
        }
    }

    /// When the terminal of the shell in `pane` was last read.
    async fn pane_typed(&self, pane: &str) -> Option<std::time::SystemTime> {
        let target = json!({ "pane_id": pane });
        let info = herdr_call(&self.cfg.mux, "pane.process_info", target)
            .await
            .ok()?;
        let shell = info["process_info"]["shell_pid"].as_u64()?;
        let shell = u32::try_from(shell).ok()?;
        // macOS asks `lsof`, which blocks.
        tokio::task::spawn_blocking(move || crate::platform::terminal_input(shell))
            .await
            .ok()?
    }

    /// What `restart` itself would say no with, before it types anything. A scheduled task is
    /// seen only at `/exit`.
    async fn restart_refuses(&self, agent: &str, pane: &str) -> Option<String> {
        let checked = match self.restart_plan(agent, pane, &[]).await {
            Ok(plan) => self.restart_screen(pane, &plan.kind).await,
            Err(stop) => Err(stop),
        };
        match checked {
            Ok(()) => None,
            Err(Stop::Refuse(why) | Stop::Fail(why)) => Some(why),
            Err(Stop::Later) => Some("the host is draining".to_string()),
        }
    }
}
