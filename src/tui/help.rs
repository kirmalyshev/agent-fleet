//! What lies over the screen: the help and a command's output.

use super::*;

/// Every tab and every key, no line over 76 letters.
pub(super) const HELP: &str = "\
agent-fleet tui
↑ ↓ or j k   move            PgUp PgDn   ten rows      r   read again now
← → or 1-7   tabs            Tab   next list, in Work and Health
g its goal   p its pane   t its task   o on the board: from any row
Esc   back   q   quit, from the tabs   [ ]   other instance (tui --all)

1 Inbox      Enter: 1-9 pick, w own words, b send back, u undo, n next
             A approves a merge card that marks no yes
2 Goals      Enter its questions, t its tasks, L give it to a lead
3 Agents     Enter its pane, m message, R role, H hand over
4 Tasks      n new, a assign, d done, u release, x cancel, b block,
             B unblock, w wait for another task, W no longer, Enter pane
5 Rules      Who decides what: Enter all of a project, o to change it
6 Work       Worktrees: x remove a free one, K kill what a removed one left
             Resources: L add a limit, U remove the chosen one
             Flow: pull requests that wait for a reviewer
7 Health     Findings: Enter goes to what it is about, K kills a hung one
             Machines: load, memory, disk   Usage: what each agent takes
:   any command of agent-fleet; Tab completes it
S   spawn, tried first      c   tell the coordinator      O   last output
Every action asks first, but u. Any key closes this.";

pub(super) fn help(f: &mut Frame) {
    let mut text: Vec<Line> = HELP.lines().map(Line::raw).collect();
    text[0] = Line::styled("agent-fleet tui", Style::new().bold());
    let area = f.area();
    let w = 78.min(area.width);
    let h = (text.len() as u16 + 2).min(area.height);
    let r = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    f.render_widget(ratatui::widgets::Clear, area);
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
        .title_bottom(Line::styled(keys, Style::new().bold()));
    f.render_widget(ratatui::widgets::Clear, area);
    f.render_widget(
        Paragraph::new(out.text.clone())
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        area,
    );
}
