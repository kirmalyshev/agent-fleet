//! The lines above and below the tabs.

use super::*;

/// One instance in the strip `tui --all` draws under the title.
pub(super) struct Summary {
    pub(super) name: String,
    pub(super) text: String,
    pub(super) style: Style,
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
                style: waits(),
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
            style: waits(),
            busy,
        },
        None => Summary {
            name,
            text: counts,
            style: Style::new(),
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
    let mut lines = vec![Line::from(Span::styled("[ ] ", dim()))];
    for (i, sum) in app.instances.iter().enumerate() {
        let style = if i == app.on {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::new().bold()
        };
        let entry = [
            Span::styled(format!(" {} ", sum.name), style),
            Span::styled(format!(" {}   ", sum.text), sum.style),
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

/// "3 questions wait for you · 1 alarm only you can fix: see 5 Findings", a zero left out; the instance's name
/// before it under `tui --all`. `None`: there is nothing to say. Until a state was read it says so.
pub(super) fn headline(app: &App, instance: &str) -> Option<Line<'static>> {
    let mut said = Vec::new();
    if app.multi() {
        said.push(Span::styled(instance.to_string(), Style::new().bold()));
    }
    if app.known {
        let count = |n: usize, one: &str, more: &str, style: Style| match n {
            0 => None,
            1 => Some(Span::styled(format!("1 {one}"), style)),
            n => Some(Span::styled(format!("{n} {more}"), style)),
        };
        said.extend(count(
            waiting(&app.state),
            "question waits for you",
            "questions wait for you",
            Style::new().bold(),
        ));
        let at = (TABS.iter().position(|(t, _)| *t == Tab::Findings)).map_or(0, |at| at + 1);
        said.extend(count(
            app.found.iter().filter(|f| f.only_you()).count(),
            &format!("alarm only you can fix: see {at} Findings"),
            &format!("alarms only you can fix: see {at} Findings"),
            alarm(),
        ));
    } else {
        said.push(match app.warn {
            None => Span::raw("Reading the fleet …"),
            Some(_) => Span::styled("The fleet cannot be read.", waits()),
        });
    }
    let mut line = Line::default();
    for span in said {
        if !line.spans.is_empty() {
            line.push_span(" · ");
        }
        line.push_span(span);
    }
    (!line.spans.is_empty()).then_some(line)
}

pub(super) const NOTHING_WAITS: &str = "No question waits for you.";

/// The tabs with their numbers, the Inbox with how many wait; in as many lines as they need.
pub(super) fn tab_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    for (i, (tab, name)) in TABS.iter().enumerate() {
        let waits = match tab {
            Tab::Inbox => waiting(&app.state),
            _ => 0,
        };
        let count = if waits > 0 {
            format!(" {waits}")
        } else {
            String::new()
        };
        let style = if *tab == app.tab {
            Style::new().reversed().bold()
        } else {
            Style::new()
        };
        let entry = Span::styled(format!(" {} {name}{count} ", i + 1), style);
        if lines
            .last()
            .is_some_and(|l| l.width() + entry.width() > width)
        {
            lines.push(Line::default());
        }
        let last = lines.last_mut().expect("one line at least");
        last.extend([entry, Span::raw(" ")]);
    }
    lines
}

/// What an empty tab says: that nothing is there, or that nothing is known.
pub(super) fn nothing(app: &App) -> &'static str {
    match app.tab {
        _ if !app.known && app.warn.is_some() => "Not known: the fleet cannot be read.",
        _ if !app.known => "Reading …",
        Tab::Inbox => NOTHING_WAITS,
        Tab::Agents => "No agent is up.",
        Tab::Worktrees => "No worktree.",
        Tab::Tasks => "No open task.",
        Tab::Findings => "No finding.",
        Tab::Resources => "Nothing is shared or limited.",
        Tab::Hosts => "No machine reports.",
        Tab::Flow if app.flow.is_empty() => "Nothing was read about reviews yet.",
        Tab::Flow => "Nothing waits for a reviewer.",
        Tab::Usage => "No agent was measured yet.",
    }
}

/// Three to five keys for the chosen row, then the general ones; the rest are in the help.
pub(super) fn footer(app: &App, host: &str) -> Line<'static> {
    let mut keys: Vec<(&str, &str)> = match app.tab {
        Tab::Inbox => match app.state.inbox_ordered().get(app.at()) {
            Some(i) if is_open(i) => vec![("Enter", "open and answer"), ("A", "approve")],
            Some(_) => vec![("Enter", "open")],
            None => vec![],
        },
        Tab::Agents => vec![("t", "tell"), ("f", "its pane"), ("R", "role")],
        Tab::Worktrees => vec![("x", "remove"), ("K", "kill what it left")],
        Tab::Tasks => vec![("n", "new"), ("a", "assign"), ("d", "done")],
        Tab::Findings => {
            let mut keys = Vec::new();
            if let Some(f) = app.found.get(app.at()) {
                if about(app, f).is_some() {
                    keys.push(("Enter", "go to it"));
                }
                if to_kill(f, host).is_ok() {
                    keys.push(("K", "kill"));
                }
            }
            keys
        }
        Tab::Resources => vec![("L", "add a limit"), ("U", "remove it")],
        Tab::Hosts | Tab::Flow | Tab::Usage => vec![],
    };
    if app.multi() {
        keys.push(("[ ]", "instance"));
    }
    keys.extend([("?", "all keys"), ("q", "quit")]);
    keys_line(&keys)
}
