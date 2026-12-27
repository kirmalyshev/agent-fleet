//! Whose session this process is (#2619). Claude Code gives every background session the pane
//! variables of whoever started its daemon, so what a process inherited does not say who writes.
//!
//! A session is nobody's only when its own record says it **began** in the background. One that
//! was moved there is the agent's whose recorded session it went on from. Whatever cannot be read
//! or followed is left as it was, so no real agent is silenced.

use crate::{platform, program, seat, transcripts};
use std::path::Path;

#[derive(Debug, PartialEq)]
pub(crate) enum Whose {
    /// Not a background session, or nothing proves anything else: the name is as ever.
    AsEver,
    /// Moved from the session this agent ran; `kind`: of which program.
    Agent { id: String, kind: &'static str },
    /// Began in the background: no agent's.
    Nobody(String),
}

/// The background session this process runs in: its records and its id.
struct Background {
    kind: &'static str,
    session: String,
    records: program::Records,
}

/// The nearest background session among `above`, by the program's own records. Where no daemon
/// ever ran there is none, and nothing else is read: `above`, which lists every process, is
/// not asked for.
fn background(
    var: &dyn Fn(&str) -> Option<String>,
    above: impl FnOnce() -> Vec<u32>,
) -> Option<Background> {
    let above = std::cell::LazyCell::new(above);
    for p in program::all() {
        let Some(d) = &p.detaching else { continue };
        let Some(folder) = (d.folder)(&|k| var(k)) else {
            continue;
        };
        if !(d.has_background)(&folder) {
            continue;
        }
        let found = above.iter().find(|&&pid| (d.background)(&folder, pid));
        let Some(&pid) = found else { continue };
        let (session, _) = (d.held)(&folder, pid).ok()??;
        let records = (d.records)(&folder).ok()?;
        return Some(Background {
            kind: p.kind,
            session,
            records,
        });
    }
    None
}

/// Whose `session` is, by `records` and the sessions the host recorded for its agents.
fn judge(b: &Background, agents: &[(String, String)]) -> Whose {
    let (session, records) = (b.session.as_str(), &b.records);
    let from = |to: &str| {
        let moved = records.moved.iter().find(|(_, t)| t == to);
        moved.map(|(f, _)| f.as_str())
    };
    if from(session).is_none() {
        return match records.born.contains(session) {
            true => Whose::Nobody(session.to_string()),
            false => Whose::AsEver,
        };
    }
    let mut at = session;
    // Bounded, so records that name each other cannot hang it.
    for _ in 0..=records.moved.len() {
        if let Some((agent, _)) = agents.iter().find(|(_, s)| s == at) {
            return Whose::Agent {
                id: agent.clone(),
                kind: b.kind,
            };
        }
        let Some(before) = from(at) else { break };
        at = before;
    }
    Whose::AsEver
}

/// This process and its parents, nearest first.
fn lineage() -> Vec<u32> {
    let procs = platform::processes();
    let mut out = vec![std::process::id()];
    let mut at = std::process::id();
    while let Some(p) = procs.get(&at).map(|p| p.ppid) {
        if p <= 1 || out.contains(&p) {
            break;
        }
        out.push(p);
        at = p;
    }
    out
}

/// Whose this process's session is. `data`: where the host keeps the sessions of its agents;
/// without it a moved session stays as ever.
pub(crate) fn whose(var: &dyn Fn(&str) -> Option<String>, data: Option<&Path>) -> Whose {
    let Some(b) = background(var, lineage) else {
        return Whose::AsEver;
    };
    let agents = data.map(recorded).unwrap_or_default();
    judge(&b, &agents)
}

fn recorded(data: &Path) -> Vec<(String, String)> {
    let all = transcripts::read_sessions(data).unwrap_or_default();
    all.into_iter().map(|(agent, s)| (agent, s.id)).collect()
}

/// Whether the name a process writes under was inherited: from the pane variables or from
/// `AGENT_FLEET_AGENT`. A typed `--as` is the writer's own word, and a process with neither is
/// a person's own tool.
fn inherited(var: &dyn Fn(&str) -> Option<String>, args: &[String]) -> bool {
    let typed = args.iter().any(|a| a == "--as" || a.starts_with("--as="));
    let mut names = seat::PANE_MARKS.iter().chain(&["AGENT_FLEET_AGENT"]);
    !typed && names.any(|k| var(k).is_some_and(|v| !v.is_empty()))
}

/// Why this process may not write as an agent, when it may not.
pub(crate) fn refusal() -> Option<String> {
    let var = |k: &str| std::env::var(k).ok();
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if !inherited(&var, &args) {
        return None;
    }
    let Whose::Nobody(session) = whose(&var, None) else {
        return None;
    };
    Some(format!(
        "nothing is written: this is the background session {session}, which began on its own \
         and is no agent's. Claude Code gave it the pane of whoever started its daemon, so it \
         would write under that agent's name. Reading is allowed: `peek`, `read --again`"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(moved: &[(&str, &str)], born: &[&str]) -> program::Records {
        program::Records {
            moved: moved.iter().map(|&(a, b)| (a.into(), b.into())).collect(),
            born: born.iter().map(|&s| s.into()).collect(),
            ..Default::default()
        }
    }

    fn records_of(r: &program::Records) -> program::Records {
        program::Records {
            moved: r.moved.clone(),
            born: r.born.clone(),
            ..Default::default()
        }
    }

    #[test]
    fn each_answer_has_its_own_proof() {
        let agents = vec![("agent:h/s/a".to_string(), "one".to_string())];
        let of = |r: &program::Records, s: &str| {
            let b = Background {
                kind: "x",
                session: s.into(),
                records: records_of(r),
            };
            judge(&b, &agents)
        };
        let born = records(&[], &["new"]);
        assert_eq!(of(&born, "new"), Whose::Nobody("new".into()));
        // No record that it began here: a lost or cleaned-up one proves nothing.
        assert_eq!(of(&born, "other"), Whose::AsEver);
        let twice = records(&[("one", "two"), ("two", "three")], &[]);
        assert_eq!(
            of(&twice, "three"),
            Whose::Agent {
                id: "agent:h/s/a".into(),
                kind: "x",
            }
        );
        // Moved, and the chain breaks on the way: also when it says it began here.
        assert_eq!(
            of(&records(&[("gone", "two")], &["two"]), "two"),
            Whose::AsEver
        );
        assert_eq!(
            of(&records(&[("x", "y"), ("y", "x")], &[]), "x"),
            Whose::AsEver
        );
    }

    #[test]
    fn only_an_inherited_name_is_refused() {
        let pane = |k: &str| (k == "HERDR_PANE_ID").then(|| "w:1".to_string());
        let named = |k: &str| (k == "AGENT_FLEET_AGENT").then(|| "agent:h/s/a".to_string());
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(inherited(&pane, &args(&["agent-fleet", "tell"])));
        assert!(inherited(&named, &args(&["agent-fleet", "tell"])));
        assert!(!inherited(
            &pane,
            &args(&["agent-fleet", "--as", "agent:h/s/b"])
        ));
        assert!(!inherited(
            &pane,
            &args(&["agent-fleet", "--as=agent:h/s/b"])
        ));
        assert!(!inherited(&|_| None, &args(&["agent-fleet", "tell"])));
    }

    #[test]
    fn a_background_session_is_found_by_its_own_record_alone() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".claude");
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        std::fs::create_dir_all(dir.join("daemon")).unwrap();
        let var = |k: &str| (k == "HOME").then(|| home.path().to_str().unwrap().to_string());
        let record = |pid: u32, kind: &str| {
            let text =
                format!(r#"{{"sessionId":"s{pid}","pid":{pid},"startedAt":1,"kind":"{kind}"}}"#);
            std::fs::write(dir.join(format!("sessions/{pid}.json")), text).unwrap();
        };
        record(7, "interactive");
        let worker =
            r#"{"workers":{"j":{"dispatch":{"source":"shell"},"sessionId":"s8","pid":8}}}"#;
        std::fs::write(dir.join("daemon/roster.json"), worker).unwrap();
        record(8, "bg");
        // An agent's subagents run in its own process, and its `claude -p` under it, with a
        // record that is no background one: neither is taken for a stranger.
        assert!(background(&var, || vec![7]).is_none());
        record(99, "interactive");
        assert!(background(&var, || vec![99, 7]).is_none());
        let b = background(&var, || vec![99, 9, 8, 7]).unwrap();
        assert_eq!(b.session, "s8");
        assert_eq!(judge(&b, &[]), Whose::Nobody("s8".into()));
        std::fs::remove_file(dir.join("daemon/roster.json")).unwrap();
        let listed = || panic!("no daemon: no process is listed");
        assert!(background(&var, listed).is_none());
    }
}
