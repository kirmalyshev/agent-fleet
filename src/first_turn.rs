//! Whether an agent's own session file holds the first message that named its brief (#3290):
//! the proof that does not hang on the moment the screen is looked at.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::program::start::{BRIEF_MARK, SessionFile};

/// The most of one session file that is read: a program's own instructions stand before the
/// first message, and they can be long.
const READ: u64 = 1 << 20;

/// What to look for, and where.
pub(crate) struct Watch {
    pub files: SessionFile,
    /// The program's own folder, the tree it runs in, and the brief's file.
    pub root: PathBuf,
    pub tree: String,
    pub brief: String,
}

impl Watch {
    /// Whether a session file holds, as a user's message written since `since`, the line that
    /// names this agent's brief. Nothing of a file is kept or said; one that cannot be read
    /// proves nothing.
    pub(crate) fn shows(&self, since: DateTime<Utc>) -> bool {
        // A program may stamp in whole seconds.
        let from = since - chrono::Duration::seconds(1);
        (self.files.folders)(&self.root, &self.tree, since)
            .iter()
            .flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten())
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|x| x == "jsonl"))
            .filter(|path| written_since(path, from))
            .any(|path| self.line_in(&path, from))
    }

    fn line_in(&self, path: &Path, from: DateTime<Utc>) -> bool {
        let Ok(file) = std::fs::File::open(path) else {
            return false;
        };
        BufReader::new(file.take(READ))
            .split(b'\n')
            .map_while(Result::ok)
            .filter_map(|line| String::from_utf8(line).ok())
            .filter(|line| line.contains(BRIEF_MARK))
            .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
            .any(|entry| {
                let stamped = entry["timestamp"]
                    .as_str()
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok());
                stamped.is_some_and(|t| t >= from)
                    && (self.files.said)(&entry).is_some_and(|said| self.names_the_brief(said))
            })
    }

    /// A message's `content`: one text, or blocks with one each.
    fn names_the_brief(&self, content: &Value) -> bool {
        let names = |text: &str| text.contains(&self.brief) && text.contains(BRIEF_MARK);
        match content.as_str() {
            Some(text) => names(text),
            None => content
                .as_array()
                .into_iter()
                .flatten()
                .any(|block| block["text"].as_str().is_some_and(names)),
        }
    }
}

fn written_since(path: &Path, from: DateTime<Utc>) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|at| DateTime::<Utc>::from(at) >= from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::Program;
    use serde_json::json;

    /// A space and a quote: the file holds the path JSON-escaped.
    const BRIEF: &str = "/a \"s\" b/brief/brief.md";

    fn watch(kind: &str, root: &Path) -> Watch {
        Watch {
            files: Program::of(kind).unwrap().start.session_file.unwrap(),
            root: root.into(),
            tree: "/no/such/tree".into(),
            brief: BRIEF.into(),
        }
    }

    fn entry(kind: &str, role: &str, at: DateTime<Utc>, text: &str) -> String {
        let at = at.to_rfc3339();
        match kind {
            "claude" => json!({ "type": role, "timestamp": at,
                "message": { "role": role, "content": text } }),
            _ => json!({ "type": "response_item", "timestamp": at, "payload": {
                "type": "message", "role": role,
                "content": [{ "type": "input_text", "text": text }] } }),
        }
        .to_string()
    }

    /// The line counts only as a user's message of this agent, written since its start, and is
    /// found behind 100 KiB of a program's own instructions.
    #[test]
    fn the_session_file_proves_this_agents_own_first_message_only() {
        let since = Utc::now();
        let line = crate::program::start::brief_line(Path::new(BRIEF), "w");
        let other = crate::program::start::brief_line(Path::new("/t/brief/brief.md"), "w");
        let before = since - chrono::Duration::minutes(1);
        for kind in ["claude", "codex"] {
            let dir = tempfile::tempdir().unwrap();
            let watch = watch(kind, dir.path());
            let folder = (watch.files.folders)(dir.path(), &watch.tree, since).remove(0);
            assert!(!watch.shows(since), "{kind}: no file");
            std::fs::create_dir_all(&folder).unwrap();
            let file = folder.join("a.jsonl");
            let long = json!({ "type": "session_meta", "x": "y".repeat(100 << 10) });
            let shows = |last: String| {
                std::fs::write(&file, format!("{long}\n{last}\n")).unwrap();
                watch.shows(since)
            };
            assert!(shows(entry(kind, "user", since, &line)), "{kind}");
            assert!(!shows(entry(kind, "assistant", since, &line)), "{kind}");
            assert!(!shows(entry(kind, "user", since, &other)), "{kind}");
            assert!(!shows(entry(kind, "user", before, &line)), "{kind}");
            assert!(!shows(format!("{}{line}", "z".repeat(1 << 20))), "{kind}");
        }
    }
}
