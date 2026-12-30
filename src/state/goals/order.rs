//! The order of the goals, one for the whole hub, and of each goal's tasks (#2576). The state
//! holds what somebody placed; everything else stands after it, goals oldest first and tasks the
//! newest first.

use std::cmp::Reverse;

use super::*;

/// One placed goal or task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Place {
    pub id: String,
    /// The person put it there: only the person moves it, or anything past it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub person: bool,
}

/// `order` with `id` put before `before`, or last of the placed. `all` is everything that can be
/// placed there, as it stands with nobody placing it. `Err`: why the move is not made.
fn moved(
    order: &[Place],
    all: &[&str],
    id: &str,
    before: Option<&str>,
    person: bool,
) -> Result<Vec<Place>, String> {
    if !all.contains(&id) {
        return Err(format!("{id} has no place in this order"));
    }
    if !person && order.iter().any(|p| p.id == id && p.person) {
        return Err(format!("{id}: the person placed it; ask them"));
    }
    let mut out: Vec<Place> = order.iter().filter(|p| p.id != id).cloned().collect();
    let mut at = out.len();
    if let Some(b) = before {
        if b == id || !all.contains(&b) {
            return Err(format!(
                "{id} cannot stand before {b}: it is not another one of this order"
            ));
        }
        if !out.iter().any(|p| p.id == b) {
            // Nobody placed `b`: it and those that stand before it get the place they have.
            let upto = all.iter().position(|x| *x == b).unwrap_or(0);
            for x in &all[..=upto] {
                if *x != id && !out.iter().any(|p| p.id == *x) {
                    out.push(Place {
                        id: x.to_string(),
                        person: false,
                    });
                }
            }
        }
        at = out.iter().position(|p| p.id == b).unwrap_or(out.len());
    }
    out.insert(
        at,
        Place {
            id: id.to_string(),
            person,
        },
    );
    if !person && let Some((mark, carried)) = crossed(order, &out, all) {
        return Err(format!(
            "{mark}: the person placed it; ask them (the move would carry {carried} past it)"
        ));
    }
    Ok(out)
}

/// The order as it reads: the placed ones, then the rest of `all` as it stands.
fn standing<'a>(order: &'a [Place], all: &[&'a str]) -> Vec<&'a str> {
    let placed = |x: &&str| order.iter().any(|p| p.id == *x);
    let rest = all.iter().copied().filter(|x| !placed(x));
    order.iter().map(|p| p.id.as_str()).chain(rest).collect()
}

/// The first one the person placed that something is on the other side of in `new`, and that
/// something.
fn crossed(old: &[Place], new: &[Place], all: &[&str]) -> Option<(String, String)> {
    let (was, is) = (standing(old, all), standing(new, all));
    old.iter().filter(|p| p.person).find_map(|p| {
        let above = |order: &[&str]| order.iter().position(|x| *x == p.id).unwrap_or(0);
        let (before, after) = (&was[..above(&was)], &is[..above(&is)]);
        let carried = (after.iter().find(|x| !before.contains(x)))
            .or_else(|| before.iter().find(|x| !after.contains(x)))?;
        Some((p.id.clone(), carried.to_string()))
    })
}

/// A move the fold takes: the new order, and the goal whose tasks it orders (none: the goals').
struct Move {
    goal: Option<String>,
    order: Vec<Place>,
}

/// Whether `task` is one of `goal`'s that is not finished.
fn open_task_of(task: &Task, goal: &str) -> bool {
    !task.state().is_terminal() && task.goal.as_ref().is_some_and(|g| g.goal == goal)
}

impl State {
    /// The goals that have a place in the order (not proposed, not ended), oldest first.
    fn goals_to_order(&self) -> Vec<&str> {
        let mut all: Vec<(DateTime<Utc>, &str)> = (self.goals.iter())
            .filter(|(_, g)| g.phase != GoalPhase::Proposed && !g.phase.ended())
            .map(|(id, g)| (g.made, id.as_str()))
            .collect();
        all.sort();
        all.into_iter().map(|(_, id)| id).collect()
    }

    /// The open tasks of `goal`, the one that moved last first.
    fn tasks_to_order(&self, goal: &str) -> Vec<&str> {
        let mut all: Vec<(Reverse<DateTime<Utc>>, &str)> = (self.tasks.iter())
            .filter(|(_, t)| open_task_of(t, goal))
            .map(|(id, t)| {
                let at = t.released_at().map_or(t.since, |at| at.max(t.since));
                (Reverse(at), id.as_str())
            })
            .collect();
        all.sort();
        all.into_iter().map(|(_, id)| id).collect()
    }

    /// The goals as they stand in the order, and the open tasks of each as they stand in it.
    pub(crate) fn in_order(&self) -> Vec<(&str, Vec<&str>)> {
        standing(&self.goal_order, &self.goals_to_order())
            .into_iter()
            .filter_map(|id| {
                let g = self.goals.get(id)?;
                Some((id, standing(&g.order, &self.tasks_to_order(id))))
            })
            .collect()
    }

    /// What `k` does to an order; `None` for any other event.
    fn order_move(
        &self,
        actor: &Actor,
        task: Option<&str>,
        k: &Known,
    ) -> Option<Result<Move, String>> {
        let (id, before) = match k {
            Known::GoalOrdered(d) => (Some(d.goal.as_str()), d.before.as_deref()),
            Known::TaskOrdered(d) => (task, d.before.as_deref()),
            _ => return None,
        };
        let by = self.goal_by(actor, None);
        if !by.person && !by.root {
            return Some(Err(
                "only the coordinator or the person sets the order".into()
            ));
        }
        let Some(id) = id else {
            return Some(Err("task.ordered names its task".into()));
        };
        let (goal, order, all) = if matches!(k, Known::GoalOrdered(_)) {
            (None, &self.goal_order, self.goals_to_order())
        } else {
            let on = self.tasks.get(id).and_then(|t| t.goal.as_ref());
            let Some((goal, g)) = on.and_then(|on| self.goals.get_key_value(&on.goal)) else {
                return Some(Err(format!("{id} is under no goal")));
            };
            (Some(goal.clone()), &g.order, self.tasks_to_order(goal))
        };
        Some(moved(order, &all, id, before, by.person).map(|order| Move { goal, order }))
    }

    /// Why the hub refuses a `goal.ordered`, a `task.ordered` or a `project.ordered`; the fold leaves the order as it
    /// is for the same ones.
    pub(crate) fn refuses_order(&self, e: &Event) -> Option<String> {
        let Body::Known(k) = &e.body else {
            return None;
        };
        if let Known::ProjectOrdered(d) = k {
            return self.refuses_project_order(crate::writers::WRITERS_ON, &e.actor, d);
        }
        self.order_move(&e.actor, e.task.as_deref(), k)?.err()
    }

    /// With the release's switch off (`on`) every `project.ordered` is taken, as before: the
    /// fold leaves the order as it is for one that does not move.
    pub(crate) fn refuses_project_order(
        &self,
        on: bool,
        actor: &Actor,
        d: &crate::event::ProjectOrdered,
    ) -> Option<String> {
        on.then(|| self.project_move(actor, d).err()).flatten()
    }

    /// The projects in the order they stand: the placed ones, then the rest of `page`.
    pub(crate) fn projects_standing(&self, page: &[String]) -> Vec<String> {
        let all: Vec<&str> = page.iter().map(String::as_str).collect();
        let standing = standing(&self.project_order, &all);
        standing.into_iter().map(str::to_string).collect()
    }

    /// The projects to put last of the placed, one after the other, so that they stand as
    /// `wanted`. Every one is placed then, but for one at the very end: the queue gives all
    /// that nobody placed the same place (`priority::places`), and the page's own order of them
    /// moves with the work. `wanted` names what [`State::projects_standing`] does, each once.
    pub(crate) fn project_moves<'a>(&self, wanted: &'a [String]) -> &'a [String] {
        let placed = |x: &String| self.project_order.iter().any(|p| p.id == *x);
        let kept = (self.project_order.iter().zip(wanted))
            .take_while(|(p, w)| p.id == **w)
            .count();
        let end = wanted.len() - usize::from(wanted.last().is_some_and(|w| !placed(w)));
        wanted.get(kept..end).unwrap_or_default()
    }

    /// The order of the projects with `d` done. The state has no list of them, so what can be
    /// placed is what is placed and the two named here.
    pub(crate) fn project_move(
        &self,
        actor: &Actor,
        d: &crate::event::ProjectOrdered,
    ) -> Result<Vec<Place>, String> {
        let by = self.goal_by(actor, None);
        if !(by.person || by.root) {
            return Err("only the coordinator sets the order of projects".into());
        }
        let mut all: Vec<&str> = self.project_order.iter().map(|p| p.id.as_str()).collect();
        for named in [d.before.as_deref(), Some(d.project.as_str())]
            .into_iter()
            .flatten()
        {
            if !all.contains(&named) {
                all.push(named);
            }
        }
        moved(
            &self.project_order,
            &all,
            &d.project,
            d.before.as_deref(),
            by.person,
        )
    }

    pub(super) fn order_project(&mut self, e: &Event, d: &crate::event::ProjectOrdered) {
        if let Ok(order) = self.project_move(&e.actor, d) {
            self.project_order = order;
        }
    }

    pub(super) fn set_order(&mut self, e: &Event, k: &Known) {
        let Some(Ok(m)) = self.order_move(&e.actor, e.task.as_deref(), k) else {
            return;
        };
        match m.goal {
            None => self.goal_order = m.order,
            Some(goal) => {
                if let Some(g) = self.goals.get_mut(&goal) {
                    g.order = m.order;
                }
            }
        }
    }

    /// Takes out of the orders what left them: an ended goal, and a task that finished or left
    /// its goal. Run after every event, as a task finishes on events that do not name it.
    pub(crate) fn tidy_orders(&mut self) {
        let goals = &self.goals;
        self.goal_order
            .retain(|p| goals.get(&p.id).is_some_and(|g| !g.phase.ended()));
        let tasks = &self.tasks;
        for (goal, g) in &mut self.goals {
            let ended = g.phase.ended();
            g.order
                .retain(|p| !ended && tasks.get(&p.id).is_some_and(|t| open_task_of(t, goal)));
        }
    }
}
