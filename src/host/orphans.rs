//! The host's pass that gives back the work of an owner that is gone for good (#2576): its
//! `working` task goes back to `submitted`, for somebody to claim. Only the host of the root
//! coordinator does it. A task released by hand does not wait for this: the command that releases
//! it puts it back.

use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, SecondsFormat, Utc};

use super::Host;
use crate::event::{Envelope, Known, TaskState, TaskStateChanged};
use crate::state::State;

const PASS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Default)]
pub struct Seen {
    at: Option<Instant>,
}

/// One task to give back.
#[derive(Debug, PartialEq)]
struct Back {
    task: String,
    project: String,
    attempt: Option<String>,
    reason: String,
}

/// The `working` tasks nobody owns whose last owner is gone for good, with no spawn (a handoff
/// is one) open under its name.
fn due(s: &State, now: DateTime<Utc>) -> Vec<Back> {
    s.tasks
        .iter()
        .filter(|(_, t)| t.state() == TaskState::Working && t.owner().is_none())
        .filter_map(|(id, t)| {
            let owner = t.owner_or_last_owner()?;
            if !s.gone_for_good(owner, now) || crate::cache::respawning(s, owner) {
                return None;
            }
            let how = if s.retire_removed(owner) {
                "retired".to_string()
            } else if let Some(at) = s.agents.away_since(owner) {
                format!(
                    "down since {}",
                    at.to_rfc3339_opts(SecondsFormat::Secs, true)
                )
            } else {
                "gone".to_string()
            };
            Some(Back {
                task: id.clone(),
                project: t.project.clone(),
                attempt: t.attempt().map(str::to_string),
                reason: format!("owner {owner} {how}"),
            })
        })
        .collect()
}

pub(crate) async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    if seen.at.is_some_and(|at| at.elapsed() < PASS_EVERY) {
        return;
    }
    seen.at = Some(Instant::now());
    let root_is_here = s
        .coordinator()
        .is_some_and(|r| s.agents.get(r).is_some_and(|a| a.host == host.cfg.host));
    if !root_is_here {
        return;
    }
    for back in due(s, Utc::now()) {
        let body = Known::TaskState(TaskStateChanged {
            state: TaskState::Submitted,
            reason: Some(back.reason.clone()),
        });
        let mut e = Envelope::new(host.actor(), back.project, body).task(back.task.clone());
        if let Some(re) = back.attempt {
            e = e.re(re);
        }
        if let Some(why) = s.refuses_task_event(&e.clone().into_event()) {
            eprintln!("agent-fleet host: {} stays ownerless ({why})", back.task);
        } else if host.publish(e).await {
            eprintln!(
                "agent-fleet host: {} is submitted again: {}",
                back.task, back.reason
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ROOT: &str = "agent:h/s/root";
    const LEAD: &str = "agent:h/s/lead";

    fn start() -> DateTime<Utc> {
        "2026-01-05T10:00:00Z".parse().unwrap()
    }

    fn put(
        s: &mut State,
        at: DateTime<Utc>,
        by: &str,
        kind: &str,
        task: Option<&str>,
        data: serde_json::Value,
    ) {
        let actor = by.split(':').next().unwrap();
        let mut e = json!({"id": crate::event::new_id(), "v": 1, "ts": at,
            "actor": {"kind": actor, "id": by}, "project": "r", "type": kind, "data": data});
        if let Some(task) = task {
            e["task"] = json!(task);
        }
        s.apply(&serde_json::from_value(e).unwrap());
    }

    /// An implementer under `LEAD` that owns `task:r/1`, which has a record.
    fn owned() -> (State, &'static str) {
        let (mut s, a) = (State::default(), "agent:h/s/a");
        for (agent, level, lead) in [
            (ROOT, "root-coordinator", None),
            (LEAD, "domain-lead", Some(ROOT)),
            (a, "implementer", Some(LEAD)),
        ] {
            let up = json!({"agent": agent, "host": "h", "state": "idle"});
            put(&mut s, start(), "host:h", "agent.up", None, up);
            let role = json!({"agent": agent, "level": level, "lead": lead});
            put(&mut s, start(), "host:h", "agent.role", None, role);
        }
        let task = json!({"title": "t", "url": "https://github.com/o/r/issues/1"});
        put(
            &mut s,
            start(),
            LEAD,
            "task.created",
            Some("task:r/1"),
            task,
        );
        let to = json!({"agent": a});
        put(&mut s, start(), LEAD, "task.assigned", Some("task:r/1"), to);
        (s, a)
    }

    #[test]
    fn only_the_work_of_an_owner_that_is_gone_for_good_is_due() {
        let (mut s, a) = owned();
        assert!(due(&s, start()).is_empty(), "it is owned");
        put(
            &mut s,
            start(),
            "host:h",
            "agent.down",
            None,
            json!({"agent": a}),
        );
        let soon = start() + chrono::Duration::hours(1);
        assert!(due(&s, soon).is_empty(), "down, and it may come back");
        // Presence forgets it a day after it went down.
        let later = start() + chrono::Duration::hours(25);
        let ping = json!({"agent": LEAD, "host": "h", "state": "idle"});
        put(&mut s, later, "host:h", "agent.up", None, ping);
        let back = due(&s, later);
        assert_eq!(back.len(), 1, "{back:?}");
        assert!(back[0].reason.starts_with("owner agent:h/s/a "), "{back:?}");
        assert!(back[0].attempt.is_some());
    }

    #[test]
    fn a_released_task_of_an_owner_that_is_up_is_not_due() {
        let (mut s, _) = owned();
        put(
            &mut s,
            start(),
            LEAD,
            "task.unassigned",
            Some("task:r/1"),
            json!({}),
        );
        assert!(due(&s, start() + chrono::Duration::hours(25)).is_empty());
    }
}
