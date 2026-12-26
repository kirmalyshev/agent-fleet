//! `agent-fleet found` (#2193): the agents that run here or on the fleet's hosts and that the
//! fleet does not know. It only reads, and it never prints a text from a chat or a screen.

pub(crate) mod take;
mod windows;

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::mux::{Chat, Chats, T3Code};
use crate::*;

/// One agent the fleet does not know, whatever found it.
#[derive(Debug, Serialize)]
struct Found {
    /// What found it: `t3code` or `process`.
    source: &'static str,
    /// Where it is, in words only `source` reads: a chat's id, or `host:pid`.
    id: String,
    /// With `started`, the attempt a process is: a pid is used again. On a chat: its own
    /// program (`own_of`).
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
    /// Of a chat and a scanned program in one folder, where nothing proves it either way.
    may_be_same_as: Vec<String>,
    /// The tmux pane or Orca terminal of a process of this machine.
    window: Option<windows::Window>,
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
    /// The sources this machine is not set up to ask.
    not_asked: Vec<Missing>,
}

#[derive(Debug, Serialize)]
struct Missing {
    source: &'static str,
    why: String,
}

/// What comes from outside is other people's words: no control character reaches a terminal.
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
        program: c.program.clone(),
        title: c.title,
        folder: c.folder,
        repository: None,
        branch: c.branch,
        status: c.status.into(),
        since: c.since,
        active: c.active,
        served: None,
        shares_folder: Vec::new(),
        may_be_same_as: Vec::new(),
        window: None,
        reach: match take::takes_in(&c.program) {
            true => Reach {
                by: Some(
                    "T3 Code's own send, once taken in; a chat that asks before commands asks \
                     before each `agent-fleet read`",
                ),
                no: None,
            },
            false => Reach {
                by: None,
                no: Some(take::LISTED_ONLY),
            },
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
        may_be_same_as: Vec::new(),
        window: None,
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
        e.may_be_same_as = e.shares_folder.clone();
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

/// For each chat of `chats` (id, program), the one process of this machine that is its own.
/// The chat's id in an environment is inherited, by every window of a terminal program started
/// from the chat too, so it proves nothing alone: the process must be in no such pane, run the
/// chat's program, and be the only one of which all this is true.
fn own_of<'a>(
    chats: impl Iterator<Item = (&'a str, &'a str)>,
    processes: &[Found],
    here: &str,
    env: impl Fn(u32, &str) -> Option<String>,
) -> BTreeMap<String, String> {
    let of_a_chat: Vec<(String, &Found)> = processes
        .iter()
        .filter(|p| p.host == here)
        .filter_map(|p| {
            let pid = p.process.as_ref()?.pid;
            if crate::seat::PANE_MARKS
                .iter()
                .any(|m| env(pid, m).is_some())
            {
                return None;
            }
            Some((env(pid, "T3CODE_THREAD_ID")?, p))
        })
        .collect();
    chats
        .filter_map(|(id, program)| {
            let mut own = of_a_chat
                .iter()
                .filter(|(thread, p)| thread == id && p.program == program);
            match (own.next(), own.next()) {
                (Some((_, p)), None) => Some((id.to_string(), p.id.clone())),
                _ => None,
            }
        })
        .collect()
}

/// A taken chat is in the fleet: it is not found again, and its program is its own.
fn leave_out_taken(c: &mut Chats, data_dir: &Path) {
    let crate::mux::taken::Read::Chats(taken) = crate::mux::taken::read(data_dir) else {
        return;
    };
    for t in taken {
        c.listed.retain(|l| l.id != t.thread);
        c.own.push((t.thread, t.program));
    }
}

/// A program that carries a taken chat's thread id and could not be proved its own stays
/// listed, and says so.
fn say_maybe_taken(
    report: &mut Report,
    data_dir: &Path,
    here: &str,
    env: impl Fn(u32, &str) -> Option<String>,
) {
    let crate::mux::taken::Read::Chats(taken) = crate::mux::taken::read(data_dir) else {
        return;
    };
    for e in report.found.iter_mut().filter(|e| e.host == here) {
        let thread = e
            .process
            .as_ref()
            .and_then(|p| env(p.pid, "T3CODE_THREAD_ID"));
        if e.source == "process" && thread.is_some_and(|t| taken.iter().any(|c| c.thread == t)) {
            e.reach.no = Some("it may belong to a chat that is taken in already: not proved");
        }
    }
}

/// Each source on its own: one that fails is named and the others still answer. `env` reads a
/// variable of a process of this machine.
fn gather(
    state: Result<State>,
    chats: Option<Result<Chats>>,
    here: &str,
    env: impl Fn(u32, &str) -> Option<String>,
) -> Report {
    let missing = |source, why: String| Missing { source, why };
    let mut found: Vec<Found> = Vec::new();
    let mut own = Vec::new();
    let mut not_answered = Vec::new();
    let mut not_asked = Vec::new();
    match chats {
        Some(Ok(c)) => {
            found.extend(c.listed.into_iter().map(|c| chat_entry(c, here)));
            not_answered.extend(c.unread.into_iter().map(|why| missing("t3code", why)));
            own = c.own;
        }
        Some(Err(e)) => not_answered.push(missing("t3code", format!("{e:#}"))),
        None => not_asked.push(missing(
            "t3code",
            "this machine's fleet.toml has no [t3code] table".into(),
        )),
    }
    let state = match state {
        Ok(s) => {
            let mut scanned: Vec<Found> = processes(&s).collect();
            let chats = found.iter().map(|c| (c.id.as_str(), c.program.as_str()));
            let own_chats = own.iter().map(|(t, p)| (t.as_str(), p.as_str()));
            let proven = own_of(chats.chain(own_chats), &scanned, here, env);
            // Nothing the scan found is dropped without that proof.
            for (chat, process) in proven {
                let Some(at) = scanned.iter().position(|p| p.id == process) else {
                    continue;
                };
                let p = scanned.remove(at);
                // A listed chat takes its program; the fleet's own is not listed, nor is this.
                if let Some(c) = found.iter_mut().find(|c| c.id == chat) {
                    c.process = p.process;
                }
            }
            found.extend(scanned);
            Some(s)
        }
        Err(e) => {
            not_answered.push(missing("process", format!("{e:#}")));
            None
        }
    };
    fill(&mut found, state.as_ref(), here);
    // Only a chat with no proven program, beside a scanned one, can be the same agent as it.
    let of: BTreeMap<String, (&str, bool)> = found
        .iter()
        .map(|e| (e.id.clone(), (e.source, e.process.is_some())))
        .collect();
    for e in &mut found {
        let mine = (e.source, e.process.is_some());
        e.may_be_same_as.retain(|id| {
            matches!(
                (mine, of.get(id)),
                (("t3code", false), Some(("process", _)))
                    | (("process", _), Some(("t3code", false)))
            )
        });
    }
    // The newest change first: a chat quiet for months comes last.
    found.sort_by_key(|e| std::cmp::Reverse(e.active.or(e.since)));
    for e in &mut found {
        for s in [&mut e.title, &mut e.folder, &mut e.branch] {
            *s = s.take().map(|v| clean(&v));
        }
        e.id = clean(&e.id);
        e.program = clean(&e.program);
        for id in e.shares_folder.iter_mut().chain(&mut e.may_be_same_as) {
            *id = clean(id);
        }
    }
    for m in &mut not_answered {
        m.why = clean(&m.why);
    }
    Report {
        found,
        not_answered,
        not_asked,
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
        let changed = e
            .active
            .map(|_| format!(", changed {} ago", age(e.active)))
            .unwrap_or_default();
        out += &format!(
            "\n{} {} · {} · {} · {}{changed}\n  {}\n  {} · {} · {}\n",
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
        match &e.window {
            Some(windows::Window::Tmux { socket, pane }) => {
                out += &format!("  in tmux: {socket}, pane {pane}\n");
            }
            Some(windows::Window::Orca { pane_key }) => {
                out += &format!("  in Orca: {pane_key}\n");
            }
            None => {}
        }
        if e.served == Some(false) {
            out += "  the fleet does not serve this repository\n";
        }
        if !e.shares_folder.is_empty() {
            out += &format!("  same folder as: {}\n", e.shares_folder.join(", "));
        }
        if !e.may_be_same_as.is_empty() {
            out += &format!(
                "  may be the same agent as: {}\n",
                e.may_be_same_as.join(", ")
            );
        }
        out += &match (e.reach.by, e.reach.no) {
            (Some(by), _) => format!("  message: by {by}\n"),
            (None, no) => format!("  message: no, {}\n", no.unwrap_or("no way known")),
        };
    }
    for m in &r.not_asked {
        out += &format!("\n{} was not asked: {}\n", m.source, m.why);
    }
    for m in &r.not_answered {
        out += &format!("\nNo answer from {}: {}\n", m.source, m.why);
    }
    out
}

/// Each process of this machine says which window it sits in, with that window's title.
async fn put_in_windows(report: &mut Report, here: &str, instance: &str) {
    let of_here = |e: &Found| e.process.as_ref().filter(|_| e.host == here).map(|p| p.pid);
    let pids: Vec<u32> = report.found.iter().filter_map(of_here).collect();
    let (placed, failed) = windows::of(&pids, instance).await;
    for e in &mut report.found {
        let Some(p) = of_here(e).and_then(|pid| placed.get(&pid)) else {
            continue;
        };
        e.window = Some(match &p.window {
            windows::Window::Tmux { socket, pane } => windows::Window::Tmux {
                socket: clean(socket),
                pane: clean(pane),
            },
            windows::Window::Orca { pane_key } => windows::Window::Orca {
                pane_key: clean(pane_key),
            },
        });
        e.title = e.title.take().or(p.title.as_deref().map(clean));
    }
    report
        .not_answered
        .extend(failed.into_iter().map(|(source, why)| Missing {
            source,
            why: clean(&why),
        }));
}

/// T3 Code's chats; `None` on a machine whose fleet.toml names no `[t3code]`.
async fn chats(ctx: &Ctx) -> Option<Result<Chats>> {
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)?;
    let settings = match mux::t3_settings(&dir, &ctx.paths.dir) {
        Ok(s) => s?,
        Err(e) => return Some(Err(e)),
    };
    Some(async { T3Code::new(settings, &ctx.cli.instance)?.chats().await }.await)
}

pub(crate) async fn run(ctx: &Ctx, json: bool) -> Result<()> {
    let state = async { ctx.client()?.state().await }.await;
    let here = ctx.host_name();
    let mut listed = chats(ctx).await;
    if let Some(Ok(c)) = &mut listed {
        leave_out_taken(c, &ctx.paths.dir);
    }
    let mut report = gather(state, listed, &here, scan::env_value);
    say_maybe_taken(&mut report, &ctx.paths.dir, &here, scan::env_value);
    if let Some(procs) = scan::table_wait().await {
        for e in &mut report.found {
            if e.source == "t3code" && take::marked(&procs, &e.program, &e.id) {
                e.reach = Reach {
                    by: None,
                    no: Some(crate::seat::MARKED_CHAT),
                };
            }
        }
    }
    put_in_windows(&mut report, &here, &ctx.cli.instance).await;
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
            mode: None,
        }
    }

    fn listed(c: Vec<Chat>) -> Option<Result<Chats>> {
        Some(Ok(Chats {
            listed: c,
            ..Chats::default()
        }))
    }

    fn none(_: u32, _: &str) -> Option<String> {
        None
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
    fn an_unproved_program_of_a_taken_chat_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let chat = serde_json::json!({"version": 1, "chats": [{"name": "w", "session": "s",
            "program": "claude", "url": "u", "token_file": "/t", "thread": "c"}]});
        std::fs::write(crate::mux::taken::path(dir.path()), chat.to_string()).unwrap();
        let env = |_: u32, key: &str| (key == "T3CODE_THREAD_ID").then(|| "c".to_string());
        let mut r = gather(Ok(scanned("h", 7, "/w")), None, "h", env);
        say_maybe_taken(&mut r, dir.path(), "h", env);
        assert!(r.found[0].reach.no.unwrap().contains("taken in already"));
    }

    #[test]
    fn a_source_that_does_not_answer_is_named_and_hides_no_other() {
        let r = gather(
            Ok(scanned("h", 7, "/nowhere")),
            Some(Err(anyhow::anyhow!("cannot reach T3 Code"))),
            "h",
            none,
        );
        assert_eq!(r.found.len(), 1);
        assert!(render(&r, Utc::now()).contains("No answer from t3code: cannot reach T3 Code"));

        let r = gather(
            Err(anyhow::anyhow!("no hub")),
            listed(vec![chat("c", "/nowhere", "t")]),
            "h",
            none,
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
        let r = gather(Ok(state), listed(vec![chat("c", dir, "t")]), "h", none);
        for e in &r.found {
            assert_eq!(e.repository.as_deref(), Some("o/r"));
            assert_eq!(e.branch.as_deref(), Some("work"));
            assert_eq!(e.served, Some(false), "no host reports it");
        }
        let of = |id: &str| r.found.iter().find(|e| e.id == id).unwrap();
        assert_eq!(of("c").shares_folder, ["h:7"]);
        assert_eq!(of("h:7").shares_folder, ["c"]);
        assert_eq!(of("c").may_be_same_as, ["h:7"]);
        assert_eq!(of("h:7").may_be_same_as, ["c"]);
        assert!(render(&r, Utc::now()).contains("the fleet does not serve this repository"));

        let other = gather(Ok(scanned("g", 7, dir)), None, "h", none);
        assert_eq!(other.found[0].repository, None, "another machine's folder");
        assert!(render(&other, Utc::now()).contains("t3code was not asked"));
    }

    #[test]
    fn a_chat_takes_only_the_one_process_that_can_be_its_own() {
        // `pids` carry the chat's id; `pane` is in a tmux window as well.
        let gathered = |own: bool, here: &str, pids: &[u32], pane: Option<u32>| {
            let mut c = chat("c", "/x", "t");
            c.program = "codex".into();
            let chats = Chats {
                listed: if own { Vec::new() } else { vec![c] },
                own: if own {
                    vec![("c".into(), "codex".into())]
                } else {
                    Vec::new()
                },
                unread: Vec::new(),
            };
            let mut s = State::default();
            for &pid in pids {
                s.unmanaged.extend(scanned("h", pid, "/x").unmanaged);
            }
            let env = |pid: u32, key: &str| match key {
                "T3CODE_THREAD_ID" => Some("c".to_string()),
                "TMUX_PANE" if Some(pid) == pane => Some("%1".to_string()),
                _ => None,
            };
            gather(Ok(s), Some(Ok(chats)), here, env)
        };
        let ids = |r: Report| r.found.into_iter().map(|e| e.id).collect::<Vec<_>>();

        let r = gathered(false, "h", &[7], None);
        assert_eq!(r.found[0].process.as_ref().map(|p| p.pid), Some(7));
        assert!(r.found[0].shares_folder.is_empty());
        assert_eq!(ids(r), ["c"]);
        // In a pane: it may have the id from whoever started the terminal program.
        assert_eq!(ids(gathered(false, "h", &[7], Some(7))), ["h:7", "c"]);
        // Two that could be it: neither is taken.
        assert_eq!(
            ids(gathered(false, "h", &[7, 8], None)),
            ["h:7", "h:8", "c"]
        );
        // Another machine's process: its environment is not this machine's to read.
        assert_eq!(ids(gathered(false, "g", &[7], None)).len(), 2);
        // The fleet's own chat, by the same rule.
        assert!(ids(gathered(true, "h", &[7], None)).is_empty());
        assert_eq!(ids(gathered(true, "h", &[7, 8], None)), ["h:7", "h:8"]);
        assert_eq!(ids(gathered(true, "h", &[7], Some(7))), ["h:7"]);
    }

    #[test]
    fn a_process_of_another_program_is_not_the_chats() {
        let chats = listed(vec![chat("c", "/x", "t")]);
        let env = |_, key: &str| (key == "T3CODE_THREAD_ID").then(|| "c".to_string());
        let r = gather(Ok(scanned("h", 7, "/x")), chats, "h", env);
        assert_eq!(r.found.len(), 2, "a codex started from a claude chat");
    }

    #[test]
    fn the_newest_change_comes_first() {
        let at = |id, day| Chat {
            active: format!("2026-01-{day}T00:00:00Z").parse().ok(),
            ..chat(id, "/x", "t")
        };
        let chats = listed(vec![at("old", "01"), at("new", "20")]);
        let r = gather(Ok(State::default()), chats, "h", none);
        assert_eq!(r.found[0].id, "new");
        assert!(render(&r, Utc::now()).contains("changed "));
    }

    #[test]
    fn nothing_from_outside_brings_a_control_character_to_the_terminal() {
        let r = gather(
            Ok(State::default()),
            listed(vec![chat("c\x1b[2J", "/x", "a\x1b]0;t\x07\nb")]),
            "h",
            none,
        );
        let title = r.found[0].title.clone().unwrap();
        assert!(!title.chars().any(char::is_control), "{title:?}");
        assert!(!r.found[0].id.chars().any(char::is_control));
    }
}
