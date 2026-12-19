//! Release at READY (#566, `[review] release = "ready"`): a finished implementer that cannot run
//! review subagents has its pane closed once its reviewer works in its tree. Only the pane goes:
//! no `retire.requested` is written, so the tree and branch stay for the reviewer and for the fix
//! agent a later change spawns into them (#562).

use std::collections::BTreeMap;
use std::path::Path;

use chrono::Utc;

use super::{Repo, agent_place, find_spawn, lead_of, pr_of};
use crate::event::AgentState;
use crate::fleet_config::Release;
use crate::pr_lifecycle::{PrLifecycle, ReviewState, same_sha};
use crate::presence::Life;
use crate::state::State;

/// One implementer to release: its pane closes, its tree stays.
#[derive(Debug, PartialEq)]
pub(crate) struct Due {
    pub agent: String,
    pub pane: Option<String>,
    pub tree: String,
    pub repo: String,
    pub pr: u64,
    pub sha: String,
    /// Who is told when the release is refused.
    pub lead: String,
}

/// The implementers this host owes a release: the PR's review is `Running` at the sha of the
/// implementer's newest READY, its repository sets `release = "ready"`, its profile names a
/// `review` profile (it cannot review itself), it is up on this host and at rest (idle or done), and the reviewer works in
/// the implementer's own tree (#569). A claude author reviews itself and never appears.
pub(crate) fn due(
    s: &State,
    host: &str,
    session: &str,
    repos: &BTreeMap<String, Repo>,
) -> Vec<Due> {
    let now = Utc::now();
    let mut out = Vec::new();
    for (key, lifecycle) in &s.prs {
        let PrLifecycle::Open(open) = lifecycle else {
            continue;
        };
        let ReviewState::Running {
            sha,
            worker,
            reviewer,
            ..
        } = &open.review
        else {
            continue;
        };
        let Some(ready) = open.ready.as_ref().filter(|r| same_sha(&r.sha, sha)) else {
            continue;
        };
        let Some((slug, pr)) = pr_of(key, "") else {
            continue;
        };
        if agent_place(worker) != Some((host, session)) || s.life(worker, now) != Life::Up {
            continue;
        }
        // A working or blocked agent is mid-turn: closing its pane would cut it off.
        if !s
            .agents
            .get(worker)
            .is_some_and(|a| matches!(a.state, AgentState::Idle | AgentState::Done))
        {
            continue;
        }
        let Some(sp) = find_spawn(s, worker).filter(|sp| !sp.request.in_place) else {
            continue;
        };
        let Some(repo) = repos.get(&sp.request.repo) else {
            continue;
        };
        let reviews_elsewhere = repo
            .cfg
            .profiles
            .get(&sp.request.profile)
            .is_some_and(|p| !p.review.is_empty());
        if repo.cfg.review.release != Release::Ready || !reviews_elsewhere {
            continue;
        }
        let Some(r) = sp.result().filter(|r| r.ok) else {
            continue;
        };
        let Some(tree) = r.worktree.clone() else {
            continue;
        };
        // The reviewer must already be in this tree: a light review tree is no reason to close
        // the author's pane.
        let borrowed = find_spawn(s, reviewer)
            .and_then(|rs| rs.request.worktree.as_deref())
            .is_some_and(|t| crate::scan::real(t) == crate::scan::real(&tree));
        if !borrowed {
            continue;
        }
        out.push(Due {
            agent: worker.clone(),
            pane: s
                .agents
                .get(worker)
                .and_then(|a| a.pane.clone())
                .or_else(|| r.pane.clone()),
            tree,
            repo: slug,
            pr,
            sha: sha.clone(),
            lead: lead_of(s, worker, ready.lead.clone()),
        });
    }
    out
}

/// Why `tree` must not be released, read live from git: uncommitted changes, a HEAD that is not
/// the READY sha, or a READY sha that is not the branch's pushed head. `None`: safe to close.
pub(crate) async fn refusal(tree: &str, sha: &str) -> Option<String> {
    let git = |args: &'static [&'static str]| crate::sweep::git(Path::new(tree), args);
    match git(&["status", "--porcelain"]).await {
        Ok(out) if out.trim().is_empty() => {}
        Ok(_) => return Some("its worktree has uncommitted changes".into()),
        Err(e) => return Some(format!("its worktree could not be read: {e}")),
    }
    match git(&["rev-parse", "HEAD"]).await {
        Ok(head) if same_sha(head.trim(), sha) => {}
        Ok(head) => {
            return Some(format!(
                "its worktree is at {}, not the READY sha",
                head.trim().chars().take(7).collect::<String>()
            ));
        }
        Err(e) => return Some(format!("its worktree could not be read: {e}")),
    }
    match git(&["rev-parse", "@{upstream}"]).await {
        Ok(up) if same_sha(up.trim(), sha) => None,
        Ok(_) => Some("the READY sha is not the pushed head of its branch".into()),
        Err(_) => Some("its branch has no pushed upstream to compare the READY sha with".into()),
    }
}

/// The host's side: for each implementer `due`, close its pane when `refusal` finds nothing, else
/// tell its lead why, once per reason. A close that fails is told the same way and asked again.
pub(crate) async fn run(
    host: &crate::host::Host,
    state: &State,
    repos: &BTreeMap<String, Repo>,
    warned: &mut std::collections::HashSet<String>,
) {
    for d in due(state, &host.cfg.host, &host.cfg.session, repos) {
        let what = format!("{}#{} ({})", d.repo, d.pr, crate::host::short(&d.agent));
        let why = match refusal(&d.tree, &d.sha).await {
            Some(why) => why,
            None => {
                match crate::retire::close_pane_only(
                    &d.agent,
                    d.pane.as_deref(),
                    Some(&host.cfg.mux),
                )
                .await
                {
                    Ok(()) => {
                        eprintln!(
                            "agent-fleet host: review: {what}: released, pane closed, tree kept"
                        );
                        continue;
                    }
                    Err(e) => format!("its pane did not close: {e:#}"),
                }
            }
        };
        let text = format!("{what} not released at READY: {why}; it keeps its seat");
        if !super::warn_once(warned, text.clone()) {
            continue;
        }
        let m = crate::event::Known::MsgSent(crate::event::MsgSent {
            to: d.lead,
            kind: "BLOCKED".into(),
            reference: format!("{}#{}", d.repo, d.pr),
            text,
            closes: Vec::new(),
            group: None,
        });
        host.publish(host.presence(m)).await;
    }
}
