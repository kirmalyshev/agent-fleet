//! The host's side of retiring: `retire.requested` run and answered once each, with its durable
//! journal (the spool), and `trees.requested`, asked of the other hosts after a retire to take
//! the trees the agent left there. The guarded retire itself is `super`'s.

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    Decide, Here, PathArgs, Rechecked, clones, done, merged_head, run_here,
    run_unrecorded_rechecked, sweep, unrecorded,
};
use crate::event::{Envelope, RetireOutcome, RetireResult};

/// After `agent` retired on `here`: one `trees.requested` for each other host up (a
/// `host.health` in the last 3 minutes), to take the trees the agent left there. None unless
/// `outcome` removed it: a kept or refused agent still uses its trees.
pub fn sweep_requests(
    s: &crate::state::State,
    agent: &str,
    repo: &str,
    here: &str,
    now: chrono::DateTime<chrono::Utc>,
    outcome: RetireOutcome,
) -> Vec<crate::event::TreesRequested> {
    if !outcome.removed() {
        return Vec::new();
    }
    s.hosts
        .iter()
        .filter(|(h, x)| h.as_str() != here && now - x.ts <= chrono::Duration::minutes(3))
        .map(|(h, _)| crate::event::TreesRequested {
            agent: agent.to_string(),
            host: h.clone(),
            repo: repo.to_string(),
        })
        .collect()
}

/// Each asked host's answer to its `trees.requested` (`asked`: host, request id), as
/// `on <host>: <text>`, waiting up to 30 s; a host that has not answered by then is named so.
pub async fn wait_sweeps(
    client: &crate::client::Client,
    asked: &[(String, String)],
) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let s = client.state().await.ok();
        let answer = |id: &str| s.as_ref()?.sweeps.get(id)?.result().cloned();
        if asked.iter().all(|(_, id)| answer(id).is_some())
            || tokio::time::Instant::now() >= deadline
        {
            return asked
                .iter()
                .map(|(h, id)| match answer(id) {
                    Some(r) => format!("on {h}: {}", r.text),
                    None => format!("on {h}: no answer within 30 s (trees.requested {id})"),
                })
                .collect();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The `trees.requested` this host still owes: naming it, unanswered, not expired, and — when
/// a request names the retire that asked — of a retire that removed the agent. A kept or
/// refused retire's agent still uses its trees, so a request written for it is refused here.
/// `seen` holds the ones already taken up (`Running`, host-local: the fold cannot see them).
fn due_sweeps(
    state: &crate::state::State,
    host: &str,
    seen: &mut std::collections::HashSet<String>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<(String, crate::event::TreesRequested)> {
    seen.retain(|id| state.sweeps.get(id).is_some_and(|w| w.result().is_none()));
    state
        .sweeps
        .iter()
        .filter(|(id, w)| {
            w.request.host == host
                && w.result().is_none()
                && !w.expired(now)
                && w.retire.as_ref().is_none_or(|r| {
                    state
                        .retire(r)
                        .is_none_or(|x| x.closed().is_none_or(|(outcome, _)| outcome.removed()))
                })
                && seen.insert((*id).clone())
        })
        .map(|(id, w)| (id.clone(), w.request.clone()))
        .collect()
}

/// The host's side of `trees.requested`: each asked of this host, unanswered and young, once.
/// Its clones of the repository are its connected checkout and every main checkout its worktree
/// reports name (`clones`); an answer says what went and what stayed.
pub async fn serve_sweeps(host: &crate::host::Host, seen: &mut std::collections::HashSet<String>) {
    let Ok(view) = host.view() else { return };
    let state = &view.state;
    let due = due_sweeps(state, &host.cfg.host, seen, chrono::Utc::now());
    for (id, req) in due {
        // Two host agents (herdr sessions) on one machine both see the request: one machine
        // lock, and a request already answered when it is taken is left alone.
        let lock = std::env::temp_dir().join("agent-fleet-trees.lock");
        let Ok(_held) =
            crate::lock::lock_file(&lock, Duration::ZERO, "another host agent's sweep").await
        else {
            seen.remove(&id);
            continue;
        };
        if host.view().is_ok_and(|v| {
            v.state
                .sweeps
                .get(&id)
                .is_some_and(|w| w.result().is_some())
        }) {
            continue;
        }
        let Some(_busy) = host.busy_guard(format!("tree sweep of {}", req.agent)) else {
            seen.remove(&id);
            continue;
        };
        let connected = host
            .cfg
            .checkouts_now()
            .ok()
            .and_then(|mut c| c.remove(&req.repo));
        // No connected checkout: a clone the host's worktree reports name for the repository.
        let start = connected.or_else(|| {
            state
                .worktrees
                .values()
                .filter(|w| w.state.host == host.cfg.host)
                .map(|w| PathBuf::from(&w.state.repo))
                .find(|p| crate::fleet_config::slug_of(p).as_deref() == Some(req.repo.as_str()))
        });
        let (ok, text) = match start {
            None => (false, format!("no clone of {} on this host", req.repo)),
            Some(c) => {
                let clones = clones(state, &host.cfg.host, &c);
                let merged = |t: &std::path::Path, sha: &str| {
                    merged_head(t, &req.repo, sha)
                        || super::reviewed::saved(state, Some(&req.agent), &req.repo, t, sha)
                            == Some(true)
                };
                sweep(state, &clones, &req.agent, &merged).await
            }
        };
        host.publish(
            host.presence(crate::event::Known::TreesResult(
                crate::event::TreesResult {
                    agent: req.agent.clone(),
                    ok,
                    text,
                },
            ))
            .re(&id),
        )
        .await;
    }
}

/// How long `retire` waits for the answer of its own host before it leaves the retire queued.
const RESULT_WAIT: Duration = Duration::from_secs(5 * 60);

/// Follows the hub until the request's `retire.result` arrives, for `RESULT_WAIT`: a retire
/// waits on locks (90 s) and the repository's hook.
pub async fn wait_result(client: &crate::client::Client, id: &str) -> Result<RetireResult> {
    let result = |s: crate::state::State| {
        let r = s.retire(id)?;
        let (outcome, text) = r.closed()?;
        let agent = r.request.agent.clone();
        Some(RetireResult::new(agent, outcome, text.to_string()))
    };
    let (poll, limit) = (Duration::from_secs(1), RESULT_WAIT);
    let done =
        crate::client::follow(|| client.state(), "retire result", poll, limit, result).await?;
    done.map_err(|last| {
        anyhow!(
            "no retire.result for {id} within 5 min; it stays queued: read it with `agent-fleet retire --result {id}`. If none ever comes, the agent's host may be down or too old: check `agent-fleet doctor`{last}"
        )
    })
}

/// Why an open request must not run any more: the agent it was asked of is not the one there
/// now, or a rule's agent got work since.
pub fn stale(state: &crate::state::State, r: &crate::retire_state::Retire) -> Option<String> {
    let agent = &r.request.agent;
    let up = state.agents.get(agent);
    if r.newer_life(up.map(|a| a.life.as_str())) || state.respawned_since(agent, r.since) {
        return Some(format!(
            "{agent} began a newer life after this retire was asked"
        ));
    }
    let idle_rule = r.request.rule.as_deref() == Some(crate::idle::AUTO_RETIRE_RULE);
    let review_rule = r.request.rule.as_deref() == Some(crate::state::RECORDED_RETIRE_RULE);
    let ended_rule = r.request.rule.as_deref() == Some(crate::state::TASK_ENDED_RULE);
    // No rule takes an agent that came back to a task its exit released (#2215); a retire by
    // name still does.
    if (idle_rule || review_rule || ended_rule)
        && up.is_some_and(|a| crate::recommend::released_by_exit(state, agent, a) > 0)
    {
        return Some(format!(
            "{agent} has an unfinished task its exit released and it has not claimed again"
        ));
    }
    // Judged over the whole idle stretch the rule relied on, not from `r.since`: work can
    // arrive between the decision and the request. The task.ended ask is re-judged on the
    // bound it was decided by — a lead tell unanswered past `idle::STALE_TELL` is not
    // waiting work for it (#913); the other rules keep the tell unbounded.
    let by_lead = r.by.starts_with("agent:");
    let waiting = up.is_some_and(|a| {
        if ended_rule {
            // `Working` is judged below, as new work.
            crate::idle::ended_keeps(
                state,
                agent,
                a,
                chrono::Utc::now(),
                by_lead.then_some(r.by.as_str()),
            )
            .iter()
            .any(|k| *k != crate::recommend::Keep::Working)
        } else if review_rule {
            crate::idle::waiting_reviewer(state, agent, a, chrono::Utc::now())
        } else {
            crate::idle::waiting_work(state, agent, a)
        }
    });
    let new_work = up.is_some_and(|a| {
        a.state == crate::event::AgentState::Working
            || a.worked
                .is_some_and(|t| t > r.since - crate::idle::RETIRE_AFTER)
    }) || waiting;
    if ended_rule
        && let Some(why) =
            crate::idle::moved_since(state, agent, by_lead, r.since, chrono::Utc::now())
    {
        return Some(format!("{agent}: {why}"));
    }
    // #2797: what ended its work still stands. At a prompt it needs nothing that ended. One that
    // is down (a host restarted after the pane closed) has no pane to keep: its tree's proofs decide.
    if ended_rule
        && up.is_some()
        && !crate::idle::stood(state, agent, chrono::Utc::now())
        && let Err(why) = crate::work_ended::ended(state, agent, by_lead)
    {
        return Some(format!("{agent}: {why}"));
    }
    if idle_rule && new_work {
        return Some(format!("{agent} has new work since it was idle"));
    }
    // The review rule's decision point is the request itself: a reviewer working since is not
    // the idle pane the host chose to retire, and work already waiting for it is the lead's or
    // operator's call first.
    let review_new_work = up.is_some_and(|a| {
        a.state == crate::event::AgentState::Working || a.worked.is_some_and(|t| t > r.since)
    }) || waiting;
    if review_rule && review_new_work {
        return Some(format!(
            "{agent} has new work since its review was recorded"
        ));
    }
    // The task.ended rule is judged on the same new work, at the same point (#903, #913).
    (ended_rule && review_new_work).then(|| format!("{agent} has new work since its task ended"))
}

/// The cleanup's proofs that only the host can make, for a rule ask an agent wrote: a lead's
/// `retire` with no card (#2674). The host's own asks passed them before they were written.
pub(crate) async fn unproven_here(
    host: &crate::host::Host,
    state: &crate::state::State,
    r: &crate::retire_state::Retire,
) -> Option<String> {
    if r.request.rule.is_none() || !r.by.starts_with("agent:") {
        return None;
    }
    let agent = &r.request.agent;
    if let Some(why) = crate::idle::cleanup_off(host, state, agent) {
        return Some(why.into());
    }
    let up = state.agents.get(agent)?;
    let Some(pane) = up.pane.as_deref() else {
        return Some(format!("{agent}: its pane is not known"));
    };
    // At a prompt there is no input box to judge; `before_close` reads the prompt itself.
    if up.state == crate::event::AgentState::Blocked {
        return None;
    }
    super::pane_quiet(&host.cfg.mux, up, pane)
        .await
        .err()
        .map(|why| format!("{agent}: {why}"))
}

/// Why the run of `id` must not close anything any more.
fn void(state: &crate::state::State, id: &str) -> Option<String> {
    match state.retire(id).filter(|r| r.open()) {
        Some(r) => stale(state, r),
        None => Some("this retire was answered elsewhere".into()),
    }
}

/// [`before_close`] as the question a retire asks.
struct BeforeClose<'a> {
    host: &'a crate::host::Host,
    id: &'a str,
}

impl crate::retire::Asks for BeforeClose<'_> {
    fn ask(&self) -> Rechecked<'_> {
        Box::pin(before_close(self.host, self.id))
    }
}

/// The host's last question before a pane closes: `void`, and for a retire an idle rule asked,
/// whether an open PR keeps the agent (#1444). The review rule's reviewer ends with its PR open.
async fn before_close(host: &crate::host::Host, id: &str) -> Option<String> {
    let view = match host.view() {
        Ok(v) => v,
        Err(e) => return Some(format!("the fleet state cannot be read: {e:#}")),
    };
    let open = host.open_heads.lock().unwrap().clone();
    let merged = host.merged_prs.lock().unwrap().clone();
    // It asks remotes and `gh`: off the thread that also serves every other loop (#2830).
    let (asked, of) = (view.clone(), id.to_string());
    let kept = tokio::task::spawn_blocking(move || {
        kept_by_pr(&asked.state, &of, open.as_ref(), merged.as_ref())
    });
    match kept.await {
        Ok(None) => {}
        Ok(why) => return why,
        Err(e) => return Some(format!("the PR lookup ended: {e}")),
    }
    // The lookup can take 115 s with one remote, 20 s more per further one, and `gh` may
    // queue: what arrived meanwhile is read after it.
    let v = match host.view() {
        Ok(v) => v,
        Err(e) => return Some(format!("the fleet state cannot be read: {e:#}")),
    };
    match void(&v.state, id) {
        None => prompt_gone(host, &v.state, id).await,
        why => why,
    }
}

/// For the `task.ended` rule's retire of an agent at its prompts (#2891): why the pane must
/// stay after all. Read right before the close: the prompt still on the screen, or the clock
/// still standing over its rest, and no key of a person since the first question.
async fn prompt_gone(
    host: &crate::host::Host,
    state: &crate::state::State,
    id: &str,
) -> Option<String> {
    let r = &state.retire(id)?.request;
    if r.rule.as_deref() != Some(crate::state::TASK_ENDED_RULE) {
        return None;
    }
    let agent = &r.agent;
    let by_lead = state.retire(id)?.by.starts_with("agent:");
    crate::idle::not_at_prompt(host, state, agent, by_lead)
        .await
        .map(|why| format!("{agent}: {why}"))
}

/// `State::scratch_names` in the view as it is now, for the hold (#1627). A spawn this host
/// runs is in its view before it takes a scratch dir.
fn scratch_names(host: &crate::host::Host, agent: &str) -> Result<Vec<String>, String> {
    let view = host.view().map_err(|e| format!("{e:#}"))?;
    Ok(view
        .state
        .scratch_names(agent)
        .map(str::to_string)
        .collect())
}

/// `open_pr_keeps` for the retire `id`, when an idle rule asked for it, and for the rule of a
/// task that ended `merged_pr_keeps`.
fn kept_by_pr(
    state: &crate::state::State,
    id: &str,
    open: &dyn Fn(&str) -> Result<Vec<crate::worktree::OpenHead>>,
    merged: &super::MergedPrs,
) -> Option<String> {
    let by_lead = state.retire(id)?.by.starts_with("agent:");
    let r = &state.retire(id)?.request;
    matches!(
        r.rule.as_deref(),
        Some(crate::state::TASK_ENDED_RULE | crate::idle::AUTO_RETIRE_RULE)
    )
    .then(|| super::open_pr_keeps(state, &r.agent, open))?
    .or_else(|| {
        (r.rule.as_deref() == Some(crate::state::TASK_ENDED_RULE))
            .then(|| super::merged_pr_keeps(state, &r.agent, by_lead, merged))?
    })
}

fn expired(r: &crate::retire_state::Retire, now: chrono::DateTime<chrono::Utc>) -> bool {
    now - r.since > crate::state::REQUEST_MAX_AGE
}

/// The open `retire.requested` ids this host should answer: its own, not seen before. One
/// older than a spawn request may be is answered `expired`, not run.
pub fn due(
    state: &crate::state::State,
    host: &str,
    session: &str,
    seen: &mut std::collections::HashSet<String>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<String> {
    seen.retain(|id| state.retire_id_open(id));
    state
        .retires
        .iter()
        .filter(|(id, r)| {
            r.request.host == host
                // One host agent per herdr session: pane ids repeat across sessions, so only the
                // session the agent runs in may close its pane.
                // Much later any session may answer `expired`: that touches no pane, and the
                // agent's session or spawn record may be gone. Not at once: the owner may still
                // be running a retire it took just before the request expired.
                && (now - r.since > crate::state::REQUEST_MAX_AGE * 2
                    || crate::state::find_spawn(state, &r.request.agent)
                        .is_some_and(|sp| sp.request.session == session)
                    // The record may have aged out: the full agent id still names its herdr
                    // session (`agent:<host>/<session>/<name>`).
                    || r.request.agent.split('/').nth(1) == Some(session))
                && r.open()
                && seen.insert((*id).clone())
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// The host's retire journal directory, under the instance data dir.
const SPOOL_DIR: &str = "retire-spool";
const SPOOL_MAX_AGE: chrono::Duration = chrono::Duration::hours(24);

/// What is durable about one taken request. `running` (with the tree of an unrecorded agent,
/// once known: a rerun can no longer find it after the pane closed) is replaced by `answer`
/// before anything is published; a restart then sends the same events again instead of running
/// the retire again. A file still `running` after a crash means no answer was completed, so the
/// request is taken up again.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum SpoolEntry {
    Running {
        tree: Option<String>,
    },
    Answer {
        id: String,
        /// Not yet accepted: the follow-ups (the lead's BLOCKED, sweep requests), then the
        /// `retire.result`.
        send: Vec<Envelope<crate::event::Known>>,
    },
}

fn spool_file(root: &Path, id: &str) -> PathBuf {
    let safe: String = id
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => c,
            _ => '_',
        })
        .collect();
    root.join(SPOOL_DIR).join(format!("{safe}.json"))
}

fn read_spool(file: &Path) -> Result<SpoolEntry> {
    Ok(serde_json::from_slice(&std::fs::read(file)?)?)
}

fn write_spool(root: &Path, id: &str, entry: &SpoolEntry) -> Result<()> {
    let file = spool_file(root, id);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("tmp");
    std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(&serde_json::to_vec(entry)?)?;
            f.sync_all()
        })
        .with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &file).with_context(|| format!("replace {}", file.display()))?;
    Ok(())
}

/// What `serve` remembers between ticks: the requests it has taken up, and the events the hub
/// did not take. `dir` is the instance data dir whose retire spool survives a host restart.
pub struct Served {
    seen: std::collections::HashSet<String>,
    unsent: Vec<(String, Vec<Envelope<crate::event::Known>>)>,
    dir: PathBuf,
}

impl Served {
    /// Loads what a previous host process completed but could not send. Running entries are
    /// deliberately not taken from here: their work may have stopped halfway, so the ordinary
    /// request path runs them again.
    pub fn load(data_dir: &Path) -> Self {
        let mut unsent = Vec::new();
        if let Ok(files) = std::fs::read_dir(data_dir.join(SPOOL_DIR)) {
            for file in files.flatten().map(|f| f.path()) {
                if file.extension().and_then(|x| x.to_str()) != Some("json") {
                    continue;
                }
                match read_spool(&file) {
                    Ok(SpoolEntry::Answer { id, send }) => unsent.push((id, send)),
                    Ok(SpoolEntry::Running { .. }) => {}
                    Err(e) => eprintln!(
                        "agent-fleet host: retire spool {} is unreadable ({e:#}); ignored",
                        file.display()
                    ),
                }
            }
        }
        // Also taken: a request whose answer still waits must not run again while the hub
        // refuses it, though the fold still holds it open.
        Self {
            seen: unsent.iter().map(|(id, _)| id.clone()).collect(),
            unsent,
            dir: data_dir.to_path_buf(),
        }
    }

    /// `Some` when an earlier run of `id` stopped before its answer: the tree it had found.
    fn interrupted(&self, id: &str) -> Option<Option<String>> {
        match read_spool(&spool_file(&self.dir, id)) {
            Ok(SpoolEntry::Running { tree }) => Some(tree),
            _ => None,
        }
    }

    fn write(&self, id: &str, entry: &SpoolEntry) -> Result<()> {
        write_spool(&self.dir, id, entry)
            .inspect_err(|e| eprintln!("agent-fleet host: retire {id}: could not journal: {e:#}"))
    }

    /// Journals `send`, publishes it in order, and keeps what the hub refused for the next
    /// tick (and, journaled, for the next process). A journal write that failed is retried then.
    async fn deliver(
        &mut self,
        host: &crate::host::Host,
        id: String,
        send: Vec<Envelope<crate::event::Known>>,
    ) {
        let entry = |send: &Vec<_>| SpoolEntry::Answer {
            id: id.clone(),
            send: send.clone(),
        };
        let _ = self.write(&id, &entry(&send));
        let mut left = Vec::new();
        for e in send {
            if host.publish(e.clone()).await {
                continue;
            }
            if chrono::Utc::now() - e.ts > SPOOL_MAX_AGE {
                eprintln!(
                    "agent-fleet host: retire {id}: giving up on {} after {} h refused",
                    e.body.type_name(),
                    SPOOL_MAX_AGE.num_hours()
                );
            } else {
                left.push(e);
            }
        }
        if left.is_empty() {
            self.clear(&id);
        } else {
            let _ = self.write(&id, &entry(&left));
            self.unsent.push((id, left));
        }
    }

    /// Removes old `running` files whose request will not be taken up again.
    fn prune(&self, state: &crate::state::State) {
        let Ok(files) = std::fs::read_dir(self.dir.join(SPOOL_DIR)) else {
            return;
        };
        for file in files.flatten().map(|f| f.path()) {
            let id = file.file_stem().and_then(|x| x.to_str()).unwrap_or("");
            let old = std::fs::metadata(&file)
                .and_then(|m| m.modified())
                .is_ok_and(|t| {
                    chrono::Utc::now() - chrono::DateTime::<chrono::Utc>::from(t) > SPOOL_MAX_AGE
                });
            if old
                && !state.retire_id_open(id)
                && matches!(read_spool(&file), Ok(SpoolEntry::Running { .. }))
            {
                self.clear(id);
            }
        }
    }

    fn clear(&self, id: &str) {
        let file = spool_file(&self.dir, id);
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!(
                "agent-fleet host: retire {id}: could not remove {}: {e:#}",
                file.display()
            ),
        }
    }
}

/// The host's side: run each retire asked of this host and answer it. Runs on the spawn loop's
/// tick, one at a time, so a retire never overlaps another on this host.
pub async fn serve(host: &crate::host::Host, served: &mut Served) {
    let Ok(view) = host.view() else { return };
    served.prune(&view.state);
    // What the hub did not take is sent again, never worked out again: the retire ran.
    for (id, mut send) in std::mem::take(&mut served.unsent) {
        // An answer to a request that no longer takes one is dropped; the follow-ups are not.
        if !view.state.retire(&id).is_some_and(|r| r.answerable()) {
            // Its detail goes with it: nothing else would say the bytes it splits.
            send.retain(|e| {
                !matches!(
                    e.body,
                    crate::event::Known::RetireResult(_) | crate::event::Known::DiskFreed(_)
                )
            });
        }
        served.deliver(host, id, send).await;
    }
    let ids = due(
        &view.state,
        &host.cfg.host,
        &host.cfg.session,
        &mut served.seen,
        chrono::Utc::now(),
    );
    for id in ids {
        // Read again for each: an earlier retire can take minutes, and `stale` must see now.
        let Ok(view) = host.view() else {
            served.seen.remove(&id);
            continue;
        };
        let state = &view.state;
        let Some(req) = state.retire(&id).filter(|r| r.open()) else {
            continue;
        };
        // A self-update drain waits for this: a restart mid-hook would kill it half done.
        let Some(_busy) = host.busy_guard(format!("retire of {}", req.request.agent)) else {
            served.seen.remove(&id);
            continue;
        };
        // Nothing irreversible runs before the journal can say this host took the request:
        // without even that local write it is refused rather than run untracked.
        let interrupted = served.interrupted(&id);
        let journaled = interrupted.clone().flatten();
        let found = match crate::state::find_spawn(state, &req.request.agent) {
            Some(_) => None,
            None => unrecorded(state, &req.request.agent, &host.cfg.host)
                .ok()
                .flatten()
                .and_then(|u| u.tree),
        };
        let tree = found.or_else(|| journaled.clone());
        let unjournaled = served
            .write(&id, &SpoolEntry::Running { tree: tree.clone() })
            .err();
        let refusal = if let Some(e) = unjournaled {
            Some(done(
                RetireOutcome::Refused,
                format!("not run: this host cannot journal the retire ({e:#})"),
            ))
        } else if expired(req, chrono::Utc::now()) {
            let why = "older than a retire request may be; ask again";
            let text = match interrupted {
                None => format!("not run: {why}"),
                Some(_) => {
                    let next = tree
                        .clone()
                        .or_else(|| {
                            crate::state::find_spawn(state, &req.request.agent)?
                                .result()?
                                .worktree
                                .clone()
                        })
                        .filter(|t| Path::new(t).exists())
                        .map(|t| {
                            format!(
                                ", or run `agent-fleet retire --worktree {t}` on {}",
                                host.cfg.host
                            )
                        })
                        .unwrap_or_default();
                    format!(
                        "a host restart interrupted it, so it may have run in part: {why}{next}"
                    )
                }
            };
            Some(done(RetireOutcome::Expired, text))
        } else {
            let why = match stale(state, req) {
                Some(why) => Some(why),
                None => unproven_here(host, state, req).await,
            };
            why.map(|why| done(RetireOutcome::Refused, format!("not retired: {why}")))
        };
        let (done, project) = match crate::state::find_spawn(state, &req.request.agent) {
            _ if refusal.is_some() => (refusal.expect("checked"), req.project.clone()),
            None => {
                let decide = req
                    .request
                    .decide
                    .as_deref()
                    .and_then(|d| d.parse::<Decide>().ok());
                match unrecorded(state, &req.request.agent, &host.cfg.host) {
                    Ok(Some(u)) => {
                        let recheck = BeforeClose { host, id: &id };
                        let names = |a: &str| scratch_names(host, a);
                        let args = PathArgs {
                            state,
                            wt: u.tree.as_deref().unwrap_or_default(),
                            host: &host.cfg.host,
                            decide,
                            machine: host.cfg.config_dir.clone(),
                            data_dir: &host.cfg.data_dir,
                            rule: req.request.rule.is_some(),
                            given_up: None,
                            persons_yes: false,
                            prs: &crate::retire::gh_prs,
                        };
                        (
                            run_unrecorded_rechecked(
                                &u,
                                &args,
                                Some(&host.cfg.mux),
                                Some(&recheck),
                                Some(&names),
                            )
                            .await,
                            req.project.clone(),
                        )
                    }
                    Ok(None) if journaled.is_some() => {
                        let tree = journaled.expect("checked");
                        let done = if Path::new(&tree).exists() {
                            done(
                                RetireOutcome::Refused,
                                format!(
                                    "a host restart interrupted this retire after its pane closed: run `agent-fleet retire --worktree {tree}` on {}",
                                    host.cfg.host
                                ),
                            )
                        } else {
                            done(
                                RetireOutcome::Gone,
                                format!("{tree} was retired before a host restart"),
                            )
                        };
                        (done, req.project.clone())
                    }
                    Ok(None) => (
                        done(
                            RetireOutcome::Refused,
                            format!("{} has no spawn record", req.request.agent),
                        ),
                        req.project.clone(),
                    ),
                    Err(why) => (
                        done(RetireOutcome::Refused, format!("not retired: {why}")),
                        req.project.clone(),
                    ),
                }
            }
            Some(sp) => {
                let decide = req
                    .request
                    .decide
                    .as_deref()
                    .and_then(|d| d.parse::<Decide>().ok());
                let recheck = BeforeClose { host, id: &id };
                let names = |a: &str| scratch_names(host, a);
                let here = Here {
                    recheck: Some(&recheck),
                    names: Some(&names),
                    state,
                    sp,
                    host: &host.cfg.host,
                    decide,
                    rule: req.request.rule.is_some(),
                    replace_lead: req.request.replace_lead.as_deref(),
                    machine: host.cfg.config_dir.clone(),
                    // The host's `--repo` flags too, as a spawn resolves its checkout.
                    cwd_checkout: host
                        .cfg
                        .checkouts_now()
                        .ok()
                        .and_then(|mut c| c.remove(&sp.request.repo)),
                    data_dir: &host.cfg.data_dir,
                    sock: Some(host.cfg.mux.clone()),
                };
                // The processes that name the scratchpads end with the close.
                let pads = pads_left(host, &sp.request.agent).await;
                let prompted = crate::idle::at_prompt(state, &sp.request.agent, chrono::Utc::now())
                    .filter(|_| req.request.rule.is_some());
                // Read before the close: the end of its life takes away what shows it.
                let waits = (req.request.rule.as_deref() == Some(crate::state::TASK_ENDED_RULE))
                    .then(|| crate::release_wait::shown(state, &sp.request.agent).ok())
                    .flatten();
                let mut done = run_here(&here).await;
                if let Some(waits) = waits.filter(|_| done.outcome.removed()) {
                    done.text
                        .push_str(&format!("; {waits} (asked by {})", req.by));
                }
                if let Some(p) = prompted.filter(|_| done.outcome == RetireOutcome::Retired) {
                    done.text.push_str(&format!(
                        "; it was at its program's prompt since its first question at {} UTC",
                        p.first.format("%H:%M")
                    ));
                }
                // Only a retire that happened: a decision to keep leaves the pane as it is.
                if done.outcome == RetireOutcome::Retired
                    && let Some(left) = left_behind(host, state, sp, pads).await
                {
                    done.text.push_str(&left);
                }
                (done, req.project.clone())
            }
        };
        let mut send = Vec::new();
        // A caller on another host did not wait for the answer: it is told (#1390), unless
        // the refusal below already goes to it. An ok answer's tell is of one tree that stayed.
        let told = !done.ok && done.blocked.as_ref().is_some_and(|b| b.to == req.by);
        if !told
            && req.by.starts_with("agent:")
            && crate::state::agent_host(&req.by) != Some(host.cfg.host.as_str())
        {
            send.push(Envelope::new(
                host.actor(),
                &project,
                crate::event::Known::MsgSent(crate::event::MsgSent {
                    to: req.by.clone(),
                    kind: "INFO".into(),
                    reference: req.request.agent.clone(),
                    text: done.text.clone(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            ));
        }
        if let Some(body) = done.blocked {
            send.push(Envelope::new(
                host.actor(),
                &project,
                crate::event::Known::MsgSent(body),
            ));
        }
        // Without a spawn record there is no repository to look for on other hosts.
        if let Some(sp) = crate::state::find_spawn(state, &req.request.agent) {
            for r in sweep_requests(
                state,
                &req.request.agent,
                &sp.request.repo,
                &host.cfg.host,
                chrono::Utc::now(),
                done.outcome,
            ) {
                send.push(
                    host.presence(crate::event::Known::TreesRequested(r))
                        .re(&id),
                );
            }
        }
        // A rule's retire was the host's own call: the lead hears what it did (#903, #1390).
        if done.outcome.removed()
            && matches!(
                req.request.rule.as_deref(),
                Some(crate::state::TASK_ENDED_RULE | crate::state::RECORDED_RETIRE_RULE)
            )
            && let Some(sp) = crate::state::find_spawn(state, &req.request.agent)
        {
            send.push(Envelope::new(
                host.actor(),
                &project,
                crate::event::Known::MsgSent(crate::event::MsgSent {
                    to: crate::state::lead_now(state, sp),
                    kind: "INFO".into(),
                    reference: req.request.agent.clone(),
                    text: done.text.clone(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            ));
        }
        let cleared = if done.ok {
            let said = crate::freed::said_by_answer(&done.text).unwrap_or(0);
            done.cleared.records(&host.cfg.host, said)
        } else {
            Vec::new()
        };
        let answer = RetireResult::new(req.request.agent.clone(), done.outcome, done.text);
        let answer = host
            .presence(crate::event::Known::RetireResult(answer))
            .re(&id);
        let details: Vec<_> = cleared
            .into_iter()
            .map(|r| {
                host.presence(crate::event::Known::DiskFreed(r))
                    .re(&answer.id)
            })
            .collect();
        send.push(answer);
        send.extend(details);
        served.deliver(host, id, send).await;
    }
}

/// `retire` runs with the closed agent's worktree as $1 (the script is the host checkout's copy,
/// as for `ready`), through `retire::guarded`: locked, and stopped before the script over real
/// uncommitted changes. Err carries the reason — the changes and how to decide, or the script's
/// own words: a refusal is a finding, not a retry. `agent` names the closed agent in that text.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_retire<'a>(
    checkout: &Path,
    worktree: &str,
    retire: &str,
    base: &str,
    agent: &str,
    cache: &[PathBuf],
    extra: &[PathBuf],
    unproven: &[String],
    reviewer: bool,
    transcripts: &[PathBuf],
    devin: &[String],
    protect: Option<Box<crate::scan::Protect<'a>>>,
) -> Result<()> {
    let patches = PathBuf::new(); // unused: no decision is made on a close
    let cmd = format!("agent-fleet retire {}", crate::agent_id::short(agent));
    let plan = super::Plan {
        checkout,
        script: Some(retire),
        unhooked: None,
        base,
        patches: &patches,
        decide_cmd: &cmd,
        cache,
        extra,
        unproven,
        merged: &super::none_merged,
        reviewer,
        own: false,
        transcripts,
        devin,
        protect,
        agent: Some(agent),
    };
    match super::guarded(&plan, worktree, None, super::HOST_WAIT).await? {
        (super::Outcome::Refused(why), _) => anyhow::bail!("{why}"),
        (_, clean) => {
            if !clean.empty() {
                eprintln!("agent-fleet host: retire of {worktree}: {}", clean.text());
            }
            Ok(())
        }
    }
}

/// Retire `worktree` of `repo` with the HOST checkout's `retire` script. Ok and silent when the
/// repo's fleet.toml has none; Err names a refusal.
pub(crate) async fn retire_in(
    host: &crate::host::Host,
    repo: &str,
    worktree: &str,
    agent: &str,
    by_place: bool,
) -> Result<()> {
    let Some(checkout) = host.cfg.checkouts_now()?.remove(repo) else {
        return Err(crate::fleet_config::no_checkout(repo));
    };
    let (cfg, _) = crate::fleet_config::load_in(&checkout, host.cfg.config_dir.as_deref())?;
    // #2882: this repository's hook has no say over another's tree. A closed pane asked for no
    // retire: the sweep of dead trees takes it.
    if !by_place
        && cfg.retire_script().is_some()
        && let Ok(view) = host.view()
        && super::reviewed::foreign(&view.state, Some(agent), repo, Path::new(worktree)).await
    {
        eprintln!("agent-fleet host: {worktree} is of a repository it reviewed: left to the sweep");
        return Ok(());
    }
    // `by_place`: whether a script found by its place (#1897) runs too. It does where the fleet
    // removes the tree anyway (a failed spawn), and not on a closed pane, which asked for no
    // retire.
    let script = if by_place {
        crate::retire::script_of(Some(&cfg), &checkout)
    } else {
        cfg.retire_script()
    };
    match script {
        Some(r) => {
            // No view, no proof: the caches, extra trees and claude leftovers stay (doctor
            // names them once the view is back), and no process stop is proved safe.
            let view = host.view().ok();
            let (cache, extra, reviewer) = match &view {
                Some(v) => (
                    crate::cache::root()
                        .map(|root| {
                            crate::cache::owned_by(&v.state, &host.cfg.host, &root, agent, false)
                        })
                        .unwrap_or_default(),
                    super::extras(
                        &v.state,
                        &super::clones(&v.state, &host.cfg.host, &checkout),
                        worktree,
                        agent,
                    ),
                    crate::state::find_spawn(&v.state, agent).is_some_and(crate::state::made),
                ),
                None => (Vec::new(), Default::default(), false),
            };
            let transcripts = view.as_ref().map_or_else(Vec::new, |v| {
                crate::transcripts::for_agent_here(
                    &cfg,
                    crate::state::find_spawn(&v.state, agent).map(|s| s.request.profile.as_str()),
                    worktree,
                )
            });
            let devin = view.as_ref().map_or_else(Vec::new, |v| {
                crate::devin::sessions_of(&cfg, crate::state::find_spawn(&v.state, agent), worktree)
            });
            let protect = view
                .as_ref()
                .map(|v| super::protect_for(&v.state, &host.cfg.host, None));
            run_retire(
                &checkout,
                worktree,
                r,
                &cfg.base,
                agent,
                &cache,
                &extra.take,
                &extra.kept,
                reviewer,
                &transcripts,
                &devin,
                protect,
            )
            .await
        }
        None => Ok(()),
    }
}

/// The scratchpads the sessions of `agent` record, asked while they run.
async fn pads_left(host: &crate::host::Host, agent: &str) -> std::collections::BTreeSet<PathBuf> {
    let checkouts = host.cfg.checkouts_now();
    let configs = crate::transcripts::config_dirs_here(
        checkouts
            .map(|c| c.into_values().collect())
            .map_err(|e| format!("connected repos: {e:#}")),
        host.cfg.config_dir.as_deref(),
    )
    .unwrap_or_default();
    crate::sweep::proof::pads_of(agent, configs).await
}

/// #2567: what the retired agent leaves outside its tree, in the retire's own words.
async fn left_behind(
    host: &crate::host::Host,
    state: &crate::state::State,
    sp: &crate::state::Spawn,
    pads: std::collections::BTreeSet<PathBuf>,
) -> Option<String> {
    let checkouts: Vec<PathBuf> = host.cfg.checkouts_now().ok()?.into_values().collect();
    let agent = &sp.request.agent;
    let own = state.retire_target(agent, &host.cfg.host).map(|t| t.1);
    crate::sweep::proof::left(
        agent,
        own.as_deref(),
        &host.cfg.data_dir,
        crate::tmpdir::dir(agent),
        pads,
        &checkouts,
        crate::sweep::real_pr_head,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::Mux;
    use crate::retire::tests::{
        Fx, asked, configure, fx, herdr, here_with, sh, spawned_in, up_in, wrote,
    };
    use crate::retire::{WAIT, locks};
    use crate::retire_state::Retire;

    fn review_rule_ask(
        id: &str,
        since: chrono::DateTime<chrono::Utc>,
        life: Option<&str>,
    ) -> Retire {
        Retire::requested(
            crate::event::RetireRequested {
                agent: id.into(),
                host: "h".into(),
                decide: None,
                rule: Some(crate::state::RECORDED_RETIRE_RULE.into()),
                replace_lead: None,
            },
            "host:h".into(),
            "p".into(),
            since,
            life.map(Into::into),
        )
    }

    #[test]
    fn due_sweeps_owes_only_live_requests_and_none_of_a_retire_that_kept_the_agent() {
        use crate::event::{RetireOutcome, RetireRequested, TreesRequested};
        use crate::retire_state::Retire;
        use crate::state::{State, Sweep};
        let now = chrono::Utc::now();
        let mut s = State::default();
        let mut retire = |id: &str, outcome| {
            s.retires.insert(
                id.into(),
                Retire::requested(
                    RetireRequested {
                        agent: "agent:h/s/t-1".into(),
                        host: "h".into(),
                        decide: None,
                        rule: None,
                        replace_lead: None,
                    },
                    "agent:h/s/a".into(),
                    "p".into(),
                    now,
                    None,
                )
                .answered(outcome),
            );
        };
        retire("kept", RetireOutcome::Kept);
        retire("gone", RetireOutcome::Gone);
        let mut sweep = |id: &str, host: &str, retire: Option<&str>, since| {
            s.sweeps.insert(
                id.into(),
                Sweep::requested(
                    TreesRequested {
                        agent: "agent:h/s/t-1".into(),
                        host: host.into(),
                        repo: "o/r".into(),
                    },
                    "host:h".into(),
                    retire.map(str::to_string),
                    since,
                ),
            );
        };
        sweep("of-kept", "me", Some("kept"), now);
        sweep("of-gone", "me", Some("gone"), now);
        sweep("of-nothing", "me", None, now);
        sweep("of-other-host", "h2", Some("gone"), now);
        sweep("of-unknown-retire", "me", Some("no-such"), now);
        sweep(
            "old",
            "me",
            Some("gone"),
            now - crate::state::REQUEST_MAX_AGE - chrono::Duration::seconds(1),
        );
        let mut seen = std::collections::HashSet::new();
        let mut ids: Vec<_> = super::due_sweeps(&s, "me", &mut seen, now)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        assert_eq!(ids, ["of-gone", "of-nothing", "of-unknown-retire"]);
        // Taken up already: not asked again.
        assert!(super::due_sweeps(&s, "me", &mut seen, now).is_empty());
    }

    #[test]
    fn a_host_runs_only_its_own_unanswered_retires_once() {
        use crate::event::RetireRequested;
        use crate::state::{Retire, State};
        let now = chrono::Utc::now();
        let mut state = State::default();
        let mut add = |id: &str, host: &str, age_min: i64, answered: bool| {
            let r = Retire::requested(
                RetireRequested {
                    agent: "agent:kir/s/a".into(),
                    host: host.into(),
                    decide: None,
                    rule: None,
                    replace_lead: None,
                },
                "agent:mac/s/me".into(),
                "p".into(),
                now - chrono::Duration::minutes(age_min),
                None,
            );
            let r = match answered {
                true => r.answered(crate::event::RetireOutcome::Retired),
                false => r,
            };
            state.retires.insert(id.into(), r);
        };
        add("mine", "kir", 1, false);
        add("theirs", "mac", 1, false);
        add("done", "kir", 1, true);
        add("old", "kir", 60, false);
        state.spawns.insert(
            "sp".into(),
            crate::state::Spawn::requested(
                crate::event::SpawnRequested {
                    class: None,
                    estimate: None,
                    role: None,
                    expect: None,
                    name: "a".into(),
                    agent: "agent:kir/s/a".into(),
                    host: "kir".into(),
                    session: "s".into(),
                    repo: "o/r".into(),
                    issue: None,
                    branch: "b".into(),
                    profile: "p".into(),
                    brief: String::new(),
                    level: None,
                    lead: None,
                    worktree: None,
                    replaces: None,
                    handoff: None,
                    takes_name: None,
                    in_place: false,
                    mcp: Vec::new(),
                    needs: None,
                    why: String::new(),
                },
                "x".into(),
                "p".into(),
                now,
            ),
        );
        let mut seen = std::collections::HashSet::new();
        // "old" is due too: `serve` answers it `expired` instead of running it.
        assert_eq!(
            due(&state, "kir", "s", &mut seen, now),
            vec!["mine".to_string(), "old".to_string()]
        );
        assert!(expired(&state.retires["old"], now) && !expired(&state.retires["mine"], now));
        assert!(
            due(&state, "kir", "s", &mut seen, now).is_empty(),
            "not twice"
        );
        assert_eq!(
            due(&state, "kir", "other", &mut Default::default(), now),
            ["old"],
            "another session's host leaves a live one alone and only expires"
        );
    }
    #[test]
    fn a_stale_retire_is_refused_but_a_fresh_one_runs() {
        let now = chrono::Utc::now();
        let id = "agent:h/s/a";
        let asked = |rule: Option<&str>, life: Option<&str>| {
            Retire::requested(
                crate::event::RetireRequested {
                    agent: id.into(),
                    host: "h".into(),
                    decide: None,
                    rule: rule.map(Into::into),
                    replace_lead: None,
                },
                "host:h".into(),
                "p".into(),
                now,
                life.map(Into::into),
            )
        };
        let mut s = up_in(id, "/");
        s.agents.get_mut(id).unwrap().life = "up-1".into();
        assert!(stale(&s, &asked(None, Some("up-1"))).is_none());
        assert!(stale(&s, &asked(None, Some("up-0"))).is_some());
        // It worked after it was asked, and is idle again: still the idle rule's new work.
        s.agents.get_mut(id).unwrap().worked = Some(now + chrono::Duration::seconds(1));
        assert!(
            stale(
                &s,
                &asked(Some(crate::idle::AUTO_RETIRE_RULE), Some("up-1"))
            )
            .is_some()
        );
        assert!(stale(&s, &asked(None, Some("up-1"))).is_none());
        s.agents.get_mut(id).unwrap().worked = None;
        // The review rule is stale on work since its own ask too (#712).
        let review = Some(crate::state::RECORDED_RETIRE_RULE);
        assert!(stale(&s, &asked(review, Some("up-1"))).is_none());
        s.agents.get_mut(id).unwrap().worked = Some(now + chrono::Duration::seconds(1));
        assert!(stale(&s, &asked(review, Some("up-1"))).is_some());
        s.agents.get_mut(id).unwrap().worked = None;
        // So is a task assigned after it was asked, with no tell.
        let mut t = s.clone();
        let assigned = crate::event::Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: "agent:h/s/me".into(),
            },
            "p",
            crate::event::Known::TaskAssigned(crate::event::TaskAssigned {
                expect: None,
                agent: id.into(),
                lead: None,
            }),
        );
        let mut assigned = assigned.into_event();
        assigned.task = Some("task:p/1".into());
        assigned.ts = now + chrono::Duration::seconds(1);
        t.apply(&assigned);
        assert!(
            stale(
                &t,
                &asked(Some(crate::idle::AUTO_RETIRE_RULE), Some("up-1"))
            )
            .is_some()
        );
        // A tell from after the request voids a rule's ask.
        s.told.insert(id.into(), now + chrono::Duration::seconds(1));
        assert!(stale(&s, &asked(None, Some("up-1"))).is_none());
        let idle = Some(crate::idle::AUTO_RETIRE_RULE);
        assert!(stale(&s, &asked(idle, Some("up-1"))).is_some());
    }

    /// #2215: the second look of every rule, for an agent that came back to a released task.
    #[test]
    fn a_rules_retire_is_stale_on_a_task_the_agents_exit_released() {
        let now = chrono::Utc::now();
        let id = "agent:h/s/a";
        let start = now - chrono::Duration::hours(1);
        let mut s = crate::state::State::default();
        for (min, kind, task, data) in [
            (
                0,
                "agent.up",
                None,
                serde_json::json!({ "agent": id, "host": "h", "state": "idle" }),
            ),
            (
                1,
                "task.assigned",
                Some("task:p/1"),
                serde_json::json!({ "agent": id }),
            ),
            (2, "agent.down", None, serde_json::json!({ "agent": id })),
            (
                3,
                "agent.up",
                None,
                serde_json::json!({ "agent": id, "host": "h", "state": "idle" }),
            ),
        ] {
            let body = serde_json::from_value(serde_json::json!({ "type": kind, "data": data }));
            let actor = crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: id.into(),
            };
            let body: crate::event::Known = body.unwrap();
            let mut e = crate::event::Envelope::new(actor, "p", body).into_event();
            e.ts = start + chrono::Duration::minutes(min);
            e.id = ulid::Ulid::from_parts(e.ts.timestamp_millis() as u64, min as u128).to_string();
            e.task = task.map(str::to_string);
            s.apply(&e);
        }
        let life = s.agents[id].life.clone();
        for rule in [
            crate::idle::AUTO_RETIRE_RULE,
            crate::state::TASK_ENDED_RULE,
            crate::state::RECORDED_RETIRE_RULE,
        ] {
            let ask = Retire::requested(
                crate::event::RetireRequested {
                    agent: id.into(),
                    host: "h".into(),
                    decide: None,
                    rule: Some(rule.into()),
                    replace_lead: None,
                },
                "host:h".into(),
                "p".into(),
                now,
                Some(life.clone()),
            );
            assert!(stale(&s, &ask).is_some(), "{rule}");
        }
        let by_name = Retire::requested(
            crate::event::RetireRequested {
                agent: id.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            },
            "host:h".into(),
            "p".into(),
            now,
            Some(life),
        );
        assert!(stale(&s, &by_name).is_none());
    }

    /// #712: a lead question that arrived after the review-rule ask voids that ask, even when
    /// the pane has not worked yet.
    #[test]
    fn a_review_retire_is_stale_on_an_unanswered_lead_message() {
        let now = chrono::Utc::now();
        let id = "agent:h/s/a";
        let mut s = up_in(id, "/");
        s.agents.get_mut(id).unwrap().life = "up-1".into();
        let stretch = s.agents[id].stretch();
        s.told
            .insert(id.into(), stretch + chrono::Duration::seconds(1));
        assert!(stale(&s, &review_rule_ask(id, now, Some("up-1"))).is_some());
    }

    /// #712: an open task assigned in the idle stretch voids the review-rule ask before it can
    /// close the pane.
    #[test]
    fn a_review_retire_is_stale_on_a_new_open_task() {
        let now = chrono::Utc::now();
        let id = "agent:h/s/a";
        let mut s = up_in(id, "/");
        s.agents.get_mut(id).unwrap().life = "up-1".into();
        let stretch = s.agents[id].stretch();
        s.tasks.insert(
            "task:p/follow-up".into(),
            crate::state::task_for_test(
                "p",
                "follow-up",
                crate::event::TaskState::Working,
                Some(id.into()),
                stretch + chrono::Duration::seconds(1),
            ),
        );
        assert!(stale(&s, &review_rule_ask(id, now, Some("up-1"))).is_some());
    }

    /// The task whose end lets `id` go.
    fn with_ended_task(s: &mut crate::state::State, id: &str) {
        let done = crate::event::TaskState::Completed;
        let since = chrono::Utc::now() - chrono::Duration::hours(4);
        let task = crate::state::task_for_test("p", "ended", done, Some(id.into()), since);
        s.tasks.insert("task:p/ended".into(), task);
    }

    /// As `with_ended_task`, in the log.
    fn log_ended_task(store: &crate::store::Store, agent: &str) {
        let mut attempt = None;
        for (ty, data) in [
            ("task.assigned", serde_json::json!({ "agent": agent })),
            ("task.state", serde_json::json!({ "state": "completed" })),
        ] {
            let body = serde_json::json!({ "type": ty, "data": data });
            let by = crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: agent.into(),
            };
            let body: crate::event::Known = serde_json::from_value(body).unwrap();
            let mut e = Envelope::new(by, "p", body).into_event();
            (e.task, e.re) = (Some("task:p/ended".into()), attempt);
            e.ts = chrono::Utc::now() - chrono::Duration::minutes(70);
            store.append(&e).unwrap();
            attempt = Some(e.id);
        }
    }

    /// #1444: the host asks GitHub again before a pane closes for a retire a task-ended rule
    /// asked; a review rule's reviewer ends with the PR open, and a person's ask is theirs.
    #[test]
    fn an_open_pr_is_looked_up_again_before_a_task_ended_close() {
        let down = |_: &str| anyhow::bail!("gh is down");
        for (rule, refused) in [
            (Some(crate::state::TASK_ENDED_RULE), true),
            (Some(crate::state::RECORDED_RETIRE_RULE), false),
            (None, false),
        ] {
            let mut s = crate::state::State::default();
            let spawn: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "", "why": "t"
            }))
            .unwrap();
            let now = chrono::Utc::now();
            let spawn = crate::state::Spawn::requested(spawn, "x".into(), "p".into(), now);
            s.spawns.insert("sp".into(), spawn);
            let req: crate::event::RetireRequested = serde_json::from_value(serde_json::json!({
                "agent": "agent:h/s/a", "host": "h", "rule": rule
            }))
            .unwrap();
            let ask =
                crate::retire_state::Retire::requested(req, "x".into(), "p".into(), now, None);
            s.retires.insert("e".into(), ask);
            let why = kept_by_pr(&s, "e", &down, &|_, _| Ok(Vec::new()));
            assert_eq!(why.is_some(), refused, "{rule:?}: {why:?}");
        }
    }

    #[tokio::test]
    async fn work_that_arrives_during_the_pr_lookup_refuses_the_retire() {
        let f = fx();
        let (sock, _) = herdr(f.co.parent().unwrap());
        let (host, store) = serving_host(&f, sock);
        let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
        wrote_spawn(&store, &sp);
        let up = crate::event::AgentUp {
            agent: "agent:h/s/t-1".into(),
            host: "h".into(),
            kind: None,
            state: crate::event::AgentState::Idle,
            pane: Some("p1".into()),
        };
        wrote(&store, crate::event::Known::AgentUp(up), 2);
        log_ended_task(&store, "agent:h/s/t-1");
        let ask: crate::event::RetireRequested = serde_json::from_value(serde_json::json!({
            "agent": "agent:h/s/t-1", "host": "h", "rule": crate::state::TASK_ENDED_RULE
        }))
        .unwrap();
        let id = wrote(&store, crate::event::Known::RetireRequested(ask), 1);
        assert_eq!(
            before_close(&host, &id).await,
            None,
            "nothing stands against it yet"
        );
        let store = std::sync::Mutex::new(store);
        *host.open_heads.lock().unwrap() = std::sync::Arc::new(move |_: &str| {
            let working = serde_json::from_value(serde_json::json!({
                "agent": "agent:h/s/t-1", "state": "working"
            }))
            .unwrap();
            let working = crate::event::Known::AgentState(working);
            wrote(&store.lock().unwrap(), working, 0);
            Ok(Vec::new())
        });
        let why = before_close(&host, &id).await.expect("refused");
        assert!(why.contains("new work"), "{why}");
    }

    /// #3185: the retire writes who let it go, the pull request and the task that takes it up, and
    /// leaves the branch at the remote. One whose head moved after the first look is refused at the
    /// second, right before the close.
    #[tokio::test]
    async fn an_agent_whose_pull_request_waits_is_let_go_on_the_record_unless_its_head_moved() {
        for moved in [false, true] {
            let f = fx();
            configure(&f);
            f.mark("agent:h/s/t-1");
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let (host, store) = serving_host(&f, sock);
            let (head, _, sp) = crate::retire::tests::released_later(&f);
            // The hook runs only from a checkout whose origin is the agent's repository.
            sh(
                &f.co,
                &["remote", "set-url", "origin", "https://github.com/o/r"],
            );
            wrote_spawn(&store, &sp);
            let up = crate::event::AgentUp {
                agent: "agent:h/s/t-1".into(),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: Some("p1".into()),
            };
            wrote(&store, crate::event::Known::AgentUp(up), 88);
            // After the spawn: `log` begins two hours ago.
            for mut e in crate::release_wait::tests::log(&head) {
                e.ts += chrono::Duration::minutes(40);
                store.append(&e).unwrap();
            }
            let ask: crate::event::RetireRequested = serde_json::from_value(serde_json::json!({
                "agent": "agent:h/s/t-1", "host": "h", "rule": crate::state::TASK_ENDED_RULE
            }))
            .unwrap();
            // The cleanup's own ask: a lead's is judged by the screen as well.
            let by = crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            };
            let ask =
                Envelope::new(by, "p", crate::event::Known::RetireRequested(ask)).into_event();
            store.append(&ask).unwrap();
            let id = ask.id;
            let now_at = if moved { "f".repeat(40) } else { head.clone() };
            *host.open_heads.lock().unwrap() = std::sync::Arc::new(move |_: &str| {
                Ok(vec![crate::worktree::OpenHead {
                    number: 7,
                    branch: "feat".into(),
                    fork: false,
                    sha: Some(now_at.clone()),
                    review: Some(String::new()),
                }])
            });
            let why = before_close(&host, &id).await;
            assert_eq!(why.is_some(), moved, "{why:?}");
            serve(&host, &mut Served::load(f.co.parent().unwrap())).await;
            let written = host.replica.lock().unwrap().all().unwrap();
            let answers: Vec<_> = (written.iter())
                .filter_map(|e| match &e.body {
                    crate::event::Body::Known(crate::event::Known::RetireResult(r)) => {
                        Some(r.text.clone())
                    }
                    _ => None,
                })
                .collect();
            let text = answers.join("\n");
            let closed = calls.lock().unwrap().iter().any(|c| c == "pane.close");
            assert_eq!(closed, !moved, "{text}");
            if moved {
                assert!(text.contains("its READY was at"), "{text}");
                assert!(f.wt.exists());
                continue;
            }
            for part in [
                "o/r#7",
                &head,
                crate::release_wait::tests::TASK,
                "asked by host:h",
            ] {
                assert!(text.contains(part), "{part}: {text}");
            }
            let refs = f.co.parent().unwrap().join("remote.git");
            let there = crate::retire::git(&refs, &["rev-parse", "refs/heads/feat"]).unwrap();
            assert_eq!(there.trim(), head);
        }
    }

    /// #2830: the last question before a close asks off the runtime's thread, so that the
    /// other loops run while it waits. Here one thread runs both.
    #[tokio::test]
    async fn the_pr_lookup_before_a_close_leaves_the_thread_to_others() {
        let f = fx();
        let (sock, _) = herdr(f.co.parent().unwrap());
        let (host, store) = serving_host(&f, sock);
        let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
        wrote_spawn(&store, &sp);
        let ask: crate::event::RetireRequested = serde_json::from_value(serde_json::json!({
            "agent": "agent:h/s/t-1", "host": "h", "rule": crate::state::TASK_ENDED_RULE
        }))
        .unwrap();
        let id = wrote(&store, crate::event::Known::RetireRequested(ask), 1);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        *host.open_heads.lock().unwrap() = std::sync::Arc::new(move |_: &str| {
            let waited = std::time::Duration::from_secs(20);
            held.lock().unwrap().recv_timeout(waited)?;
            Ok(Vec::new())
        });
        tokio::spawn(async move { release.send(()) });
        let why = before_close(&host, &id).await;
        assert!(
            !why.as_deref().is_some_and(|w| w.contains("cannot be read")),
            "{why:?}"
        );
    }

    /// #903: the task.ended rule voids its own ask on work since it was written, and on a
    /// tell or open task still waiting on the pane — the review rule's judgment (#712).
    #[test]
    fn a_task_ended_retire_is_stale_on_new_work_or_a_waiting_tell() {
        let now = chrono::Utc::now();
        let id = "agent:h/s/a";
        let asked = |life: Option<&str>| {
            Retire::requested(
                crate::event::RetireRequested {
                    agent: id.into(),
                    host: "h".into(),
                    decide: None,
                    rule: Some(crate::state::TASK_ENDED_RULE.into()),
                    replace_lead: None,
                },
                "host:h".into(),
                "p".into(),
                now,
                life.map(Into::into),
            )
        };
        let mut s = up_in(id, "/");
        s.agents.get_mut(id).unwrap().life = "up-1".into();
        s.agents.get_mut(id).unwrap().since = now;
        with_ended_task(&mut s, id);
        assert!(stale(&s, &asked(Some("up-1"))).is_none());
        s.agents.get_mut(id).unwrap().worked = Some(now + chrono::Duration::seconds(1));
        assert_eq!(
            stale(&s, &asked(Some("up-1"))).as_deref(),
            Some(format!("{id} has new work since its task ended").as_str())
        );
        s.agents.get_mut(id).unwrap().worked = None;
        // A tell awaiting the pane is the lead's call first.
        let stretch = s.agents[id].stretch();
        s.told
            .insert(id.into(), stretch + chrono::Duration::seconds(1));
        assert!(stale(&s, &asked(Some("up-1"))).is_some());
    }

    /// #913: a tell left unanswered past `idle::STALE_TELL` on the idle pane with its tasks
    /// ended is not waiting work — the ask runs. On a waiting pane or with open work it
    /// still voids.
    #[test]
    fn a_task_ended_retire_runs_past_an_old_unanswered_tell() {
        let now = chrono::Utc::now();
        let ago = |m| now - chrono::Duration::minutes(m);
        let id = "agent:h/s/a";
        let asked = |life: Option<&str>| {
            Retire::requested(
                crate::event::RetireRequested {
                    agent: id.into(),
                    host: "h".into(),
                    decide: None,
                    rule: Some(crate::state::TASK_ENDED_RULE.into()),
                    replace_lead: None,
                },
                "host:h".into(),
                "p".into(),
                now,
                life.map(Into::into),
            )
        };
        let mut s = up_in(id, "/");
        let a = s.agents.get_mut(id).unwrap();
        (a.life, a.since) = ("up-1".into(), ago(180));
        s.told.insert(id.into(), ago(150));
        with_ended_task(&mut s, id);
        assert!(stale(&s, &asked(Some("up-1"))).is_none());
        // A fresh unanswered tell still voids it.
        let mut t = s.clone();
        t.told.insert(id.into(), ago(30));
        assert!(stale(&t, &asked(Some("up-1"))).is_some());
        // A pane a prompt waits on holds the ask however old the tell.
        let mut t = s.clone();
        t.agents.get_mut(id).unwrap().state = crate::event::AgentState::Blocked;
        assert!(stale(&t, &asked(Some("up-1"))).is_some());
        // So does open work it still owns.
        let mut t = s.clone();
        t.tasks.insert(
            "task:p/follow-up".into(),
            crate::state::task_for_test(
                "p",
                "follow-up",
                crate::event::TaskState::Working,
                Some(id.into()),
                ago(60),
            ),
        );
        assert!(stale(&t, &asked(Some("up-1"))).is_some());
    }

    /// #903: a task-ended retire is the host's own call — once it removed the agent the lead
    /// hears what it did.
    #[tokio::test]
    async fn serve_tells_the_lead_what_a_rules_retire_did() {
        for rule in [
            crate::state::TASK_ENDED_RULE,
            crate::state::RECORDED_RETIRE_RULE,
        ] {
            let f = fx();
            configure(&f);
            let (sock, _calls) = herdr(f.co.parent().unwrap());
            let (host, store) = serving_host(&f, sock);
            let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
            wrote_spawn(&store, &sp);
            let mut up = Envelope::new(
                crate::event::Actor {
                    kind: crate::event::ActorKind::Host,
                    id: "host:h".into(),
                },
                "s",
                crate::event::Known::AgentUp(crate::event::AgentUp {
                    agent: "agent:h/s/t-1".into(),
                    host: "h".into(),
                    kind: None,
                    state: crate::event::AgentState::Idle,
                    pane: Some("p1".into()),
                }),
            )
            .into_event();
            up.ts = chrono::Utc::now() - chrono::Duration::minutes(80);
            store.append(&up).unwrap();
            log_ended_task(&store, "agent:h/s/t-1");
            let mut ask = Envelope::new(
                crate::event::Actor {
                    kind: crate::event::ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                crate::event::Known::RetireRequested(crate::event::RetireRequested {
                    agent: "agent:h/s/t-1".into(),
                    host: "h".into(),
                    decide: None,
                    rule: Some(rule.into()),
                    replace_lead: None,
                }),
            )
            .into_event();
            ask.ts = chrono::Utc::now() - chrono::Duration::minutes(1);
            store.append(&ask).unwrap();
            let rid = ask.id;
            serve(&host, &mut Served::load(f.co.parent().unwrap())).await;
            let view = host.view().unwrap();
            assert_eq!(
                view.state.retires[&rid].closed().map(|c| c.0),
                Some(RetireOutcome::Retired),
                "{:?}",
                view.state.retires[&rid].closed()
            );
            let told = host.replica.lock().unwrap().all().unwrap().iter().any(|e| {
            matches!(
                &e.body,
                crate::event::Body::Known(crate::event::Known::MsgSent(m))
                    if m.kind == "INFO" && m.to == "agent:h/s/me" && m.reference == "agent:h/s/t-1"
            )
        });
            assert!(told, "the lead was not told what the retire did");
        }
    }

    /// #1390: a caller on another host left the retire queued, so the host tells it the answer;
    /// one on this host waited for it and is not told twice.
    #[tokio::test]
    async fn serve_tells_a_caller_on_another_host_what_its_retire_did() {
        for (by, told) in [("agent:far/s/boss", true), ("agent:h/s/boss", false)] {
            let f = fx();
            configure(&f);
            let (sock, _calls) = herdr(f.co.parent().unwrap());
            let (host, store) = serving_host(&f, sock);
            let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
            wrote_spawn(&store, &sp);
            let actor = crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: by.into(),
            };
            let ask = Envelope::new(actor, "p", asked(None)).into_event();
            store.append(&ask).unwrap();
            serve(&host, &mut Served::load(f.co.parent().unwrap())).await;
            let got = store.all().unwrap().iter().any(|e| {
                matches!(
                    &e.body,
                    crate::event::Body::Known(crate::event::Known::MsgSent(m))
                        if m.kind == "INFO" && m.to == by
                )
            });
            assert_eq!(got, told, "{by}");
        }
    }

    /// #1390: a refusal's `BLOCKED` already goes to a far caller who is the lead: no `INFO`
    /// beside it.
    #[tokio::test]
    async fn serve_tells_a_far_lead_of_a_refusal_once() {
        let boss = "agent:far/s/boss";
        let f = fx();
        configure(&f);
        std::fs::write(f.wt.join("my.key"), "x").unwrap();
        let (sock, _calls) = herdr(f.co.parent().unwrap());
        let (host, store) = serving_host(&f, sock);
        let (_, mut sp) = spawned_in(&f, "agent:h/s/t-1");
        sp.request.lead = Some(boss.into());
        wrote_spawn(&store, &sp);
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: boss.into(),
        };
        let ask = Envelope::new(actor, "p", asked(None)).into_event();
        store.append(&ask).unwrap();
        serve(&host, &mut Served::load(f.co.parent().unwrap())).await;
        let kinds: Vec<_> = store
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                crate::event::Body::Known(crate::event::Known::MsgSent(m)) if m.to == boss => {
                    Some(m.kind)
                }
                _ => None,
            })
            .collect();
        assert_eq!(kinds, ["BLOCKED"]);
    }

    #[tokio::test]
    async fn keep_answers_kept_and_touches_no_pane() {
        for in_place in [true, false] {
            let f = fx();
            let id = "agent:h/s/t-1";
            let (s, mut sp) = spawned_in(&f, id);
            sp.request.in_place = in_place;
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let mut here = here_with(&f, &s, &sp, sock, &|| None);
            here.decide = Some(Decide::Keep);
            let d = run_here(&here).await;
            assert_eq!(d.outcome, RetireOutcome::Kept, "{}", d.text);
            assert!(calls.lock().unwrap().is_empty() && f.wt.exists());
        }
    }

    /// A host over `f`'s checkout whose hub is unreachable: its writes spool and reach its own
    /// replica, so the view shows what `serve` answered.
    fn serving_host(f: &Fx, sock: Mux) -> (crate::host::Host, crate::store::Store) {
        serving_host_of(f, sock, "http://127.0.0.1:1".into())
    }

    fn serving_host_of(f: &Fx, sock: Mux, hub: String) -> (crate::host::Host, crate::store::Store) {
        let dir = f.co.parent().unwrap();
        let cfg = crate::host::Config {
            host: "h".into(),
            session: "s".into(),
            mux: sock,
            replica: dir.join("replica.db"),
            data_dir: dir.to_path_buf(),
            repos: Vec::new(),
            checkouts: [("o/r".to_string(), f.co.clone())].into_iter().collect(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let host = crate::host::Host::new(
            cfg,
            crate::client::Client::new(&hub, "t".into(), dir.join("spool.jsonl")),
            crate::store::Store::open(&dir.join("replica.db")).unwrap(),
        );
        let store = crate::store::Store::open(&dir.join("replica.db")).unwrap();
        (host, store)
    }

    /// The spawn's two events, so the host knows the agent, its session and its tree.
    fn wrote_spawn(store: &crate::store::Store, sp: &crate::state::Spawn) {
        let re = wrote(
            store,
            crate::event::Known::SpawnRequested(Box::new(sp.request.clone())),
            90,
        );
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Host,
            id: "host:h".into(),
        };
        let result = crate::event::Known::SpawnResult(sp.result().cloned().unwrap());
        let mut e = Envelope::new(actor, "p", result).re(&re).into_event();
        e.ts = chrono::Utc::now() - chrono::Duration::minutes(89);
        store.append(&e).unwrap();
    }

    #[tokio::test]
    async fn serve_answers_expired_respawned_and_keep_without_touching_the_pane() {
        for (age, decide, respawn, want) in [
            (60, None, false, RetireOutcome::Expired),
            (1, None, true, RetireOutcome::Refused),
            (1, Some("keep"), false, RetireOutcome::Kept),
        ] {
            let f = fx();
            let (sock, calls) = herdr(f.co.parent().unwrap());
            let (host, store) = serving_host(&f, sock);
            let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
            wrote_spawn(&store, &sp);
            let id = wrote(&store, asked(decide), age);
            if respawn {
                let again = crate::event::Known::SpawnRequested(Box::new(sp.request.clone()));
                wrote(&store, again, 0);
            }
            serve(&host, &mut Served::load(f.co.parent().unwrap())).await;
            let view = host.view().unwrap();
            let closed = view.state.retires[&id].closed();
            assert_eq!(closed.map(|c| c.0), Some(want), "{closed:?}");
            assert!(calls.lock().unwrap().is_empty() && f.wt.exists());
        }
    }

    /// Another host that reported just now: the one a removal asks to sweep its trees.
    fn wrote_peer(store: &crate::store::Store) {
        let health = serde_json::from_value(serde_json::json!({
            "host": "h2", "disk_free": 1, "disk_total": 1, "agents": 0
        }))
        .unwrap();
        wrote(store, crate::event::Known::HostHealth(Box::new(health)), 0);
    }

    #[tokio::test]
    async fn serve_asks_other_hosts_for_trees_only_after_a_removal() {
        for (decide, asked_of) in [(None, vec!["h2"]), (Some("keep"), Vec::new())] {
            let f = fx();
            configure(&f);
            let (sock, _) = herdr(f.co.parent().unwrap());
            let (host, store) = serving_host(&f, sock);
            let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
            wrote_spawn(&store, &sp);
            wrote_peer(&store);
            wrote(&store, asked(decide), 1);
            serve(&host, &mut Served::load(f.co.parent().unwrap())).await;
            let view = host.view().unwrap();
            let hosts: Vec<_> = view
                .state
                .sweeps
                .values()
                .map(|s| &s.request.host)
                .collect();
            assert_eq!(hosts, asked_of, "{decide:?}");
        }
    }

    async fn hub_refusing_once() -> String {
        hub_refusing(1).await
    }

    /// A hub that refuses the first `n` writes and accepts every later one.
    async fn hub_refusing(mut n: u32) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                let status = if n > 0 { "400 Bad Request" } else { "200 OK" };
                n = n.saturating_sub(1);
                let mut req = Vec::new();
                let mut buf = [0; 4096];
                // A retire answer fits one request: read until its JSON body closes.
                while !req.ends_with(b"}") {
                    match c.read(&mut buf).await {
                        Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let body = r#"{"error":"no"}"#;
                let res = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = c.write_all(res.as_bytes()).await;
            }
        });
        url
    }

    #[tokio::test]
    async fn an_answer_the_hub_refused_survives_a_host_restart_without_running_again() {
        let f = fx();
        let data = f.co.parent().unwrap().to_path_buf();
        let (sock, calls) = herdr(&data);
        let (host, store) = serving_host_of(&f, sock, hub_refusing_once().await);
        let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
        wrote_spawn(&store, &sp);
        let up = serde_json::from_value(serde_json::json!({
            "agent": "agent:h/s/t-1", "host": "h", "state": "idle", "pane": "p1"
        }))
        .unwrap();
        wrote(&store, crate::event::Known::AgentUp(up), 2);
        let id = wrote(&store, asked(None), 1);
        sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
        serve(&host, &mut Served::load(&data)).await;
        assert!(host.view().unwrap().state.retires[&id].open());
        let journal = data.join(SPOOL_DIR).join(format!("{id}.json"));
        let journaled: SpoolEntry =
            serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
        let SpoolEntry::Answer { send, .. } = journaled else {
            panic!("the completed answer is journaled before its publish is tried");
        };
        // A new host process has none of the first one's memory: the spooled answer is what
        // keeps the retire from running a second time.
        serve(&host, &mut Served::load(&data)).await;
        let view = host.view().unwrap();
        let closed = view.state.retires[&id].closed().map(|c| c.0);
        assert_eq!(closed, Some(RetireOutcome::Gone));
        let results: Vec<_> = store
            .all()
            .unwrap()
            .into_iter()
            .filter(|e| {
                matches!(
                    e.body,
                    crate::event::Body::Known(crate::event::Known::RetireResult(_))
                )
            })
            .map(|e| e.id)
            .collect();
        let answer = &send.last().unwrap().id;
        assert_eq!(
            results,
            std::slice::from_ref(answer),
            "the same answer, not a second run's"
        );
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    #[tokio::test]
    async fn a_restart_with_the_hub_still_down_keeps_the_journaled_answer() {
        let f = fx();
        let data = f.co.parent().unwrap().to_path_buf();
        let (sock, calls) = herdr(&data);
        let (host, store) = serving_host_of(&f, sock, hub_refusing(100).await);
        let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
        wrote_spawn(&store, &sp);
        let id = wrote(&store, asked(None), 1);
        sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
        let journal = data.join(SPOOL_DIR).join(format!("{id}.json"));
        serve(&host, &mut Served::load(&data)).await;
        let first = std::fs::read(&journal).unwrap();
        serve(&host, &mut Served::load(&data)).await;
        assert_eq!(std::fs::read(&journal).unwrap(), first, "ran again");
        assert!(calls.lock().unwrap().len() <= 1);
    }

    #[tokio::test]
    async fn a_running_journal_is_retaken_after_a_crash_before_the_answer() {
        let f = fx();
        configure(&f);
        let data = f.co.parent().unwrap().to_path_buf();
        let (sock, calls) = herdr(&data);
        let (host, store) = serving_host(&f, sock);
        let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
        wrote_spawn(&store, &sp);
        let up = crate::event::AgentUp {
            agent: "agent:h/s/t-1".into(),
            host: "h".into(),
            kind: None,
            state: crate::event::AgentState::Idle,
            pane: Some("p1".into()),
        };
        wrote(&store, crate::event::Known::AgentUp(up), 2);
        let id = wrote(&store, asked(None), 1);
        write_spool(&data, &id, &SpoolEntry::Running { tree: None }).unwrap();
        serve(&host, &mut Served::load(&data)).await;
        let view = host.view().unwrap();
        let closed = view.state.retires[&id].closed().map(|c| c.0);
        assert_eq!(
            closed,
            Some(RetireOutcome::Retired),
            "{:?}",
            view.state.retires[&id]
        );
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
    }

    #[tokio::test]
    async fn an_unrecorded_retire_interrupted_after_its_pane_closed_is_still_answered() {
        for (removed, want) in [(true, RetireOutcome::Gone), (false, RetireOutcome::Refused)] {
            let f = fx();
            let data = f.co.parent().unwrap().to_path_buf();
            let (sock, _) = herdr(&data);
            let (host, store) = serving_host(&f, sock);
            let id = wrote(&store, asked(None), 1);
            let tree = Some(f.wt().to_string());
            write_spool(&data, &id, &SpoolEntry::Running { tree }).unwrap();
            if removed {
                sh(&f.co, &["worktree", "remove", "--force", f.wt()]);
            }
            serve(&host, &mut Served::load(&data)).await;
            let view = host.view().unwrap();
            let closed = view.state.retires[&id].closed().unwrap();
            assert_eq!(closed.0, want);
            assert!(closed.1.contains(f.wt()), "{}", closed.1);
        }
    }

    #[tokio::test]
    async fn an_expired_interrupted_retire_names_the_worktree_command() {
        let f = fx();
        let data = f.co.parent().unwrap().to_path_buf();
        let (sock, _) = herdr(&data);
        let (host, store) = serving_host(&f, sock);
        let id = wrote(&store, asked(None), 20);
        let tree = Some(f.wt().to_string());
        write_spool(&data, &id, &SpoolEntry::Running { tree }).unwrap();
        serve(&host, &mut Served::load(&data)).await;
        let view = host.view().unwrap();
        let closed = view.state.retires[&id].closed().unwrap();
        assert_eq!(closed.0, RetireOutcome::Expired);
        let want = format!("agent-fleet retire --worktree {}", f.wt());
        assert!(closed.1.contains(&want), "{}", closed.1);
    }

    #[tokio::test]
    async fn the_spool_drops_what_is_too_old_to_matter() {
        let f = fx();
        let data = f.co.parent().unwrap().to_path_buf();
        let (sock, _) = herdr(&data);
        let (host, _) = serving_host_of(&f, sock, hub_refusing(100).await);
        let old = chrono::Utc::now() - SPOOL_MAX_AGE - chrono::Duration::hours(1);
        let running = |id: &str| write_spool(&data, id, &SpoolEntry::Running { tree: None });
        running("stale").unwrap();
        running("fresh").unwrap();
        std::fs::File::options()
            .write(true)
            .open(spool_file(&data, "stale"))
            .unwrap()
            .set_modified(old.into())
            .unwrap();
        let mut follow = host.presence(crate::event::Known::TreesRequested(
            crate::event::TreesRequested {
                agent: "agent:h/s/t-1".into(),
                host: "h2".into(),
                repo: "o/r".into(),
            },
        ));
        follow.ts = old;
        let entry = SpoolEntry::Answer {
            id: "refused".into(),
            send: vec![follow],
        };
        write_spool(&data, "refused", &entry).unwrap();
        serve(&host, &mut Served::load(&data)).await;
        assert!(!spool_file(&data, "stale").exists());
        assert!(spool_file(&data, "fresh").exists());
        assert!(!spool_file(&data, "refused").exists());
    }

    #[tokio::test]
    async fn a_restart_sends_the_journaled_follow_ups_too() {
        let f = fx();
        let data = f.co.parent().unwrap().to_path_buf();
        let (sock, _) = herdr(&data);
        let (host, store) = serving_host(&f, sock);
        let id = wrote(&store, asked(None), 1);
        let sweep = host.presence(crate::event::Known::TreesRequested(
            crate::event::TreesRequested {
                agent: "agent:h/s/t-1".into(),
                host: "h2".into(),
                repo: "o/r".into(),
            },
        ));
        let answer = RetireResult::new("agent:h/s/t-1".into(), RetireOutcome::Gone, "gone".into());
        let answer = host
            .presence(crate::event::Known::RetireResult(answer))
            .re(&id);
        let entry = SpoolEntry::Answer {
            id: id.clone(),
            send: vec![sweep, answer],
        };
        write_spool(&data, &id, &entry).unwrap();
        serve(&host, &mut Served::load(&data)).await;
        let view = host.view().unwrap();
        assert_eq!(view.state.sweeps.len(), 1);
        assert_eq!(
            view.state.retires[&id].closed().unwrap().0,
            RetireOutcome::Gone
        );
        assert!(!spool_file(&data, &id).exists());
    }

    #[tokio::test]
    async fn a_host_that_cannot_journal_refuses_the_retire_and_runs_nothing() {
        let f = fx();
        let data = f.co.parent().unwrap().to_path_buf();
        std::fs::write(data.join(SPOOL_DIR), "not a directory").unwrap();
        let (sock, calls) = herdr(&data);
        let (host, store) = serving_host(&f, sock);
        let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
        wrote_spawn(&store, &sp);
        let id = wrote(&store, asked(None), 1);
        serve(&host, &mut Served::load(&data)).await;
        let view = host.view().unwrap();
        let closed = view.state.retires[&id].closed().unwrap();
        assert_eq!(closed.0, RetireOutcome::Refused);
        assert!(closed.1.contains("cannot journal"), "{}", closed.1);
        assert!(calls.lock().unwrap().is_empty());
        assert!(f.wt.exists());
    }

    #[test]
    fn an_unrecorded_agent_in_this_session_is_due_now() {
        let now = chrono::Utc::now();
        let mut s = crate::state::State::default();
        let r = Retire::requested(
            crate::event::RetireRequested {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            },
            "agent:h/s/me".into(),
            "p".into(),
            now,
            None,
        );
        s.retires.insert("r".into(), r);
        assert_eq!(due(&s, "h", "s", &mut Default::default(), now), ["r"]);
        assert!(due(&s, "h", "other", &mut Default::default(), now).is_empty());
    }

    #[tokio::test]
    async fn serve_runs_an_unrecorded_retire_and_answers_it() {
        let f = fx();
        let id = "agent:h/s/t-1";
        f.mark(id);
        let data = f.co.parent().unwrap().to_path_buf();
        let (sock, calls) = herdr(&data);
        let (host, store) = serving_host(&f, sock);
        let actor = crate::event::Actor {
            kind: crate::event::ActorKind::Host,
            id: "host:h".into(),
        };
        let up = Envelope::new(
            actor.clone(),
            "s",
            crate::event::Known::AgentUp(crate::event::AgentUp {
                agent: id.into(),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: Some("p1".into()),
            }),
        )
        .into_event();
        store.append(&up).unwrap();
        let usage = Envelope::new(
            actor,
            "s",
            crate::event::Known::AgentUsage(crate::event::AgentUsage {
                agent: id.into(),
                session: None,
                context_tokens: None,
                context_session: None,
                rss_kb: None,
                cpu_pct: None,
                procs: None,
                cwd: Some(f.wt().into()),
                behind: None,
            }),
        )
        .into_event();
        store.append(&usage).unwrap();
        wrote_peer(&store);
        let rid = wrote(&store, asked(None), 1);
        serve(&host, &mut Served::load(&data)).await;
        assert!(
            host.view().unwrap().state.sweeps.is_empty(),
            "no repo to sweep"
        );
        let view = host.view().unwrap();
        let closed = view.state.retires[&rid].closed().map(|c| c.0);
        assert_eq!(closed, Some(RetireOutcome::Retired));
        assert_eq!(*calls.lock().unwrap(), ["agent.get", "pane.close"]);
        assert!(!f.wt.exists());
    }

    /// #3065: after `repo rm` a mark, which the host also writes by guess, takes no tree that is
    /// named like the agent. The record of its making does.
    #[tokio::test]
    async fn after_repo_rm_a_retire_takes_only_the_extra_tree_on_record_as_the_agents() {
        let id = "agent:h/s/t-1";
        for rule in [None, Some(crate::state::TASK_ENDED_RULE)] {
            for (connected, guess_goes, own_goes) in [
                (Some(false), false, true),
                (None, false, false),
                (Some(true), true, true),
            ] {
                let f = fx();
                configure(&f);
                let root = f.co.parent().unwrap();
                let [guess, own] = ["t-1-guess", "t-1-own"].map(|name| {
                    let tree = root.join(name);
                    let path = tree.to_str().unwrap();
                    sh(&f.co, &["worktree", "add", "-q", "--detach", path]);
                    tree
                });
                crate::sweep::mark(guess.to_str().unwrap(), id);
                crate::born::record(&crate::born::Birth {
                    path: own.display().to_string(),
                    agent: id.into(),
                    session: None,
                    task: None,
                    at: chrono::Utc::now(),
                    command: None,
                });
                f.mark(id);
                let (sock, _) = herdr(root);
                let (mut host, store) = serving_host(&f, sock);
                host.cfg.checkouts.clear();
                // The record names no tree: the pane's first folder does.
                let (_, mut sp) = spawned_in(&f, id);
                let mut answer = sp.result().cloned().unwrap();
                answer.worktree = None;
                sp.set_result_for_test(Some(answer));
                wrote_spawn(&store, &sp);
                for (body, age) in [
                    (
                        crate::event::Known::AgentUp(crate::event::AgentUp {
                            agent: id.into(),
                            host: "h".into(),
                            kind: None,
                            state: crate::event::AgentState::Idle,
                            pane: Some("p1".into()),
                        }),
                        80,
                    ),
                    (
                        crate::event::Known::AgentUsage(crate::event::AgentUsage {
                            agent: id.into(),
                            session: None,
                            context_tokens: None,
                            context_session: None,
                            rss_kb: None,
                            cpu_pct: None,
                            procs: None,
                            cwd: Some(f.wt().into()),
                            behind: None,
                        }),
                        79,
                    ),
                    (
                        crate::event::Known::RetireRequested(crate::event::RetireRequested {
                            agent: id.into(),
                            host: "h".into(),
                            decide: None,
                            rule: rule.map(Into::into),
                            replace_lead: None,
                        }),
                        1,
                    ),
                ] {
                    if age == 1 {
                        log_ended_task(&store, id);
                    }
                    let by = crate::event::Actor {
                        kind: crate::event::ActorKind::Host,
                        id: "host:h".into(),
                    };
                    let mut e = Envelope::new(by, "p", body).into_event();
                    e.ts = chrono::Utc::now() - chrono::Duration::minutes(age);
                    store.append(&e).unwrap();
                }
                let _list = crate::connected::tests::pretend(match connected {
                    Some(yes) => Ok(yes.then(|| f.co.clone()).into_iter().collect()),
                    None => Err("torn".into()),
                });
                serve(&host, &mut Served::load(root)).await;
                let view = host.view().unwrap();
                let said: Vec<_> = view.state.retires.values().map(|r| r.closed()).collect();
                let case = format!("{rule:?}, connected {connected:?}: {said:?}");
                assert!(!f.wt.exists(), "the asked one goes as before: {case}");
                assert_eq!(!guess.exists(), guess_goes, "a guessed mark, {case}");
                assert_eq!(!own.exists(), own_goes, "on record, {case}");
            }
        }
    }

    #[tokio::test]
    async fn serve_rechecks_the_request_after_the_lock_wait() {
        let f = fx();
        configure(&f);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let (host, store) = serving_host(&f, sock);
        let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
        wrote_spawn(&store, &sp);
        let id = wrote(&store, asked(None), 1);
        let held = locks(&f.co, &f.wt, WAIT).await.unwrap();
        let mut served = Served::load(f.co.parent().unwrap());
        tokio::join!(serve(&host, &mut served), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let again = crate::event::Known::SpawnRequested(Box::new(sp.request.clone()));
            wrote(&store, again, 0);
            drop(held);
        });
        let view = host.view().unwrap();
        let closed = view.state.retires[&id].closed();
        assert_eq!(
            closed.map(|c| c.0),
            Some(RetireOutcome::Refused),
            "{closed:?}"
        );
        assert!(calls.lock().unwrap().is_empty() && f.wt.exists());
    }

    #[tokio::test]
    async fn serve_stops_when_the_request_was_answered_during_the_lock_wait() {
        let f = fx();
        configure(&f);
        let (sock, calls) = herdr(f.co.parent().unwrap());
        let (host, store) = serving_host(&f, sock);
        let (_, sp) = spawned_in(&f, "agent:h/s/t-1");
        wrote_spawn(&store, &sp);
        let id = wrote(&store, asked(None), 1);
        let held = locks(&f.co, &f.wt, WAIT).await.unwrap();
        let mut served = Served::load(f.co.parent().unwrap());
        // Nothing newer happened to the agent: only `void`'s answered check can stop the run,
        // `stale` alone would let it close the pane.
        tokio::join!(serve(&host, &mut served), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let other = crate::event::Known::RetireResult(RetireResult::new(
                "agent:h/s/t-1".into(),
                RetireOutcome::Expired,
                "elsewhere".into(),
            ));
            let actor = crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            };
            let e = Envelope::new(actor, "p", other).re(&id).into_event();
            store.append(&e).unwrap();
            drop(held);
        });
        let view = host.view().unwrap();
        let closed = view.state.retires[&id].closed();
        assert_eq!(closed.map(|c| c.1), Some("elsewhere"), "{closed:?}");
        assert!(calls.lock().unwrap().is_empty() && f.wt.exists());
    }

    #[test]
    fn a_request_whose_spawn_record_is_gone_still_comes_due_to_expire() {
        let now = chrono::Utc::now();
        let mut s = crate::state::State::default();
        let r = Retire::requested(
            crate::event::RetireRequested {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            },
            "host:h".into(),
            "p".into(),
            now - chrono::Duration::hours(1),
            None,
        );
        s.retires.insert("r".into(), r);
        let mut seen = Default::default();
        assert_eq!(due(&s, "h", "s", &mut seen, now), ["r"]);
    }

    #[test]
    fn a_request_answered_elsewhere_voids_the_run_and_others_wait_to_expire_it() {
        let now = chrono::Utc::now();
        let mut s = crate::state::State::default();
        let r = Retire::requested(
            crate::event::RetireRequested {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            },
            "host:h".into(),
            "p".into(),
            now - chrono::Duration::minutes(20),
            None,
        );
        // No spawn record: this session may not be the one running it, which may still be.
        s.retires.insert("r".into(), r.clone());
        assert!(due(&s, "h", "other", &mut Default::default(), now).is_empty());
        assert!(void(&s, "r").is_none());
        s.retires
            .insert("r".into(), r.answered(RetireOutcome::Expired));
        assert!(void(&s, "r").is_some());
        assert!(void(&s, "pruned").is_some());
    }

    #[test]
    fn work_from_before_an_idle_request_was_written_still_voids_it() {
        let now = chrono::Utc::now();
        let ago = |m| now - chrono::Duration::minutes(m);
        let id = "agent:h/s/a";
        let r = Retire::requested(
            crate::event::RetireRequested {
                agent: id.into(),
                host: "h".into(),
                decide: None,
                rule: Some(crate::idle::AUTO_RETIRE_RULE.into()),
                replace_lead: None,
            },
            "host:h".into(),
            "p".into(),
            now,
            Some("up-1".into()),
        );
        let mut s = up_in(id, "/");
        let a = s.agents.get_mut(id).unwrap();
        (a.life, a.since, a.worked) = ("up-1".into(), ago(60), Some(ago(61)));
        assert!(stale(&s, &r).is_none());
        // Assigned while the idle decision was still reading the screen.
        let mut t = s.clone();
        let mut assigned = crate::event::Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: "agent:h/s/me".into(),
            },
            "p",
            crate::event::Known::TaskAssigned(crate::event::TaskAssigned {
                expect: None,
                agent: id.into(),
                lead: None,
            }),
        )
        .into_event();
        assigned.task = Some("task:p/1".into());
        assigned.ts = ago(1);
        t.apply(&assigned);
        assert!(stale(&t, &r).is_some(), "assigned");
        let mut t = s.clone();
        t.told.insert(id.into(), ago(1));
        assert!(stale(&t, &r).is_some(), "told");
        s.agents.get_mut(id).unwrap().worked = Some(ago(1));
        assert!(stale(&s, &r).is_some(), "worked");
    }

    #[test]
    fn an_expired_request_of_a_lost_session_is_due_to_any_session() {
        let f = fx();
        let id = "agent:h/s/t-1";
        let (mut s, _) = spawned_in(&f, id);
        let now = chrono::Utc::now();
        let r = Retire::requested(
            crate::event::RetireRequested {
                agent: id.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            },
            "host:h".into(),
            "p".into(),
            now - chrono::Duration::hours(1),
            None,
        );
        s.spawns.get_mut("e1").unwrap().request.session = "gone".into();
        s.retires.insert("r".into(), r);
        assert_eq!(due(&s, "h", "s", &mut Default::default(), now), ["r"]);
    }

    #[test]
    fn a_retire_asks_every_other_up_host_to_sweep() {
        let now = chrono::Utc::now();
        let mut s = crate::state::State::default();
        for (h, ago) in [("a", 0), ("b", 1), ("c", 10)] {
            s.hosts.insert(
                h.into(),
                crate::state::Host {
                    session: String::new(),
                    with_cleanup: Vec::new(),
                    rotate_refused: Vec::new(),
                    disk_free: 0,
                    disk_total: 0,
                    agents: 0,
                    machine: None,
                    disk: None,
                    repos: Vec::new(),
                    mux_down: None,
                    away: None,
                    no_check: None,
                    claude_untrusted: None,
                    commit: None,
                    behind_since: None,
                    held: None,
                    renames: false,
                    succeeds: false,
                    gives: false,
                    scanned_at: None,
                    heavy_running: None,
                    heavy: None,
                    homebrew: false,
                    ts: now - chrono::Duration::minutes(ago),
                    started: None,
                    programs: Vec::new(),
                },
            );
        }
        let asked = |o| sweep_requests(&s, "agent:a/s/dv-1", "o/r", "a", now, o);
        assert!(asked(RetireOutcome::Kept).is_empty() && asked(RetireOutcome::Refused).is_empty());
        let got = asked(RetireOutcome::Retired);
        assert_eq!(
            got,
            [crate::event::TreesRequested {
                agent: "agent:a/s/dv-1".into(),
                host: "b".into(),
                repo: "o/r".into(),
            }],
            "not its own host, not a silent one"
        );
    }
}
