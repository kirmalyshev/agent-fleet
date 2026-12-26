//! `agent-fleet goal`, and `--goal` on `task add`, `spawn` and a `GO` (#2130).
//!
//! The fold drops a goal event its writer may not write, in silence. So each is folded on the
//! hub's state first, and written only if it changes what it is about.

use std::collections::BTreeSet;

use crate::*;

/// `x` or `goal:x`.
pub(crate) fn goal_id(name: &str) -> String {
    match name.strip_prefix("goal:") {
        Some(_) => name.into(),
        None => format!("goal:{name}"),
    }
}

/// Refuses a goal no task can hang on, before anything else is written.
pub(crate) fn open_goal(state: &State, goal: &str) -> Result<()> {
    match state.goals.get(goal) {
        Some(g) if !g.phase().ended() => Ok(()),
        Some(_) => bail!("{goal} is closed"),
        None => bail!("no {goal}"),
    }
}

/// The one goal of the writer's own open tasks: work an agent makes is for the same goal.
pub(crate) fn inherited(state: &State, me: &str) -> Option<String> {
    let mut goals = (state.tasks.values())
        .filter(|t| t.owner() == Some(me) && !t.state().is_terminal())
        .filter_map(|t| t.goal.as_ref())
        .map(|g| g.goal.as_str())
        .filter(|g| open_goal(state, g).is_ok())
        .collect::<BTreeSet<_>>()
        .into_iter();
    let goal = goals.next()?;
    goals.next().is_none().then(|| goal.to_string())
}

/// The event if the fold takes it, else why not.
fn taken(state: &State, e: &Envelope<Known>, goal: &str) -> Result<()> {
    let mut after = state.clone();
    after.apply(&e.clone().into_event());
    if state.goals.get(goal) != after.goals.get(goal) {
        return Ok(());
    }
    match state.goals.get(goal) {
        None => bail!(
            "{goal} was not created: a lead, the coordinator or the person writes a goal, and \
             only the coordinator a proposed one"
        ),
        Some(g) => bail!(
            "not taken: {goal} is at version {}, lead {}. Read the goal again; this may be for \
             its lead or a lead above it",
            g.words.version,
            g.answers().lead().unwrap_or("none")
        ),
    }
}

/// Hangs `task` on `goal`. `false`: it hung there already.
pub(crate) async fn hang(ctx: &Ctx, me: &Actor, task: &str, goal: &str) -> Result<bool> {
    let client = ctx.client()?;
    let state = client.state().await?;
    open_goal(&state, goal)?;
    let on = |s: &State| {
        let g = s.tasks.get(task).and_then(|t| t.goal.as_ref());
        g.map(|g| g.goal.clone())
    };
    if on(&state).as_deref() == Some(goal) {
        return Ok(false);
    }
    let body = Known::TaskGoalSet(TaskGoalSet {
        goal: Some(goal.into()),
    });
    let e = Envelope::new(me.clone(), ctx.project_of(task), body).task(task);
    let mut after = state;
    after.apply(&e.clone().into_event());
    if on(&after).as_deref() != Some(goal) {
        bail!(
            "{task} was not put under {goal}: its owner, who made it, a lead above either or \
             the coordinator does that"
        );
    }
    client.write_exclusive(&e).await?;
    println!("{task} is under {goal}");
    Ok(true)
}

pub(crate) async fn goal(ctx: &Ctx) -> Result<()> {
    let Cmd::Goal { cmd } = &ctx.cli.cmd else {
        unreachable!()
    };
    let me = ctx.me().await?;
    let client = ctx.client()?;
    let state = client.state().await.map_err(|err| {
        anyhow::anyhow!("hub unreachable ({err}); a goal is refused, not spooled")
    })?;
    let (goal, body) = match cmd {
        GoalCmd::Add {
            name,
            text,
            known,
            proposed,
        } => {
            let goal = goal_id(name);
            if state.goals.contains_key(&goal) {
                bail!("there is a {goal} already");
            }
            let created = GoalCreated {
                goal: goal.clone(),
                project: ctx.cli.project.clone(),
                text: text.clone(),
                known: known.clone(),
                proposed: *proposed,
            };
            (goal, Known::GoalCreated(created))
        }
        GoalCmd::Give { goal, agent } => {
            let goal = goal_id(goal);
            let given = GoalGiven {
                goal: goal.clone(),
                lead: ctx.resolve_agent(agent).await?,
            };
            (goal, Known::GoalGiven(given))
        }
        GoalCmd::Confirm { goal, version } => {
            let goal = goal_id(goal);
            let confirmed = GoalConfirmed {
                goal: goal.clone(),
                version: *version,
            };
            (goal, Known::GoalConfirmed(confirmed))
        }
        GoalCmd::Said { goal, text } => {
            let goal = goal_id(goal);
            let said = GoalSaid {
                goal: goal.clone(),
                text: text.clone(),
            };
            (goal, Known::GoalSaid(said))
        }
    };
    let project = (state.goals.get(&goal)).map_or(ctx.cli.project.clone(), |g| g.project.clone());
    let e = Envelope::new(me, project, body);
    taken(&state, &e, &goal)?;
    let ty = e.body.type_name();
    client.write_exclusive(&e).await?;
    println!("{ty} {goal}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(state: &mut State, actor: &str, body: Known, task: Option<&str>) {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: actor.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.task = task.map(str::to_string);
        state.apply(&e.into_event());
    }

    #[test]
    fn work_an_agent_makes_is_for_the_one_goal_of_its_own_tasks() {
        let mut s = State::default();
        let lead = "agent:h/s/lead";
        let role = Known::AgentRole(AgentRole {
            agent: lead.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        says(&mut s, lead, role, None);
        for (n, task) in ["task:p/1", "task:p/2"].into_iter().enumerate() {
            let goal = format!("goal:g{n}");
            let created = Known::GoalCreated(GoalCreated {
                goal: goal.clone(),
                project: "p".into(),
                text: "t".into(),
                known: None,
                proposed: false,
            });
            says(&mut s, lead, created, None);
            let new = Known::TaskCreated(TaskCreated {
                title: "t".into(),
                url: None,
            });
            says(&mut s, lead, new, Some(task));
            let assigned = Known::TaskAssigned(TaskAssigned {
                agent: lead.into(),
                lead: None,
                expect: None,
            });
            says(&mut s, lead, assigned, Some(task));
            assert_eq!(inherited(&s, lead), (n == 1).then(|| "goal:g0".to_string()));
            let hung = Known::TaskGoalSet(TaskGoalSet { goal: Some(goal) });
            says(&mut s, lead, hung, Some(task));
        }
        // Two goals: neither is taken for new work.
        assert_eq!(inherited(&s, lead), None);
    }

    #[test]
    fn a_goal_event_the_fold_drops_is_refused() {
        let s = State::default();
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/worker".into(),
        };
        let body = Known::GoalCreated(GoalCreated {
            goal: "goal:a".into(),
            project: "p".into(),
            text: "t".into(),
            known: None,
            proposed: false,
        });
        assert!(taken(&s, &Envelope::new(actor, "p", body), "goal:a").is_err());
        assert_eq!(goal_id("a"), goal_id("goal:a"));
    }
}
