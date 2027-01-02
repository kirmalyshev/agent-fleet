//! What a browser types into a pane (#1397, #2500), and the one way it is written: the hub's for
//! its own panes, a host's for the panes its owner lets the hub type into. Which may be written
//! at all is the caller's to say ([`Gate`]), and it is asked before each write.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::mux::view::{Broke, Fault, Proof, SILENT, View};
use crate::pane_failures::{Failures, Step};

/// What the browser may send: never a pane id, never a command.
#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Input {
    /// Bytes as typed.
    Text {
        text: String,
    },
    /// Bracketed when the program in the pane asked for bracketed paste.
    Paste {
        text: String,
    },
    /// An uploaded file (#1713), pasted as a terminal pastes a dropped one, with no Enter.
    File {
        file: String,
    },
    /// The composer's message (#1465): the text and the files as one bracketed paste, then
    /// Enter, typed only once the paste was written. One message, so a refused paste is never
    /// followed by an Enter.
    Send {
        text: String,
        #[serde(default)]
        files: Vec<String>,
        /// The person chose to send text to a pane that waits at a prompt.
        #[serde(default)]
        anyway: bool,
    },
    /// Encoded for the pane's cursor-key mode.
    Key {
        key: Arrow,
    },
    /// The recent output; `lines` asks for less than all of it, for a phone's Read.
    History {
        #[serde(default)]
        lines: Option<u32>,
    },
    /// Hold the pane at this size, which its own terminal shows too; only on a press.
    Fit {
        cols: u16,
        rows: u16,
    },
    Release,
    /// Answered at once with `probed`: the page asks whether this socket still reaches the hub.
    Probe,
}

/// One message and the page's number for it: `typed` and `refused` name it back.
#[derive(Deserialize, Serialize)]
pub(crate) struct Sent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) n: Option<u64>,
    /// The newest beat the page had when this was typed: of the clock of the machine the pane is
    /// on (#2500, #2632).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) beat: Option<u64>,
    /// How many ms after that beat it was typed. Only of a page that gave its name (#2879).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<u64>,
    /// The page kept it back, or sends it again. Of such a page too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) kept: bool,
    #[serde(flatten)]
    pub(crate) input: Input,
}

impl Input {
    pub(crate) fn is_typed(&self) -> bool {
        match self {
            Input::Text { .. }
            | Input::Paste { .. }
            | Input::File { .. }
            | Input::Send { .. }
            | Input::Key { .. } => true,
            Input::History { .. } | Input::Fit { .. } | Input::Release | Input::Probe => false,
        }
    }

    fn is_plain(&self) -> bool {
        matches!(self, Input::Text { text } if printable(text))
    }
}

pub(crate) fn printable(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Arrow {
    Up,
    Down,
    Left,
    Right,
}

impl Arrow {
    fn name(&self) -> &'static str {
        match self {
            Arrow::Up => "up",
            Arrow::Down => "down",
            Arrow::Left => "left",
            Arrow::Right => "right",
        }
    }
}

/// What stands between the browser and one pane.
pub(crate) trait Gate: Sync {
    /// Why nothing may be written into the pane now, if so. Asked right before each write. Else
    /// whether the multiplexer says, in the same answer, that the agent asks something.
    fn may(&self) -> impl Future<Output = Result<bool, Fault>> + Send;
    /// Since when the agent waits at a prompt, in ms of the wall clock; `None`: it does not.
    fn asks_since(&self) -> Option<u64>;
    /// Whether it does: a paste and an Enter would pick an answer there.
    fn blocked(&self) -> bool {
        self.asks_since().is_some()
    }
    /// The write begins: until here nothing of it was sent.
    fn writes(&self) {}
    /// What is pasted for an uploaded file; `None` for one there is none of.
    fn file(&self, file: &str) -> Option<String>;
    /// Where the calls that failed are counted for the log.
    fn failures(&self) -> &Failures;
}

/// What became of one input.
pub(crate) enum Took {
    /// Written: its number is confirmed.
    Written,
    /// Nothing was to be written and nothing is to be said.
    Quiet,
    /// This is said back, under the input's number.
    Answer(String),
    /// Not known to be written. `gave_up`: its time was over.
    Failed { fault: Fault, gave_up: bool },
}

impl Took {
    fn failed(fault: Fault) -> Took {
        let gave_up = is_given_up(&fault);
        Took::Failed { fault, gave_up }
    }
}

/// Whether a call's time was over: tried again until then, or never answered.
fn is_given_up(fault: &Fault) -> bool {
    fault.proof == Proof::Unsent || fault.broke == Some(Broke::NoAnswer)
}

pub(crate) trait Typist: Sync {
    fn take(
        &self,
        input: Input,
        beat: Option<u64>,
        held: &Held,
    ) -> impl Future<Output = Took> + Send;
}

/// How what is typed was held while the pane could not be reached (#2879): its writer may not have
/// seen what the agent showed since.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// For less than `HOLDS`. `knew`: the agent was known to ask something as the first of it was
    /// typed, so it is the answer to what its writer saw.
    Brief {
        knew: bool,
    },
    Long,
}

impl Wait {
    /// Whether it may go into a question.
    fn answers(self) -> bool {
        self == Wait::Brief { knew: true }
    }
}

#[derive(Default)]
pub(crate) struct Held {
    /// It came in while a call before it was held.
    before: Option<Wait>,
    /// A call of its own was held.
    now: Mutex<Option<Wait>>,
}

impl Held {
    fn now(&self) -> Option<Wait> {
        *self.now.lock().unwrap()
    }

    fn wait(&self) -> Option<Wait> {
        self.now().or(self.before)
    }
}

/// How old a beat may be when its input is written.
pub(crate) const LATE_MS: u64 = 5_000;

/// What a view that types is told each second, and every input comes back with.
pub(crate) fn beat() -> String {
    json!({ "type": "beat", "at": wall_ms() }).to_string()
}

/// The wall clock, in ms: it goes on while a machine sleeps, a monotonic one does not.
pub(crate) fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `gate`, and the input not older than [`LATE_MS`] by `clock` at the moment of each write: a
/// line that stalled, or a machine that slept, hands over what was typed long ago.
pub(crate) struct Timely<'a, G, C> {
    pub(crate) gate: &'a G,
    /// The beat the input came with, made by this same clock.
    pub(crate) beat: Option<u64>,
    /// Whether an input without one is written all the same.
    pub(crate) may_lack: bool,
    pub(crate) clock: C,
}

impl<G: Gate, C: Fn() -> u64 + Sync> Gate for Timely<'_, G, C> {
    async fn may(&self) -> Result<bool, Fault> {
        let says = self.gate.may().await?;
        // Last, right before the write. One from the future is not one of this clock's.
        let in_time = match self.beat {
            Some(beat) => ((self.clock)().checked_sub(beat)).is_some_and(|ms| ms <= LATE_MS),
            None => self.may_lack,
        };
        if !in_time {
            return Err(Fault::new(Proof::Late, "it came too late"));
        }
        Ok(says)
    }

    fn asks_since(&self) -> Option<u64> {
        self.gate.asks_since()
    }

    fn file(&self, file: &str) -> Option<String> {
        self.gate.file(file)
    }

    fn failures(&self) -> &Failures {
        self.gate.failures()
    }
}

pub(crate) fn refused(why: &str) -> String {
    json!({ "type": "refused", "reason": why }).to_string()
}

/// What became of typed keys that are not confirmed (#2879), for a page to list them by it.
#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Fate {
    NotSent,
    MayHaveArrived,
    TooLate,
}

impl From<Proof> for Fate {
    fn from(proof: Proof) -> Fate {
        match proof {
            Proof::Refused | Proof::Unsent => Fate::NotSent,
            Proof::Unsure => Fate::MayHaveArrived,
            Proof::Late => Fate::TooLate,
        }
    }
}

/// `refused`, of typed keys.
pub(crate) fn refused_keys(why: &str, fate: Fate) -> Value {
    json!({ "type": "refused", "reason": why, "fate": fate })
}

pub(crate) const AT_PROMPT: &str = "the agent waits at a prompt";

fn at_prompt() -> String {
    let mut said = refused_keys(AT_PROMPT, Fate::NotSent);
    said["blocked"] = true.into();
    said.to_string()
}

/// Everything numbered up to `n` is written to the pane, or was refused by a message before this one.
pub(crate) fn confirmed(n: u64) -> String {
    json!({ "type": "typed", "n": n }).to_string()
}

/// One call that types.
enum Call<'a> {
    Text(&'a str),
    Paste(&'a str),
    Key(&'a str),
    /// The Enter of a composed message; not into a prompt, unless the person chose that.
    Enter {
        anyway: bool,
    },
}

/// Of what waited behind a call that was given up.
pub(crate) const BEHIND: &str = "what was typed before it did not go through";
/// Of what was held and is not typed into a question: its writer did nothing wrong. Said of all
/// that waited behind it too, as a page shows the last refusal.
const ASKS_NOW: &str = "the pane did not answer for a moment and the agent asks something now: \
                        look, then type it again";

/// How long one call of a page with no name has, from its first try, to go out: under `view`'s
/// `FAILING`, so what was not typed is named on the view it was typed into, and under [`LATE_MS`].
/// And the pause between two tries.
const TRIES: Duration = Duration::from_millis(if cfg!(test) { 1_000 } else { 4_000 });
const PAUSE: Duration = Duration::from_millis(50);
/// What a write that went out late in `TRIES` still has for its answer.
const ANSWER: Duration = Duration::from_millis(500);
/// What all checks of one try have, where the caller makes the next one itself: each has
/// [`SILENT`], so those of a slow multiplexer that answers fit.
const CHECKS: Duration = Duration::from_millis(if cfg!(test) { 3_000 } else { 12_000 });
/// What the write of such a try has for its answer, once sent: it is never made again, and giving
/// it up loses all that waits behind it. With `CHECKS` under the multiplexer's `CALL_TIMEOUT`, when
/// a view whose own check hangs as well ends.
const TYPED: Duration = Duration::from_millis(if cfg!(test) { 4_000 } else { 15_000 });

/// A call that waited longer goes into no question at all. One that waited less may answer one that
/// was known as it was typed: an answer to what is on the screen must not fail for one lost call.
/// Else it gets one look at the pane.
const HOLDS: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 300 });
/// How long the pane must have been without a question before what was held is typed: longer than
/// the 304 ms at most in which herdr was seen to say `blocked`, for a question whose shape on the
/// screen is not known. And how often it is looked at meanwhile.
const FREE: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 500 });
const LOOK: Duration = Duration::from_millis(50);

/// Asks the gate and makes the call, again as [`Tries`] says. The caller waits meanwhile, so
/// nothing typed later goes past it.
async fn put(gate: &impl Gate, target: &View, call: Call<'_>, held: &Held) -> Result<(), Fault> {
    let started = Instant::now();
    let until = started + TRIES;
    // What came in behind a held call finds a pane that was free for long enough already.
    let looks = |wait: Wait| (!wait.answers()).then_some(Duration::ZERO);
    let mut free = held.wait().and_then(looks);
    let knew = match held.wait() {
        Some(wait) => wait.answers(),
        None => gate.blocked(),
    };
    let mut tries = Tries {
        typed_once: target.new_call(),
        until,
        unsure: None,
    };
    while let Err(fault) = once(gate, target, &call, (until, ANSWER), free).await {
        let now = Instant::now();
        tries.failed(fault, now)?;
        let wait = match now - started >= HOLDS || held.wait() == Some(Wait::Long) {
            true => Wait::Long,
            false => Wait::Brief { knew },
        };
        *held.now.lock().unwrap() = Some(wait);
        free = match wait {
            Wait::Long => Some(FREE),
            brief => looks(brief),
        };
        tokio::time::sleep(PAUSE).await;
    }
    Ok(())
}

/// When one call is made again (#2879): while it is certain that nothing of it was sent, or while
/// the multiplexer types it only once however often it is made.
struct Tries {
    typed_once: bool,
    until: Instant,
    /// The last try that may have arrived: after it, no later one says that the call did not.
    unsure: Option<Fault>,
}

impl Tries {
    /// After a try that failed at `now`: `Ok` to make another, or what the call ends with.
    fn failed(&mut self, fault: Fault, now: Instant) -> Result<(), Fault> {
        let again = match fault.proof {
            Proof::Unsent => true,
            Proof::Unsure => self.typed_once,
            Proof::Refused | Proof::Late => false,
        };
        if !again {
            return Err(self.unsure.take().unwrap_or(fault));
        }
        let is_over = now + PAUSE >= self.until;
        if fault.proof == Proof::Unsure {
            self.unsure = Some(fault);
        } else if is_over && self.unsure.is_none() {
            return Err(fault);
        }
        match is_over {
            true => Err(Fault::unanswered()),
            false => Ok(()),
        }
    }
}

/// By when a check that is asked for now must be answered.
fn heard_by(until: Instant) -> tokio::time::Instant {
    until.min(Instant::now() + SILENT).into()
}

/// Asks the gate, in what is left of the time.
async fn check(gate: &impl Gate, until: Instant) -> Result<bool, Fault> {
    let checked = match tokio::time::timeout_at(heard_by(until), gate.may()).await {
        Ok(checked) => checked,
        Err(_) => {
            let why = "the check of the pane was not answered in time";
            Err(Fault::new(Proof::Unsent, why).broke(Broke::NoAnswer))
        }
    };
    checked.map_err(|mut fault| {
        gate.failures().note(Step::Check, &fault);
        // A check types nothing: after one that failed, nothing of the call was sent.
        if fault.proof == Proof::Unsure {
            fault.proof = Proof::Unsent;
        }
        fault
    })
}

/// Refused when the pane shows a question, by its screen, by the multiplexer (`says`) or by the
/// fleet.
async fn no_question(
    gate: &impl Gate,
    target: &View,
    says: bool,
    until: Instant,
) -> Result<(), Fault> {
    let asks = match tokio::time::timeout_at(heard_by(until), target.asks()).await {
        Ok(asks) => asks.map_err(|e| {
            let fault = Fault::new(Proof::Unsent, "the pane's screen could not be read");
            fault.broke(Broke::of(&e))
        }),
        Err(_) => {
            let why = "the pane's screen was not read in time";
            Err(Fault::new(Proof::Unsent, why).broke(Broke::NoAnswer))
        }
    };
    let asks = asks.inspect_err(|fault| gate.failures().note(Step::Check, fault))?;
    if says || asks || gate.blocked() {
        return Err(ASKS_NOW.into());
    }
    Ok(())
}

/// One try; with `free`, only after the pane was without a question for that long. Each check has
/// [`SILENT`] of what is left until `until`; after one that failed nothing is sent. The write has
/// what is left too, and `answer` at least: one that is not answered by then may have arrived, and
/// a multiplexer that hangs does not hold the pane for longer (#2879).
async fn once(
    gate: &impl Gate,
    target: &View,
    call: &Call<'_>,
    (until, answer): (Instant, Duration),
    free: Option<Duration>,
) -> Result<(), Fault> {
    let asked = Instant::now();
    check(gate, until).await?;
    if let Some(free) = free {
        // Only a look asked for after it counts: the multiplexer's word of a question comes late,
        // and a slow answer may be from before it. So the check above is no look, and it is asked
        // again with `free` zero too: where each call is slow, only the second answer tells of the
        // question (`what_was_held_waits_for_the_late_word_of_a_slow_herdr_too`).
        let counts = Instant::now() + free;
        let mut round = 2 * asked.elapsed();
        // The look is the last thing before the write, the multiplexer asked once for each.
        loop {
            let next = Instant::now() + LOOK;
            // One that would end after it is left out.
            let next = if next + round < counts { next } else { counts };
            tokio::time::sleep_until(next.into()).await;
            let asked = Instant::now();
            let says = check(gate, until).await?;
            no_question(gate, target, says, until).await?;
            if asked >= counts {
                break;
            }
            round = asked.elapsed();
        }
    }
    let write = async {
        gate.writes();
        match call {
            Call::Text(text) => target.text(text).await,
            Call::Paste(text) => target.paste(text).await,
            Call::Key(key) => target.key(key).await,
            Call::Enter { anyway } if !anyway && gate.blocked() => Err(AT_PROMPT.into()),
            Call::Enter { .. } => target.text("\r").await,
        }
    };
    // Each write to Orca starts a program of its own, which may be slow and arrive all the same.
    let written = if target.only_reads() {
        write.await
    } else {
        let end = until.max(Instant::now() + answer);
        (tokio::time::timeout_at(end.into(), write).await)
            .unwrap_or_else(|_| Err(Fault::unanswered()))
    };
    if let Err(fault) = &written {
        gate.failures().note(Step::Write, fault);
    }
    written
}

/// One try of `input` for a caller that makes the next one itself (#2879): of part 0, or of the
/// Enter behind a message, part 1. A multiplexer that hangs holds the pane no longer than
/// [`SILENT`] at a check and [`TYPED`] at the write, however long the caller goes on.
pub(crate) async fn one_try(
    gate: &impl Gate,
    target: &View,
    input: &Input,
    part: usize,
    until: Instant,
    free: Option<Duration>,
) -> Result<(), Fault> {
    let made;
    let call = match input {
        Input::Send { anyway, .. } if part == 1 => Call::Enter { anyway: *anyway },
        Input::Send { anyway, .. } if !anyway && gate.blocked() => return Err(AT_PROMPT.into()),
        Input::Send { text, files, .. } => {
            made = message(gate, text, files)?;
            Call::Paste(&made)
        }
        Input::File { file } => {
            made = gate.file(file).ok_or("the hub no longer has that file")?;
            Call::Paste(&made)
        }
        Input::Text { text } => Call::Text(text),
        Input::Paste { text } => Call::Paste(text),
        Input::Key { key } => Call::Key(key.name()),
        Input::History { .. } | Input::Fit { .. } | Input::Release | Input::Probe => return Ok(()),
    };
    let until = until.min(Instant::now() + CHECKS);
    once(gate, target, &call, (until, TYPED), free).await
}

/// Writes what `input` types, once the gate lets it.
pub(crate) async fn write(gate: &impl Gate, target: &View, input: Input, held: &Held) -> Took {
    let written = match &input {
        Input::Send {
            text,
            files,
            anyway,
        } => {
            // The page's state is seconds old: the gate asks its own, now.
            if !anyway && gate.blocked() {
                return Took::Answer(at_prompt());
            }
            return compose(gate, target, text, files, *anyway, held).await;
        }
        Input::Text { text } => put(gate, target, Call::Text(text), held).await,
        Input::Paste { text } => put(gate, target, Call::Paste(text), held).await,
        Input::Key { key } => put(gate, target, Call::Key(key.name()), held).await,
        Input::File { file } => match gate.file(file) {
            Some(path) => put(gate, target, Call::Paste(&path), held).await,
            None => Err("the hub no longer has that file".into()),
        },
        Input::History { .. } | Input::Fit { .. } | Input::Release | Input::Probe => {
            return Took::Quiet;
        }
    };
    match written {
        Ok(()) => Took::Written,
        Err(fault) => Took::failed(fault),
    }
}

/// The composer's message as one paste: the words, then each file's path. A line ends as the
/// Enter key does, and no other control is let in, so nothing can end the bracket early.
fn message(gate: &impl Gate, text: &str, files: &[String]) -> Result<String, String> {
    let text = text.replace("\r\n", "\n");
    let text: String = text
        .chars()
        .filter_map(|c| match c {
            '\n' => Some('\r'),
            '\t' => Some(c),
            c => (!c.is_control()).then_some(c),
        })
        .collect();
    let mut out = text.trim().to_string();
    if !files.is_empty() {
        if !out.is_empty() {
            out.push('\r');
        }
        for file in files {
            out.push_str(
                &gate
                    .file(file)
                    .ok_or("the hub no longer has a file of it")?,
            );
        }
    }
    if out.is_empty() {
        return Err("there is nothing to send".into());
    }
    Ok(out)
}

/// Pastes the message, then types Enter. Both are asked again between the two: an agent that left
/// after the paste must not leave an Enter to a shell, and a prompt that came up must not take it.
async fn compose(
    gate: &impl Gate,
    target: &View,
    text: &str,
    files: &[String],
    anyway: bool,
    held: &Held,
) -> Took {
    let pasted = match message(gate, text, files) {
        Ok(message) => put(gate, target, Call::Paste(&message), held).await,
        Err(why) => Err(why.into()),
    };
    if let Err(fault) = pasted {
        return Took::failed(fault);
    }
    match put(gate, target, Call::Enter { anyway }, held).await {
        Ok(()) => Took::Written,
        Err(fault) => {
            let not = match fault.proof {
                Proof::Unsure => "may not have been typed",
                _ => "was not typed",
            };
            let why = format!(
                "it was pasted into the pane, but Enter {not}: {}",
                fault.why
            );
            Took::Failed {
                fault: Fault::new(Proof::Unsure, why),
                gave_up: is_given_up(&fault),
            }
        }
    }
}

/// Types what comes in, one call at a time, so the pane gets it in the order typed, and says on
/// `out` what was written and what was not. Ends when either side of it is closed.
pub(crate) async fn type_in<M: From<String> + Send>(
    typist: impl Typist,
    mut inputs: mpsc::Receiver<Sent>,
    out: mpsc::Sender<M>,
) {
    let mut next_up = None;
    // The last number written and not yet said. It waits for room, never the typing.
    let mut unsaid = None;
    // How much had come in when a call was given up: none of it is typed after a gap that its
    // writer had not seen, and none has tries of its own.
    let mut behind = 0_usize;
    let mut why_behind = BEHIND;
    // How much had come in when a held call was typed: held as well.
    let mut waiting = 0_usize;
    let mut how = None;
    loop {
        let next = match next_up.take() {
            Some(input) => Some(input),
            None => loop {
                tokio::select! {
                    room = out.reserve(), if unsaid.is_some() => {
                        let Ok(room) = room else { return };
                        if let Some(n) = unsaid.take() {
                            room.send(confirmed(n).into());
                        }
                    }
                    input = inputs.recv() => break input,
                }
            },
        };
        let Some(Sent {
            mut input,
            mut n,
            mut beat,
            ..
        }) = next
        else {
            return;
        };
        let from = n;
        let is_behind = behind > 0;
        behind = behind.saturating_sub(1);
        let held = Held {
            before: how.filter(|_| waiting > 0),
            ..Held::default()
        };
        waiting = waiting.saturating_sub(1);
        // A call can take 100 ms while panes render: what was typed meanwhile goes as one
        // write. Enter and every control key stay their own write, so a program cannot read a
        // burst ending in one as a paste.
        while !is_behind && input.is_plain() {
            let Ok(more) = inputs.try_recv() else { break };
            match (&mut input, &more.input) {
                // Never one with a beat into one without: it would be judged by the other's.
                (Input::Text { text }, Input::Text { text: added })
                    if printable(added) && beat.is_some() == more.beat.is_some() =>
                {
                    text.push_str(added);
                    waiting = waiting.saturating_sub(1);
                    n = more.n;
                    // The oldest of them says how old the write is.
                    beat = beat.zip(more.beat).map(|(a, b)| a.min(b));
                }
                _ => {
                    next_up = Some(more);
                    break;
                }
            }
        }
        let is_typed = input.is_typed();
        let took = match is_behind && is_typed {
            true => Took::failed(Fault::from(why_behind)),
            false => typist.take(input, beat, &held).await,
        };
        let queued = inputs.len() + usize::from(next_up.is_some());
        if is_typed && !is_behind {
            let is_refused = matches!(took, Took::Failed { .. } | Took::Answer(_));
            // What was held goes in whole or ends at its first gap.
            let gave_up = matches!(took, Took::Failed { gave_up: true, .. });
            if gave_up || is_refused && held.wait().is_some() {
                (behind, waiting) = (queued, 0);
                why_behind = match &took {
                    Took::Failed { fault, .. } if fault.why == ASKS_NOW => ASKS_NOW,
                    _ => BEHIND,
                };
            } else if let Some(wait) = held.now() {
                (waiting, how) = (queued, Some(wait));
            }
        }
        let answer = match took {
            Took::Quiet => None,
            Took::Written => {
                unsaid = n.or(unsaid);
                if let Some(written) = unsaid
                    && let Ok(room) = out.try_reserve()
                {
                    room.send(confirmed(written).into());
                    unsaid = None;
                }
                None
            }
            Took::Answer(answer) => Some(answer),
            Took::Failed { fault, .. } => {
                Some(refused_keys(&fault.why, fault.proof.into()).to_string())
            }
        };
        if let Some(mut answer) = answer {
            // What was written before it is said first, so it does not cover this one.
            if let Some(written) = unsaid.take()
                && out.send(confirmed(written).into()).await.is_err()
            {
                return;
            }
            if let Some(n) = n
                && let Ok(Value::Object(mut said)) = serde_json::from_str(&answer)
            {
                said.insert("n".into(), n.into());
                // The keys of one write, first to last.
                said.insert("from".into(), from.unwrap_or(n).into());
                answer = Value::Object(said).to_string();
            }
            if out.send(answer.into()).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct Open;

    impl Gate for Open {
        async fn may(&self) -> Result<bool, Fault> {
            Ok(false)
        }
        fn asks_since(&self) -> Option<u64> {
            None
        }
        fn file(&self, _: &str) -> Option<String> {
            None
        }
        fn failures(&self) -> &Failures {
            unreachable!("no call is made")
        }
    }

    /// What a call ends with whose tries fail like `fails`, the last of them as its time is over;
    /// `None` while it would be made again.
    fn ends(typed_once: bool, fails: &[Proof], is_over: bool) -> Option<Proof> {
        let now = Instant::now();
        let mut tries = Tries {
            typed_once,
            until: now + TRIES,
            unsure: None,
        };
        let (last, before) = fails.split_last().unwrap();
        for proof in before {
            assert_eq!(tries.failed(Fault::new(*proof, "no"), now), Ok(()));
        }
        let at = if is_over { tries.until } else { now };
        let end = tries.failed(Fault::new(*last, "no"), at);
        end.err().map(|fault| fault.proof)
    }

    /// #2879: nothing is typed a second time on a guess, and what may have arrived is never said
    /// not to have been sent.
    #[test]
    fn a_call_that_may_have_arrived_is_made_again_only_where_it_is_typed_once() {
        use Proof::{Refused, Unsent, Unsure};
        assert_eq!(ends(false, &[Unsent], false), None);
        assert_eq!(ends(false, &[Unsure], false), Some(Unsure));
        assert_eq!(ends(false, &[Unsent, Unsure], false), Some(Unsure));
        assert_eq!(ends(true, &[Unsure], false), None);
        assert_eq!(ends(true, &[Unsure, Unsent], false), None);
        // An agent that left, or a prompt that came up, after a try that may have arrived.
        assert_eq!(ends(true, &[Unsure, Unsent, Refused], false), Some(Unsure));
        assert_eq!(ends(true, &[Unsent, Refused], false), Some(Refused));
        // The time is over.
        assert_eq!(ends(true, &[Unsure, Unsent], true), Some(Unsure));
        assert_eq!(ends(true, &[Unsure], true), Some(Unsure));
        assert_eq!(ends(true, &[Unsent], true), Some(Unsent));
    }

    /// The clock is the gate's to be given: a sleep is a test without waiting.
    #[tokio::test]
    async fn an_input_is_written_only_within_its_time_of_the_clock() {
        let now = AtomicU64::new(10_000);
        let may_lack = async |beat: Option<u64>, may_lack: bool| {
            let timely = Timely {
                gate: &Open,
                beat,
                may_lack,
                clock: || now.load(Ordering::SeqCst),
            };
            timely.may().await
        };
        let may = async |beat| may_lack(beat, false).await;
        assert_eq!(may(Some(10_000)).await, Ok(false));
        assert_eq!(may(Some(10_000 - LATE_MS)).await, Ok(false));
        for late in [None, Some(10_001), Some(10_000 - LATE_MS - 1)] {
            let no = Err(Fault::new(Proof::Late, "it came too late"));
            assert_eq!(may(late).await, no, "{late:?}");
        }
        // The hub's own panes take a page that says none, and still refuse a late one.
        assert_eq!(may_lack(None, true).await, Ok(false));
        assert!(may_lack(Some(10_001), true).await.is_err());
        assert!(may_lack(Some(1), true).await.is_err());
        // Asked again at each write: the Enter of a message whose paste was in time.
        let beat = Some(10_000);
        assert_eq!(may(beat).await, Ok(false));
        now.store(3_600_000, Ordering::SeqCst);
        assert!(may(beat).await.is_err());
    }
}
