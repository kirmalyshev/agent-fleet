//! `[review] readers` and `one_more_for` (#2823 part 11): the merge asks for posted reviews of so
//! many agents, on top of the lead's `READY`. Neither key set: nothing is asked.

use std::collections::{BTreeSet, HashSet};

use anyhow::{Result, bail};

use super::{Ask, Config, carried, verdict};
use crate::pr_lifecycle::{independent_reviewer, lead_author};
use crate::state::State;

/// How many readers this PR needs: the key's number, and one more where it touches a path of
/// `one_more_for`. `None`: none are asked for.
async fn needed(a: &Ask<'_>, cfg: &Config, head: &str) -> Result<Option<usize>> {
    let asks = &cfg.review;
    let more = !asks.one_more_for.is_empty() && {
        let paths = match &cfg.on_server {
            Some((co, tip)) => super::server::head_paths(co, tip, head).await?,
            None => crate::forge::changed_paths(a.via(), a.repo, a.pr).await?,
        };
        asks.one_more_for
            .iter()
            .any(|g| paths.iter().any(|p| crate::sweep::glob_match(g, p)))
    };
    Ok(match (asks.readers, more) {
        (None, false) => None,
        (n, more) => Some(n.unwrap_or(1).max(1) + usize::from(more)),
    })
}

/// Refuses the merge that fewer agents than asked have read at this head, or at a sha that only
/// clean merges of the base lead from to it. The PR's author and the lead who wrote the `READY`
/// are not readers. `--skip-review` waives it, as it does the due review.
pub(super) async fn hold(
    a: &Ask<'_>,
    cfg: &Config,
    state: Option<&State>,
    base: &str,
    head: &str,
    proven: &mut HashSet<String>,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let (repo, n) = (a.repo, a.pr);
    let Some(need) = needed(a, cfg, head).await? else {
        return Ok(());
    };
    if a.skip_review.is_some() {
        say(format!(
            "#{n}: {need} readers not asked for: review skipped"
        ));
        return Ok(());
    }
    let Some(open) = state.and_then(|s| s.open_pr(repo, n)) else {
        bail!("#{n}: the hub shows no record of it, so no reader shows: retry");
    };
    let lead = verdict(repo, n, state).ok().map(|(_, by)| by.to_string());
    let worker = open.ready.as_ref().map(|r| r.worker.as_str()).unwrap_or("");
    let mut read = BTreeSet::new();
    for post in open.review_posts.iter().chain(&open.recorded_reviews) {
        let by = post.by.as_str();
        if read.contains(by)
            || lead.as_deref() == Some(by)
            || lead_author(open, by)
            || !independent_reviewer(open, by, worker)
        {
            continue;
        }
        if post.sha.eq_ignore_ascii_case(head)
            || carried(a, base, head, &post.sha, proven, say).await.is_ok()
        {
            read.insert(by);
        }
    }
    if read.len() >= need {
        return Ok(());
    }
    let have = match read.is_empty() {
        true => "nobody".to_string(),
        false => read.iter().copied().collect::<Vec<_>>().join(", "),
    };
    bail!(
        "#{n}: {} more posted review(s) needed at {head}, {need} in all ([review]); read by {have}. Start one more reader: `agent-fleet spawn {repo} --reviews {} --name rv{n}-reader{}`; it ends with `agent-fleet review-posted`",
        need - read.len(),
        crate::forge::pr_name(repo, n),
        read.len() + 1
    );
}
