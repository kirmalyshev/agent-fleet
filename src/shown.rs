//! The tells `hook unread` handed to Claude Code and whose text is not proven to have reached the
//! agent (#1270). A hook's output is no proof: the harness drops it when it moved the tool call to
//! the background, and keeps only a preview of a long one. What did reach the agent is in the
//! session's transcript, as a `hook_additional_context` entry that names the tell's event id.
//! One small file per agent, next to the hook's lock; losing it only shows a tell twice.

use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The hook shows a tell at most this often, then marks it read and says so in the host's log
/// (`log`): a harness whose transcript this cannot read must neither repeat a tell for ever nor
/// hold it unread.
pub const MAX_SHOWS: u32 = 3;

/// Minutes a transcript may say nothing of a printed tell; then it counts as lost. A transcript
/// in a format this does not know says nothing for ever.
pub const WAIT_MIN: i64 = 2;

/// One tell the hook printed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Handed {
    pub id: String,
    /// How often the hook printed it.
    pub shows: u32,
    /// The session's transcript, and its length when the hook last printed the tell: the proof
    /// is written after it.
    pub transcript: PathBuf,
    pub offset: u64,
    /// When the hook last printed it.
    pub at: DateTime<Utc>,
}

/// What the transcript says of a tell the hook printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// Its text is in the session.
    Shown,
    /// The agent went on without it, or nothing was heard of it for `WAIT_MIN`.
    Lost,
    /// Neither yet: the calls of one turn end one by one, and the entry may not be written.
    Waiting,
}

/// The transcript's length, or `None` when there is none to prove anything with.
pub fn length(transcript: &Path) -> Option<u64> {
    // Opened, not only looked at: one that cannot be read proves nothing either.
    let m = std::fs::File::open(transcript).ok()?.metadata().ok()?;
    m.is_file().then_some(m.len())
}

/// The part of `transcript` written after `offset`; empty when it cannot be read.
fn tail(transcript: &Path, offset: u64) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::File::open(transcript)?;
        f.seek(std::io::SeekFrom::Start(offset))?;
        let mut out = Vec::new();
        f.read_to_end(&mut out)?;
        Ok(out)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
}

/// What `tail`, the transcript after the hook printed tell `id`, says of it.
fn fate_in(tail: &str, id: &str) -> Fate {
    let mut went_on = false;
    for line in tail.lines() {
        // Tool results can be long: parse only the two kinds that count.
        if !line.contains("hook_additional_context") && !line.contains("\"assistant\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let added = &v["attachment"];
        if added["type"] == "hook_additional_context" {
            let has = |c: &Value| c.as_str().is_some_and(|t| crate::tell::names_tell(t, id));
            let content = &added["content"];
            if has(content) || content.as_array().is_some_and(|a| a.iter().any(has)) {
                return Fate::Shown;
            }
        } else if v["type"] == "assistant" && v["isSidechain"] != true {
            went_on = true;
        }
    }
    if went_on { Fate::Lost } else { Fate::Waiting }
}

impl Handed {
    pub fn fate(&self, now: DateTime<Utc>) -> Fate {
        match fate_in(&tail(&self.transcript, self.offset), &self.id) {
            Fate::Waiting if (now - self.at).num_minutes() >= WAIT_MIN => Fate::Lost,
            fate => fate,
        }
    }
}

/// How far back from its end a turn's prompt is looked for. A turn that wrote more rings its
/// tell again.
const TURN_TAIL: u64 = 16 << 20;

/// Whether the transcript entry `e` opens a turn: a `user` entry of the session itself that is
/// neither a tool's result nor the harness's own note mid-turn (`isMeta`), which unlike a
/// scheduled prompt has no source. A compaction's summary and an interrupt's marker count.
pub(crate) fn is_prompt(e: &Value) -> bool {
    e["type"] == "user"
        && e["isSidechain"] != true
        && (e["isMeta"] != true || e["promptSource"].is_string())
        && !e["message"]["content"]
            .as_array()
            .is_some_and(|a| a.iter().any(|b| b["type"] == "tool_result"))
}

/// The tell that is the prompt of the turn `transcript`, Claude Code's, is at the end of
/// (#2160): the newest `is_prompt` entry is that tell's doorbell line. A line queued behind a
/// running turn is an attachment, not such an entry; after a compaction or an interrupt the
/// newest one is theirs, so there is none.
pub fn prompted(transcript: &Path) -> Option<String> {
    let from = length(transcript)?.saturating_sub(TURN_TAIL);
    for line in tail(transcript, from).lines().rev() {
        if !line.contains("\"user\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !is_prompt(&v) {
            continue;
        }
        let content = &v["message"]["content"];
        let text = content.as_str().or_else(|| {
            let blocks = content.as_array()?;
            blocks.iter().find_map(|b| b["text"].as_str())
        })?;
        return crate::tell::doorbell_id(text).map(str::to_string);
    }
    None
}

/// The tells kept in `file`; none when it is missing or unreadable.
pub fn load(file: &Path) -> Vec<Handed> {
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes `handed` to `file`, whole or not at all; with none it removes the file.
pub fn save(file: &Path, handed: &[Handed]) -> std::io::Result<()> {
    if handed.is_empty() {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let tmp = file.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(handed)?)?;
    std::fs::rename(&tmp, file)
}

/// The tells of `file` whose text has reached the agent since: they leave the file, and the
/// caller writes their `msg.read`. The others stay as they are.
pub fn take(file: &Path) -> Vec<String> {
    let (shown, rest): (Vec<_>, Vec<_>) = load(file)
        .into_iter()
        .partition(|h| h.fate(Utc::now()) == Fate::Shown);
    if !shown.is_empty() {
        // A file that cannot be written acks the same tell again: a duplicate the hub drops.
        let _ = save(file, &rest);
    }
    shown.into_iter().map(|h| h.id).collect()
}

/// Where a hook leaves lines for the host's log: it has no log of its own.
fn log_file(dir: &Path) -> PathBuf {
    dir.join("unread.log")
}

/// Leaves `line` for the log of the host with data dir `dir`. Best effort.
pub fn log(dir: &Path, line: &str) {
    use std::io::Write;
    let file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(log_file(dir));
    if let Ok(mut f) = file {
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}

/// The lines the hooks left in `dir`, once each.
pub fn drain_log(dir: &Path) -> Vec<String> {
    let file = log_file(dir);
    // Moved aside first, so a line written meanwhile starts a new file.
    let aside = file.with_extension("log.taken");
    if std::fs::rename(&file, &aside).is_err() {
        return Vec::new();
    }
    let text = std::fs::read_to_string(&aside).unwrap_or_default();
    let _ = std::fs::remove_file(&aside);
    text.lines().map(str::to_string).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Transcript lines as Claude Code writes them.
    pub(crate) fn context(text: &str) -> String {
        let v = serde_json::json!({ "type": "attachment", "attachment": {
            "type": "hook_additional_context", "hookEvent": "PostToolUse",
            "hookName": "PostToolUse:Bash", "toolUseID": "t1", "content": [text] } });
        format!("{v}\n")
    }

    /// The hook ran and printed `text`: no word on whether the agent got it.
    pub(crate) fn ran(text: &str) -> String {
        let v = serde_json::json!({ "type": "attachment", "attachment": {
            "type": "hook_success", "hookEvent": "PostToolUse", "toolUseID": "t1",
            "content": "", "stdout": text } });
        format!("{v}\n")
    }

    pub(crate) fn assistant(text: &str) -> String {
        let v = serde_json::json!({ "type": "assistant", "isSidechain": false,
            "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] } });
        format!("{v}\n")
    }

    #[test]
    fn only_the_context_entry_with_the_event_id_proves_a_tell_was_shown() {
        let tell = "2026 [agent-fleet a→b] GO r#1: do it (event 01A)";
        let result = "{\"type\":\"user\",\"message\":{\"content\":\"(event 01A)\"}}\n";
        for (what, tail, want) in [
            ("nothing yet", String::new(), Fate::Waiting),
            ("the hook ran", ran(tell), Fate::Waiting),
            ("a tool result that names it", result.into(), Fate::Waiting),
            ("shown", ran(tell) + &context(tell), Fate::Shown),
            (
                "shown in the shorter form",
                context("2026 [fleet a→b] GO r#1: do it (ack 01A)"),
                Fate::Shown,
            ),
            (
                "shown, then a turn",
                context(tell) + &assistant("ok"),
                Fate::Shown,
            ),
            (
                "shown late",
                assistant("the call beside it") + &context(tell),
                Fate::Shown,
            ),
            (
                "moved to the background: the agent went on without it",
                result.to_string() + &assistant("next"),
                Fate::Lost,
            ),
            (
                "cut: another tell's id only",
                context("Output too large … (event 01B)") + &assistant("next"),
                Fate::Lost,
            ),
            (
                "the agent quotes the id",
                assistant("I never saw (event 01A)"),
                Fate::Lost,
            ),
            (
                "a line cut in half",
                context(tell)[9..].to_string(),
                Fate::Waiting,
            ),
        ] {
            assert_eq!(fate_in(&tail, "01A"), want, "{what}");
        }
    }

    #[test]
    fn a_transcript_that_says_nothing_for_two_minutes_lost_the_tell() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("t.jsonl");
        let at = Utc::now();
        let h = Handed {
            id: "01A".into(),
            shows: 1,
            transcript: transcript.clone(),
            offset: 0,
            at,
        };
        let later = at + chrono::Duration::minutes(WAIT_MIN);
        // Gone, or in a format this does not know.
        assert_eq!((h.fate(at), h.fate(later)), (Fate::Waiting, Fate::Lost));
        std::fs::write(&transcript, "{\"v\":9,\"added\":\"(event 01A)\"}\n").unwrap();
        assert_eq!((h.fate(at), h.fate(later)), (Fate::Waiting, Fate::Lost));
        std::fs::write(&transcript, context("(event 01A)")).unwrap();
        assert_eq!(h.fate(later), Fate::Shown);
    }

    #[test]
    fn take_hands_out_the_shown_tells_once_and_keeps_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let (file, transcript) = (dir.path().join("shown"), dir.path().join("t.jsonl"));
        // An entry from before the hook printed the tells proves nothing.
        let before = context("(event 01B)");
        std::fs::write(&transcript, &before).unwrap();
        let handed = |id: &str| Handed {
            id: id.into(),
            shows: 1,
            transcript: transcript.clone(),
            offset: length(&transcript).unwrap(),
            at: Utc::now(),
        };
        let both = [handed("01A"), handed("01B")];
        save(&file, &both).unwrap();
        assert!(take(&file).is_empty());
        std::fs::write(&transcript, before + &context("(event 01A)")).unwrap();
        assert_eq!(take(&file), ["01A"]);
        assert_eq!(load(&file), both[1..]);
        assert!(take(&file).is_empty());
        save(&file, &[]).unwrap();
        assert!(!file.exists() && load(&file).is_empty());
        save(&file, &[]).unwrap();
    }

    /// A `user` entry as Claude Code writes a prompt, with `extra` fields of the entry.
    pub(crate) fn user(content: Value, extra: Value) -> String {
        let mut v = serde_json::json!({ "type": "user", "isSidechain": false,
            "message": { "role": "user", "content": content } });
        for (k, x) in extra.as_object().into_iter().flatten() {
            v[k] = x.clone();
        }
        format!("{v}\n")
    }

    /// A line typed while a turn ran.
    pub(crate) fn queued(text: &str) -> String {
        let v = serde_json::json!({ "type": "attachment", "isSidechain": false,
            "attachment": { "type": "queued_command", "commandMode": "prompt", "prompt": text } });
        format!("{v}\n")
    }

    #[test]
    fn only_the_doorbell_that_started_the_turn_is_its_prompt() {
        use serde_json::json;
        let bell = |id: &str| format!("[fleet a→b] GO r#1: do it (ack {id})");
        let typed = user(json!(bell("01A")), json!({}));
        let result = user(
            json!([{ "type": "tool_result", "content": "x" }]),
            json!({}),
        );
        let feedback = user(json!("Stop hook feedback"), json!({ "isMeta": true }));
        let summary = user(
            json!("This session is being continued"),
            json!({ "isCompactSummary": true }),
        );
        let interrupt = user(
            json!([{ "type": "text", "text": "[Request interrupted by user]" }]),
            json!({}),
        );
        let answer = assistant("noted");
        for (what, text, want) in [
            ("answered in words", typed.clone() + &answer, Some("01A")),
            (
                "after tool calls and the harness's own lines",
                typed.clone() + &result + &feedback + &answer,
                Some("01A"),
            ),
            (
                "one taken, one queued behind it",
                typed.clone() + &queued(&bell("01B")) + &answer,
                Some("01A"),
            ),
            ("queued only", answer.clone() + &queued(&bell("01B")), None),
            (
                "a person's prompt since",
                typed.clone() + &user(json!("hi"), json!({})) + &answer,
                None,
            ),
            (
                "a long one, wrapped as a paste",
                user(
                    json!(format!(
                        "\n\n<pasted_content id=\"9f\">\n{}\n</pasted_content id=\"9f\">",
                        bell("01A")
                    )),
                    json!({}),
                ) + &answer,
                Some("01A"),
            ),
            (
                "a scheduled prompt since",
                typed.clone()
                    + &user(
                        json!("check"),
                        json!({ "isMeta": true, "promptSource": "system" }),
                    )
                    + &answer,
                None,
            ),
            ("compacted", typed.clone() + &summary + &answer, None),
            ("interrupted", typed.clone() + &interrupt + &answer, None),
            (
                "a subagent's prompt is not the turn's",
                answer.clone() + &user(json!(bell("01C")), json!({ "isSidechain": true })),
                None,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("t.jsonl");
            std::fs::write(&file, text).unwrap();
            assert_eq!(prompted(&file).as_deref(), want, "{what}");
        }
        assert_eq!(prompted(Path::new("")), None, "no transcript");
    }
}
