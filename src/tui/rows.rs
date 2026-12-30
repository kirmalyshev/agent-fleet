//! The Agents and Tasks tabs.

use super::*;

pub(super) fn agents(app: &App, now: DateTime<Utc>) -> View<'_> {
    let s = &app.state;
    let owned = |id: &str| {
        s.tasks
            .iter()
            .find(|(_, t)| t.owner() == Some(id) && !t.state().is_terminal())
            .map(|(k, _)| short(k).to_string())
            .unwrap_or_default()
    };
    let rows = s
        .agents
        .iter()
        .map(|(id, a)| {
            let wt = worktree_of(s, a).map(|(_, w)| w.state.branch.clone().unwrap_or_default());
            let (cpu, mem) = a
                .usage
                .as_ref()
                .map_or((String::new(), String::new()), |u| {
                    (
                        u.cpu_pct.map(|c| format!("{c}%")).unwrap_or_default(),
                        u.rss_kb.map(mb).unwrap_or_default(),
                    )
                });
            let n = app.findings_for(id).len();
            let role = s.roles.get(id).map(|r| r.level.short()).unwrap_or_default();
            let stuck = s
                .episodes
                .get(id)
                .map(|st| format!("·{}", st.cause.kind().name()))
                .unwrap_or_default();
            Row::new(vec![
                Cell::from(short(id).to_string()),
                Cell::from(a.host.clone()),
                Cell::from(format!("{}{}", state_name(a.state), stuck)).fg(agent_color(a.state)),
                Cell::from(ago(now, a.since)),
                Cell::from(role),
                Cell::from(cpu),
                Cell::from(mem),
                Cell::from(owned(id)),
                Cell::from(wt.unwrap_or_default()),
                Cell::from(if n > 0 { format!("{n}") } else { String::new() }).fg(Color::Red),
            ])
        })
        .collect();
    let about = match s.agents.iter().nth(app.at()) {
        None => vec![],
        Some((id, a)) => {
            let mut l = vec![Line::from(vec![
                Span::styled(id.clone(), Style::new().bold()),
                Span::raw(format!(
                    "  {} for {} · pane {} · {}",
                    state_name(a.state),
                    ago(now, a.since),
                    a.pane.as_deref().unwrap_or("-"),
                    crate::ui::kind_profile(s, id, a.kind.as_deref())
                )),
            ])];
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
        vec![
            "AGENT", "HOST", "STATE", "FOR", "ROLE", "CPU", "MEM", "TASK", "BRANCH", "!",
        ],
        vec![
            Constraint::Length(18),
            Constraint::Length(12),
            Constraint::Length(8),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Length(5),
            Constraint::Length(6),
            Constraint::Length(14),
            Constraint::Min(16),
            Constraint::Length(2),
        ],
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
        Some((a, b)) if note.len() > width as usize => vec![format!("{a};"), b.to_string()],
        _ => vec![note.to_string()],
    };
    lines.extend(
        parts
            .into_iter()
            .map(|p| Line::styled(p, Style::new().fg(DIM))),
    );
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
            "  {:<8} {:<16} {:>7}  {}",
            u.program,
            u.host,
            ago(now, u.running_since()),
            u.cwd.as_deref().map(home).unwrap_or_else(|| "?".into())
        ))
    }));
    if shown < all.len() {
        lines.push(Line::styled(
            format!("  and {} more: agent-fleet ps", all.len() - shown),
            Style::new().fg(DIM),
        ));
    }
    lines
}

pub(super) fn tasks(app: &App, now: DateTime<Utc>) -> View<'_> {
    let s = &app.state;
    let rows = s
        .tasks
        .iter()
        .map(|(id, t)| {
            let color = match t.state() {
                TaskState::Working => Color::Green,
                TaskState::InputRequired => Color::Yellow,
                TaskState::Failed => Color::Red,
                _ => DIM,
            };
            let blockers = s
                .blockers
                .values()
                .filter(|b| b.task.as_deref() == Some(id))
                .count();
            Row::new(vec![
                Cell::from(id.trim_start_matches("task:").to_string()),
                Cell::from(state_name(t.state())).fg(color),
                Cell::from(ago(now, t.since)),
                Cell::from(t.owner_or_finisher().map(short).unwrap_or("-").to_string()),
                Cell::from(if blockers > 0 {
                    blockers.to_string()
                } else {
                    String::new()
                })
                .fg(Color::Red),
                Cell::from(t.title.clone()),
            ])
        })
        .collect();
    let about = s.tasks.iter().nth(app.at()).map_or(vec![], |(id, t)| {
        let mut l = vec![Line::from(vec![
            Span::styled(id.clone(), Style::new().bold()),
            Span::raw(format!(
                "  {} · {}",
                t.title,
                t.url.as_deref().unwrap_or("")
            )),
        ])];
        for b in s
            .blockers
            .values()
            .filter(|b| b.task.as_deref() == Some(id))
        {
            l.push(Line::styled(
                format!(
                    "blocked: {} (owner {})",
                    b.what,
                    b.owner.as_deref().unwrap_or("-")
                ),
                Style::new().fg(Color::Red),
            ));
        }
        if !t.blocked_by.is_empty() {
            let on: Vec<&str> = t.blocked_by.iter().map(String::as_str).collect();
            l.push(Line::raw(format!("waits for {}", on.join(", "))));
        }
        l
    });
    (
        vec!["TASK", "STATE", "FOR", "OWNER", "B", "TITLE"],
        vec![
            Constraint::Length(28),
            Constraint::Length(15),
            Constraint::Length(7),
            Constraint::Length(16),
            Constraint::Length(2),
            Constraint::Min(20),
        ],
        rows,
        about,
    )
}
