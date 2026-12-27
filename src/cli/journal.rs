//! The journal and a task's due time (#2656): `journal`, `task due`, `task add --due`.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};

use crate::client::{Refused, Sent};
use crate::event::{JournalNoted, TaskDue};
use crate::*;

/// The due time `text` says: RFC 3339 with its zone, the seconds left out if wanted, and ahead
/// of `now`. A past one is a typo, or would ring at once.
pub(crate) fn due_at(text: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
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
        bail!("{text} is past: a due time lies ahead");
    }
    Ok(at)
}

/// Whether the hub refused `what` because it is from before `what` was read.
fn older(err: &anyhow::Error, what: &str) -> bool {
    err.downcast_ref::<Refused>().is_some_and(|r| {
        r.status == reqwest::StatusCode::NOT_FOUND
            || r.message.contains(&format!("unknown variant `{what}`"))
    })
}

const OLDER: &str = "this hub is older than the command";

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
        Err(err) if older(&err, "task.due") => bail!("{OLDER}: nothing written"),
        other => other?,
    }
    match due {
        Some(at) => println!("{id} is due {}", at.format("%Y-%m-%dT%H:%MZ")),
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

pub(crate) async fn journal(ctx: &Ctx) -> Result<()> {
    let Cmd::Journal {
        line,
        task,
        goal,
        day,
        by,
        n,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let task = task.as_deref().map(|t| ctx.task_id(t));
    let goal = goal.as_deref().map(cli::goals::goal_id);
    let Some(line) = line else {
        let by = match by {
            Some(by) if !by.starts_with("agent:") => Some(ctx.resolve_agent(by).await?),
            by => by.clone(),
        };
        let day = day.map(|d| d.to_string());
        let n = n.map(|n| n.to_string());
        let mut which: Vec<(&str, &str)> = Vec::new();
        which.extend(day.as_deref().map(|d| ("day", d)));
        which.extend(by.as_deref().map(|a| ("author", a)));
        which.extend(task.as_deref().map(|t| ("task", t)));
        which.extend(goal.as_deref().map(|g| ("goal", g)));
        which.extend(n.as_deref().map(|n| ("n", n)));
        let (lines, more) = match ctx.client()?.journal(&which).await {
            Err(err) if older(&err, "journal.noted") => bail!("{OLDER}: it has no journal to read"),
            other => other?,
        };
        for e in &lines {
            println!("{}", read_line(e));
        }
        if more {
            println!("more, older: narrow with --day, --by, --task or --goal");
        }
        return Ok(());
    };
    // Neither is checked against what there is: said back, so that a typo is seen.
    let on = on(task.as_deref(), goal.as_deref());
    let me = ctx.me().await?;
    let project = match &task {
        Some(t) => ctx.project_of(t),
        None => ctx.cli.project.clone(),
    };
    let body = Known::JournalNoted(JournalNoted {
        text: line.clone(),
        goal,
    });
    let mut e = Envelope::new(me, project, body);
    if let Some(t) = &task {
        e = e.task(t);
    }
    match ctx.client()?.write(&e).await {
        Err(err) if older(&err, "journal.noted") => bail!("{OLDER}: nothing written"),
        Err(err) => return Err(err),
        Ok(Sent::Accepted { .. }) => println!("written {}{on}", e.id),
        Ok(Sent::Spooled(why)) => println!(
            "queued {}{on} ({why}): not written yet, it goes with the next write; a hub older than \
             the command then puts it in the rejected file",
            e.id
        ),
    }
    Ok(())
}

/// What a written line is about, as the command says it.
fn on(task: Option<&str>, goal: Option<&str>) -> String {
    let said: Vec<&str> = [task, goal].into_iter().flatten().collect();
    match said.is_empty() {
        true => String::new(),
        false => format!(" on {}", said.join(" ")),
    }
}

/// One line as `journal` prints it.
fn read_line(e: &crate::event::Event) -> String {
    let (text, goal) = match &e.body {
        crate::event::Body::Known(Known::JournalNoted(j)) => (j.text.as_str(), j.goal.as_deref()),
        _ => ("", None),
    };
    let about: String = [e.task.as_deref(), goal]
        .into_iter()
        .flatten()
        .map(|x| format!(" {x}"))
        .collect();
    format!(
        "{} {}{about}: {}",
        e.ts.format("%Y-%m-%d %H:%MZ"),
        e.actor.id,
        ui::visible(text).replace('\n', " ")
    )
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

    #[test]
    fn a_written_line_says_what_it_is_about() {
        assert_eq!(on(None, None), "");
        let both = on(Some("task:p/1"), Some("goal:x"));
        assert_eq!(both, " on task:p/1 goal:x");
    }

    #[test]
    fn a_hub_from_before_the_events_is_told_apart() {
        let refused = |status: u16, message: &str| {
            anyhow::Error::from(Refused {
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                message: message.into(),
            })
        };
        let unknown = "unknown variant `journal.noted`, expected one of `agent.up`";
        assert!(older(&refused(400, unknown), "journal.noted"));
        assert!(older(&refused(404, ""), "journal.noted"));
        assert!(!older(
            &refused(400, "`text` is 1 to 1000"),
            "journal.noted"
        ));
        assert!(!older(&anyhow!("unreachable"), "journal.noted"));
    }
}
