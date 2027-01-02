//! Types for one page's name into one pane (#2879): asks the tables of [`crate::pane_writer`]
//! before each step and says each input's end to the page's newest socket. It lives on between
//! two sockets of the page, so that what is sent again is not typed twice.

use std::collections::VecDeque;
#[cfg(test)]
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};

use crate::mux::view::{Broke, Fault, Proof, SILENT, View};
use crate::pane_failures::Failures;
use crate::pane_input::{
    self, AT_PROMPT, BEHIND, Fate, Gate, Input, Sent, confirmed, printable, refused_keys, wall_ms,
};
use crate::pane_writer::{Event, Line, LineEvent, Page, Span, Told, Writer};

/// One typed input of a page that has a name.
pub(crate) struct Numbered {
    pub(crate) n: u64,
    /// When it was typed, in ms of this machine's wall clock.
    pub(crate) pressed: u64,
    /// The page kept it back or sends it again.
    pub(crate) kept: bool,
    pub(crate) input: Input,
}

pub(crate) enum Word {
    Opened {
        line: u64,
        out: mpsc::UnboundedSender<String>,
        way: u64,
    },
    Input {
        line: u64,
        input: Numbered,
    },
    Heard {
        line: u64,
        n: u64,
    },
    Closed {
        line: u64,
    },
    Stop {
        why: String,
    },
    /// The program ends in order: the call under way ends, the page gets its last word.
    Last {
        done: oneshot::Sender<()>,
    },
}

/// What a page with a name says beside its inputs.
#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Says {
    /// `sent`: the newest number it has sent; `ended`: up to where each has its end.
    Name {
        name: String,
        sent: u64,
        ended: u64,
        /// The newest beat it has and how many ms ago that came, as with an input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        beat: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
        /// Who opened the page: the hub's word to a host, never the page's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// It knows the end of everything up to `n`, and has sent nothing newer.
    Heard { n: u64 },
}

/// What a page says of itself with its name.
#[derive(Clone, Copy)]
pub(crate) struct Start {
    pub(crate) sent: u64,
    pub(crate) ended: u64,
    /// How long its name was on the way: what the first input's is measured by.
    pub(crate) way: u64,
}

impl Start {
    /// Of a name that came just now. With no beat no way is known, and none counts as long.
    pub(crate) fn now(sent: u64, ended: u64, beat: Option<u64>, after: Option<u64>) -> Start {
        let said = beat.map(|b| b.saturating_add(after.unwrap_or(0)));
        let way = said.map_or(0, |said| wall_ms().saturating_sub(said));
        Start { sent, ended, way }
    }
}

/// The longest a name may be.
const NAME: usize = 64;
/// The names that are kept, and how long one is that nobody comes back to.
const NAMES: usize = 256;
const FORGET: Duration = Duration::from_secs(600);
/// The most that waits for one page. With more its socket ends, and it sends the rest again.
const WAITING: usize = 1024;

/// What a name belongs to. Any other finds it not known: nobody gets another's results.
pub(crate) struct Owner<O> {
    pub(crate) name: String,
    /// Who opened the socket.
    pub(crate) opener: O,
    pub(crate) agent: String,
    pub(crate) life: String,
    pub(crate) target: View,
}

struct Kept<O> {
    owner: Owner<O>,
    words: mpsc::Sender<Word>,
    line: watch::Receiver<Line>,
}

/// The writers of one program, for its orderly end.
#[derive(Default)]
pub(crate) struct Ends {
    /// `None`: the program ends, and no page begins.
    words: Mutex<Option<Vec<mpsc::Sender<Word>>>>,
    /// One more for each socket that still has something to say.
    sockets: Arc<()>,
}

/// Those of this program, once it has any.
static MINE: OnceLock<Arc<Ends>> = OnceLock::new();
/// The longest the end of a program waits for its last words.
pub(crate) const LAST: Duration = Duration::from_millis(500);

impl Ends {
    pub(crate) fn new() -> Arc<Ends> {
        Arc::new(Ends {
            words: Mutex::new(Some(Vec::new())),
            sockets: Arc::default(),
        })
    }

    /// The program ends by these.
    pub(crate) fn are_mine(self: &Arc<Self>) {
        let _ = MINE.set(self.clone());
    }

    fn words(&self) -> MutexGuard<'_, Option<Vec<mpsc::Sender<Word>>>> {
        self.words.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the program ends: a page that comes now is sent to the next one.
    pub(crate) fn is_ending(&self) -> bool {
        self.words().is_none()
    }

    /// Each page is told up to where all is settled and that nothing after it will be typed, as
    /// far as [`LAST`] allows. Nothing is typed afterwards.
    pub(crate) async fn last_word(&self) {
        let writers = self.words().take().unwrap_or_default();
        let ended = async {
            let mut ends = Vec::new();
            for words in writers {
                let (done, ended) = oneshot::channel();
                if words.send(Word::Last { done }).await.is_ok() {
                    ends.push(ended);
                }
            }
            for ended in ends {
                let _ = ended.await;
            }
            // Said, and now sent: a socket goes once it has written all.
            while Arc::strong_count(&self.sockets) > 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let _ = tokio::time::timeout(LAST, ended).await;
    }
}

/// Before this program ends in order or replaces itself (#2879).
pub(crate) async fn last_word() {
    if let Some(mine) = MINE.get() {
        mine.last_word().await;
    }
}

fn is_ignored(signal: i32) -> bool {
    // SAFETY: with no new action it only writes the current one into `now`.
    unsafe {
        let mut now: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut now) == 0
            && now.sa_sigaction == libc::SIG_IGN
    }
}

/// Has a stop of the service and Ctrl+C say the last word first. Then the program ends by the
/// same signal, as it did before. On a thread of its own: one that hangs elsewhere ends too.
pub(crate) fn end_with_a_last_word() {
    std::thread::spawn(|| {
        use tokio::signal::unix::{SignalKind, signal};
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let Ok(runtime) = runtime.enable_all().build() else {
            return;
        };
        let got = runtime.block_on(async {
            // One that is ignored stays so, as in a program started with `&` from a script.
            let caught = |kind: SignalKind| match is_ignored(kind.as_raw_value()) {
                true => None,
                false => signal(kind).ok(),
            };
            let mut term = caught(SignalKind::terminate());
            let mut int = caught(SignalKind::interrupt());
            let got = tokio::select! {
                Some(()) = async { term.as_mut()?.recv().await } => SignalKind::terminate(),
                Some(()) = async { int.as_mut()?.recv().await } => SignalKind::interrupt(),
                // Neither is caught: each does what it did before.
                else => return None,
            };
            last_word().await;
            Some(got.as_raw_value())
        });
        if let Some(signal) = got {
            // SAFETY: both only take a signal's number; the default action ends this process.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
                libc::raise(signal);
            }
            std::process::exit(128 + signal);
        }
    });
}

/// The pages that gave their name.
pub(crate) struct Names<O> {
    kept: Vec<Kept<O>>,
    pub(crate) ends: Arc<Ends>,
    /// The number of the last socket.
    lines: u64,
}

impl<O> Default for Names<O> {
    fn default() -> Self {
        Names {
            kept: Vec::new(),
            ends: Ends::new(),
            lines: 0,
        }
    }
}

/// One socket of a page that gave its name.
pub(crate) struct Joined {
    pub(crate) line: u64,
    pub(crate) words: mpsc::Sender<Word>,
    /// Whether the name was known.
    pub(crate) known: bool,
    /// What the page is told. Ends when a newer socket of the page took over, or this one brought
    /// more than waits for one.
    pub(crate) said: mpsc::UnboundedReceiver<String>,
    /// Kept until the socket has written what it was told.
    pub(crate) open: Arc<()>,
}

impl<O: PartialEq> Names<O> {
    /// `None`: the page types without a name, as every name is taken by an open page.
    pub(crate) fn join(
        &mut self,
        owner: Owner<O>,
        Start { sent, ended, way }: Start,
        hand: impl Hand + Send + 'static,
    ) -> Option<Joined> {
        if owner.name.is_empty() || owner.name.len() > NAME {
            return None;
        }
        self.kept.retain(|k| !k.words.is_closed());
        self.lines += 1;
        let line = self.lines;
        let (out, said) = mpsc::unbounded_channel();
        let is_it = |k: &Kept<O>| {
            let of = &k.owner;
            of.name == owner.name && of.opener == owner.opener && of.agent == owner.agent
        };
        if let Some(at) = self.kept.iter().position(is_it) {
            let of = &self.kept[at];
            if of.owner.life == owner.life && of.owner.target.is_same(&owner.target) {
                let words = of.words.clone();
                words.try_send(Word::Opened { line, out, way }).ok()?;
                let known = true;
                return Some(Joined {
                    line,
                    words,
                    known,
                    said,
                    open: self.ends.sockets.clone(),
                });
            }
            let why = "the agent was replaced".to_string();
            let _ = self.kept.remove(at).words.try_send(Word::Stop { why });
        }
        if self.kept.len() >= NAMES {
            let away = |k: &Kept<O>| match *k.line.borrow() {
                Line::Away { since, .. } => Some(since),
                Line::Open { .. } | Line::Forgotten => None,
            };
            let of = self.kept.iter().enumerate();
            let (_, oldest) = of.filter_map(|(i, k)| Some((away(k)?, i))).min()?;
            self.kept.remove(oldest);
        }
        let (words, heard) = mpsc::channel(WAITING);
        {
            let mut all = self.ends.words();
            let all = all.as_mut()?;
            all.retain(|w| !w.is_closed());
            all.push(words.clone());
        }
        let page = Page::new(line, sent, ended);
        // Nobody knows what became of them, and none may pass for typed later.
        let unknown = (ended < sent).then(|| End {
            span: Span {
                first: ended + 1,
                last: sent,
            },
            why: UNKNOWN.into(),
            fate: Fate::MayHaveArrived,
        });
        let (now, seen) = watch::channel(page.line());
        let page = (page, unknown, way);
        tokio::spawn(keep(hand, Times::REAL, page, (line, out), heard, now));
        self.kept.push(Kept {
            owner,
            words: words.clone(),
            line: seen,
        });
        Some(Joined {
            line,
            words,
            known: false,
            said,
            open: self.ends.sockets.clone(),
        })
    }
}

/// What a page is told once it gave its name.
pub(crate) fn named(page: Option<&Joined>) -> String {
    let known = page.is_some_and(|p| p.known);
    json!({ "type": "named", "on": page.is_some(), "known": known }).to_string()
}

/// What the page is told by its writer; never, for one without a name. Cancel safe.
pub(crate) async fn said_to(page: &mut Option<Joined>) -> Option<String> {
    match page {
        Some(page) => page.said.recv().await,
        None => std::future::pending().await,
    }
}

impl Joined {
    /// `Err`: the socket ends, and the page sends it again.
    pub(crate) async fn input(&self, sent: Sent) -> Result<(), ()> {
        let line = self.line;
        // One with no number has no answer that names it, so none is left out in silence.
        let n = sent.n.ok_or(())?;
        let input = Numbered {
            n,
            // With no beat it is of no known age: too old.
            pressed: sent
                .beat
                .map_or(0, |b| b.saturating_add(sent.after.unwrap_or(0))),
            kept: sent.kept,
            input: sent.input,
        };
        self.say(Word::Input { line, input }).await
    }

    pub(crate) async fn say(&self, word: Word) -> Result<(), ()> {
        self.words.send(word).await.map_err(|_| ())
    }
}

/// The hand of a real pane.
pub(crate) struct Real<G> {
    gate: G,
    target: View,
    begun: Mutex<Option<Instant>>,
}

impl<G> Real<G> {
    pub(crate) fn new(gate: G, target: &View) -> Real<G> {
        Real {
            gate,
            target: target.clone(),
            begun: Mutex::default(),
        }
    }
}

impl<G: Gate> Hand for Real<G> {
    async fn once(
        &self,
        input: &Input,
        part: usize,
        until: Instant,
        free: Option<Duration>,
    ) -> Result<(), Fault> {
        let gate = Awake {
            gate: &self.gate,
            began: (Instant::now(), wall_ms()),
            begun: &self.begun,
        };
        *self.begun.lock().unwrap_or_else(|e| e.into_inner()) = None;
        pane_input::one_try(&gate, &self.target, input, part, until, free).await
    }

    fn begun(&self) -> Option<Instant> {
        *self.begun.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new_call(&self) -> bool {
        self.target.new_call()
    }

    fn asks_since(&self) -> Option<u64> {
        self.gate.asks_since()
    }

    fn now(&self) -> u64 {
        wall_ms()
    }
}

/// Whether the machine slept between two looks at both clocks, or its clock was set forward.
fn slept((then, wall): (Instant, u64), now: u64, slept: Duration) -> bool {
    let ran = then.elapsed() + slept;
    u128::from(now.saturating_sub(wall)) > ran.as_millis()
}

/// `gate`, and no sleep of the machine since the try began: asked right before the write.
struct Awake<'a, G> {
    gate: &'a G,
    began: (Instant, u64),
    begun: &'a Mutex<Option<Instant>>,
}

impl<G: Gate> Gate for Awake<'_, G> {
    async fn may(&self) -> Result<bool, Fault> {
        let says = self.gate.may().await?;
        match slept(self.began, wall_ms(), Times::REAL.slept) {
            true => Err(Fault::new(Proof::Late, TOO_LATE)),
            false => Ok(says),
        }
    }

    fn writes(&self) {
        *self.begun.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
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

/// What the keeper asks of the pane.
pub(crate) trait Hand: Sync {
    /// One try of part `part` of `input`; with `free`, only after the pane was without a question
    /// for that long.
    fn once(
        &self,
        input: &Input,
        part: usize,
        until: Instant,
        free: Option<Duration>,
    ) -> impl Future<Output = Result<(), Fault>> + Send;
    /// When the write of the last try began, if it came so far.
    fn begun(&self) -> Option<Instant>;
    /// The next part is another call. Whether the multiplexer types a call only once.
    fn new_call(&self) -> bool;
    /// Since when the agent is known to ask something, by the clock of `now`.
    fn asks_since(&self) -> Option<u64>;
    /// The wall clock, in ms.
    fn now(&self) -> u64;
}

/// How long things may take; a test's are shorter.
#[derive(Clone, Copy)]
pub(crate) struct Times {
    /// From the press to the last try.
    pub(crate) holds: Duration,
    /// Between two tries.
    pub(crate) pause: Duration,
    /// A wait this long goes into no question at all.
    pub(crate) long: Duration,
    /// How long the pane was without one before.
    pub(crate) free: Duration,
    /// How long that holds for what waits behind it: an answer may take longer.
    pub(crate) proof: Duration,
    /// What the call under way has when the program ends.
    pub(crate) last: Duration,
    /// How often the clock is looked at, and by how much it jumps after a sleep.
    pub(crate) tick: Duration,
    pub(crate) slept: Duration,
}

impl Times {
    pub(crate) const REAL: Times = Times {
        holds: Duration::from_secs(60),
        pause: Duration::from_millis(50),
        long: Duration::from_millis(300),
        free: Duration::from_millis(500),
        proof: SILENT,
        // Within `LAST`, with time left to send the word.
        last: Duration::from_millis(400),
        tick: Duration::from_secs(1),
        slept: Duration::from_secs(5),
    };
}

/// What waits in the queue of the page's newest socket.
enum Queued {
    Input(Numbered),
    Heard(u64),
}

/// The end of some inputs that were not typed, for a page that sends them again.
pub(crate) struct End {
    span: Span,
    why: String,
    fate: Fate,
}

/// Of a name that this program does not know, with something unanswered.
const UNKNOWN: &str = "the program that had it ended";
const TOO_LATE: &str = "it came too late";

struct Keeper<'a, H> {
    hand: &'a H,
    times: Times,
    page: Page,
    out: Option<(u64, mpsc::UnboundedSender<String>)>,
    /// The page's line, for whoever keeps the names.
    seen: watch::Sender<Line>,
    queue: VecDeque<Queued>,
    /// The ends of the one gap that the page has not heard of.
    gap: Vec<End>,
    /// The shortest way on this socket, of its name or of an input: from the press to here.
    way: u64,
    /// What is queued came in behind a call that was held.
    is_behind: bool,
    /// When a held call was typed after the pane was free for long enough, and the queue is not
    /// empty since: for `Times::proof` what is in it needs one look.
    proved: Option<Instant>,
    /// The two clocks as last looked at.
    clocks: (Instant, u64),
    /// Up to when what was pressed is refused: the machine slept then.
    slept: Option<u64>,
    last: Option<oneshot::Sender<()>>,
}

/// Ends when `words` does, or with the program's last word.
pub(crate) async fn keep(
    hand: impl Hand,
    times: Times,
    (page, unknown, way): (Page, Option<End>, u64),
    out: (u64, mpsc::UnboundedSender<String>),
    mut words: mpsc::Receiver<Word>,
    seen: watch::Sender<Line>,
) {
    let clocks = (Instant::now(), hand.now());
    let mut keeper = Keeper {
        hand: &hand,
        times,
        page,
        out: Some(out),
        seen,
        queue: VecDeque::new(),
        gap: unknown.into_iter().collect(),
        way,
        is_behind: false,
        proved: None,
        clocks,
        slept: None,
        last: None,
    };
    let mut tick = tokio::time::interval(times.tick);
    loop {
        keeper.queued(&mut words, &mut tick).await;
        if keeper.last.is_some() {
            return keeper.last_word();
        }
        tokio::select! {
            word = words.recv() => match word {
                Some(word) => keeper.hear(word),
                None => return,
            },
            line = left(keeper.out.clone()) => keeper.closed(line),
            _ = tick.tick() => {
                keeper.look_at_clocks();
                if keeper.is_forgotten() {
                    return;
                }
            }
        }
    }
}

/// The socket nobody listens for any more: its task may be dropped before it can say so.
async fn left(out: Option<(u64, mpsc::UnboundedSender<String>)>) -> u64 {
    match out {
        Some((line, out)) => {
            out.closed().await;
            line
        }
        None => std::future::pending().await,
    }
}

impl<H: Hand> Keeper<'_, H> {
    fn say(&self, text: String) {
        if let Some((_, out)) = &self.out {
            let _ = out.send(text);
        }
    }

    fn step(&mut self, event: Event, why: &str) {
        if let Ok(Some((span, told))) = self.page.step(event) {
            self.told(span, told, why);
        }
    }

    /// Says the end of `span`, and keeps it for a page that did not get it.
    fn told(&mut self, span: Span, told: Told, why: &str) {
        let fate = match told {
            Told::Typed => return self.say(confirmed(span.last)),
            Told::NotSent => Fate::NotSent,
            Told::MayHaveArrived => Fate::MayHaveArrived,
            Told::TooLate => Fate::TooLate,
        };
        let end = End {
            span,
            why: why.into(),
            fate,
        };
        self.say(end.text(span));
        // What is refused behind a gap is one entry, however much it is.
        match self.gap.last_mut() {
            Some(last) if last.is_followed_by(&end) => last.span.last = end.span.last,
            _ => self.gap.push(end),
        }
    }

    fn hear(&mut self, word: Word) {
        self.heard(word);
        let _ = self.seen.send_replace(self.page.line());
    }

    fn heard(&mut self, word: Word) {
        match word {
            Word::Opened { line, out, way } => {
                let Ok(told) = self.page.line_step(LineEvent::Opened { line }) else {
                    return;
                };
                self.drop_line();
                self.out = Some((line, out));
                self.way = way;
                if let Some((span, told)) = told {
                    self.told(span, told, GONE);
                }
                // A page that comes back is told what it may have missed.
                for end in &self.gap {
                    self.say(end.text(end.span));
                }
                // After them: it covers what was refused before it.
                if let Some(settled) = self.settled() {
                    self.say(confirmed(settled));
                }
            }
            Word::Input { line, .. } if self.queue.len() >= WAITING => self.closed(line),
            Word::Input { line, mut input } if self.is_newest(line) => {
                // Two clocks, each rounded: a moment ahead of this one is now.
                let now = self.hand.now();
                if input.pressed.saturating_sub(now) <= self.times.slept.as_millis() as u64 {
                    input.pressed = input.pressed.min(now);
                }
                let way = now.saturating_sub(input.pressed);
                if !input.kept {
                    self.way = self.way.min(way);
                }
                self.queue.push_back(Queued::Input(input));
            }
            Word::Heard { line, n } if self.is_newest(line) => {
                self.queue.push_back(Queued::Heard(n));
            }
            Word::Closed { line } => self.closed(line),
            Word::Stop { why } => self.step(Event::Stop { why: why.clone() }, &why),
            Word::Last { done } => self.last = Some(done),
            Word::Input { .. } | Word::Heard { .. } => {}
        }
    }

    /// Nobody came back to the name for long enough. No call is under way here.
    fn is_forgotten(&mut self) -> bool {
        let Line::Away { since, .. } = self.page.line() else {
            return false;
        };
        let away = self.hand.now().saturating_sub(since);
        away > FORGET.as_millis() as u64
            && self.page.line_step(LineEvent::Old { busy: false }).is_ok()
    }

    fn closed(&mut self, line: u64) {
        let at = self.hand.now();
        if let Ok(told) = self.page.line_step(LineEvent::Closed { line, at }) {
            if let Some((span, told)) = told {
                self.told(span, told, GONE);
            }
            self.drop_line();
        }
        let _ = self.seen.send_replace(self.page.line());
    }

    fn is_newest(&self, line: u64) -> bool {
        self.out.as_ref().is_some_and(|(newest, _)| *newest == line)
    }

    /// The page still has what waited, and sends it again.
    fn drop_line(&mut self) {
        self.out = None;
        self.queue.clear();
        (self.is_behind, self.proved) = (false, None);
    }

    fn settled(&self) -> Option<u64> {
        match self.page.writer() {
            Writer::Idle { settled }
            | Writer::GivenUp { settled }
            | Writer::Stopped { settled, .. } => Some(*settled),
            Writer::Writing { .. } | Writer::Held { .. } => None,
        }
    }

    /// A clock that jumped: the machine slept, and what was typed before it is refused.
    fn look_at_clocks(&mut self) {
        let (before, now) = (self.clocks, self.hand.now());
        self.clocks = (Instant::now(), now);
        if slept(before, now, self.times.slept) {
            self.slept = Some(self.clocks.1);
            self.step(Event::Slept, TOO_LATE);
        }
    }

    fn is_late(&self, pressed: u64) -> bool {
        let now = self.hand.now();
        // One from the future is of a clock that was set back since.
        let old =
            (now.checked_sub(pressed)).is_none_or(|ms| ms > self.times.holds.as_millis() as u64);
        old || self.slept.is_some_and(|at| pressed < at)
    }

    /// Types what is queued, one write after the other.
    async fn queued(&mut self, words: &mut mpsc::Receiver<Word>, tick: &mut tokio::time::Interval) {
        while self.last.is_none()
            && let Some(next) = self.queue.pop_front()
        {
            let input = match next {
                Queued::Heard(n) => {
                    let line = self.out.as_ref().map_or(0, |(line, _)| *line);
                    if self.page.step(Event::Heard { n, line }).is_ok() {
                        self.gap.clear();
                    }
                    continue;
                }
                Queued::Input(input) => input,
            };
            if self.settled().is_some_and(|settled| input.n <= settled) {
                self.say_again(input.n);
                continue;
            }
            let write = self.joined(input);
            self.look_at_clocks();
            self.write(write, words, tick).await;
        }
        if self.queue.is_empty() {
            (self.is_behind, self.proved) = (false, None);
        }
    }

    /// An input that has its end already says it again.
    fn say_again(&self, n: u64) {
        let of = |end: &&End| (end.span.first..=end.span.last).contains(&n);
        let text = match self.gap.iter().find(of) {
            Some(end) => end.text(Span { first: n, last: n }),
            None => confirmed(n),
        };
        self.say(text);
    }
}

const GONE: &str = "the page's connection broke";
const PASTED: &str = "it was pasted into the pane, but Enter was not typed";

/// The calls one input is typed with: a message is pasted, then its Enter.
fn parts(input: &Input) -> usize {
    match input {
        Input::Send { .. } => 2,
        _ => 1,
    }
}

impl End {
    fn is_followed_by(&self, next: &End) -> bool {
        self.span.last + 1 == next.span.first && self.why == next.why && self.fate == next.fate
    }

    fn text(&self, span: Span) -> String {
        let mut said = refused_keys(&self.why, self.fate);
        said["from"] = span.first.into();
        said["n"] = span.last.into();
        if self.why == AT_PROMPT {
            // The page offers to send its message anyway.
            said["blocked"] = true.into();
        }
        said.to_string()
    }
}

/// One write: inputs that go in together.
struct Write {
    span: Span,
    /// Of the oldest of them.
    pressed: u64,
    kept: bool,
    input: Input,
}

impl<H: Hand> Keeper<'_, H> {
    /// `first` with what was typed right behind it, as one write. Enter and every control key
    /// stay their own, so a program cannot read a burst ending in one as a paste.
    fn joined(&mut self, first: Numbered) -> Write {
        let mut write = Write {
            span: Span {
                first: first.n,
                last: first.n,
            },
            pressed: first.pressed,
            kept: first.kept,
            input: first.input,
        };
        while let Input::Text { text } = &mut write.input
            && printable(text)
            && let Some(Queued::Input(more)) = self.queue.front()
            && more.n == write.span.last + 1
            && let Input::Text { text: added } = &more.input
            && printable(added)
        {
            text.push_str(added);
            write.span.last = more.n;
            write.pressed = write.pressed.min(more.pressed);
            write.kept |= more.kept;
            self.queue.pop_front();
        }
        write
    }

    /// What the pane must be before `write` goes in, by how it waited.
    fn free(&self, write: &Write, tried: bool) -> Option<Duration> {
        let age = self.hand.now().saturating_sub(write.pressed);
        let waited = age.saturating_sub(self.way);
        let long = self.times.long.as_millis() as u64;
        if !(write.kept || tried || self.is_behind || waited >= long) {
            return None;
        }
        if waited >= long {
            let holds = (self.proved).is_some_and(|at| at.elapsed() < self.times.proof);
            return Some(match holds && !tried {
                true => Duration::ZERO,
                false => self.times.free,
            });
        }
        // The answer to a question that was known as it was typed.
        let knew = (self.hand.asks_since()).is_some_and(|since| since <= write.pressed);
        (!knew).then_some(Duration::ZERO)
    }

    async fn write(
        &mut self,
        write: Write,
        words: &mut mpsc::Receiver<Word>,
        tick: &mut tokio::time::Interval,
    ) {
        let Some(line) = self.out.as_ref().map(|(line, _)| *line) else {
            return;
        };
        let (span, late) = (write.span, self.is_late(write.pressed));
        let why = match self.page.writer() {
            Writer::Stopped { why, .. } => why.clone(),
            Writer::Idle { settled } if late && span.first == settled + 1 => TOO_LATE.into(),
            _ => BEHIND.into(),
        };
        self.step(Event::Take { span, line, late }, &why);
        let age = Duration::from_millis(self.hand.now().saturating_sub(write.pressed));
        let until = Instant::now() + self.times.holds.saturating_sub(age);
        let mut once = self.hand.new_call();
        let (mut part, mut tried) = (0, false);
        let mut last_why = BEHIND.to_string();
        loop {
            let id = match self.page.writer() {
                Writer::Writing { call, .. } => call.id,
                Writer::Held { .. } => {
                    self.rest(words, tick).await;
                    // It may have ended meanwhile.
                    if !matches!(self.page.writer(), Writer::Held { .. }) {
                        return;
                    }
                    if self.last.is_some() {
                        // It was not typed: the page sends it to the next program.
                        self.step(Event::LineGone { line }, &last_why);
                        return;
                    }
                    self.look_at_clocks();
                    if !matches!(self.page.writer(), Writer::Held { .. }) {
                        return;
                    }
                    let is_over = Instant::now() >= until || self.is_late(write.pressed);
                    let next = if is_over {
                        Event::TimeOver
                    } else {
                        Event::Retry
                    };
                    self.step(next, &last_why);
                    continue;
                }
                _ => return,
            };
            let free = self.free(&write, tried);
            let Some(ended) = self
                .one_try(&write.input, part, until, free, words, tick)
                .await
            else {
                return;
            };
            let event = match &ended {
                Ok(()) if part + 1 < parts(&write.input) => {
                    part += 1;
                    once = self.hand.new_call();
                    // The rest is another call; what is in the pane stays there.
                    self.step(Event::Unsure { id, once: true }, PASTED);
                    if matches!(self.page.writer(), Writer::Held { .. }) {
                        self.step(Event::Retry, PASTED);
                    }
                    last_why = PASTED.into();
                    continue;
                }
                Ok(()) => Event::Typed { id },
                Err(fault) => match fault.proof {
                    Proof::Unsent => Event::Unsent { id },
                    Proof::Unsure if fault.broke == Some(Broke::NoAnswer) => {
                        Event::Unanswered { id }
                    }
                    Proof::Unsure => Event::Unsure { id, once },
                    Proof::Refused | Proof::Late => Event::Refused { id },
                },
            };
            if let Err(fault) = &ended {
                last_why = match part {
                    0 => fault.why.clone(),
                    _ => format!("{PASTED}: {}", fault.why),
                };
            }
            if ended.is_ok() && free == Some(self.times.free) {
                self.proved = self.hand.begun();
            }
            self.is_behind |= tried || free.is_some();
            self.step(event, &last_why);
            tried = true;
        }
    }

    /// One try, while the page's words are heard. `None`: typing was stopped, and with it the try.
    async fn one_try(
        &mut self,
        input: &Input,
        part: usize,
        until: Instant,
        free: Option<Duration>,
        words: &mut mpsc::Receiver<Word>,
        tick: &mut tokio::time::Interval,
    ) -> Option<Result<(), Fault>> {
        let hand = self.hand;
        let mut trying = std::pin::pin!(hand.once(input, part, until, free));
        let mut end = None;
        loop {
            // The program ends: the call has a moment.
            if self.last.is_some() && end.is_none() {
                end = Some(Instant::now() + self.times.last);
            }
            let over = async {
                match end {
                    Some(end) => tokio::time::sleep_until(end.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                ended = &mut trying => return Some(ended),
                Some(word) = words.recv() => {
                    self.hear(word);
                    if matches!(self.page.writer(), Writer::Stopped { .. }) {
                        return None;
                    }
                }
                line = left(self.out.clone()) => self.closed(line),
                _ = tick.tick() => self.look_at_clocks(),
                () = over => {
                    // It still asked or looked: nothing of it was sent.
                    let fault = match hand.begun() {
                        Some(_) => Fault::unanswered(),
                        None => Fault::new(Proof::Unsent, GONE),
                    };
                    return Some(Err(fault));
                }
            }
        }
    }

    /// The pause between two tries.
    async fn rest(&mut self, words: &mut mpsc::Receiver<Word>, tick: &mut tokio::time::Interval) {
        let end = Instant::now() + self.times.pause;
        while self.last.is_none() && matches!(self.page.writer(), Writer::Held { .. }) {
            tokio::select! {
                () = tokio::time::sleep_until(end.into()) => return,
                Some(word) = words.recv() => self.hear(word),
                line = left(self.out.clone()) => self.closed(line),
                _ = tick.tick() => self.look_at_clocks(),
            }
        }
    }

    /// Up to where all is settled, and that nothing after it was typed or will be: the page sends
    /// that to the next program. After a gap it is refused instead, with no last word.
    fn last_word(mut self) {
        while let Writer::GivenUp { .. } = self.page.writer()
            && let Some(next) = self.queue.pop_front()
        {
            let Some(line) = self.out.as_ref().map(|(line, _)| *line) else {
                break;
            };
            match next {
                Queued::Heard(n) => {
                    let _ = self.page.step(Event::Heard { n, line });
                }
                Queued::Input(input) => {
                    let (first, late) = (input.n, false);
                    let span = Span { first, last: first };
                    self.step(Event::Take { span, line, late }, BEHIND);
                }
            }
        }
        if let Writer::Idle { settled } = self.page.writer() {
            self.say(json!({ "type": "last", "n": settled }).to_string());
        }
        if let Some(done) = self.last.take() {
            let _ = done.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::Value;

    use super::*;

    #[derive(Clone, Copy, Debug)]
    enum Does {
        Types,
        Unsent,
        /// Typed, and nobody hears so.
        Lost,
        /// Typed after this many ms.
        Slow(u64),
        Hangs,
        /// It never comes as far as the write.
        Looks,
        Refuses,
    }

    /// A pane: does what is next in `does`, else types.
    struct Pane {
        does: Mutex<VecDeque<Does>>,
        typed: Mutex<String>,
        free: Mutex<Vec<Option<Duration>>>,
        /// Calls that came as far as doing it.
        calls: AtomicU64,
        asks: Mutex<Option<u64>>,
        started: Instant,
        jumped: AtomicU64,
        begun: Mutex<Option<Instant>>,
    }

    impl Hand for &'static Pane {
        async fn once(
            &self,
            input: &Input,
            part: usize,
            _: Instant,
            free: Option<Duration>,
        ) -> Result<(), Fault> {
            self.free.lock().unwrap().push(free);
            tokio::time::sleep(free.unwrap_or_default()).await;
            let does = self.does.lock().unwrap().pop_front();
            *self.begun.lock().unwrap() = (!matches!(does, Some(Does::Looks))).then(Instant::now);
            self.calls.fetch_add(1, Relaxed);
            let types = || {
                let text = match (input, part) {
                    (Input::Text { text } | Input::Send { text, .. }, 0) => text,
                    _ => "\r",
                };
                self.typed.lock().unwrap().push_str(text);
            };
            match does.unwrap_or(Does::Types) {
                Does::Types => types(),
                Does::Slow(ms) => {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    types();
                }
                Does::Lost => {
                    types();
                    return Err(Fault::new(Proof::Unsure, "lost"));
                }
                Does::Unsent => return Err(Fault::new(Proof::Unsent, "away")),
                Does::Refuses => return Err("no".into()),
                Does::Hangs | Does::Looks => std::future::pending().await,
            }
            Ok(())
        }
        fn begun(&self) -> Option<Instant> {
            *self.begun.lock().unwrap()
        }
        fn new_call(&self) -> bool {
            false
        }
        fn asks_since(&self) -> Option<u64> {
            *self.asks.lock().unwrap()
        }
        fn now(&self) -> u64 {
            100_000
                + self.started.elapsed().as_millis() as u64
                + self.jumped.load(Ordering::Relaxed)
        }
    }

    const TIMES: Times = Times {
        holds: Duration::from_millis(600),
        pause: Duration::from_millis(5),
        long: Duration::from_millis(100),
        free: Duration::from_millis(200),
        proof: Duration::from_secs(10),
        last: Duration::from_millis(60),
        tick: Duration::from_millis(10),
        slept: Duration::from_millis(500),
    };

    struct Rig {
        pane: &'static Pane,
        words: mpsc::Sender<Word>,
        line: u64,
        /// Of the name on its next socket.
        way: u64,
        said: mpsc::UnboundedReceiver<String>,
        seen: watch::Receiver<Line>,
    }

    fn rig(does: &[Does]) -> Rig {
        rig_with(does, TIMES)
    }

    fn rig_with(does: &[Does], times: Times) -> Rig {
        let pane: &'static Pane = Box::leak(Box::new(Pane {
            does: Mutex::new(does.iter().copied().collect()),
            typed: Mutex::default(),
            free: Mutex::default(),
            calls: AtomicU64::new(0),
            asks: Mutex::default(),
            started: Instant::now(),
            jumped: AtomicU64::new(0),
            begun: Mutex::default(),
        }));
        let (words, heard) = mpsc::channel(2_000);
        let (out, said) = mpsc::unbounded_channel();
        let page = Page::new(1, 0, 0);
        let (seeing, seen) = watch::channel(page.line());
        tokio::spawn(keep(pane, times, (page, None, 0), (1, out), heard, seeing));
        Rig {
            pane,
            words,
            line: 1,
            way: 0,
            said,
            seen,
        }
    }

    impl Rig {
        async fn say(&self, n: u64, text: &str) {
            self.pressed(n, text, self.pane.now(), false).await;
        }

        async fn pressed(&self, n: u64, text: &str, pressed: u64, kept: bool) {
            let input = Numbered {
                n,
                pressed,
                kept,
                input: Input::Text { text: text.into() },
            };
            let line = self.line;
            self.words.send(Word::Input { line, input }).await.unwrap();
        }

        async fn heard(&self, n: u64) {
            let line = self.line;
            self.words.send(Word::Heard { line, n }).await.unwrap();
        }

        async fn comes_back(&mut self) {
            let (out, said) = mpsc::unbounded_channel();
            self.said = said;
            self.line += 1;
            let line = self.line;
            let way = self.way;
            self.words
                .send(Word::Opened { line, out, way })
                .await
                .unwrap();
        }

        /// The next message as `typed 3`, `4-5 not_sent` or `last 3`; empty at the end.
        async fn next(&mut self) -> String {
            let next = tokio::time::timeout(Duration::from_secs(10), self.said.recv());
            let Some(text) = next.await.expect("nothing was said") else {
                return String::new();
            };
            let v: Value = serde_json::from_str(&text).unwrap();
            match v["type"].as_str().unwrap() {
                "refused" => format!("{}-{} {}", v["from"], v["n"], v["fate"].as_str().unwrap()),
                other => format!("{other} {}", v["n"]),
            }
        }

        async fn ends(&self) {
            let (done, ended) = oneshot::channel();
            self.words.send(Word::Last { done }).await.unwrap();
            ended.await.unwrap();
        }

        /// Until the pane was called for the `n`th time, and that call is under way or over: a busy
        /// machine takes its time to come so far.
        async fn called(&self, n: u64) {
            let until = Instant::now() + Duration::from_secs(10);
            while self.pane.calls.load(Relaxed) < n {
                assert!(Instant::now() < until, "the pane was not called {n} times");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        /// Until its line is away.
        async fn is_away(&mut self) {
            let away = self.seen.wait_for(|line| matches!(line, Line::Away { .. }));
            let away = tokio::time::timeout(Duration::from_secs(10), away).await;
            away.expect("its line stayed open").unwrap();
        }

        fn typed(&self) -> String {
            self.pane.typed.lock().unwrap().clone()
        }
    }

    #[tokio::test]
    async fn what_was_not_sent_is_tried_again_and_nothing_goes_past_it() {
        let mut rig = rig(&[Does::Unsent, Does::Unsent]);
        rig.say(1, "a").await;
        rig.say(2, "\r").await;
        rig.say(3, "b").await;
        while rig.next().await != "typed 3" {}
        assert_eq!(rig.typed(), "a\rb");
    }

    /// The answer was lost with the page's socket: the page sends it again, joined otherwise.
    #[tokio::test]
    async fn what_a_page_sends_again_is_typed_once() {
        // What waits behind the slow call is not too late, however busy the machine is.
        let holds = Duration::from_secs(60);
        let mut rig = rig_with(&[Does::Slow(300)], Times { holds, ..TIMES });
        rig.say(1, "a").await;
        rig.called(1).await;
        rig.comes_back().await;
        for (n, text) in [(1, "a"), (2, "b"), (3, "c")] {
            rig.pressed(n, text, rig.pane.now(), true).await;
        }
        while rig.next().await != "typed 3" {}
        assert_eq!(rig.typed(), "abc");
        // Again, all of it settled.
        rig.comes_back().await;
        rig.pressed(2, "b", rig.pane.now(), true).await;
        assert_eq!(rig.next().await, "typed 3");
        assert_eq!(rig.next().await, "typed 2");
        assert_eq!(rig.typed(), "abc");
    }

    /// The call under way is not made again for a page that is gone.
    #[tokio::test]
    async fn nothing_is_tried_again_for_a_page_that_is_away() {
        let mut rig = rig(&[Does::Unsent; 1_000]);
        rig.say(1, "a").await;
        rig.called(2).await;
        let line = rig.line;
        rig.words.send(Word::Closed { line }).await.unwrap();
        rig.is_away().await;
        let tries = rig.pane.free.lock().unwrap().len();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(rig.pane.free.lock().unwrap().len(), tries);
        assert!(tries > 1);
    }

    #[tokio::test]
    async fn after_a_gap_nothing_is_typed_until_the_page_heard_of_it() {
        for (does, fate) in [
            (Does::Refuses, "not_sent"),
            (Does::Lost, "may_have_arrived"),
        ] {
            let mut rig = rig(&[does]);
            rig.say(1, "a").await;
            rig.say(2, "\r").await;
            assert_eq!(rig.next().await, format!("1-1 {fate}"));
            assert_eq!(rig.next().await, "2-2 not_sent");
            rig.say(3, "b").await;
            assert_eq!(rig.next().await, "3-3 not_sent");
            // A page that missed all of it.
            rig.comes_back().await;
            for said in [&format!("1-1 {fate}"), "2-3 not_sent", "typed 3"] {
                assert_eq!(rig.next().await, *said);
            }
            rig.heard(3).await;
            rig.say(4, "c").await;
            assert_eq!(rig.next().await, "typed 4");
            let before = if matches!(does, Does::Lost) { "a" } else { "" };
            assert_eq!(rig.typed(), format!("{before}c"));
        }
    }

    #[tokio::test]
    async fn a_hole_an_old_input_and_one_from_before_a_sleep_are_refused() {
        let mut rig1 = rig(&[]);
        rig1.say(2, "b").await;
        assert_eq!(rig1.next().await, "1-2 not_sent");
        // Back before it heard of that: none of them passes for typed.
        rig1.comes_back().await;
        assert_eq!(rig1.next().await, "1-2 not_sent");
        rig1.pressed(1, "a", rig1.pane.now(), true).await;
        assert_eq!(rig1.next().await, "typed 2", "after its refusal");
        assert_eq!(rig1.next().await, "1-1 not_sent");

        let mut rig2 = rig(&[]);
        rig2.pressed(1, "a", rig2.pane.now() - 700, false).await;
        assert_eq!(rig2.next().await, "1-1 too_late");

        // In Held, and what waits behind it.
        let mut rig3 = rig(&[Does::Unsent; 1_000]);
        rig3.say(1, "a").await;
        rig3.say(2, "\r").await;
        rig3.called(2).await;
        rig3.pane.jumped.store(550, Ordering::Relaxed);
        assert_eq!(rig3.next().await, "1-1 not_sent");
        assert_eq!(rig3.next().await, "2-2 not_sent");
        for rig in [rig1, rig2, rig3] {
            assert_eq!(rig.typed(), "");
        }
    }

    /// It waited in the queue, and the look at the clocks each second had not come yet.
    #[tokio::test]
    async fn what_was_queued_before_a_sleep_is_not_typed_after_it() {
        let mut rig = rig_with(
            &[Does::Slow(300)],
            Times {
                tick: Duration::from_secs(600),
                holds: Duration::from_secs(60),
                ..TIMES
            },
        );
        rig.say(1, "a").await;
        rig.say(2, "\r").await;
        rig.called(1).await;
        rig.pane.jumped.store(550, Ordering::Relaxed);
        assert_eq!(rig.next().await, "typed 1", "it was under way");
        assert_eq!(rig.next().await, "2-2 too_late");
        assert_eq!(rig.typed(), "a");
    }

    /// The paste, then its Enter: each once, and never one Enter without the other's end known.
    #[tokio::test]
    async fn a_message_is_pasted_once_and_its_enter_follows_or_is_named() {
        for (does, said, typed) in [
            (&[][..], "typed 1", "m\r"),
            // The Enter could not be sent at first.
            (&[Does::Types, Does::Unsent], "typed 1", "m\r"),
            // A question came up over the paste.
            (&[Does::Types, Does::Refuses], "1-1 may_have_arrived", "m"),
            (&[Does::Refuses], "1-1 not_sent", ""),
        ] {
            let mut rig = rig(does);
            let input = Input::Send {
                text: "m".into(),
                files: Vec::new(),
                anyway: false,
            };
            let (n, pressed, kept, line) = (1, rig.pane.now(), false, rig.line);
            let input = Numbered {
                n,
                pressed,
                kept,
                input,
            };
            rig.words.send(Word::Input { line, input }).await.unwrap();
            assert_eq!(rig.next().await, said, "{does:?}");
            assert_eq!(rig.typed(), typed, "{does:?}");
        }
    }

    /// Two clocks, each rounded to a ms, or one set back a little.
    #[tokio::test]
    async fn a_press_a_moment_ahead_of_the_clock_is_now_and_one_far_ahead_is_refused() {
        let mut rig = rig(&[]);
        rig.pressed(1, "a", rig.pane.now() + 400, false).await;
        assert_eq!(rig.next().await, "typed 1");
        rig.pressed(2, "b", rig.pane.now() + 2_000, false).await;
        assert_eq!(rig.next().await, "2-2 too_late");
        assert_eq!(rig.typed(), "a");
    }

    /// Its way is measured by the name's, so the first input of a socket is no exception.
    #[tokio::test]
    async fn a_first_input_that_hung_on_the_line_asks_for_a_pane_without_a_question() {
        for (way, free) in [(20, Some(TIMES.free)), (300, None)] {
            let mut rig = rig(&[]);
            rig.way = way;
            rig.comes_back().await;
            assert_eq!(rig.next().await, "typed 0");
            rig.pressed(1, "\r", rig.pane.now() - 300, false).await;
            assert_eq!(rig.next().await, "typed 1");
            assert_eq!(*rig.pane.free.lock().unwrap(), [free], "way {way}");
        }
    }

    #[test]
    fn a_signal_that_is_ignored_is_seen() {
        let set = |how| {
            // SAFETY: no test and no code of this program uses this signal.
            unsafe { libc::signal(libc::SIGUSR2, how) };
        };
        set(libc::SIG_IGN);
        assert!(is_ignored(libc::SIGUSR2));
        set(libc::SIG_DFL);
        assert!(!is_ignored(libc::SIGUSR2));
    }

    /// A view whose task is dropped, as when the host's line breaks: nobody says `Closed`.
    #[tokio::test]
    async fn a_socket_that_is_dropped_without_a_word_is_away_and_its_name_forgotten() {
        for does in [&[][..], &[Does::Unsent; 1_000], &[Does::Slow(40)]] {
            let mut rig = rig(does);
            rig.say(1, "a").await;
            rig.called(1).await;
            let (_, nobody) = mpsc::unbounded_channel();
            rig.said = nobody;
            rig.is_away().await;
            tokio::time::sleep(Duration::from_millis(60)).await;
            let tries = rig.pane.free.lock().unwrap().len();
            tokio::time::sleep(Duration::from_millis(60)).await;
            assert_eq!(rig.pane.free.lock().unwrap().len(), tries, "{does:?}");
            // Its time is over.
            let over = FORGET.as_millis() as u64 + 1_000;
            rig.pane.jumped.store(over, Ordering::Relaxed);
            let gone = tokio::time::timeout(Duration::from_secs(10), rig.words.closed());
            gone.await.expect("the name is kept for good");
        }
    }

    #[tokio::test]
    async fn stopped_ends_the_call_and_answers_what_still_comes() {
        let mut rig = rig(&[Does::Hangs]);
        rig.say(1, "a").await;
        rig.called(1).await;
        let why = "off".to_string();
        rig.words.send(Word::Stop { why }).await.unwrap();
        assert_eq!(rig.next().await, "1-1 may_have_arrived");
        rig.say(2, "b").await;
        assert_eq!(rig.next().await, "2-2 not_sent");
        assert_eq!(rig.typed(), "");
    }

    #[tokio::test]
    async fn the_last_word_covers_what_was_not_typed_and_is_not_said_after_a_gap() {
        // The call ends as typed; what waits goes to the next program.
        let last = Duration::from_secs(10);
        let mut rig1 = rig_with(&[Does::Slow(300)], Times { last, ..TIMES });
        rig1.say(1, "\r").await;
        rig1.say(2, "b").await;
        rig1.called(1).await;
        rig1.ends().await;
        assert_eq!(rig1.next().await, "typed 1");
        assert_eq!(rig1.next().await, "last 1");
        assert_eq!(
            (rig1.next().await.as_str(), rig1.typed().as_str()),
            ("", "\r")
        );

        // Surely nothing of it was sent.
        let mut rig2 = rig(&[Does::Unsent; 1_000]);
        rig2.say(1, "\r").await;
        rig2.called(2).await;
        rig2.ends().await;
        assert_eq!(rig2.next().await, "last 0");

        // It only looked at the pane: nothing of it was sent either.
        let mut rig4 = rig(&[Does::Looks]);
        rig4.say(1, "\r").await;
        rig4.called(1).await;
        rig4.ends().await;
        assert_eq!(rig4.next().await, "last 0");

        // Nobody knows: a gap.
        let mut rig3 = rig(&[Does::Hangs]);
        rig3.say(1, "\r").await;
        rig3.say(2, "b").await;
        rig3.called(1).await;
        rig3.ends().await;
        assert_eq!(rig3.next().await, "1-1 may_have_arrived");
        assert_eq!(rig3.next().await, "2-2 not_sent");
        assert_eq!(rig3.next().await, "", "no last word");
    }

    #[tokio::test]
    async fn what_was_held_asks_for_a_pane_without_a_question() {
        let (look, free) = (Some(Duration::ZERO), Some(TIMES.free));
        // Every press is far from every limit, so a pause of the machine changes no answer.
        let times = Times {
            holds: Duration::from_secs(3_600),
            long: Duration::from_secs(30),
            proof: Duration::from_secs(3_600),
            slept: Duration::from_secs(3_600),
            ..TIMES
        };
        // Live, kept for a moment, kept for long, and what came in behind that.
        let mut rig1 = rig_with(&[], times);
        rig1.say(1, "\r").await;
        assert_eq!(rig1.next().await, "typed 1");
        rig1.pressed(2, "\r", rig1.pane.now(), true).await;
        assert_eq!(rig1.next().await, "typed 2");
        let old = rig1.pane.now() - 90_000;
        rig1.pressed(3, "\r", old, true).await;
        rig1.pressed(4, "\r", old, true).await;
        while rig1.next().await != "typed 4" {}
        assert_eq!(*rig1.pane.free.lock().unwrap(), [None, look, free, look]);

        // The answer to a question known at the press, and one that came up later.
        let mut rig2 = rig_with(&[], times);
        rig2.say(1, "\r").await;
        assert_eq!(rig2.next().await, "typed 1");
        let now = rig2.pane.now();
        *rig2.pane.asks.lock().unwrap() = Some(now - 5);
        rig2.pressed(2, "\r", now, true).await;
        assert_eq!(rig2.next().await, "typed 2");
        rig2.pressed(3, "\r", now - 20, true).await;
        assert_eq!(rig2.next().await, "typed 3");
        assert_eq!(*rig2.pane.free.lock().unwrap(), [None, None, look]);
    }

    /// The pane was free, and the next answer took longer than that holds.
    #[tokio::test]
    async fn a_pane_proved_free_is_looked_at_anew_after_a_slow_answer() {
        let proof = Duration::from_millis(400);
        let mut rig = rig_with(
            &[Does::Types, Does::Slow(500)],
            Times {
                holds: Duration::from_secs(60),
                proof,
                ..TIMES
            },
        );
        let old = rig.pane.now() - 200;
        for n in 1..=3 {
            rig.pressed(n, "\r", old, true).await;
        }
        while rig.next().await != "typed 3" {}
        let (look, free) = (Some(Duration::ZERO), Some(TIMES.free));
        assert_eq!(*rig.pane.free.lock().unwrap(), [free, look, free]);
    }

    /// 600 inputs over a line that breaks again and again, with a pane that is away now and then,
    /// slow, or both: all arrive, once and in order.
    #[tokio::test]
    async fn six_hundred_inputs_arrive_once_and_in_order_over_a_line_that_breaks() {
        for seed in 1..=8_u64 {
            let mut state = seed;
            let mut dice = move |sides: u64| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (state >> 33) % sides
            };
            let does: Vec<Does> = (0..2_000)
                .map(|_| match dice(12) {
                    0 | 1 => Does::Unsent,
                    2 => Does::Slow(1),
                    _ => Does::Types,
                })
                .collect();
            // Time enough for all the waits: what is too old is another test's.
            let holds = Duration::from_secs(20);
            let mut rig = rig_with(
                &does,
                Times {
                    holds,
                    free: Duration::from_millis(5),
                    ..TIMES
                },
            );
            let mut want = String::new();
            let mut open: VecDeque<(u64, String, u64)> = VecDeque::new();
            let answered = |open: &mut VecDeque<(u64, String, u64)>, text: &str| {
                let v: Value = serde_json::from_str(text).unwrap();
                assert_eq!(v["type"], "typed", "{text}");
                let n = v["n"].as_u64().unwrap();
                open.retain(|(m, ..)| *m > n);
            };
            for n in 1..=600 {
                let text = match dice(6) {
                    0 => "\r".to_string(),
                    _ => format!("{n},"),
                };
                want += &text;
                let pressed = rig.pane.now();
                rig.pressed(n, &text, pressed, false).await;
                open.push_back((n, text, pressed));
                while let Ok(text) = rig.said.try_recv() {
                    answered(&mut open, &text);
                }
                match dice(25) {
                    0 => {
                        rig.comes_back().await;
                        for (n, text, pressed) in &open {
                            rig.pressed(*n, text, *pressed, true).await;
                        }
                    }
                    1..=5 => tokio::time::sleep(Duration::from_millis(1)).await,
                    _ => {}
                }
            }
            while !open.is_empty() {
                let text = tokio::time::timeout(Duration::from_secs(10), rig.said.recv());
                answered(&mut open, &text.await.unwrap().unwrap());
            }
            assert_eq!(rig.typed(), want, "seed {seed}");
        }
    }
}
