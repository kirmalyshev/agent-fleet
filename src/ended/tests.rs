//! Records and screens as Claude Code 2.1.358 writes them (#2409), and processes of this test
//! in place of its own.

use super::*;
use serde_json::Value;
use std::process::{Child, Command};

const S: &str = "09b7b907-ad5f-48ee-b608-fda335ae8dca";
const A: &str = "b7dcd047-df20-4cf6-ac95-e3e0b2fccd70";
const B: &str = "a01fda05-5722-46f6-8c54-1ccbd6604475";
const PERSON: &str = "7503a6f0-a0b9-4ee5-8094-4abebbd6abe2";

struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Self {
        Folder(tempfile::tempdir().unwrap())
    }

    fn write(&self, at: &str, value: Value) {
        let file = self.0.path().join(at);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, value.to_string()).unwrap();
    }

    fn session(&self, pid: u32, session: &str, kind: &str, status: &str) {
        let now = Utc::now().timestamp_millis();
        let mut record = json!({ "pid": pid, "sessionId": session, "cwd": "/w", "startedAt": now,
            "kind": kind, "status": status, "name": "w" });
        if kind == "bg" {
            record["jobId"] = json!(&session[..8]);
        }
        self.write(&format!("sessions/{pid}.json"), record);
    }

    /// The daemon's workers: `(session, pid, source, launched from)`.
    fn roster(&self, workers: &[(&str, u32, &str, String)]) {
        let now = Utc::now().timestamp_millis();
        let workers: serde_json::Map<String, Value> = workers
            .iter()
            .map(|(session, pid, source, from)| {
                let worker = json!({ "sessionId": session, "replPid": pid, "startedAt": now,
                    "dispatch": { "source": source, "launch": { "sessionId": from, "fork": true } } });
                (session[..8].to_string(), worker)
            })
            .collect();
        self.write(
            "daemon/roster.json",
            json!({ "proto": 1, "workers": workers }),
        );
    }

    fn job(&self, session: &str, moved_from: Option<&str>, isolation: &str) {
        let mut state =
            json!({ "state": "working", "sessionId": session, "bgIsolation": isolation });
        if let Some(from) = moved_from {
            state["movedFromSessionId"] = json!(from);
        }
        self.write(&format!("jobs/{}/state.json", &session[..8]), state);
    }

    fn records(&self) -> Result<Records> {
        let claude = program::Program::of("claude").unwrap();
        (claude.detaching.as_ref().unwrap().records)(self.0.path())
    }

    fn held(&self, pid: u32) -> Held {
        Held {
            kind: "claude".into(),
            pid,
            started: Utc::now(),
            session: S.into(),
            folder: self.0.path().into(),
            folder_set: Some(self.0.path().display().to_string()),
            program: self.0.path().join("claude"),
            sees_shells: true,
        }
    }

    fn answer(&self, pane: bool) -> Answer {
        judge(&self.held(1000), pane, &self.records().unwrap(), |_| true)
    }

    /// Who holds the conversation outside the pane: `(job, moved, at rest)`.
    fn elsewhere(&self) -> Vec<(String, bool, bool)> {
        match self.answer(false) {
            Answer::Still { elsewhere, .. } => elsewhere
                .iter()
                .map(|o| (o.name().to_string(), o.moved, o.live.at_rest))
                .collect(),
            _ => Vec::new(),
        }
    }
}

fn transcript(session: &str) -> String {
    format!("/h/.claude/projects/-w/{session}.jsonl")
}

/// The dialog's "Move to background": the pane is at its shell, the session goes on.
#[test]
fn a_session_moved_to_the_background_is_still_there() {
    let f = Folder::new();
    f.session(1001, A, "bg", "shell");
    f.roster(&[(A, 1001, "slash", transcript(S))]);
    f.job(A, Some(S), "none");
    assert_eq!(f.elsewhere(), [("b7dcd047".to_string(), true, true)]);
}

/// The pane only views it, and its own record still names the old id.
#[test]
fn a_pane_that_views_the_moved_session_is_told_apart() {
    let f = Folder::new();
    f.session(1000, S, "interactive", "idle");
    f.session(1001, A, "bg", "idle");
    f.roster(&[(A, 1001, "slash", transcript(S))]);
    f.job(A, Some(S), "none");
    assert_eq!(f.elsewhere(), [("b7dcd047".to_string(), true, true)]);
}

/// A move mid-turn leaves no `movedFromSessionId`: the daemon's list still names the old one.
#[test]
fn a_move_mid_turn_is_followed_and_is_not_at_rest() {
    let f = Folder::new();
    f.session(1001, A, "bg", "busy");
    f.roster(&[(A, 1001, "slash", transcript(S))]);
    f.job(A, None, "none");
    assert_eq!(f.elsewhere(), [("b7dcd047".to_string(), true, false)]);
}

#[test]
fn a_chain_of_moves_is_followed_past_a_stopped_one() {
    let f = Folder::new();
    f.session(1002, B, "bg", "idle");
    f.roster(&[(B, 1002, "slash", transcript(A))]);
    f.job(A, Some(S), "none");
    f.job(B, None, "none");
    assert_eq!(f.elsewhere(), [("a01fda05".to_string(), true, true)]);
}

/// A copy a person started, or `/fork`, in the same folder under the same name.
#[test]
fn a_copy_that_was_not_moved_is_left_alone() {
    let f = Folder::new();
    f.session(1003, PERSON, "bg", "idle");
    f.roster(&[(PERSON, 1003, "shell", S.to_string())]);
    f.job(PERSON, None, "none");
    assert_eq!(f.answer(false), Answer::Ended);
    f.roster(&[(PERSON, 1003, "slash", "/j/parent-transcript.jsonl".into())]);
    assert_eq!(f.answer(false), Answer::Ended);
}

/// `--resume S --bg` after the old one ended: a person holds the session itself.
#[test]
fn a_person_in_the_session_itself_is_still_there_and_not_to_be_ended() {
    let f = Folder::new();
    f.session(1003, S, "bg", "idle");
    f.roster(&[(S, 1003, "shell", S.to_string())]);
    let Answer::Still { elsewhere, .. } = f.answer(false) else {
        panic!("{:?}", f.answer(false));
    };
    let refused = may_end(&elsewhere, &[], SystemTime::now()).unwrap_err();
    assert!(
        refused.to_string().contains("not the fleet's to end"),
        "{refused}"
    );
}

#[test]
fn the_pane_s_own_process_counts_until_it_is_gone() {
    let f = Folder::new();
    f.session(1000, S, "interactive", "idle");
    assert_eq!(
        f.answer(true),
        Answer::Still {
            pane: true,
            elsewhere: Vec::new()
        }
    );
    assert_eq!(f.answer(false), Answer::Ended);
}

#[test]
fn a_record_that_cannot_be_read_is_not_known_and_a_missing_one_is_none() {
    let f = Folder::new();
    assert_eq!(f.records().unwrap(), Records::default());
    f.session(1001, A, "bg", "idle");
    let why = f.records().unwrap_err().to_string();
    assert!(why.contains("is not there, and a session runs"), "{why}");
    f.roster(&[]);
    assert!(f.records().is_ok());
    std::fs::write(f.0.path().join("daemon/roster.json"), "{half").unwrap();
    assert!(f.records().is_err());
    f.write(
        "daemon/roster.json",
        json!({ "workers": { "x": { "sessionId": A } } }),
    );
    assert!(f.records().is_err(), "a worker with no source");
    assert!(matches!(ask(&f.held(1000), true), Answer::Unknown(_)));
}

#[test]
fn a_shell_works_while_young_or_writing_or_unreadable() {
    let now = SystemTime::now();
    let ago = |min: u64| now - Duration::from_secs(min * 60);
    let shell = |started: Option<u64>, wrote: Option<u64>| Shell {
        pid: 7,
        started: started.map(|m| ago(m).into()),
        wrote: wrote.map(ago),
        what: "sleep 3000".into(),
    };
    assert!(!shell(Some(11), Some(11)).works(now));
    for busy in [
        shell(Some(9), Some(11)),
        shell(Some(11), Some(9)),
        shell(None, Some(11)),
        shell(Some(11), None),
    ] {
        assert!(busy.works(now), "{busy:?}");
        let why = may_end(&[], &[busy], now).unwrap_err().to_string();
        assert!(why.contains("pid 7 (sleep 3000)"), "{why}");
    }
}

/// A process of this test, in place of one of the program's.
struct Stand(Child);

impl Stand {
    fn new(env: Option<(&str, &str)>) -> Self {
        let mut c = Command::new("sleep");
        c.arg("60").envs(env);
        Stand(c.spawn().unwrap())
    }
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A moved session and a program whose `stop` takes its records, noting what it was asked.
fn moved(from: &str, isolation: &str, status: &str) -> (Folder, Stand) {
    use std::os::unix::fs::PermissionsExt;
    let f = Folder::new();
    let worker = Stand::new(None);
    let pid = worker.0.id();
    f.session(pid, A, "bg", status);
    f.roster(&[(A, pid, "slash", transcript(from))]);
    f.job(A, Some(from), isolation);
    let program = f.0.path().join("claude");
    let script = format!(
        "#!/bin/sh\necho \"$1 $2\" >>\"$CLAUDE_CONFIG_DIR/asked\"\n\
         rm -f \"$CLAUDE_CONFIG_DIR/sessions/{pid}.json\" \"$CLAUDE_CONFIG_DIR/daemon/roster.json\"\n"
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    (f, worker)
}

fn asked(f: &Folder) -> String {
    std::fs::read_to_string(f.0.path().join("asked")).unwrap_or_default()
}

#[tokio::test]
async fn end_stops_and_removes_a_session_moved_to_the_background() {
    let (f, _worker) = moved(S, "none", "idle");
    assert_eq!(end(&f.held(1)).await.unwrap(), Vec::<String>::new());
    assert_eq!(asked(&f), "stop b7dcd047\nrm b7dcd047\n");
}

/// `rm` would delete its worktree.
#[tokio::test]
async fn end_only_stops_a_session_that_may_have_a_worktree() {
    let (f, _worker) = moved(S, "worktree", "idle");
    let left = end(&f.held(1)).await.unwrap();
    assert_eq!(left, ["session b7dcd047 is stopped and stays listed"]);
    assert_eq!(asked(&f), "stop b7dcd047\n");
}

#[tokio::test]
async fn end_leaves_a_session_in_a_turn() {
    let (f, _worker) = moved(S, "none", "busy");
    let why = end(&f.held(1)).await.unwrap_err().to_string();
    assert!(why.contains("is in a turn"), "{why}");
    assert_eq!(asked(&f), "");
}

#[tokio::test]
async fn end_leaves_a_session_whose_shell_just_started() {
    let own = "c11cbe11-0000-4000-8000-000000000001";
    let (f, _worker) = moved(own, "none", "idle");
    // Its parent is not the session's: it is found by what it carries.
    let shell = Stand::new(Some(("CLAUDE_CODE_SESSION_ID", own)));
    // macOS may hide the environment of a system program: then there is nothing to see here.
    if platform::environ(shell.0.id()).is_none() {
        return;
    }
    let mut held = f.held(1);
    held.session = own.into();
    let why = end(&held).await.unwrap_err().to_string();
    assert!(why.contains(&format!("pid {}", shell.0.id())), "{why}");
    assert_eq!(asked(&f), "");
}

#[test]
fn the_list_of_sessions_is_known_by_its_own_lines() {
    let list = "  Your session moved to the background · enter to open · esc to return\n\
                \n❯ ✻ hello         ok, done.\n\
                ────────────────\n\
                ❯ describe a task for a new session\n\
                ────────────────\n\
                \x20 ⏵⏵ auto mode · enter to return · space to reply · ctrl+x to remove · ? for shortcuts\n";
    assert!(shows_list(list));
    assert!(shows_list(&list.replace(
        "⏵⏵ auto mode · enter to return · space to reply · ctrl+x to remove",
        "session still running · ctrl+x to stop · enter to return"
    )));
    let session =
        "● ok, done.\n────\n❯ \n────\n  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents\n";
    assert!(!shows_list(session));
    assert!(!shows_list(&format!(
        "{list}a line quoted above\n{session}"
    )));
}
