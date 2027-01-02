//! What a person typed in an agent's pane (#2509), read from the session's transcript at the
//! turn's end. The fleet types into panes too, and the transcript cannot tell the two apart:
//! what a host types is noted here first, and a tell's ring says so itself.

use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

use blake2::{Blake2s256, Digest};
use chrono::{DateTime, Utc};
use serde_json::Value;

/// The most of a transcript that one read takes: its end.
const TAIL: u64 = 16 << 20;

/// A line a person typed, and when, by the transcript's own entry: `None` where it says no
/// time that can be, and the line is then of now.
#[derive(Debug, Clone, PartialEq)]
pub struct Typed {
    pub text: String,
    pub at: Option<DateTime<Utc>>,
}

/// [`since`], as a program's way to read what a person typed.
pub type Since = fn(&Path, &Path, Option<u64>) -> Option<(Vec<Typed>, u64)>;

/// How many typed lines are remembered; a line is read at the end of the turn it started.
const NOTES: usize = 500;

fn notes(data: &Path) -> PathBuf {
    data.join("typed.log")
}

/// The hash of `text` without its white space and its paste wrapper: a program may rewrap what
/// was typed.
fn mark(text: &str) -> String {
    let text = text.trim();
    let text = crate::tell::pasted(text).unwrap_or(text);
    let mut hash = Blake2s256::new();
    for word in text.split_whitespace() {
        hash.update(word.as_bytes());
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A note no write has taken yet: its folder, the mark and the time, in Unix milliseconds.
static UNWRITTEN: std::sync::Mutex<Vec<(PathBuf, String, i64)>> = std::sync::Mutex::new(Vec::new());

/// Notes that the fleet is about to type `text` into an agent's pane. Best effort: the text is
/// typed also where the note cannot be written, as on a full disk. The note then stays in this
/// process until [`flush`]; without one the text is kept as a person's.
pub fn note(data: &Path, text: &str) {
    let mut unwritten = UNWRITTEN.lock().unwrap_or_else(|p| p.into_inner());
    unwritten.push((data.into(), mark(text), Utc::now().timestamp_millis()));
    let over = unwritten.len().saturating_sub(NOTES);
    unwritten.drain(..over);
    drop(unwritten);
    flush(data);
}

/// [`note`]s the first message in the command `argv` that starts a coordinator: the program
/// takes it as a line its person typed.
pub fn note_openings(data: &Path, argv: &[String]) {
    let openings = [
        crate::setup::COORDINATOR_OPENING,
        crate::rotate::ROTATED_OPENING,
    ];
    for arg in argv {
        if openings.iter().any(|o| arg.contains(o)) {
            note(data, arg);
        }
    }
}

/// What the file of notes says; empty where there is none, `None` where it cannot be read.
fn noted(data: &Path) -> Option<String> {
    match std::fs::read(notes(data)) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(String::new()),
        Err(_) => None,
    }
}

/// Writes the notes of `data` that are not written yet. A note is its mark, alone on a line as
/// a program from before the times reads it, and on the next line `@` and its time.
pub fn flush(data: &Path) {
    let mut unwritten = UNWRITTEN.lock().unwrap_or_else(|p| p.into_inner());
    if !unwritten.iter().any(|(of, ..)| of == data) {
        return;
    }
    let file = notes(data);
    // Between programs; the mutex above is between the threads of this one.
    let Ok(_held) = crate::lock::lock_blocking(&file.with_extension("lock")) else {
        return;
    };
    let Some(old) = noted(data) else {
        return; // Never written over what could not be read.
    };
    // Each note's lines. A time whose mark an older program cut away is dropped.
    let mut entries: Vec<String> = Vec::new();
    for line in old.lines() {
        match (line.starts_with('@'), entries.last_mut()) {
            (false, _) => entries.push(format!("{line}\n")),
            (true, Some(entry)) => *entry += &format!("{line}\n"),
            (true, None) => {}
        }
    }
    let new = unwritten.iter().filter(|(of, ..)| of == data);
    entries.extend(new.map(|(_, mark, at)| format!("{mark}\n@{at}\n")));
    let out = entries[entries.len().saturating_sub(NOTES)..].concat();
    let tmp = file.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, out).is_ok() && std::fs::rename(&tmp, file).is_ok() {
        unwritten.retain(|(of, ..)| of != data);
    }
}

/// The `promptSource`s of a prompt a person gave: typed, one that waited and then started a turn,
/// and the offered line they took. Another one is not read.
const PERSONS: [&str; 3] = ["typed", "queued", "suggestion_accepted"];

/// What an entry of the transcript says a person typed: a prompt, or a line queued behind a
/// running turn. `None` for everything the harness or a headless caller wrote.
fn typed_in(e: &Value) -> Option<Typed> {
    if e["isSidechain"] == true || e["isMeta"] == true {
        return None;
    }
    let content = match e["type"].as_str()? {
        "user"
            if e["origin"]["kind"] == "human"
                && PERSONS.iter().any(|s| e["promptSource"] == *s) =>
        {
            if e["entrypoint"].as_str().is_some_and(|p| p != "cli") {
                return None;
            }
            &e["message"]["content"]
        }
        "attachment" => {
            let a = &e["attachment"];
            if a["type"] != "queued_command"
                || a["commandMode"] != "prompt"
                || a["origin"]["kind"] != "human"
            {
                return None;
            }
            &a["prompt"]
        }
        _ => return None,
    };
    let text = match content.as_str() {
        Some(t) => t.to_string(),
        None => content
            .as_array()?
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    let at = (e["timestamp"].as_str())
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&Utc))
        .filter(|at| *at <= Utc::now());
    Some(Typed { text, at })
}

/// Whether `text` is a person's words to the agent: no ring, no command of the program's own,
/// nothing the fleet typed.
fn persons(text: &str, noted: &str) -> bool {
    let text = text.trim();
    !(text.is_empty()
        || text.starts_with('/')
        || text.starts_with("<command-")
        || text.starts_with("<local-command")
        || text.starts_with("<bash-")
        || text.starts_with("[Request interrupted")
        || crate::tell::doorbell_id(text).is_some()
        || noted.lines().any(|m| m == mark(text)))
}

/// What a person typed in `transcript` since byte `from`, and where the read ended. With no
/// `from` it reads from the prompt of the turn that just ended, so that a session taken up
/// again is not read twice. `None` when the file cannot be read, or the fleet's notes cannot:
/// then no line can be told to be the person's.
pub fn since(data: &Path, transcript: &Path, from: Option<u64>) -> Option<(Vec<Typed>, u64)> {
    let mut f = std::fs::File::open(transcript).ok()?;
    let length = f.metadata().ok()?.len();
    let from = from.filter(|at| *at <= length);
    let start = from.unwrap_or(0).max(length.saturating_sub(TAIL));
    f.seek(std::io::SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).ok()?;
    // A line still being written is read next time.
    let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let text = String::from_utf8_lossy(&bytes[..whole]);
    let entries: Vec<Value> = text
        .lines()
        .filter(|l| l.contains("\"user\"") || l.contains("queued_command"))
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let first = match from {
        Some(_) => 0,
        None => entries
            .iter()
            .rposition(crate::shown::is_prompt)
            .unwrap_or(0),
    };
    let noted = noted(data)?;
    let typed = entries[first..]
        .iter()
        .filter_map(typed_in)
        .filter(|t| persons(&t.text, &noted))
        .collect();
    Some((typed, start + whole as u64))
}

/// How far the transcript of one agent was read.
#[derive(serde::Serialize, serde::Deserialize)]
struct Cursor {
    transcript: PathBuf,
    at: u64,
}

/// Where `file` says `transcript` was read up to.
pub fn read_up_to(file: &Path, transcript: &Path) -> Option<u64> {
    let read: Cursor = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    (read.transcript == transcript).then_some(read.at)
}

/// How long the cursor of an agent that reads no more is left.
const UNUSED: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);

/// Removes the cursors beside `file` that nothing wrote for [`UNUSED`].
fn prune(file: &Path) {
    let dir = file.parent().and_then(|d| std::fs::read_dir(d).ok());
    for entry in dir.into_iter().flatten().flatten() {
        let age = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| at.elapsed().ok());
        if age.is_some_and(|a| a > UNUSED) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Keeps in `file` that `transcript` was read up to `at`.
pub fn save_read(file: &Path, transcript: &Path, at: u64) {
    let read = Cursor {
        transcript: transcript.into(),
        at,
    };
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::File::create(file))
        .and_then(|mut f| f.write_all(&serde_json::to_vec(&read)?));
    let _ = written;
    prune(file);
}

#[cfg(test)]
pub(crate) mod tests;
