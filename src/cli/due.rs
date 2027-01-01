//! A task's due time (#2656): `task due`, `task add --due`, and the time `task done --rest` takes.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};

use crate::client::Refused;
use crate::event::TaskDue;
use crate::*;

/// The due time `text` says: RFC 3339 with its zone, the seconds left out if wanted, and ahead
/// of `now`. A past one is a typo, or would ring at once.
pub(crate) fn due_at(text: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    ahead(text, now, "a due time lies ahead")
}

/// `due_at` for a time of another use; `rule` says of it that it lies ahead.
pub(super) fn ahead(text: &str, now: DateTime<Utc>, rule: &str) -> Result<DateTime<Utc>> {
    let zoned = match text.strip_suffix(['Z', 'z']) {
        Some(local) => format!("{local}+00:00"),
        None => text.to_string(),
    };
    let at = DateTime::parse_from_rfc3339(&zoned)
        .or_else(|_| DateTime::parse_from_str(&zoned, "%Y-%m-%dT%H:%M%:z"))
        .map_err(|_| {
            anyhow!(
                "{text:?} is no time with its zone: write it as 2026-03-02T03:00Z or with +01:00"
            )
        })?
        .with_timezone(&Utc);
    if at <= now {
        bail!("{text} is past: {rule}");
    }
    Ok(at)
}

/// A due time as it is typed and read.
pub(crate) fn shown(at: DateTime<Utc>) -> impl std::fmt::Display {
    at.format("%Y-%m-%dT%H:%MZ")
}

/// Whether the hub refused `task.due` because it is from before it was read.
fn older(err: &anyhow::Error) -> bool {
    err.downcast_ref::<Refused>()
        .is_some_and(|r| r.message.contains("unknown variant `task.due`"))
}

/// Sets the due time of `task`, or with `None` ends it. Sent to the hub or not at all.
pub(crate) async fn set_due(ctx: &Ctx, task: &str, due: Option<DateTime<Utc>>) -> Result<()> {
    let state = ctx
        .client()?
        .state()
        .await
        .context("the hub did not answer: nothing written")?;
    let id = ctx.task_id(task);
    let id = state.renamed_to(&id).cloned().unwrap_or(id);
    let me = ctx.me().await?;
    let t = state
        .tasks
        .get(&id)
        .with_context(|| format!("no task {id}"))?;
    // Said first: a finished task has no owner left, who would read that they may not.
    if due.is_some() && t.state().is_terminal() {
        bail!("{id} is {:?}: a finished task rings nobody", t.state());
    }
    may_set_due(&state, &me, &id)?;
    let body = Known::TaskDue(TaskDue { due });
    let e = Envelope::new(me, ctx.project_of(&id), body).task(&id);
    match ctx.client()?.write_unspooled(&e).await {
        Err(err) if older(&err) => bail!("this hub is older than the command: nothing written"),
        other => other?,
    }
    match due {
        Some(at) => println!("{id} is due {}", shown(at)),
        None => println!("{id} has no due time"),
    }
    Ok(())
}

/// The fold takes a due time only from these, and would pass another's by in silence.
pub(crate) fn may_set_due(state: &State, me: &Actor, task: &str) -> Result<()> {
    if state
        .tasks
        .get(task)
        .is_some_and(|t| !state.may_set_goal(me, t))
    {
        bail!(
            "only {task}'s owner, who made it, a lead above either or the coordinator says when \
             it is due"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_due_time_has_a_zone_and_lies_ahead() {
        let now: DateTime<Utc> = "2026-03-01T00:00:00Z".parse().unwrap();
        let three: DateTime<Utc> = "2026-03-02T03:00:00Z".parse().unwrap();
        for said in [
            "2026-03-02T03:00Z",
            "2026-03-02T03:00:00z",
            "2026-03-02T04:00+01:00",
            "2026-03-02T04:00:00+01:00",
        ] {
            assert_eq!(due_at(said, now).unwrap(), three, "{said}");
        }
        for said in ["2026-03-02", "2026-03-02T03:00", "tomorrow"] {
            let why = due_at(said, now).unwrap_err().to_string();
            assert!(why.contains("zone"), "{why}");
        }
        for past in ["2026-02-28T03:00Z", "2026-03-01T00:00Z"] {
            assert!(due_at(past, now).unwrap_err().to_string().contains("past"));
        }
    }
}
