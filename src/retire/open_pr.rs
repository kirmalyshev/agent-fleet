//! The host's half of letting an agent go whose pull request stays open (#3185): its worktree and
//! GitHub's word. The state's half is `release_wait::shown`. Every answer that is missing keeps
//! the agent. Nothing here touches the branch or the pull request.

use std::path::Path;

use crate::state::State;
use crate::worktree::OpenHead;

/// Why `agent` stays while `found`, the open pull requests on its branches, are open. `None`: all
/// four conditions are proved.
pub(super) fn keeps(
    state: &State,
    agent: &str,
    tree: Option<&Path>,
    found: &[&OpenHead],
) -> Option<String> {
    let waits = match crate::release_wait::shown(state, agent) {
        Ok(waits) => waits,
        Err(missing) => return Some(missing.join("; ")),
    };
    let [pr] = found else {
        return Some("more than one open pull request is on its branches".into());
    };
    let Some(tree) = tree else {
        return Some("its worktree is gone, so nothing shows that all of it is pushed".into());
    };
    if pr.number != waits.pr || pr.fork {
        return Some(format!("its READY was for #{}, not for this one", waits.pr));
    }
    let branch = super::branch_of(tree);
    if branch != pr.branch {
        return Some(format!("its worktree is not on {} now", pr.branch));
    }
    let push = format!("push all of it to {branch} and say READY at that head");
    let Some(head) = pr.sha.as_deref().filter(|h| !h.is_empty()) else {
        return Some("GitHub did not name the head of the pull request".into());
    };
    if head != waits.sha {
        return Some(format!(
            "the pull request is at {head}, its READY was at {}: {push}",
            waits.sha
        ));
    }
    match super::git(tree, &["rev-parse", "HEAD"]) {
        Some(at) if at.trim() == head => {}
        Some(at) => {
            return Some(format!(
                "its worktree is at {}, the pull request at {head}: {push}",
                at.trim()
            ));
        }
        None => return Some("the head of its worktree cannot be read".into()),
    }
    match pr.review.as_deref() {
        Some("CHANGES_REQUESTED") => {
            return Some("a review on GitHub asks for changes".into());
        }
        Some(_) => {}
        None => return Some("GitHub did not say what the reviews decided".into()),
    }
    left_in(tree).map(|why| format!("{why}: {push}"))
}

/// What of `tree` is on no branch of the remote, or cannot be read.
fn left_in(tree: &Path) -> Option<String> {
    super::live_work(tree, &|_: &Path, _: &str| false).or_else(|| super::work_refuses(tree, false))
}
