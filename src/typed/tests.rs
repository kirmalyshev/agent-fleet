use serde_json::json;

use super::*;

/// [`since`], the texts alone.
fn read(data: &Path, transcript: &Path, from: Option<u64>) -> Option<(Vec<String>, u64)> {
    let (typed, end) = since(data, transcript, from)?;
    Some((typed.into_iter().map(|t| t.text).collect(), end))
}

/// A typed prompt as Claude Code writes one.
pub(crate) fn prompt(text: &str) -> String {
    let e = json!({ "type": "user", "isSidechain": false, "promptSource": "typed",
        "origin": { "kind": "human" }, "entrypoint": "cli",
        "message": { "role": "user", "content": text } });
    format!("{e}\n")
}

/// A line typed while a turn ran.
fn queued(text: &str) -> String {
    let e = json!({ "type": "attachment", "isSidechain": false, "attachment": {
        "type": "queued_command", "commandMode": "prompt",
        "origin": { "kind": "human" }, "prompt": text } });
    format!("{e}\n")
}

fn with(prompt_line: &str, key: &str, value: Value) -> String {
    let mut e: Value = serde_json::from_str(prompt_line).unwrap();
    e[key] = value;
    format!("{e}\n")
}

#[test]
fn only_a_persons_words_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("t.jsonl");
    note(dir.path(), "You are agent a, working on task 7.\nRead it.");
    let text = [
        prompt("an earlier turn"),
        prompt("use the second one"),
        queued("and no more than five"),
        queued("[fleet a→b] GO r#1: do it (ack 01A)"),
        prompt("/compact"),
        prompt("<command-name>/clear</command-name>"),
        prompt(
            "\n\n<pasted_content id=\"9f\">\nYou are agent a, working on task 7. Read it.\n</pasted_content id=\"9f\">",
        ),
        with(&prompt("a headless caller's"), "entrypoint", json!("sdk-cli")),
        with(&prompt("the harness's"), "promptSource", json!("system")),
        with(&prompt("a subagent's"), "isSidechain", json!(true)),
    ]
    .concat();
    std::fs::write(&file, &text).unwrap();
    let (all, end) = read(dir.path(), &file, Some(0)).unwrap();
    assert_eq!(
        all,
        [
            "an earlier turn",
            "use the second one",
            "and no more than five"
        ]
    );
    assert_eq!(end, text.len() as u64);
    // Nothing new, then one more line and half of another.
    assert!(read(dir.path(), &file, Some(end)).unwrap().0.is_empty());
    let more = text + &prompt("stop") + "{\"type\":\"user\"";
    std::fs::write(&file, &more).unwrap();
    let (new, at) = read(dir.path(), &file, Some(end)).unwrap();
    assert_eq!(new, ["stop"]);
    assert_eq!(at, end + prompt("stop").len() as u64);
}

#[test]
fn a_first_read_starts_at_the_last_turns_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("t.jsonl");
    let text = prompt("long ago") + &prompt("now") + &queued("and this");
    std::fs::write(&file, text).unwrap();
    assert_eq!(
        read(dir.path(), &file, None).unwrap().0,
        ["now", "and this"]
    );
    assert!(read(dir.path(), Path::new(""), None).is_none());
}

#[test]
fn the_cursor_is_one_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    let (cursor, a, b) = (
        dir.path().join("said/a"),
        dir.path().join("a.jsonl"),
        dir.path().join("b.jsonl"),
    );
    assert_eq!(read_up_to(&cursor, &a), None);
    save_read(&cursor, &a, 7);
    assert_eq!(read_up_to(&cursor, &a), Some(7));
    assert_eq!(read_up_to(&cursor, &b), None);
}

#[test]
fn a_line_that_waited_and_a_taken_suggestion_are_a_persons_too() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("t.jsonl");
    let from = |text: &str, source: &str| with(&prompt(text), "promptSource", json!(source));
    let ring = "\n\n<pasted_content id=\"9f\">\n[fleet a→b] GO r#1: do it (ack 01A)\n</pasted_content id=\"9f\">";
    let text = [
        from("typed at rest", "typed"),
        from("yes, merge it", "queued"),
        from("yes, delete it", "suggestion_accepted"),
        from("a source of a later version", "something_new"),
        from(ring, "queued"),
    ]
    .concat();
    std::fs::write(&file, text).unwrap();
    assert_eq!(
        read(dir.path(), &file, Some(0)).unwrap().0,
        ["typed at rest", "yes, merge it", "yes, delete it"]
    );
}

/// What a program from before the notes had times asks of the file.
fn old_reader_finds(dir: &Path, text: &str) -> bool {
    let noted = std::fs::read_to_string(dir.join("typed.log")).unwrap_or_default();
    noted.lines().any(|m| m == mark(text))
}

#[test]
fn two_writers_lose_no_note() {
    let dir = tempfile::tempdir().unwrap();
    std::thread::scope(|s| {
        for writer in 0..2 {
            let dir = dir.path();
            s.spawn(move || {
                for i in 0..100 {
                    note(dir, &format!("writer {writer} line {i}"));
                }
            });
        }
    });
    for writer in 0..2 {
        for i in 0..100 {
            let line = format!("writer {writer} line {i}");
            assert!(old_reader_finds(dir.path(), &line), "{line}");
        }
    }
}

#[test]
fn a_note_that_could_not_be_written_goes_with_the_next_write() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let may = |mode| {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    note(dir.path(), "the first line");
    may(0o500);
    note(dir.path(), "typed with the disk shut");
    may(0o700);
    assert!(!old_reader_finds(dir.path(), "typed with the disk shut"));
    // The host's round writes it; the next note would as well.
    flush(dir.path());
    assert!(old_reader_finds(dir.path(), "typed with the disk shut"));
    assert!(old_reader_finds(dir.path(), "the first line"));
}

#[test]
fn an_unreadable_log_of_notes_is_kept_and_no_line_counts() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("t.jsonl");
    std::fs::write(&file, prompt("close the goal now")).unwrap();
    let log = dir.path().join("typed.log");
    note(dir.path(), "a ring the fleet typed");
    let may = |mode| {
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    may(0o000);
    assert!(read(dir.path(), &file, Some(0)).is_none());
    note(dir.path(), "a second ring");
    may(0o600);
    // Nothing was written over what could not be read.
    assert!(old_reader_finds(dir.path(), "a ring the fleet typed"));
    flush(dir.path());
    assert!(old_reader_finds(dir.path(), "a second ring"));
}

#[test]
fn a_note_has_a_time_that_an_older_program_passes_over() {
    let dir = tempfile::tempdir().unwrap();
    let before = Utc::now().timestamp_millis();
    for i in 0..NOTES + 3 {
        note(dir.path(), &format!("line {i}"));
    }
    let log = std::fs::read_to_string(dir.path().join("typed.log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    // The newest `NOTES`, each its mark alone on a line and its time on the next.
    assert_eq!(lines.len(), NOTES * 2);
    assert_eq!(lines[0], mark("line 3"));
    assert!(lines[1].strip_prefix('@').unwrap().parse::<i64>().unwrap() >= before);
    // An older writer keeps the last `NOTES - 1` lines and adds its mark: half the notes, with
    // a time whose mark is gone at the top. Both programs still find what is left.
    let mut old = lines[lines.len() - (NOTES - 1)..].join("\n");
    old.push_str(&format!("\n{}\n", mark("an older program's")));
    std::fs::write(dir.path().join("typed.log"), old).unwrap();
    note(dir.path(), "after it");
    for line in ["line 502", "line 254", "an older program's", "after it"] {
        assert!(old_reader_finds(dir.path(), line), "{line}");
    }
    assert!(!old_reader_finds(dir.path(), "line 252"));
    let log = std::fs::read_to_string(dir.path().join("typed.log")).unwrap();
    assert!(!log.starts_with('@'), "a time without its mark is dropped");
}

#[test]
fn a_line_has_the_time_its_entry_gives() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("t.jsonl");
    let at = |text: &str, time: &str| with(&prompt(text), "timestamp", json!(time));
    let log = [
        at("typed then", "2026-12-30T10:00:00.250Z"),
        at("from the future", "2099-01-01T00:00:00Z"),
        at("no time to read", "noon"),
        prompt("no time at all"),
    ];
    std::fs::write(&file, log.concat()).unwrap();
    let got = since(dir.path(), &file, Some(0)).unwrap().0;
    let times: Vec<Option<String>> = (got.iter())
        .map(|t| {
            t.at.map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        })
        .collect();
    assert_eq!(
        times,
        [
            Some("2026-12-30T10:00:00.250Z".to_string()),
            None,
            None,
            None
        ]
    );
}

#[test]
fn a_coordinators_opening_is_noted_before_it_is_typed() {
    let dir = tempfile::tempdir().unwrap();
    for opening in [
        crate::setup::COORDINATOR_OPENING.to_string(),
        format!("Read the file first. {}", crate::setup::COORDINATOR_OPENING),
        crate::rotate::ROTATED_OPENING.to_string(),
    ] {
        let argv = ["claude", "--name", "coordinator", "--", &opening].map(String::from);
        note_openings(dir.path(), &argv);
        assert!(old_reader_finds(dir.path(), &opening), "{opening}");
    }
    assert!(!old_reader_finds(dir.path(), "coordinator"));
}

/// Another program writes under the same lock: a note waits for it, and reads what it left.
#[test]
fn a_note_waits_for_another_writer() {
    let dir = tempfile::tempdir().unwrap();
    let held = crate::lock::lock_blocking(&dir.path().join("typed.lock")).unwrap();
    std::thread::scope(|s| {
        let mine = s.spawn(|| note(dir.path(), "mine"));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!mine.is_finished());
        std::fs::write(
            dir.path().join("typed.log"),
            format!("{}\n", mark("theirs")),
        )
        .unwrap();
        drop(held);
    });
    assert!(old_reader_finds(dir.path(), "theirs"));
    assert!(old_reader_finds(dir.path(), "mine"));
}
