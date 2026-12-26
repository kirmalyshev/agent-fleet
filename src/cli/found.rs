//! `agent-fleet found` (#2193): the agents that run here or on the fleet's hosts and that the
//! fleet does not know. It only reads, and it never prints a text from a chat or a screen.

use std::path::Path;

use serde::Serialize;

use crate::mux::{Chat, T3Code};
use crate::*;

/// One agent the fleet does not know, whatever found it.
#[derive(Debug, Serialize)]
struct Found {
    /// What found it: `t3code` or `process`.
    source: &'static str,
    /// Where it is, in words only `source` reads: a chat's id, or `host:pid`.
    id: String,
    /// With `started`, the attempt a process entry is: a pid is used again.
    process: Option<Process>,
    host: String,
    program: String,
    title: Option<String>,
    folder: Option<String>,
    /// `owner/repo`.
    repository: Option<String>,
    branch: Option<String>,
    status: String,
    since: Option<DateTime<Utc>>,
    /// When a chat last changed.
    active: Option<DateTime<Utc>>,
    /// Whether the fleet serves `repository`; absent when either is unknown.
    served: Option<bool>,
    /// The other agents, found or the fleet's, in the same folder.
    shares_folder: Vec<String>,
    reach: Reach,
}

#[derive(Debug, Serialize)]
struct Process {
    pid: u32,
    /// Absent in a record from before the scan reported it.
    started: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
struct Reach {
    /// The way a message could get to it.
    by: Option<&'static str>,
    /// Why there is none.
    no: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct Report {
    found: Vec<Found>,
    /// The sources that gave no answer: what they would have found is missing above.
    not_answered: Vec<Missing>,
}

#[derive(Debug, Serialize)]
struct Missing {
    source: &'static str,
    why: String,
}

/// Title, folder and branch are other people's words: no control character reaches a terminal.
fn clean(s: &str) -> String {
    crate::program::screen::plain(s)
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn chat_entry(c: Chat, host: &str) -> Found {
    Found {
        source: "t3code",
        id: c.id,
        process: None,
        host: host.into(),
        program: c.program,
        title: c.title,
        folder: c.folder,
        repository: None,
        branch: c.branch,
        status: c.status.into(),
        since: c.since,
        active: c.active,
        served: None,
        shares_folder: Vec::new(),
        reach: Reach {
            by: Some("T3 Code's own send, once taken in"),
            no: None,
        },
    }
}

/// The programs the hosts' scan reports: no second finder beside it.
fn processes(s: &State) -> impl Iterator<Item = Found> {
    s.unmanaged.values().map(|u| Found {
        source: "process",
        id: format!("{}:{}", u.host, u.pid),
        process: Some(Process {
            pid: u.pid,
            started: u.started,
        }),
        host: u.host.clone(),
        program: u.program.clone(),
        title: None,
        folder: u.cwd.clone(),
        repository: None,
        branch: None,
        status: "running".into(),
        since: Some(u.running_since()),
        active: None,
        served: None,
        shares_folder: Vec::new(),
        reach: Reach {
            by: None,
            no: Some("a process the scan found: no way to send to it is proven"),
        },
    })
}

/// Repository, branch, whether the fleet serves it and who else is in the folder. Git is asked
/// only for folders of this machine, `here`.
fn fill(found: &mut [Found], state: Option<&State>, here: &str) {
    let folder = |f: &str| scan::real(f);
    let mut in_folder: Vec<(String, String, String)> = found
        .iter()
        .filter_map(|e| Some((e.host.clone(), folder(e.folder.as_deref()?), e.id.clone())))
        .collect();
    if let Some(s) = state {
        let hosts: std::collections::BTreeSet<&str> =
            found.iter().map(|e| e.host.as_str()).collect();
        for host in hosts {
            for a in s.assigned_worktree_details(host) {
                if let Some(tree) = a.worktree.filter(|_| s.agents.contains_key(&a.agent)) {
                    in_folder.push((host.into(), folder(&tree), a.agent));
                }
            }
        }
    }
    let served = state.map(|s| {
        s.hosts
            .values()
            .flat_map(|h| h.repos.iter().map(|r| r.to_lowercase()))
            .collect::<std::collections::BTreeSet<_>>()
    });
    for e in found {
        let Some(dir) = e.folder.clone() else {
            continue;
        };
        let real = folder(&dir);
        e.shares_folder = in_folder
            .iter()
            .filter(|(h, f, id)| *h == e.host && *f == real && *id != e.id)
            .map(|(_, _, id)| id.clone())
            .collect();
        e.shares_folder.sort();
        e.shares_folder.dedup();
        if e.host == here {
            e.repository = crate::fleet_config::slug_of(Path::new(&dir));
            e.branch = e.branch.take().or_else(|| branch_of(&dir));
        }
        e.served = e
            .repository
            .as_ref()
            .zip(served.as_ref())
            .map(|(r, served)| served.contains(&r.to_lowercase()));
    }
}

fn branch_of(dir: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["-C", dir, "symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Each source on its own: one that fails is named and the others still answer.
fn gather(state: Result<State>, chats: Option<Result<Vec<Chat>>>, here: &str) -> Report {
    let mut found = Vec::new();
    let mut not_answered = Vec::new();
    match chats {
        Some(Ok(c)) => found.extend(c.into_iter().map(|c| chat_entry(c, here))),
        Some(Err(e)) => not_answered.push(Missing {
            source: "t3code",
            why: format!("{e:#}"),
        }),
        None => {}
    }
    let state = match state {
        Ok(s) => {
            found.extend(processes(&s));
            Some(s)
        }
        Err(e) => {
            not_answered.push(Missing {
                source: "process",
                why: format!("{e:#}"),
            });
            None
        }
    };
    fill(&mut found, state.as_ref(), here);
    for e in &mut found {
        for s in [&mut e.title, &mut e.folder, &mut e.branch] {
            *s = s.take().map(|v| clean(&v));
        }
    }
    Report {
        found,
        not_answered,
    }
}

fn render(r: &Report, now: DateTime<Utc>) -> String {
    let age = |t: Option<DateTime<Utc>>| match t.map(|t| (now - t).num_minutes().max(0)) {
        None => "age unknown".to_string(),
        Some(m) if m < 60 => format!("{m} min"),
        Some(m) if m < 48 * 60 => format!("{} h", m / 60),
        Some(m) => format!("{} days", m / (24 * 60)),
    };
    let mut out = format!("Agents the fleet does not know: {}\n", r.found.len());
    for e in &r.found {
        let unknown = |s: &Option<String>, what: &str| s.clone().unwrap_or_else(|| what.into());
        out += &format!(
            "\n{} {} · {} · {} · {}\n  {}\n  {} · {} · {}\n",
            e.source,
            e.id,
            e.program,
            e.status,
            age(e.since),
            unknown(&e.title, "no title"),
            unknown(&e.folder, "folder unknown"),
            unknown(&e.repository, "no repository known"),
            unknown(&e.branch, "no branch known"),
        );
        if e.served == Some(false) {
            out += "  the fleet does not serve this repository\n";
        }
        if !e.shares_folder.is_empty() {
            out += &format!("  same folder as: {}\n", e.shares_folder.join(", "));
        }
        out += &match (e.reach.by, e.reach.no) {
            (Some(by), _) => format!("  message: by {by}\n"),
            (None, no) => format!("  message: no, {}\n", no.unwrap_or("no way known")),
        };
    }
    for m in &r.not_answered {
        out += &format!("\nNo answer from {}: {}\n", m.source, m.why);
    }
    out
}

/// T3 Code's chats; `None` on a machine whose fleet.toml names no `[t3code]`.
async fn chats(ctx: &Ctx) -> Option<Result<Vec<Chat>>> {
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)?;
    let settings = match mux::t3_settings(&dir, &ctx.paths.dir) {
        Ok(s) => s?,
        Err(e) => return Some(Err(e)),
    };
    Some(async { T3Code::new(settings, &ctx.cli.instance)?.chats().await }.await)
}

pub(crate) async fn run(ctx: &Ctx, json: bool) -> Result<()> {
    let state = async { ctx.client()?.state().await }.await;
    let report = gather(state, chats(ctx).await, &ctx.host_name());
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report, Utc::now()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str, folder: &str, title: &str) -> Chat {
        Chat {
            id: id.into(),
            program: "claude".into(),
            title: Some(title.into()),
            folder: Some(folder.into()),
            branch: None,
            status: "idle",
            since: None,
            active: None,
        }
    }

    fn scanned(host: &str, pid: u32, cwd: &str) -> State {
        let mut s = State::default();
        let u = serde_json::from_value(serde_json::json!({
            "host": host, "pid": pid, "program": "codex", "cwd": cwd,
            "since": "2026-01-01T00:00:00Z" }))
        .unwrap();
        s.unmanaged.insert(format!("{host}:{pid}"), u);
        s
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(ok.success(), "{args:?}");
    }

    #[test]
    fn a_source_that_does_not_answer_is_named_and_hides_no_other() {
        let r = gather(
            Ok(scanned("h", 7, "/nowhere")),
            Some(Err(anyhow::anyhow!("cannot reach T3 Code"))),
            "h",
        );
        assert_eq!(r.found.len(), 1);
        assert!(render(&r, Utc::now()).contains("No answer from t3code: cannot reach T3 Code"));

        let r = gather(
            Err(anyhow::anyhow!("no hub")),
            Some(Ok(vec![chat("c", "/nowhere", "t")])),
            "h",
        );
        assert_eq!(r.found.len(), 1);
        assert_eq!(r.not_answered[0].source, "process");
        assert_eq!(r.found[0].served, None, "unknown without the hub");
    }

    #[test]
    fn repository_branch_served_and_a_shared_folder() {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q", "-b", "work"]);
        git(
            d.path(),
            &["remote", "add", "origin", "git@github.com:o/r.git"],
        );
        let dir = d.path().to_str().unwrap();
        let state = scanned("h", 7, dir);
        let r = gather(Ok(state), Some(Ok(vec![chat("c", dir, "t")])), "h");
        for e in &r.found {
            assert_eq!(e.repository.as_deref(), Some("o/r"));
            assert_eq!(e.branch.as_deref(), Some("work"));
            assert_eq!(e.served, Some(false), "no host reports it");
        }
        assert_eq!(r.found[0].shares_folder, ["h:7"]);
        assert_eq!(r.found[1].shares_folder, ["c"]);
        assert!(render(&r, Utc::now()).contains("the fleet does not serve this repository"));

        let other = gather(Ok(scanned("g", 7, dir)), None, "h");
        assert_eq!(other.found[0].repository, None, "another machine's folder");
    }

    #[test]
    fn nothing_from_outside_brings_a_control_character_to_the_terminal() {
        let r = gather(
            Ok(State::default()),
            Some(Ok(vec![chat("c", "/x", "a\x1b]0;t\x07\nb")])),
            "h",
        );
        let title = r.found[0].title.clone().unwrap();
        assert!(!title.chars().any(char::is_control), "{title:?}");
    }
}
