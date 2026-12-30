use super::*;
use crate::event::{
    Actor, ActorKind, AgentUp, AgentUsage, Envelope, TaskAssigned, TaskStateChanged,
};

const A: &str = "agent:h/s/a";

/// `(task, agent, output, gaps)` of a report.
type Row = (Option<String>, String, Option<u64>, Vec<TokenGap>);

fn at(t: &str) -> DateTime<Utc> {
    format!("2026-12-24T{t}Z").parse().unwrap()
}

struct Fx {
    _dir: tempfile::TempDir,
    projects: PathBuf,
    data: PathBuf,
    log: Store,
    ledger: Ledger,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let data = dir.path().join("data");
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let ledger = Ledger::open(&data).unwrap();
        Self {
            _dir: dir,
            projects,
            data,
            log: Store::memory().unwrap(),
            ledger,
        }
    }

    fn event(&mut self, t: &str, task: Option<&str>, body: Known) {
        let actor = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.ts = at(t);
        let e = match task {
            Some(task) => e.task(task),
            None => e,
        };
        self.log.append(&e.into_event()).unwrap();
    }

    fn session(&mut self, agent: &str, session: &str) {
        let usage = serde_json::json!({ "agent": agent, "context_session": session });
        let usage: AgentUsage = serde_json::from_value(usage).unwrap();
        self.event("00:00:00", None, Known::AgentUsage(usage));
    }

    fn assign(&mut self, t: &str, task: &str, agent: &str) {
        let a: TaskAssigned =
            serde_json::from_value(serde_json::json!({ "agent": agent })).unwrap();
        self.event(t, Some(task), Known::TaskAssigned(a));
    }

    fn done(&mut self, t: &str, task: &str) {
        let s: TaskStateChanged =
            serde_json::from_value(serde_json::json!({ "state": "completed" })).unwrap();
        self.event(t, Some(task), Known::TaskState(s));
    }

    fn write(&self, file: &str, lines: &[String]) {
        let path = self.projects.join("p").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        for l in lines {
            text.push_str(l);
            text.push('\n');
        }
        std::fs::write(path, text).unwrap();
    }

    /// Follows, reads and takes what is due at `t`, as sent.
    fn pass(&mut self, t: &str) -> Vec<Row> {
        self.ledger.follow(&self.log, "h").unwrap();
        self.ledger
            .read(std::slice::from_ref(&self.projects), at(t), u64::MAX)
            .unwrap();
        self.report(t)
    }

    fn report(&mut self, t: &str) -> Vec<Row> {
        let state = State::default();
        let due = self.ledger.due(&state, "h", at(t), 100).unwrap();
        due.iter()
            .map(|r| {
                self.ledger.sent(r, at(t)).unwrap();
                let out = r
                    .used
                    .models
                    .iter()
                    .filter_map(|m| m.output)
                    .reduce(|a, b| a + b);
                (
                    r.task.clone(),
                    r.used.agent.clone(),
                    out,
                    r.used.gaps.clone(),
                )
            })
            .collect()
    }
}

fn answer(id: &str, t: &str, output: u64) -> String {
    serde_json::json!({
        "type": "assistant", "timestamp": format!("2026-12-24T{t}Z"), "effort": "high",
        "message": { "id": id, "model": "claude-x", "content": "private words",
            "usage": { "input_tokens": 1, "cache_creation_input_tokens": 2,
                "cache_read_input_tokens": 3, "output_tokens": output } },
    })
    .to_string()
}

fn row(task: &str, output: u64) -> Row {
    (
        (!task.is_empty()).then(|| task.into()),
        A.into(),
        Some(output),
        vec![],
    )
}

#[test]
fn an_answer_counts_once_whatever_line_or_file_repeats_it() {
    let mut f = Fx::new();
    f.session(A, "s1");
    f.session("agent:h/s/b", "s2");
    f.write(
        "s1.jsonl",
        &[answer("m1", "10:00:00", 1), answer("m1", "10:00:00", 5)],
    );
    assert_eq!(f.pass("11:00:00"), [row("", 5)]);
    // A resumed session's file holds a copy, read in a later pass: still the first session's.
    f.write("s2.jsonl", &[answer("m1", "10:00:00", 5)]);
    f.write("s1.jsonl", &[answer("m1", "10:00:00", 5)]);
    assert_eq!(f.pass("13:00:00"), []);
    // A subagent's file is its session's.
    f.write("s1/subagents/agent-1.jsonl", &[answer("m2", "10:01:00", 7)]);
    // A saved tool result is no transcript.
    f.write("s1/tool-results/x.jsonl", &[answer("m3", "10:01:00", 100)]);
    assert_eq!(f.pass("15:00:00"), [row("", 12)]);
}

#[test]
fn a_report_carries_counts_and_names_and_no_words() {
    let mut f = Fx::new();
    f.session(A, "s1");
    f.write("s1.jsonl", &[answer("m1", "10:00:00", 4)]);
    f.ledger.follow(&f.log, "h").unwrap();
    f.ledger
        .read(std::slice::from_ref(&f.projects), at("11:00:00"), u64::MAX)
        .unwrap();
    let due = f
        .ledger
        .due(&State::default(), "h", at("11:00:00"), 9)
        .unwrap();
    let m = &due[0].used.models[0];
    assert_eq!(
        (
            m.model.as_str(),
            m.effort.as_deref(),
            m.input,
            m.cache_write,
            m.cache_read
        ),
        ("claude-x", Some("high"), Some(1), Some(2), Some(3))
    );
    assert!(!format!("{due:?}").contains("private"));
    assert_eq!(label(&serde_json::json!("two words")), None);
}

#[test]
fn an_answer_goes_to_the_task_held_then_and_the_last_one_keeps_the_tail() {
    let mut f = Fx::new();
    f.session(A, "s1");
    f.assign("09:00:00", "task:p/1", A);
    f.done("10:30:00", "task:p/1");
    f.assign("12:00:00", "task:p/2", A);
    f.write(
        "s1.jsonl",
        &[
            answer("before", "08:00:00", 1),
            answer("held", "10:00:00", 2),
            answer("after", "11:00:00", 4),
            answer("next", "12:30:00", 8),
        ],
    );
    let mut got = f.pass("14:00:00");
    got.sort();
    assert_eq!(got, [row("", 1), row("task:p/1", 6), row("task:p/2", 8)]);
}

#[test]
fn a_running_agent_is_reported_hourly_and_at_once_when_it_moves_on() {
    let mut f = Fx::new();
    let up = serde_json::json!({ "agent": A, "host": "h", "kind": "claude", "state": "working" });
    let up: AgentUp = serde_json::from_value(up).unwrap();
    f.session(A, "s1");
    f.assign("09:00:00", "task:p/1", A);
    f.write("s1.jsonl", &[answer("m1", "09:10:00", 1)]);
    f.ledger.follow(&f.log, "h").unwrap();
    let mut state = State::default();
    let actor = Actor {
        kind: ActorKind::Host,
        id: "host:h".into(),
    };
    state.apply(&Envelope::new(actor, "p", Known::AgentUp(up)).into_event());
    let due = |f: &mut Fx, t: &str| {
        f.ledger.follow(&f.log, "h").unwrap();
        f.ledger
            .read(std::slice::from_ref(&f.projects), at(t), u64::MAX)
            .unwrap();
        let due = f.ledger.due(&state, "h", at(t), 100).unwrap();
        for r in &due {
            f.ledger.sent(r, at(t)).unwrap();
        }
        due.len()
    };
    assert_eq!(due(&mut f, "09:20:00"), 1);
    f.write("s1.jsonl", &[answer("m2", "09:30:00", 1)]);
    assert_eq!(due(&mut f, "09:40:00"), 0, "within the hour");
    f.assign("09:50:00", "task:p/2", A);
    f.done("09:50:00", "task:p/1");
    assert_eq!(due(&mut f, "09:55:00"), 1, "it moved to another task");
}

#[test]
fn a_folder_is_counted_before_it_is_removed_and_what_is_not_read_is_said() {
    let mut f = Fx::new();
    f.session(A, "s1");
    f.write("s1.jsonl", &[answer("m1", "10:00:00", 3)]);
    let folder = f.projects.join("p");
    count_within(&f.data, &folder, at("10:05:00"), Duration::from_secs(5));
    // lint-allow(proof): a test removes its own temp folder.
    std::fs::remove_dir_all(f.projects.join("p")).unwrap();
    assert_eq!(f.pass("11:00:00"), [row("", 3)]);

    // No time at all: the total says it is partial.
    f.write("s1.jsonl", &[answer("m2", "11:30:00", 3)]);
    count_within(&f.data, &folder, at("11:40:00"), Duration::ZERO);
    // lint-allow(proof): a test removes its own temp folder.
    std::fs::remove_dir_all(f.projects.join("p")).unwrap();
    let got = f.pass("13:00:00");
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].2, got[0].3.as_slice()),
        (Some(3), &[TokenGap::Unread][..])
    );
}

#[test]
fn a_program_that_tells_nothing_makes_its_task_partial() {
    let mut f = Fx::new();
    let up = serde_json::json!({ "agent": A, "host": "h", "kind": "devin", "state": "working" });
    let up: AgentUp = serde_json::from_value(up).unwrap();
    f.event("08:00:00", None, Known::AgentUp(up));
    f.assign("09:00:00", "task:p/1", A);
    assert_eq!(
        f.pass("11:00:00"),
        [(
            Some("task:p/1".into()),
            A.into(),
            None,
            vec![TokenGap::Program]
        )]
    );
}

#[test]
fn the_first_run_reads_slowly_and_each_byte_once() {
    let mut f = Fx::new();
    f.session(A, "s1");
    f.write(
        "s1.jsonl",
        &[answer("m1", "10:00:00", 1), answer("m2", "10:00:00", 2)],
    );
    let dirs = [f.projects.clone()];
    assert!(
        !f.ledger.read(&dirs, at("11:00:00"), 1).unwrap(),
        "one line a pass"
    );
    assert!(f.ledger.read(&dirs, at("11:00:00"), 1).unwrap());
    assert!(
        f.ledger.read(&dirs, at("11:00:00"), 1).unwrap(),
        "nothing left"
    );
    f.ledger.follow(&f.log, "h").unwrap();
    assert_eq!(f.report("11:00:00"), [row("", 3)]);
    // A line still being written waits for its end.
    let path = f.projects.join("p/s1.jsonl");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str(&answer("m3", "10:00:00", 4));
    std::fs::write(&path, &text).unwrap();
    assert_eq!(f.pass("13:00:00"), []);
    std::fs::write(&path, text + "\n").unwrap();
    assert_eq!(f.pass("13:00:00"), [row("", 7)]);
    // Another opening of the ledger goes on where this one stopped.
    f.ledger = Ledger::open(&f.data).unwrap();
    assert_eq!(f.pass("15:00:00"), []);
}

#[test]
fn a_session_the_log_never_named_is_its_trees_agents() {
    let mut f = Fx::new();
    let spawn = serde_json::json!({ "name": "a", "agent": A, "host": "h", "session": "s",
        "repo": "/r", "branch": "b", "profile": "p", "brief": "x", "why": "" });
    let spawn: crate::event::SpawnRequested = serde_json::from_value(spawn).unwrap();
    f.event("09:00:00", None, Known::SpawnRequested(Box::new(spawn)));
    let request = f.log.all().unwrap()[0].id.clone();
    let result = serde_json::json!({ "agent": A, "ok": true, "worktree": "p" });
    let result: crate::event::SpawnResult = serde_json::from_value(result).unwrap();
    let actor = Actor {
        kind: ActorKind::Host,
        id: "host:h".into(),
    };
    let e = Envelope::new(actor, "p", Known::SpawnResult(result)).re(request);
    f.log.append(&e.into_event()).unwrap();
    // Before the spawn, someone else's; after it, the agent's.
    f.write(
        "s1.jsonl",
        &[answer("m1", "08:00:00", 1), answer("m2", "10:00:00", 2)],
    );
    assert_eq!(f.pass("11:00:00"), [row("", 2)]);
}

#[test]
fn a_rename_is_applied_once_when_the_log_is_taken_from_the_start_again() {
    let mut f = Fx::new();
    let b = "agent:h/s/b";
    f.session(A, "s1");
    f.write("s1.jsonl", &[answer("m1", "09:00:00", 1)]);
    f.pass("09:10:00");
    let renamed = serde_json::json!({ "agent": b, "from": A, "pane": "p", "rule": "rename" });
    let renamed = serde_json::from_value(renamed).unwrap();
    f.event("09:20:00", None, Known::AgentRenamed(renamed));
    f.ledger.follow(&f.log, "h").unwrap();
    // The name is free, and a new agent takes it.
    f.session(A, "s2");
    f.write("s2.jsonl", &[answer("m2", "10:00:00", 2)]);
    f.pass("11:00:00");
    // A replaced replica knows nothing of the cursor.
    f.ledger.set_meta("cursor", "unknown").unwrap();
    f.ledger.follow(&f.log, "h").unwrap();
    let of = |agent: &str| -> i64 {
        let q = "SELECT COALESCE(SUM(output), 0) FROM answers WHERE agent = ?1";
        f.ledger.db.query_row(q, [agent], |r| r.get(0)).unwrap()
    };
    assert_eq!((of(A), of(b)), (2, 1));
}

fn gaps(f: &Fx) -> i64 {
    let q = "SELECT COUNT(*) FROM answers WHERE gap IS NOT NULL";
    f.ledger.db.query_row(q, [], |r| r.get(0)).unwrap()
}

#[test]
fn a_busy_ledger_is_no_unread_transcript_and_the_next_pass_reads_it() {
    let mut f = Fx::new();
    f.write("s1.jsonl", &[answer("m1", "10:00:00", 1)]);
    f.ledger.db.busy_timeout(Duration::from_millis(10)).unwrap();
    let other = Connection::open(f.data.join("tokens.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let dirs = [f.projects.clone()];
    assert!(f.ledger.read(&dirs, at("11:00:00"), u64::MAX).is_err());
    other.execute_batch("ROLLBACK").unwrap();
    assert!(f.ledger.read(&dirs, at("11:00:00"), u64::MAX).unwrap());
    assert_eq!(gaps(&f), 0);
}

/// sqlite's count of commits, from the database's header.
fn commits(f: &Fx) -> u32 {
    let header = std::fs::read(f.data.join("tokens.db")).unwrap();
    u32::from_be_bytes(header[24..28].try_into().unwrap())
}

/// #1760: the count before a delete waits for the disk once, not once a transcript.
#[test]
fn a_delete_counts_its_whole_folder_in_one_commit() {
    let f = Fx::new();
    for n in 0..20 {
        let id = format!("m{n}");
        f.write(&format!("s{n}.jsonl"), &[answer(&id, "10:00:00", 1)]);
    }
    // The tables are made by whoever opens the ledger first: not this count's commits.
    Ledger::open(&f.data).unwrap();
    let before = commits(&f);
    count_within(
        &f.data,
        &f.projects.join("p"),
        at("10:05:00"),
        Duration::from_secs(5),
    );
    // Not one for each of the 20: a machine slow enough to need two or three still passes.
    assert!(commits(&f) - before < 5, "{}", commits(&f) - before);
    assert_eq!(gaps(&f), 0);
}

#[test]
fn a_file_longer_than_a_batch_is_counted_whole_over_several_commits() {
    let f = Fx::new();
    let lines: Vec<_> = (0..5)
        .map(|n| answer(&format!("m{n}"), "10:00:00", 1))
        .collect();
    f.write("s.jsonl", &lines);
    let mut files = Vec::new();
    in_folder(&f.projects.join("p"), &mut files);
    let mut l = Ledger::open(&f.data).unwrap();
    let before = commits(&f);
    // A batch of no time holds one line.
    l.before_delete(
        &files,
        at("10:05:00"),
        Instant::now() + Duration::from_secs(60),
        Duration::ZERO,
    );
    assert!(commits(&f) - before >= 5);
    let q = "SELECT COUNT(*) FROM answers WHERE gap IS NULL";
    let counted: i64 = l.db.query_row(q, [], |r| r.get(0)).unwrap();
    assert_eq!((counted, gaps(&f)), (5, 0));
}

#[test]
fn a_locked_ledger_holds_a_delete_for_the_limit_and_no_longer() {
    let f = Fx::new();
    for n in 0..20 {
        f.write(&format!("s{n}.jsonl"), &[answer("m", "10:00:00", 1)]);
    }
    let other = Connection::open(f.data.join("tokens.db")).unwrap();
    other.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let from = Instant::now();
    let limit = Duration::from_millis(300);
    count_within(&f.data, &f.projects.join("p"), at("10:05:00"), limit);
    // Not a wait for each of the 20 files.
    assert!(from.elapsed() < limit * 6, "{:?}", from.elapsed());
    // A lock that goes away in time costs nothing: the files are read, none marked.
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        other.execute_batch("ROLLBACK").unwrap();
    });
    count_within(
        &f.data,
        &f.projects.join("p"),
        at("10:05:00"),
        Duration::from_secs(5),
    );
    release.join().unwrap();
    assert_eq!(gaps(&f), 0);
}

/// One line of a rollout file, `ms` after 10:00.
fn roll(ms: i64, kind: &str, payload: serde_json::Value) -> String {
    let at = at("10:00:00") + chrono::Duration::milliseconds(ms);
    serde_json::json!({"timestamp": at.to_rfc3339(), "type": kind, "payload": payload}).to_string()
}

fn counted(ms: i64, input: u64, cached: u64, output: u64) -> String {
    let usage = serde_json::json!({"input_tokens": input, "cached_input_tokens": cached,
        "output_tokens": output});
    let info = serde_json::json!({"total_token_usage": usage, "last_token_usage": usage});
    roll(
        ms,
        "event_msg",
        serde_json::json!({"type": "token_count", "info": info}),
    )
}

#[test]
fn a_rollout_counts_what_each_total_grew_by_and_a_fork_not_its_parents() {
    let mut f = Fx::new();
    let dir = f.data.join("sessions/2026/12/24");
    std::fs::create_dir_all(&dir).unwrap();
    f.ledger.rollouts = vec![f.data.join("sessions")];
    let meta = |forked: bool| {
        let mut p = serde_json::json!({"cwd": "/w/a", "timestamp": "2026-12-24T10:00:00Z"});
        if forked {
            p["forked_from_id"] = "parent".into();
        }
        roll(0, "session_meta", p)
    };
    let turn = || {
        let p = serde_json::json!({"model": "gpt-x", "effort": "high"});
        roll(1, "turn_context", p)
    };
    let write = |name: &str, lines: &[String]| {
        let path = dir.join(format!("rollout-2026-12-24T10-00-00-{name:0>36}.jsonl"));
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        lines.iter().for_each(|l| text += &format!("{l}\n"));
        std::fs::write(path, text).unwrap();
    };
    let first = counted(20_000, 100, 40, 10);
    let again = counted(21_000, 100, 40, 10);
    write("1", &[meta(false), turn(), first, again]);
    // The fork's copy of its parent's, then its own.
    let copied = counted(100, 100, 40, 10);
    write(
        "2",
        &[meta(true), turn(), copied, counted(12_000, 130, 60, 15)],
    );
    let read = |f: &mut Fx| f.ledger.read(&[], at("11:00:00"), u64::MAX).unwrap();
    assert!(read(&mut f));
    // A later look goes on from the total saved.
    write("1", &[counted(30_000, 250, 100, 30)]);
    assert!(read(&mut f));
    let q = "SELECT SUM(input), SUM(cache_read), SUM(output), COUNT(*), MIN(model) FROM answers";
    let got: (i64, i64, i64, i64, String) = f
        .ledger
        .db
        .query_row(q, [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap();
    // 60 and 90 new input of the first, 10 of the fork; output 10 and 20, and 5.
    assert_eq!(got, (160, 120, 35, 3, "gpt-x".to_string()));
    let q = "SELECT DISTINCT folder FROM folders";
    let folder: String = f.ledger.db.query_row(q, [], |r| r.get(0)).unwrap();
    assert_eq!(folder, "-w-a");
}

#[test]
fn a_codex_agent_whose_file_is_not_found_makes_its_task_partial_until_it_is() {
    let mut f = Fx::new();
    let up = serde_json::json!({ "agent": A, "host": "h", "kind": "codex", "state": "working" });
    let up: AgentUp = serde_json::from_value(up).unwrap();
    f.event("08:00:00", None, Known::AgentUp(up));
    f.assign("09:00:00", "task:p/1", A);
    let task = Some("task:p/1".to_string());
    let partial = vec![(task.clone(), A.to_string(), None, vec![TokenGap::Program])];
    assert_eq!(f.pass("11:00:00"), partial);
    // The same name was a devin too: no Codex file takes that mark back.
    f.ledger
        .db
        .execute(
            "INSERT INTO answers (id, at, gap, agent, task, project)
             VALUES ('program:d', ?1, 'program', ?2, 'task:p/2', 'p')",
            rusqlite::params![at("09:30:00").timestamp_millis(), A],
        )
        .unwrap();
    // Found later: an answer of its own takes the gap back, on the day it was on.
    f.ledger
        .db
        .execute(
            "INSERT INTO answers (id, session, at, model, output, agent, task, project)
             VALUES ('codex:x', 'x', ?1, 'gpt-x', 7, ?2, 'task:p/1', 'p')",
            rusqlite::params![at("10:00:00").timestamp_millis(), A],
        )
        .unwrap();
    let devin = Some("task:p/2".to_string());
    assert_eq!(
        f.pass("13:00:00"),
        vec![
            (devin, A.to_string(), None, vec![TokenGap::Program]),
            (task, A.to_string(), Some(7), vec![]),
        ]
    );
}

/// The `billing` of each model of the one report due at `t`.
fn billing_at(f: &mut Fx, t: &str) -> Vec<(String, Option<crate::event::TokenBilling>)> {
    f.ledger.follow(&f.log, "h").unwrap();
    f.ledger
        .read(std::slice::from_ref(&f.projects), at(t), u64::MAX)
        .unwrap();
    let due = f.ledger.due(&State::default(), "h", at(t), 9).unwrap();
    due.iter()
        .flat_map(|r| &r.used.models)
        .map(|m| (m.model.clone(), m.billing.clone()))
        .collect()
}

fn billed(id: &str, model: &str, prompt: u64, usage: Value) -> String {
    let mut u = serde_json::json!({ "input_tokens": prompt, "cache_creation_input_tokens": 20,
        "cache_read_input_tokens": 0, "output_tokens": 7,
        "cache_creation": { "ephemeral_1h_input_tokens": 15 },
        "service_tier": "standard", "speed": "standard", "inference_geo": "global" });
    for (k, v) in usage.as_object().unwrap() {
        u[k] = v.clone();
    }
    serde_json::json!({
        "type": "assistant", "timestamp": "2026-12-24T10:00:00Z",
        "message": { "id": id, "model": model, "usage": u },
    })
    .to_string()
}

#[test]
fn a_report_says_what_a_price_needs_of_the_list_price_answers_and_of_the_rest() {
    let mut f = Fx::new();
    f.session(A, "s1");
    let haiku = "claude-haiku-5-5";
    let none = serde_json::json!({});
    f.write(
        "s1.jsonl",
        &[
            billed("small", haiku, 10, none.clone()),
            billed("big", haiku, 200_000, none),
            // Batch is said before fast, and fast before the region.
            billed(
                "off",
                haiku,
                300_000,
                serde_json::json!({ "service_tier": "batch", "speed": "fast" }),
            ),
            billed("us", haiku, 5, serde_json::json!({ "inference_geo": "us" })),
        ],
    );
    let got = billing_at(&mut f, "11:00:00");
    let b = got[0].1.as_ref().unwrap();
    // The two at list price: the batch and region ones are in their own parts only.
    assert_eq!(b.cache_write_long, Some(30));
    let above = &b.above[0];
    assert_eq!(above.prompt_over, 100_000);
    assert_eq!(
        (above.input, above.cache_write_long, above.output),
        (Some(200_000), Some(15), Some(7))
    );
    let off: Vec<_> = b
        .off_list
        .iter()
        .map(|o| (o.why.as_str(), o.input))
        .collect();
    assert_eq!(off, [("batch", Some(300_000)), ("region", Some(5))]);
}

#[test]
fn a_sum_with_an_answer_read_before_prices_says_nothing_of_one() {
    let mut f = Fx::new();
    f.session(A, "s1");
    let none = serde_json::json!({});
    f.write("s1.jsonl", &[billed("old", "claude-x", 1, none.clone())]);
    billing_at(&mut f, "11:00:00");
    // As a ledger from before had it.
    f.ledger
        .db
        .execute("UPDATE answers SET billed = NULL WHERE id = 'old'", [])
        .unwrap();
    f.write("s1.jsonl", &[billed("new", "claude-x", 1, none)]);
    assert_eq!(billing_at(&mut f, "13:00:00"), [("claude-x".into(), None)]);
}

#[test]
fn a_ledger_from_before_gains_the_columns_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("tokens.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE answers (id TEXT PRIMARY KEY, session TEXT, at INTEGER NOT NULL, model TEXT,
            effort TEXT, input INTEGER, cache_write INTEGER, cache_read INTEGER, output INTEGER,
            gap TEXT, agent TEXT, task TEXT, project TEXT);
         INSERT INTO answers (id, at) VALUES ('old', 1);",
    )
    .unwrap();
    drop(db);
    for _ in 0..2 {
        let ledger = Ledger::open(dir.path()).unwrap();
        let q = "SELECT COUNT(*) FROM answers WHERE billed IS NULL";
        let n: i64 = ledger.db.query_row(q, [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }
}

#[test]
fn a_rollout_says_its_tier_and_the_size_of_each_request() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();
    let mut r = Default::default();
    let count = |total: u64, last: u64| {
        serde_json::json!({ "type": "event_msg", "timestamp": "2026-12-24T10:00:00Z",
            "payload": { "type": "token_count", "info": {
                "total_token_usage": { "input_tokens": total, "output_tokens": 1 },
                "last_token_usage": { "input_tokens": last, "output_tokens": 1 } } } })
        .to_string()
    };
    let tier = |t: &str| {
        serde_json::json!({ "type": "event_msg", "payload": { "type": "thread_settings_applied",
            "thread_settings": { "service_tier": t } } })
        .to_string()
    };
    let lines = [
        count(100, 100),
        tier("priority"),
        count(400, 300),
        tier("default"),
        count(900, 500),
    ];
    for line in lines {
        ledger
            .rollout_line(&mut r, line.as_bytes(), "s", at("00:00:00"))
            .unwrap();
    }
    let mut q = ledger
        .db
        .prepare("SELECT off, prompt, billed FROM answers ORDER BY prompt")
        .unwrap();
    let got: Vec<(Option<String>, i64, i64)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        got,
        [
            (None, 100, 1),
            (Some("fast".into()), 300, 1),
            (None, 500, 1)
        ]
    );
}

/// A rollout file under the ledger's own folder, and a pass over it.
struct RolloutFile {
    dir: tempfile::TempDir,
    ledger: Ledger,
    total: u64,
}

impl RolloutFile {
    const NAME: &str = "rollout-t-00000000-0000-0000-0000-000000000000.jsonl";

    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::open(dir.path()).unwrap();
        ledger.rollouts = vec![dir.path().to_path_buf()];
        Self {
            dir,
            ledger,
            total: 0,
        }
    }

    fn line(&mut self, line: Value) {
        use std::io::Write;
        let path = self.dir.path().join(Self::NAME);
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    /// A settings record, naming `tier` or none.
    fn settings(&mut self, tier: Option<&str>) {
        let mut settings = serde_json::json!({});
        if let Some(tier) = tier {
            settings["service_tier"] = tier.into();
        }
        self.line(serde_json::json!({ "type": "event_msg",
            "payload": { "type": "thread_settings_applied", "thread_settings": settings } }));
    }

    /// One request of `input` tokens, read in a pass of its own.
    fn request(&mut self, input: u64) {
        self.total += input;
        let total = self.total;
        self.line(
            serde_json::json!({ "type": "event_msg", "timestamp": "2026-12-24T10:00:00Z",
            "payload": { "type": "token_count", "info": {
                "total_token_usage": { "input_tokens": total, "output_tokens": 1 },
                "last_token_usage": { "input_tokens": input, "output_tokens": 1 } } } }),
        );
        self.ledger.read(&[], at("11:00:00"), u64::MAX).unwrap();
    }

    /// `(off, prompt, billed)` of each answer.
    fn answers(&self) -> Vec<(Option<String>, i64, bool)> {
        let q = "SELECT off, prompt, billed IS NOT NULL FROM answers ORDER BY prompt";
        let mut q = self.ledger.db.prepare(q).unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
}

#[test]
fn a_tier_that_goes_away_does_not_come_back_in_the_next_pass() {
    let mut f = RolloutFile::new();
    f.settings(Some("priority"));
    f.request(100);
    f.settings(None);
    f.request(200);
    f.request(300);
    let fast = Some("fast".to_string());
    assert_eq!(
        f.answers(),
        [(fast, 100, true), (None, 200, true), (None, 300, true)]
    );
}

#[test]
fn a_rollout_begun_by_an_older_binary_has_no_price_until_it_says_its_tier() {
    let mut f = RolloutFile::new();
    f.request(100);
    // As an older binary left it, at the update or after a rollback: read on, no tier kept.
    f.request(200);
    f.ledger
        .db
        .execute("UPDATE rollout_tiers SET upto = upto - 1", [])
        .unwrap();
    f.request(300);
    f.request(400);
    f.settings(Some("priority"));
    f.request(500);
    let billed: Vec<_> = f.answers().into_iter().map(|a| (a.1, a.2)).collect();
    assert_eq!(
        billed,
        [
            (100, true),
            (200, true),
            (300, false),
            (400, false),
            (500, true)
        ]
    );
}

/// #2974: the event this read ended at was refused by the hub and came back later, at the end of
/// the log: what lies between is still read.
#[test]
fn a_cursor_that_moved_to_the_end_skips_nothing() {
    let mut f = Fx::new();
    let up = serde_json::json!({ "agent": A, "host": "h", "kind": "claude", "state": "working" });
    let up: AgentUp = serde_json::from_value(up).unwrap();
    let actor = Actor {
        kind: ActorKind::Host,
        id: "host:h".into(),
    };
    let e = Envelope::new(actor, "p", Known::AgentUp(up)).into_event();
    f.log.append_local(&e).unwrap();
    f.ledger.follow(&f.log, "h").unwrap();
    let refused = crate::store::Standing::Refused {
        status: 409,
        why: "test".into(),
    };
    assert!(f.log.advance(&e.id, refused).unwrap());
    f.session(A, "s1");
    f.assign("09:00:00", "task:p/1", A);
    assert_eq!(f.log.replace_refused(&e).unwrap(), Some(true));
    f.write("s1.jsonl", &[answer("m1", "09:10:00", 4)]);
    assert_eq!(f.pass("15:00:00"), [row("task:p/1", 4)]);
}
