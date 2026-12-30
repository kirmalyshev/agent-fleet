//! The lines above and below the tabs.

use super::*;

/// One instance in the strip `tui --all` draws under the title.
pub(super) struct Summary {
    pub(super) name: String,
    pub(super) text: String,
    pub(super) color: Color,
    /// `(host, path)` of each worktree its agents work in: no instance removes one another
    /// instance's agent works in.
    pub(super) busy: Vec<(String, String)>,
}

/// What the strip says of an instance: its counts, read off its hub or its replica, or that it has
/// no state at all.
pub(super) fn summary(
    name: String,
    got: &Result<(State, Option<String>)>,
    now: DateTime<Utc>,
) -> Summary {
    let (s, warn) = match got {
        Ok(v) => v,
        Err(_) => {
            return Summary {
                name,
                text: "no state".into(),
                color: Color::Red,
                busy: Vec::new(),
            };
        }
    };
    let working = (s.agents.values())
        .filter(|a| a.state == AgentState::Working)
        .count();
    let found = findings(s, now).len();
    let busy = (s.agents.values())
        .filter_map(|a| worktree_of(s, a))
        .map(|(_, w)| (w.state.host.clone(), w.state.path.clone()))
        .collect();
    let counts = format!(
        "{} agents, {working} working, {found} findings",
        s.agents.len()
    );
    match warn {
        Some(_) => Summary {
            name,
            text: format!("replica: {counts}"),
            color: Color::Yellow,
            busy,
        },
        None => Summary {
            name,
            text: counts,
            color: if found == 0 { Color::Green } else { DIM },
            busy,
        },
    }
}

/// Under `tui --all`, every instance with its counts or why it has none, the one on screen
/// reversed; as many lines as `width` needs, so none is cut off. Empty for one instance.
pub(super) fn strip(app: &App, width: usize) -> Vec<Line<'_>> {
    if !app.multi() {
        return Vec::new();
    }
    let mut lines = vec![Line::from(Span::styled("[ ] ", Style::new().fg(DIM)))];
    for (i, sum) in app.instances.iter().enumerate() {
        let style = if i == app.on {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::new().bold()
        };
        let entry = [
            Span::styled(format!(" {} ", sum.name), style),
            Span::styled(format!(" {}   ", sum.text), Style::new().fg(sum.color)),
        ];
        let w: usize = entry.iter().map(Span::width).sum();
        let last = lines.last_mut().expect("one line at least");
        if last.width() + w > width && last.width() > 4 {
            lines.push(Line::from(Span::raw("    ")));
        }
        lines.last_mut().expect("one line at least").extend(entry);
    }
    lines
}
