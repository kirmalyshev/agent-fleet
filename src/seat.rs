//! The coordinator's seat (#2227): where the coordinator sits when it is not in the host's own
//! multiplexer. One file in the data dir holds the state of its move into a T3 Code chat; no
//! file means it sits where it always did. A key of `fleet.toml` would not do: an older binary
//! refuses a key it does not know.
//!
//! This build only reads the file. The command that moves the coordinator writes it, by the one
//! table of [`At::can_become`], and removes it once the coordinator holds the role at home
//! again: no file and `home` read the same. What each state means for a host that starts in it:
//!
//! | state | the chat in the host's list | what is due, by the move (not built yet) |
//! | --- | --- | --- |
//! | `home` | no | nothing |
//! | `agreed` | no | old coordinator still up: `home`; proved ended: `old_ended` |
//! | `old_ended` | no | `starting`, or `returning` |
//! | `starting` | no | `seated` once the chat claims with `word`, else `returning` |
//! | `seated` | yes | nothing |
//! | `returning` | no | a coordinator in the multiplexer, then `home` |
//!
//! The port reads the file at each listing, so a running host follows the move with no restart.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

const FILE: &str = "coordinator-seat.json";
/// The newest file this build reads.
const VERSION: u32 = 1;

/// The chat's side of a move: what a host needs to read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Place {
    /// The host session whose coordinator this is, as in its agent id.
    pub session: String,
    /// The agent program the chat runs.
    pub program: String,
    /// The T3 Code server, `http://127.0.0.1:<port>`.
    pub url: String,
    /// A file holding its MCP bearer token.
    pub token_file: PathBuf,
}

/// Where a move is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum At {
    Home,
    Agreed(Place),
    OldEnded(Place),
    Starting {
        #[serde(flatten)]
        place: Place,
        /// The attempt's one-time word, which the chat claims the role with.
        word: String,
    },
    Seated {
        #[serde(flatten)]
        place: Place,
        thread: String,
    },
    Returning {
        #[serde(flatten)]
        place: Place,
        /// The chat to tell the person to archive, when one was started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
}

#[allow(dead_code, reason = "the move (#2227) writes; this build reads")]
impl At {
    /// The moves a writer may make.
    fn can_become(&self, to: &At) -> bool {
        use At::*;
        matches!(
            (self, to),
            (Home, Agreed(_))
                | (Agreed(_), OldEnded(_) | Home)
                | (OldEnded(_), Starting { .. } | Returning { .. })
                | (Starting { .. }, Seated { .. } | Returning { .. })
                | (Seated { .. }, Returning { .. })
                | (Returning { .. }, Home)
        )
    }
}

/// The file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seat {
    pub version: u32,
    /// The move this is, an id that never comes back, so a late writer of an earlier move is
    /// refused also after the file was removed and written again.
    pub attempt: String,
    #[serde(flatten)]
    pub at: At,
}

#[allow(dead_code, reason = "the move (#2227) writes; this build reads")]
impl Seat {
    /// The first write of a move: the person said yes, under a new attempt.
    pub(crate) fn begin(place: Place) -> Seat {
        Seat {
            version: VERSION,
            attempt: ulid::Ulid::new().to_string(),
            at: At::Agreed(place),
        }
    }

    /// This seat moved to `to` by a writer of `attempt`, if the table lists the move. Leaving
    /// `home` is [`Seat::begin`], under a new id.
    pub(crate) fn advance(&self, attempt: &str, to: At) -> Result<Seat> {
        if attempt != self.attempt {
            bail!("seat: attempt {attempt} is over, it is {}", self.attempt);
        }
        if !self.at.can_become(&to) {
            bail!("seat: may not go from {:?} to {to:?}", self.at);
        }
        if self.at == At::Home {
            bail!("seat: a move out of `home` begins a new attempt");
        }
        Ok(Seat {
            version: VERSION,
            attempt: attempt.to_string(),
            at: to,
        })
    }
}

/// What the data dir says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    Missing,
    Seat(Seat),
    /// Broken, or written by a newer build: not the same as no file.
    Unreadable(String),
}

pub(crate) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

pub(crate) fn read(data_dir: &Path) -> Read {
    let path = path(data_dir);
    let unreadable = |why: String| Read::Unreadable(format!("{}: {why}", path.display()));
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
        Err(e) => return unreadable(e.to_string()),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return unreadable(e.to_string()),
    };
    // The version first: a newer file may have a shape this build would call broken.
    if let Some(v) = value["version"].as_u64()
        && v > u64::from(VERSION)
    {
        return unreadable(format!("version {v}, this build reads up to {VERSION}"));
    }
    match serde_json::from_value(value) {
        Ok(seat) => Read::Seat(seat),
        Err(e) => unreadable(e.to_string()),
    }
}

/// The coordinator's name, in the chat as in a pane.
pub(crate) const COORDINATOR: &str = "coordinator";

/// What a terminal program sets in its panes. A server started from a chat hands the chat's
/// thread id on to every pane it opens, so who has one of these is in no chat.
pub(crate) const PANE_MARKS: [&str; 3] = ["HERDR_PANE_ID", "TMUX_PANE", "ORCA_PANE_KEY"];

static MARKED: OnceLock<()> = OnceLock::new();

/// What a shell that is nobody is told (`note_marked`).
pub(crate) const MARKED_SHELL: &str = "this shell is a T3 Code chat of the fleet and carries a \
    terminal pane's mark as well, so it is nobody here: start T3 Code from its own app icon, or \
    outside tmux and herdr";

/// Why a chat whose program carries a pane's mark is not taken in.
pub(crate) const MARKED_CHAT: &str = "T3 Code was started from a terminal pane and this chat \
    carries its mark: start T3 Code from its own app icon, or outside tmux and herdr";

/// Keeps that `main` found this process in a shell with both a chat's thread id and a pane's
/// mark: either may be the inherited one, so it speaks for neither.
pub(crate) fn note_marked() {
    let _ = MARKED.set(());
}

pub(crate) fn marked() -> bool {
    MARKED.get().is_some()
}

/// The id T3 Code gives every shell of a chat.
const THREAD_VAR: &str = "T3CODE_THREAD_ID";

static THREAD: OnceLock<String> = OnceLock::new();

/// Keeps the chat id this process was started with, and takes it out of the environment, so
/// that nothing the fleet starts inherits it: a herdr, tmux, hub, host or agent.
///
/// # Safety
/// No other thread of this process may run.
pub(crate) unsafe fn take_thread() {
    if let Ok(id) = std::env::var(THREAD_VAR) {
        let _ = THREAD.set(id);
    }
    // SAFETY: the caller's promise.
    unsafe { std::env::remove_var(THREAD_VAR) };
}

static CHAT: OnceLock<Place> = OnceLock::new();

/// Keeps that this process runs in the coordinator's chat, as `main` found at its start: a
/// hook asks who it runs for and has no data dir at hand.
pub(crate) fn note_chat(place: Place) {
    let _ = CHAT.set(place);
}

pub(crate) fn noted_chat() -> Option<&'static Place> {
    CHAT.get()
}

/// Gives `cmd` the chat id this process was started with. Only for a command run **for the
/// caller**, which is then the chat's own job; a daemon, a service, a multiplexer or an agent
/// gets none. A terminal program started in such a job still marks its panes, and the mark wins.
pub(crate) fn hand_on(cmd: &mut std::process::Command) {
    if let Some(id) = THREAD.get() {
        cmd.env(THREAD_VAR, id);
    }
}

/// `std::env::var`, with the chat's id as `take_thread` kept it.
pub(crate) fn var(key: &str) -> Option<String> {
    match THREAD.get() {
        Some(id) if key == THREAD_VAR => Some(id.clone()),
        _ => std::env::var(key).ok(),
    }
}

/// The session the coordinator serves, when `var` is the environment of its own chat's shell:
/// the chat the file seats, and no pane. It says who someone is as strongly as a pane's id
/// does, not more: a process of the same user can set either.
pub(crate) fn coordinator_chat(
    data_dir: &Path,
    var: impl Fn(&str) -> Option<String>,
) -> Option<Place> {
    if PANE_MARKS
        .iter()
        .any(|k| var(k).is_some_and(|v| !v.is_empty()))
    {
        return None;
    }
    let id = var(THREAD_VAR).filter(|v| !v.is_empty())?;
    match read(data_dir) {
        Read::Seat(Seat {
            at: At::Seated { place, thread },
            ..
        }) if thread == id => Some(place),
        _ => None,
    }
}

/// Whether the fleet may start a coordinator by itself (a restart after a crash, #2215). It takes
/// no session: a data dir is one fleet's, a fleet has one coordinator, and while that sits in a
/// chat none is to be started in any session.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MayStart {
    Yes,
    /// It sits in a chat, or is on its way there or back.
    No,
    /// Nobody can know: start nothing, and say why.
    Unreadable(String),
}

#[allow(dead_code, reason = "#2215's starter is the caller")]
pub(crate) fn may_start_coordinator(data_dir: &Path) -> MayStart {
    match read(data_dir) {
        Read::Missing | Read::Seat(Seat { at: At::Home, .. }) => MayStart::Yes,
        Read::Seat(_) => MayStart::No,
        Read::Unreadable(why) => MayStart::Unreadable(why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place() -> Place {
        Place {
            session: "s".into(),
            program: "p".into(),
            url: "http://127.0.0.1:1".into(),
            token_file: "/t".into(),
        }
    }

    fn all() -> Vec<At> {
        let place = place();
        vec![
            At::Home,
            At::Agreed(place.clone()),
            At::OldEnded(place.clone()),
            At::Starting {
                place: place.clone(),
                word: "w".into(),
            },
            At::Seated {
                place: place.clone(),
                thread: "t".into(),
            },
            At::Returning {
                place,
                thread: None,
            },
        ]
    }

    fn write(dir: &Path, text: &str) {
        std::fs::write(path(dir), text).unwrap();
    }

    #[test]
    fn only_the_tables_moves_are_made_and_an_older_attempt_makes_none() {
        let listed: Vec<(usize, usize)> = (0..6)
            .flat_map(|a| (0..6).map(move |b| (a, b)))
            .filter(|&(a, b)| all()[a].can_become(&all()[b]))
            .collect();
        let table = [
            (0, 1),
            (1, 0),
            (1, 2),
            (2, 3),
            (2, 5),
            (3, 4),
            (3, 5),
            (4, 5),
            (5, 0),
        ];
        assert_eq!(listed, table);
        let first = Seat::begin(place());
        let id = first.attempt.clone();
        let ended = first.advance(&id, all()[2].clone()).unwrap();
        assert_eq!(ended.attempt, id);
        assert!(first.advance(&id, all()[4].clone()).is_err(), "not listed");
        // A later move, after the file was removed, has another id.
        let next = Seat::begin(place());
        assert!(next.advance(&id, all()[2].clone()).is_err(), "older");
        let home = Seat {
            at: At::Home,
            ..next
        };
        let id = home.attempt.clone();
        assert!(home.advance(&id, all()[1].clone()).is_err(), "only begin");
    }

    #[test]
    fn every_state_reads_back_and_only_no_file_or_home_lets_the_fleet_start_one() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), Read::Missing);
        assert_eq!(may_start_coordinator(dir.path()), MayStart::Yes);
        for (n, at) in all().into_iter().enumerate() {
            let seat = Seat {
                version: 1,
                attempt: "a".into(),
                at,
            };
            write(dir.path(), &serde_json::to_string(&seat).unwrap());
            assert_eq!(read(dir.path()), Read::Seat(seat));
            let want = if n == 0 { MayStart::Yes } else { MayStart::No };
            assert_eq!(may_start_coordinator(dir.path()), want);
        }
    }

    #[test]
    fn a_broken_or_newer_file_is_not_no_file() {
        let dir = tempfile::tempdir().unwrap();
        for text in [
            "",
            "{",
            r#"{"version":1,"attempt":"a","state":"gone"}"#,
            r#"{"version":1,"attempt":"a","state":"seated","thread":"t"}"#,
            r#"{"version":2,"attempt":"a","state":"home"}"#,
        ] {
            write(dir.path(), text);
            assert!(
                matches!(read(dir.path()), Read::Unreadable(_)),
                "{text:?}: {:?}",
                read(dir.path())
            );
            assert!(matches!(
                may_start_coordinator(dir.path()),
                MayStart::Unreadable(_)
            ));
        }
    }

    /// A field a later build of the same version adds does not make the file unreadable.
    #[test]
    fn an_unknown_field_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            r#"{"version":1,"attempt":"a","state":"home","later":true}"#,
        );
        assert_eq!(may_start_coordinator(dir.path()), MayStart::Yes);
    }

    #[test]
    fn a_chats_shell_is_the_coordinator_only_while_it_is_seated_and_in_no_pane() {
        let dir = tempfile::tempdir().unwrap();
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            }
        };
        let chat = env(&[("T3CODE_THREAD_ID", "mcp:chat")]);
        let said = |var| coordinator_chat(dir.path(), var);
        assert_eq!(said(chat), None, "no file");

        let write = |state: &str, thread: &str| {
            let seat = serde_json::json!({"version": 1, "attempt": "a", "state": state,
                "session": "s", "program": "claude", "url": "http://127.0.0.1:1",
                "token_file": "/none", "thread": thread});
            std::fs::write(path(dir.path()), seat.to_string()).unwrap();
        };
        write("seated", "mcp:chat");
        assert_eq!(said(chat).unwrap().session, "s");
        for other in [
            env(&[("T3CODE_THREAD_ID", "mcp:of-a-person")]),
            env(&[]),
            // herdr, tmux or Orca started from the chat hands its id on.
            env(&[("T3CODE_THREAD_ID", "mcp:chat"), ("HERDR_PANE_ID", "w:1")]),
            env(&[("T3CODE_THREAD_ID", "mcp:chat"), ("TMUX_PANE", "%1")]),
            env(&[("T3CODE_THREAD_ID", "mcp:chat"), ("ORCA_PANE_KEY", "k")]),
        ] {
            assert_eq!(said(other), None);
        }
        // Being moved back: the coordinator that takes over is the only one.
        write("returning", "mcp:chat");
        assert_eq!(said(chat), None);
    }
}
