//! The Inbox: what waits for the person.

use super::*;

/// A command line of an ask (#1641) stands out under the machine it is for, and shows what a
/// reader would not see; any other line is as the asker wrote it.
pub(super) fn context_line(line: &str) -> Line<'static> {
    let Some((machine, command)) = crate::state::parse_command_line(line) else {
        return Line::raw(line.to_string());
    };
    let shown: String = command
        .chars()
        .map(|c| match crate::state::is_hidden_char(c) {
            true => format!("⟨U+{:04X}⟩", u32::from(c)),
            false => c.to_string(),
        })
        .collect();
    let on = machine.map_or("run:".into(), |m| format!("run on {m}:"));
    Line::from(vec![
        Span::styled(format!("{on}  "), Style::new().fg(DIM)),
        Span::styled(shown, Style::new().bold()),
    ])
}

/// The board's Inbox in its order (#1239): what blocks work, then oldest; not urgent last.
pub(super) fn asks(app: &App, now: DateTime<Utc>) -> View<'_> {
    let inbox = app.state.inbox_ordered();
    let rows = inbox
        .iter()
        .map(|i| {
            let (state, color) = match &i.answer {
                None if i.blocks => ("blocks", Color::Red),
                None if i.ask.not_urgent => ("later", DIM),
                None => ("open", Color::Yellow),
                Some(a) if a.acked.is_some() => ("seen", DIM),
                Some(_) => ("answered", Color::Green),
            };
            Row::new(vec![
                Cell::from(state).fg(color),
                Cell::from(short(&i.ask.by).to_string()),
                Cell::from(i.level.short()),
                Cell::from(ago(now, i.ask.since)),
                Cell::from(i.ask.question.clone()),
            ])
        })
        .collect();
    let about = inbox.into_iter().nth(app.at()).map_or(vec![], |i| {
        let mut l = vec![Line::from(vec![
            Span::styled(i.ask.question.clone(), Style::new().bold()),
            Span::raw(format!(
                "  {} · {}",
                i.ask.by,
                i.ask.task.as_deref().unwrap_or("no task")
            )),
        ])];
        if i.blocks {
            l.push(Line::styled(
                "blocks work: answer this first",
                Style::new().fg(Color::Red),
            ));
        } else if i.ask.not_urgent {
            l.push(Line::raw("not urgent").fg(DIM));
        }
        // The context keeps the asker's lines and paragraphs.
        if let Some(c) = &i.ask.context {
            l.extend(c.lines().map(context_line));
        }
        for (n, o) in i.ask.options.iter().enumerate() {
            let rec = i.ask.recommendation.as_deref().is_some_and(|r| {
                r == o
                    || o.split(" — ").next() == Some(r)
                    || r.trim().parse::<usize>().ok() == Some(n + 1)
            });
            let note = if i.ask.note_options.contains(o) {
                "  (answer with a note)"
            } else {
                ""
            };
            let line = format!(
                "  {}. {o}{note}{}",
                n + 1,
                if rec { "  ← recommended" } else { "" }
            );
            l.push(if rec {
                Line::styled(line, Style::new().bold())
            } else {
                Line::raw(line)
            });
        }
        if let Some(r) = &i.ask.recommendation
            && !i
                .ask
                .options
                .iter()
                .any(|o| o == r || o.split(" — ").next() == Some(r.as_str()))
            // A number marks its option above; one with no such option is shown as written.
            && !r
                .trim()
                .parse::<usize>()
                .is_ok_and(|n| (1..=i.ask.options.len()).contains(&n))
        {
            l.push(Line::raw(format!("recommends: {r}")));
        }
        if let Some(a) = &i.answer {
            let how = if a.approve { "approved" } else { "answered" };
            l.push(Line::styled(
                format!("{how} {} ago: {}", ago(now, a.at), a.answer),
                Style::new().fg(Color::Green),
            ));
        }
        l
    });
    (
        vec!["STATE", "BY", "LEVEL", "FOR", "QUESTION"],
        vec![
            Constraint::Length(9),
            Constraint::Length(16),
            Constraint::Length(9),
            Constraint::Length(7),
            Constraint::Min(20),
        ],
        rows,
        about,
    )
}
