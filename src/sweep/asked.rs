//! #2567: what the proof of a clone asks GitHub about a commit the remote's branches lack, and the
//! yes it remembers. The question goes to the connected checkout's address: a clone made from a
//! folder has none of its own. Only a merged pull request is remembered: a closed one can be opened
//! again and pushed over. What is remembered never lets a clone go alone (`proof`).

use std::collections::HashSet;
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use super::PrHead;
use crate::forge::Headed;

/// In the host's data dir, for its owner only: a repository and a commit a line, oldest first.
pub(crate) const FILE: &str = "merged-heads.txt";
/// The most lines kept.
const LINES: usize = 2000;
const LIMIT: Duration = Duration::from_secs(20);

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
            file: None,
        }
    }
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

/// Takes `gone` out of the yeses for `repo` and adds `new`.
pub(super) fn remember(
    file: &Path,
    repo: &str,
    new: &[String],
    gone: Option<&str>,
) -> std::io::Result<()> {
    if new.is_empty() && gone.is_none() {
        return Ok(());
    }
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let again = |sha: &str| gone == Some(sha) || new.iter().any(|n| n == sha);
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
        remember(&file, "o/r", &[sha(1), sha(2)], None).unwrap();
        remember(&file, "o/other", &[sha(3)], None).unwrap();
        assert_eq!(known(&file, "o/r"), HashSet::from([sha(1), sha(2)]));
        assert_eq!(known(&file, "o/other"), HashSet::from([sha(3)]));
        assert!(known(&file, "o/rr").is_empty() && known(&file, "o").is_empty());
        remember(&file, "o/r", &[], Some(&sha(1))).unwrap();
        assert_eq!(known(&file, "o/r"), HashSet::from([sha(2)]));

        let whole = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, &whole[..whole.len() - 3]).unwrap();
        assert!(known(&file, "o/other").is_empty(), "torn");
        assert_eq!(known(&file, "o/r"), HashSet::from([sha(2)]));
        std::fs::write(&file, [0xff, 0xfe, b'\n']).unwrap();
        assert!(known(&file, "o/r").is_empty(), "not text");
    }

    #[test]
    fn the_oldest_yes_goes_first_and_the_file_is_its_owners() {
        use std::os::unix::fs::PermissionsExt as _;
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join(FILE);
        let many: Vec<String> = (0..LINES).map(sha).collect();
        remember(&file, "o/r", &many, None).unwrap();
        // Said again, it is the newest.
        remember(&file, "o/r", &[sha(0)], None).unwrap();
        remember(&file, "o/r", &[sha(LINES)], None).unwrap();
        let known = known(&file, "o/r");
        assert_eq!(known.len(), LINES);
        assert!(known.contains(&sha(0)) && known.contains(&sha(LINES)));
        assert!(!known.contains(&sha(1)));
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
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
