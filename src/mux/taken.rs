//! Chats of a person's T3 Code taken into the fleet (#2193), listed by the joined port
//! (`joined.rs`) and **only read**: nothing is sent to one, stopped, archived or closed, and no
//! text of it is read.
//!
//! They are kept in a file of their own in the data dir, never in the `t3code` ledger: that is
//! the list of what the fleet started, and a program from before this file would archive on
//! close whatever it found there. It does not know this file, so to it the chat is a stranger's.
//!
//! This build only reads the file; `found --take` and `--release` (#2193) write it. A host
//! builds the port with these chats only when the file is there **at its start**.

use std::collections::HashMap;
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
                cwd: String::new(),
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
    fn a_host_without_the_file_has_the_port_it_always_had() {
        let dir = tempfile::tempdir().unwrap();
        let herdr = Mux::herdr("/s");
        assert_eq!(herdr.clone().with_seat(dir.path(), "s", "i"), herdr);
        std::fs::write(path(dir.path()), "{").unwrap();
        assert!(matches!(
            herdr.with_seat(dir.path(), "s", "i"),
            Mux::Joined(_)
        ));
    }
}
