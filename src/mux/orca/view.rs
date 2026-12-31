//! Orca behind `mux/view.rs`. Its CLI has no stream of a terminal, only reads of its screen:
//! plain text, with no colors, cursor or size, and no blank rows. So a shell reads it about once
//! a second while the socket is open, and a frame is sent when it changed. Nothing resizes an
//! Orca terminal and its older output is not readable, so there is no hold and no history.

use std::time::Duration;

use anyhow::Context as _;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::{Orca, Panes};
use crate::mux::CALL_TIMEOUT;
use crate::mux::view::{Fault, Held, KILLED, Output, Proof, base64};

/// The pause between two reads.
const EVERY: &str = "1";
/// Reads that must fail in a row to end the view: one does while Orca restarts.
const FAILED_READS: u8 = 3;
/// The smallest screen drawn: the reads name no size.
pub(crate) const SIZE: (u16, u16) = (80, 24);
/// The longest paste: it travels as one argument of `orca`, which the system caps near 128 KiB.
const MAX_PASTE: usize = 100_000;

/// One read a line: the pause is the shell's, so no process of this stays the hub's child.
const READ: &str = r#"every=$1; shift
while :; do "$@" 2>/dev/null | tr -d '\n'; echo; sleep "$every"; done"#;

/// Every terminal Orca has, read by the CLI at `bin`.
pub(crate) async fn panes(bin: &str) -> Result<Panes, String> {
    Orca::new(bin.into())
        .panes()
        .await
        .map_err(|_| "Orca did not list its terminals on the hub's machine".into())
}

#[derive(Clone)]
pub(crate) struct View {
    bin: String,
    handle: String,
    name: String,
}

/// The terminal's title says it is this agent's.
fn named<'a>(panes: &'a Panes, handle: &str, name: &str) -> Result<&'a super::Pane, String> {
    let pane = panes.get(handle).ok_or("the Orca terminal is closed")?;
    match pane.name.as_deref() {
        Some(n) if n == name => Ok(pane),
        _ => Err(format!(
            "its Orca terminal is not titled {}{name}",
            super::NAME_PREFIX
        )),
    }
}

impl View {
    pub(crate) fn is_same(&self, other: &View) -> bool {
        self.handle == other.handle
    }

    /// The terminal `handle`, when `panes` has it titled with the agent's `name`.
    pub(crate) fn find(bin: &str, panes: &Panes, handle: &str, name: &str) -> Result<View, String> {
        named(panes, handle, name)?;
        Ok(View {
            bin: bin.into(),
            handle: handle.into(),
            name: name.into(),
        })
    }

    pub(crate) async fn occupied(&self) -> Result<(), Fault> {
        let panes = panes(&self.bin)
            .await
            .map_err(|why| Fault::new(Proof::Unsure, why))?;
        let pane = named(&panes, &self.handle, &self.name)?;
        pane.kind.as_ref().ok_or("the agent left the pane")?;
        Ok(())
    }

    pub(crate) async fn stream(&self) -> Option<Stream> {
        let args = [
            "read",
            "sh",
            "-c",
            READ,
            "read",
            EVERY,
            &self.bin,
            "terminal",
            "read",
            "--terminal",
            &self.handle,
            "--screen",
            "--json",
        ];
        let held = Held::start(Command::new("sh"), KILLED, &args).await?;
        Some(Stream {
            _stdin: held.stdin,
            lines: held.stdout.lines(),
            size: SIZE,
            shown: Vec::new(),
            failed: 0,
        })
    }

    /// What the terminal shows now, as plain text.
    pub(crate) async fn screen(&self) -> anyhow::Result<String> {
        let got = Orca::new(self.bin.clone().into())
            .screen(&self.handle)
            .await?;
        let text = got["read"]["text"].as_str();
        Ok(text.context("Orca gave no screen")?.into())
    }

    async fn send(&self, text: &str) -> Result<(), Fault> {
        if text.is_empty() {
            return Ok(());
        }
        // `=`: a text that starts with a dash is not read as a flag.
        let text = format!("--text={text}");
        Orca::new(self.bin.clone().into())
            .run(&["terminal", "send", "--terminal", &self.handle, &text])
            .await
            .map(|_| ())
            .map_err(|e| Fault::of_write(&e, "Orca"))
    }

    pub(crate) async fn text(&self, text: &str) -> Result<(), Fault> {
        self.send(text).await
    }

    /// Always bracketed: Orca does not say whether the program asked, and only an agent is typed
    /// at, which does. No escape of the text can end the bracket early.
    pub(crate) async fn paste(&self, text: &str) -> Result<(), Fault> {
        if text.len() > MAX_PASTE {
            return Err("the paste is too long for Orca's CLI".into());
        }
        let text = text.replace('\u{1b}', "");
        self.send(&format!("\u{1b}[200~{text}\u{1b}[201~")).await
    }

    pub(crate) async fn key(&self, key: &str) -> Result<(), Fault> {
        let code = match key {
            "up" => 'A',
            "down" => 'B',
            "right" => 'C',
            "left" => 'D',
            _ => return Err("Orca has no such key".into()),
        };
        self.send(&format!("\u{1b}[{code}")).await
    }
}

pub(crate) struct Stream {
    _stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    /// The largest screen seen: a size that follows each read would resize the page's terminal.
    size: (u16, u16),
    /// The last frame's bytes.
    shown: Vec<u8>,
    /// Reads that failed since the last good one.
    failed: u8,
}

impl Stream {
    /// Cancel safe: `next_line` is, and nothing is awaited after it.
    pub(crate) async fn next(&mut self) -> Output {
        loop {
            // Twice the call's limit, the pause between included.
            let wait = CALL_TIMEOUT + Duration::from_secs(5);
            let Ok(line) = tokio::time::timeout(wait, self.lines.next_line()).await else {
                return Output::Gone("Orca stopped answering".into());
            };
            let Ok(Some(line)) = line else {
                return Output::Gone("the reading of the Orca terminal ended".into());
            };
            let v: Value = serde_json::from_str(&line).unwrap_or_default();
            let terminal = &v["result"]["terminal"];
            if v["ok"] != json!(true) || !terminal["tail"].is_array() {
                self.failed += 1;
                if v["error"]["code"] == "terminal_not_found" || self.failed >= FAILED_READS {
                    return Output::Gone("Orca could not read the terminal".into());
                }
                continue;
            }
            self.failed = 0;
            if terminal["status"] == "exited" {
                return Output::Gone("the pane's program has exited".into());
            }
            let lines = screen(terminal);
            let widest = lines.iter().map(|l| width(l)).max().unwrap_or(0);
            let fits = |n: usize| u16::try_from(n).unwrap_or(u16::MAX).min(500);
            let size = (
                self.size.0.max(fits(widest)),
                self.size.1.max(fits(lines.len())),
            );
            // Cursor off: where it is, the read does not say.
            let bytes = format!("\u{1b}[?25l\u{1b}[H\u{1b}[2J{}", lines.join("\r\n")).into_bytes();
            if bytes == self.shown && size == self.size {
                continue;
            }
            self.size = size;
            let frame = json!({
                "type": "terminal.frame", "width": size.0, "height": size.1,
                "bytes": base64(&bytes),
            });
            self.shown = bytes;
            return Output::Frame(frame.to_string());
        }
    }
}

/// The read's rows, with what is typed in the agent's composer put back: Orca leaves it out of
/// them and names it `draft`. It goes on the last prompt line, else under everything.
fn screen(terminal: &Value) -> Vec<String> {
    let clean = |s: &str| s.chars().filter(|c| !c.is_control()).collect::<String>();
    let mut lines: Vec<String> = terminal["tail"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(clean)
        .collect();
    let draft = terminal["draft"].as_str().unwrap_or_default();
    if draft.is_empty() {
        return lines;
    }
    let mut draft = draft.lines().map(clean);
    let first = draft.next().unwrap_or_default();
    let prompt = lines
        .iter()
        .rposition(|l| l.trim_start().starts_with(['❯', '›', '>']));
    let at = match prompt {
        Some(at) => {
            let line = lines[at].trim_end();
            lines[at] = format!("{line} {first}");
            at
        }
        None => {
            lines.push(first);
            lines.len() - 1
        }
    };
    let rest: Vec<String> = draft.map(|l| format!("  {l}")).collect();
    lines.splice(at + 1..at + 1, rest);
    lines
}

/// Columns a line takes, erring wide: too wide a screen only has room to spare.
fn width(line: &str) -> usize {
    line.chars()
        .map(|c| match u32::from(c) {
            0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF => 2,
            0xFF00..=0xFF60 | 0x1F300..=0x1FAFF | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_draft_goes_on_the_last_prompt_line() {
        let read = json!({ "tail": ["❯ asked before", "answer", "───", "❯ ", "status"],
            "draft": "one\ntwo\u{1b}[31m" });
        assert_eq!(
            screen(&read),
            [
                "❯ asked before",
                "answer",
                "───",
                "❯ one",
                "  two[31m",
                "status"
            ]
        );
        let bare = json!({ "tail": ["a"], "draft": "typed" });
        assert_eq!(screen(&bare), ["a", "typed"]);
        assert_eq!(width("─漢a"), 4);
    }
}
