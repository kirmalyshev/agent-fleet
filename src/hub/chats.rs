//! The board's part of work handed in from a chat (#2192): its list, and the person taking back
//! an answer the chat gave.

use std::collections::BTreeSet;

use axum::extract::{Extension, Json, State as AxState};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::state::{Ask, AskState, GivenPhase, GivenWork, Outcome, Withdrawn, chat_task_head};

/// The context line of a card raised again.
const AGAIN: &str = "- Asked again: you said the answer from the chat was not yours.";

#[derive(Deserialize)]
pub(super) struct RetakeBody {
    ask: String,
}

pub(super) async fn post_retake(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<RetakeBody>,
) -> Response {
    let mut hub = hub.lock().unwrap();
    let now = Utc::now();
    match operator_only(&scope).and_then(|()| hub.retake(&b.ask, now)) {
        Ok(()) => Json(json!({ "now": now })).into_response(),
        Err(r) => board_reject(r, now, json!({})),
    }
}

impl Hub {
    /// The open tasks before the reported ones, each newest first, and the answers chats gave
    /// in the last day. `None` when there is neither.
    pub(super) fn chats(&self, now: DateTime<Utc>, dismissed: &BTreeSet<String>) -> Option<Value> {
        let mut tasks: Vec<(bool, DateTime<Utc>, &String, &GivenWork)> = self
            .state
            .given_work
            .iter()
            .filter(|(id, w)| w.chat.is_some() && !dismissed.contains(*id))
            // #2151: a setup test whose report names its card is that card, also once answered.
            .filter(|(id, w)| self.state.test_card(id, w).is_none())
            .filter_map(|(id, w)| match &w.phase {
                GivenPhase::Open => Some((false, w.since, id, w)),
                GivenPhase::Answered { at, .. } => {
                    (now - *at < ANSWER_SHOWN).then_some((true, *at, id, w))
                }
            })
            .collect();
        tasks.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let tasks: Vec<Value> = tasks
            .into_iter()
            .map(|(_, since, id, w)| {
                let (repo, words) = chat_task_head(&w.text);
                // A report does not hide that the work failed.
                let without_report = GivenWork {
                    phase: GivenPhase::Open,
                    ..w.clone()
                };
                let outcome = match &w.phase {
                    // Fixed at the report (#2884).
                    GivenPhase::Answered { word: Some(_), .. } => self.state.line_outcome(w),
                    // A report folded before that keeps no word.
                    _ => match self.state.outcome_of(&without_report) {
                        Outcome::Failed => Outcome::Failed,
                        _ => self.state.outcome_of(w),
                    },
                };
                let report = match &w.phase {
                    GivenPhase::Answered { words, .. } => Some(words),
                    GivenPhase::Open => None,
                };
                json!({
                    "id": id,
                    "words": words,
                    "repo": repo,
                    "since": since,
                    "state": "read",
                    "outcome": outcome,
                    "report": report,
                    "agents": self.started_for(w),
                })
            })
            .collect();
        let mut answered: Vec<(&String, &Withdrawn, &String)> = self
            .state
            .asks
            .iter()
            .filter_map(|(id, a)| match a {
                AskState::Withdrawn(w) if now - w.at < ANSWER_SHOWN => {
                    let answer = w.answer.as_ref().filter(|_| self.is_chat_answer(w))?;
                    Some((id, w, answer))
                }
                _ => None,
            })
            .collect();
        answered.sort_by_key(|(_, w, _)| std::cmp::Reverse(w.at));
        let answered: Vec<Value> = answered
            .into_iter()
            .map(|(id, w, answer)| {
                json!({
                    "ask": id,
                    "question": w.ask.question,
                    "answer": answer,
                    "chat": w.by.rsplit('/').next(),
                    "again": self.is_raised_again(id),
                })
            })
            .collect();
        (!tasks.is_empty() || !answered.is_empty())
            .then(|| json!({ "tasks": tasks, "answered": answered }))
    }

    /// By the writer's id, not by the task, which the state may have let go.
    fn is_chat_answer(&self, w: &Withdrawn) -> bool {
        w.answer.is_some() && self.state.writes_as_chat(&w.by)
    }

    /// The tells of "This was not me" name the card whose answer does not hold, and are kept for
    /// a day after they are read, as long as its answer is listed.
    fn is_raised_again(&self, id: &str) -> bool {
        self.state.mail.values().any(|m| {
            m.msg.from == event::BOARD_ACTOR && m.msg.kind == "CHANGES" && m.msg.reference == id
        })
    }

    /// "This was not me": the question of `id` is raised again under its asker, with no rule, so
    /// that it waits for a press, and the asker and its lead hear that the answer does not hold.
    /// The same events an agent writes, so an older hub and host read them.
    pub(super) fn retake(&mut self, id: &str, now: DateTime<Utc>) -> Result<(), Reject> {
        let Some(AskState::Withdrawn(w)) = self.state.asks.get(id) else {
            return Err(Reject::BadRequest(format!(
                "{id} has no answer from a chat"
            )));
        };
        if !self.is_chat_answer(w) {
            return Err(Reject::BadRequest(format!(
                "{id} has no answer from a chat"
            )));
        }
        if self.is_raised_again(id) {
            return Ok(());
        }
        let (ask, answer) = (w.ask.clone(), w.answer.clone().unwrap_or_default());
        let up = |who: &str| {
            let who = self.state.running_now(who);
            self.state
                .agents
                .contains_key(&who)
                .then(|| who.to_string())
        };
        let leads: Vec<String> = self
            .state
            .chain(&ask.by)
            .into_iter()
            .filter_map(up)
            .collect();
        let asker = up(&ask.by);
        let lead = leads
            .first()
            .cloned()
            .or_else(|| self.state.coordinator().map(str::to_string));
        let Some(owner) = asker.clone().or_else(|| lead.clone()) else {
            return Err(Reject::Conflict(
                "neither the asker, its lead nor a coordinator is up to ask again".into(),
            ));
        };
        let raised = again(&ask, &owner, now);
        let new = raised.id.clone();
        let mut hear: Vec<String> = asker.into_iter().chain(lead).collect();
        hear.dedup();
        let mut events = vec![checked(raised)?];
        for to in hear {
            let text = format!(
                "the person says the answer \"{answer}\" from a chat to the question \"{}\" was not theirs: it does not hold, stop acting on it. The question is open again as {new}. If work has gone on from that answer, stop what rests on it and ask your lead.",
                ask.question
            );
            let tell = board_event(&ask, now, answer_tell(&to, id, "CHANGES", text));
            events.push(checked(tell)?);
        }
        self.append_all(events)?;
        Ok(())
    }
}

/// The card of `ask` once more, by `owner`: what it asked, no rule.
fn again(ask: &Ask, owner: &str, now: DateTime<Utc>) -> event::Envelope<Known> {
    let context = match &ask.context {
        Some(c) => format!("{c}\n{AGAIN}"),
        None => AGAIN.into(),
    };
    let body = Known::AskRaised(event::AskRaised {
        question: ask.question.clone(),
        options: ask.options.clone(),
        recommendation: ask.recommendation.clone(),
        context: Some(context),
        cause: None,
        note_options: ask.note_options.clone(),
        not_urgent: ask.not_urgent,
        lead: ask.lead.clone(),
        reference: ask.reference.clone(),
        rule: None,
        why: None,
        addressee: None,
        passes: Vec::new(),
        merge_yes: None,
    });
    let actor = event::Actor {
        kind: event::ActorKind::Agent,
        id: owner.into(),
    };
    let mut e = event::Envelope::new(actor, ask.project.clone(), body);
    e.ts = now;
    e.task = ask.task.clone();
    e
}
