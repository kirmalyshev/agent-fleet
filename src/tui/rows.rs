//! The Agents and Tasks tabs.

use super::*;
use crate::state::TaskWaitKind;

/// Blocked first, then stuck, working and idle; by name within each.
pub(super) fn agents_in_order(s: &State) -> Vec<(&String, &crate::state::Agent)> {
    let mut v: Vec<_> = s.agents.iter().collect();
    v.sort_by_key(|(id, a)| match a.state {
        AgentState::Blocked => 0,
        _ if s.episodes.contains_key(*id) => 1,
        AgentState::Working => 2,
        AgentState::Idle | AgentState::Done => 3,
        AgentState::Unknown => 4,
    });
    v
}

/// Where a task stands: `None` for one that is done or cancelled.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stands {
    Blocked,
    Failed,
    InWork,
    NotStarted,
}

fn stands(s: &State, id: &str, t: &crate::state::Task) -> Option<Stands> {
    if t.state() == TaskState::Failed {
        return Some(Stands::Failed);
    }
    if t.state().is_terminal() {
        return None;
    }
    let held = s.blockers.values().any(|b| b.task.as_deref() == Some(id));
    let waits =
        (t.blocked_by.iter().filter_map(|on| s.tasks.get(on))).any(|on| !on.state().is_terminal());
    Some(match t.state() {
        TaskState::InputRequired => Stands::Blocked,
        _ if held || waits => Stands::Blocked,
        TaskState::Working => Stands::InWork,
        _ => Stands::NotStarted,
    })
}

/// The tasks that have not ended: blocked, in work, not started; by name within each. Of the goal
/// `of` alone its failed ones too, which its numbers count as blocked.
pub(super) fn tasks_of<'a>(
    app: &'a App,
    of: Option<&str>,
) -> Vec<(&'a String, &'a crate::state::Task)> {
    let s = &app.state;
    let mut v: Vec<_> = (s.tasks.iter())
        .filter(|(_, t)| of.is_none() || s.goal_of(t) == of)
        .filter_map(|(id, t)| Some((stands(s, id, t)?, id, t)))
        .filter(|(stands, ..)| of.is_some() || *stands != Stands::Failed)
        .collect();
    v.sort_by_key(|(stands, id, _)| (*stands, *id));
    v.into_iter().map(|(_, id, t)| (id, t)).collect()
}

/// The rows of the Tasks tab.
pub(super) fn tasks_shown(app: &App) -> Vec<(&String, &crate::state::Task)> {
    tasks_of(app, app.of.as_deref())
}

/// From this width on a table shows its further columns.
pub(super) const WIDE: u16 = 120;

/// The room of the last column beside `columns`, the space between them and the row's mark.
pub(super) fn left_of(width: u16, columns: &[u16]) -> usize {
    let taken = columns.iter().map(|c| c + 1).sum::<u16>() + 2;
    width.saturating_sub(taken) as usize
}

/// What an agent that does not work is held up by: its tasks, its open questions, the wait it
/// declared; and at its program's own question, where to answer that.
fn held_up(s: &State, id: &str, a: &crate::state::Agent, now: DateTime<Utc>) -> Vec<Line<'static>> {
    let mut l = Vec::new();
    if a.state == AgentState::Blocked {
        l.push("Its program asks something: p goes to its pane.".to_string());
    }
    if a.state != AgentState::Working {
        let own = (s.tasks.iter())
            .filter(|(_, t)| t.owner() == Some(id) && !t.state().is_terminal())
            .filter_map(|(task, t)| Some(format!("Blocked: {}", s.why_blocked(task, t)?)));
        l.extend(own);
        let asked = (s.asks.values().filter_map(|q| q.open())).filter(|q| q.by == id);
        l.extend(asked.map(|q| format!("Waits for an answer: {}", q.question)));
        l.extend(s.wait_of(id).map(|b| format!("Waits for: {}", b.what)));
        l.extend(
            s.kept(id, now)
                .map(|(_, b)| format!("Kept at rest until {}: {}", b.rests_until(), b.what)),
        );
    }
    l.iter().map(|t| Line::styled(flat(t), waits())).collect()
}

pub(super) fn agents(app: &App, now: DateTime<Utc>, width: u16) -> View<'_> {
    let s = &app.state;
    let wide = width >= WIDE;
    let columns: &[u16] = match wide {
        true => &[24, 18, 5, 9, 14, 22],
        false => &[24, 18, 5],
    };
    let room = left_of(width, columns);
    let owned = |id: &str| {
        (s.tasks.iter())
            .find(|(_, t)| t.owner() == Some(id) && !t.state().is_terminal())
            .map(|(k, t)| format!("{} {}", short(k), t.title))
            .unwrap_or_default()
    };
    let all = agents_in_order(s);
    let rows = (all.iter())
        .map(|(id, a)| {
            let state = match s.episodes.get(*id) {
                Some(st) => format!("{}, {}", state_name(a.state), st.cause.kind().name()),
                None => state_name(a.state),
            };
            let mut cells = vec![
                Cell::from(cut(short(id), 24)),
                Cell::from(cut(&state, 18)).style(agent_style(a.state)),
                Cell::from(age(now, a.since)),
            ];
            if wide {
                let wt = worktree_of(s, a).and_then(|(_, w)| w.state.branch.clone());
                let role = s
                    .roles
                    .get(*id)
                    .map(|r| r.level.short())
                    .unwrap_or_default();
                cells.extend([
                    Cell::from(role),
                    Cell::from(cut(&a.host, 14)),
                    Cell::from(cut(&wt.unwrap_or_default(), 22)),
                ]);
            }
            cells.push(Cell::from(cut(&owned(id), room)));
            Row::new(cells)
        })
        .collect();
    let about = match all.get(app.at()).copied() {
        None => vec![],
        Some((id, a)) => {
            let mut said = format!("  {} for {}", state_name(a.state), ago(now, a.since));
            if let Some(pane) = &a.pane {
                said += &format!(" · pane {pane}");
            }
            if a.kind.is_some() || s.profile_of(id).is_some() {
                let runs = crate::ui::kind_profile(s, id, a.kind.as_deref());
                said += &format!(" · {runs}");
            }
            let mut l = vec![Line::from(vec![
                Span::styled(id.clone(), Style::new().bold()),
                Span::raw(said),
            ])];
            l.extend(held_up(s, id, a, now));
            if let Some(st) = s.episodes.get(id) {
                l.push(Line::raw(format!(
                    "stuck: {} — {}",
                    st.cause.kind().name(),
                    st.detail
                )));
            }
            if let Some(sp) = s.spawn_of(id) {
                l.push(Line::raw(format!("spawn: {}", sp.request.why)));
            }
            if let Some(u) = &a.usage {
                let cost = match (u.procs, u.rss_kb, u.cpu_pct) {
                    (Some(p), Some(r), Some(c)) => format!("{p} processes, {}, {c}% CPU · ", mb(r)),
                    _ => String::new(),
                };
                l.push(Line::raw(format!(
                    "{cost}in {} (sampled {} ago)",
                    u.cwd.as_deref().map(home).unwrap_or_default(),
                    ago(now, u.ts)
                )));
            }
            l.extend(crate::ui::role_lines(s, id, now).into_iter().map(Line::raw));
            l.extend(finding_lines(app, id));
            l
        }
    };
    (
        match wide {
            true => vec!["AGENT", "STATE", "FOR", "ROLE", "HOST", "BRANCH", "TASK"],
            false => vec!["AGENT", "STATE", "FOR", "TASK"],
        },
        (columns.iter().copied().map(Constraint::Length))
            .chain([Constraint::Min(16)])
            .collect(),
        rows,
        about,
    )
}

/// The group of sessions outside the fleet (`ui::outside`), in at most `height` lines, the
/// ones that do not fit counted; empty when there are none, or no room for one row.
pub(super) fn outside_group(
    s: &State,
    now: DateTime<Utc>,
    width: u16,
    height: u16,
) -> Vec<Line<'static>> {
    let all = crate::ui::outside(s);
    let mut lines = vec![
        Line::raw(""),
        Line::styled(crate::ui::OUTSIDE_TITLE, Style::new().bold()),
    ];
    // The note on one line where it fits, else broken after its first clause.
    let note = crate::ui::OUTSIDE_NOTE;
    let parts = match note.split_once("; ") {
        Some((a, b)) if cells_of(note) > width as usize => vec![format!("{a};"), b.to_string()],
        _ => vec![note.to_string()],
    };
    lines.extend(parts.into_iter().map(|p| Line::styled(p, dim())));
    let room = (height as usize).saturating_sub(lines.len());
    if all.is_empty() || room == 0 {
        return Vec::new();
    }
    let shown = if all.len() <= room {
        all.len()
    } else {
        room - 1
    };
    lines.extend(all.iter().take(shown).map(|u| {
        Line::raw(format!(
            "  {} {} {:>7}  {}",
            pad(&u.program, 8),
            pad(&u.host, 16),
            ago(now, u.running_since()),
            u.cwd.as_deref().map(home).unwrap_or_else(|| "?".into())
        ))
    }));
    if shown < all.len() {
        lines.push(Line::styled(
            format!("  and {} more: agent-fleet ps", all.len() - shown),
            dim(),
        ));
    }
    lines
}

pub(super) fn tasks(app: &App, now: DateTime<Utc>, width: u16) -> View<'_> {
    let s = &app.state;
    let all = tasks_shown(app);
    // The short name says enough of the project where the room is small.
    let name = if width >= WIDE { 34 } else { 20 };
    let columns = [name as u16, 11, 5, 16];
    let room = left_of(width, &columns);
    let rows = (all.iter())
        .map(|(id, t)| {
            let wait = (s.task_wait(id, t)).filter(|w| w.holds).map(|w| w.kind);
            let (word, style) = match stands(s, id, t) {
                Some(Stands::Blocked | Stands::InWork) if wait.is_some() => {
                    let word = match wait {
                        Some(TaskWaitKind::Operator) => "Operator",
                        Some(TaskWaitKind::Outside) => "Outside",
                        Some(TaskWaitKind::Inside) => "On fleet",
                        _ => "Waits",
                    };
                    (word, waits())
                }
                Some(Stands::Blocked) => ("Blocked", waits()),
                Some(Stands::Failed) => ("Failed", waits()),
                Some(Stands::InWork) => ("In work", Style::new().fg(Color::Green)),
                _ => ("Not started", dim()),
            };
            Row::new(vec![
                Cell::from(cut(id.trim_start_matches("task:"), name)),
                Cell::from(word).style(style),
                Cell::from(age(now, t.since)),
                Cell::from(cut(t.owner_or_finisher().map_or("-", short), 16)),
                Cell::from(cut(&t.title, room)),
            ])
        })
        .collect();
    let about = all.get(app.at()).map_or(vec![], |(id, t)| {
        let id = *id;
        let mut l = vec![Line::from(vec![
            Span::styled(id.clone(), Style::new().bold()),
            Span::raw(format!("  {}", t.title)),
        ])];
        l.extend(t.url.clone().map(Line::raw));
        l.extend((s.task_wait(id, t)).map(|w| Line::styled(flat(&w.short(now)), waits())));
        for b in s
            .blockers
            .values()
            .filter(|b| b.task.as_deref() == Some(id))
        {
            l.push(Line::styled(
                match &b.owner {
                    Some(owner) => format!("blocked: {} (owner {owner})", b.what),
                    None => format!("blocked: {}", b.what),
                },
                waits(),
            ));
        }
        if !t.blocked_by.is_empty() {
            let on: Vec<&str> = t.blocked_by.iter().map(String::as_str).collect();
            l.push(Line::raw(format!("waits for {}", on.join(", "))));
        }
        l
    });
    (
        vec!["TASK", "STATE", "FOR", "OWNER", "TITLE"],
        (columns.into_iter().map(Constraint::Length))
            .chain([Constraint::Min(20)])
            .collect(),
        rows,
        about,
    )
}
