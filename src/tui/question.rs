//! One question on the whole screen, and the answer to it: picked or typed, asked back, sent on
//! `y` only, and at most once.

use super::*;
use crate::event::MergeYes;
use crate::pr_lifecycle::short_sha;
use crate::state::{Ask, InboxItem, SENT_BACK};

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
    /// The card sent back to who decides (#2881).
    back: bool,
}

impl Answer {
    fn picked(option: String) -> Self {
        Self {
            text: option,
            typed: None,
            back: false,
        }
    }

    /// Whether the hub records it as the approval of `ask`. Where the asker marked the yes
    /// (#2898) that is the marked option alone, however it was given. Else it is what was typed
    /// after `A`, never a pick or the words of an answer.
    fn approves(&self, ask: &Ask) -> bool {
        match &ask.merge_yes {
            // A card sent back is no yes to what it asked.
            _ if self.back => false,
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

/// Whether `A` stands on the card: a merge card to the person that marks no yes, which nothing
/// else can approve. It goes once `ask` refuses such a card.
pub(super) fn takes_approval(ask: &Ask) -> bool {
    ask.addressee.is_none()
        && ask.merge_yes.is_none()
        && crate::state::is_merge_approval(ask.rule.as_deref())
}

/// Where the answer to the open question is.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Step {
    Reading,
    Writing(For),
    /// Asked back: only `y` sends.
    Asking(Answer),
    Sending(Answer),
    /// With what an Undo needs, where the hub holds it.
    Sent(Answer, Option<Undo>),
    /// The Undo is on its way.
    Undoing(Answer, Undo),
}

/// A held answer, while it can be taken back.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Undo {
    pub(super) held: String,
    pub(super) until: Instant,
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
    Sent(Option<Undo>),
    Failed,
    Undo,
    Undone,
    /// The Undo came too late: the answer went out.
    Late,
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
            (Step::Sending(a), Move::Sent(undo)) => Step::Sent(a.clone(), undo),
            (Step::Sending(a), Move::Failed) => back(a),
            (Step::Sent(a, Some(u)), Move::Undo) => Step::Undoing(a.clone(), u.clone()),
            (Step::Undoing(a, _), Move::Undone) => back(a),
            (Step::Undoing(a, _), Move::Late) => Step::Sent(a.clone(), None),
            (Step::Undoing(a, u), Move::Failed) => Step::Sent(a.clone(), Some(u.clone())),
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
    /// The last press. Only one that says the same in all three goes out under its id again.
    press: Option<Press>,
    /// Who the board's "Send it back" names here.
    back: Option<String>,
    /// The name this state gives that button, as the hub was last asked about it.
    asked_back: Option<String>,
    /// The hub did not say: it is asked again from then on.
    pub(super) ask_again: Option<Instant>,
    /// An Undo pressed on an answer held from before this screen, and what became of one: said
    /// until the next press, also over the field its words went back to.
    undo: Option<Taking>,
}

/// An Undo of an answer that this screen did not send, and the word on any Undo that failed.
enum Taking {
    Held(String),
    Done,
    Failed(String),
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
        press: None,
        back: None,
        asked_back: None,
        ask_again: None,
        undo: None,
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
    (app.open.as_ref()).is_none_or(|o| matches!(o.step, Step::Reading | Step::Sent(..)))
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

/// While its answer can be taken back the question stays on the screen as it was answered.
fn is_kept(o: &Open) -> bool {
    match &o.step {
        Step::Sent(_, Some(u)) => Instant::now() < u.until,
        Step::Undoing(..) => true,
        _ => false,
    }
}

/// Takes in what the hub says of the open question now.
pub(super) fn refreshed(app: &mut App) {
    let Some(o) = app.open.as_mut().filter(|o| !is_kept(o)) else {
        return;
    };
    let now = app.state.inbox().into_iter().find(|i| i.id == o.item.id);
    if let Some(now) = now {
        o.item = now;
    }
}

/// Whether two presses say the same, whatever their ids.
fn says_the_same(a: &Press, b: &Press) -> bool {
    (&a.text, a.approve, a.avoidable) == (&b.text, b.approve, b.avoidable)
}

/// What pressing `a` on the open card sends: under the last press's id where it says the same.
fn press_of(o: &Open, a: &Answer) -> Press {
    let mut press = Press {
        id: String::new(),
        text: a.text.clone(),
        approve: a.approves(&o.item.ask),
        avoidable: a.back,
    };
    press.id = match &o.press {
        Some(last) if says_the_same(last, &press) => last.id.clone(),
        _ => ulid::Ulid::new().to_string(),
    };
    press
}

/// Why no answer to it may go out: it was answered or taken back while it was on the screen.
/// `again`: the press about to go, which the hub may hold already.
fn settled(app: &App, o: &Open, again: Option<&Press>) -> Option<String> {
    let all = app.state.inbox();
    let Some(i) = all.iter().find(|i| i.id == o.item.id) else {
        return Some("this question no longer waits for you.".into());
    };
    // This screen's own press, whose reply was lost: the hub takes the same one once. One that
    // says anything else is another answer, and does not go out beside it.
    let mine = again.map(|p| &p.id);
    let hold = app.state.asks.get(&i.id).and_then(|a| {
        let waits = a.pending().map(|p| &p.hold);
        waits.or(match a {
            crate::state::AskState::Answered(a) => a.hold.as_ref(),
            _ => None,
        })
    });
    if mine.is_some() && hold.map(|h| &h.press) == mine {
        return None;
    }
    let given = (i.pending.as_ref().map(|p| &p.answer)).or(i.answer.as_ref().map(|a| &a.answer))?;
    let given = named(&i.ask, given);
    Some(format!("this question is already answered: “{given}”."))
}

/// The open questions in order, and where `id` stands among them.
fn place(s: &State, id: &str, kept: bool) -> (Vec<InboxItem>, Option<usize>) {
    let mut all = s.inbox_ordered();
    all.retain(|i| is_open(i) || (kept && i.id == id));
    let at = all.iter().position(|i| i.id == id);
    (all, at)
}

/// The other open questions, from the one after `id` on; after the last one, the first.
fn after(s: &State, id: &str) -> Vec<InboxItem> {
    let (mut all, at) = place(s, id, false);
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
        (Step::Sending(_) | Step::Undoing(..), _) => {}
        // What is not on the screen is not sent.
        (Step::Asking(_), KeyCode::Char('y')) if !asked_whole(app, o) => {}
        (Step::Asking(_), KeyCode::Char('y')) => {
            let Step::Asking(a) = &o.step else { return };
            let press = press_of(o, a);
            let settled = settled(app, o, Some(&press)).is_some();
            let o = app.open.as_mut().expect("open above");
            if settled {
                o.refused = Some(Unsent::Settled);
                o.go(Move::No);
                // Held, it can be taken back: out of the field, where `u` is a letter.
                if o.item.pending.is_some() {
                    o.go(Move::No);
                }
            } else {
                o.press = Some(press);
                o.undo = None;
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
        (Step::Reading | Step::Sent(..), _) => read(app, code),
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
                back: false,
            }));
        }
        KeyCode::Backspace => {
            typed.pop();
        }
        KeyCode::Char(c) => typed.push(c),
        _ => {}
    }
}

/// The answer held on this question that `u` takes back now: this screen's own while its time
/// runs, or one the hub holds from before.
fn undoable(o: &Open) -> Option<&str> {
    match &o.step {
        Step::Sent(_, Some(u)) => (Instant::now() < u.until).then_some(u.held.as_str()),
        Step::Reading if !matches!(o.undo, Some(Taking::Held(_))) => {
            o.item.pending.as_ref().map(|p| p.held.as_str())
        }
        _ => None,
    }
}

fn read(app: &mut App, code: KeyCode) {
    let Some(o) = &mut app.open else { return };
    let can = is_open(&o.item) && matches!(o.step, Step::Reading);
    if code == KeyCode::Char('u')
        && let Some(held) = undoable(o).map(str::to_string)
    {
        if !o.go(Move::Undo) {
            o.undo = Some(Taking::Held(held));
        } else {
            o.undo = None;
        }
        return;
    }
    match code {
        // An answered one is done with: the list goes on with the next that is open.
        KeyCode::Esc => {
            let done = matches!(o.step, Step::Sent(..));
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
        KeyCode::Char('b') if can && o.back.is_some() => {
            o.refused = None;
            // Words typed go with it, as on the board.
            let words = o.words.get(&For::Own).map(|w| w.trim().to_string());
            let text = match words.filter(|w| !w.is_empty()) {
                Some(words) => format!("{SENT_BACK} — {words}"),
                None => SENT_BACK.to_string(),
            };
            o.go(Move::Pick(Answer {
                back: true,
                ..Answer::picked(text)
            }));
        }
        KeyCode::Char('A') if can && takes_approval(&o.item.ask) => {
            o.refused = None;
            o.go(Move::Write(For::Approval));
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

/// What the screen waits for the hub to do or say.
pub(super) enum Job {
    Answer(String, Press),
    Undo(String, String),
    SendBack(String),
}

/// What the hub said to a job.
pub(super) enum Got {
    Answered(Result<Option<Held>>),
    Undone(String, Result<()>),
    SendBack(String, Result<Option<String>>),
}

pub(super) async fn run(fleet: &impl Fleet, job: Job) -> Got {
    match job {
        Job::Answer(ask, press) => Got::Answered(fleet.answer(&ask, &press).await),
        Job::Undo(ask, held) => {
            let got = fleet.undo(&ask, &held).await;
            Got::Undone(ask, got)
        }
        Job::SendBack(ask) => {
            let got = fleet.send_back(&ask).await;
            Got::SendBack(ask, got)
        }
    }
}

/// The write on its way.
pub(super) fn job(app: &App) -> Option<Job> {
    let o = app.open.as_ref()?;
    let ask = o.item.id.clone();
    match (&o.step, &o.undo) {
        (Step::Sending(_), _) => Some(Job::Answer(ask, o.press.clone()?)),
        (Step::Undoing(_, u), _) => Some(Job::Undo(ask, u.held.clone())),
        (_, Some(Taking::Held(held))) => Some(Job::Undo(ask, held.clone())),
        _ => None,
    }
}

/// The hub is asked who "Send it back" names once for each name the state gives that button, so
/// a hub older than the button shows no key.
pub(super) fn to_offer(app: &mut App) -> Option<Job> {
    let o = app.open.as_mut()?;
    if o.ask_again.is_some_and(|at| Instant::now() >= at) {
        o.ask_again = None;
        o.asked_back = None;
    }
    if o.ask_again.is_some() || o.asked_back == o.item.send_back || !is_open(&o.item) {
        return None;
    }
    o.asked_back = o.item.send_back.clone();
    o.back = None;
    o.asked_back.as_ref()?;
    Some(Job::SendBack(o.item.id.clone()))
}

/// What the hub said.
pub(super) fn done(app: &mut App, got: Got) {
    let Some(o) = &mut app.open else { return };
    match got {
        Got::SendBack(ask, got) if ask == o.item.id => match got {
            Ok(back) => o.back = back,
            // A hub that refuses at once must not be asked at every turn of the loop.
            Err(_) => o.ask_again = Some(Instant::now() + REFRESH),
        },
        Got::SendBack(..) => {}
        Got::Answered(Ok(held)) => {
            let undo = held.map(|h| Undo {
                held: h.held,
                until: Instant::now() + h.left,
            });
            // Words are kept while an Undo can give them back.
            let sent = undo.is_none();
            o.undo = None;
            if o.go(Move::Sent(undo)) {
                if sent {
                    o.words.clear();
                }
                app.loaded = None;
            }
        }
        Got::Answered(Err(e)) => {
            if o.go(Move::Failed) {
                o.refused = Some(why_not(&e));
                // Read again now: it may have been answered meanwhile, which says more.
                app.loaded = None;
            }
        }
        Got::Undone(ask, got) if ask == o.item.id => {
            let given = match &o.step {
                Step::Undoing(a, _) => Some(a.text.clone()),
                // A refresh may have read it as sent before this reply came.
                _ => (o.item.pending.as_ref().map(|p| p.answer.clone()))
                    .or_else(|| o.item.answer.as_ref().map(|a| a.answer.clone())),
            };
            let given = given.map(|g| named(&o.item.ask, &g).to_string());
            // The Undo of an answer held from before moves no step: by now another answer may
            // be on its way, and this reply is not about it.
            let mine = matches!(o.step, Step::Undoing(..));
            o.undo = None;
            match got {
                Ok(()) => {
                    if mine {
                        o.go(Move::Undone);
                    }
                    // The next press of the same words is a new one; one on its way keeps its id.
                    if !matches!(o.step, Step::Sending(_)) {
                        o.press = None;
                    }
                    o.item.pending = None;
                    o.undo = Some(Taking::Done);
                }
                Err(e) => {
                    let late = (e.downcast_ref::<crate::client::Refused>())
                        .is_some_and(|r| r.status == reqwest::StatusCode::CONFLICT);
                    if mine {
                        o.go(if late { Move::Late } else { Move::Failed });
                    }
                    let again = match undoable(o) {
                        Some(_) => " Press u again.",
                        None => "",
                    };
                    o.undo = Some(Taking::Failed(match (late, given) {
                        (true, Some(given)) => {
                            format!("Undo came too late: “{given}” was already sent.")
                        }
                        _ => format!("Undo not confirmed: {e:#}.{again}"),
                    }));
                }
            }
            app.loaded = None;
        }
        Got::Undone(..) => {}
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
        Unsent::Settled => match settled(app, o, None) {
            Some(why) => format!("Not sent: {why}"),
            None => "Not sent.".into(),
        },
        Unsent::Refused(said) => match settled(app, o, None) {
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
    match &o.undo {
        Some(Taking::Done) => out.push(Line::raw(format!("{on}Taken back: nothing was sent."))),
        Some(Taking::Failed(why)) => {
            out.push(Line::styled(flat(&format!("{on}{why}")), waits()));
        }
        Some(Taking::Held(_)) | None => {}
    }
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
            let decider = o.back.as_deref().map(short).unwrap_or("the lead");
            let ask = match &o.item.ask.merge_yes {
                _ if a.back => {
                    let words = a.text.strip_prefix(SENT_BACK).unwrap_or_default();
                    let words = match words.strip_prefix(" — ") {
                        Some(words) => format!(", with “{words}”"),
                        None => String::new(),
                    };
                    format!("{on}Send it back: {decider} decides{words}?   ")
                }
                Some(mark) if approves => {
                    format!("{on}Approve {}?   ", merges(&app.state, mark))
                }
                Some(_) if a.typed.is_some() => {
                    format!("{on}Send “{said}” to {to}? Your words approve no merge.   ")
                }
                _ if approves => format!("{on}Approve the merge, and tell {to} “{said}”?   "),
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
        Step::Sent(a, _) => {
            let said = match (a.back, undoable(o)) {
                (true, _) => sent_back(&o.item),
                (false, Some(_)) => "Sent.".into(),
                (false, None) => format!("Sent to {to}."),
            };
            let mut line = vec![Span::styled(format!("{on}{said}"), Style::new().bold())];
            if undoable(o).is_some() {
                line.push(Span::raw("   "));
                line.extend(keys_line(&[("u", "undo")]).spans);
            }
            out.push(Line::from(line));
        }
        Step::Undoing(..) => out.push(Line::raw(format!("{on}Taking it back …"))),
    }
    let quiet = out.is_empty() || matches!(o.step, Step::Sent(..));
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
            let approve = can && takes_approval(&o.item.ask);
            keys.extend(approve.then_some(("A", "approve")));
            let held = o.step == Step::Reading && undoable(o).is_some();
            keys.extend(held.then_some(("u", "undo")));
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
    let (all, at) = place(&app.state, &o.item.id, is_kept(o));
    let of = at.map_or(String::new(), |at| format!(" {} of {}", at + 1, all.len()));
    let lines = reading(
        &app.state,
        &o.item,
        now,
        width,
        true,
        false,
        o.back.as_deref(),
    );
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
