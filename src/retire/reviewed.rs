//! #2882: whether the repository of a reviewed pull request holds a tree's commit. A reviewer's
//! tree can stand in a checkout of another repository, whose remote never had that commit. The
//! fleet's records only say which pull requests to ask about (`State::reviewed_prs`); what proves
//! is the answer of that repository's own remote, asked at that moment. No answer proves nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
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

/// `look` for the tree at `path` with HEAD `head`, asked again once its answer is old.
pub(crate) fn remembered(path: &str, head: &str, look: impl FnOnce() -> bool) -> bool {
    type Known = BTreeMap<PathBuf, (String, Instant, bool)>;
    static KNOWN: std::sync::Mutex<Known> = std::sync::Mutex::new(BTreeMap::new());
    let at = PathBuf::from(path);
    let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((of, when, said)) = known().get(&at)
        && of == head
        && when.elapsed() < if *said { PROVED } else { UNPROVED }
    {
        return *said;
    }
    let said = look();
    known().insert(at, (head.to_string(), Instant::now(), said));
    said
}
