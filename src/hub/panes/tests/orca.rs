//! The pane view of an Orca terminal, against a fake `orca` CLI.

use super::*;
use crate::mux::view::base64;

const TERM: &str = "term_1";

/// The fake's answers: `<first two words>.json` in the rig's dir.
fn answer(rig: &Rig, cmd: &str, result: Value) {
    let v = json!({ "ok": true, "result": result });
    // Renamed into place: a read mid-write never sees half a file.
    let tmp = rig.dir.path().join(format!(".{cmd}.tmp"));
    std::fs::write(&tmp, v.to_string()).unwrap();
    std::fs::rename(tmp, rig.dir.path().join(format!("{cmd}.json"))).unwrap();
}

fn terminals(rig: &Rig, title: &str) {
    let t = json!({ "handle": TERM, "tabId": "t", "leafId": "l", "title": title });
    answer(rig, "terminal-list", json!({ "terminals": [t] }));
}

fn agents(rig: &Rig, running: bool) {
    let a = json!({ "paneKey": "t:l", "agent": "claude", "state": "done" });
    let list: Vec<Value> = running.then_some(a).into_iter().collect();
    answer(rig, "agent-list", json!({ "agents": list }));
}

/// Every read from now on fails with `code`.
fn failing(rig: &Rig, code: &str) {
    let v = json!({ "ok": false, "error": { "code": code } });
    let tmp = rig.dir.path().join(".failing.tmp");
    std::fs::write(&tmp, v.to_string()).unwrap();
    std::fs::rename(tmp, rig.dir.path().join("terminal-read.json")).unwrap();
}

fn reads(rig: &Rig) -> usize {
    rig.read("reads").lines().count()
}

fn screen(rig: &Rig, tail: &[&str], draft: Option<&str>) {
    let t = json!({ "status": "running", "tail": tail, "draft": draft });
    answer(rig, "terminal-read", json!({ "terminal": t }));
}

/// The lead moved into an Orca terminal that runs it.
async fn orca_rig() -> Rig {
    let rig = rig().await;
    let at = rig.dir.path().display();
    crate::write_script(
        &rig.dir.path().join("orca"),
        &format!(
            r#"#!/bin/sh
case "$1-$2" in
terminal-send) shift 4; printf '%s\037' "$1" >>{at}/sent; echo '{{"ok":true,"result":{{}}}}' ;;
terminal-read) echo $PPID >{at}/reader; echo >>{at}/reads; cat {at}/terminal-read.json ;;
*) cat "{at}/$1-$2.json" ;;
esac
"#
        ),
    );
    terminals(&rig, "fleet:pay");
    agents(&rig, true);
    screen(&rig, &["hello", "❯ "], None);
    up(&rig.hub, LEAD, "h", TERM);
    rig
}

/// The bytes of a frame that draws `rows`.
fn drawn(rows: &str) -> String {
    base64(format!("\u{1b}[?25l\u{1b}[H\u{1b}[2J{rows}").as_bytes())
}

async fn open(rig: &Rig) -> Socket {
    let mut socket = rig.open(LEAD, Some("shared"), None).await.unwrap();
    assert_eq!(next(&mut socket).await, json!({ "type": "reads" }));
    assert_eq!(next(&mut socket).await, json!({ "type": "answers" }));
    socket
}

#[tokio::test]
async fn an_orca_screen_is_read_while_watched_and_sent_when_it_changes() {
    let rig = orca_rig().await;
    let mut socket = open(&rig).await;
    let first = next(&mut socket).await;
    assert_eq!(
        (first["width"].as_u64(), first["height"].as_u64()),
        (Some(80), Some(24))
    );
    assert_eq!(first["bytes"], drawn("hello\r\n❯ "));
    let wide = "─".repeat(120);
    screen(&rig, &[&wide, "❯ "], Some("half typed"));
    let second = next(&mut socket).await;
    assert_eq!(second["width"], 120);
    assert_eq!(second["bytes"], drawn(&format!("{wide}\r\n❯ half typed")));
    let reader = rig.read("reader").trim().to_string();
    assert!(alive(&reader));
    assert_ne!(ppid(&reader), std::process::id().to_string());
    socket.close(None).await.unwrap();
    until("the reading ended", || !alive(&reader)).await;
}

#[tokio::test]
async fn typing_into_orca_is_checked_before_every_write() {
    let rig = orca_rig().await;
    let mut socket = open(&rig).await;
    next(&mut socket).await;
    for input in [
        json!({"type": "text", "text": "--help"}),
        json!({"type": "paste", "text": "a\u{1b}[201~\rb"}),
        json!({"type": "key", "key": "up"}),
    ] {
        say(&mut socket, input).await;
    }
    let want =
        "--text=--help\u{1f}--text=\u{1b}[200~a[201~\rb\u{1b}[201~\u{1f}--text=\u{1b}[A\u{1f}";
    until("all three were sent", || rig.read("sent") == want).await;

    agents(&rig, false);
    say(&mut socket, json!({"type": "text", "text": "x"})).await;
    assert_eq!(next(&mut socket).await["reason"], "the agent left the pane");
    agents(&rig, true);
    terminals(&rig, "~");
    say(&mut socket, json!({"type": "text", "text": "x"})).await;
    assert_eq!(
        next(&mut socket).await["reason"],
        "its Orca terminal is not titled fleet:pay"
    );
    assert_eq!(rig.read("sent"), want);
    say(&mut socket, json!({"type": "history"})).await;
    assert_eq!(next(&mut socket).await["type"], "refused");
    say(&mut socket, json!({"type": "fit", "cols": 90, "rows": 30})).await;
    terminals(&rig, "fleet:pay");
}

#[tokio::test]
async fn a_closed_orca_terminal_is_reported_and_listed_with_its_reason() {
    let rig = orca_rig().await;
    let mut socket = open(&rig).await;
    next(&mut socket).await;
    failing(&rig, "terminal_not_found");
    assert_eq!(
        next(&mut socket).await,
        json!({"type": "gone", "reason": "Orca could not read the terminal"})
    );
    answer(&rig, "terminal-list", json!({ "terminals": [] }));
    let list = format!("http://{}/board/panes", rig.addr);
    let get = reqwest::Client::new().get(&list).bearer_auth("shared");
    let body: Value = get.send().await.unwrap().json().await.unwrap();
    let lead = &body["panes"].as_array().unwrap()[2];
    assert_eq!(lead["reason"], "the Orca terminal is closed");
}

#[tokio::test]
async fn one_failed_orca_read_keeps_the_view_and_three_in_a_row_end_it() {
    let rig = orca_rig().await;
    let mut socket = open(&rig).await;
    next(&mut socket).await;
    let before = reads(&rig);
    failing(&rig, "runtime_unavailable");
    until("a read failed", || reads(&rig) > before).await;
    screen(&rig, &["back"], None);
    assert_eq!(next(&mut socket).await["bytes"], drawn("back"));
    let before = reads(&rig);
    failing(&rig, "runtime_unavailable");
    assert_eq!(next(&mut socket).await["type"], "gone");
    assert!(reads(&rig) - before >= 3);
}
