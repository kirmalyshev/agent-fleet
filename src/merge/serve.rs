//! The host's side of `merge.requested`: each merge asked of this host runs once in its own task
//! and is answered with `merge.result`, and a merge only issued to a queue is watched until
//! GitHub makes its PR terminal and the lifecycle's `merge.done` is written.

use std::time::Duration;

use anyhow::{Result, bail};

use super::{
    Ask, Config, Detach, Merged, NotOpen, Pr, checkout, head_matches, machine_config, merged_line,
    pr_view, run_detaching, terminal_done,
};
use super::{GateStep, Place, StillRead, UpdateFirst, merge_work};
use crate::event::{Envelope, Known, MergeStarted, MergeWait, MergeWaiting};

/// The `merge.requested` ids this host should act on, each once: (to run, to answer
/// `expired`). Its own and unanswered, also one a restart cut off or never saw (#1388); one
/// whose asker has stopped waiting (`merge::WAIT`) is expired.
pub fn due(
    state: &crate::state::State,
    host: &str,
    seen: &mut std::collections::HashSet<String>,
    now: chrono::DateTime<chrono::Utc>,
) -> (Vec<String>, Vec<String>) {
    seen.retain(|id| state.merges.get(id).is_some_and(|m| m.result.is_none()));
    let (mut run, mut expired) = (vec![], vec![]);
    for (id, m) in &state.merges {
        if m.request.host == host && m.result.is_none() && seen.insert(id.clone()) {
            if (now - m.since).to_std().is_ok_and(|age| age <= super::WAIT) || now < m.since {
                run.push(id.clone());
            } else {
                expired.push(id.clone());
            }
        }
    }
    (run, expired)
}

/// Answered ok merge requests of this host whose PR lifecycle is still open. One can be a
/// merge only issued to a queue; the host keeps watching it until GitHub makes it terminal and
/// then writes the missing `merge.done`.
fn terminal_watch_due(state: &crate::state::State, host: &str) -> Vec<String> {
    state
        .merges
        .iter()
        .filter(|(_, m)| {
            m.request.host == host
                && m.result.as_ref().is_some_and(|r| r.ok)
                && !matches!(
                    state.prs.get(&crate::state::State::verdict_key(
                        &m.request.repo,
                        m.request.pr
                    )),
                    Some(crate::pr_lifecycle::PrLifecycle::Ended(_))
                )
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// The answer for a merge GitHub already holds in its queue at the asked head, issued by a run
/// whose answer never went out (#1225); `None` otherwise, and when GitHub cannot say. The
/// terminal watch then writes its `merge.done`.
async fn queued_answer(a: &Ask<'_>) -> Option<String> {
    let (queued, head) = crate::forge::in_merge_queue(a.via(), a.repo, a.pr)
        .await
        .ok()??;
    let queued = queued && head_matches(&head, a.sha).is_ok();
    queued.then(|| format!("#{} is in the merge queue at {}", a.pr, a.sha))
}

/// The terminal decision of one GitHub read for a merge watch: `Some` is the `merge.done` to
/// write, `None` means the PR is still open and the watch continues.
fn terminal_watch_done(
    repo: &str,
    pr: u64,
    requested_sha: &str,
    skip_review: Option<&str>,
    p: &Pr,
) -> Option<crate::event::MergeDone> {
    if p.state == "MERGED" {
        let matching = head_matches(&p.head, requested_sha).is_ok();
        let merged = Merged {
            head: p.head.clone(),
            commit: p.commit.clone(),
            already: true,
            title: None,
        };
        let skip = matching.then_some(skip_review).flatten();
        return terminal_done(repo, pr, merged, skip);
    }
    (p.state != "OPEN").then(|| crate::event::MergeDone {
        repo: repo.into(),
        pr,
        sha: requested_sha.into(),
        commit: None,
        skip_review: None,
    })
}

/// Keep GitHub in view for a merge the host answered ok while its PR lifecycle is still open:
/// usually one only issued to a merge queue. When GitHub makes the PR terminal, write the
/// `merge.done` the lifecycle needs. The task lives until then or until the host restarts; a
/// restart selects the still-open request again.
async fn watch_terminal(host: std::sync::Arc<crate::host::Host>, m: crate::state::Merge) {
    let r = &m.request;
    let gh = crate::forge::program();
    let none = || bail!("no checkout");
    let ask = Ask {
        gh: &gh,
        repo: &r.repo,
        pr: r.pr,
        sha: &r.sha,
        allow_pin_rewind: None,
        skip_review: None,
        caller: None,
        hub: None,
        hub_now: None,
        machine: &Config::default(),
        checkout: &none,
        tick: Duration::from_secs(1),
        gh_limit: crate::forge::LIMIT,
        place: Place::now(),
    };
    follow_terminal(
        (&r.repo, r.pr, &r.sha, r.skip_review.as_deref()),
        Duration::from_secs(15),
        || pr_view(&ask),
        |done| {
            host.publish(Envelope::new(
                host.actor(),
                &m.project,
                crate::event::Known::MergeDone(done),
            ))
        },
        &|l| eprintln!("agent-fleet host: merge: {l}"),
    )
    .await;
}

/// `watch_terminal`'s loop: reads the PR with backoff from `wait` up to 5 min until it is
/// terminal and its `merge.done` is written. A failed write is tried again on the next read; a
/// read error is said once until it changes.
async fn follow_terminal<V, P>(
    (repo, pr, sha, skip_review): (&str, u64, &str, Option<&str>),
    mut wait: Duration,
    mut view: impl FnMut() -> V,
    mut publish: impl FnMut(crate::event::MergeDone) -> P,
    say: &(dyn Fn(String) + Sync),
) where
    V: std::future::Future<Output = Result<Pr>>,
    P: std::future::Future<Output = bool>,
{
    let mut last: Option<String> = None;
    loop {
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(300));
        let p = match view().await {
            Ok(p) => p,
            Err(e) => {
                let e = format!("{e:#}");
                if last.as_deref() != Some(e.as_str()) {
                    say(format!("{repo}#{pr}: watching for its end: {e}"));
                }
                last = Some(e);
                continue;
            }
        };
        last = None;
        if let Some(done) = terminal_watch_done(repo, pr, sha, skip_review, &p) {
            if publish(done).await {
                return;
            }
            say(format!(
                "{repo}#{pr}: merge.done not written; tried again on the next read"
            ));
        }
    }
}

/// The `pr.state` of a merge, one try: a refusal is logged and the PR is merged all the same.
async fn publish_seen(
    host: &crate::host::Host,
    project: &str,
    seen: Option<crate::event::PrState>,
) {
    if let Some(seen) = seen {
        let body = crate::event::Known::PrState(seen);
        host.publish(Envelope::new(host.actor(), project, body))
            .await;
    }
}

/// `merge.result` for request `id`, tried 3 times: a lost answer leaves its asker waiting 75 min.
async fn answer(host: &crate::host::Host, id: &str, ok: bool, text: String) {
    for _ in 0..3 {
        let e = host
            .presence(crate::event::Known::MergeResult(
                crate::event::MergeResult {
                    ok,
                    text: text.clone(),
                },
            ))
            .re(id);
        if host.publish(e).await {
            return;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// A request whose gate job was started is followed, however old it is: the job has its result.
fn followed(
    data_dir: &std::path::Path,
    mut todo: Vec<String>,
    expired: Vec<String>,
) -> (Vec<String>, Vec<String>) {
    let (adopted, expired): (Vec<_>, Vec<_>) = expired
        .into_iter()
        .partition(|id| crate::job::has(data_dir, id));
    todo.extend(adopted);
    (todo, expired)
}

/// A wait shorter than this is not said.
const SAY_AFTER: Duration = Duration::from_secs(10);

/// What one asked merge has told the hub of its wait.
enum Told {
    /// It has not waited yet.
    Nothing,
    /// It waits since `since`; `said` is what the hub was told, once the wait was long enough.
    Waiting {
        since: tokio::time::Instant,
        said: Option<MergeWait>,
    },
    Started,
}

impl Told {
    /// The event `step` calls for at `now`: a wait once it is long and then only as its reason
    /// changes, the start once, and no wait after the start.
    fn step(&mut self, step: GateStep, now: tokio::time::Instant) -> Option<Known> {
        let why = match step {
            GateStep::Starts if matches!(self, Self::Started) => return None,
            GateStep::Starts => {
                *self = Self::Started;
                return Some(Known::MergeStarted(MergeStarted {}));
            }
            // As every reader knows it, so that only a change of its words is a new event.
            GateStep::Waits(why) => why.written(),
        };
        if matches!(self, Self::Nothing) {
            *self = Self::Waiting {
                since: now,
                said: None,
            };
        }
        let Self::Waiting { since, said } = self else {
            return None;
        };
        let long = said.is_some() || now.duration_since(*since) >= SAY_AFTER;
        if !long || said.as_ref() == Some(&why) {
            return None;
        }
        *said = Some(why.clone());
        Some(Known::MergeWaiting(MergeWaiting { why }))
    }
}

/// The host's side: each merge asked of this host runs in its own task (a gate takes minutes,
/// the spawn loop must not wait on it) and is answered with `merge.result`, plus `merge.done`.
// ponytail: two host agents on one host (two herdr sessions) both run it; the second finds the
// PR merged (`already`). A per-host claim if a doubled gate run ever costs too much.
pub fn serve(
    host: &std::sync::Arc<crate::host::Host>,
    seen: &mut std::collections::HashSet<String>,
    terminal_seen: &mut std::collections::HashSet<String>,
) {
    let Ok(view) = host.view() else { return };
    super::stack::end_dead(host, &view.state);
    for id in terminal_watch_due(&view.state, &host.cfg.host) {
        if terminal_seen.insert(id.clone())
            && let Some(m) = view.state.merges.get(&id).cloned()
        {
            let host = host.clone();
            tokio::spawn(async move { watch_terminal(host, m).await });
        }
    }
    let (todo, expired) = due(&view.state, &host.cfg.host, seen, chrono::Utc::now());
    let (todo, expired) = followed(&host.cfg.data_dir, todo, expired);
    for id in expired {
        let Some(m) = view.state.merges.get(&id).cloned() else {
            continue;
        };
        let host = host.clone();
        tokio::spawn(async move {
            // Another run (a crash after `gh pr merge`, a second host agent) may have merged it.
            let r = &m.request;
            let gh = crate::forge::program();
            let none = || bail!("no checkout");
            let ask = Ask {
                gh: &gh,
                repo: &r.repo,
                pr: r.pr,
                sha: &r.sha,
                allow_pin_rewind: None,
                skip_review: None,
                caller: None,
                hub: None,
                hub_now: None,
                machine: &Config::default(),
                checkout: &none,
                tick: Duration::from_secs(1),
                gh_limit: crate::forge::LIMIT,
                place: Place::now(),
            };
            let (ok, text, terminal) = match pr_view(&ask).await {
                Ok(p) if p.state == "MERGED" && head_matches(&p.head, &r.sha).is_ok() => {
                    let merged = Merged {
                        head: p.head,
                        commit: p.commit,
                        already: true,
                        title: None,
                    };
                    let text = merged_line(&r.repo, r.pr, &merged);
                    let terminal = terminal_done(&r.repo, r.pr, merged, r.skip_review.as_deref());
                    (true, text, terminal)
                }
                _ => match queued_answer(&ask).await {
                    Some(queued) => (true, queued, None),
                    None => (
                        false,
                        "expired: not run within 75 min, so not run here".to_string(),
                        None,
                    ),
                },
            };
            if let Some(done) = terminal {
                host.publish(Envelope::new(
                    host.actor(),
                    &m.project,
                    crate::event::Known::MergeDone(done),
                ))
                .await;
            }
            answer(&host, &id, ok, text).await;
        });
    }
    for id in todo {
        let Some(m) = view.state.merges.get(&id).cloned() else {
            continue;
        };
        let host = host.clone();
        let view = view.clone();
        tokio::spawn(async move {
            let r = &m.request;
            // A self-update drain waits for this: a restart mid-gate would kill it half done.
            // Draining: the restarted host runs it (or answers it expired).
            let work = || merge_work(&r.repo, r.pr);
            let Some(mut busy) = host.busy_guard(work()) else {
                return;
            };
            let gh = crate::forge::program();
            let machine = host.cfg.config_dir.clone();
            let here = host
                .cfg
                .checkouts_now()
                .ok()
                .and_then(|mut c| c.remove(&r.repo));
            let machine_merge = match machine_config(machine.as_deref(), &r.repo) {
                Ok(c) => c,
                Err(e) => return answer(&host, &id, false, format!("#{}: {e:#}", r.pr)).await,
            };
            let co = || checkout(&r.repo, machine.as_deref(), here.clone());
            // The time a job of this request was given stands: a restart does not cut it anew.
            let asked = crate::job::asked(&host.cfg.data_dir, &id).unwrap_or(m.since);
            let place = Place::asked(asked, &id);
            let said = std::sync::Mutex::new(Vec::<String>::new());
            let hub_now = {
                let client = host.client.clone();
                move || {
                    let client = client.clone();
                    Box::pin(async move { client.state().await.ok() })
                        as std::pin::Pin<
                            Box<
                                dyn std::future::Future<Output = Option<crate::state::State>>
                                    + Send,
                            >,
                        >
                }
            };
            let ask = Ask {
                gh: &gh,
                repo: &r.repo,
                pr: r.pr,
                sha: &r.sha,
                allow_pin_rewind: r.allow_pin_rewind.as_deref(),
                skip_review: r.skip_review.as_deref(),
                caller: Some(&m.by),
                hub: Some(&view.state),
                hub_now: Some(&hub_now),
                machine: &machine_merge,
                checkout: &co,
                tick: super::tick(),
                gh_limit: crate::forge::LIMIT,
                place,
            };
            // Published in the order they happen, and all of them before the answer.
            let (step, mut steps) = tokio::sync::mpsc::unbounded_channel::<GateStep>();
            let teller = tokio::spawn({
                let (host, id, project) = (host.clone(), id.clone(), m.project.clone());
                // A host that restarted finds what it said before.
                let mut told = match m.waiting() {
                    Some(why) => Told::Waiting {
                        since: tokio::time::Instant::now(),
                        said: Some(why.clone()),
                    },
                    None => Told::Nothing,
                };
                async move {
                    while let Some(step) = steps.recv().await {
                        if let Some(body) = told.step(step, tokio::time::Instant::now()) {
                            let e = Envelope::new(host.actor(), &project, body).re(&id);
                            host.publish(e).await;
                        }
                    }
                }
            });
            let on = |s| {
                // The teller ends only once `step` is dropped.
                let _ = step.send(s);
            };
            let detach = Detach {
                host: &host,
                request: &id,
                on: &on,
            };
            // The hub as read after a wait for reviewers.
            let mut fresh: Option<crate::state::State> = None;
            let out = loop {
                let ask = Ask {
                    hub: Some(fresh.as_ref().unwrap_or(&view.state)),
                    ..ask.clone()
                };
                let say = |l| said.lock().unwrap().push(l);
                let out = run_detaching(&ask, Some(&detach), None, &say).await;
                match out {
                    // A due update goes before this gate (#1468): wait with no guard, so
                    // nothing waits for a merge that is not running.
                    Err(e) => match e.downcast::<UpdateFirst>() {
                        Ok(first) => {
                            eprintln!("agent-fleet host: {}: {first}", work());
                            drop(busy);
                            loop {
                                on(GateStep::Waits(update_wait(host.update_target())));
                                let a_look = Duration::from_secs(1);
                                if tokio::time::timeout(a_look, first.wait()).await.is_ok() {
                                    break;
                                }
                            }
                            match host.busy_guard(work()) {
                                Some(again) => busy = again,
                                None => return,
                            }
                        }
                        Err(e) => match e.downcast::<StillRead>() {
                            // With no guard either: a restart meanwhile finds the request again.
                            Ok(read) if read.waits() => {
                                let Some((again, now)) =
                                    wait_unguarded(&host, busy, work(), read, &ask, &on).await
                                else {
                                    return;
                                };
                                busy = again;
                                if now.is_some() {
                                    fresh = now;
                                }
                            }
                            Ok(read) => break Err(read.into()),
                            Err(e) => break Err(e),
                        },
                    },
                    out => break out,
                }
            };
            let mut text = said.into_inner().unwrap();
            let ok = match out {
                // A check of a repeated run fails while the first run's merge is queued.
                Err(e)
                    if e.downcast_ref::<NotOpen>().is_none()
                        && let Some(queued) = queued_answer(&ask).await =>
                {
                    text.push(format!("{e:#}"));
                    text.push(queued);
                    true
                }
                Ok(merged) => {
                    text.push(merged_line(&r.repo, r.pr, &merged));
                    let seen = merged.seen(&r.repo, r.pr);
                    if let Some(done) =
                        terminal_done(&r.repo, r.pr, merged, r.skip_review.as_deref())
                    {
                        host.publish(Envelope::new(
                            host.actor(),
                            &m.project,
                            crate::event::Known::MergeDone(done),
                        ))
                        .await;
                        publish_seen(&host, &m.project, seen).await;
                    }
                    true
                }
                Err(e) => {
                    // A closed PR's merge lifecycle is over: spend its kept verdict and
                    // implementer binding, as a merge does.
                    if let Some(gone) = e.downcast_ref::<NotOpen>() {
                        host.publish(Envelope::new(
                            host.actor(),
                            &m.project,
                            crate::event::Known::MergeDone(gone.done(&r.repo, &r.sha)),
                        ))
                        .await;
                        publish_seen(&host, &m.project, gone.seen(&r.repo)).await;
                    }
                    text.push(format!("{e:#}"));
                    false
                }
            };
            drop(step);
            if let Err(e) = teller.await {
                eprintln!("agent-fleet host: {}: telling its wait: {e}", work());
            }
            let text = crate::cmdline::tail(&text.join("\n"));
            let said = crate::cmdline::unlogged(&text);
            let end = if ok { "answered" } else { "failed" };
            eprintln!(
                "agent-fleet host: merge of {}#{} {end}: {said}",
                r.repo, r.pr
            );
            answer(&host, &id, ok, text).await;
            drop(busy);
        });
    }
}

/// `read.wait` with no guard of the host held, so its self-update need not wait (#2830). `on` is
/// told each second for whom: a wait is said once it is long, and `Told` learns that only from the
/// next step. The guard for `work` again and the hub's state as last read, or `None` once the host
/// drains.
pub(super) async fn wait_unguarded<'h>(
    host: &'h crate::host::Host,
    busy: crate::host::Busy<'h>,
    work: String,
    read: StillRead,
    ask: &Ask<'_>,
    on: &(dyn Fn(GateStep) + Sync),
) -> Option<(crate::host::Busy<'h>, Option<crate::state::State>)> {
    drop(busy);
    let why = std::sync::Mutex::new(None);
    let tell = |text| *why.lock().unwrap() = Some(MergeWait::Other { text });
    let mut wait = std::pin::pin!(read.wait(ask, &tell));
    loop {
        let ended = tokio::time::timeout(Duration::from_secs(1), &mut wait).await;
        let said = why.lock().unwrap().clone();
        if let Some(why) = said {
            on(GateStep::Waits(why));
        }
        if let Ok(state) = ended {
            return host.busy_guard(work).map(|busy| (busy, state));
        }
    }
}

/// Why a gate waits while a self-update of its host goes first.
fn update_wait(target: Option<String>) -> MergeWait {
    match target {
        Some(target) => MergeWait::SelfUpdate { target },
        None => MergeWait::Other {
            text: "a self-update of its host goes first".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use chrono::Utc;

    use crate::merge::tests::H;

    /// #1607: nothing under 10 s, then only what changes, and nothing after the start.
    #[test]
    fn a_wait_is_told_once_it_is_long_and_then_as_it_changes() {
        let mut told = Told::Nothing;
        let t0 = tokio::time::Instant::now();
        let mut at = |step: GateStep, s: u64| told.step(step, t0 + Duration::from_secs(s));
        let gate = |pr| GateStep::Waits(MergeWait::gate(pr));
        let waits = |why| Some(Known::MergeWaiting(MergeWaiting { why }));
        assert_eq!(at(gate(6), 0), None);
        assert_eq!(at(gate(6), 9), None, "a short wait is not said");
        assert_eq!(at(gate(6), 10), waits(MergeWait::gate(6)));
        assert_eq!(at(gate(6), 40), None, "never per poll");
        assert_eq!(at(gate(8), 41), waits(MergeWait::gate(8)));
        // #2979: a place goes as `other`, and is said again only when the place or the gate
        // changes.
        let placed = |pr, place| {
            GateStep::Waits(MergeWait::Gate {
                pr,
                place: Some(place),
                since: Some("2026-01-01T07:20:00Z".parse().unwrap()),
            })
        };
        let other = |text: &str| waits(MergeWait::Other { text: text.into() });
        let second = other("the merge gate of #8 runs first; 2nd in line (since 07:20Z)");
        assert_eq!(at(placed(8, 2), 41), second);
        assert_eq!(at(placed(8, 2), 41), None, "time passing is no change");
        let first = other("the merge gate of #8 runs first; next in line (since 07:20Z)");
        assert_eq!(at(placed(8, 1), 41), first);
        let update = update_wait(Some("abc".into()));
        let said = at(GateStep::Waits(update.clone()), 42);
        assert_eq!(
            said,
            waits(update),
            "a change of a long wait is said at once"
        );
        let started = Some(Known::MergeStarted(MergeStarted {}));
        assert_eq!(at(GateStep::Starts, 50), started);
        assert_eq!(
            at(GateStep::Starts, 51),
            None,
            "the job's note is read again"
        );
        assert_eq!(at(gate(9), 90), None);
    }

    /// #1225: a PR in GitHub's queue at the asked head is a merge under way, not one not run.
    #[tokio::test]
    async fn a_queued_pr_is_answered_as_queued() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        for (queued, head, want) in [(true, H, true), (false, H, false), (true, "0000000", false)] {
            crate::write_script(
                &gh,
                &format!(
                    "#!/bin/sh\necho '{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"isInMergeQueue\":{queued},\"headRefOid\":\"{head}\"}}}}}}}}'\n"
                ),
            );
            let none = || bail!("no checkout");
            let ask = Ask {
                gh: gh.to_str().unwrap(),
                repo: "o/r",
                pr: 7,
                sha: H,
                allow_pin_rewind: None,
                skip_review: None,
                caller: None,
                hub: None,
                hub_now: None,
                machine: &Config::default(),
                checkout: &none,
                tick: Duration::from_secs(1),
                gh_limit: crate::forge::LIMIT,
                place: Place::now(),
            };
            assert_eq!(queued_answer(&ask).await.is_some(), want, "{queued} {head}");
        }
    }

    #[test]
    fn an_old_request_with_a_job_is_followed_not_expired() {
        let data = tempfile::tempdir().unwrap();
        let job = data.path().join("jobs/o_r-7-abc-main");
        std::fs::create_dir_all(&job).unwrap();
        let spec = serde_json::json!({ "request": "old", "checkout": "/x", "repo": "o/r",
            "pr": 7, "base": "main", "gate": "g", "head": "abc" });
        std::fs::write(job.join("spec.json"), spec.to_string()).unwrap();
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (todo, expired) = followed(data.path(), ids(&["new"]), ids(&["old", "gone"]));
        assert_eq!((todo, expired), (ids(&["new", "old"]), ids(&["gone"])));
    }

    #[test]
    fn a_host_runs_only_its_own_fresh_unanswered_merges_once() {
        use crate::event::{MergeRequested, MergeResult};
        use crate::state::{Merge, State};
        let now = chrono::Utc::now();
        let mut state = State::default();
        for (id, host, age_min, answered) in [
            ("mine", "box", 1, false),
            ("cut-off", "box", 40, false),
            ("old", "box", 80, false),
            ("answered", "box", 1, true),
            ("theirs", "mac", 1, false),
        ] {
            state.merges.insert(
                id.into(),
                Merge {
                    request: MergeRequested {
                        repo: "o/r".into(),
                        pr: 7,
                        sha: H.into(),
                        host: host.into(),
                        allow_pin_rewind: None,
                        skip_review: None,
                    },
                    by: "agent:mac/s/me".into(),
                    project: "p".into(),
                    result: answered.then(|| MergeResult {
                        ok: true,
                        text: String::new(),
                    }),
                    run: Default::default(),
                    since: now - chrono::Duration::minutes(age_min),
                },
            );
        }
        let mut seen = Default::default();
        assert_eq!(
            due(&state, "box", &mut seen, now),
            (
                vec!["cut-off".to_string(), "mine".to_string()],
                vec!["old".to_string()]
            )
        );
        assert_eq!(due(&state, "box", &mut seen, now), (vec![], vec![]), "once");
        // A restarted host has seen nothing: it takes the unanswered ones up again.
        let (run, _) = due(&state, "box", &mut Default::default(), now);
        assert_eq!(run, ["cut-off", "mine"]);
        assert_eq!(
            head_matches(H, "xyz"),
            Err("\"xyz\" is not a sha (7 to 40 hex digits)".into())
        );
    }

    #[test]
    fn terminal_watch_follows_only_this_hosts_answered_ok_merges_while_the_pr_is_open() {
        use crate::event::{MergeRequested, MergeResult};
        use crate::state::{Merge, State};
        let mut state = State::default();
        for (id, pr, host, result) in [
            ("watch", 7, "box", Some(true)),
            ("refused", 8, "box", Some(false)),
            ("theirs", 9, "mac", Some(true)),
            ("running", 10, "box", None),
            ("ended", 11, "box", Some(true)),
        ] {
            state.merges.insert(
                id.into(),
                Merge {
                    request: MergeRequested {
                        repo: "o/r".into(),
                        pr,
                        sha: H.into(),
                        host: host.into(),
                        allow_pin_rewind: None,
                        skip_review: None,
                    },
                    by: "agent:mac/s/me".into(),
                    project: "p".into(),
                    result: result.map(|ok| MergeResult {
                        ok,
                        text: String::new(),
                    }),
                    run: Default::default(),
                    since: Utc::now(),
                },
            );
        }
        state.prs.insert(
            "o/r#11".into(),
            crate::pr_lifecycle::PrLifecycle::Ended(crate::pr_lifecycle::PrEnded {
                sha: H.into(),
                commit: Some("m1".into()),
                skip_review: None,
                recorded_reviews: Vec::new(),
                closed: false,
                at: Utc::now(),
                ready_by: None,
                lead: None,
                merged_by: None,
                late: Vec::new(),
            }),
        );
        assert_eq!(terminal_watch_due(&state, "box"), vec!["watch".to_string()]);
    }

    /// A gh error is said once, not dropped, and a `merge.done` the hub did not take is written
    /// again instead of leaving the lifecycle open until a restart.
    #[tokio::test]
    async fn the_terminal_watch_says_a_gh_error_once_and_retries_a_failed_write() {
        let pr = |state: &str| Pr {
            state: state.into(),
            head: H.into(),
            base: "main".into(),
            mergeable: "MERGEABLE".into(),
            commit: (state == "MERGED").then(|| "m1".into()),
            title: None,
        };
        let views = std::sync::Mutex::new(vec![
            Ok(pr("MERGED")),
            Ok(pr("MERGED")),
            Ok(pr("OPEN")),
            Err(anyhow!("gh: rate limited")),
            Err(anyhow!("gh: rate limited")),
        ]);
        let (writes, said) = (
            std::sync::Mutex::new(0),
            std::sync::Mutex::new(Vec::<String>::new()),
        );
        follow_terminal(
            ("o/r", 7, H, None),
            Duration::from_millis(1),
            || {
                let v = views.lock().unwrap().pop().unwrap();
                async move { v }
            },
            |done| {
                assert_eq!(done.commit.as_deref(), Some("m1"));
                let mut n = writes.lock().unwrap();
                *n += 1;
                let ok = *n > 1;
                async move { ok }
            },
            &|l| said.lock().unwrap().push(l),
        )
        .await;
        assert_eq!(*writes.lock().unwrap(), 2, "the failed write is retried");
        let said = said.into_inner().unwrap();
        assert_eq!(
            said.iter().filter(|l| l.contains("rate limited")).count(),
            1,
            "{said:?}"
        );
        assert!(views.lock().unwrap().is_empty());
    }

    #[test]
    fn the_terminal_watch_writes_done_only_when_github_is_terminal() {
        let view = |state: &str, head: &str| Pr {
            state: state.into(),
            head: head.into(),
            base: "main".into(),
            mergeable: "MERGEABLE".into(),
            commit: (state == "MERGED").then(|| "m1".into()),
            title: None,
        };
        let done = terminal_watch_done("o/r", 7, H, Some("manually reviewed"), &view("MERGED", H))
            .expect("merged at the requested head");
        assert_eq!(done.sha, H);
        assert_eq!(done.commit.as_deref(), Some("m1"));
        assert_eq!(done.skip_review.as_deref(), Some("manually reviewed"));
        let moved = terminal_watch_done(
            "o/r",
            7,
            H,
            Some("manually reviewed"),
            &view("MERGED", "ffffffffffffffffffffffffffffffffffffffff"),
        )
        .expect("merged at another head is still terminal");
        assert_eq!(moved.sha, "ffffffffffffffffffffffffffffffffffffffff");
        assert_eq!(
            moved.skip_review, None,
            "the reason only belongs to its own head"
        );
        let closed = terminal_watch_done("o/r", 7, H, None, &view("CLOSED", H))
            .expect("closed without merging is terminal");
        assert_eq!(closed.sha, H);
        assert_eq!(closed.commit, None);
        assert!(
            terminal_watch_done("o/r", 7, H, None, &view("OPEN", H)).is_none(),
            "open: keep watching"
        );
    }
}
