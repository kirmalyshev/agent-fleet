//! Records and screens as Claude Code 2.1.358 writes them (#2409), and processes of this test
//! in place of its own.

use super::unproved;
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
            marks: BTreeMap::new(),
        }
    }

    fn answer(&self, pane: bool) -> Answer {
        let records = self.records().unwrap();
        judge(&self.held(1000), pane, &records, |_| true, |_| false)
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

/// A session born from a tell typed into the program's list (#2617), or a person's own, which
/// carries this pane's name.
#[test]
fn a_stranger_under_the_pane_s_name_is_still_there_and_not_to_be_ended() {
    let f = Folder::new();
    f.session(1003, PERSON, "bg", "idle");
    f.roster(&[(PERSON, 1003, "fleet", String::new())]);
    let held = f.held(1000);
    let answer = judge(&held, false, &f.records().unwrap(), |_| true, |_| true);
    let Answer::Still { elsewhere, .. } = answer else {
        panic!("{answer:?}");
    };
    assert!(elsewhere[0].stranger);
    let why = may_end(&elsewhere, &[], SystemTime::now()).unwrap_err();
    assert!(why.to_string().contains("claude stop 7503a6f0"), "{why}");
}

/// `claude stop` takes no session without a job (a plain `claude` from the pane's shell).
#[test]
fn a_stranger_without_a_job_is_named_by_its_process() {
    let f = Folder::new();
    f.session(1003, PERSON, "interactive", "idle");
    let held = f.held(1000);
    let answer = judge(&held, false, &f.records().unwrap(), |_| true, |_| true);
    let Answer::Still { elsewhere, .. } = answer else {
        panic!("{answer:?}");
    };
    let why = may_end(&elsewhere, &[], SystemTime::now()).unwrap_err();
    let why = why.to_string();
    assert!(why.contains("process 1003"), "{why}");
    assert!(!why.contains("claude stop 7503"), "{why}");
}

/// A spare worker that waits for work is no conversation; one that took work stays `spare`.
#[test]
fn a_spare_worker_is_no_session() {
    let f = Folder::new();
    f.session(1004, B, "bg", "idle");
    f.roster(&[(B, 1004, "spare", String::new())]);
    assert_eq!(f.records().unwrap().live, Vec::new());
    f.job(B, None, "none");
    // An entry that is gone by the time it is looked at, as after `claude rm`.
    std::os::unix::fs::symlink("gone", f.0.path().join("jobs/removed")).unwrap();
    let live = f.records().unwrap().live;
    assert_eq!(live.len(), 1, "a session born in the list: {live:?}");
    assert_eq!(live[0].job.as_deref(), Some("a01fda05"));
    // What cannot be told is not "waiting": the job's folder is a file here.
    // lint-allow(proof): a folder in the temp dir this test made.
    std::fs::remove_dir_all(f.0.path().join("jobs/a01fda05")).unwrap();
    std::fs::write(f.0.path().join("jobs/a01fda05"), "").unwrap();
    assert!(f.records().is_err());
    assert!(matches!(ask(&f.held(1000), true), Answer::Unknown(_)));
}

#[test]
fn a_name_is_the_pane_of_the_same_server_or_the_agent() {
    let of = |vars: &[(&str, &str)]| {
        marks(|k| {
            let found = vars.iter().find(|(name, _)| *name == k);
            found.map(|(_, v)| v.to_string())
        })
    };
    let pane = of(&[
        ("HERDR_PANE_ID", "w1:p1"),
        ("HERDR_SOCKET_PATH", "/c/h.sock"),
    ]);
    assert!(same_name(&pane, &pane));
    let elsewhere = of(&[
        ("HERDR_PANE_ID", "w1:p1"),
        ("HERDR_SOCKET_PATH", "/c/sessions/web/herdr.sock"),
    ]);
    assert!(!same_name(&pane, &elsewhere));
    assert!(!same_name(&pane, &of(&[("HERDR_PANE_ID", "w1:p2")])));
    let tmux = of(&[("TMUX_PANE", "%1"), ("TMUX", "/s,1,0")]);
    assert!(same_name(
        &tmux,
        &of(&[("TMUX_PANE", "%1"), ("TMUX", "/s,9,2")])
    ));
    assert!(!same_name(
        &tmux,
        &of(&[("TMUX_PANE", "%1"), ("TMUX", "/o,1,0")])
    ));
    let agent = of(&[("AGENT_FLEET_AGENT", "agent:h/s/coordinator")]);
    assert!(same_name(&agent, &agent));
    assert!(!same_name(&of(&[]), &of(&[])), "no mark is no name");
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
    // Claude Code keeps files of its own beside the jobs' folders.
    f.write("jobs/pins.json", json!([]));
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

/// An update may have removed the old process's executable.
#[tokio::test]
async fn end_says_why_stop_could_not_be_started() {
    let (f, _worker) = moved(S, "none", "idle");
    std::fs::remove_file(f.0.path().join("claude")).unwrap();
    let why = end(&f.held(1)).await.unwrap_err().to_string();
    assert!(
        why.contains("did not end: `stop` could not be started"),
        "{why}"
    );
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
    // Re-parented like a shell whose session was moved: found by what it carries.
    let pid = adopted(&f, &[("CLAUDE_CODE_SESSION_ID", own.as_ref())]);
    // macOS may hide the environment of a system program: then there is nothing to see here.
    if platform::environ(pid).is_none() {
        return;
    }
    let mut held = f.held(1);
    held.session = own.into();
    let why = end(&held).await.unwrap_err().to_string();
    assert!(why.contains(&format!("pid {pid}")), "{why}");
    assert_eq!(asked(&f), "");
}

/// A process with `env` that is nobody's child here any more. It ends by itself: when the
/// test's folder goes, and after about 15 s in any case.
fn adopted(f: &Folder, env: &[(&str, &std::ffi::OsStr)]) -> u32 {
    let pid_file = f.0.path().join("shell.pid");
    let started = Command::new("sh")
        .args([
            "-c",
            ": >\"$0\"; sh -c 'n=0; while [ -e \"$0\" ] && [ $n -lt 75 ]; do sleep 0.2; n=$((n+1)); done' \"$0\" \
             >/dev/null 2>&1 & echo $! >\"$0\"",
        ])
        .arg(&pid_file)
        .envs(env.iter().copied())
        .status()
        .unwrap();
    assert!(started.success());
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    pid.trim().parse().unwrap()
}

/// `rotate`'s finishing process carries the session it ends.
#[test]
fn what_this_process_started_is_no_shell_of_the_session() {
    let id = "c11cbe11-0000-4000-8000-000000000002";
    let child = Stand::new(Some(("CLAUDE_CODE_SESSION_ID", id)));
    let claude = program::Program::of("claude").unwrap();
    let d = claude.detaching.as_ref().unwrap();
    let found = shells(d, &HashSet::from([id.to_string()]), &HashSet::new());
    assert_eq!(found, Vec::new(), "{}", child.0.id());
}

#[test]
fn a_command_gets_the_old_process_s_folder_or_none() {
    let f = Folder::new();
    let claude = program::Program::of("claude").unwrap();
    let d = claude.detaching.as_ref().unwrap();
    let mut held = f.held(1);
    let envs = |c: tokio::process::Command| -> Vec<(String, Option<String>)> {
        let text = |s: &std::ffi::OsStr| s.to_string_lossy().into_owned();
        let all = c.as_std().get_envs();
        all.map(|(k, v)| (text(k), v.map(text))).collect()
    };
    let set = f.0.path().display().to_string();
    let var = "CLAUDE_CONFIG_DIR".to_string();
    assert_eq!(
        envs(command(&held, d, "stop", "j")),
        [(var.clone(), Some(set))]
    );
    held.folder_set = None;
    assert_eq!(envs(command(&held, d, "stop", "j")), [(var, None)]);
}

/// A quiet shell goes with `rm`, and is named; `stop` alone may leave it.
#[tokio::test]
async fn end_names_the_quiet_shells() {
    for (isolation, said) in [("none", "ended with it"), ("worktree", "may run on")] {
        let own = format!("c11cbe11-0000-4000-8000-{isolation:0>12}");
        let (f, _worker) = moved(&own, isolation, "idle");
        let notes = f.0.path().join("s/notes");
        std::fs::create_dir_all(f.0.path().join("s/tasks")).unwrap();
        let output = std::fs::File::create(f.0.path().join("s/tasks/a.output")).unwrap();
        let long_ago = SystemTime::now() - SHELL_QUIET * 2;
        output.set_modified(long_ago).unwrap();
        let env: [(&str, &std::ffi::OsStr); 2] = [
            ("CLAUDE_CODE_SESSION_ID", own.as_ref()),
            ("CLAUDE_CODE_CHILD_NOTES_DIR", notes.as_ref()),
        ];
        let pid = adopted(&f, &env);
        if platform::environ(pid).is_none() {
            return;
        }
        let claude = program::Program::of("claude").unwrap();
        let d = claude.detaching.as_ref().unwrap();
        let mut found = shells(d, &HashSet::from([own.clone()]), &HashSet::new());
        // A process started now is young: as `end` would see it ten minutes on.
        found[0].started = Some(long_ago.into());
        assert!(!found[0].works(SystemTime::now()), "{found:?}");
        let note = shells_note(&found, isolation == "none").unwrap();
        assert!(
            note.contains(said) && note.contains(&format!("pid {pid}")),
            "{note}"
        );
    }
}

/// (a) ended, (b) in its own pane and nowhere else, (c) running outside it: what the gates of a
/// start get from the list of unproved ends.
#[test]
fn the_list_of_unproved_ends_refuses_only_what_may_run_outside_its_pane() {
    let data = tempfile::tempdir().unwrap();
    let (data, f) = (data.path(), Folder::new());
    // Ended, as after a restart of the computer: the pid is another process's or nobody's.
    unproved::add(data, &f.held(1000)).unwrap();
    assert_eq!(unproved::refusal(data), None);
    assert!(!unproved::path(data).exists(), "the entry is taken off");

    // In its own pane: the gate says nothing and leaves the note, whoever gave up on ending it.
    let mut sits = f.held(std::process::id());
    sits.started = crate::platform::started_exact(sits.pid).unwrap();
    unproved::add(data, &sits).unwrap();
    assert_eq!(unproved::refusal(data), None);
    assert!(unproved::path(data).exists(), "the gate leaves the entry");

    // Then "Move to background" in the dialog that was left up: the same note refuses.
    let mut moved = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    f.session(moved.id(), A, "bg", "idle");
    f.roster(&[(A, moved.id(), "slash", transcript(S))]);
    f.job(A, Some(S), "none");
    let why = unproved::refusal(data).unwrap();
    assert!(why.contains("`claude stop b7dcd047`"), "{why}");
    moved.kill().unwrap();
    moved.wait().unwrap();
    std::fs::remove_file(f.0.path().join(format!("sessions/{}.json", moved.id()))).unwrap();
    std::fs::remove_file(f.0.path().join("daemon/roster.json")).unwrap();
    assert_eq!(unproved::refusal(data), None);
    unproved::forget(data).unwrap();

    // Moved to the background, and a second end that is proved: the first is not overwritten.
    f.session(std::process::id(), A, "bg", "idle");
    f.roster(&[(A, std::process::id(), "slash", transcript(S))]);
    f.job(A, Some(S), "none");
    unproved::add(data, &f.held(1000)).unwrap();
    let mut other = f.held(1001);
    other.session = PERSON.into();
    unproved::add(data, &other).unwrap();
    let why = unproved::refusal(data).unwrap();
    assert!(why.contains("`claude stop b7dcd047`"), "{why}");
    assert!(why.contains("look first with"), "{why}");
    assert!(why.contains(unproved::FORGET), "{why}");
    // `claude stop` was done: the next look takes it off, and no file is deleted by hand.
    std::fs::remove_file(
        f.0.path()
            .join(format!("sessions/{}.json", std::process::id())),
    )
    .unwrap();
    std::fs::remove_file(f.0.path().join("daemon/roster.json")).unwrap();
    assert_eq!(unproved::refusal(data), None);
}

#[test]
fn a_list_that_cannot_be_read_refuses_is_not_written_over_and_a_person_takes_it_off() {
    let data = tempfile::tempdir().unwrap();
    let (data, f) = (data.path(), Folder::new());
    std::fs::write(unproved::path(data), "{").unwrap();
    let why = unproved::refusal(data).unwrap();
    assert!(why.contains("unproved-coordinators.json"), "{why}");
    assert!(unproved::add(data, &f.held(1000)).is_err());
    assert_eq!(std::fs::read_to_string(unproved::path(data)).unwrap(), "{");
    assert_eq!(unproved::forget(data).unwrap(), 1);
    assert_eq!(unproved::refusal(data), None);
}

#[test]
fn a_rotation_passes_only_a_note_of_its_own_session_and_what_that_was_moved_to() {
    let data = tempfile::tempdir().unwrap();
    let (data, f) = (data.path(), Folder::new());
    let mut moved = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    f.session(moved.id(), A, "bg", "idle");
    f.roster(&[(A, moved.id(), "slash", transcript(S))]);
    f.job(A, Some(S), "none");
    unproved::add(data, &f.held(1000)).unwrap();
    // The pane holds the noted session, or the one it was moved to.
    for session in [S, A] {
        let mut ours = f.held(1001);
        ours.session = session.into();
        assert_eq!(
            unproved::refusal_beside(data, Some(&ours)),
            None,
            "{session}"
        );
    }
    let mut ours = f.held(1001);
    ours.session = PERSON.into();
    assert!(unproved::refusal_beside(data, Some(&ours)).is_some());
    assert!(unproved::refusal_beside(data, None).is_some());
    moved.kill().unwrap();
    moved.wait().unwrap();
}

/// A look notes what the pane holds. After a left arrow the same process holds a new
/// conversation: the note of the one that runs on stays.
#[test]
fn a_look_replaces_a_note_only_where_its_session_runs_nowhere_else() {
    let data = tempfile::tempdir().unwrap();
    let (data, f) = (data.path(), Folder::new());
    let mut held = f.held(std::process::id());
    held.started = crate::platform::started_exact(held.pid).unwrap();
    let later = || std::time::Instant::now() + std::time::Duration::from_secs(60);
    let noted = || {
        let text = std::fs::read_to_string(unproved::path(data)).unwrap();
        [S, PERSON].map(|s| text.contains(s))
    };
    let past = std::time::Instant::now() - std::time::Duration::from_secs(1);
    assert!(unproved::seen(data, Some(&held), past).is_err());
    assert!(!unproved::path(data).exists(), "a late look wrote");
    unproved::seen(data, Some(&held), later()).unwrap();
    assert_eq!(noted(), [true, false]);
    // `/clear`: the old conversation runs nowhere.
    let mut new = held.clone();
    new.session = PERSON.into();
    unproved::seen(data, Some(&new), later()).unwrap();
    assert_eq!(noted(), [false, true]);
    // `←`: the old one goes on in the background, a new one begins in the pane.
    unproved::forget(data).unwrap();
    unproved::seen(data, Some(&held), later()).unwrap();
    let mut moved = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    f.session(moved.id(), A, "bg", "idle");
    f.roster(&[(A, moved.id(), "slash", transcript(S))]);
    f.job(A, Some(S), "none");
    unproved::seen(data, Some(&new), later()).unwrap();
    assert_eq!(noted(), [true, true]);
    assert!(
        unproved::refusal(data)
            .unwrap()
            .contains("claude stop b7dcd047")
    );
    // A look that finds no session changes nothing that still runs.
    unproved::seen(data, None, later()).unwrap();
    assert!(unproved::refusal(data).is_some());
    moved.kill().unwrap();
    moved.wait().unwrap();
}

/// A program the coordinator runs carries its marks and writes as it: the refusal says that, not
/// that the coordinator's conversation runs on.
#[test]
fn a_program_the_coordinator_started_is_named_as_that() {
    let data = tempfile::tempdir().unwrap();
    let (data, f) = (data.path(), Folder::new());
    let name = "agent:t/probe/coordinator";
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .env("AGENT_FLEET_AGENT", name)
        .spawn()
        .unwrap();
    // A spawn returns before the child's environment can be read: it reads empty for a moment,
    // and a real session writes its record long after that.
    let marked = || {
        let env = crate::platform::environ(child.id()).unwrap_or_default();
        env.windows(name.len()).any(|w| w == name.as_bytes())
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !marked() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(marked(), "the child's environment never showed its mark");
    f.session(child.id(), PERSON, "interactive", "idle");
    let mut held = f.held(1000);
    held.marks.insert("AGENT_FLEET_AGENT".into(), name.into());
    unproved::add(data, &held).unwrap();

    let why = unproved::refusal(data).unwrap();

    assert!(
        why.contains("a program the earlier coordinator started still runs"),
        "{why}"
    );
    child.kill().unwrap();
    child.wait().unwrap();
}

/// An older build reads the list as sessions alone, and takes every one as the strict kind.
#[test]
fn a_note_only_seen_at_work_is_still_read_by_an_older_build() {
    #[derive(serde::Deserialize)]
    struct Old {
        sessions: Vec<Held>,
    }
    let data = tempfile::tempdir().unwrap();
    let (data, f) = (data.path(), Folder::new());
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    unproved::seen(data, Some(&f.held(1000)), until).unwrap();

    let text = std::fs::read_to_string(unproved::path(data)).unwrap();

    assert!(text.contains(r#""seen":true"#), "{text}");
    assert_eq!(
        serde_json::from_str::<Old>(&text).unwrap().sessions.len(),
        1
    );
}
