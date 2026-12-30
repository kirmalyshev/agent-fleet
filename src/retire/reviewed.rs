//! #2882: whether the repository of a reviewed pull request holds a tree's commit. A reviewer's
//! tree can stand in a checkout of another repository, whose remote never had that commit. The
//! fleet's records only say which pull requests to ask about (`State::reviewed_prs`); what proves
//! is the answer of that repository's own remote, asked at that moment. No answer proves nothing.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use super::{LS_REMOTE_LIMIT, git, git_fed, here, listed};
use crate::state::State;

/// Pull requests by repository.
pub(crate) type Prs = Vec<(String, u64)>;

/// Whether a repository `agent` reviewed in, or in which `sha` was reviewed, holds `sha`:
/// [`on_forge`] of the pull requests on record. `repo`: the one `tree` is a checkout of.
pub(crate) fn saved(
    state: &State,
    agent: Option<&str>,
    repo: &str,
    tree: &Path,
    sha: &str,
) -> Option<bool> {
    on_forge(tree, repo, &state.reviewed_prs(agent, sha), sha)
}

/// Whether a remote of `prs` has `sha` now: it is, or is an ancestor of, the head of one of the
/// pull requests there or of a branch there. `None`: none has, and one did not answer. A head
/// that was rewritten since is no longer listed, and proves nothing.
pub(crate) fn on_forge(tree: &Path, repo: &str, prs: &Prs, sha: &str) -> Option<bool> {
    let mut by_repo: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for (slug, pr) in prs {
        by_repo.entry(slug).or_default().push(*pr);
    }
    let mut all = Some(false);
    for (slug, prs) in by_repo {
        match one(tree, repo, slug, &prs, sha) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => all = None,
        }
    }
    all
}

/// Whether the HEAD of `tree` is on no remote of its own and `held` says it is saved.
pub(crate) fn stands_on(tree: &Path, held: &dyn Fn(&Path, &str) -> bool) -> bool {
    let ahead = git(tree, &["rev-list", "--count", "HEAD", "--not", "--remotes"]);
    ahead.is_some_and(|n| n.trim() != "0")
        && git(tree, &["rev-parse", "HEAD"]).is_some_and(|h| held(tree, h.trim()))
}

/// Whether `tree`, in a checkout of `repo`, is another repository's: its HEAD is on no ref of its
/// `origin`, and ANOTHER repository holds it, by [`on_forge`] of the pull requests on record there.
/// The retire hook of `repo` has no say over such a tree. No answer, or a `repo` nobody can name, is
/// no proof: then the hook judges the tree as any other.
pub(crate) async fn foreign(state: &State, agent: Option<&str>, repo: &str, tree: &Path) -> bool {
    let Some(head) = git(tree, &["rev-parse", "HEAD"]) else {
        return false;
    };
    let head = head.trim().to_string();
    let mut prs = state.reviewed_prs(agent, &head);
    prs.retain(|(slug, _)| !slug.eq_ignore_ascii_case(repo));
    if repo.is_empty() || prs.is_empty() {
        return false;
    }
    let (tree, repo) = (tree.to_path_buf(), repo.to_string());
    tokio::task::spawn_blocking(move || {
        let own = ["rev-list", "--count", &head, "--not", "--remotes=origin"];
        git(&tree, &own).is_some_and(|n| n.trim() != "0")
            && on_forge(&tree, &repo, &prs, &head) == Some(true)
    })
    .await
    .unwrap_or(false)
}

fn one(tree: &Path, repo: &str, slug: &str, prs: &[u64], sha: &str) -> Option<bool> {
    // As written: `get-url` would name what an `insteadOf` makes of it.
    let origin = git(tree, &["config", "--get", "remote.origin.url"]).unwrap_or_default();
    let remote = crate::forge::pr_remote(&origin, repo, slug);
    // A folder of this machine is no forge.
    if remote == "origin" && crate::fleet_config::slug_from_url(origin.trim()).is_none() {
        return Some(false);
    }
    let heads: Vec<String> = (prs.iter())
        .map(|pr| crate::forge::pr_ref(slug, *pr))
        .collect();
    let mut refs = vec!["refs/heads/*"];
    refs.extend(heads.iter().map(String::as_str));
    let tips = listed(tree, &remote, &refs)?;
    if tips.iter().any(|(tip, _)| tip == sha) {
        return Some(true);
    }
    let of_pr = |name: &str| heads.iter().any(|h| name.ends_with(h.as_str()));
    let has = |tip: &String| here(tree, std::slice::from_ref(tip)).is_ok_and(|h| !h.is_empty());
    let mut answer = Some(false);
    for (tip, name) in tips.iter().filter(|(_, name)| of_pr(name)) {
        if !has(tip) {
            fetch(tree, &remote, name);
            if !has(tip) {
                answer = None;
            }
        }
    }
    // The commits the remote named, as far as they are here: what they reach it has.
    let shas: Vec<String> = tips.into_iter().map(|(tip, _)| tip).collect();
    let known = here(tree, &shas).ok()?;
    let mut input = format!("{sha}\n");
    input.extend(known.iter().map(|tip| format!("^{tip}\n")));
    // A replace ref must not make up the ancestry.
    let args = ["--no-replace-objects", "rev-list", "--count", "--stdin"];
    match git_fed(tree, &args, &input)?.trim() {
        "0" => Some(true),
        _ => answer,
    }
}

/// Fetches the objects of the remote's `name`, moving no ref. The caller looks for the commit.
fn fetch(tree: &Path, remote: &str, name: &str) {
    let args = [
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--refmap=",
        "--",
        remote,
        name,
    ];
    let mut c = crate::git::untrusted(tree, &args);
    super::never_prompt(tree, &mut c);
    let _ = crate::kill::limited_sync(c, LS_REMOTE_LIMIT * 3);
}

/// [`on_forge`] with what it proves for, on the runtime's side: `Err` says who did not answer.
pub(crate) async fn proves(
    tree: &Path,
    repo: &str,
    prs: Prs,
    sha: &str,
) -> Result<bool, &'static str> {
    if prs.is_empty() {
        return Ok(false);
    }
    let (tree, repo, sha) = (tree.to_path_buf(), repo.to_string(), sha.to_string());
    tokio::task::spawn_blocking(move || on_forge(&tree, &repo, &prs, &sha))
        .await
        .ok()
        .flatten()
        .ok_or(SILENT)
}

/// Said of a tree that stays because the reviewed repository could not be asked.
pub(crate) const SILENT: &str = "the repository of the pull request it reviewed did not answer";

/// How long an answer keeps a question from being raised or lets one be: a removal always asks.
const PROVED: Duration = Duration::from_secs(3600);
const UNPROVED: Duration = Duration::from_secs(600);
/// Looks at once: each asks a remote.
const AT_ONCE: usize = 4;

/// What a pass knows of one tree it may ask about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// Nothing in it is unique: nobody is asked.
    Settled,
    /// It is asked about as any other.
    Unsettled,
    /// Not known yet: nothing is asked anew about it.
    Running,
}

/// One look for a question: the tree, its HEAD, and what finds out whether it is settled.
pub(crate) struct Wanted {
    pub path: String,
    pub head: String,
    pub look: Box<dyn FnOnce() -> bool + Send>,
}

enum Known {
    /// Not ended: no second one starts beside it, whatever the HEAD is now.
    Running,
    Ended {
        head: String,
        at: Instant,
        settled: bool,
    },
}

static KNOWN: std::sync::Mutex<BTreeMap<String, Known>> = std::sync::Mutex::new(BTreeMap::new());
static ENDED: tokio::sync::Notify = tokio::sync::Notify::const_new();
static TURNS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(AT_ONCE);

fn known() -> std::sync::MutexGuard<'static, BTreeMap<String, Known>> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// What is known of each of `wanted`, in their order, by `until`: one wait for all of them. A
/// look that has not ended by then goes on, and a later pass hears its answer.
pub(crate) async fn looks(wanted: Vec<Wanted>, until: tokio::time::Instant) -> Vec<Look> {
    let paths: Vec<String> = wanted.iter().map(|w| w.path.clone()).collect();
    for w in wanted {
        {
            let mut known = known();
            let fresh = match known.get(&w.path) {
                Some(Known::Running) => true,
                Some(Known::Ended { head, at, settled }) => {
                    *head == w.head && at.elapsed() < if *settled { PROVED } else { UNPROVED }
                }
                None => false,
            };
            if fresh {
                continue;
            }
            known.insert(w.path.clone(), Known::Running);
        }
        tokio::spawn(async move {
            let turn = TURNS.acquire().await;
            // One that panicked settles nothing, and must not stay `Running`.
            let settled = tokio::task::spawn_blocking(w.look).await.unwrap_or(false);
            drop(turn);
            let ended = Known::Ended {
                head: w.head,
                at: Instant::now(),
                settled,
            };
            known().insert(w.path, ended);
            ENDED.notify_waiters();
        });
    }
    loop {
        let mut next = std::pin::pin!(ENDED.notified());
        // Before the look at the answers: one that ends in between is not missed.
        next.as_mut().enable();
        let now: Vec<Look> = {
            let known = known();
            let of = |path: &String| match known.get(path) {
                Some(Known::Ended { settled: true, .. }) => Look::Settled,
                Some(Known::Running) => Look::Running,
                _ => Look::Unsettled,
            };
            paths.iter().map(of).collect()
        };
        if !now.contains(&Look::Running) || tokio::time::timeout_at(until, next).await.is_err() {
            return now;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Names the `origin` of `dir` `o/r` on GitHub, and lets nothing reach the network: it never
    /// answers. An address git rewrites to a folder would be no name.
    pub(crate) fn named_o_r(dir: &Path) {
        crate::forge::NO_GH.set(true);
        for (key, value) in [
            ("remote.origin.url", "https://github.com/o/r.git"),
            ("http.proxy", "http://127.0.0.1:1"),
        ] {
            super::git(dir, &["config", key, value]).unwrap();
        }
    }

    /// Puts `wt` on the head of `slug`'s pull request 7, in a clone of `o/r`: `other/lib` is a
    /// folder under `root` and holds it, `o/r` has it on a branch. The `why` of a host's spawn of
    /// its reviewer.
    pub(crate) fn elsewhere(root: &Path, wt: &Path, slug: &str) -> String {
        let git = |args: &[&str]| {
            let mut c = std::process::Command::new("git");
            c.args(["-c", "user.email=t@t", "-c", "user.name=t", "-C"]);
            assert!(c.arg(wt).args(args).status().unwrap().success(), "{args:?}");
        };
        named_o_r(wt);
        git(&["checkout", "-q", "--detach"]);
        git(&["commit", "-q", "--allow-empty", "-m", "the PR"]);
        if slug == "o/r" {
            git(&["update-ref", "refs/remotes/origin/pr", "HEAD"]);
        } else {
            let to = root.join("other.git").to_string_lossy().into_owned();
            git(&["init", "-q", "--bare", &to]);
            let key = format!("url.{to}.insteadOf");
            git(&["config", &key, &format!("https://github.com/{slug}.git")]);
            git(&["push", "-q", &to, "HEAD:refs/pull/7/head"]);
        }
        let head = super::git(wt, &["rev-parse", "HEAD"]).unwrap();
        format!(
            "agent:h/s/w READY {slug}#7 at {}; profile x has review = \"y\"",
            head.trim()
        )
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};

    /// #2882: a remote that hangs holds a pass for its one limit, not for one a tree; the next
    /// pass starts no second look beside one that runs, and hears its answer once it ends.
    #[tokio::test]
    async fn looks_that_hang_end_a_pass_in_one_limit_and_run_once_each() {
        let limit = Duration::from_millis(400);
        let started = Arc::new(AtomicUsize::new(0));
        let (go, gate) = mpsc::channel::<()>();
        let gate = Arc::new(Mutex::new(gate));
        let wanted = |head: &str| -> Vec<Wanted> {
            (0..3)
                .map(|n| {
                    let (started, gate) = (started.clone(), gate.clone());
                    Wanted {
                        path: format!("/looks/that/hang/{n}"),
                        head: head.into(),
                        look: Box::new(move || {
                            started.fetch_add(1, Ordering::SeqCst);
                            // Ends when the sender goes.
                            let _ = gate.lock().unwrap_or_else(|e| e.into_inner()).recv();
                            true
                        }),
                    }
                })
                .collect()
        };
        for head in ["a", "a", "moved"] {
            let from = Instant::now();
            let got = looks(wanted(head), tokio::time::Instant::now() + limit).await;
            assert_eq!(got, [Look::Running; 3]);
            let took = from.elapsed();
            assert!(took >= limit && took < limit * 2, "one limit: {took:?}");
        }
        drop(go);
        let later = tokio::time::Instant::now() + Duration::from_secs(30);
        assert_eq!(looks(wanted("a"), later).await, [Look::Settled; 3]);
        assert_eq!(started.load(Ordering::SeqCst), 3, "one look each");
    }

    #[tokio::test]
    async fn a_look_that_panics_settles_nothing_and_does_not_stay_running() {
        let wanted = vec![Wanted {
            path: "/looks/that/panic".into(),
            head: "a".into(),
            look: Box::new(|| panic!("a look that fails")),
        }];
        let later = tokio::time::Instant::now() + Duration::from_secs(30);
        assert_eq!(looks(wanted, later).await, [Look::Unsettled]);
    }
}
