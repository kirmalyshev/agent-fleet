//! Following this program's own file: when another build stands at its path, check it and go on
//! to it. The hub does it after a self-update; a Homebrew install's hub and host after
//! `brew upgrade` (#1834). Uses no other module.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// A file's identity (device, inode): a rename over the path gives it a new one.
pub(crate) fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((m.dev(), m.ino()))
}

/// The command that starts this same program again: the same arguments and environment.
pub(crate) fn restart_command(exe: &Path) -> std::process::Command {
    let mut c = std::process::Command::new(exe);
    c.args(std::env::args_os().skip(1));
    c
}

/// A file's identity: enough to tell one binary from its replacement.
pub(crate) type FileId = (u64, u64);

/// What the file at the followed path is this poll: `Same` is the binary the hub started as, or
/// a file briefly missing (a rename's in-between is not a change).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Now {
    Same,
    Other(FileId),
}

/// What the check said about the `Checking` file, with what the file is now.
#[derive(Debug, PartialEq)]
pub(crate) enum FollowEvent {
    /// A poll read the file's identity.
    Poll { now: Now, at: tokio::time::Instant },
    /// `verify` answered: `why` is its refusal reason when it has one. `retry` is how soon an
    /// inconclusive one is asked again.
    Checked {
        verdict: Result<(), String>,
        definite: bool,
        now: Now,
        at: tokio::time::Instant,
        retry: Duration,
    },
}

/// The hub's follow of its own binary as one state: a file that stays replaced for two polls is
/// checked; a check that passes while the file still stands ends in `Exec`. A definite refusal
/// keeps that file out for good — a revert and return does not ask again — while a check that
/// proved nothing is asked again after `retry`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Follow {
    /// The file is the running binary (or briefly missing).
    Quiet,
    /// A different file seen once; it must stand for two polls in a row.
    Settling(FileId),
    /// Settled: the check is running. `said` is the refusal reason already logged, kept from a
    /// `Retry` so a repeated one is not said twice.
    Checking { id: FileId, said: Option<String> },
    /// The check said no for good (does not run, a rollback): the file stays out.
    Refused { id: FileId, why: String },
    /// The check proved nothing: asked again at `at`.
    Retry {
        id: FileId,
        why: String,
        at: tokio::time::Instant,
    },
    /// Passed and still there: hand the exec to the caller.
    Exec(FileId),
}

impl Follow {
    /// The transition table; `None`: not a legal move, nothing changes. `Checking` is the only
    /// state a `Checked` may land on — a verdict for no running check, or of an older file,
    /// is refused; `Exec` is terminal.
    pub(crate) fn next(&self, e: &FollowEvent) -> Option<Follow> {
        match (self, e) {
            (
                Follow::Quiet,
                FollowEvent::Poll {
                    now: Now::Other(id),
                    ..
                },
            ) => Some(Follow::Settling(*id)),
            (Follow::Settling(p), FollowEvent::Poll { now, .. }) => match now {
                Now::Other(id) if id == p => Some(Follow::Checking {
                    id: *id,
                    said: None,
                }),
                Now::Other(id) => Some(Follow::Settling(*id)),
                Now::Same => Some(Follow::Quiet),
            },
            (
                Follow::Refused { id, .. },
                FollowEvent::Poll {
                    now: Now::Other(other),
                    ..
                },
            ) if other != id => Some(Follow::Settling(*other)),
            (Follow::Retry { id, why, at }, FollowEvent::Poll { now, at: t }) => match now {
                Now::Other(other) if other == id => (t >= at).then(|| Follow::Checking {
                    id: *id,
                    said: Some(why.clone()),
                }),
                Now::Other(other) => Some(Follow::Settling(*other)),
                Now::Same => Some(Follow::Quiet),
            },
            (
                Follow::Checking { id, .. },
                FollowEvent::Checked {
                    verdict,
                    definite,
                    now,
                    at,
                    retry,
                },
            ) => match (verdict, definite, now) {
                (Ok(()), _, Now::Other(still)) if still == id => Some(Follow::Exec(*id)),
                (Ok(()), _, Now::Other(still)) => Some(Follow::Settling(*still)),
                (Ok(()), _, Now::Same) => Some(Follow::Quiet),
                (Err(why), true, _) => Some(Follow::Refused {
                    id: *id,
                    why: why.clone(),
                }),
                (Err(why), false, _) => Some(Follow::Retry {
                    id: *id,
                    why: why.clone(),
                    at: *at + *retry,
                }),
            },
            _ => None,
        }
    }

    /// The refusal reason a `Refused` or `Retry` carries, and whether it is definite.
    fn why(&self) -> Option<(&str, bool)> {
        match self {
            Follow::Refused { why, .. } => Some((why, true)),
            Follow::Retry { why, .. } => Some((why, false)),
            _ => None,
        }
    }
}

/// Calls `changed` once when the file at `path` has been replaced by one that `verify` accepts
/// (a host's self-update renames a new binary over the installed one, and a hub still running the
/// old one would stay on the old code and protocol). Settled but refused (a binary that does not
/// run, a rollback): the hub keeps running, says why once, and looks again only when the file is
/// replaced again. A file that is briefly missing is not a change.
pub(crate) async fn follow_binary<V, Fut>(
    path: PathBuf,
    start: Option<(u64, u64)>,
    poll: Duration,
    retry: Duration,
    verify: V,
    changed: impl FnOnce(),
) where
    V: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<(), Refusal>>,
{
    let mut state = Follow::Quiet;
    loop {
        tokio::time::sleep(poll).await;
        let at = tokio::time::Instant::now();
        let now = match file_id(&path) {
            Some(id) if Some(id) != start => Now::Other(id),
            _ => Now::Same,
        };
        if let Some(next) = state.next(&FollowEvent::Poll { now, at }) {
            state = next;
        }
        let Follow::Checking { said, .. } = &state else {
            continue;
        };
        let said = said.clone();
        let (verdict, definite) = match verify().await {
            Ok(()) => (Ok(()), false),
            Err(r) => (Err(r.why().to_string()), matches!(r, Refusal::Definite(_))),
        };
        // The checks took a while: if the file was replaced again meanwhile, what passed is not
        // what would be run. Look at the new one (the poll sees it).
        let still = match file_id(&path) {
            Some(other) if Some(other) != start => Now::Other(other),
            _ => Now::Same,
        };
        let at = tokio::time::Instant::now();
        if let Some(next) = state.next(&FollowEvent::Checked {
            verdict,
            definite,
            now: still,
            at,
            retry,
        }) {
            state = next;
        }
        if let Follow::Exec(_) = &state {
            changed();
            return;
        }
        if let Some((why, definite)) = state.why()
            && said.as_deref() != Some(why)
        {
            eprintln!(
                "agent-fleet: {} was replaced but is not followed{}: {why}",
                path.display(),
                if definite { "" } else { " yet" }
            );
        }
    }
}

/// Why a replaced binary is not followed. `Definite`: it is what it is (an older build, a log it
/// cannot read); the hub stops asking until the file is replaced again. `Retry`: nothing was
/// proved (a timeout, git unavailable); the hub asks again later.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Refusal {
    Definite(String),
    Retry(String),
}

impl Refusal {
    pub(crate) fn why(&self) -> &str {
        match self {
            Refusal::Definite(w) | Refusal::Retry(w) => w,
        }
    }
}

/// The version triple in `agent-fleet <version> [<commit>]` or a bare version.
pub(crate) fn triple(v: &str) -> Option<(u64, u64, u64)> {
    let mut n = v.split('.').map(|p| p.parse().ok());
    match (n.next()?, n.next()?, n.next()?, n.next()) {
        (Some(a), Some(b), Some(c), None) => Some((a, b, c)),
        _ => None,
    }
}

/// Whether a program of `version`, built from `commit`, may go on to the build that `says` (its
/// `--version` line) with no clone to ask git in: the same commit or a higher version. A release
/// is one version; anything else is not proved newer and refused.
pub(crate) fn version_follows(
    version: &str,
    commit: Option<&str>,
    says: &str,
) -> Result<(), Refusal> {
    let mut words = says.split_whitespace().skip(1);
    let (new, built) = (words.next(), words.next());
    if built.is_some() && built == commit {
        return Ok(());
    }
    match (triple(version), new.and_then(triple)) {
        (Some(old), Some(new)) if new > old => Ok(()),
        _ => Err(Refusal::Definite(format!(
            "it is not a newer version than {version} ({says:?})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_clone_only_the_same_commit_or_a_higher_version_is_followed() {
        let ok = |says| version_follows("0.2.0", Some("aaa"), says).is_ok();
        assert!(ok("agent-fleet 0.2.1 bbb") && ok("agent-fleet 0.10.0 bbb"));
        assert!(ok("agent-fleet 0.2.0 aaa"), "the same build again");
        for says in [
            "agent-fleet 0.2.0 bbb",
            "agent-fleet 0.1.9 bbb",
            "agent-fleet 0.2.0",
            "agent-fleet next bbb",
            "",
        ] {
            assert!(!ok(says), "{says}");
        }
        assert!(version_follows("0.2.0", None, "agent-fleet 0.2.0").is_err());
    }
}
