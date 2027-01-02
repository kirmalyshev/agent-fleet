//! A tell held at its recipient's pane (a dialog, a screen or box that cannot be read, a box
//! that holds unsent text): who is told after `HELD_ALERT`, and the card in the operator's Inbox
//! where nobody stands above the one held.

use super::*;
use crate::state::TELL_DIGEST;
use crate::stuck::InBox;
use crate::tell::MailState;

/// The cause of the card about the held box of an agent: `box:<agent>@<host>`.
fn cause(agent: &str, host: &str) -> String {
    format!("box:{agent}@{host}")
}

/// One recipient's input box found holding text, over all of its rings.
pub(super) struct Draft {
    pub(super) since: DateTime<Utc>,
    looked: Instant,
    pub(super) held: Option<Instant>,
    pub(super) alerted: bool,
}

impl Draft {
    /// The box of `to` was just found holding text. One not looked at for a few retries is a
    /// new one: its tells were read meanwhile, and the box with it may have been emptied.
    pub(super) fn seen<'a>(drafts: &'a mut HashMap<String, Self>, to: &str) -> &'a mut Self {
        let new = || Self {
            since: chrono::Utc::now(),
            looked: Instant::now(),
            held: None,
            alerted: false,
        };
        let draft = drafts.entry(to.to_string()).or_insert_with(new);
        if draft.looked.elapsed() > RETRY_AFTER * 3 {
            *draft = new();
        }
        draft.looked = Instant::now();
        draft
    }
}

/// How many tells wait for `agent`: the count of its card, and the card's reason to stand.
fn waiting(state: &State, agent: &str) -> usize {
    // Those a digest stands for wait too; the digest is not one of them.
    state
        .mail
        .values()
        .filter(|m| m.queued() || matches!(m.state(), MailState::Digested { .. }))
        .filter(|m| m.msg.kind != TELL_DIGEST)
        .filter(|m| state.recipient(&m.msg.to) == Some(agent))
        .count()
}

/// The open card with `cause`, by its `ask.raised` id.
fn open_card<'a>(state: &'a State, cause: &str) -> Option<&'a str> {
    let mut open = state
        .asks
        .iter()
        .filter_map(|(id, a)| Some((id, a.open()?)));
    open.find(|(_, a)| a.cause.as_deref() == Some(cause))
        .map(|(id, _)| id.as_str())
}

impl Host {
    /// A ring that could not be typed since `HELD_ALERT` ago is told to the recipient's lead,
    /// once: `held` and `alerted` are those of what holds it. With nobody above the recipient a
    /// tell to tell of it would be held with the rest, so the operator gets a card.
    pub(super) async fn held_alert(
        &self,
        held: &mut Option<Instant>,
        alerted: &mut bool,
        state: &State,
        to: &str,
        msg: &Msg,
        why: &str,
    ) {
        let since = *held.get_or_insert_with(Instant::now);
        if *alerted || since.elapsed() < HELD_ALERT {
            return;
        }
        // Never a lead outside the tree, as `stuck::tell`.
        let lead = crate::doctor::escalate(state, to)
            .filter(|l| state.in_tree(l))
            .or_else(|| state.coordinator())
            .filter(|l| *l != to);
        let minutes = since.elapsed().as_secs() / 60;
        let Some(lead) = lead else {
            *alerted = self.card_held_box(state, to, why, minutes).await;
            return;
        };
        *alerted = true;
        eprintln!("agent-fleet host: a tell to {to} is held, {why}: {lead} is told");
        self.publish(self.presence(Known::MsgSent(MsgSent {
            to: lead.to_string(),
            kind: "STALLED".into(),
            reference: to.to_string(),
            text: format!(
                "{} held {minutes}m: {why}; the {} {} from {} is not rung",
                crate::host::short(to),
                msg.kind,
                msg.reference,
                crate::host::short(&msg.from)
            ),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        })))
        .await;
    }

    /// A ring held by what the pane shows: a dialog, or no screen at all. A question form that
    /// `to` declared it waits at alarms nobody (#3035), and ends the hold: what follows it
    /// counts from its own start.
    pub(super) async fn held_by_screen(
        &self,
        held: &mut Option<Instant>,
        alerted: &mut bool,
        state: &State,
        to: &str,
        msg: &Msg,
        shown: Option<&str>,
    ) {
        if shown.is_some_and(|t| crate::asking::question_awaited(state, to, t)) {
            (*held, *alerted) = (None, false);
            return;
        }
        let why = match shown {
            Some(_) => "dialog open",
            None => "screen unreadable",
        };
        self.held_alert(held, alerted, state, to, msg, why).await;
    }

    /// Puts the held box of `to` into the operator's Inbox, once; whether it is there.
    async fn card_held_box(&self, state: &State, to: &str, why: &str, minutes: u64) -> bool {
        let cause = cause(to, &self.cfg.host);
        if open_card(state, &cause).is_some() {
            return true;
        }
        let waiting = waiting(state, to);
        let name = crate::host::short(to);
        eprintln!("agent-fleet host: tells to {to} are held, {why}: the operator is asked");
        self.publish(self.presence(Known::AskRaised(crate::event::AskRaised {
            goal_yes: None,
            addressee: None,
            passes: vec![],
            merge_yes: None,
            builds: None,
            note_options: vec![],
            not_urgent: false,
            rule: Some("only a person may touch what stands in a terminal".into()),
            why: Some("Nobody stands above this agent, and nothing is typed over it.".into()),
            lead: None,
            reference: None,
            question: format!(
                "Tells to {name} are held {minutes}m: {why}. Waiting: {waiting}. Open its \
                 terminal or chat."
            ),
            options: Vec::new(),
            recommendation: Some("Answer or clear what stands in its terminal or chat.".into()),
            context: None,
            cause: Some(cause),
        })))
        .await
    }

    /// Takes each card of this host about a held box out of the Inbox once no tell waits, the
    /// box is free or its pane is gone, at most one look in `RETRY_AFTER`.
    pub(super) async fn withdraw_box_cards(
        &self,
        state: &State,
        looked: &mut HashMap<String, Instant>,
    ) {
        let ours = format!("@{}", self.cfg.host);
        for (id, ask) in &state.asks {
            let Some(agent) = ask
                .open()
                .and_then(|a| a.cause.as_deref())
                .and_then(|c| c.strip_prefix("box:")?.strip_suffix(&ours))
            else {
                continue;
            };
            if looked.get(id).is_some_and(|t| t.elapsed() < RETRY_AFTER) {
                continue;
            }
            looked.insert(id.clone(), Instant::now());
            let Some(reason) = self.freed(state, agent).await else {
                continue;
            };
            let body = Known::AskWithdrawn(crate::event::AskWithdrawn {
                answer: None,
                reason: reason.into(),
                standing: None,
                quoted: None,
            });
            self.publish(self.presence(body).re(id)).await;
        }
    }

    /// Why the card of `agent` has nothing left to say: no tell waits, or nothing holds a ring
    /// at its pane any more. `None` while it has or that cannot be told.
    async fn freed(&self, state: &State, agent: &str) -> Option<&'static str> {
        if waiting(state, agent) == 0 {
            return Some("no tell waits any more");
        }
        let pane = {
            let panes = self.panes.read();
            panes
                .agents()
                .find(|(_, l)| l.agent == agent)
                .map(|(p, _)| p.clone())
        };
        let Some(pane) = pane else {
            let listed = self.inventoried.load(std::sync::atomic::Ordering::Acquire);
            return listed.then_some("no pane runs it any more");
        };
        // A chat holds by its question, which no screen shows.
        if self.cfg.mux.question(&pane).await != Question::Clear {
            return None;
        }
        if self.cfg.mux.is_chat(&pane) {
            let readable = self.cfg.mux.chat_messages(&pane).await.is_some();
            return readable.then_some("its chat takes tells again");
        }
        let shown = crate::stuck::screen_of(self, &pane).await?;
        if crate::program::screen::dialog_open(&shown) {
            return None;
        }
        if let Some(kind) = state.agents.get(agent).and_then(|a| a.kind.as_deref())
            && let Some(held) = crate::stuck::in_box(&self.cfg.mux, &pane, kind)
                .await
                .ok()?
            && !matches!(&held, InBox::Text(t) if our_ring(state, t)
                || crate::program::screen::terminal_answer(t))
        {
            return None;
        }
        Some("its pane takes tells again")
    }
}
