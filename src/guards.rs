//! Whether the guard of each claude that runs here can be found (`lean::guard`): asked by the
//! host at each scan and by `doctor`. The program is the process that loads the agent's own
//! settings file, so no multiplexer is asked.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agent_id::short;
use crate::lean::guard::{Found, found, missing, named_in};
use crate::scan::Procs;
use crate::starts::{Read, read};
use crate::state::State;

pub(crate) struct Seen {
    /// The path its settings name; `None`: they look on the `PATH` alone.
    named: Option<PathBuf>,
    /// `None`: not at its path, and the program's `PATH` cannot be read.
    pub(crate) found: Option<Found>,
}

/// Each agent of `host` in `state` whose claude runs with the fleet's settings.
pub(crate) fn look(
    state: &State,
    host: &str,
    data: &Path,
    procs: &Procs,
) -> BTreeMap<String, Seen> {
    let mut out = BTreeMap::new();
    for (id, _) in state.agents.iter().filter(|(_, a)| a.host == host) {
        let Read::Found(record) = read(data, id) else {
            continue;
        };
        let Some(file) = record.settings_file() else {
            continue;
        };
        let loads = format!("--settings {file}");
        let mut running = procs
            .0
            .iter()
            .filter(|(_, p)| !p.zombie && p.args.as_deref().is_some_and(|a| a.contains(&loads)));
        let (Some((pid, _)), Ok(text)) = (running.next(), std::fs::read(file)) else {
            continue;
        };
        let Ok(settings) = serde_json::from_slice::<Value>(&text) else {
            continue;
        };
        let named = named_in(&settings);
        let found = match found(named.as_deref(), OsStr::new("")) {
            Found::AtItsPath => Some(Found::AtItsPath),
            _ => path_of(*pid).map(|path| found(named.as_deref(), OsStr::from_bytes(&path))),
        };
        out.insert(id.clone(), Seen { named, found });
    }
    out
}

fn path_of(pid: u32) -> Option<Vec<u8>> {
    let env = crate::platform::environ(pid)?;
    let path = env
        .split(|&b| b == 0)
        .find_map(|e| e.strip_prefix(b"PATH="));
    Some(path.unwrap_or_default().to_vec())
}

impl Seen {
    /// What is wrong with the guard of `agent` and what mends it; `None` when nothing is.
    pub(crate) fn words(&self, agent: &str) -> Option<String> {
        let restart = format!("`agent-fleet restart {}`", short(agent));
        Some(match (self.found, &self.named) {
            (Some(Found::AtItsPath), _) | (Some(Found::OnPath), None) => return None,
            (Some(Found::OnPath), Some(p)) => format!(
                "the fleet's guard is not at {} any more; the one on its PATH serves. {restart} \
                 writes the new path",
                p.display()
            ),
            (Some(Found::Nowhere), Some(p)) => {
                format!("it can run no command: {}", missing(p))
            }
            (Some(Found::Nowhere), None) => format!(
                "it runs without the fleet's guard: agent-fleet is not on its PATH. {restart} \
                 gives it the guard's full path"
            ),
            (None, _) => format!(
                "whether it finds the fleet's guard cannot be told: its PATH cannot be read. \
                 {restart} gives it the guard's full path"
            ),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::platform::Proc;
    use crate::platform::running::Running;
    use crate::starts::Record;

    /// A program that runs with the settings `settings` and the `PATH` `path`, recorded as
    /// `agent`'s. It lives as long as what is returned.
    pub(crate) fn running(
        data: &Path,
        agent: &str,
        settings: &Value,
        path: &str,
    ) -> (Running, Procs) {
        let dir = data.join(short(agent));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("fleet-settings.json");
        std::fs::write(&file, settings.to_string()).unwrap();
        let args = vec!["--settings".to_string(), file.to_str().unwrap().to_string()];
        let proc = Proc {
            args: Some(format!("claude {}", args.join(" "))),
            ..Proc::default()
        };
        let record = Record {
            agent: agent.into(),
            kind: "claude".into(),
            args: Some(args),
            ..Record::default()
        };
        crate::starts::save(data, &record);
        let program = Running::copy(&dir.join("program"), &[("PATH", path)]);
        let procs = Procs([(program.0.id(), proc)].into());
        (program, procs)
    }

    pub(crate) fn with_guard(program: &Path) -> Value {
        serde_json::json!({ "hooks": { "PreToolUse": [crate::lean::guard::entry(program)] } })
    }

    fn up(id: &str) -> State {
        let by = crate::event::Actor {
            kind: crate::event::ActorKind::Host,
            id: "host:h".into(),
        };
        let agent = crate::event::AgentUp {
            agent: id.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: crate::event::AgentState::Idle,
            pane: Some("w:1".into()),
        };
        let body = crate::event::Known::AgentUp(agent);
        let mut state = State::default();
        state.apply(&crate::event::Envelope::new(by, "p", body).into_event());
        state
    }

    #[test]
    fn each_way_a_guard_can_be_away_has_its_words() {
        let d = tempfile::tempdir().unwrap();
        let id = "agent:h/s/a";
        let state = up(id);
        let bin = d.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let there = bin.join("agent-fleet");
        crate::write_script(&there, "#!/bin/sh\n");
        let gone = d.path().join("gone/agent-fleet");
        let old = serde_json::json!({ "hooks": crate::lean::hooks("agent-fleet") });
        let has = bin.to_str().unwrap();
        for (settings, path, want) in [
            (with_guard(&there), "/none", None),
            (old.clone(), has, None),
            (with_guard(&gone), has, Some("the one on its PATH serves")),
            (with_guard(&gone), "/none", Some("it can run no command")),
            (old, "/none", Some("runs without the fleet's guard")),
        ] {
            let (_program, procs) = running(d.path(), id, &settings, path);
            let seen = look(&state, "h", d.path(), &procs);
            let words = seen[id].words(id);
            match want {
                None => assert_eq!(words, None),
                Some(w) => assert!(words.as_ref().is_some_and(|t| t.contains(w)), "{words:?}"),
            }
            assert!(look(&state, "other", d.path(), &procs).is_empty());
        }
        let unread = Seen {
            named: None,
            found: None,
        };
        assert!(unread.words(id).unwrap().contains("cannot be told"));
    }
}
