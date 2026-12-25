//! #1956: a plain copy of a connected repository in an ended session's scratchpad (an export or a
//! review's copy, with no `.git`) holds nothing unique when every file in it is the same as in one
//! pushed commit; files may be missing, and regenerable directories added. Such a copy goes as a
//! clone does. A directory that looks like a copy and has an added or changed file is kept, and
//! the file named. Nothing is written into the repository asked: its files are only hashed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::{Keep, ask};

const REGENERABLE: [&str; 3] = ["target", "node_modules", ".venv"];
/// How many of the newest remote commits a copy is compared with, after the ones named.
const RECENT: &str = "200";
/// How many added or changed files a keep names.
const NAMED: usize = 3;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    File {
        exec: bool,
    },
    Link,
    /// A repository's `.git`, a socket, a name that is not UTF-8: never in a commit.
    Other,
}

struct Entry {
    /// From the scratchpad, `/` between the parts.
    rel: String,
    path: PathBuf,
    kind: Kind,
}

/// Every file under `dir`. A repository in it is one entry, its `.git`: git judges it.
fn list(dir: &Path, rel: &str, out: &mut Vec<Entry>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let (path, name, meta) = (e.path(), e.file_name(), e.metadata()?);
        let utf8 = name.to_str().is_some();
        let mut rel = format!("{rel}{}", name.to_string_lossy());
        let kind = if !utf8 || name == ".git" {
            Kind::Other
        } else if meta.is_dir() {
            if std::fs::symlink_metadata(path.join(".git")).is_err() {
                list(&path, &format!("{rel}/"), out)?;
                continue;
            }
            rel.push_str("/.git");
            Kind::Other
        } else if meta.is_file() {
            Kind::File {
                exec: meta.permissions().mode() & 0o100 != 0,
            }
        } else if meta.is_symlink() {
            Kind::Link
        } else {
            Kind::Other
        };
        out.push(Entry { rel, path, kind });
    }
    Ok(())
}

/// The outermost directory of a regenerable name that `rel` is in.
fn regenerable_dir(rel: &str) -> Option<&str> {
    rel.match_indices('/').map(|(i, _)| &rel[..i]).find(|p| {
        p.rsplit('/')
            .next()
            .is_some_and(|d| REGENERABLE.contains(&d))
    })
}

/// A commit's files: path to mode and blob.
type Tree = BTreeMap<String, (String, String)>;

struct Repo<'a> {
    dir: &'a Path,
    tip: String,
    hashes: HashMap<PathBuf, String>,
}

impl Repo<'_> {
    async fn tree(&self, commit: &str) -> Result<Tree, Keep> {
        let args = [
            "--no-replace-objects",
            "ls-tree",
            "-r",
            "-z",
            "--full-tree",
            commit,
        ];
        Ok(ask(self.dir, &args)
            .await?
            .split('\0')
            .filter_map(|l| {
                let (meta, path) = l.split_once('\t')?;
                let mut meta = meta.split(' ');
                let (mode, oid) = (meta.next()?, meta.nth(1)?);
                Some((path.to_string(), (mode.to_string(), oid.to_string())))
            })
            .collect())
    }

    /// Whether `e`, at `rel` of the copy, is the file `tree` holds there.
    async fn same(&mut self, tree: &Tree, rel: &str, e: &Entry) -> Result<bool, Keep> {
        let Some((mode, oid)) = tree.get(rel) else {
            return Ok(false);
        };
        match e.kind {
            Kind::File { exec } if mode == if exec { "100755" } else { "100644" } => {
                if !self.hashes.contains_key(&e.path) {
                    let Some(path) = e.path.to_str() else {
                        return Ok(false);
                    };
                    // The bytes as they are: no filter of the repository runs.
                    let args = ["hash-object", "--no-filters", "--", path];
                    let hash = ask(self.dir, &args).await?.trim().to_string();
                    self.hashes.insert(e.path.clone(), hash);
                }
                Ok(self.hashes.get(&e.path) == Some(oid))
            }
            Kind::Link if mode == "120000" => {
                let to = std::fs::read_link(&e.path).map_err(Keep::unproven)?;
                let args = ["--no-replace-objects", "cat-file", "blob", oid];
                Ok(to.to_str() == Some(ask(self.dir, &args).await?.as_str()))
            }
            _ => Ok(false),
        }
    }

    /// Whether the directory holding `entries` (its path from the scratchpad is `under`) looks
    /// like a copy of `commit`: at least two files the same, and they are half of the
    /// directory's or half of the commit's.
    async fn looks_like(
        &mut self,
        commit: &str,
        under: &str,
        entries: &[&Entry],
    ) -> Result<bool, Keep> {
        let tree = self.tree(commit).await?;
        let (mut files, mut same) = (0, 0);
        for e in entries {
            let rel = &e.rel[under.len()..];
            if regenerable_dir(rel).is_some() {
                continue;
            }
            files += 1;
            same += usize::from(self.same(&tree, rel, e).await?);
        }
        Ok(same >= 2 && (same * 2 >= files || same * 2 >= tree.len()))
    }

    /// The added and changed files of the copy against `commit`.
    async fn differs(
        &mut self,
        commit: &str,
        under: &str,
        entries: &[&Entry],
    ) -> Result<Vec<String>, Keep> {
        let tree = self.tree(commit).await?;
        let mut out = Vec::new();
        for e in entries {
            let rel = &e.rel[under.len()..];
            // A directory of such a name the commit has files in is compared like any other.
            let extra = regenerable_dir(rel).is_some_and(|d| {
                let inside = format!("{d}/");
                !tree
                    .range(inside.clone()..)
                    .next()
                    .is_some_and(|(p, _)| p.starts_with(&inside))
            });
            if !extra && !self.same(&tree, rel, e).await? {
                out.push(rel.to_string());
            }
        }
        Ok(out)
    }

    /// The pushed commits `text` names.
    async fn named(&self, text: &str) -> Result<Vec<String>, Keep> {
        let words: BTreeSet<&str> = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| {
                (7..=40).contains(&w.len())
                    && w.bytes().all(|b| b.is_ascii_hexdigit())
                    && w.bytes().any(|b| b.is_ascii_digit())
            })
            .collect();
        let mut out = Vec::new();
        for w in words.into_iter().take(50) {
            let commit = format!("{w}^{{commit}}");
            // A word that names no commit here is just a word.
            let Ok(oid) = ask(self.dir, &["rev-parse", "--verify", "-q", &commit]).await else {
                continue;
            };
            let oid = oid.trim().to_string();
            let args = [
                "for-each-ref",
                "--count=1",
                "--contains",
                &oid,
                "refs/remotes",
            ];
            if !ask(self.dir, &args).await?.trim().is_empty() {
                out.push(oid);
            }
        }
        Ok(out)
    }
}

/// What a session wrote about its copy: the copy's name, and the small files beside it and at
/// the top of the scratchpad.
fn notes(pad: &Path, copy: &Path) -> String {
    let mut text = copy
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let beside = copy.parent().filter(|p| p.starts_with(pad) && *p != pad);
    for dir in std::iter::once(pad).chain(beside) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= 64 * 1024)
                && let Ok(s) = std::fs::read_to_string(e.path())
            {
                text.push('\n');
                text.push_str(&s);
            }
        }
    }
    text
}

/// Each copy in `pad` of one of `repos` (connected checkouts) that is proven to hold nothing
/// unique, or the first that is not.
pub(super) async fn prove(pad: &Path, repos: &[PathBuf]) -> Result<Vec<PathBuf>, (PathBuf, Keep)> {
    let at_pad = |why: Keep| (pad.to_path_buf(), why);
    let mut known = Vec::new();
    for dir in repos.iter().filter(|d| d.is_dir()) {
        let head = ["rev-parse", "--verify", "-q", "origin/HEAD^{commit}"];
        let tip = match ask(dir, &head).await {
            Ok(tip) => tip,
            Err(_) => ask(dir, &["rev-list", "--remotes", "--max-count=1"])
                .await
                .map_err(at_pad)?,
        };
        let tip = tip.trim().to_string();
        if !tip.is_empty() {
            known.push(Repo {
                dir,
                tip,
                hashes: HashMap::new(),
            });
        }
    }
    // A scratchpad that is a repository itself is git's to judge.
    if known.is_empty() || std::fs::symlink_metadata(pad.join(".git")).is_ok() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    list(pad, "", &mut entries).map_err(|e| at_pad(Keep::unproven(e)))?;
    let mut copies = Vec::new();
    // Outermost first: inside a copy nothing is looked for.
    let mut todo = vec![(String::new(), entries.iter().collect::<Vec<_>>())];
    while let Some((under, inside)) = todo.pop() {
        // Through its parts: `join("")` would leave a slash at the end.
        let at: PathBuf = pad.join(&under).components().collect();
        let fail = |why: Keep| (at.clone(), why);
        let text = notes(pad, &at);
        let (mut like, mut proven) = (false, false);
        let mut closest: Option<Vec<String>> = None;
        for repo in &mut known {
            let named = repo.named(&text).await.map_err(fail)?;
            let mut looks = false;
            for c in std::iter::once(&repo.tip.clone()).chain(&named) {
                if repo.looks_like(c, &under, &inside).await.map_err(fail)? {
                    looks = true;
                    break;
                }
            }
            if !looks {
                continue;
            }
            like = true;
            let recent = ["rev-list", "--remotes", &format!("--max-count={RECENT}")];
            let recent = ask(repo.dir, &recent).await.map_err(fail)?;
            let mut seen = BTreeSet::new();
            for c in named.iter().map(String::as_str).chain(recent.lines()) {
                if !seen.insert(c) {
                    continue;
                }
                let differs = repo.differs(c, &under, &inside).await.map_err(fail)?;
                proven = differs.is_empty();
                if closest.as_ref().is_none_or(|b| differs.len() < b.len()) {
                    closest = Some(differs);
                }
                if proven {
                    break;
                }
            }
            if proven {
                break;
            }
        }
        if proven {
            copies.push(at);
        } else if like {
            let mut files = closest.unwrap_or_default();
            files.sort();
            let more = match files.len().saturating_sub(NAMED) {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            files.truncate(NAMED);
            return Err(fail(Keep::work(format!(
                "a copy of a connected repository, added or changed: {}{more}",
                files.join(", ")
            ))));
        } else {
            let mut dirs: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
            for e in inside {
                if let Some((dir, _)) = e.rel[under.len()..].split_once('/')
                    && !REGENERABLE.contains(&dir)
                {
                    dirs.entry(dir).or_default().push(e);
                }
            }
            todo.extend(dirs.into_iter().map(|(d, es)| (format!("{under}{d}/"), es)));
        }
    }
    Ok(copies)
}
