//! What lies over the screen: the help and a command's output.

use super::*;

/// Every tab and every key, no line over 76 letters.
pub(super) const HELP: &str = "\
agent-fleet tui

↑ ↓ or j k   move               PgUp PgDn   ten rows
← → or 1-9   tabs               r   read again now (it does every 2 s)
Esc   back        q   quit      [ ]   the other instance (tui --all)

1 Inbox      Enter opens a question: 1-9 pick, w your own words, n next
2 Agents     t tell, f its pane, R role, H hand over
3 Worktrees  x remove a free one, K kill what a removed one left running
4 Tasks      n new, a assign, d done, u release, x cancel, b block,
             B unblock, p wait for another task, P no longer
5 Findings   Enter goes to what it is about, K kills a hung process
6 Resources  L add a limit, U remove the chosen one
7 Hosts      load, memory and disk of each machine
8 Flow       pull requests that wait for a reviewer
9 Usage      memory and processor time of each agent

:   any command of agent-fleet; Tab completes it
S   spawn, tried first      c   tell the coordinator      o   last output

Every action asks first. Any key closes this.";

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
