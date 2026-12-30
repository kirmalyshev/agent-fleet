//! Text on the screen: quiet words, cut and wrapped lines. No fixed colour, so that every line
//! reads on a light and on a dark ground.

use super::*;

/// Words that matter less, in the terminal's own faint.
pub(super) fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

/// What waits for somebody: heavier, in the terminal's own colour. A yellow line cannot be read
/// on every light ground.
pub(super) fn waits() -> Style {
    Style::new().bold()
}

/// What only the person can fix, and nothing else (`Finding::only_you`).
pub(super) fn alarm() -> Style {
    Style::new().fg(Color::Red).bold()
}

/// How many cells `s` takes; a Chinese or Japanese letter takes two.
pub(super) fn cells_of(s: &str) -> usize {
    Span::raw(s).width()
}

/// `s` on one line: a line end or a tab is a space. The screen drops them, and joins two words.
pub(super) fn flat(s: &str) -> String {
    s.replace("\r\n", " ")
        .replace(|c: char| c.is_control(), " ")
}

/// `s` on one line in at most `room` cells, "…" where it was cut.
pub(super) fn cut(s: &str, room: usize) -> String {
    let s = &*flat(s);
    if cells_of(s) <= room {
        return s.to_string();
    }
    let mut out = String::new();
    for c in s.chars() {
        let next = format!("{out}{c}");
        if cells_of(&next) + 1 > room {
            break;
        }
        out = next;
    }
    out + "…"
}

/// `s` and spaces up to `room` cells.
pub(super) fn pad(s: &str, room: usize) -> String {
    format!("{s}{}", " ".repeat(room.saturating_sub(cells_of(s))))
}

/// `line` in lines of at most `room` cells, broken at spaces; a longer word is broken where the
/// line ends. Lines after the first begin with `indent` spaces.
pub(super) fn wrap(line: &Line<'_>, room: usize, indent: usize) -> Vec<Line<'static>> {
    let room = room.max(indent + 8);
    let cells: Vec<(char, Style)> = (line.spans.iter())
        .flat_map(|s| {
            let style = line.style.patch(s.style);
            s.content.chars().map(move |c| (c, style))
        })
        .collect();
    let wide = |c: char| cells_of(c.encode_utf8(&mut [0; 4]));
    let mut out = Vec::new();
    let (mut from, mut at, mut used, mut space) = (0, 0, 0, None);
    while at < cells.len() {
        let w = wide(cells[at].0);
        if used + w > room && at > from {
            let end = space.unwrap_or(at);
            out.push((from, end));
            from = if space.is_some() { end + 1 } else { end };
            (at, used, space) = (from, indent, None);
            continue;
        }
        if cells[at].0 == ' ' && cells[from..at].iter().any(|c| c.0 != ' ') {
            space = Some(at);
        }
        used += w;
        at += 1;
    }
    if from < cells.len() || out.is_empty() {
        out.push((from, cells.len()));
    }
    let styled = |(i, (a, b)): (usize, (usize, usize))| {
        let mut spans = vec![Span::raw(" ".repeat(if i > 0 { indent } else { 0 }))];
        for run in cells[a..b].chunk_by(|x, y| x.1 == y.1) {
            let text: String = run.iter().map(|c| c.0).collect();
            spans.push(Span::styled(text, run[0].1));
        }
        Line::from(spans)
    };
    out.into_iter().enumerate().map(styled).collect()
}

/// Keys and what they do: the key bold, three spaces between two.
pub(super) fn keys_line(keys: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (key, does) in keys {
        if !spans.is_empty() {
            spans.push(Span::raw("   "));
        }
        spans.push(Span::styled(key.to_string(), Style::new().bold()));
        spans.push(Span::raw(format!(" {does}")));
    }
    Line::from(spans)
}
