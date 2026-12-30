//! What an agent owes another one: the answer to an `ASK` or a `QUESTION` (#2967). One record a
//! tell; how far it got and how far the reminding got are the tables of `state/chase.rs`. Whether
//! an answer is late is not kept: it follows from the record and the clock (`owed_reminders`),
//! which the hub asks and the fold does not have.
//!
//! `BLOCKED` stays with `Waiting`, a tell to another hub with `state/peers.rs`, and a question
//! with an `ask.raised` keeps the reminders its host writes (`Reminder`): of that one only the
//! sender is told from here.

use super::*;
use crate::agent_id::short;
use crate::event::TellKind;
use crate::presence::Life;

/// An answer later than this is not chased any more, so the first start over an old log is quiet.
const CHASED: chrono::Duration = chrono::Duration::hours(6);
/// An answered one is kept this long, for the count of a broadcast.
const ANSWERED_KEPT: chrono::Duration = READ_KEPT;
/// One still owed is kept this long after its send.
const OWED_KEPT: chrono::Duration = chrono::Duration::days(7);
/// Most records kept: the oldest answered go first, then the oldest.
const MAX_OWED: usize = 1000;
/// Most characters of a question that its reminder repeats.
const QUESTION_SHOWN: usize = 8000;
/// Most characters of a question that its own sender is shown again.
const QUESTION_NAMED: usize = 200;

/// One question between two agents here, keyed by the id of its `msg.sent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Owed {
    pub from: String,
    /// As it was addressed: an agent, or `coordinator`.
    pub to: String,
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub since: DateTime<Utc>,
    /// `msg.sent`'s `answer_by`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<DateTime<Utc>>,
    /// The broadcast it is a letter of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The `ask.raised` it carries: that one has reminders of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    pub phase: TellPhase,
    #[serde(default, skip_serializing_if = "Chase::is_quiet")]
    pub chase: Chase,
}

/// What is to be done about one question now.
enum Step {
    /// Nothing yet.
    Wait,
    /// Nothing of its own: the sender has an `UNREAD` for it, or it is too old to chase.
    Leave,
    /// Ring the agent that owes it.
    Ring(String),
    /// Tell the sender; why no answer came.
    Tell(String),
}

/// Which questions a tell from one agent to another answers.
struct Settles<'a> {
    closes: Vec<&'a String>,
    /// Those between the two that stay open.
    open: Vec<&'a String>,
}

fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.into(),
    }
}

fn mins(d: chrono::Duration) -> String {
    format!("{} min", d.num_minutes())
}

impl State {
    /// Who has the name `id` now: the role's holder, through renames and handoffs.
    fn owed_name(&self, id: &str) -> String {
        self.running_now(self.recipient(id).unwrap_or(id))
    }

    /// Whether nobody answered `o` yet. The end of its `ask.raised`, however it came, ends it.
    pub fn still_owed(&self, o: &Owed) -> bool {
        !matches!(o.phase, TellPhase::Answered { .. })
            && o.ask.as_ref().is_none_or(|a| {
                matches!(
                    self.asks.get(a),
                    Some(AskState::Open(_) | AskState::Passed(_))
                )
            })
    }

    /// The questions `to` put to `from` before `at`, and which of them a `kind` on `reference`
    /// answers: the one it names (`re`, or the ref is its id or its ask's), else each on that
    /// ref, else the only one there is. An `ACK` says "read" and answers none. A word for
    /// information or a question of its own answers only on the ref.
    fn settles(
        &self,
        (from, to): (&str, &str),
        kind: &str,
        reference: &str,
        re: Option<&str>,
        at: DateTime<Utc>,
    ) -> Settles<'_> {
        let (owner, sender) = (self.owed_name(from), self.owed_name(to));
        let all: Vec<(&String, &Owed)> = (self.owed.iter())
            .filter(|(_, o)| {
                o.since < at
                    && self.still_owed(o)
                    && self.owed_name(&o.to) == owner
                    && self.owed_name(&o.from) == sender
            })
            .collect();
        let kind = TellKind::parse(kind);
        let named = |id: &str, o: &Owed| {
            Some(id) == re || id == reference || o.ask.as_deref() == Some(reference)
        };
        let ids = |of: &dyn Fn(&str, &Owed) -> bool| -> Vec<&String> {
            (all.iter())
                .filter(|(id, o)| of(id, o))
                .map(|(id, _)| *id)
                .collect()
        };
        let mut closes = Vec::new();
        if kind != TellKind::Ack {
            closes = ids(&named);
            if closes.is_empty() {
                closes = ids(&|_, o| o.reference == reference);
            }
            if closes.is_empty()
                && all.len() == 1
                && !matches!(kind, TellKind::Info | TellKind::Fyi)
                && !kind.asks()
            {
                closes = ids(&|_, _| true);
            }
        }
        let open = ids(&|id, _| !closes.iter().any(|c| *c == id));
        Settles { closes, open }
    }

    /// The part of `msg.sent` that concerns questions between agents: one asked, an answer, and
    /// the two reminders.
    pub(super) fn owed_sent(&mut self, e: &Event, d: &MsgSent, ts: DateTime<Utc>) {
        let named = || e.re.iter().chain(&d.closes);
        match (e.actor.kind, d.kind.as_str()) {
            (ActorKind::Hub, STILL_WAITING) if e.actor.id == "hub" => {
                for id in named() {
                    self.owed_chase(
                        id,
                        &ChaseMove::Rang {
                            tell: &e.id,
                            at: ts,
                        },
                    );
                }
            }
            (ActorKind::Hub, UNANSWERED) if e.actor.id == "hub" => {
                for id in named() {
                    self.owed_chase(id, &ChaseMove::Told);
                }
            }
            // A host's: of the question's ask, or of the question itself by a host from before
            // #2967. Either way the one who owes was rung.
            (ActorKind::Host, STILL_WAITING) => {
                let Some(re) = &e.re else { return };
                let rung: Vec<String> = (self.owed.iter())
                    .filter(|(id, o)| *id == re || o.ask.as_ref() == Some(re))
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in rung {
                    self.owed_chase(
                        &id,
                        &ChaseMove::Rang {
                            tell: &e.id,
                            at: ts,
                        },
                    );
                }
            }
            (ActorKind::Agent, _) => self.owed_told(e, d, ts),
            _ => {}
        }
    }

    fn owed_told(&mut self, e: &Event, d: &MsgSent, ts: DateTime<Utc>) {
        let way = (e.actor.id.as_str(), d.to.as_str());
        let answered: Vec<String> = self
            .settles(way, &d.kind, &d.reference, e.re.as_deref(), ts)
            .closes
            .into_iter()
            .cloned()
            .collect();
        for id in answered {
            self.owed_move(&id, TellPhase::Answered { at: ts });
        }
        let asks = matches!(TellKind::parse(&d.kind), TellKind::Ask | TellKind::Question);
        if !asks
            || !(crate::event::is_agent_id(&d.to) || d.to == COORDINATOR)
            || self.owed_name(&d.to) == self.owed_name(&e.actor.id)
        {
            return;
        }
        let ask = self.ask_carried(d).map(str::to_string);
        // The same question told again while its ask is open is no second one.
        if ask.is_some() && (self.owed.values()).any(|o| o.ask == ask && self.still_owed(o)) {
            return;
        }
        self.owed.entry(e.id.clone()).or_insert_with(|| Owed {
            from: e.actor.id.clone(),
            to: d.to.clone(),
            kind: d.kind.clone(),
            reference: d.reference.clone(),
            since: ts,
            by: d.answer_by,
            group: d.group.clone(),
            ask,
            phase: TellPhase::Sent,
            chase: Chase::Quiet,
        });
    }

    fn owed_move(&mut self, id: &str, to: TellPhase) {
        if let Some(o) = self.owed.get_mut(id)
            && let Some(next) = o.phase.next(to)
        {
            o.phase = next;
        }
    }

    fn owed_chase(&mut self, id: &str, e: &ChaseMove) {
        if let Some(o) = self.owed.get_mut(id)
            && let Some(next) = o.chase.next(e)
        {
            o.chase = next;
        }
    }

    /// A question follows its doorbell (`move_mail`), one in the coordinator's digest that
    /// digest's delivery.
    pub(super) fn owed_follow(&mut self, id: &str) {
        let Some(m) = self.mail.get(id) else { return };
        let Some(phase) = TellPhase::of_mail(m.state()) else {
            return;
        };
        if m.msg.kind == TELL_DIGEST && matches!(phase, TellPhase::Delivered { .. }) {
            for id in self.batched(id) {
                self.owed_move(&id, phase);
            }
        }
        self.owed_move(id, phase);
    }

    /// Drops the records past their time by `now`, an event's `ts`, and the oldest over the cap.
    pub(super) fn prune_owed(&mut self, now: DateTime<Utc>) {
        self.owed.retain(|_, o| match o.phase {
            TellPhase::Answered { at } => now - at <= ANSWERED_KEPT,
            _ => now - o.since <= OWED_KEPT,
        });
        while self.owed.len() > MAX_OWED {
            let answered = |o: &Owed| matches!(o.phase, TellPhase::Answered { .. });
            let oldest = (self.owed.iter())
                .min_by_key(|(id, o)| (!answered(o), o.since, *id))
                .map(|(id, _)| id.clone());
            let Some(id) = oldest else { return };
            self.owed.remove(&id);
        }
    }

    /// A name `tell` takes for `id`: the short one, where it means one agent.
    fn owed_address<'a>(&self, id: &'a str) -> &'a str {
        match self.agents_named(short(id)).as_slice() {
            [one] if *one == id => short(id),
            _ => id,
        }
    }

    /// How `o` is answered: the exact command.
    fn owed_command(&self, o: &Owed) -> String {
        if let Some(ask) = &o.ask {
            return format!("agent-fleet ask answer {ask} \"<text>\"");
        }
        let reference = match o.reference.contains(char::is_whitespace) {
            true => format!("\"{}\"", o.reference),
            false => o.reference.clone(),
        };
        let sender = self.owed_name(&o.from);
        format!(
            "agent-fleet tell {} ANSWER {reference} \"<text>\"",
            self.owed_address(&sender)
        )
    }

    /// Why `owner` has not answered, as far as the log knows.
    fn owed_reason(&self, owner: &str, o: &Owed, now: DateTime<Utc>) -> String {
        let Some(a) = self.agents.get(owner) else {
            return match o.to == COORDINATOR && owner == COORDINATOR {
                true => "nobody holds the coordinator role".into(),
                false => "ended".into(),
            };
        };
        let quiet = mins(now - a.since);
        let state = if self.stopped_on_account(owner) {
            "stopped on its account".into()
        } else if crate::state::limited(self, owner, now) {
            "out of quota or rate limited".into()
        } else if self.at_prompts_since(owner, now).is_some() {
            "at a prompt".into()
        } else {
            match a.state {
                AgentState::Working => {
                    format!("working since {}", a.since.format("%H:%MZ"))
                }
                AgentState::Idle | AgentState::Done => format!("idle {quiet}"),
                AgentState::Blocked => format!("blocked {quiet}"),
                AgentState::Unknown => "its state is not known".into(),
            }
        };
        match o.phase {
            TellPhase::Sent => format!("never delivered, {state}"),
            TellPhase::Delivered { .. } => format!("not read, {state}"),
            TellPhase::Failed { .. } => format!("not read, handed on as a dead letter, {state}"),
            TellPhase::Read { .. } | TellPhase::Answered { .. } => state,
        }
    }

    /// Whether the sender already has an `UNREAD` letter for the tell `id`, or for the digest
    /// that stands for it. Only one that is in the log counts.
    fn owed_unread_said(&self, id: &str) -> bool {
        let digest = match self.mail.get(id).map(Mail::state) {
            Some(MailState::Digested { digest }) => Some(digest),
            _ => None,
        };
        self.escalated.contains(id) || digest.is_some_and(|d| self.escalated.contains(d))
    }

    fn owed_step(&self, id: &str, o: &Owed, now: DateTime<Utc>) -> Step {
        let term = chrono::Duration::minutes(WAITING_MIN as i64);
        let longest = term * 3;
        let (mut owner, sender) = (self.owed_name(&o.to), self.owed_name(&o.from));
        // A sender that is away hears nothing, and with none left the question ends in silence.
        // One outside the fleet tree is never rung on the fleet's own initiative.
        if !self.agents.contains_key(&sender) || self.outside_tree(&sender) || owner == sender {
            return Step::Leave;
        }
        if let Some(ask) = &o.ask {
            // Passed on, or on the board: it waits on the operator.
            let Some(AskState::Open(a)) = self.asks.get(ask) else {
                return Step::Leave;
            };
            let Some(waits_on) = self.answerer(a) else {
                return Step::Leave;
            };
            owner = waits_on;
        }
        let up = self.agents.get(&owner);
        let (rang, from) = match &o.chase {
            Chase::RungOwer { tell, at } => (Some(tell.as_str()), *at),
            Chase::Quiet => (None, o.phase.at().unwrap_or(o.since)),
            Chase::ToldSender => return Step::Leave,
        };
        // A successor never saw it: its time begins when it came up.
        let from = up.map_or(from, |a| from.max(State::ulid_ts(&a.life)));
        // `--answer-by` counts from the send, whatever the turn does.
        let by = o.by.filter(|_| o.chase.is_quiet());
        if now - by.unwrap_or(from) > CHASED + longest {
            return Step::Leave;
        }
        let tell = || Step::Tell(self.owed_reason(&owner, o, now));
        let Some(a) = up else {
            return match self.life(&owner, now) {
                Life::Gone { .. } | Life::Retired => tell(),
                Life::Down { since } if now - since >= GONE_AFTER => tell(),
                Life::Unknown if now - from >= longest => tell(),
                _ => Step::Wait,
            };
        };
        if o.ask.is_some() && o.chase.is_quiet() {
            // Its host reminds first. One that is away does not, and the sender hears of it.
            return match now - from >= longest + term {
                true => tell(),
                false => Step::Wait,
            };
        }
        let unrung = o.phase == TellPhase::Sent && o.chase.is_quiet();
        let over = match by {
            Some(by) => now >= by,
            None if unrung || a.state == AgentState::Unknown => now - from >= longest,
            None => self.term_over(rang, from, &owner, now, term),
        };
        if !over {
            return Step::Wait;
        }
        if !o.chase.is_quiet() {
            return tell();
        }
        let read = match o.phase {
            TellPhase::Read { .. } => true,
            // A dead letter carries the whole question to whoever it went to.
            TellPhase::Failed { .. } => match self.mail.get(id).map(Mail::state) {
                Some(MailState::DeadLettered { letter, .. }) => {
                    (self.mail.get(letter)).is_some_and(|l| self.owed_name(&l.msg.to) == owner)
                }
                _ => false,
            },
            _ => false,
        };
        // Unread: the tell's own retransmits ring it.
        if !read {
            return match self.owed_unread_said(id) {
                true => Step::Leave,
                false => tell(),
            };
        }
        let deaf = self.outside_tree(&owner)
            || self.stopped_on_account(&owner)
            || crate::state::limited(self, &owner, now)
            || self.at_prompts_since(&owner, now).is_some();
        match deaf {
            true => tell(),
            false => Step::Ring(owner),
        }
    }

    /// The reminders due at `now`, as `(the question, tell)`; the tell's `closes` names the
    /// other questions it is about. First one `STILL-WAITING` to each agent that owes, about all
    /// it owes that is due; a term later one `UNANSWERED` to the sender, for a broadcast one for
    /// all its letters. The hub writes them, so they also come while a machine is away.
    pub fn owed_reminders(&self, now: DateTime<Utc>) -> Vec<(String, MsgSent)> {
        let mut rings: BTreeMap<String, Vec<&String>> = BTreeMap::new();
        let mut groups: BTreeMap<(&String, &String), Vec<(&String, Step)>> = BTreeMap::new();
        let mut out = Vec::new();
        for (id, o) in self.owed.iter().filter(|(_, o)| self.still_owed(o)) {
            let step = self.owed_step(id, o, now);
            if let Step::Ring(owner) = &step {
                rings.entry(owner.clone()).or_default().push(id);
            }
            match (&o.group, step) {
                (Some(group), step) => {
                    (groups.entry((group, &o.from)).or_default()).push((id, step));
                }
                (None, Step::Tell(why)) => {
                    let text = format!(
                        "{} has not answered your {} after {}: {why}. You asked: \"{}\"",
                        short(&self.owed_name(&o.to)),
                        o.kind,
                        mins(now - o.since),
                        cut(self.owed_text(id), QUESTION_NAMED)
                    );
                    out.push(self.owed_unanswered(vec![id], text));
                }
                (None, _) => {}
            }
        }
        out.extend(
            (groups.iter())
                .filter_map(|((group, _), missing)| self.owed_group(group, missing, now)),
        );
        out.extend((rings.iter()).map(|(to, ids)| self.owed_ring(to, ids, now)));
        out
    }

    fn owed_text(&self, id: &str) -> &str {
        self.mail.get(id).map_or("", |m| &m.msg.text)
    }

    fn owed_unanswered(&self, ids: Vec<&String>, text: String) -> (String, MsgSent) {
        let o = &self.owed[ids[0]];
        let letter = MsgSent {
            to: self.owed_name(&o.from),
            kind: UNANSWERED.into(),
            reference: o.reference.clone(),
            text,
            closes: ids[1..].iter().map(|id| (*id).clone()).collect(),
            group: None,
            answer_by: None,
        };
        (ids[0].clone(), letter)
    }

    /// The one `UNANSWERED` of the broadcast `group`, once nothing more comes first for any of
    /// its `missing` letters.
    fn owed_group(
        &self,
        group: &str,
        missing: &[(&String, Step)],
        now: DateTime<Utc>,
    ) -> Option<(String, MsgSent)> {
        let told = missing.iter().any(|(id, _)| self.owed[*id].chase.told());
        let waits = |s: &Step| matches!(s, Step::Wait | Step::Ring(_));
        if told
            || missing.iter().any(|(_, s)| waits(s))
            || !missing.iter().any(|(_, s)| matches!(s, Step::Tell(_)))
        {
            return None;
        }
        let all = (self.owed.values())
            .filter(|o| o.group.as_deref() == Some(group))
            .count();
        let names: Vec<String> = (missing.iter())
            .map(|(id, _)| {
                let o = &self.owed[*id];
                let owner = self.owed_name(&o.to);
                format!("{} ({})", short(&owner), self.owed_reason(&owner, o, now))
            })
            .collect();
        let ids: Vec<&String> = missing.iter().map(|(id, _)| *id).collect();
        let text = format!(
            "{} of {all} answered your {}, missing: {}",
            all - ids.len(),
            self.owed[ids[0]].kind,
            names.join(", ")
        );
        Some(self.owed_unanswered(ids, text))
    }

    /// The `STILL-WAITING` to `to` about the questions `ids`, each with its words and how to
    /// answer it. What does not fit one event comes with the next.
    fn owed_ring(&self, to: &str, ids: &[&String], now: DateTime<Utc>) -> (String, MsgSent) {
        let mut ids = ids.to_vec();
        ids.sort_by_key(|id| (self.owed[*id].since, *id));
        let lines: Vec<(&String, String)> = (ids.iter())
            .map(|id| {
                let o = &self.owed[*id];
                let line = format!(
                    "{} waits for your answer to its {} {} of {} ago: \"{}\" Answer with `{}`; words in your own pane reach nobody.",
                    short(&self.owed_name(&o.from)),
                    o.kind,
                    o.reference,
                    mins(now - o.since),
                    cut(self.owed_text(id), QUESTION_SHOWN),
                    self.owed_command(o)
                );
                (*id, line)
            })
            .collect();
        let fit = digest_fit(&lines).max(1);
        let text: Vec<&str> = lines[..fit].iter().map(|(_, l)| l.as_str()).collect();
        let ring = MsgSent {
            to: to.into(),
            kind: STILL_WAITING.into(),
            reference: self.owed[ids[0]].reference.clone(),
            text: text.join("\n"),
            closes: ids[1..fit].iter().map(|id| (*id).clone()).collect(),
            group: None,
            answer_by: None,
        };
        (ids[0].clone(), ring)
    }

    /// What `tell` says at once of a tell `from` → `to` that leaves questions open: those `to`
    /// itself asked, else the one of somebody else on the ref it names.
    pub fn owed_hint(
        &self,
        from: &str,
        to: &str,
        kind: &str,
        reference: &str,
        now: DateTime<Utc>,
    ) -> Option<String> {
        if TellKind::parse(kind).asks() {
            return None;
        }
        let settled = self.settles((from, to), kind, reference, None, now);
        if !settled.closes.is_empty() {
            return None;
        }
        let me = self.owed_name(from);
        let open: Vec<&Owed> = match settled.open.is_empty() {
            false => settled.open.iter().map(|id| &self.owed[*id]).collect(),
            true => (self.owed.values())
                .filter(|o| {
                    o.reference == reference && self.still_owed(o) && self.owed_name(&o.to) == me
                })
                .collect(),
        };
        let lines: Vec<String> = (open.iter())
            .map(|o| {
                format!(
                    "{} still waits for your answer to its {} {} of {} ago: `{}`",
                    short(&self.owed_name(&o.from)),
                    o.kind,
                    o.reference,
                    mins(now - o.since),
                    self.owed_command(o)
                )
            })
            .collect();
        (!lines.is_empty()).then(|| {
            format!(
                "this {kind} answers no open question.\n{}",
                lines.join("\n")
            )
        })
    }

    /// The open `QUESTION`s whose reminder is out, for `doctor`.
    pub fn owed_rung(&self, now: DateTime<Utc>) -> impl Iterator<Item = &Owed> {
        (self.owed.values()).filter(move |o| {
            o.kind == TellKind::Question.wire()
                && !o.chase.is_quiet()
                && now - o.since <= CHASED
                && self.still_owed(o)
        })
    }
}

#[cfg(test)]
mod tests;
