//! `agent-fleet ask log` (#1741): every question in the log with what became of it, and sums per
//! rule and per asker. Read off the events, so it holds what the state has dropped. It only
//! reports: nothing here decides anything, and no model is called.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::agent_id::short;
use crate::event::{ActorKind, Body, Event, Known};

/// The event types the record is read from.
pub const TYPES: [&str; 4] = ["ask.raised", "ask.answered", "ask.withdrawn", "msg.sent"];

/// The rule of a question that names none: an old one, or a `tell ASK`.
const NO_RULE: &str = "not given";

/// The mark an older `tell ASK` carried when its question was raised as a card (`ask_note`, #456).
pub(crate) const CARD_MARK: &str = "--reason answered`]";

/// The end of `state::how_to_answer`, the note a `tell ASK` or `agent-fleet ask` puts into its
/// tell when the question is already recorded as `ask.raised` (#1750, #2352).
const ANSWER_NOTE_MARK: &str = "--rule <rule> --why <why>`]";

/// Whether a tell's text carries the note of an `ask.raised` event, so the tell is not counted
/// a second time beside its question.
pub(crate) fn is_ask_tell_of_event(text: &str) -> bool {
    text.contains(CARD_MARK) || text.contains(ANSWER_NOTE_MARK)
}

/// What the operator answered in chat, as a withdrawal records it: its `answer`, else its
/// reason where that speaks of a chat.
pub(crate) fn chat_answer(d: &crate::event::AskWithdrawn) -> Option<String> {
    let spoken = d.reason.to_lowercase().contains("chat");
    d.answer.clone().or(spoken.then(|| d.reason.clone()))
}

/// One reader's judgement of a question: a guess, never the operator's tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Guess {
    #[serde(skip_serializing)]
    pub id: String,
    pub rule: String,
    /// `true`/`false`, or `"yes"`/`"no"`/`"unclear"`; unclear reads as `None`.
    #[serde(deserialize_with = "yes_no")]
    pub avoidable: Option<bool>,
    #[serde(default)]
    pub reason: String,
    pub by: String,
}

fn yes_no<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    use serde_json::Value;
    match Value::deserialize(d)? {
        Value::Bool(b) => Ok(Some(b)),
        Value::Null => Ok(None),
        Value::String(s) if s == "yes" => Ok(Some(true)),
        Value::String(s) if s == "no" => Ok(Some(false)),
        Value::String(s) if s == "unclear" => Ok(None),
        v => Err(serde::de::Error::custom(format!(
            "avoidable is true, false, \"yes\", \"no\" or \"unclear\", not {v}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Withdrawn {
    pub reason: String,
    pub by: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Question {
    pub id: String,
    pub at: DateTime<Utc>,
    pub asker: String,
    pub task: Option<String>,
    /// The agent it is for (#1750); `None`: the operator.
    pub to: Option<String>,
    pub rule: Option<String>,
    pub why: Option<String>,
    pub question: String,
    pub context: Option<String>,
    pub options: Vec<String>,
    pub advice: Option<String>,
    /// `open`, `answered` or `withdrawn`.
    pub outcome: &'static str,
    /// The answer in force.
    pub answer: Option<String>,
    pub approve: bool,
    pub answered_by: Option<String>,
    /// Seconds from the question to its first answer.
    pub answer_s: Option<i64>,
    /// A later answer replaced the first.
    pub changed: bool,
    /// The operator's tick; `null`: not asked, which is neither yes nor no.
    pub avoidable: Option<bool>,
    /// The answer is the advised one; `null`: no advice, or the log cannot tell.
    pub took_advice: Option<bool>,
    /// The answer is not an option as written: a note with it, or the operator's own words.
    pub own_words: Option<bool>,
    /// `board`, `chat` or `agent`.
    pub channel: Option<&'static str>,
    pub withdrawn: Option<Withdrawn>,
    /// What was answered in chat: the withdrawal's `answer`, else its reason where that speaks
    /// of a chat.
    pub chat_answer: Option<String>,
    /// The asker's next question on the same task.
    pub asked_again: Option<String>,
    pub guess: Option<Guess>,
}

/// An `ASK` or `QUESTION` tell between agents.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Told {
    pub id: String,
    pub at: DateTime<Utc>,
    pub asker: String,
    pub to: String,
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub question: String,
    /// The first tell back to the asker under the same `ref`: a guess at the answer, as a tell
    /// names no question.
    pub reply: Option<String>,
    pub reply_s: Option<i64>,
}

/// The operator's questions of one rule or asker. `avoidable` counts the cards sent back (and,
/// before #2881, the ticks); the `guessed_` pair are judgements, counted apart. No count of
/// "needed": since #2881 an answer no longer says it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Sum {
    pub questions: u32,
    pub answered: u32,
    pub withdrawn: u32,
    pub open: u32,
    pub avoidable: u32,
    pub no_tick: u32,
    pub guessed_avoidable: u32,
    pub guessed_needed: u32,
}

impl Sum {
    fn add(&mut self, q: &Question) {
        self.questions += 1;
        match q.outcome {
            "answered" => self.answered += 1,
            "withdrawn" => self.withdrawn += 1,
            _ => self.open += 1,
        }
        match q.avoidable {
            Some(true) => self.avoidable += 1,
            Some(false) | None => self.no_tick += 1,
        }
        match q.guess.as_ref().and_then(|g| g.avoidable) {
            Some(true) => self.guessed_avoidable += 1,
            Some(false) => self.guessed_needed += 1,
            None => {}
        }
    }
}

/// How often a guess agrees, over the guessed questions that are marked avoidable.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Checked {
    pub both: u32,
    pub agree: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Record {
    pub questions: Vec<Question>,
    pub between_agents: Vec<Told>,
    /// By the rule the asker gave.
    pub by_rule: BTreeMap<String, Sum>,
    /// By the rule a guess names.
    pub by_guessed_rule: BTreeMap<String, Sum>,
    pub by_asker: BTreeMap<String, Sum>,
    pub guesses_checked: Checked,
}

/// Which of `options` `advice` names: the option, its head, or its number from 1.
fn advised(options: &[String], advice: &str) -> Option<usize> {
    let head = |o: &str| {
        o.strip_prefix(advice)
            .is_some_and(|rest| rest.starts_with([':', ' ', '.', ',']))
    };
    options
        .iter()
        .position(|o| o == advice || head(o))
        .or_else(|| {
            let n: usize = advice.trim().parse().ok()?;
            (1..=options.len()).contains(&n).then(|| n - 1)
        })
}

fn took_advice(options: &[String], advice: Option<&str>, answer: &str) -> Option<bool> {
    let advice = advice?;
    // The board sends a note as `<option> — <note>`; the longest option wins.
    let picked = (0..options.len())
        .filter(|&i| {
            answer
                .strip_prefix(options[i].as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(" — "))
        })
        .max_by_key(|&i| options[i].len());
    match advised(options, advice) {
        Some(at) => Some(picked == Some(at)),
        None => (answer == advice).then_some(true),
    }
}

/// The event that answers `ask` now: the last `ask.answered` of it, or withdrawal that says
/// what the operator answered.
pub fn answer_of<'a>(events: &'a [Event], ask: &str) -> Option<&'a str> {
    let answers = |e: &&Event| {
        e.re.as_deref() == Some(ask)
            && match &e.body {
                Body::Known(Known::AskAnswered(_)) => true,
                Body::Known(Known::AskWithdrawn(d)) => d.answer.is_some(),
                _ => false,
            }
    };
    events.iter().rev().find(answers).map(|e| e.id.as_str())
}

/// The record of the log `events` (of [`TYPES`], oldest first), of the questions asked at or
/// after `since`.
pub fn record(events: &[Event], guesses: &[Guess], since: Option<DateTime<Utc>>) -> Record {
    let guesses: BTreeMap<&str, &Guess> = guesses.iter().map(|g| (g.id.as_str(), g)).collect();
    let mut questions: Vec<Question> = Vec::new();
    let mut at: BTreeMap<&str, usize> = BTreeMap::new();
    // The asker's latest question on each task.
    let mut last: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    let mut told: Vec<Told> = Vec::new();
    for e in events {
        let Body::Known(k) = &e.body else { continue };
        let of = e.re.as_deref().and_then(|re| at.get(re).copied());
        match k {
            Known::AskRaised(d) => {
                if let Some(task) = e.task.as_deref() {
                    let key = (e.actor.id.as_str(), task);
                    if let Some(before) = last.insert(key, questions.len()) {
                        questions[before].asked_again = Some(e.id.clone());
                    }
                }
                at.insert(&e.id, questions.len());
                questions.push(Question {
                    id: e.id.clone(),
                    at: e.ts,
                    asker: e.actor.id.clone(),
                    task: e.task.clone(),
                    to: d.addressee.clone(),
                    rule: d.rule.clone(),
                    why: d.why.clone(),
                    question: d.question.clone(),
                    context: d.context.clone(),
                    options: d.options.clone(),
                    advice: d.recommendation.clone(),
                    outcome: "open",
                    answer: None,
                    approve: false,
                    answered_by: None,
                    answer_s: None,
                    changed: false,
                    avoidable: None,
                    took_advice: None,
                    own_words: None,
                    channel: None,
                    withdrawn: None,
                    chat_answer: None,
                    asked_again: None,
                    guess: guesses.get(e.id.as_str()).map(|g| (*g).clone()),
                });
            }
            Known::AskAnswered(d) => {
                let Some(q) = of.map(|i| &mut questions[i]) else {
                    continue;
                };
                let person = e.actor.kind == ActorKind::Human;
                q.changed = q.answer_s.is_some();
                q.answer_s.get_or_insert((e.ts - q.at).num_seconds());
                q.outcome = "answered";
                q.answer = Some(d.answer.clone());
                q.approve = d.approve;
                q.answered_by = Some(match person {
                    true => "operator".into(),
                    false => e.actor.id.clone(),
                });
                // Only the operator ticks.
                q.avoidable = d.avoidable.filter(|_| person);
                q.took_advice = took_advice(&q.options, q.advice.as_deref(), &d.answer);
                q.own_words = (!q.options.is_empty()).then(|| !q.options.contains(&d.answer));
                q.channel = Some(if person { "board" } else { "agent" });
            }
            Known::AskWithdrawn(d) => {
                let Some(q) = of.map(|i| &mut questions[i]) else {
                    continue;
                };
                if q.outcome != "open" {
                    continue;
                }
                q.outcome = "withdrawn";
                q.withdrawn = Some(Withdrawn {
                    reason: d.reason.clone(),
                    by: e.actor.id.clone(),
                });
                q.chat_answer = chat_answer(d);
                q.channel = q.chat_answer.is_some().then_some("chat");
            }
            Known::MsgSent(m) if e.actor.kind == ActorKind::Agent => {
                // A tell back answers the earliest of the asker's questions it can.
                if let Some(t) = told.iter_mut().find(|t| {
                    t.reply.is_none()
                        && t.asker == m.to
                        && t.reference == m.reference
                        && t.asker != e.actor.id
                }) {
                    t.reply = Some(m.text.clone());
                    t.reply_s = Some((e.ts - t.at).num_seconds());
                }
                if ["ASK", "QUESTION"].contains(&m.kind.as_str()) && !is_ask_tell_of_event(&m.text)
                {
                    told.push(Told {
                        id: e.id.clone(),
                        at: e.ts,
                        asker: e.actor.id.clone(),
                        to: m.to.clone(),
                        kind: m.kind.clone(),
                        reference: m.reference.clone(),
                        question: m.text.clone(),
                        reply: None,
                        reply_s: None,
                    });
                }
            }
            _ => {}
        }
    }
    let kept = |at: DateTime<Utc>| since.is_none_or(|s| at >= s);
    questions.retain(|q| kept(q.at));
    told.retain(|t| kept(t.at));
    let (mut by_rule, mut by_guessed_rule, mut by_asker) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let mut checked = Checked::default();
    let add = |to: &mut BTreeMap<String, Sum>, key: &str, q: &Question| {
        to.entry(key.to_string()).or_default().add(q)
    };
    for q in questions.iter().filter(|q| q.to.is_none()) {
        add(&mut by_rule, q.rule.as_deref().unwrap_or(NO_RULE), q);
        add(&mut by_asker, &q.asker, q);
        if let Some(g) = &q.guess {
            add(&mut by_guessed_rule, &g.rule, q);
            // Only against a mark of "avoidable": since #2881 there is no other (see `Sum`).
            if let (Some(true), Some(guess)) = (q.avoidable, g.avoidable) {
                checked.both += 1;
                checked.agree += u32::from(guess);
            }
        }
    }
    Record {
        questions,
        between_agents: told,
        by_rule,
        by_guessed_rule,
        by_asker,
        guesses_checked: checked,
    }
}

/// The record as text: one line a question, then the sums. `--json` has every field.
pub fn text(r: &Record) -> String {
    let mut out = String::new();
    for q in &r.questions {
        let head: String = q.question.chars().take(80).collect();
        let tick = match (q.avoidable, q.guess.as_ref().and_then(|g| g.avoidable)) {
            (Some(true), _) => "avoidable",
            (Some(false), _) => "needed",
            (None, Some(true)) => "avoidable (guess)",
            (None, Some(false)) => "needed (guess)",
            (None, None) => "-",
        };
        out += &format!(
            "{}  {}  {}  {}  {tick}  {}\n",
            q.at.format("%Y-%m-%d %H:%M"),
            short(&q.asker),
            q.rule.as_deref().unwrap_or(NO_RULE),
            q.outcome,
            head.replace('\n', " "),
        );
    }
    let tables = [
        ("rule", &r.by_rule),
        ("guessed rule", &r.by_guessed_rule),
        ("asker", &r.by_asker),
    ];
    for (name, sums) in tables.into_iter().filter(|(_, s)| !s.is_empty()) {
        out += &format!(
            "\nby {name}: questions, answered, withdrawn, open; marked avoidable/not marked; guessed avoidable/needed\n"
        );
        for (key, s) in sums {
            let key = if name == "asker" { short(key) } else { key };
            out += &format!(
                "  {key}: {}, {}, {}, {}; {}/{}; {}/{}\n",
                s.questions,
                s.answered,
                s.withdrawn,
                s.open,
                s.avoidable,
                s.no_tick,
                s.guessed_avoidable,
                s.guessed_needed,
            );
        }
    }
    let c = &r.guesses_checked;
    if c.both > 0 {
        out += &format!(
            "\nguesses on the questions marked avoidable: {} of {} agree\n",
            c.agree, c.both
        );
    }
    out += &format!(
        "\n{} question(s) between agents by tell: see --json\n",
        r.between_agents.len()
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, Envelope};
    use serde_json::{Value, json};

    fn event(id: &str, mins: i64, kind: &str, actor: &str, re: Option<&str>, data: Value) -> Event {
        let actor = Actor {
            kind: match actor.split(':').next() {
                Some("human") => ActorKind::Human,
                Some("host") => ActorKind::Host,
                _ => ActorKind::Agent,
            },
            id: actor.into(),
        };
        let body: Known = serde_json::from_value(json!({ "type": kind, "data": data })).unwrap();
        let mut e = Envelope::new(actor, "p", body);
        e.id = id.into();
        e.ts = "2026-12-03T10:00:00Z".parse::<DateTime<Utc>>().unwrap()
            + chrono::Duration::minutes(mins);
        e.task = Some("task:p/1".into());
        e.re = re.map(str::to_string);
        e.into_event()
    }

    const A: &str = "agent:h/s/a";
    const LEAD: &str = "agent:h/s/lead";

    fn raised(id: &str, mins: i64, data: Value) -> Event {
        event(id, mins, "ask.raised", A, None, data)
    }

    fn answered(id: &str, re: &str, mins: i64, data: Value) -> Event {
        event(id, mins, "ask.answered", "human:board", Some(re), data)
    }

    fn told(id: &str, mins: i64, from: &str, to: &str, kind: &str, text: &str) -> Event {
        let data = json!({ "to": to, "kind": kind, "ref": "o/r#1", "text": text });
        event(id, mins, "msg.sent", from, None, data)
    }

    fn log() -> Vec<Event> {
        let options = json!(["Yes: merge", "No"]);
        vec![
            raised(
                "old",
                0,
                json!({ "question": "merge?", "options": options, "recommendation": "Yes" }),
            ),
            answered(
                "a1",
                "old",
                2,
                json!({ "answer": "Yes: merge — after lunch", "msg": "m" }),
            ),
            raised(
                "ticked",
                3,
                json!({ "question": "pay?", "rule": "money", "why": "It costs." }),
            ),
            answered("a2", "ticked", 4, json!({ "answer": "no", "msg": "m" })),
            answered(
                "a3",
                "ticked",
                9,
                json!({ "answer": "yes", "msg": "m", "avoidable": false }),
            ),
            raised("chat", 10, json!({ "question": "which?" })),
            event(
                "w",
                11,
                "ask.withdrawn",
                A,
                Some("chat"),
                json!({ "reason": "answered in chat: the second" }),
            ),
            told("t1", 12, A, LEAD, "QUESTION", "which branch?"),
            told(
                "t2",
                13,
                A,
                LEAD,
                "ASK",
                "may I? [ask x: answer, then `agent-fleet ask withdraw x --reason answered`]",
            ),
            told(
                "t2b",
                14,
                A,
                LEAD,
                "ASK",
                &format!("ship it? {}", crate::state::how_to_answer("y")),
            ),
            told("t3", 15, LEAD, A, "ANSWER", "main"),
        ]
    }

    #[test]
    fn an_old_question_has_what_the_log_knows_and_no_tick() {
        let r = record(&log(), &[], None);
        let q = &r.questions[0];
        assert_eq!(
            (q.outcome, q.answer_s, q.channel),
            ("answered", Some(120), Some("board"))
        );
        assert_eq!(
            (q.took_advice, q.own_words, q.avoidable),
            (Some(true), Some(true), None)
        );
        assert_eq!(q.asked_again.as_deref(), Some("ticked"));
        assert_eq!(serde_json::to_value(q).unwrap()["avoidable"], Value::Null);
        let chat = &r.questions[2];
        assert_eq!((chat.outcome, chat.channel), ("withdrawn", Some("chat")));
        assert_eq!(
            chat.chat_answer.as_deref(),
            Some("answered in chat: the second")
        );
    }

    #[test]
    fn a_change_keeps_the_first_time_and_the_last_answer() {
        let q = &record(&log(), &[], None).questions[1];
        assert_eq!(
            (q.answer.as_deref(), q.answer_s, q.changed),
            (Some("yes"), Some(60), true)
        );
        assert_eq!(
            (q.avoidable, q.rule.as_deref()),
            (Some(false), Some("money"))
        );
    }

    #[test]
    fn a_guess_is_counted_apart_from_the_mark_and_checked_against_it() {
        let guesses: Vec<Guess> = serde_json::from_value(json!([
            { "id": "old", "rule": "merge approval", "avoidable": "yes", "by": "j", "n": 1 },
            { "id": "ticked", "rule": "money", "avoidable": true, "by": "j", "reason": "small" },
        ]))
        .unwrap();
        let r = record(&log(), &guesses, None);
        assert_eq!(r.questions[0].avoidable, None);
        let none = &r.by_rule[NO_RULE];
        assert_eq!(
            (none.questions, none.no_tick, none.guessed_avoidable),
            (2, 2, 1)
        );
        assert_eq!(none.avoidable, 0);
        let money = &r.by_guessed_rule["money"];
        assert_eq!((money.no_tick, money.guessed_avoidable), (1, 1));
        // #2881: nothing says "needed" any more, so only a mark of avoidable checks a guess.
        assert_eq!(r.guesses_checked, Checked { both: 0, agree: 0 });
        assert!(!text(&r).contains("needed/none"));
        assert!(text(&r).contains("avoidable (guess)"));
    }

    #[test]
    fn a_tell_question_is_paired_with_the_reply_and_a_card_counts_once() {
        let r = record(&log(), &[], None);
        let [t] = &r.between_agents[..] else {
            panic!("{:?}", r.between_agents)
        };
        assert_eq!(
            (t.question.as_str(), t.reply.as_deref(), t.reply_s),
            ("which branch?", Some("main"), Some(180))
        );
    }

    #[test]
    fn an_agents_answer_is_not_the_operators_and_since_cuts_the_old() {
        let mut log = vec![raised(
            "q",
            0,
            json!({ "question": "how?", "addressee": LEAD }),
        )];
        let data = json!({ "answer": "so", "msg": "m", "avoidable": true });
        log.push(event("a", 1, "ask.answered", LEAD, Some("q"), data));
        let r = record(&log, &[], None);
        let q = &r.questions[0];
        assert_eq!(
            (q.answered_by.as_deref(), q.channel, q.avoidable),
            (Some(LEAD), Some("agent"), None)
        );
        assert!(r.by_asker.is_empty(), "not the operator's");
        let later = log[0].ts + chrono::Duration::seconds(1);
        assert!(record(&log, &[], Some(later)).questions.is_empty());
    }
}
