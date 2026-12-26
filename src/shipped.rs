//! `brief.md` and `coordinator.md` are a machine's own once `init` wrote them, so an upgrade
//! leaves the old text in place (#1469). This tells when a copy is behind; it writes neither.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::hub::{FNV_START, fnv1a};

/// A text `init` writes, and the hash of each version of it that was ever shipped, oldest
/// first. A test fails until a new version's line is appended.
struct Text {
    name: &'static str,
    now: &'static str,
    history: &'static str,
    /// What brings a new copy into use.
    after: &'static str,
}

const TEXTS: [Text; 2] = [
    Text {
        name: "brief.md",
        now: crate::setup::BRIEF,
        history: include_str!("../docs/shipped/brief.md.history"),
        after: "agents spawned from then on get it",
    },
    Text {
        name: "coordinator.md",
        now: crate::setup::COORDINATOR,
        history: include_str!("../docs/shipped/coordinator.md.history"),
        after: "then restart or rotate the coordinator",
    },
];

/// What `doctor`, `init` and the tick say a copy is, when it is not as good as the shipped text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Behind {
    /// Byte for byte an older shipped text: nothing of the person's is in it.
    Old,
    /// Edited, and this many blocks of the shipped text are not in it.
    Lacks(usize),
    Unread(String),
}

#[derive(Debug, Clone)]
pub struct Stale {
    pub path: PathBuf,
    name: &'static str,
    behind: Behind,
    /// The shipped text's hash: what was told is told once for each.
    shipped: String,
    after: &'static str,
}

fn hash(text: &[u8]) -> String {
    format!("{:016x}", fnv1a(FNV_START, text))
}

/// The paragraphs, headings and list items of `text`, each as one line, so that rewrapping
/// changes none.
fn blocks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut block = Vec::new();
    for line in text.lines().map(str::trim) {
        let item = line.starts_with("- ")
            || line.starts_with("* ")
            || line
                .split_once(". ")
                .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if line.is_empty() || item || line.starts_with('#') {
            out.push(std::mem::take(&mut block));
        }
        block.extend(line.split_whitespace());
        if line.starts_with('#') {
            out.push(std::mem::take(&mut block));
        }
    }
    out.push(block);
    out.into_iter()
        .filter(|words| !words.is_empty())
        .map(|words| words.join(" "))
        .collect()
}

fn behind(text: &Text, copy: &str) -> Option<Behind> {
    if copy == text.now {
        return None;
    }
    let is_shipped = text
        .history
        .lines()
        .any(|line| line == hash(copy.as_bytes()));
    if is_shipped {
        return Some(Behind::Old);
    }
    // Spaced, so that a block is found only between words.
    let spaced = |s: &str| format!(" {} ", s.split_whitespace().collect::<Vec<_>>().join(" "));
    let has = spaced(copy);
    let lacks = blocks(text.now)
        .iter()
        .filter(|block| !has.contains(&spaced(block)))
        .count();
    (lacks > 0).then_some(Behind::Lacks(lacks))
}

/// The copies in the config dir that are behind or do not read. A missing one is not: the
/// shipped text is used for it.
pub fn stale(dir: &Path) -> Vec<Stale> {
    TEXTS
        .iter()
        .filter_map(|text| {
            let path = dir.join(text.name);
            let behind = match std::fs::read_to_string(&path) {
                Ok(copy) => behind(text, &copy)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                Err(e) => Behind::Unread(e.to_string()),
            };
            Some(Stale {
                path,
                name: text.name,
                behind,
                shipped: hash(text.now.as_bytes()),
                after: text.after,
            })
        })
        .collect()
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

impl Stale {
    /// What is wrong and the command for it, without the path.
    pub fn detail(&self, instance: &str) -> String {
        let (path, name) = (quoted(&self.path), self.name);
        match &self.behind {
            Behind::Old => format!(
                "an older shipped text, unedited. For the new one: mv {path} {} && agent-fleet --instance {instance} init ({})",
                quoted(&self.path.with_extension("md.old")),
                self.after,
            ),
            Behind::Lacks(n) => format!(
                "{n} blocks of the shipped text are not in yours. Compare: new=$(mktemp -d) && AGENT_FLEET_CONFIG_DIR=\"$new\" agent-fleet init >/dev/null && diff -u {path} \"$new/{name}\" ; merge by hand and keep your own edits"
            ),
            Behind::Unread(why) => format!("cannot be read: {why}"),
        }
    }

    pub fn line(&self, instance: &str) -> String {
        format!("{}: {}", self.path.display(), self.detail(instance))
    }
}

/// Where the tick keeps what it told: the shipped text's hash, by file name.
fn told_path(dir: &Path) -> PathBuf {
    dir.join("shipped-told.json")
}

/// What was told before; a file that is missing or does not read says nothing was.
fn told(dir: &Path) -> BTreeMap<String, String> {
    std::fs::read(told_path(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The copies the tick has not told of since this text was shipped. One that does not read is
/// `doctor`'s to say.
pub fn untold(dir: &Path) -> Vec<Stale> {
    let told = told(dir);
    stale(dir)
        .into_iter()
        .filter(|s| !matches!(s.behind, Behind::Unread(_)))
        .filter(|s| told.get(s.name) != Some(&s.shipped))
        .collect()
}

pub fn mark_told(dir: &Path, said: &[Stale]) -> std::io::Result<()> {
    if said.is_empty() {
        return Ok(());
    }
    let mut told = told(dir);
    told.extend(said.iter().map(|s| (s.name.to_string(), s.shipped.clone())));
    std::fs::write(told_path(dir), serde_json::to_vec(&told)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new version of either text cannot merge without its line. The command in the message
    /// appends it; no line is ever rewritten.
    #[test]
    fn each_shipped_text_is_the_last_line_of_its_history() {
        for text in &TEXTS {
            let now = hash(text.now.as_bytes());
            if text.history.lines().last() == Some(now.as_str()) {
                continue;
            }
            let file = format!(
                "{}/docs/shipped/{}.history",
                env!("CARGO_MANIFEST_DIR"),
                text.name
            );
            if std::env::var_os("AGENT_FLEET_SHIPPED_APPEND").is_some() {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&file)
                    .unwrap();
                writeln!(f, "{now}").unwrap();
                continue;
            }
            panic!(
                "the shipped {} changed: run `AGENT_FLEET_SHIPPED_APPEND=1 cargo test shipped` and commit docs/shipped/",
                text.name
            );
        }
    }

    const OLD: &str = "# Rules\n\n- Say what you did.\n";
    const NOW: &str = "# Rules\n\n- Say what you did.\n- Name the agents you\n  started.\n";

    fn text(history: &[&str]) -> Text {
        Text {
            name: "brief.md",
            now: NOW,
            history: Box::leak(
                history
                    .iter()
                    .map(|v| format!("{}\n", hash(v.as_bytes())))
                    .collect::<String>()
                    .into_boxed_str(),
            ),
            after: "",
        }
    }

    #[test]
    fn a_copy_is_current_old_or_lacks_blocks_of_the_shipped_text() {
        let text = text(&[OLD, NOW]);
        assert_eq!(behind(&text, NOW), None);
        assert_eq!(behind(&text, OLD), Some(Behind::Old));
        assert_eq!(
            behind(&text, "# Rules\n\n- My own rule.\n"),
            Some(Behind::Lacks(2))
        );
        // Rewrapped, and with lines of its own: nothing shipped is missing.
        let mine = "# Rules\n\n- Say what you did.\n- Name the agents\n  you started.\nAnd mine.\n";
        assert_eq!(behind(&text, mine), None);
    }

    #[test]
    fn the_tick_tells_once_for_each_shipped_text_and_writes_neither_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(untold(dir.path()).is_empty(), "no copy, nothing to say");
        let path = dir.path().join("coordinator.md");
        std::fs::write(&path, "my own coordinator\n").unwrap();
        let said = untold(dir.path());
        assert_eq!(said.len(), 1);
        assert!(said[0].line("default").contains("keep your own edits"));
        mark_told(dir.path(), &said).unwrap();
        assert!(untold(dir.path()).is_empty());
        assert_eq!(stale(dir.path()).len(), 1, "doctor still says it");
        // Told of an earlier text: told again.
        std::fs::write(told_path(dir.path()), r#"{"coordinator.md":"0"}"#).unwrap();
        assert_eq!(untold(dir.path()).len(), 1);
        std::fs::write(told_path(dir.path()), "not json").unwrap();
        assert_eq!(untold(dir.path()).len(), 1);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "my own coordinator\n"
        );
    }

    #[test]
    fn a_copy_that_does_not_read_is_for_doctor_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("brief.md"), [0xff, 0xfe]).unwrap();
        assert!(untold(dir.path()).is_empty());
        let said = stale(dir.path());
        assert!(said[0].detail("default").starts_with("cannot be read"));
    }
}
