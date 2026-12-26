//! Chats of a person's T3 Code taken into the fleet (#2193), listed by the joined port
//! (`joined.rs`). One thing is written into a chat, the line of its waiting tells, and its
//! messages are read only to see that line arrive. None is stopped, archived or closed.
//!
//! They are kept in a file of their own in the data dir, never in the `t3code` ledger: that is
//! the list of what the fleet started, and a program from before this file would archive on
//! close whatever it found there. It does not know this file, so to it the chat is a stranger's.
//!
//! `found --take` and `--release` write it, in one step each; the port reads it at each
//! listing.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::joined::{Said, within_limit};
use super::{Pane, Panes, T3Code, T3Settings};

const FILE: &str = "taken-chats.json";
/// The newest file this build reads.
const VERSION: u32 = 1;
/// A taken chat's pane is this and its agent's name. No `:`, which would read as a herdr pane
/// of a workspace.
pub(super) const PANE: &str = "t3chat-";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Chat {
    /// Its agent's name in the fleet.
    pub name: String,
    /// The host session it is an agent of, as in its agent id.
    pub session: String,
    /// The agent program it runs.
    pub program: String,
    /// The T3 Code server, `http://127.0.0.1:<port>`.
    pub url: String,
    /// A file holding its MCP bearer token.
    pub token_file: PathBuf,
    pub thread: String,
    /// What the adoption records (`agent.adopted`), which the host writes once it lists the
    /// chat. A chat with none of these is listed and nothing is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// The chat's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    chats: Vec<Chat>,
}

/// What the data dir says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    Missing,
    Chats(Vec<Chat>),
    /// Broken, or written by a newer build: not the same as no file.
    Unreadable(String),
}

pub(crate) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

pub(crate) fn read(data_dir: &Path) -> Read {
    let file = path(data_dir);
    let said = |why: &dyn std::fmt::Display| Read::Unreadable(format!("{}: {why}", file.display()));
    match std::fs::read(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Read::Missing,
        Err(e) => said(&e),
        Ok(bytes) => match serde_json::from_slice::<File>(&bytes) {
            Ok(f) if f.version > VERSION => said(&format!("version {}", f.version)),
            Ok(f) => Read::Chats(f.chats),
            Err(e) => said(&e),
        },
    }
}

/// Changes the chats of the file in one step: a new file, then the rename, under a lock, so a
/// reader never sees half of one and two writers lose nothing. A file that cannot be read is
/// left as it is.
pub(crate) fn change(
    data_dir: &Path,
    edit: impl FnOnce(&mut Vec<Chat>) -> Result<()>,
) -> Result<()> {
    let _held = crate::lock::lock_blocking(&data_dir.join("taken-chats.lock"))?;
    let mut chats = match read(data_dir) {
        Read::Chats(chats) => chats,
        Read::Missing => Vec::new(),
        Read::Unreadable(why) => bail!("{why}: nothing is written"),
    };
    edit(&mut chats)?;
    let mut tmp = tempfile::NamedTempFile::new_in(data_dir)?;
    let file = File {
        version: VERSION,
        chats,
    };
    tmp.write_all(&serde_json::to_vec_pretty(&file)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path(data_dir))?;
    std::fs::File::open(data_dir)?.sync_all()?;
    Ok(())
}

/// The processes of this machine that are taken chats' own, so they are not also shown as
/// running outside the fleet. Nothing is read with no taken chat: every host asks at each
/// scan. A thread id in an environment is inherited, so it proves a
/// process only when it is in no pane, runs the chat's program and is the only one that does:
/// else every such process stays shown.
pub(crate) fn own<'a>(
    chats: &[Chat],
    processes: impl Iterator<Item = (u32, &'a str)>,
    env: impl Fn(u32, &str) -> Option<String>,
) -> HashSet<u32> {
    if chats.is_empty() {
        return HashSet::new();
    }
    // The name first: an environment is read only of a program a chat could be.
    let of_a_thread: Vec<(u32, &str, String)> = processes
        .filter(|(_, program)| chats.iter().any(|c| c.program == *program))
        .filter(|(pid, _)| {
            crate::seat::PANE_MARKS
                .iter()
                .all(|m| env(*pid, m).is_none())
        })
        .filter_map(|(pid, program)| Some((pid, program, env(pid, "T3CODE_THREAD_ID")?)))
        .collect();
    chats
        .iter()
        .filter_map(|c| {
            let mut own = of_a_thread
                .iter()
                .filter(|(_, program, thread)| *thread == c.thread && *program == c.program);
            match (own.next(), own.next()) {
                (Some((pid, ..)), None) => Some(*pid),
                _ => None,
            }
        })
        .collect()
}

/// An agent whose shell is a chat's: the seated coordinator or a taken chat.
pub(crate) struct Here {
    pub session: String,
    pub name: String,
}

/// What the environment of a shell says of the two files of chats.
pub(crate) enum Shell {
    /// Neither file names its thread id: a pane, a person, or a chat the fleet does not have.
    Neither,
    Chat(Here),
    /// A file names its thread id and it carries a pane's mark too. A terminal server opened
    /// from a chat hands the id to its panes, and a T3 Code started in a pane hands the mark to
    /// its chats (0.1.17 removes neither), so such a shell speaks for nobody.
    Marked,
}

/// Who `var` says it is: the chat the seat file seats, else a taken chat, by its thread id and
/// while the file has it. It says who someone is as strongly as a pane's id does, not more.
pub(crate) fn chat_here(data_dir: &Path, var: impl Fn(&str) -> Option<String>) -> Shell {
    let Some(id) = var("T3CODE_THREAD_ID").filter(|v| !v.is_empty()) else {
        return Shell::Neither;
    };
    let seated = match crate::seat::read(data_dir) {
        crate::seat::Read::Seat(crate::seat::Seat {
            at: crate::seat::At::Seated { place, thread },
            ..
        }) if thread == id => Some(Here {
            session: place.session,
            name: crate::seat::COORDINATOR.into(),
        }),
        _ => None,
    };
    let here = seated.or_else(|| {
        let Read::Chats(chats) = read(data_dir) else {
            return None;
        };
        let chat = chats.into_iter().find(|c| c.thread == id)?;
        Some(Here {
            session: chat.session,
            name: chat.name,
        })
    });
    let Some(here) = here else {
        return Shell::Neither;
    };
    let mark = |k: &&str| var(k).is_some_and(|v| !v.is_empty());
    match crate::seat::PANE_MARKS.iter().any(mark) {
        true => Shell::Marked,
        false => Shell::Chat(here),
    }
}

/// Whether a program of the chat `thread` carries a pane's mark: its shells would be nobody.
pub(crate) fn chat_marked<'a>(
    mut processes: impl Iterator<Item = (u32, &'a str)>,
    program: &str,
    thread: &str,
    env: impl Fn(u32, &str) -> Option<String>,
) -> bool {
    processes.any(|(pid, name)| {
        name == program
            && env(pid, "T3CODE_THREAD_ID").as_deref() == Some(thread)
            && crate::seat::PANE_MARKS
                .iter()
                .any(|m| env(pid, m).is_some_and(|v| !v.is_empty()))
    })
}

/// The taken chats of one host.
#[derive(Debug)]
pub(super) struct Taken {
    data_dir: PathBuf,
    session: String,
    instance: String,
    /// A reader for each server and token the file names.
    servers: Mutex<HashMap<(String, PathBuf), Arc<T3Code>>>,
    /// The last answer of a readable file: an unreadable one changes nothing.
    last: Mutex<Vec<Chat>>,
    file_wrong: Said,
    server_wrong: Said,
    left_out: Said,
}

impl Taken {
    pub(super) fn new(data_dir: PathBuf, session: &str, instance: &str) -> Self {
        Taken {
            data_dir,
            session: session.into(),
            instance: instance.into(),
            servers: Mutex::default(),
            last: Mutex::default(),
            file_wrong: Said::default(),
            server_wrong: Said::default(),
            left_out: Said::default(),
        }
    }

    /// This session's chats, and whether the file was read now.
    fn chats(&self) -> (Vec<Chat>, bool) {
        let mut chats = match read(&self.data_dir) {
            Read::Chats(chats) => chats,
            Read::Missing => Vec::new(),
            Read::Unreadable(why) => {
                self.file_wrong.say(Some(format!(
                    "{why}; the taken chats are kept as they were and nothing is done to them"
                )));
                return (self.last.lock().unwrap().clone(), false);
            }
        };
        self.file_wrong.say(None);
        chats.retain(|c| c.session == self.session);
        self.last.lock().unwrap().clone_from(&chats);
        (chats, true)
    }

    fn server(&self, chat: &Chat) -> Result<Arc<T3Code>> {
        let mut servers = self.servers.lock().unwrap();
        let at = (chat.url.clone(), chat.token_file.clone());
        if let Some(t3) = servers.get(&at) {
            return Ok(t3.clone());
        }
        let t3 = Arc::new(T3Code::new(
            T3Settings {
                url: at.0.clone(),
                token_file: at.1.clone(),
                project: String::new(),
                data_dir: self.data_dir.clone(),
            },
            &self.instance,
        )?);
        servers.insert(at, t3.clone());
        Ok(t3)
    }

    /// `Ok(None)` only on T3 Code's own word that the chat is over.
    async fn status(&self, chat: &Chat) -> Result<Option<&'static str>> {
        let t3 = self.server(chat)?;
        within_limit(t3.thread_status(&chat.thread)).await
    }

    /// The chat in `pane`, as the file last read says it.
    pub(super) fn chat(&self, pane: &str) -> Option<Chat> {
        let name = pane.strip_prefix(PANE)?;
        let chats = self.last.lock().unwrap();
        chats.iter().find(|c| c.name == name).cloned()
    }

    /// The chat in `pane` with its server, as the file says now; none while it is unreadable.
    pub(super) fn at(&self, pane: &str) -> Option<(Chat, Arc<T3Code>)> {
        let name = pane.strip_prefix(PANE)?;
        let (chats, readable) = self.chats();
        let chat = chats.into_iter().find(|c| c.name == name)?;
        let server = self.server(&chat).ok()?;
        readable.then_some((chat, server))
    }

    /// The chats of this session, read now.
    pub(super) fn listed(&self) -> Vec<Chat> {
        self.chats().0
    }

    /// Whether `pane` was a taken chat's that the file, read now, no longer names.
    pub(super) fn released(&self, pane: &str) -> bool {
        let Some(name) = pane.strip_prefix(PANE) else {
            return false;
        };
        let (chats, readable) = self.chats();
        readable && chats.iter().all(|c| c.name != name)
    }

    /// One pane for each chat that is not over. It never fails: a server that does not answer
    /// leaves the pane with its state unknown. The chats are asked at once, so hung servers hold
    /// the list up no longer than one.
    pub(super) async fn panes(&self) -> Panes {
        let (chats, _) = self.chats();
        let states = futures_util::future::join_all(chats.iter().map(|c| self.status(c))).await;
        let mut wrong = None;
        let mut panes = Panes::new();
        for (chat, state) in chats.into_iter().zip(states) {
            let status = match state {
                Ok(Some(status)) => status,
                Ok(None) => continue,
                Err(e) => {
                    wrong = Some(format!("T3 Code, taken chat {}: {e:#}", chat.name));
                    "unknown"
                }
            };
            let pane = Pane {
                name: Some(chat.name.clone()),
                cwd: chat.cwd.unwrap_or_default(),
                kind: Some(chat.program),
                status,
                server: 0,
            };
            panes.insert(format!("{PANE}{}", chat.name), pane);
        }
        self.server_wrong.say(wrong);
        panes
    }

    /// Says which chats are not listed because an agent has their name.
    pub(super) fn left_out(&self, names: &[String]) {
        self.left_out.say((!names.is_empty()).then(|| {
            format!(
                "an agent is already named {}; the taken chat of that name is left out",
                names.join(", ")
            )
        }));
    }

    /// The session of the chat in `pane`: its thread.
    pub(super) fn thread(&self, pane: &str) -> Option<String> {
        let name = pane.strip_prefix(PANE)?;
        let chats = self.last.lock().unwrap();
        chats
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.thread.clone())
    }

    /// As `Mux::lists`: an error, which proves no close, when the file cannot be read or names
    /// the chat no more, or T3 Code does not answer.
    pub(super) async fn lists(&self, pane: &str) -> Result<bool> {
        let (chats, readable) = self.chats();
        let chat = chats
            .iter()
            .find(|c| pane.strip_prefix(PANE) == Some(&c.name));
        let (Some(chat), true) = (chat, readable) else {
            bail!("taken: the file does not name {pane} now, and nothing says its chat is over");
        };
        Ok(self.status(chat).await?.is_some())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::mux::{Mux, herdr_call, serve};

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    /// A T3 Code whose thread `mcp:mine` rests until it is told to be archived, and a port on a
    /// T3 Code host and on a herdr host that nobody answers, each with that chat taken in.
    async fn taken(dir: &Path) -> (Arc<Mutex<&'static str>>, Seen, Mux) {
        let now = Arc::new(Mutex::new("completed"));
        let answer = now.clone();
        let (url, seen) = serve(move |tool, _| {
            let status = *answer.lock().unwrap();
            Some(match tool {
                "t3_thread_list" => json!({ "threads": [] }),
                _ => json!({"thread": {"status": status, "archived": status == "archived"}}),
            })
        })
        .await;
        std::fs::write(dir.join("tok"), "tok\n").unwrap();
        let chat = json!({"name": "mine", "session": "s", "program": "claude", "url": url,
            "token_file": dir.join("tok"), "thread": "mcp:mine"});
        let mut of_another = chat.clone();
        of_another["session"] = json!("other");
        of_another["name"] = json!("theirs");
        let file = json!({"version": 1, "chats": [chat, of_another]});
        std::fs::write(path(dir), file.to_string()).unwrap();
        let settings = T3Settings {
            url,
            token_file: dir.join("tok"),
            project: "proj".into(),
            data_dir: dir.to_path_buf(),
        };
        let t3 = Arc::new(T3Code::new(settings, "i").unwrap());
        let port = Mux::T3Code(t3).with_seat(dir, "s", "i");
        (now, seen, port)
    }

    async fn listed(port: &Mux) -> Vec<Value> {
        let got = herdr_call(port, "agent.list", json!({})).await.unwrap();
        got["agents"].as_array().unwrap().clone()
    }

    #[test]
    fn a_missing_a_broken_and_a_newer_file_are_three_things() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), Read::Missing);
        for bad in ["{", r#"{"version":2,"chats":[]}"#] {
            std::fs::write(path(dir.path()), bad).unwrap();
            assert!(matches!(read(dir.path()), Read::Unreadable(_)), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_taken_chat_is_listed_with_its_state_until_t3code_says_it_is_over() {
        let dir = tempfile::tempdir().unwrap();
        let (status, _, port) = taken(dir.path()).await;
        let rows = listed(&port).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["name"], "mine");
        assert_eq!(rows[0]["pane_id"], "t3chat-mine");
        assert_eq!(rows[0]["agent_session"]["value"], "mcp:mine");
        assert!(port.lists("t3chat-mine").await.unwrap());

        // A file that cannot be read changes nothing and proves no close.
        let file = std::fs::read(path(dir.path())).unwrap();
        std::fs::write(path(dir.path()), "{").unwrap();
        assert_eq!(listed(&port).await, rows);
        assert!(port.lists("t3chat-mine").await.is_err());
        std::fs::write(path(dir.path()), file).unwrap();

        *status.lock().unwrap() = "archived";
        assert!(listed(&port).await.is_empty());
        assert!(!port.lists("t3chat-mine").await.unwrap());
    }

    /// #902: whatever closes, stops, restarts or types goes through one of these, and a taken
    /// chat refuses them all. It has no process for `kill`, an update or disk relief to find.
    #[tokio::test]
    async fn nothing_changes_a_taken_chat_or_reads_its_text() {
        let dir = tempfile::tempdir().unwrap();
        let (_, seen, port) = taken(dir.path()).await;
        listed(&port).await;
        assert!(!port.has_processes("t3chat-mine"));
        for method in [
            "agent.prompt",
            "agent.send_keys",
            "agent.stop",
            "agent.rename",
            "agent.read",
            "pane.send_input",
            "pane.send_text",
            "pane.close",
            "pane.read",
            "pane.process_info",
        ] {
            let target = json!({"target": "t3chat-mine", "pane_id": "t3chat-mine", "text": "x"});
            let refused = herdr_call(&port, method, target).await;
            assert!(refused.is_err(), "{method}");
        }
        let seen = seen.lock().unwrap();
        let changed: Vec<&str> = seen
            .iter()
            .map(|(tool, _)| tool.as_str())
            .filter(|t| !matches!(*t, "t3_thread_list" | "t3_thread_read"))
            .collect();
        assert!(changed.is_empty(), "{changed:?}");
    }

    #[test]
    fn a_process_is_a_taken_chats_only_alone_in_no_pane_and_of_its_program() {
        let chat = |thread: &str| Chat {
            name: thread.into(),
            session: "s".into(),
            program: "claude".into(),
            url: String::new(),
            token_file: PathBuf::new(),
            thread: thread.into(),
            repo: None,
            profile: None,
            lead: None,
            cwd: None,
        };
        let env = |pid: u32, key: &str| match (pid, key) {
            (1, "T3CODE_THREAD_ID") => Some("a".to_string()),
            (2 | 3, "T3CODE_THREAD_ID") => Some("b".to_string()),
            (4 | 5, "T3CODE_THREAD_ID") => Some("c".to_string()),
            (5, "TMUX_PANE") => Some("%1".to_string()),
            _ => None,
        };
        let procs = [
            (1, "claude"),
            (2, "claude"),
            (3, "claude"),
            (4, "codex"),
            (5, "claude"),
        ];
        let got = own(&[chat("a"), chat("b"), chat("c")], procs.into_iter(), env);
        // Two of one thread stay shown, and so do another program and one in a pane.
        assert_eq!(got, HashSet::from([1]));
    }

    #[test]
    fn no_environment_is_read_without_a_chat_or_of_another_program() {
        let asked = std::cell::RefCell::new(Vec::new());
        let env = |pid: u32, _: &str| {
            asked.borrow_mut().push(pid);
            None
        };
        own(&[], [(1, "claude")].into_iter(), env);
        assert!(asked.borrow().is_empty());
        let chat = Chat {
            name: "w".into(),
            session: "s".into(),
            program: "claude".into(),
            url: String::new(),
            token_file: PathBuf::new(),
            thread: "a".into(),
            repo: None,
            profile: None,
            lead: None,
            cwd: None,
        };
        own(&[chat], [(1, "bash"), (2, "claude")].into_iter(), env);
        assert!(asked.borrow().iter().all(|pid| *pid == 2));
    }

    #[test]
    fn a_chats_shell_is_its_agent_and_with_a_panes_mark_it_is_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let chat = serde_json::json!({"version": 1, "chats": [{"name": "w", "session": "s",
            "program": "claude", "url": "u", "token_file": "/t", "thread": "c"}]});
        std::fs::write(path(dir.path()), chat.to_string()).unwrap();
        let seat = serde_json::json!({"version": 1, "attempt": "a", "state": "seated",
            "session": "s", "program": "claude", "url": "u", "token_file": "/t",
            "thread": "boss"});
        std::fs::write(crate::seat::path(dir.path()), seat.to_string()).unwrap();
        let here = |env: &[(&str, &str)]| {
            let var = |k: &str| {
                env.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            };
            match chat_here(dir.path(), var) {
                Shell::Neither => "neither".to_string(),
                Shell::Marked => "nobody".to_string(),
                Shell::Chat(h) => format!("{}/{}", h.session, h.name),
            }
        };
        let tmux = ("TMUX_PANE", "%1");
        let herdr = [
            ("HERDR_ENV", "1"),
            ("HERDR_PANE_ID", "w:1"),
            ("HERDR_SOCKET_PATH", "/s"),
        ];
        for (thread, agent) in [("c", "s/w"), ("boss", "s/coordinator")] {
            let mine = ("T3CODE_THREAD_ID", thread);
            assert_eq!(here(&[mine]), agent);
            assert_eq!(here(&[mine, tmux]), "nobody");
            assert_eq!(here(&[mine, herdr[0], herdr[1], herdr[2]]), "nobody");
            assert_eq!(here(&[mine, ("ORCA_PANE_KEY", "k")]), "nobody");
        }
        // An id no file names changes nothing for a pane.
        let other = ("T3CODE_THREAD_ID", "other");
        assert_eq!(here(&[other, tmux]), "neither");
        assert_eq!(here(&[other]), "neither");
        std::fs::remove_file(path(dir.path())).unwrap();
        assert_eq!(here(&[("T3CODE_THREAD_ID", "c")]), "neither");
    }

    #[test]
    fn a_chat_is_marked_by_its_own_program_only() {
        let env = |pid: u32, key: &str| match (pid, key) {
            (1 | 2, "T3CODE_THREAD_ID") => Some("c".to_string()),
            (1 | 3, "TMUX_PANE") => Some("%1".to_string()),
            _ => None,
        };
        let marked = |pid, program| chat_marked([(pid, program)].into_iter(), "claude", "c", env);
        assert!(marked(1, "claude"));
        assert!(!marked(1, "bash") && !marked(2, "claude") && !marked(3, "claude"));
    }

    /// A change is one step, keeps what is there and never touches a file it cannot read.
    #[test]
    fn a_change_of_the_file_keeps_it_whole() {
        let dir = tempfile::tempdir().unwrap();
        change(dir.path(), |_| Ok(())).unwrap();
        assert_eq!(read(dir.path()), Read::Chats(Vec::new()));
        std::fs::write(path(dir.path()), "{").unwrap();
        assert!(change(dir.path(), |_| Ok(())).is_err());
        assert_eq!(std::fs::read_to_string(path(dir.path())).unwrap(), "{");
    }
}
