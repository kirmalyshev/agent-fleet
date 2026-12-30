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

/// "4 wait for you · 1 goal does not move · 1 alarm only you can fix: see 7 Health", a zero left out; the instance's
/// name before it under `tui --all`. `None`: there is nothing to say. Until a state was read it says so.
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
            app.goals.waits,
            "waits for you",
            "wait for you",
            Style::new().bold(),
        ));
        said.extend(count(
            app.goals.standing_still(),
            "goal does not move",
            "goals do not move",
            Style::new(),
        ));
        let at = &PAGES[Tab::Findings.page()];
        let see = format!("see {} {}", at.number, at.name);
        said.extend(count(
            app.found.iter().filter(|f| f.only_you()).count(),
            &format!("alarm only you can fix: {see}"),
            &format!("alarms only you can fix: {see}"),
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

pub(super) const NOTHING_WAITS: &str = "Nothing waits for you.";

/// The tabs with their numbers, the Inbox with how many wait, and under a tab of several lists
/// their names; in as many lines as they need.
pub(super) fn tab_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let on = |is: bool| match is {
        true => Style::new().reversed().bold(),
        false => Style::new(),
    };
    let mut lines = vec![Line::default()];
    let mut add = |entry: Span<'static>| {
        let last = lines.last_mut().expect("one line at least");
        if last.width() + entry.width() > width {
            lines.push(Line::default());
        }
        let last = lines.last_mut().expect("one line at least");
        last.extend([entry, Span::raw(" ")]);
    };
    let here = app.tab.page();
    for (i, page) in PAGES.iter().enumerate() {
        let count = match (page.lists, app.goals.waits) {
            ([Tab::Inbox], n) if n > 0 => format!(" {n}"),
            _ => String::new(),
        };
        let name = format!(" {} {}{count} ", page.number, page.name);
        add(Span::styled(name, on(i == here)));
    }
    if let lists @ [_, _, ..] = PAGES[here].lists {
        let mut line = Line::raw("  ");
        for list in lists {
            let name = format!(" {} ", list.name());
            line.extend([Span::styled(name, on(*list == app.tab)), Span::raw(" ")]);
        }
        line.push_span(" ");
        line.extend(keys_line(&[("Tab", "next")]).spans);
        lines.push(line);
    }
    // Whose rows these are, on a screen of any height.
    if let Some(of) = &app.of {
        let goal = app.goals.rows.iter().find(|g| g.id == *of);
        let end = keys_line(&[("Esc", "back")]);
        let text = goal.map_or(of.as_str(), |g| &g.text).replace('\n', " ");
        let text = cut(&text, width.saturating_sub(end.width() + 9));
        let mut line = Line::raw(format!(" For: {text}   "));
        line.extend(end.spans);
        lines.push(line);
    }
    lines
}

/// What an empty tab says: that nothing is there, or that nothing is known.
pub(super) fn nothing(app: &App) -> &'static str {
    match app.tab {
        _ if !app.known && app.warn.is_some() => "Not known: the fleet cannot be read.",
        _ if !app.known => "Reading …",
        Tab::Inbox if app.of.is_some() => "No question of this goal waits for you.",
        Tab::Tasks if app.of.is_some() => "This goal has no open task.",
        Tab::Inbox => NOTHING_WAITS,
        Tab::Goals => "No goal yet. `:goal add` makes one.",
        Tab::Agents => "No agent is up.",
        Tab::Worktrees => "No worktree.",
        Tab::Tasks => "No open task.",
        Tab::Findings => "No finding.",
        Tab::Resources => "Nothing is shared or limited.",
        Tab::Machines => "No machine reports.",
        Tab::Flow if app.flow.is_empty() => "Nothing was read about reviews yet.",
        Tab::Flow => "Nothing waits for a reviewer.",
        Tab::Usage => "No agent was measured yet.",
    }
}

/// Three to five keys for the chosen row, then the general ones; the rest are in the help.
pub(super) fn footer(app: &App, host: &str) -> Line<'static> {
    let (goal, pane) = offers(app);
    let goal = goal.then_some(("g", "its goal"));
    let pane = pane.then_some(("p", "its pane"));
    let mut keys: Vec<(&str, &str)> = match app.tab {
        Tab::Inbox => match entries(app).get(app.at()) {
            Some(Entry::Question(i)) => {
                let enter = if is_open(i) {
                    "open and answer"
                } else {
                    "open"
                };
                ([("Enter", enter)].into_iter())
                    .chain(goal)
                    .chain(pane)
                    .collect()
            }
            Some(Entry::Goal(_)) => vec![("o", "answer it on the board"), ("g", "the goal")],
            None => vec![],
        },
        Tab::Goals if app.rows() == 0 => vec![],
        // Four of its own, so `q` is in the help alone.
        Tab::Goals => {
            return keys_line(&[
                ("Enter", "its questions"),
                ("t", "its tasks"),
                ("p", "lead's pane"),
                ("L", "give to a lead"),
                ("?", "keys"),
            ]);
        }
        Tab::Agents => ([("m", "message")].into_iter())
            .chain(pane)
            .chain(goal)
            .collect(),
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
        Tab::Resources => match limit_at(app) {
            Some(_) => vec![("L", "add a limit"), ("U", "remove it")],
            None => vec![("L", "add a limit")],
        },
        Tab::Machines | Tab::Flow | Tab::Usage => vec![],
    };
    if !app.back.is_empty() {
        keys.push(("Esc", "back"));
    }
    if app.multi() {
        keys.push(("[ ]", "instance"));
    }
    keys.extend([("?", "all keys"), ("q", "quit")]);
    keys_line(&keys)
}
