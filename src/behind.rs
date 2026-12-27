//! Whether an agent's program runs an older version than the one installed for it (#1968). Which
//! paths tell a version is the program's (`Program::version_of`); what a process runs and with
//! which `PATH` is the platform's. Anything unreadable says nothing: on macOS that includes a
//! program whose version was removed while it runs.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::event::Behind;
use crate::program::{self, Program};
use crate::scan::Procs;
use crate::state::State;

/// What `running` is behind: the first `program` on `path` (a `PATH`), links resolved. Both must
/// be versions of one installation, the installed one the higher.
fn behind(program: &Program, running: &Path, path: &str) -> Option<Behind> {
    let version_of = program.version_of?;
    let installed = std::fs::canonicalize(installed_link(program, path)?).ok()?;
    if installed.parent() != running.parent() {
        return None;
    }
    let (running, installed) = (version_of(running)?, version_of(&installed)?);
    let numbers = |v: &str| v.split('.').map(|n| n.parse().ok()).collect::<Option<_>>();
    let (old, new): (Vec<u64>, Vec<u64>) = (numbers(&running)?, numbers(&installed)?);
    (old < new).then_some(Behind { running, installed })
}

fn runnable(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// One process that runs a program at a version.
struct Versioned {
    program: &'static Program,
    running: PathBuf,
    path: String,
}

fn versioned(pid: u32) -> Option<(&'static Program, PathBuf)> {
    let running = crate::platform::program_path(pid)?;
    let tells = |p: &&Program| p.version_of.is_some_and(|f| f(&running).is_some());
    Some((program::all().iter().copied().find(tells)?, running))
}

/// The program a shell with `path` would start.
fn installed_link(program: &Program, path: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program.process))
        .find(|file| runnable(file))
}

/// Looks at the processes of this machine: for each agent of `host` whose program's process it
/// finds, what that is behind, `None` when nothing. An agent it cannot find is left out. The
/// process is the one that carries the agent's herdr pane and has no other such process above
/// it: a `claude -p` the agent started is below. With two of them side by side it says nothing.
pub(crate) fn look(state: &State, host: &str, procs: &Procs) -> BTreeMap<String, Option<Behind>> {
    let seen = look_full(state, host, procs).into_iter();
    seen.map(|(id, l)| (id, l.behind)).collect()
}

/// What `look_full` saw of one agent's program.
pub(crate) struct Looked {
    pub(crate) behind: Option<Behind>,
    /// When the version installed for it came: its link on the agent's `PATH` last changed.
    pub(crate) installed_at: Option<SystemTime>,
}

/// As `look`, with when the installed version came.
pub(crate) fn look_full(state: &State, host: &str, procs: &Procs) -> BTreeMap<String, Looked> {
    let mut found: BTreeMap<(String, String, String), Vec<(u32, Versioned)>> = BTreeMap::new();
    for &pid in procs.0.keys() {
        let Some((program, running)) = versioned(pid) else {
            continue;
        };
        let Some(env) = crate::platform::environ(pid) else {
            continue;
        };
        let var = |key: &str| {
            env.split(|&b| b == 0)
                .filter_map(|e| std::str::from_utf8(e).ok())
                .find_map(|e| e.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_string)
        };
        let (Some(session), Some(pane), Some(path)) = (
            crate::agent_id::session_here(var),
            var("HERDR_PANE_ID"),
            var("PATH"),
        ) else {
            continue;
        };
        found
            .entry((session, pane, program.kind.to_string()))
            .or_default()
            .push((
                pid,
                Versioned {
                    program,
                    running,
                    path,
                },
            ));
    }
    let mut out = BTreeMap::new();
    for (id, agent) in &state.agents {
        let (Some((_, session)), Some(pane), Some(kind)) = (
            crate::agent_id::agent_place(id),
            agent.pane.as_deref(),
            agent.kind.as_deref(),
        ) else {
            continue;
        };
        if agent.host != host {
            continue;
        }
        let key = (session.to_string(), pane.to_string(), kind.to_string());
        let Some(all) = found.get(&key) else {
            continue;
        };
        let pids: HashSet<u32> = all.iter().map(|(pid, _)| *pid).collect();
        let mut tops = all.iter().filter(|(pid, _)| !below(procs, *pid, &pids));
        let (Some((_, top)), None) = (tops.next(), tops.next()) else {
            continue;
        };
        let looked = Looked {
            behind: behind(top.program, &top.running, &top.path),
            installed_at: installed_link(top.program, &top.path)
                .and_then(|link| std::fs::symlink_metadata(link).ok()?.modified().ok()),
        };
        out.insert(id.clone(), looked);
    }
    out
}

/// Whether an ancestor of `pid` is one of `pids`.
fn below(procs: &Procs, pid: u32, pids: &HashSet<u32>) -> bool {
    let mut seen = HashSet::from([pid]);
    let mut at = pid;
    while let Some(parent) = procs.0.get(&at).map(|p| p.ppid) {
        if !seen.insert(parent) {
            return false;
        }
        if pids.contains(&parent) {
            return true;
        }
        at = parent;
    }
    false
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::event::{Actor, ActorKind, AgentState, AgentUp, Envelope, Known};
    use crate::platform::running::Running;

    /// A native install: `versions/<v>` for each of `versions`, and `bin/claude` linking to `now`.
    pub(crate) fn install(root: &Path, versions: &[&str], now: &str) -> (PathBuf, String) {
        let dir = root.join("claude/versions");
        let bin = root.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        for v in versions {
            std::fs::write(dir.join(v), "").unwrap();
            std::fs::set_permissions(dir.join(v), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        symlink(dir.join(now), bin.join("claude")).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        (dir, bin.to_string_lossy().into_owned())
    }

    #[test]
    fn behind_is_an_older_version_of_the_installation_on_the_path() {
        let claude = Program::of("claude").unwrap();
        let root = tempfile::tempdir().unwrap();
        let (dir, bin) = install(root.path(), &["2.1.9", "2.1.10", "2.1.11"], "2.1.10");
        let path = format!("relative:/no/such/dir:{bin}");
        let of = |v: &str, path: &str| behind(claude, &dir.join(v), path);
        // Numbers, not letters; a running version already removed is still behind.
        for old in ["2.1.9", "2.0.400"] {
            assert_eq!(
                of(old, &path),
                Some(Behind {
                    running: old.into(),
                    installed: "2.1.10".into()
                })
            );
        }
        assert_eq!(of("2.1.10", &path), None, "current");
        assert_eq!(of("2.1.11", &path), None, "the link was rolled back");
        assert_eq!(of("2.1.9", "/no/such/dir"), None, "nothing installed");
        let elsewhere = root.path().join("other/claude/versions/2.1.9");
        assert_eq!(behind(claude, &elsewhere, &path), None, "another install");
        // A wrapper script first on the PATH tells no version.
        let wrap = root.path().join("wrap");
        std::fs::create_dir(&wrap).unwrap();
        crate::write_script(&wrap.join("claude"), "#!/bin/sh\n");
        let wrapped = format!("{}:{bin}", wrap.display());
        assert_eq!(of("2.1.9", &wrapped), None);
        assert_eq!(behind(Program::of("codex").unwrap(), &dir, &path), None);
    }

    #[test]
    fn a_running_program_is_looked_up_by_its_herdr_pane() {
        let root = tempfile::tempdir().unwrap();
        let (dir, bin) = install(root.path(), &["2.0.0"], "2.0.0");
        // Of this test run alone, as in `src/host.rs` (#2134): a host's test reads every process.
        let pane = format!("w:{}-look", std::process::id());
        let env = [
            ("HERDR_SESSION", "s"),
            ("HERDR_PANE_ID", pane.as_str()),
            ("PATH", bin.as_str()),
        ];
        let program = Running::copy(&dir.join("1.0.0"), &env);
        let mut state = State::default();
        let mut up = |name: &str, host: &str, pane: &str| {
            let id = format!("agent:{host}/s/{name}");
            let body = Known::AgentUp(AgentUp {
                agent: id.clone(),
                host: host.into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some(pane.into()),
            });
            let by = Actor {
                kind: ActorKind::Host,
                id: format!("host:{host}"),
            };
            state.apply(&Envelope::new(by, "p", body).into_event());
            id
        };
        let found = up("a", "h", &pane);
        up("elsewhere", "other", &pane);
        up("unseen", "h", "w:2");
        let mut procs = Procs::default();
        let p = crate::platform::Proc {
            ppid: 1,
            ..Default::default()
        };
        procs.0.insert(program.0.id(), p);
        let looked = look(&state, "h", &procs);
        let want = Behind {
            running: "1.0.0".into(),
            installed: "2.0.0".into(),
        };
        assert_eq!(looked, BTreeMap::from([(found.clone(), Some(want))]));
        let said = crate::doctor::behind_findings(&state, &looked);
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(
            said[0].detail,
            format!("runs claude 1.0.0, 2.0.0 is installed: `agent-fleet restart {found}`")
        );
    }

    #[test]
    fn only_a_process_with_no_other_above_it_is_the_agents() {
        let mut procs = Procs::default();
        for (pid, ppid) in [(1, 0), (2, 1), (3, 2), (4, 3), (5, 1)] {
            let p = crate::platform::Proc {
                ppid,
                ..Default::default()
            };
            procs.0.insert(pid, p);
        }
        let all = HashSet::from([2, 4, 5]);
        assert!(below(&procs, 4, &all), "through a shell");
        assert!(!below(&procs, 2, &all) && !below(&procs, 5, &all));
    }
}
