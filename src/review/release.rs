//! Release at READY (#566, `[review] release = "ready"`): a finished implementer that cannot run
//! review subagents has its pane closed once its reviewer works in its tree. Only the pane goes:
//! no `retire.requested` is written, so the tree and branch stay for the reviewer and for the fix
//! agent a later change spawns into them (#562).

use std::collections::BTreeMap;
use std::path::Path;

use chrono::Utc;

use super::{Repo, find_spawn, lead_of, pr_of};
use crate::agent_id::agent_place;
use crate::event::AgentState;
use crate::fleet_config::Release;
use crate::handoff::Why;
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
    unproven: &dyn Fn(Option<&str>) -> bool,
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
        if !s.agents.get(worker).is_some_and(|a| {
            matches!(a.state, AgentState::Idle | AgentState::Done) && !unproven(a.kind.as_deref())
        }) {
            continue;
        }
        let Some(sp) = find_spawn(s, worker).filter(|sp| !sp.request.in_place && !sp.adopted)
        else {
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
    let unproven = |kind: Option<&str>| host.cfg.mux.state_from_a_file(kind);
    for d in due(state, &host.cfg.host, &host.cfg.session, repos, &unproven) {
        let what = format!("{}#{} ({})", d.repo, d.pr, crate::agent_id::short(&d.agent));
        let why = match refusal(&d.tree, &d.sha).await {
            Some(why) => why,
            None => {
                match crate::retire::close_pane_only(
                    state,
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
            answer_by: None,
        });
        host.publish(host.presence(m)).await;
    }
}

/// One fix agent owed: the released implementer is down and its PR's review posted findings.
#[derive(Debug, PartialEq)]
pub(crate) struct Fix {
    /// The released implementer's spawn id, and its record's agent.
    pub spawn: String,
    pub agent: String,
    /// The profile of the fix agent: the author's, else its `fallback` while the author's kind
    /// is out of quota.
    pub to: String,
    pub note: String,
    pub repo: String,
    pub pr: u64,
    pub lead: String,
}

/// The fix agents this host owes (#566): a PR whose review is `Reviewed` with findings at the
/// sha of its implementer's newest READY, in a repository set to `release = "ready"`, whose
/// implementer (on this host, a profile with `review`) is down and has no replacement open or
/// done. The handoff table is the "never two for one review": a `Requested` or `Replaced` spawn
/// refuses a second request, and the fix agent's own READY at a new sha starts a new review.
#[cfg(test)]
pub(crate) fn fix_due(
    s: &State,
    host: &str,
    session: &str,
    repos: &BTreeMap<String, Repo>,
) -> Vec<Fix> {
    fixes(s, host, session, repos)
        .into_iter()
        .filter_map(|(f, failed)| failed.is_none().then_some(f))
        .collect()
}

/// Every fix agent in play, with why its handoff failed when it did. The table lets a request
/// follow `Failed`, so a failed fix agent would be respawned on every pass: it is not due
/// again, and the lead decides (a new READY starts a new review).
fn fixes(
    s: &State,
    host: &str,
    session: &str,
    repos: &BTreeMap<String, Repo>,
) -> Vec<(Fix, Option<String>)> {
    let now = Utc::now();
    let mut out = Vec::new();
    for (key, lifecycle) in &s.prs {
        let PrLifecycle::Open(open) = lifecycle else {
            continue;
        };
        let ReviewState::Reviewed {
            sha, findings, by, ..
        } = &open.review
        else {
            continue;
        };
        let (Some(imp), Some(ready)) = (
            open.implementer.as_ref(),
            open.ready.as_ref().filter(|r| same_sha(&r.sha, sha)),
        ) else {
            continue;
        };
        let Some((slug, pr)) = pr_of(key, "") else {
            continue;
        };
        if *findings == 0
            || agent_place(imp) != Some((host, session))
            || !matches!(s.life(imp, now), Life::Down { .. } | Life::Gone { .. })
        {
            continue;
        }
        let Some((spawn, sp)) = crate::state::find_spawn_entry(s, imp) else {
            continue;
        };
        let Some(repo) = repos.get(&sp.request.repo) else {
            continue;
        };
        let Some(prof) = repo.cfg.profiles.get(&sp.request.profile) else {
            continue;
        };
        if repo.cfg.review.release != Release::Ready
            || prof.review.is_empty()
            || sp.request.in_place
            // Never handed off by the fleet: its worktree is a person's (#1382).
            || sp.adopted
        {
            continue;
        }
        let failed = match &sp.handoff {
            crate::handoff::Handoff::Failed { why, .. } => Some(why.clone()),
            h if !crate::handoff::may_request(h, Why::Release) => continue,
            _ => None,
        };
        let blocked = |p: &crate::fleet_config::Profile| {
            crate::spawn::quota_block_reason(s, host, &crate::fleet_config::quota_kind(p), now)
                .is_some()
        };
        let to = if blocked(prof) {
            match prof
                .fallback
                .as_ref()
                .filter(|f| repo.cfg.same_class(&sp.request.profile, f))
                .filter(|f| repo.cfg.profiles.get(*f).is_some_and(|p| !blocked(p)))
            {
                Some(f) => f.clone(),
                None => continue,
            }
        } else {
            sp.request.profile.clone()
        };
        let n = if *findings == 1 {
            "1 finding".to_string()
        } else {
            format!("{findings} findings")
        };
        out.push((Fix {
            spawn: spawn.clone(),
            agent: imp.clone(),
            to,
            note: format!(
                "{slug}#{pr} was reviewed at {sha} by {}: {n}. Read the review comment on the PR, fix them, push, and report READY with the new sha. {} was released at READY and this is its worktree.",
                crate::agent_id::short(by),
                crate::agent_id::short(imp)
            ),
            repo: slug,
            pr,
            lead: lead_of(s, imp, ready.lead.clone()),
        }, failed));
    }
    out
}

/// The host's side: one handoff per `fix_due`, into the released tree. A refusal is told to the
/// lead once per reason and asked again on the next pass.
pub(crate) async fn run_fixes(
    host: &crate::host::Host,
    state: &State,
    repos: &BTreeMap<String, Repo>,
    warned: &mut std::collections::HashSet<String>,
) {
    for (f, failed) in fixes(state, &host.cfg.host, &host.cfg.session, repos) {
        let Some(sp) = state.spawns.get(&f.spawn) else {
            continue;
        };
        let err = match failed {
            Some(why) => {
                format!("its last try failed ({why}); not retried, send a new READY or hand it off")
            }
            None => {
                match crate::handoff::hand_off(
                    host,
                    state,
                    &f.spawn,
                    sp,
                    &f.to,
                    &f.note,
                    Why::Release,
                )
                .await
                {
                    Ok(_) => {
                        eprintln!(
                            "agent-fleet host: review: {}#{}: fix agent ({}) spawned into {}'s tree",
                            f.repo,
                            f.pr,
                            f.to,
                            crate::agent_id::short(&f.agent)
                        );
                        continue;
                    }
                    Err(e) => format!("{e:#}"),
                }
            }
        };
        let text = format!(
            "{}#{}: the fix agent for its review findings was not started: {err}",
            f.repo, f.pr
        );
        if !super::warn_once(warned, text.clone()) {
            continue;
        }
        let m = crate::event::Known::MsgSent(crate::event::MsgSent {
            to: f.lead,
            kind: "BLOCKED".into(),
            reference: format!("{}#{}", f.repo, f.pr),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        host.publish(host.presence(m)).await;
    }
}

/// A clean review of a released implementer's PR (#566): `Reviewed` with no findings at the sha
/// of its newest READY, in a `release = "ready"` repository, its implementer on this host and
/// down. Nothing is spawned; the lead is told the PR is clean at that sha.
#[derive(Debug, PartialEq)]
pub(crate) struct Clean {
    pub repo: String,
    pub pr: u64,
    pub sha: String,
    pub lead: String,
}

pub(crate) fn clean_due(
    s: &State,
    host: &str,
    session: &str,
    repos: &BTreeMap<String, Repo>,
) -> Vec<Clean> {
    let now = Utc::now();
    let mut out = Vec::new();
    for (key, lifecycle) in &s.prs {
        let PrLifecycle::Open(open) = lifecycle else {
            continue;
        };
        let ReviewState::Reviewed {
            sha, findings: 0, ..
        } = &open.review
        else {
            continue;
        };
        let (Some(imp), Some(ready)) = (
            open.implementer.as_ref(),
            open.ready.as_ref().filter(|r| same_sha(&r.sha, sha)),
        ) else {
            continue;
        };
        let Some((slug, pr)) = pr_of(key, "") else {
            continue;
        };
        if agent_place(imp) != Some((host, session))
            || !matches!(s.life(imp, now), Life::Down { .. } | Life::Gone { .. })
        {
            continue;
        }
        let Some((_, sp)) = crate::state::find_spawn_entry(s, imp) else {
            continue;
        };
        let released = repos.get(&sp.request.repo).is_some_and(|r| {
            r.cfg.review.release == Release::Ready
                && !sp.request.in_place
                && r.cfg
                    .profiles
                    .get(&sp.request.profile)
                    .is_some_and(|p| !p.review.is_empty())
        });
        if released {
            out.push(Clean {
                repo: slug,
                pr,
                sha: sha.clone(),
                lead: lead_of(s, imp, ready.lead.clone()),
            });
        }
    }
    out
}

/// One tell per clean review, kept in `warned` (a host restart may repeat it once).
pub(crate) async fn run_clean(
    host: &crate::host::Host,
    state: &State,
    repos: &BTreeMap<String, Repo>,
    warned: &mut std::collections::HashSet<String>,
) {
    for c in clean_due(state, &host.cfg.host, &host.cfg.session, repos) {
        let text = format!(
            "{}#{}: reviewed at {}, no findings; the PR is clean at that sha and nothing was spawned.",
            c.repo, c.pr, c.sha
        );
        if !warned.insert(format!("clean {}#{}@{}", c.repo, c.pr, c.sha)) {
            continue;
        }
        let m = crate::event::Known::MsgSent(crate::event::MsgSent {
            to: c.lead,
            kind: "REVIEW".into(),
            reference: format!("{}#{}", c.repo, c.pr),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        host.publish(host.presence(m)).await;
    }
}
