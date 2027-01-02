//! #2567: what the proof of a clone asks GitHub about a commit the remote's branches lack, and the
//! yes it remembers. The question goes to the connected checkout's address: a clone made from a
//! folder has none of its own. Only a merged pull request is remembered: a closed one can be opened
//! again and pushed over. What is remembered never lets a clone go alone (`proof`).

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::PrHead;
use crate::forge::Headed;

/// In the host's data dir, for its owner only: a repository and a commit a line, oldest first.
pub(crate) const FILE: &str = "merged-heads.txt";
/// The most lines kept.
const LINES: usize = 2000;
const LIMIT: Duration = Duration::from_secs(20);
/// The most questions this host's proofs ask GitHub in an hour, over all passes and clones:
/// GitHub's own hourly limit is one for the whole fleet.
pub(super) const AN_HOUR: usize = 60;
const HOUR: Duration = Duration::from_secs(3600);

pub(crate) type Answer<'a> = Pin<Box<dyn Future<Output = Result<Headed, String>> + Send + 'a>>;

/// Whom a proof asks. Plain `fn`s, like `PrHead`, so a test answers without `gh`.
#[derive(Clone)]
pub(crate) struct Asks {
    /// About a commit, in the clone's own folder.
    pub(crate) pr_head: PrHead,
    /// The repository on GitHub that a connected checkout's `origin` is, read at each proof.
    pub(crate) address: fn(&Path) -> Option<String>,
    /// Which pull request of a repository has a commit as its head.
    pub(crate) headed: for<'a> fn(&'a str, &'a str) -> Answer<'a>,
    /// Whether so many questions more may be asked; they are then counted.
    pub(crate) may: fn(usize) -> bool,
    /// Where a yes is remembered, if it is.
    pub(crate) file: Option<PathBuf>,
}

impl Asks {
    /// As the host asks, with nothing remembered.
    pub(crate) fn new(pr_head: PrHead) -> Self {
        Asks {
            pr_head,
            address,
            headed,
            // The tests of one process would use up each other's hour.
            may: if cfg!(test) { |_| true } else { may },
            file: None,
        }
    }
}

/// When the questions of the last hour were asked.
struct Asked(VecDeque<Instant>);

impl Asked {
    fn take(&mut self, n: usize, now: Instant) -> bool {
        while self
            .0
            .front()
            .is_some_and(|t| now.duration_since(*t) >= HOUR)
        {
            self.0.pop_front();
        }
        let may = self.0.len() + n <= AN_HOUR;
        if may {
            self.0.extend(std::iter::repeat_n(now, n));
        }
        may
    }
}

fn may(n: usize) -> bool {
    static ASKED: Mutex<Asked> = Mutex::new(Asked(VecDeque::new()));
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    asked.take(n, Instant::now())
}

fn address(checkout: &Path) -> Option<String> {
    let slug = crate::fleet_config::slug_of(checkout)?;
    let on = crate::forge::for_proof(&slug, checkout);
    (on == crate::forge::Forge::GitHub).then_some(slug)
}

fn headed<'a>(repo: &'a str, sha: &'a str) -> Answer<'a> {
    Box::pin(async move { crate::forge::headed(&crate::forge::program(), repo, sha, LIMIT).await })
}

/// A whole line: a repository and a full commit id, nothing else.
fn parse(line: &str) -> Option<(&str, &str)> {
    let (repo, sha) = line.split_once(' ')?;
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    let whole = matches!(sha.len(), 40 | 64) && sha.bytes().all(hex);
    (whole && !repo.is_empty()).then_some((repo, sha))
}

/// The commits of `repo` with a remembered yes. A file that cannot be read says none.
pub(super) fn known(file: &Path, repo: &str) -> HashSet<String> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    text.lines()
        .filter_map(parse)
        .filter(|(r, _)| *r == repo)
        .map(|(_, sha)| sha.to_string())
        .collect()
}

/// Adds `new` to the yeses for `repo`, with `forget` in place of all it had.
pub(super) fn remember(
    file: &Path,
    repo: &str,
    new: &[String],
    forget: bool,
) -> std::io::Result<()> {
    if new.is_empty() && !forget {
        return Ok(());
    }
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let again = |sha: &str| forget || new.iter().any(|n| n == sha);
    let mut lines: Vec<String> = text
        .lines()
        .filter(|l| parse(l).is_some_and(|(r, sha)| r != repo || !again(sha)))
        .map(str::to_string)
        .collect();
    lines.extend(new.iter().map(|sha| format!("{repo} {sha}")));
    let over = lines.len().saturating_sub(LINES);
    // Beside it and renamed, readable by its owner only, as `tempfile` makes it.
    let mut tmp = tempfile::NamedTempFile::new_in(file.parent().unwrap_or(Path::new(".")))?;
    for line in &lines[over..] {
        writeln!(tmp, "{line}")?;
    }
    tmp.persist(file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(n: usize) -> String {
        format!("{n:040x}")
    }

    #[test]
    fn a_remembered_yes_is_for_one_repository_and_one_commit_and_a_torn_line_for_none() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join(FILE);
        assert!(known(&file, "o/r").is_empty(), "no file");
        remember(&file, "o/r", &[sha(1), sha(2)], false).unwrap();
        remember(&file, "o/other", &[sha(3)], false).unwrap();
        assert_eq!(known(&file, "o/r"), HashSet::from([sha(1), sha(2)]));
        assert_eq!(known(&file, "o/other"), HashSet::from([sha(3)]));
        assert!(known(&file, "o/rr").is_empty() && known(&file, "o").is_empty());

        let whole = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, &whole[..whole.len() - 3]).unwrap();
        assert!(known(&file, "o/other").is_empty(), "torn");
        assert_eq!(known(&file, "o/r").len(), 2);
        remember(&file, "o/r", &[sha(4)], true).unwrap();
        assert_eq!(known(&file, "o/r"), HashSet::from([sha(4)]));
        remember(&file, "o/other", &[sha(3)], false).unwrap();
        remember(&file, "o/r", &[], true).unwrap();
        assert!(known(&file, "o/r").is_empty());
        assert_eq!(known(&file, "o/other"), HashSet::from([sha(3)]));
        std::fs::write(&file, [0xff, 0xfe, b'\n']).unwrap();
        assert!(known(&file, "o/r").is_empty(), "not text");
    }

    #[test]
    fn the_oldest_yes_goes_first_and_the_file_is_its_owners() {
        use std::os::unix::fs::PermissionsExt as _;
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join(FILE);
        let many: Vec<String> = (0..LINES).map(sha).collect();
        remember(&file, "o/r", &many, false).unwrap();
        // Said again, it is the newest.
        remember(&file, "o/r", &[sha(0)], false).unwrap();
        remember(&file, "o/r", &[sha(LINES)], false).unwrap();
        let known = known(&file, "o/r");
        assert_eq!(known.len(), LINES);
        assert!(known.contains(&sha(0)) && known.contains(&sha(LINES)));
        assert!(!known.contains(&sha(1)));
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }

    #[test]
    fn an_hour_has_so_many_questions_and_no_more() {
        let mut asked = Asked(VecDeque::new());
        let start = Instant::now();
        let at = |minutes: u64| start + Duration::from_secs(minutes * 60);
        assert!((0..AN_HOUR - 1).all(|_| asked.take(1, at(0))));
        assert!(!asked.take(2, at(1)), "two do not fit");
        assert!(asked.take(1, at(30)));
        assert!(!asked.take(1, at(59)));
        assert!(asked.take(AN_HOUR - 1, at(60)) && !asked.take(1, at(60)));
        assert!(asked.take(1, at(90)));
    }

    #[test]
    fn a_checkouts_address_is_its_own_origin_on_github() {
        let t = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(t.path())
                .args(args)
                .output();
            assert!(out.unwrap().status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        assert_eq!(address(t.path()), None);
        git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
        assert_eq!(address(t.path()).as_deref(), Some("o/r"));
        for other in ["https://git.example.org/team/app", "/srv/git/app"] {
            git(&["remote", "set-url", "origin", other]);
            assert_eq!(address(t.path()), None, "{other}");
        }
    }
}
