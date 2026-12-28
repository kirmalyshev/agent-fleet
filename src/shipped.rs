//! `brief.md` and `coordinator.md` are a machine's own once `init` wrote them, so an upgrade
//! leaves the old text in place (#1469). This tells when a copy is behind; it writes neither.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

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
pub(crate) fn blocks(text: &str) -> Vec<String> {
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

fn behind(text: &Text, copy: &str, left: &BTreeSet<String>) -> Option<Behind> {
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
    let lacks = lacking(text.now, copy)
        .iter()
        .filter(|block| !left.contains(&hash(block.as_bytes())))
        .count();
    (lacks > 0).then_some(Behind::Lacks(lacks))
}

/// The blocks of `now` that `copy` does not have.
fn lacking(now: &str, copy: &str) -> Vec<String> {
    // Spaced, so that a block is found only between words.
    let spaced = |s: &str| format!(" {} ", s.split_whitespace().collect::<Vec<_>>().join(" "));
    let has = spaced(copy);
    let mut out = blocks(now);
    out.retain(|block| !has.contains(&spaced(block)));
    out
}

/// A shipped passage a copy lacks on purpose (#2581), by its hash: one that is new, or that the
/// shipped text words anew, has another and is named again.
#[derive(Debug, Serialize, Deserialize)]
struct LeftOut {
    passage: String,
    why: String,
    by: String,
    at: String,
}

/// The passages left out, by file name.
type LeftOuts = BTreeMap<String, Vec<LeftOut>>;

fn left_out_path(dir: &Path) -> PathBuf {
    dir.join("shipped-left-out.json")
}

fn left_outs(dir: &Path) -> Result<LeftOuts> {
    let path = left_out_path(dir);
    match std::fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("read {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LeftOuts::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Records that the passages `dir`'s copy of `name` lacks now are left out on purpose, and
/// returns those it recorded: none when each was already.
pub fn leave_out(dir: &Path, name: &str, why: &str, by: &str, at: &str) -> Result<Vec<String>> {
    let text = TEXTS
        .iter()
        .find(|t| t.name == name)
        .with_context(|| format!("{name} is no text the fleet ships"))?;
    if why.trim().is_empty() {
        bail!("--why is empty");
    }
    let path = dir.join(name);
    let copy =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    if behind(text, &copy, &BTreeSet::new()) == Some(Behind::Old) {
        bail!(
            "{} is an older shipped text, unedited: nothing was left out of it on purpose",
            path.display()
        );
    }
    // A file that does not read is not written over.
    let mut all = left_outs(dir)?;
    let marked = all.entry(name.to_string()).or_default();
    let mut new = lacking(text.now, &copy);
    new.retain(|block| {
        let passage = hash(block.as_bytes());
        !marked.iter().any(|m| m.passage == passage)
    });
    marked.extend(new.iter().map(|block| LeftOut {
        passage: hash(block.as_bytes()),
        why: why.to_string(),
        by: by.to_string(),
        at: at.to_string(),
    }));
    if !new.is_empty() {
        std::fs::write(left_out_path(dir), serde_json::to_vec_pretty(&all)?)
            .with_context(|| format!("write {}", left_out_path(dir).display()))?;
    }
    Ok(new)
}

/// Writes the present text over each copy in `dir` that is byte for byte a text once shipped,
/// so that nothing of the person's is in it (#2823), and returns one line for each.
pub fn renew(dir: &Path) -> Vec<String> {
    renew_of(&TEXTS, dir)
}

fn renew_of(texts: &[Text], dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for copy in stale_of(texts, dir)
        .into_iter()
        .filter(|s| s.behind == Behind::Old)
    {
        let Some(text) = texts.iter().find(|t| t.name == copy.name) else {
            continue;
        };
        let tmp = copy.path.with_extension("renewing");
        let written =
            std::fs::write(&tmp, text.now).and_then(|()| std::fs::rename(&tmp, &copy.path));
        out.push(match written {
            Ok(()) => format!(
                "{} was never edited: renewed to this program's text; {}",
                copy.path.display(),
                copy.after
            ),
            Err(e) => format!("{} was not renewed: {e}", copy.path.display()),
        });
    }
    out
}

/// What `agent-fleet rules` says of the copy of each text in `dir`: its name, whether there is
/// one and it was edited (`None`: no copy), and how many passages of the program's text an
/// edited one lacks.
pub fn copies(dir: &Path) -> Vec<(&'static str, Option<bool>, usize)> {
    let stale = stale(dir);
    TEXTS
        .iter()
        .map(|text| {
            let found = stale.iter().find(|s| s.name == text.name);
            let copy = std::fs::read_to_string(dir.join(text.name)).ok();
            let edited = copy
                .map(|c| c != text.now && !text.history.lines().any(|l| l == hash(c.as_bytes())));
            let lacks = match found.map(|s| &s.behind) {
                Some(Behind::Lacks(n)) => *n,
                _ => 0,
            };
            (text.name, edited, lacks)
        })
        .collect()
}

/// The copies in the config dir that are behind or do not read. A missing one is not: the
/// shipped text is used for it.
pub fn stale(dir: &Path) -> Vec<Stale> {
    stale_of(&TEXTS, dir)
}

fn stale_of(texts: &[Text], dir: &Path) -> Vec<Stale> {
    // A list that does not read leaves nothing out: the passages are named again.
    let left = left_outs(dir).unwrap_or_default();
    texts
        .iter()
        .filter_map(|text| {
            let path = dir.join(text.name);
            let behind = match std::fs::read_to_string(&path) {
                Ok(copy) => {
                    let of = left.get(text.name).into_iter().flatten();
                    behind(text, &copy, &of.map(|m| m.passage.clone()).collect())?
                }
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
                "{n} blocks of the shipped text are not in yours. Compare: new=$(mktemp -d) && AGENT_FLEET_CONFIG_DIR=\"$new\" agent-fleet init >/dev/null && diff -u {path} \"$new/{name}\" ; merge by hand and keep your own edits. Left out on purpose: agent-fleet --instance {instance} doctor --left-out {name} --why \"…\""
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

    /// #2581: what was left out is not named again; a passage the shipped text adds or words
    /// anew is.
    #[test]
    fn a_passage_left_out_is_said_once() {
        let d = tempfile::tempdir().unwrap();
        let name = "coordinator.md";
        let now = crate::setup::COORDINATOR;
        let gone = blocks(now).into_iter().max_by_key(|b| b.len()).unwrap();
        let copy = blocks(now)
            .into_iter()
            .filter(|b| *b != gone)
            .collect::<Vec<_>>()
            .join("\n\n");
        std::fs::write(d.path().join(name), &copy).unwrap();
        assert_eq!(stale(d.path()).len(), 1);
        let marked = leave_out(d.path(), name, "on purpose", "a person", "now").unwrap();
        assert_eq!(marked, std::slice::from_ref(&gone));
        assert!(stale(d.path()).is_empty());
        assert!(
            leave_out(d.path(), name, "again", "a person", "now")
                .unwrap()
                .is_empty()
        );
        // Another passage goes missing: that one is named.
        let less = copy.split_once("\n\n").unwrap().1;
        std::fs::write(d.path().join(name), less).unwrap();
        assert_eq!(stale(d.path()).len(), 1);
        // A list that does not read silences nothing and is not written over.
        std::fs::write(d.path().join(name), &copy).unwrap();
        std::fs::write(left_out_path(d.path()), "{").unwrap();
        assert_eq!(stale(d.path()).len(), 1);
        assert!(leave_out(d.path(), name, "why", "a person", "now").is_err());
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
        assert_eq!(behind(&text, NOW, &BTreeSet::new()), None);
        assert_eq!(behind(&text, OLD, &BTreeSet::new()), Some(Behind::Old));
        assert_eq!(
            behind(&text, "# Rules\n\n- My own rule.\n", &BTreeSet::new()),
            Some(Behind::Lacks(2))
        );
        // Rewrapped, and with lines of its own: nothing shipped is missing.
        let mine = "# Rules\n\n- Say what you did.\n- Name the agents\n  you started.\nAnd mine.\n";
        assert_eq!(behind(&text, mine, &BTreeSet::new()), None);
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

    #[test]
    fn only_a_copy_nobody_edited_is_renewed() {
        let dir = tempfile::tempdir().unwrap();
        // The first text ever shipped is not at hand as bytes; a present one stays as it is.
        std::fs::write(dir.path().join("brief.md"), crate::setup::BRIEF).unwrap();
        std::fs::write(dir.path().join("coordinator.md"), "mine").unwrap();
        assert!(renew(dir.path()).is_empty());
        let kept = std::fs::read_to_string(dir.path().join("coordinator.md")).unwrap();
        assert_eq!(kept, "mine");
        let lines = copies(dir.path());
        assert_eq!((lines[0].0, lines[0].1), ("brief.md", Some(false)));
        assert!(lines[1].1 == Some(true) && lines[1].2 > 0, "{lines:?}");
        std::fs::remove_file(dir.path().join("brief.md")).unwrap();
        assert_eq!(copies(dir.path())[0].1, None);
    }

    #[test]
    fn a_text_once_shipped_is_renewed_and_one_changed_byte_keeps_it() {
        let history: &'static str = Box::leak(hash(b"old\n").into_boxed_str());
        let texts = [Text {
            name: "brief.md",
            now: "new\n",
            history,
            after: "",
        }];
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("brief.md");
        for (had, has) in [("old!\n", "old!\n"), ("old\n", "new\n")] {
            std::fs::write(&copy, had).unwrap();
            let said = renew_of(&texts, dir.path());
            assert_eq!(std::fs::read_to_string(&copy).unwrap(), has);
            assert_eq!(said.is_empty(), had == has, "{said:?}");
        }
    }
}
