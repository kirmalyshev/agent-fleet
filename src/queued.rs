//! Spawns refused for machine pressure (#374): `agent-fleet spawn` writes `spawn.queued` instead
//! of failing, and the host it ran on retries it here, oldest first, until the limits let it
//! start, its requester drops it (`agent-fleet unqueue`), or `MAX_WAIT` passes and the requester
//! is told. The decision is pure (`due`); `serve` runs it.

use std::sync::Arc;
use std::time::Duration as Wait;

use chrono::{DateTime, Duration, Utc};

use crate::event::{COORDINATOR, Known, MsgSent, SpawnUnqueued, Unqueued, is_agent_id};
use crate::host::Host;
use crate::state::{Queued, State};

/// A queued spawn that still cannot start after this is reported to its requester and leaves
/// the queue.
pub const MAX_WAIT: Duration = Duration::hours(2);

/// How often the host retries its queue.
const EVERY: Duration = Duration::minutes(2);

/// `agent-fleet spawn --no-queue`'s exit status for a refusal over the limits (EX_TEMPFAIL):
/// the retry keeps the entry queued.
pub const EXIT_OVER_LIMITS: i32 = 75;

#[derive(Debug, PartialEq)]
pub enum Step {
    /// Waited past `MAX_WAIT`: tell the requester, take it out.
    Expire(String),
    /// Run the spawn again.
    Try(String),
}

/// What `host` does with its queue now, oldest first.
pub fn due(s: &State, host: &str, now: DateTime<Utc>) -> Vec<Step> {
    let mut q: Vec<(&String, &Queued)> = s
        .queued
        .iter()
        .filter(|(_, q)| q.request.host == host)
        .collect();
    q.sort_by_key(|(id, q)| (q.since, id.as_str()));
    q.into_iter()
        .map(|(id, q)| {
            if now - q.since > MAX_WAIT {
                Step::Expire(id.clone())
            } else {
                Step::Try(id.clone())
            }
        })
        .collect()
}

/// The 1-based place of the queued spawn `id` in its host's queue.
pub fn place(s: &State, id: &str) -> Option<usize> {
    let host = &s.queued.get(id)?.request.host;
    let mut q: Vec<(&String, &Queued)> = s
        .queued
        .iter()
        .filter(|(_, q)| &q.request.host == host)
        .collect();
    q.sort_by_key(|(id, q)| (q.since, id.as_str()));
    q.iter().position(|(i, _)| *i == id).map(|p| p + 1)
}

/// The `spawn` arguments a queued spawn keeps, from the command line after `spawn`: without
/// what the retry sets itself (`--as`, `--no-wait`, `--no-queue`).
pub fn kept_args(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut raw = raw.into_iter();
    while let Some(a) = raw.next() {
        match a.as_str() {
            "--no-wait" | "--no-queue" => {}
            "--as" => {
                raw.next();
            }
            _ if a.starts_with("--as=") => {}
            _ => out.push(a),
        }
    }
    out
}

/// The arguments of the retry: the same spawn, written as its requester, never queued again.
fn retry_args(q: &Queued) -> Vec<String> {
    let mut a = vec!["--as".into(), q.by.clone(), "spawn".into()];
    a.extend(q.request.args.iter().cloned());
    a.extend(["--no-queue".into(), "--no-wait".into()]);
    a
}

/// What the host's queue pass has seen: when it last ran.
#[derive(Default)]
pub struct Seen {
    last: Option<DateTime<Utc>>,
}

async fn unqueue(host: &Host, id: &str, outcome: Unqueued, detail: String) {
    let e = host
        .presence(Known::SpawnUnqueued(SpawnUnqueued { outcome, detail }))
        .re(id);
    if !host.publish(e).await {
        eprintln!("agent-fleet host: queued spawn {id}: {outcome:?} was not written");
    }
}

async fn tell(host: &Host, q: &Queued, text: String) {
    let to = if is_agent_id(&q.by) {
        q.by.clone()
    } else {
        COORDINATOR.into()
    };
    host.publish(host.presence(Known::MsgSent(MsgSent {
        to,
        kind: "SPAWN-FAILED".into(),
        reference: q.request.target.clone(),
        text,
        closes: Vec::new(),
    })))
    .await;
}

/// One pass: expire what waited too long, then retry the rest oldest first and start at most
/// one, so the next sees the load that one adds.
pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    let now = Utc::now();
    if seen.last.is_some_and(|t| now - t < EVERY) {
        return;
    }
    seen.last = Some(now);
    let mut started = false;
    for step in due(s, &host.cfg.host, now) {
        match step {
            Step::Expire(id) => {
                let q = &s.queued[&id];
                let text = format!(
                    "spawn of {} queued {} min ago still cannot start: {}; dropped from the queue — spawn it again when the host has room",
                    q.request.target,
                    (now - q.since).num_minutes(),
                    q.request.reason
                );
                tell(host, q, text.clone()).await;
                unqueue(host, &id, Unqueued::Expired, text).await;
            }
            Step::Try(_) if started => {}
            Step::Try(id) => {
                let q = &s.queued[&id];
                let exe = match std::env::current_exe() {
                    Ok(x) => x,
                    Err(e) => {
                        eprintln!("agent-fleet host: queued spawn: no own binary: {e}");
                        return;
                    }
                };
                let mut c = tokio::process::Command::new(exe);
                c.args(retry_args(q)).current_dir(&q.request.dir);
                match crate::kill::limited(c, Wait::from_secs(60)).await {
                    Ok(o) if o.status.success() => {
                        started = true;
                        let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
                        eprintln!(
                            "agent-fleet host: queued spawn {} started",
                            q.request.target
                        );
                        unqueue(host, &id, Unqueued::Started, out).await;
                    }
                    Ok(o) if o.status.code() == Some(EXIT_OVER_LIMITS) => {}
                    other => {
                        let why = match other {
                            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
                            Err(e) => format!("{e:#}"),
                        };
                        let text = format!("queued spawn of {} failed: {why}", q.request.target);
                        tell(host, q, text.clone()).await;
                        unqueue(host, &id, Unqueued::Failed, text).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::SpawnQueued;

    fn queued(host: &str, by: &str, mins_ago: i64, now: DateTime<Utc>) -> Queued {
        Queued {
            request: SpawnQueued {
                target: "o/r#1".into(),
                args: vec!["o/r#1".into(), "--scope".into(), "docs only".into()],
                host: host.into(),
                dir: "/w".into(),
                reason: "load".into(),
            },
            by: by.into(),
            project: "r".into(),
            since: now - Duration::minutes(mins_ago),
        }
    }

    #[test]
    fn a_host_retries_its_own_queue_oldest_first_and_expires_what_waited_too_long() {
        let now = Utc::now();
        let mut s = State::default();
        s.queued
            .insert("b".into(), queued("box", "agent:box/s/l", 10, now));
        s.queued
            .insert("a".into(), queued("box", "agent:box/s/l", 5, now));
        s.queued
            .insert("c".into(), queued("box", "agent:box/s/l", 121, now));
        s.queued
            .insert("x".into(), queued("other", "agent:box/s/l", 200, now));
        assert_eq!(
            due(&s, "box", now),
            [
                Step::Expire("c".into()),
                Step::Try("b".into()),
                Step::Try("a".into())
            ]
        );
        assert_eq!(place(&s, "a"), Some(3));
        assert_eq!(place(&s, "x"), Some(1));
        assert_eq!(place(&s, "gone"), None);
    }

    #[test]
    fn a_queued_spawn_keeps_its_arguments_but_not_the_ones_the_retry_sets() {
        let raw = [
            "o/r#1",
            "--as",
            "agent:h/s/l",
            "--no-wait",
            "--scope",
            "docs",
            "--as=x",
            "--no-queue",
        ];
        assert_eq!(
            kept_args(raw.map(String::from)),
            ["o/r#1", "--scope", "docs"].map(String::from)
        );
    }

    #[test]
    fn the_retry_is_the_same_spawn_written_as_its_requester_and_never_queued_again() {
        let q = queued("box", "agent:box/s/l", 1, Utc::now());
        assert_eq!(
            retry_args(&q),
            [
                "--as",
                "agent:box/s/l",
                "spawn",
                "o/r#1",
                "--scope",
                "docs only",
                "--no-queue",
                "--no-wait"
            ]
        );
    }
}
