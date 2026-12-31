//! #3133: what the `/tmp` pass removed, by name, in the host's data dir. The line that says an
//! entry goes is on disk before the entry goes, and what cannot be written down stays. A file name
//! can be private: nothing of this file goes to the hub. One thing reads it to decide a removal:
//! `rest`, for what is left of one that stopped half way (#3152).

use std::collections::HashMap;
use std::io::{Read as _, Seek as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::rest::{self, Folder};
use super::scratchpad::Found;

/// The file, one JSON object a line, for its owner only.
pub(crate) const FILE: &str = "removed-from-temp.jsonl";

const DAYS: i64 = 90;
const ENTRIES: usize = 5000;
const BYTES: usize = 10_000_000;
/// The most repositories one line names.
const REPOS: usize = 100;
/// The most commits a local merge is said to join.
const JOINED: usize = 10;

const NO_REMOTE: &str = "no remote on a forge";

/// A clone or worktree of an entry, and what a person needs to fetch the same state again.
#[derive(Debug, Serialize)]
pub(super) struct Repo {
    /// Its folder, from the entry; empty for the entry itself.
    at: String,
    kind: &'static str,
    repo: String,
    commit: String,
    /// Where that commit is besides here.
    found: String,
}

#[derive(Serialize)]
struct Line<'a> {
    id: &'a str,
    at: String,
    path: String,
    #[serde(flatten)]
    state: State<'a>,
}

/// `going`, then one of the others: `Going::end` takes what `begin` gave, so there is no other way.
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
enum State<'a> {
    Going {
        /// Where the rest lies when the host stops in the middle.
        aside: Option<String>,
        bytes: u64,
        last_write: Option<String>,
        why: &'a str,
        repos: &'a [Repo],
        /// Repositories beyond the `REPOS` named.
        more_repos: usize,
        /// The folder itself, which the move keeps.
        #[serde(skip_serializing_if = "Option::is_none")]
        folder: Option<Folder>,
    },
    /// Every proof held and the list of what is in it is on disk: the delete starts.
    Deleting,
    Gone,
    Partly {
        /// The worktrees that are gone.
        went: &'a [String],
        /// Where the rest is.
        left: String,
        why: String,
    },
    Stayed {
        why: String,
    },
}

/// How a removal ended.
pub(super) enum End<'a> {
    Gone,
    Partly {
        went: &'a [String],
        left: &'a Path,
        why: String,
    },
    Stayed {
        why: String,
    },
}

/// An entry whose removal is written down as begun.
pub(super) struct Going {
    file: PathBuf,
    id: String,
    path: PathBuf,
    folder: Option<Folder>,
    /// The list of what is in it is on disk (`rest`).
    listed: bool,
    /// The `deleting` line is on disk: what is left of it is a rest.
    deleting: bool,
}

impl crate::cache::Record for Going {
    fn moved(&mut self, aside: &Path) {
        let Some(folder) = self.folder else { return };
        match rest::write(self.data_dir(), &self.id, folder, aside, rest::BOUNDS) {
            Ok(()) => self.listed = true,
            Err(e) => eprintln!(
                "agent-fleet host: {}: no list of it, a rest of it would stay: {e}",
                self.path.display()
            ),
        }
    }

    fn proven(&mut self, aside: &Path) {
        let Some(folder) = self.folder.filter(|_| self.listed) else {
            return;
        };
        if !rest::still_covered(self.data_dir(), &self.id, folder, aside) {
            return;
        }
        match self.write(State::Deleting) {
            Ok(()) => self.deleting = true,
            Err(e) => eprintln!("agent-fleet host: {FILE}: {}: {e}", self.path.display()),
        }
    }
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Writes that `path` is about to go; `Err` when that is not on disk.
pub(super) fn begin(
    data_dir: &Path,
    path: &Path,
    found: &Found,
    bytes: u64,
    repos: &[Repo],
) -> std::io::Result<Going> {
    let going = Going {
        file: data_dir.join(FILE),
        id: ulid::Ulid::new().to_string(),
        path: path.to_path_buf(),
        folder: Folder::at(path),
        listed: false,
        deleting: false,
    };
    going.write(State::Going {
        aside: crate::cache::aside(path).map(|p| p.display().to_string()),
        bytes,
        last_write: found.newest.map(|t| stamp(t.into())),
        why: "only git clones and worktrees proven to hold nothing of their own, not written for \
              4 days, open in no process",
        repos,
        more_repos: (found.clones.len() + found.trees.len()).saturating_sub(repos.len()),
        folder: going.folder,
    })?;
    // The file's own name too, the first time.
    std::fs::File::open(data_dir)?.sync_all()?;
    Ok(going)
}

impl Going {
    /// The removal of a rest, to write how its retry ended.
    pub(super) fn of(data_dir: &Path, rest: &rest::Rest) -> Going {
        Going {
            file: data_dir.join(FILE),
            id: rest.id.clone(),
            path: rest.path.clone(),
            folder: None,
            listed: true,
            deleting: true,
        }
    }

    fn data_dir(&self) -> &Path {
        self.file.parent().unwrap_or(Path::new("."))
    }

    /// Writes how it ended. Best effort: a beginning with no end says that nobody knows.
    pub(super) fn end(self, end: End) {
        // Only what a later pass may finish keeps its list.
        if !(self.deleting && matches!(end, End::Partly { .. })) {
            rest::drop_list(self.data_dir(), &self.id);
        }
        let state = match end {
            End::Gone => State::Gone,
            End::Partly { went, left, why } => State::Partly {
                went,
                left: left.display().to_string(),
                why,
            },
            End::Stayed { why } => State::Stayed { why },
        };
        if let Err(e) = self.write(state) {
            eprintln!(
                "agent-fleet host: {FILE}: how the removal of {} ended is not written: {e}",
                self.path.display()
            );
        }
    }

    fn write(&self, state: State) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(&Line {
            id: &self.id,
            at: stamp(Utc::now()),
            path: self.path.display().to_string(),
            state,
        })?;
        line.push(b'\n');
        let mut f = std::fs::File::options()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.file)?;
        // A line that a crash or a full disk cut short takes none with it.
        if f.seek(std::io::SeekFrom::End(0))? > 0 {
            f.seek(std::io::SeekFrom::End(-1))?;
            let mut last = [0];
            f.read_exact(&mut last)?;
            if last != *b"\n" {
                line.insert(0, b'\n');
            }
        }
        f.write_all(&line)?;
        f.sync_all()
    }
}

/// Drops what is over the bounds, the oldest first. The lines of one entry go together, by the
/// date of the last; a line nobody can read goes too.
pub(crate) fn prune(data_dir: &Path, now: DateTime<Utc>) {
    if let Err(e) = prune_to(data_dir, now, ENTRIES, BYTES)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("agent-fleet host: {FILE}: not shortened: {e}");
    }
    rest::tidy(data_dir);
}

fn prune_to(
    data_dir: &Path,
    now: DateTime<Utc>,
    entries: usize,
    bytes: usize,
) -> std::io::Result<()> {
    #[derive(serde::Deserialize)]
    struct Head {
        id: String,
        at: DateTime<Utc>,
    }
    let file = data_dir.join(FILE);
    let text = String::from_utf8_lossy(&std::fs::read(&file)?).into_owned();
    let lines: Vec<(Option<Head>, &str)> = text
        .lines()
        .map(|l| (serde_json::from_str(l).ok(), l))
        .collect();
    // The date of its last line, and its size.
    let mut found: HashMap<&str, (DateTime<Utc>, usize)> = HashMap::new();
    for (head, line) in &lines {
        if let Some(h) = head {
            let e = found.entry(&h.id).or_insert((h.at, 0));
            *e = (e.0.max(h.at), e.1 + line.len() + 1);
        }
    }
    let mut newest: Vec<_> = found.into_iter().collect();
    newest.sort_by(|a, b| (b.1.0, b.0).cmp(&(a.1.0, a.0)));
    let from = now - chrono::Duration::days(DAYS);
    let mut sum = 0;
    let kept: std::collections::HashSet<&str> = newest
        .into_iter()
        .take(entries)
        .take_while(|(_, (at, size))| {
            sum += size;
            *at >= from && sum <= bytes
        })
        .map(|(id, _)| id)
        .collect();
    let stays = |h: &Option<Head>| h.as_ref().is_some_and(|h| kept.contains(h.id.as_str()));
    if lines.iter().all(|(h, _)| stays(h)) {
        return Ok(());
    }
    // Made for its owner only, as `tempfile` does.
    let mut out = tempfile::NamedTempFile::new_in(data_dir)?;
    for (_, line) in lines.iter().filter(|(h, _)| stays(h)) {
        writeln!(out, "{line}")?;
    }
    out.as_file().sync_all()?;
    out.persist(&file)?;
    Ok(())
}

/// The clones and worktrees of `found`, the first `REPOS`.
pub(super) async fn repos(found: &Found) -> Result<Vec<Repo>, super::Keep> {
    let clones = found.clones.iter().map(|c| (c, "clone"));
    let all = clones.chain(found.trees.iter().map(|t| (t, "worktree")));
    let mut out = Vec::new();
    for (dir, kind) in all.take(REPOS) {
        let url = super::git(dir, &["remote", "get-url", "origin"]).await;
        let commit = super::ask(dir, &["rev-parse", "HEAD"]).await?;
        out.push(Repo {
            at: dir
                .strip_prefix(&found.top)
                .unwrap_or(dir)
                .display()
                .to_string(),
            kind,
            repo: url
                .ok()
                .and_then(|u| named(u.trim()))
                .unwrap_or_else(|| NO_REMOTE.into()),
            commit: commit.trim().to_string(),
            found: elsewhere(dir).await?,
        });
    }
    Ok(out)
}

/// Where the commit at HEAD of `dir` is once `dir` is gone, as its last fetch knew.
async fn elsewhere(dir: &Path) -> Result<String, super::Keep> {
    let on = [
        "for-each-ref",
        "--contains",
        "HEAD",
        "--format=%(refname:lstrip=2)",
        "refs/remotes",
    ];
    let on = super::ask(dir, &on).await?;
    // `origin/HEAD` names another branch.
    if let Some(branch) = on.lines().find(|b| !b.ends_with("/HEAD")) {
        return Ok(format!("branch {branch}"));
    }
    if !super::scratch_merge(dir).await? {
        return Ok("no branch of the remote".into());
    }
    let joined = ["rev-list", "--boundary", "HEAD", "--not", "--remotes"];
    let joined = super::ask(dir, &joined).await?;
    let joined: Vec<&str> = joined
        .lines()
        .filter_map(|l| l.strip_prefix('-'))
        .take(JOINED)
        .collect();
    Ok(format!("local merge of {}", joined.join(" ")))
}

/// The host and `owner/repo` a remote's address names, and nothing else of it: the rest can hold a
/// password or a private path. `None` for one that names no other machine.
fn named(url: &str) -> Option<String> {
    let (web, rest) = match url.split_once("://") {
        Some(("https" | "http", rest)) => (true, rest.split_once('/')?),
        Some(("ssh" | "git" | "git+ssh", rest)) => (false, rest.split_once('/')?),
        Some(_) => return None,
        // `user@host:path`; with a slash before the colon it is a path of this machine.
        None => (
            false,
            url.split_once(':').filter(|(h, _)| !h.contains('/'))?,
        ),
    };
    let (host, path) = rest;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = host.split_once(':').map_or(host, |(h, _)| h);
    let plain = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    if !plain(host) {
        return None;
    }
    let path = path.trim_end_matches('/');
    let parts: Vec<&str> = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .split('/')
        .collect();
    // Over ssh a longer path is as likely a folder of that machine.
    let is_repo = parts.len() == 2 || web && parts.len() > 2;
    if !is_repo || !parts.iter().all(|p| plain(p)) {
        return Some(format!("{host}, its path is not written here"));
    }
    Some(format!("{host}/{}", parts.join("/")))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::sweep) fn lines(data_dir: &Path) -> Vec<serde_json::Value> {
        let text = std::fs::read_to_string(data_dir.join(FILE)).unwrap_or_default();
        let lines = text.lines().filter_map(|l| serde_json::from_str(l).ok());
        lines.collect()
    }

    #[test]
    fn of_a_remotes_address_only_host_and_repository_are_written() {
        for (url, said) in [
            ("https://github.com/o/r.git", Some("github.com/o/r")),
            ("git@github.com:o/r.git", Some("github.com/o/r")),
            (
                "ssh://git@git.example.com:7999/o/r",
                Some("git.example.com/o/r"),
            ),
            (
                "https://me:s3cret@git.example.com/a/b/r/",
                Some("git.example.com/a/b/r"),
            ),
            ("https://t0ken@github.com/o/r", Some("github.com/o/r")),
            (
                "https://git.example.com/o/r?key=s3cret",
                Some("git.example.com, its path is not written here"),
            ),
            (
                "me@box:/srv/private/r.git",
                Some("box, its path is not written here"),
            ),
            ("/srv/private/r", None),
            ("../r", None),
            ("./a:b/r", None),
            ("file:///srv/private/r", None),
        ] {
            assert_eq!(named(url).as_deref(), said, "{url}");
        }
    }

    fn put(dir: &Path, id: &str, days_ago: i64, now: DateTime<Utc>) {
        use std::io::Write as _;
        let at = stamp(now - chrono::Duration::days(days_ago));
        let mut f = std::fs::File::options()
            .create(true)
            .append(true)
            .open(dir.join(FILE))
            .unwrap();
        writeln!(f, r#"{{"id":"{id}","at":"{at}","path":"/t/{id}"}}"#).unwrap();
    }

    fn ids(dir: &Path) -> Vec<String> {
        let id = |l: serde_json::Value| l["id"].as_str().unwrap().to_string();
        lines(dir).into_iter().map(id).collect()
    }

    #[test]
    fn the_two_lines_of_an_entry_are_dropped_together() {
        use std::os::unix::fs::PermissionsExt as _;
        let now = Utc::now();
        let dir = tempfile::tempdir().unwrap();
        prune(dir.path(), now);
        assert!(!dir.path().join(FILE).exists());
        for (id, days) in [
            ("old", 92),
            ("old", 91),
            ("over", 91),
            ("no-end", 91),
            ("over", 89),
            ("new", 1),
            ("new", 1),
        ] {
            put(dir.path(), id, days, now);
        }
        let all = std::fs::read(dir.path().join(FILE)).unwrap();
        prune(dir.path(), now);
        assert_eq!(ids(dir.path()), ["over", "over", "new", "new"]);
        let mode = std::fs::metadata(dir.path().join(FILE)).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600);
        // By count, and by size.
        prune_to(dir.path(), now, 1, BYTES).unwrap();
        assert_eq!(ids(dir.path()), ["new", "new"]);
        std::fs::write(dir.path().join(FILE), &all).unwrap();
        let two = lines(dir.path());
        let two: usize = two[5..].iter().map(|l| l.to_string().len() + 1).sum();
        prune_to(dir.path(), now, ENTRIES, two).unwrap();
        assert_eq!(ids(dir.path()), ["new", "new"]);
        prune_to(dir.path(), now, ENTRIES, two - 1).unwrap();
        assert!(ids(dir.path()).is_empty());
    }

    #[test]
    fn a_line_cut_short_takes_no_other_with_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), r#"{"id":"cut","at":"20"#).unwrap();
        let found = Found::new(0);
        let going = begin(dir.path(), Path::new("/t/a"), &found, 1, &[]).unwrap();
        going.end(End::Gone);
        let states: Vec<_> = lines(dir.path())
            .iter()
            .map(|l| l["state"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(states, ["going", "gone"]);
        prune(dir.path(), Utc::now());
        let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
    }
}
