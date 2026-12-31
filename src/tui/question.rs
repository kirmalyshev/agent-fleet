//! One question on the whole screen, and the answer to it: picked or typed, asked back, sent on
//! `y` only, and at most once.

use super::*;
use crate::event::MergeYes;
use crate::pr_lifecycle::short_sha;
use crate::state::{Ask, InboxItem};

/// What words are typed for. They belong to it: a field never opens with the words of another.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum For {
    /// An answer of their own.
    Own,
    /// The option that asks for them.
    Option(String),
    /// The approval `A` gives.
    Approval,
}

/// The words typed for one question and not sent, each with what they were typed for.
pub(super) type Words = BTreeMap<For, String>;

/// An answer as it goes to the hub.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Answer {
    pub(super) text: String,
    /// Typed, and for what; a picked one has nothing to give back.
    typed: Option<For>,
}

impl Answer {
    fn picked(option: String) -> Self {
        Self {
            text: option,
            typed: None,
        }
    }

    /// Whether the hub records it as the approval of `ask`. Where the asker marked the yes
    /// (#2898) that is the marked option alone, however it was given. Else it is what was typed
    /// after `A`, never a pick or the words of an answer.
    fn approves(&self, ask: &Ask) -> bool {
        match &ask.merge_yes {
            // Trimmed, as the hub takes it.
            Some(mark) => mark.is_yes(self.text.trim()),
            None => self.typed == Some(For::Approval),
        }
    }
}

/// The merges a yes to the card approves: "the merge of owner/repo#7 at 1f2e3d4c".
fn merges(s: &State, mark: &MergeYes) -> String {
    let named: Vec<String> = (mark.merges.iter())
        .map(|m| {
            format!(
                "{} at {}",
                s.pr_reference(&m.repo, m.pr),
                short_sha(&m.head)
            )
        })
        .collect();
    match &named[..] {
        [one] => format!("the merge of {one}"),
        all => format!("the merges of {}", all.join(" and ")),
    }
}

/// Where the answer to the open question is.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Step {
    Reading,
    Writing(For),
    /// Asked back: only `y` sends.
    Asking(Answer),
    Sending(Answer),
    Sent(Answer),
}

pub(super) enum Move {
    /// An option that needs no words.
    Pick(Answer),
    Write(For),
    /// The words are done.
    Say(Answer),
    Yes,
    /// Any other key: nothing goes out.
    No,
    Sent,
    Failed,
}

impl Step {
    /// The transition table. `None`: refused, and nothing changes.
    pub(super) fn next(&self, m: Move) -> Option<Step> {
        // Words not sent go back to their field.
        let back = |a: &Answer| match &a.typed {
            Some(what) => Step::Writing(what.clone()),
            None => Step::Reading,
        };
        Some(match (self, m) {
            (Step::Reading, Move::Pick(a)) => Step::Asking(a),
            (Step::Reading, Move::Write(what)) => Step::Writing(what),
            (Step::Writing(_), Move::Say(a)) => Step::Asking(a),
            (Step::Writing(_), Move::No) => Step::Reading,
            (Step::Asking(a), Move::Yes) => Step::Sending(a.clone()),
            (Step::Asking(a), Move::No) => back(a),
            (Step::Sending(a), Move::Sent) => Step::Sent(a.clone()),
            (Step::Sending(a), Move::Failed) => back(a),
            _ => return None,
        })
    }
}

/// The question on the screen. It is held by its id, so a refresh never puts another one under
/// the person's keys.
pub(super) struct Open {
    pub(super) item: InboxItem,
    pub(super) step: Step,
    pub(super) scroll: usize,
    /// How far it can scroll, as last drawn.
    last: std::cell::Cell<usize>,
    pub(super) words: Words,
    /// Why the last answer did not go out.
    pub(super) refused: Option<Unsent>,
}

/// Why an answer did not go out, as far as it is known.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Unsent {
    /// The question was answered or taken back before `y`: nothing was sent.
    Settled,
    /// No connection, so the hub never saw it.
    Away,
    /// The reply was lost: it may have arrived.
    Lost(String),
    /// The hub's own words.
    Refused(String),
}

impl Open {
    fn go(&mut self, m: Move) -> bool {
        match self.step.next(m) {
            Some(next) => {
                self.step = next;
                true
            }
            None => false,
        }
    }
}

/// Opens `item`, with the words left in its fields before.
pub(super) fn open(app: &mut App, item: InboxItem) {
    let words = app.drafts.remove(&item.id).unwrap_or_default();
    app.note = None;
    app.open = Some(Open {
        item,
        step: Step::Reading,
        scroll: 0,
        last: Default::default(),
        words,
        refused: None,
    });
}

/// Back to the list, on this question; words not sent are kept for it.
fn close(app: &mut App) -> Option<String> {
    let o = app.open.take()?;
    if !o.words.is_empty() {
        app.drafts.insert(o.item.id.clone(), o.words);
    }
    if !app.choose(Tab::Inbox, &o.item.id) {
        // `n` led out of the one goal the list was of.
        app.show_all();
        app.choose(Tab::Inbox, &o.item.id);
    }
    Some(o.item.id)
}

/// A question left for its goal, its task or its pane; its words are among the drafts.
pub(super) struct Left {
    item: InboxItem,
    step: Step,
    scroll: usize,
}

/// Nothing is typed, asked back or on its way: a letter is a key here, not a word.
pub(super) fn at_rest(app: &App) -> bool {
    (app.open.as_ref()).is_none_or(|o| matches!(o.step, Step::Reading | Step::Sent(_)))
}

pub(super) fn leave(app: &mut App) -> Option<Left> {
    let o = app.open.as_ref()?;
    let (item, step, scroll) = (o.item.clone(), o.step.clone(), o.scroll);
    close(app);
    Some(Left { item, step, scroll })
}

/// The question again, at the step it was left at and as the hub has it now.
pub(super) fn again(app: &mut App, left: Left) {
    open(app, left.item);
    if let Some(o) = &mut app.open {
        (o.step, o.scroll) = (left.step, left.scroll);
    }
    refreshed(app);
}

/// Takes in what the hub says of the open question now.
pub(super) fn refreshed(app: &mut App) {
    let Some(o) = &mut app.open else { return };
    let now = app.state.inbox().into_iter().find(|i| i.id == o.item.id);
    if let Some(now) = now {
        o.item = now;
    }
}

/// Why no answer to it may go out: it was answered or taken back while it was on the screen.
fn settled(app: &App, o: &Open) -> Option<String> {
    let all = app.state.inbox();
    let Some(i) = all.iter().find(|i| i.id == o.item.id) else {
        return Some("this question no longer waits for you.".into());
    };
    let given = (i.pending.as_ref().map(|p| &p.answer)).or(i.answer.as_ref().map(|a| &a.answer))?;
    let given = named(&i.ask, given);
    Some(format!("this question is already answered: “{given}”."))
}

/// The open questions in order, and where `id` stands among them.
fn place(s: &State, id: &str) -> (Vec<InboxItem>, Option<usize>) {
    let mut all = s.inbox_ordered();
    all.retain(is_open);
    let at = all.iter().position(|i| i.id == id);
    (all, at)
}

/// The other open questions, from the one after `id` on; after the last one, the first.
fn after(s: &State, id: &str) -> Vec<InboxItem> {
    let (mut all, at) = place(s, id);
    all.rotate_left(at.map_or(0, |at| at + 1));
    all.retain(|i| i.id != id);
    all
}

fn next(app: &mut App) {
    let Some(o) = &app.open else { return };
    match after(&app.state, &o.item.id).into_iter().next() {
        Some(item) => {
            close(app);
            open(app, item);
        }
        None => app.say("No other question waits for you."),
    }
}

/// A key while a question is open.
pub(super) fn key(app: &mut App, code: KeyCode) {
    let Some(o) = &app.open else { return };
    match (&o.step, code) {
        // Nothing but its end moves an answer under way.
        (Step::Sending(_), _) => {}
        // What is not on the screen is not sent.
        (Step::Asking(_), KeyCode::Char('y')) if !asked_whole(app, o) => {}
        (Step::Asking(_), KeyCode::Char('y')) => {
            let settled = settled(app, o).is_some();
            let o = app.open.as_mut().expect("open above");
            if settled {
                o.refused = Some(Unsent::Settled);
                o.go(Move::No);
            } else {
                o.go(Move::Yes);
            }
        }
        (Step::Asking(_), _) => {
            app.open.as_mut().expect("open above").go(Move::No);
        }
        (Step::Writing(what), _) => {
            let what = what.clone();
            write(app.open.as_mut().expect("open above"), code, what)
        }
        (Step::Reading | Step::Sent(_), _) => read(app, code),
    }
}

fn write(o: &mut Open, code: KeyCode, what: For) {
    let typed = o.words.entry(what.clone()).or_default();
    match code {
        KeyCode::Esc => {
            o.go(Move::No);
        }
        KeyCode::Enter if !typed.trim().is_empty() => {
            let words = typed.trim();
            let text = match &what {
                For::Option(option) => format!("{option} — {words}"),
                For::Own | For::Approval => words.to_string(),
            };
            o.refused = None;
            o.go(Move::Say(Answer {
                text,
                typed: Some(what),
            }));
        }
        KeyCode::Backspace => {
            typed.pop();
        }
        KeyCode::Char(c) => typed.push(c),
        _ => {}
    }
}

fn read(app: &mut App, code: KeyCode) {
    let Some(o) = &mut app.open else { return };
    let can = is_open(&o.item) && matches!(o.step, Step::Reading);
    match code {
        // An answered one is done with: the list goes on with the next that is open.
        KeyCode::Esc => {
            let done = matches!(o.step, Step::Sent(_));
            let id = o.item.id.clone();
            close(app);
            if done {
                // On the list of one goal, the next of that goal.
                let others = after(&app.state, &id);
                let _ = others.iter().any(|i| app.choose(Tab::Inbox, &i.id));
            }
        }
        KeyCode::Down | KeyCode::Char('j') => o.scroll = (o.scroll + 1).min(o.last.get()),
        KeyCode::Up | KeyCode::Char('k') => o.scroll = o.scroll.saturating_sub(1),
        KeyCode::PageDown => o.scroll = (o.scroll + 10).min(o.last.get()),
        KeyCode::PageUp => o.scroll = o.scroll.saturating_sub(10),
        KeyCode::Char('n') => next(app),
        KeyCode::Char('?') => app.mode = Mode::Help,
        KeyCode::Char('w') if can => {
            o.refused = None;
            o.go(Move::Write(For::Own));
        }
        KeyCode::Char('A') if can => {
            o.refused = None;
            o.go(match &o.item.ask.merge_yes {
                Some(mark) => Move::Pick(Answer::picked(mark.option.clone())),
                None => Move::Write(For::Approval),
            });
        }
        KeyCode::Char(c @ '1'..='9') if can => {
            let at = c as usize - '1' as usize;
            let Some(option) = o.item.ask.options.get(at).cloned() else {
                return;
            };
            o.refused = None;
            o.go(match needs_words(&o.item.ask, &option) {
                true => Move::Write(For::Option(option)),
                false => Move::Pick(Answer::picked(option)),
            });
        }
        _ => {}
    }
}

/// Text put in from the clipboard: its line ends are no `Enter`.
pub(super) fn paste(app: &mut App, text: &str) {
    let text = text.replace("\r\n", "\n").replace(['\r', '\n'], " ");
    match (&mut app.mode, &mut app.open) {
        (Mode::Input(_, buf), _) => buf.push_str(&text),
        (Mode::Normal, Some(o)) => {
            if let Step::Writing(what) = &o.step {
                o.words.entry(what.clone()).or_default().push_str(&text);
            }
        }
        _ => {}
    }
}

/// The answer on its way: the question's id, what is sent, and whether it approves.
pub(super) fn sending(app: &App) -> Option<(String, String, bool)> {
    let o = app.open.as_ref()?;
    match &o.step {
        Step::Sending(a) => Some((o.item.id.clone(), a.text.clone(), a.approves(&o.item.ask))),
        _ => None,
    }
}

/// What the hub said to the answer.
pub(super) fn answered(app: &mut App, got: Result<String>) {
    let Some(o) = &mut app.open else { return };
    match got {
        Ok(_) => {
            if o.go(Move::Sent) {
                o.words.clear();
                app.loaded = None;
            }
        }
        Err(e) => {
            if o.go(Move::Failed) {
                o.refused = Some(why_not(&e));
                // Read again now: it may have been answered meanwhile, which says more.
                app.loaded = None;
            }
        }
    }
}

/// A lost reply is not a refusal: the answer may have arrived. The hub takes the same one once.
fn why_not(e: &anyhow::Error) -> Unsent {
    if let Some(r) = e.downcast_ref::<crate::client::Refused>() {
        return match r.message.is_empty() {
            true => Unsent::Lost(format!("the hub said {}", r.status)),
            false => Unsent::Refused(r.message.trim_end_matches('.').to_string()),
        };
    }
    match e.chain().find_map(|c| c.downcast_ref::<reqwest::Error>()) {
        Some(e) if e.is_connect() => Unsent::Away,
        Some(_) => Unsent::Lost(format!("{e:#}")),
        None => Unsent::Refused(format!("{e:#}")),
    }
}

/// What the person reads of it: the reason where it is known, else the hub's own words.
fn unsent(app: &App, o: &Open, why: &Unsent) -> String {
    match why {
        Unsent::Away if matches!(o.step, Step::Writing(_)) => {
            "Not sent: the fleet cannot be reached. Your words are kept.".into()
        }
        Unsent::Away => "Not sent: the fleet cannot be reached.".into(),
        Unsent::Lost(e) => {
            format!(
                "Not confirmed as sent: {e}. You may send it again: the same answer counts once."
            )
        }
        Unsent::Settled => match settled(app, o) {
            Some(why) => format!("Not sent: {why}"),
            None => "Not sent.".into(),
        },
        Unsent::Refused(said) => match settled(app, o) {
            Some(why) => format!("Not sent: {why}"),
            None => format!("Not sent: {said}."),
        },
    }
}

/// How an answer is named: by its label, or whole where another option has the same label.
fn named<'a>(ask: &Ask, answer: &'a str) -> &'a str {
    let label = parts(answer).0;
    let like = ask.options.iter().filter(|o| parts(o).0 == label);
    if like.count() > 1 { answer } else { label }
}

/// Whether the line that asks back has room on the screen as last drawn.
fn asked_whole(app: &App, o: &Open) -> bool {
    (app.screen.get()).is_none_or(|(w, h)| said(app, o, w as usize).len() <= h as usize)
}

/// `status` in the lines it takes.
fn said(app: &App, o: &Open, width: usize) -> Vec<Line<'static>> {
    let lines = status(app, o, width);
    lines.iter().flat_map(|l| wrap(l, width, 0)).collect()
}

/// What stands above the keys: what was refused, what is typed or asked back, what became of it.
/// Under `tui --all` each begins with the instance it goes to.
fn status(app: &App, o: &Open, width: usize) -> Vec<Line<'static>> {
    let on = app.label_at(app.on);
    let mut out: Vec<Line> = Vec::new();
    if let Some(why) = &o.refused {
        out.push(Line::styled(
            flat(&format!("{on}{}", unsent(app, o, why))),
            waits(),
        ));
    }
    let to = receiver(&app.state, &o.item);
    match &o.step {
        Step::Reading => {}
        Step::Writing(what) => {
            let head = match what {
                For::Option(option) => format!("{}: ", named(&o.item.ask, option)),
                For::Own => "Your words: ".into(),
                For::Approval => "Approve: ".into(),
            };
            out.push(Line::from(vec![
                Span::styled(flat(&format!("{on}{head}")), Style::new().bold()),
                Span::raw(o.words.get(what).cloned().unwrap_or_default()),
                Span::styled("█", dim()),
            ]));
        }
        Step::Asking(a) => {
            // Typed words are read here once more.
            let said = match a.typed {
                None => named(&o.item.ask, &a.text),
                Some(_) => &a.text,
            };
            let approves = a.approves(&o.item.ask);
            let ask = match &o.item.ask.merge_yes {
                Some(mark) if approves => {
                    format!("{on}Approve {}?   ", merges(&app.state, mark))
                }
                Some(_) if a.typed.is_some() => {
                    format!("{on}Send “{said}” to {to}? Your words approve no merge.   ")
                }
                _ if approves => format!("{on}Approve, and tell {to} “{said}”?   "),
                _ => format!("{on}Send “{said}” to {to}?   "),
            };
            let ask = Span::styled(flat(&ask), waits());
            let line = |no| {
                let yes = if approves { "approve" } else { "send" };
                let keys = keys_line(&[("y", yes), no]);
                Line::from([vec![ask.clone()], keys.spans].concat())
            };
            let whole = line(("any other key", "do not send"));
            out.push(match whole.width() <= width {
                true => whole,
                false => line(("any other key:", "no")),
            });
        }
        Step::Sending(_) => out.push(Line::raw(format!("{on}Sending to {to} …"))),
        Step::Sent(_) => out.push(Line::styled(
            format!("{on}Sent to {to}."),
            Style::new().bold(),
        )),
    }
    let quiet = out.is_empty() || matches!(o.step, Step::Sent(_));
    let note = app.fresh_note().filter(|_| quiet);
    out.extend(note.map(|n| Line::raw(n.to_string())));
    out
}

fn keys_of(app: &App, o: &Open, width: usize) -> Line<'static> {
    let (goal, pane) = offers(app);
    let mut keys = Vec::new();
    match &o.step {
        Step::Writing(_) => keys.extend([("Enter", "check and send"), ("Esc", "stop writing")]),
        Step::Asking(_) | Step::Sending(_) => {}
        _ => {
            let can = is_open(&o.item) && o.step == Step::Reading;
            keys.extend(can.then_some(("A", "approve")));
            keys.extend((o.last.get() > 0).then_some(("↑ ↓", "scroll")));
            keys.extend(goal.then_some(("g", "its goal")));
            keys.extend(pane.then_some(("p", "its pane")));
            keys.extend([("n", "next question"), ("Esc", "back"), ("?", "all keys")]);
        }
    }
    fitting(keys, width)
}

/// The question over the whole screen.
pub(super) fn draw_open(f: &mut Frame, app: &App, o: &Open, on: &str, now: DateTime<Utc>) {
    let area = f.area();
    let width = area.width as usize;
    let rows = area.height as usize;
    let mut foot = said(app, o, width);
    match o.step {
        // Whole or not at all: `y` sends only what can be read here.
        Step::Asking(_) if !asked_whole(app, o) => {
            let small = Line::styled("Too small a window to ask back.", waits());
            foot = wrap(&small, width, 0);
        }
        Step::Asking(_) | Step::Sending(_) => {}
        _ => {
            // The end of a long text is where the person writes.
            let most = (rows / 2).max(3);
            foot.drain(..foot.len().saturating_sub(most));
            if !foot.is_empty() && foot.len() + 2 < rows {
                foot.push(Line::raw(""));
            }
            foot.push(keys_of(app, o, width));
        }
    }
    if foot.len() < rows {
        foot.insert(0, Line::styled("─".repeat(width), dim()));
    }
    // The question gives way to it, then the title.
    let low = foot.len().min(rows);
    let top = (rows - low).min(2);
    let [head, body, low] = Layout::vertical([
        Constraint::Length(top as u16),
        Constraint::Length((rows - low - top) as u16),
        Constraint::Length(low as u16),
    ])
    .areas(area);
    let (all, at) = place(&app.state, &o.item.id);
    let of = at.map_or(String::new(), |at| format!(" {} of {}", at + 1, all.len()));
    let lines = reading(&app.state, &o.item, now, width, true, false);
    let room = body.height as usize;
    let last = lines.len().saturating_sub(room);
    o.last.set(last);
    let from = o.scroll.min(last);
    let more = if from < last { "   ↓ more below" } else { "" };
    let title = Line::from(vec![
        Span::styled(format!("{on}Inbox"), Style::new().bold()),
        Span::raw(format!(" › question{of}")),
        Span::styled(more, waits()),
    ]);
    f.render_widget(Paragraph::new(title), head);
    let shown: Vec<Line> = lines.into_iter().skip(from).take(room).collect();
    f.render_widget(Paragraph::new(shown), body);
    f.render_widget(Paragraph::new(foot), low);
}
