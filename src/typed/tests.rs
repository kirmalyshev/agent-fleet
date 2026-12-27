use serde_json::json;

use super::*;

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
    let (all, end) = since(dir.path(), &file, Some(0)).unwrap();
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
    assert!(since(dir.path(), &file, Some(end)).unwrap().0.is_empty());
    let more = text + &prompt("stop") + "{\"type\":\"user\"";
    std::fs::write(&file, &more).unwrap();
    let (new, at) = since(dir.path(), &file, Some(end)).unwrap();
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
        since(dir.path(), &file, None).unwrap().0,
        ["now", "and this"]
    );
    assert!(since(dir.path(), Path::new(""), None).is_none());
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
        since(dir.path(), &file, Some(0)).unwrap().0,
        ["typed at rest", "yes, merge it", "yes, delete it"]
    );
}
