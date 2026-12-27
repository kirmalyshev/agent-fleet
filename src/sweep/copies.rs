//! #1956: a plain copy of a connected repository in an ended session's scratchpad (an export or a
//! review's copy, with no `.git`) holds nothing unique when every file in it is the same as in one
//! pushed commit; files may be missing, and regenerable directories added. Such a copy goes as a
//! clone does. A directory that looks like a copy and has an added or changed file is kept, and
//! the file named. Nothing is written into the repository asked: its files are only hashed.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::AsyncWriteExt;

use super::{Keep, REGENERABLE, ask};

/// How many of the newest remote commits a copy is compared with, after the ones named. A test
/// makes its older commits fall out of it.
const RECENT: usize = if cfg!(test) { 3 } else { 200 };
/// How many commits named in the notes are compared with.
const MAX_NAMED: usize = 50;
/// Trees are kept while they hold fewer files than this, all together.
const TREE_FILES: usize = 500_000;
/// How many added or changed files a keep names.
const NAMED: usize = 3;

#[cfg(test)]
thread_local! {
    /// The git processes the proofs of this thread started.
    pub(super) static GITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count_git() {
    #[cfg(test)]
    GITS.with(|c| c.set(c.get() + 1));
}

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
pub(super) fn regenerable_dir(rel: &str) -> Option<&str> {
    rel.match_indices('/').map(|(i, _)| &rel[..i]).find(|p| {
        p.rsplit('/')
            .next()
            .is_some_and(|d| REGENERABLE.contains(&d))
    })
}

/// A commit's files: path to mode and blob.
type Tree = BTreeMap<String, (String, String)>;

/// What one proof has asked a repository: each thing once, however many directories ask.
struct Repo<'a> {
    dir: &'a Path,
    tip: String,
    /// Every commit on a remote-tracking ref, newest first.
    pushed: Vec<String>,
    /// Those of `pushed` that the scratchpad's notes name.
    named: Vec<String>,
    trees: HashMap<String, Arc<Tree>>,
    held: usize,
    hashes: HashMap<PathBuf, String>,
    links: HashMap<String, String>,
}

impl<'a> Repo<'a> {
    /// `None`: it has no commit on a remote-tracking ref.
    async fn open(dir: &'a Path, words: &[String]) -> Result<Option<Self>, Keep> {
        count_git();
        let pushed: Vec<String> = ask(dir, &["rev-list", "--remotes"])
            .await?
            .lines()
            .map(str::to_string)
            .collect();
        let Some(newest) = pushed.first() else {
            return Ok(None);
        };
        count_git();
        let head = ["rev-parse", "--verify", "-q", "origin/HEAD^{commit}"];
        let tip = match ask(dir, &head).await {
            Ok(tip) => tip.trim().to_string(),
            Err(_) => newest.clone(),
        };
        let named = named(&pushed, words);
        Ok(Some(Repo {
            dir,
            tip,
            pushed,
            named,
            trees: HashMap::new(),
            held: 0,
            hashes: HashMap::new(),
            links: HashMap::new(),
        }))
    }

    async fn tree(&mut self, commit: &str) -> Result<Arc<Tree>, Keep> {
        if let Some(tree) = self.trees.get(commit) {
            return Ok(tree.clone());
        }
        let args = [
            "--no-replace-objects",
            "ls-tree",
            "-r",
            "-z",
            "--full-tree",
            commit,
        ];
        count_git();
        let tree: Tree = ask(self.dir, &args)
            .await?
            .split('\0')
            .filter_map(|l| {
                let (meta, path) = l.split_once('\t')?;
                let mut meta = meta.split(' ');
                let (mode, oid) = (meta.next()?, meta.nth(1)?);
                Some((path.to_string(), (mode.to_string(), oid.to_string())))
            })
            .collect();
        let tree = Arc::new(tree);
        if self.held + tree.len() <= TREE_FILES {
            self.held += tree.len();
            self.trees.insert(commit.to_string(), tree.clone());
        }
        Ok(tree)
    }

    /// Hash each of `files` not hashed yet, in one process. The bytes as they are: no filter of
    /// the repository runs.
    async fn hash(&mut self, files: &[&Entry]) -> Result<(), Keep> {
        let (mut paths, mut input) = (Vec::new(), String::new());
        for e in files {
            // A path of two lines cannot be given: it gets no hash, and so differs.
            if let Some(path) = e.path.to_str()
                && !path.contains('\n')
                && !self.hashes.contains_key(&e.path)
            {
                paths.push(e.path.clone());
                input.push_str(path);
                input.push('\n');
            }
        }
        if paths.is_empty() {
            return Ok(());
        }
        let args = ["hash-object", "--no-filters", "--stdin-paths"];
        let fail = |e: std::io::Error| Keep::unproven(format!("git hash-object: {e}"));
        count_git();
        let mut child = tokio::process::Command::from(crate::git::untrusted(self.dir, &args))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(fail)?;
        let stdin = child.stdin.take();
        // Written while the answers are read, so neither pipe fills; dropped, it ends the list.
        let write = async move {
            match stdin {
                Some(mut pipe) => pipe.write_all(input.as_bytes()).await,
                None => Ok(()),
            }
        };
        let (written, out) = tokio::join!(write, child.wait_with_output());
        let out = out.map_err(fail)?;
        let text = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() || written.is_err() || text.lines().count() != paths.len() {
            let why = String::from_utf8_lossy(&out.stderr);
            return Err(Keep::unproven(format!("git hash-object: {}", why.trim())));
        }
        self.hashes
            .extend(paths.into_iter().zip(text.lines().map(str::to_string)));
        Ok(())
    }

    /// The commits a directory is recognised as a copy by.
    fn recognised_by(&self) -> Vec<String> {
        std::iter::once(&self.tip)
            .chain(&self.named)
            .cloned()
            .collect()
    }

    /// Hash, at once, every file that one of `recognised_by` could hold, in whichever directory
    /// the copy starts.
    async fn hash_likely(&mut self, entries: &[Entry]) -> Result<(), Keep> {
        let mut likely = BTreeSet::new();
        for commit in self.recognised_by() {
            let tree = self.tree(&commit).await?;
            for (i, e) in entries.iter().enumerate() {
                let Kind::File { exec } = e.kind else {
                    continue;
                };
                let mode = if exec { "100755" } else { "100644" };
                let starts = e.rel.match_indices('/').map(|(at, _)| at + 1);
                if std::iter::once(0)
                    .chain(starts)
                    .any(|at| tree.get(&e.rel[at..]).is_some_and(|(m, _)| m == mode))
                {
                    likely.insert(i);
                }
            }
        }
        let likely: Vec<&Entry> = likely.into_iter().map(|i| &entries[i]).collect();
        self.hash(&likely).await
    }

    /// Whether `e`, at `rel` of the copy, is the file `tree` holds there.
    async fn same(&mut self, tree: &Tree, rel: &str, e: &Entry) -> Result<bool, Keep> {
        let Some((mode, oid)) = tree.get(rel) else {
            return Ok(false);
        };
        match e.kind {
            Kind::File { exec } if mode == if exec { "100755" } else { "100644" } => {
                self.hash(&[e]).await?;
                Ok(self.hashes.get(&e.path) == Some(oid))
            }
            Kind::Link if mode == "120000" => {
                let to = std::fs::read_link(&e.path).map_err(Keep::unproven)?;
                if !self.links.contains_key(oid) {
                    let args = ["--no-replace-objects", "cat-file", "blob", oid];
                    count_git();
                    let blob = ask(self.dir, &args).await?;
                    self.links.insert(oid.clone(), blob);
                }
                Ok(to.to_str() == self.links.get(oid).map(String::as_str))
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
}

/// The words of the scratchpad's notes that could name a commit: in the names of its
/// directories, and in the small files at its top and one directory down, the top's first.
fn words(entries: &[Entry]) -> Vec<String> {
    let mut names = BTreeSet::new();
    for e in entries {
        if let Some((dirs, _)) = e.rel.rsplit_once('/') {
            names.extend(dirs.split('/'));
        }
    }
    let mut texts: Vec<String> = names.into_iter().map(str::to_string).collect();
    for depth in 0..2 {
        for e in entries {
            if e.rel.matches('/').count() == depth
                && matches!(e.kind, Kind::File { .. })
                && std::fs::symlink_metadata(&e.path).is_ok_and(|m| m.len() <= 64 * 1024)
                && let Ok(s) = std::fs::read_to_string(&e.path)
            {
                texts.push(s);
            }
        }
    }
    let mut seen = HashSet::new();
    texts
        .iter()
        .flat_map(|t| t.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|w| {
            (7..=40).contains(&w.len())
                && w.bytes().all(|b| b.is_ascii_hexdigit())
                && w.bytes().any(|b| b.is_ascii_digit())
        })
        .map(str::to_ascii_lowercase)
        .filter(|w| seen.insert(w.clone()))
        .collect()
}

/// The commits of `pushed` that a word of `words` begins, in the words' order.
fn named(pushed: &[String], words: &[String]) -> Vec<String> {
    let mut sorted: Vec<&String> = pushed.iter().collect();
    sorted.sort_unstable();
    let mut seen = HashSet::new();
    words
        .iter()
        .flat_map(|w| {
            let from = sorted.partition_point(|c| *c < w);
            sorted[from..]
                .iter()
                .take_while(move |c| c.starts_with(w.as_str()))
        })
        .filter(|c| seen.insert(c.as_str()))
        .take(MAX_NAMED)
        .map(|c| c.to_string())
        .collect()
}

/// Each copy in `pad` of one of `repos` (connected checkouts) that is proven to hold nothing
/// unique, or the first that is not.
pub(super) async fn prove(pad: &Path, repos: &[PathBuf]) -> Result<Vec<PathBuf>, (PathBuf, Keep)> {
    let at_pad = |why: Keep| (pad.to_path_buf(), why);
    let repos: Vec<&PathBuf> = repos.iter().filter(|d| d.is_dir()).collect();
    // A scratchpad that is a repository itself is git's to judge.
    if repos.is_empty() || std::fs::symlink_metadata(pad.join(".git")).is_ok() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    list(pad, "", &mut entries).map_err(|e| at_pad(Keep::unproven(e)))?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let words = words(&entries);
    let mut known = Vec::new();
    for dir in repos {
        if let Some(mut repo) = Repo::open(dir, &words).await.map_err(at_pad)? {
            repo.hash_likely(&entries).await.map_err(at_pad)?;
            known.push(repo);
        }
    }
    let mut copies = Vec::new();
    // Outermost first: inside a copy nothing is looked for.
    let mut todo = vec![(String::new(), entries.iter().collect::<Vec<_>>())];
    while let Some((under, inside)) = todo.pop() {
        // Through its parts: `join("")` would leave a slash at the end.
        let at: PathBuf = pad.join(&under).components().collect();
        let fail = |why: Keep| (at.clone(), why);
        let (mut like, mut proven) = (false, false);
        let mut closest: Option<Vec<String>> = None;
        for repo in &mut known {
            let mut looks = false;
            for c in repo.recognised_by() {
                if repo.looks_like(&c, &under, &inside).await.map_err(fail)? {
                    looks = true;
                    break;
                }
            }
            if !looks {
                continue;
            }
            like = true;
            let own: Vec<&Entry> = inside
                .iter()
                .copied()
                .filter(|e| {
                    matches!(e.kind, Kind::File { .. })
                        && regenerable_dir(&e.rel[under.len()..]).is_none()
                })
                .collect();
            repo.hash(&own).await.map_err(fail)?;
            let candidates: Vec<String> = repo
                .named
                .iter()
                .chain(repo.pushed.iter().take(RECENT))
                .cloned()
                .collect();
            let mut seen = HashSet::new();
            for c in &candidates {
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
