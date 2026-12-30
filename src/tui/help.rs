//! What lies over the screen: the help and a command's output.

use super::*;

pub(super) fn help(f: &mut Frame) {
    let text = vec![
        Line::styled("agent-fleet tui", Style::new().bold()),
        Line::raw(""),
        Line::raw("↑↓ / j k      move            PgUp PgDn   ten rows"),
        Line::raw("← → / 1-6     tabs            r           refresh now (it refreshes every 2 s)"),
        Line::raw("[ ]           the previous or next instance (tui --all); actions go to it"),
        Line::raw(""),
        Line::raw(
            "Agents        t tell · f focus its herdr pane · R role · H handoff --to <profile>",
        ),
        Line::raw(
            "Worktrees     x remove one no agent or spawn holds (the repo's retire script, else",
        ),
        Line::raw("                git worktree remove) · K kill what a removed one left running"),
        Line::raw("Tasks         n new (task add) · a assign · d done · u release · x cancel"),
        Line::raw("              b block · B unblock · p dep add · P dep rm"),
        Line::raw("Findings      Enter go to its subject · K kill a hung or orphaned process"),
        Line::raw("Resources     L add a capacity rule · U remove the selected rule"),
        Line::raw("Asks          the board's Inbox: a answer · A approve"),
        Line::raw(""),
        Line::raw(":             any CLI command, run as `agent-fleet <command>` (Tab completes):"),
        Line::raw(
            "              task, dep, block, unblock, role, spawn, handoff, tell, kill, resource,",
        ),
        Line::raw("              self-update, doctor --apply, stats, ui, proc <pid>, ps …"),
        Line::raw(
            "S spawn (its dry run first) · c tell the coordinator · o the last command's output",
        ),
        Line::raw(""),
        Line::raw("Every action asks first. Findings are `agent-fleet doctor`'s."),
        Line::raw(""),
        Line::styled("any key closes this", Style::new().fg(DIM)),
    ];
    let area = f.area();
    let w = 92.min(area.width);
    let h = (text.len() as u16 + 2).min(area.height);
    let r = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    f.render_widget(ratatui::widgets::Clear, r);
    f.render_widget(
        Paragraph::new(text).block(ratatui::widgets::Block::bordered()),
        r,
    );
}

/// A command's whole output over the screen; for a dry run, `y` starts the spawn.
pub(super) fn output(f: &mut Frame, out: &Output, scroll: u16) {
    let area = f.area().inner(ratatui::layout::Margin::new(2, 1));
    let keys = if out.then.is_some() {
        " y spawn · ↑↓ scroll · any other key cancels "
    } else {
        " ↑↓ scroll · any other key closes "
    };
    let block = ratatui::widgets::Block::bordered()
        .title(Line::styled(
            format!(" {} ", out.title),
            Style::new().bold(),
        ))
        .title_bottom(Line::styled(keys, Style::new().fg(Color::Yellow)));
    f.render_widget(ratatui::widgets::Clear, area);
    f.render_widget(
        Paragraph::new(out.text.clone())
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        area,
    );
}
