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
use crate::cmdline::sh_quote;
use crate::event::TellKind;
use crate::presence::Life;

/// A question to which nothing happened for this long (its send, delivery, read, ring or its
/// `answer_by`) is not chased any more, whoever came up since: the first start over an old log is
/// quiet.
const CHASED: chrono::Duration = chrono::Duration::hours(6);
/// An answered one is kept this long, for the count of a broadcast.
const ANSWERED_KEPT: chrono::Duration = READ_KEPT;
/// One still owed is kept this long after its send.
const OWED_KEPT: chrono::Duration = chrono::Duration::days(7);
/// Most records kept: the oldest answered go first, then the oldest.
const MAX_OWED: usize = 1000;
/// How long the recipient's host has for its `UNREAD` letter before the hub speaks of an unread
/// question: past this no letter is coming.
const HOST_LATE: chrono::Duration = chrono::Duration::minutes(5);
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
    /// The ask of somebody else that is its ref, open when it was written: with the end of that
    /// one there is nothing left to answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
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
    /// Tell the sender; the agent it waits on now.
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

    /// Whether nobody answered `o` yet. The end of its `ask.raised`, or of the one it is about,
    /// however it came, ends it.
    pub fn still_owed(&self, o: &Owed) -> bool {
        !matches!(o.phase, TellPhase::Answered { .. })
            && (o.ask.iter().chain(&o.about)).all(|a| {
                matches!(
                    self.asks.get(a),
                    Some(AskState::Open(_) | AskState::Passed(_))
                )
            })
    }

    /// Who was handed the question `id` as a dead letter.
    fn owed_letter(&self, id: &str, o: &Owed) -> Option<String> {
        let TellPhase::Failed { .. } = o.phase else {
            return None;
        };
        let Some(MailState::DeadLettered { letter, .. }) = self.mail.get(id).map(Mail::state)
        else {
            return None;
        };
        Some(self.owed_name(&self.mail.get(letter)?.msg.to))
    }

    /// Whether `who` can answer the question `id`: the one it was put to, or whoever was handed
    /// it as a dead letter.
    fn owes(&self, id: &str, o: &Owed, who: &str) -> bool {
        self.owed_name(&o.to) == who || self.owed_letter(id, o).as_deref() == Some(who)
    }

    /// The questions `to` put to `from` before `at`, and which of them a `kind` on `reference`
    /// answers: the one it names (`re`, or the ref is its id or its ask's), else each on that
    /// ref, else the only one put to `from`. An `ACK` says "read" and answers none. A word for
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
            .filter(|(id, o)| {
                o.since < at
                    && at - o.since <= OWED_KEPT
                    && self.still_owed(o)
                    && self.owed_name(&o.from) == sender
                    && self.owes(id, o, &owner)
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
        // Whoever has it as a dead letter answers it by name alone: most of what the coordinator
        // tells the sender is about something else.
        let put = ids(&|_, o| self.owed_name(&o.to) == owner);
        let mut closes = Vec::new();
        if kind != TellKind::Ack {
            closes = ids(&named);
            if closes.is_empty() {
                closes = ids(&|_, o| o.reference == reference);
            }
            if closes.is_empty()
                && put.len() == 1
                && !matches!(kind, TellKind::Info | TellKind::Fyi)
                && !kind.asks()
            {
                closes = put;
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
        // Here, not at every event: only a tell reads the records as open or adds one.
        self.prune_owed(ts);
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
        let ask = self.ask_carried(&e.actor.id, d).map(str::to_string);
        let about = matches!(
            self.asks.get(&d.reference),
            Some(AskState::Open(_) | AskState::Passed(_))
        )
        .then(|| d.reference.clone())
        .filter(|a| ask.as_ref() != Some(a));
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
            about,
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
    fn prune_owed(&mut self, now: DateTime<Utc>) {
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
            return format!("agent-fleet ask answer {} \"<text>\"", sh_quote(ask));
        }
        let sender = self.owed_name(&o.from);
        format!(
            "agent-fleet tell {} ANSWER {} \"<text>\"",
            sh_quote(self.owed_address(&sender)),
            sh_quote(&o.reference)
        )
    }

    /// Why `owner`, on whom `o` waits now, has not answered, as far as the log knows.
    fn owed_reason(&self, owner: &str, o: &Owed, now: DateTime<Utc>) -> String {
        let Some(a) = self.agents.get(owner) else {
            return match owner == COORDINATOR {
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
            // How far the tell got says nothing of an agent it was not sent to.
            _ if self.owed_name(&o.to) != owner => state,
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
        let (rang, own) = match &o.chase {
            Chase::RungOwer { tell, at } => (Some(tell.as_str()), *at),
            Chase::Quiet => (None, o.phase.at().unwrap_or(o.since)),
            Chase::ToldSender => return Step::Leave,
        };
        // A successor never saw it: its time begins when it came up.
        let from = up.map_or(own, |a| own.max(State::ulid_ts(&a.life)));
        // Since the last thing that happened to the question itself, which no new life changes.
        // Without its words nothing is written.
        if now - o.by.map_or(own, |by| by.max(own)) > CHASED || self.owed_text(id).is_empty() {
            return Step::Leave;
        }
        // `--answer-by` counts from the send, whatever the turn does.
        let by = o.by.filter(|_| o.chase.is_quiet());
        let tell = || Step::Tell(owner.clone());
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
        let unread = match o.phase {
            TellPhase::Sent | TellPhase::Delivered { .. } => true,
            // A dead letter carries the whole question to whoever it went to.
            TellPhase::Failed { .. } => self.owed_letter(id, o).as_ref() != Some(&owner),
            TellPhase::Read { .. } | TellPhase::Answered { .. } => false,
        };
        if o.chase.is_quiet() && unread {
            // The tell's own retransmits ring it, and its host's `UNREAD` tells the sender.
            // Once it is read, the term begins.
            if self.owed_unread_said(id) {
                return Step::Leave;
            }
            let host = match (o.phase, a.state) {
                // Never delivered, or a state no host judges.
                (TellPhase::Sent, _) | (_, AgentState::Unknown) => from + longest,
                // While a turn lasts its host writes only once the agent looks hung.
                (_, AgentState::Working) => from.max(a.since) + WORKING_HUNG + HOST_LATE,
                _ => from.max(a.since - UNREAD_ESCALATE) + UNREAD_ESCALATE + HOST_LATE,
            };
            let late = now >= host;
            return match late && by.is_none_or(|by| now >= by) {
                true => tell(),
                false => Step::Wait,
            };
        }
        let over = match by {
            Some(by) => now >= by,
            None if a.state == AgentState::Unknown => now - from >= longest,
            None => self.term_over(rang, from, &owner, now, term),
        };
        if !over {
            return Step::Wait;
        }
        if !o.chase.is_quiet() {
            return tell();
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
                (None, Step::Tell(owner)) => {
                    let text = self.owed_no_answer(id, o, &owner, now);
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

    /// What the sender of `o` is told; `owner`: the one it waits on now.
    fn owed_no_answer(&self, id: &str, o: &Owed, owner: &str, now: DateTime<Utc>) -> String {
        let asked = self.owed_name(&o.to);
        let why = self.owed_reason(owner, o, now);
        // Up, and the ask, if there is one, is still its to answer.
        let has_it = matches!(self.life(&asked, now), Life::Up | Life::Retiring)
            && o.ask.as_ref().is_none_or(|a| {
                matches!(self.asks.get(a), Some(AskState::Open(a)) if self.may_answer(&asked, a))
            });
        let (asked_is, owner_is) = (short(&asked), short(owner));
        let whom = if asked == owner {
            format!("{owner_is}: {why}")
        } else if has_it {
            format!("{asked_is} has it, and {owner_is} can answer it too: {why}")
        } else {
            let gone = match self.life(&asked, now) {
                Life::Up | Life::Retiring => "no longer has it",
                Life::Gone { .. } | Life::Retired => "has ended",
                Life::Down { since } if now - since >= GONE_AFTER => "has ended",
                _ => "is not up",
            };
            format!("{asked_is} {gone}; it waits on {owner_is}, {why}")
        };
        format!(
            "no answer to your {} after {}. {whom}. You asked: \"{}\"",
            o.kind,
            mins(now - o.since),
            cut(self.owed_text(id), QUESTION_NAMED)
        )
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
            true => (self.owed.iter())
                .filter(|(id, o)| {
                    o.reference == reference
                        && now - o.since <= OWED_KEPT
                        && self.still_owed(o)
                        && self.owes(id, o, &me)
                })
                .map(|(_, o)| o)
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
