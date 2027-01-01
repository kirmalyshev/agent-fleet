//! What the person writes about a task, under a report of the coordinator's (#3251), or to the
//! lead on a goal's page (#2918): `GET` and `POST /board/say`. The words go out as a tell, as a text of Start new does: to the task's owner
//! when it is up, else its lead, else the coordinator. A tell has no field for what it is about, so
//! its last line says it, and by that line the page finds what was written before. A goal's page
//! also gets the lead's `goal said`, and older words of both, from the log.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use axum::extract::{Extension, Json, Query, State as AxState};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::state::decisions::{Kind, Whose};
use crate::state::{GivenPhase, GivenWork};
use crate::tell::{Mail, MailState};

/// How the last line of such a tell starts; the id and `]` follow.
const ABOUT: &str = "\n\n[about ";
/// The kind for an owner or a lead: a person's word on the work, which rings at once.
const TO_AGENT: &str = "DECIDE";
/// The most questions of a task the page is given, the newest.
const MOST: usize = 50;
/// The most of a goal's talk the page is given, the newest: the person's words and the lead's.
const TALK: usize = 20;

/// What the tell about a goal says after its line: the one way an answer comes to the page.
fn goal_hint(id: &str) -> String {
    format!(
        "\nAnswer with `agent-fleet goal said {id} \"…\"`. It replaces the sentence on the goal's \
         card: when where the goal stands did not change, say that again with one more."
    )
}

/// A task, a text handed to the coordinator, or a goal, by its id.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
enum About {
    Task(String),
    Given(String),
    Goal(String),
}

impl About {
    fn id(&self) -> &str {
        match self {
            Self::Task(id) | Self::Given(id) | Self::Goal(id) => id,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Asked {
    task: Option<String>,
    given: Option<String>,
    goal: Option<String>,
}

impl Asked {
    fn about(self) -> Result<About, Reject> {
        match (self.task, self.given, self.goal) {
            (Some(id), None, None) => Ok(About::Task(id)),
            (None, Some(id), None) => Ok(About::Given(id)),
            (None, None, Some(id)) => Ok(About::Goal(id)),
            _ => Err(Reject::BadRequest(
                "name one `task`, `given` or `goal`".into(),
            )),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct SayBody {
    /// The page's id of this press.
    press: String,
    text: String,
    task: Option<String>,
    given: Option<String>,
    goal: Option<String>,
}

/// Who gets the words.
#[derive(Debug, Clone, PartialEq)]
struct To {
    agent: String,
    role: &'static str,
}

impl To {
    fn json(&self) -> Value {
        json!({ "agent": self.agent, "as": self.role })
    }
}

/// One question and what became of it.
struct Question {
    ask: String,
    task: Option<String>,
    by: String,
    question: String,
    /// The words, when, and the agent that answered; no agent: the person.
    answer: Option<(String, DateTime<Utc>, Option<String>)>,
}

/// A text without the line that says what it is about: the person's words alone. Only the hub's
/// own line goes, an id and a title in quotes: words that merely begin like it stay.
pub(super) fn words_of(text: &str) -> &str {
    let Some((words, line)) = text.rsplit_once(ABOUT) else {
        return text;
    };
    let is_id = |id: &str| {
        let is_event = id.len() == 26 && id.bytes().all(|b| b.is_ascii_alphanumeric());
        is_event || (id.starts_with("task:") && !id.contains(char::is_whitespace))
    };
    let is_id =
        |id: &str| is_id(id) || (id.starts_with("goal:") && !id.contains(char::is_whitespace));
    let is_title = |t: &str| t.is_empty() || (t.starts_with(" \"") && t.ends_with('"'));
    match line.split_once(']') {
        Some((id, rest)) if is_id(id) => {
            // A goal's tell to a lead has the hint under the line, one to the coordinator none.
            let title = match id.starts_with("goal:") {
                true => rest.strip_suffix(&goal_hint(id)).unwrap_or(rest),
                false => rest,
            };
            match is_title(title) && !title.contains('\n') {
                true => words,
                false => text,
            }
        }
        _ => text,
    }
}

/// How far a tell of the board got, as the page names it.
pub(super) fn how_far(m: Option<&Mail>, since: DateTime<Utc>, now: DateTime<Utc>) -> &'static str {
    match m.map(Mail::state) {
        Some(MailState::Sent) if now - since >= crate::doctor::UNDELIVERED => "late",
        Some(MailState::Sent) => "sent",
        // `Dropped`: rung by a host that asks for no `msg.read`.
        Some(
            MailState::Delivered { .. } | MailState::Digested { .. } | MailState::Dropped { .. },
        ) => "delivered",
        // Agents linked to it: it was read before its tell was let go.
        Some(MailState::Read { .. }) | None => "read",
        Some(MailState::DeadLettered { .. }) => "dead",
    }
}

pub(super) async fn get_say(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<Asked>,
) -> Response {
    let about = operator_only(&scope).and_then(|()| q.about());
    // A goal's talk is read from the log: off the lock, as a search for a press is.
    let logged = match &about {
        Ok(About::Goal(id)) => talk_outside(&hub, id.clone()).await,
        _ => Logged::InStore,
    };
    let hub = hub.lock().unwrap();
    let said = about.and_then(|about| hub.talk(&about, Utc::now(), logged));
    match said {
        Ok(talk) => Json(talk).into_response(),
        Err(r) => reject(r),
    }
}

/// What of a goal's talk was read from the log before the lock was taken.
enum Logged {
    /// There is no file to open beside the store (tests): it is read from the store.
    InStore,
    Read(Vec<event::Event>),
    /// The read failed: the talk says so. It is never made up for by a read under the lock,
    /// which would hold the whole hub for that time.
    Failed(String),
}

/// The newest of a goal's talk in the log since the goal was made, one past what the page gets,
/// to say that older exist.
fn talk_in(store: &Store, goal: &str, made: DateTime<Utc>) -> anyhow::Result<Vec<event::Event>> {
    let line = format!("[about {goal}]");
    store.talk(goal, event::BOARD_ACTOR, &line, made, TALK + 1)
}

/// `talk_in` off the runtime and the lock.
async fn talk_outside(hub: &Shared, goal: String) -> Logged {
    let (db, made) = {
        let hub = hub.lock().unwrap();
        // A goal that is not there is refused by `talk`.
        let made = hub.state.goals.get(&goal).map(|g| g.made);
        (hub.db.clone(), made)
    };
    let (Some(db), Some(made)) = (db, made) else {
        return Logged::InStore;
    };
    let read = tokio::task::spawn_blocking(move || {
        Store::open_readonly(&db).and_then(|store| talk_in(&store, &goal, made))
    });
    match read.await {
        Ok(Ok(events)) => Logged::Read(events),
        Ok(Err(e)) => Logged::Failed(format!("{e:#}")),
        Err(e) => Logged::Failed(e.to_string()),
    }
}

pub(super) async fn post_say(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<SayBody>,
) -> Response {
    let reference = format!("{PRESS_REF}{}", b.press);
    let about = Asked {
        task: b.task,
        given: b.given,
        goal: b.goal,
    };
    // As for a task of the board: no search for a press that is refused or still held.
    let search = operator_only(&scope)
        .and_then(|()| check_press(&b.press))
        .is_ok()
        && hub.lock().unwrap().press_held(&reference).is_none();
    let seen = match search {
        true => search_outside(&hub, reference, Some(PRESS_TYPE)).await,
        false => None,
    };
    let mut hub = hub.lock().unwrap();
    let now = Utc::now();
    let said = operator_only(&scope)
        .and_then(|()| about.about())
        .and_then(|about| hub.say(&about, &b.text, &b.press, now, seen.as_ref()));
    match said {
        Ok((to, duplicate)) => {
            Json(json!({ "to": to.json(), "duplicate": duplicate, "now": now })).into_response()
        }
        Err(r) => board_reject(r, now, json!({})),
    }
}

impl Hub {
    fn known(&self, about: &About) -> Result<(), Reject> {
        let is_known = match about {
            About::Task(id) => self.state.tasks.contains_key(id),
            About::Given(id) => {
                self.state.given_work.contains_key(id) || self.state.mail.contains_key(id)
            }
            About::Goal(id) => self.state.goals.contains_key(id),
        };
        let id = about.id();
        is_known
            .then_some(())
            .ok_or_else(|| Reject::BadRequest(format!("{id} is not on the board any more")))
    }

    /// Who gets words about it now: the owner of a task that has not ended, when it is up, else
    /// the lead, else the coordinator. `None`: nobody is up.
    fn say_to(&self, about: &About) -> Option<To> {
        let s = &self.state;
        let root = s.coordinator();
        let task = match about {
            About::Task(id) => s.tasks.get(id),
            About::Given(_) | About::Goal(_) => None,
        };
        let goal_lead = match about {
            About::Goal(id) => s.goals.get(id).and_then(|g| g.answers().lead()),
            _ => None,
        };
        let seats = [
            (task.and_then(|t| t.owner()), "owner"),
            (task.and_then(|t| t.lead.as_deref()).or(goal_lead), "lead"),
        ];
        let up = seats.into_iter().find_map(|(who, role)| {
            let agent = s.running_now(who?);
            let role = if root == Some(&agent) {
                "coordinator"
            } else {
                role
            };
            s.agents.contains_key(&agent).then_some(To { agent, role })
        });
        up.or_else(|| {
            root.map(|agent| To {
                agent: agent.into(),
                role: "coordinator",
            })
        })
    }

    /// Sends `text`, and says to whom; whether the press was sent before.
    fn say(
        &mut self,
        about: &About,
        text: &str,
        press: &str,
        now: DateTime<Utc>,
        seen: Option<&Searched>,
    ) -> Result<(To, bool), Reject> {
        check_press(press)?;
        let nobody = || {
            Reject::Conflict(
                "no owner, no lead and no coordinator is up; start one with `agent-fleet coordinator claude`".into(),
            )
        };
        let reference = format!("{PRESS_REF}{press}");
        // A press sent before says whom it went to then.
        if let Some(m) = self
            .press_held(&reference)
            .and_then(|id| self.state.mail.get(id))
        {
            let is_root = m.msg.to == event::COORDINATOR;
            let to = match is_root {
                true => self.state.coordinator().unwrap_or(&m.msg.to),
                false => &m.msg.to,
            };
            let role = match (is_root, about) {
                (true, _) => "coordinator",
                (false, About::Goal(_)) => "lead",
                (false, _) => "owner",
            };
            let agent = to.to_string();
            return Ok((To { agent, role }, true));
        }
        if self.logged(&reference, Some(PRESS_TYPE), seen)? {
            return Ok((self.say_to(about).ok_or_else(nobody)?, true));
        }
        self.known(about)?;
        let text = text.trim();
        if text.is_empty() {
            return Err(Reject::BadRequest("there are no words in it".into()));
        }
        let to = self.say_to(about).ok_or_else(nobody)?;
        self.check_files(text, &[&to.agent])?;
        let is_root = to.role == "coordinator";
        let task = match about {
            About::Task(id) => self.state.tasks.get(id),
            About::Given(_) | About::Goal(_) => None,
        };
        let goal = match about {
            About::Goal(id) => self.state.goals.get(id),
            _ => None,
        };
        let named = match about {
            // A forge's words stay out of a message of the fleet.
            About::Task(id) => task.and_then(|t| t.own_title(id)).map(str::to_string),
            About::Given(id) => self.given_text(id).map(|t| t.chars().take(200).collect()),
            About::Goal(_) => goal.map(|g| g.words.text.chars().take(200).collect()),
        };
        // On one line: by that the line is known again.
        let named = named.map_or(String::new(), |n| {
            format!(
                " \"{}\"",
                n.split_whitespace().collect::<Vec<_>>().join(" ")
            )
        });
        // As `give_after`: what goes to the coordinator is of its session.
        let session = || to.agent.split('/').nth(1).map(str::to_string);
        let project = task
            .filter(|_| !is_root)
            .map(|t| t.project.clone())
            .or_else(|| goal.map(|g| g.project.clone()))
            .or_else(session)
            .unwrap_or_default();
        let body = Known::MsgSent(event::MsgSent {
            to: match is_root {
                true => event::COORDINATOR.into(),
                false => to.agent.clone(),
            },
            // A TASK takes a report, which the board shows; an agent's or a lead's is no work
            // handed in.
            kind: if is_root { BOARD_TASK } else { TO_AGENT }.into(),
            reference,
            text: match about {
                // The coordinator answers by a report: its `goal said` would stand on the goal's
                // card in the lead's place.
                About::Goal(id) if !is_root => {
                    format!("{text}{ABOUT}{id}]{named}{}", goal_hint(id))
                }
                _ => format!("{text}{ABOUT}{}]{named}", about.id()),
            },
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let mut e = event::Envelope::new(board_operator(), project, body);
        e.ts = now;
        if let About::Task(id) = about {
            e.task = Some(id.clone());
        }
        self.append(checked(e)?)?;
        Ok((to, false))
    }

    /// The words of a text handed to the coordinator.
    fn given_text(&self, id: &str) -> Option<&str> {
        let kept = self.state.given_work.get(id).map(|w| w.text.as_str());
        let text = kept.or_else(|| self.state.mail.get(id).map(|m| m.msg.text.as_str()));
        text.map(words_of)
    }

    fn talk(&self, about: &About, now: DateTime<Utc>, logged: Logged) -> Result<Value, Reject> {
        self.known(about)?;
        let line = format!("{ABOUT}{}]", about.id());
        let mut said: Vec<(&String, &Mail)> = (self.state.mail.iter())
            .filter(|(_, m)| m.msg.from == event::BOARD_ACTOR && m.msg.text.contains(&line))
            .collect();
        said.sort_by_key(|(id, m)| (m.msg.since, *id));
        let said: Vec<Value> = said
            .into_iter()
            .map(|(id, m)| {
                json!({ "id": id, "text": words_of(&m.msg.text), "to": m.msg.to,
                    "since": m.msg.since, "state": how_far(Some(m), m.msg.since, now) })
            })
            .collect();
        let questions = match about {
            About::Given(_) | About::Goal(_) => Vec::new(),
            About::Task(id) => self.questions("", |_, task| task == Some(id)),
        };
        let questions: Vec<Value> = questions
            .iter()
            .take(MOST)
            .map(|q| {
                let mut out = json!({ "id": q.ask, "question": q.question, "by": q.by,
                    "since": State::ulid_ts(&q.ask) });
                if let Some((words, at, by)) = &q.answer {
                    out["answer"] = json!(words);
                    out["at"] = json!(at);
                    if let Some(by) = by {
                        out["answeredBy"] = json!(by);
                    }
                } else if self.waits_for_person(&q.ask) {
                    out["you"] = json!(true);
                }
                out
            })
            .collect();
        let mut talk = json!({ "to": self.say_to(about).map(|to| to.json()),
            "questions": questions, "said": said });
        // Else a day-old question would be missing and nobody told.
        if let (About::Task(_), Err(why)) = (about, self.book.read()) {
            talk["missing"] = json!(why);
        }
        if let About::Goal(id) = about {
            let logged = match logged {
                Logged::Read(events) => events,
                Logged::InStore => {
                    let made = self.state.goals.get(id).map(|g| g.made).unwrap_or_default();
                    talk_in(&self.store, id, made)
                        .map_err(|e| Reject::Internal(format!("{e:#}")))?
                }
                Logged::Failed(why) => {
                    talk["missing"] = json!(format!("the log could not be read: {why}"));
                    Vec::new()
                }
            };
            self.goal_talk(&mut talk, logged);
        }
        Ok(talk)
    }

    /// Adds to a goal's talk what only the log has: the lead's `goal said` as `answers`, and the
    /// person's words whose mail the fleet has let go, with no `state`: nobody knows it now. The
    /// newest `TALK` of both; `older` says that there is more.
    fn goal_talk(&self, talk: &mut Value, logged: Vec<event::Event>) {
        let mut all: BTreeMap<(DateTime<Utc>, String), (bool, Value)> = BTreeMap::new();
        for m in talk["said"].as_array().into_iter().flatten() {
            let since = serde_json::from_value(m["since"].clone()).unwrap_or_default();
            let id = m["id"].as_str().unwrap_or_default().to_string();
            all.insert((since, id), (true, m.clone()));
        }
        for e in logged {
            let event::Body::Known(body) = &e.body else {
                continue;
            };
            let (is_person, out) = match body {
                Known::MsgSent(m) => (
                    true,
                    json!({ "id": e.id, "text": words_of(&m.text), "to": m.to, "since": e.ts }),
                ),
                Known::GoalSaid(said) => (
                    false,
                    json!({ "id": e.id, "by": e.actor.id, "text": said.text, "at": e.ts }),
                ),
                _ => continue,
            };
            all.entry((e.ts, e.id.clone())).or_insert((is_person, out));
        }
        let older = all.len() > TALK;
        let (mut said, mut answers) = (Vec::new(), Vec::new());
        for (is_person, out) in all.into_values().rev().take(TALK) {
            match is_person {
                true => said.push(out),
                false => answers.push(out),
            }
        }
        said.reverse();
        answers.reverse();
        talk["said"] = json!(said);
        talk["answers"] = json!(answers);
        talk["older"] = json!(older);
    }

    /// Whether the open question `ask` is the person's to answer, as the Inbox has it.
    fn waits_for_person(&self, ask: &str) -> bool {
        let ask = self.state.asks.get(ask);
        ask.is_some_and(|a| self.state.operators_open(a).is_some())
    }

    /// The questions `wanted` picks by id and task, none raised before `from` (an id, or "" for
    /// all), the newest first: those the state keeps, and
    /// from the decision book the answered ones it has let go. One taken back unanswered is left
    /// out.
    fn questions(
        &self,
        from: &str,
        wanted: impl Fn(&str, Option<&String>) -> bool,
    ) -> Vec<Question> {
        let mut found: BTreeMap<&String, Question> = BTreeMap::new();
        // An answer is written after its question, so its id is the later one: a report looks at
        // the days since, not at the whole book, whenever the board is built.
        let from = (Bound::Included(from), Bound::Unbounded);
        let book = self.book.get().into_iter();
        let entries = book.flat_map(|b| b.entries.range::<str, _>(from).map(|(_, e)| e));
        let mut orders: BTreeMap<&String, usize> = BTreeMap::new();
        for e in entries.filter(|e| e.kind != Kind::Note) {
            let Some(ask) = e.ask.as_ref().filter(|a| wanted(a, e.task.as_ref())) else {
                continue;
            };
            // The newest answer of a question stands.
            if orders.get(ask).is_some_and(|o| *o > e.order()) {
                continue;
            }
            orders.insert(ask, e.order());
            let by =
                (e.whose() == Whose::Agent && e.by.starts_with("agent:")).then(|| e.by.clone());
            found.insert(
                ask,
                Question {
                    ask: ask.clone(),
                    task: e.task.clone(),
                    by: e.asker.clone().unwrap_or_else(|| e.by.clone()),
                    question: e.question.clone().unwrap_or_default(),
                    answer: Some((e.words.clone(), e.at, by)),
                },
            );
        }
        for (id, a) in self.state.asks.range::<str, _>(from) {
            let ask = a.ask();
            if !wanted(id, ask.task.as_ref()) {
                continue;
            }
            let answer = match a {
                AskState::Answered(a) => Some((a.answer.clone(), a.at, a.by.clone())),
                AskState::Withdrawn(w) => match &w.answer {
                    Some(answer) => Some((answer.clone(), w.at, None)),
                    None => continue,
                },
                _ => None,
            };
            let q = Question {
                ask: id.clone(),
                task: ask.task.clone(),
                by: ask.by.clone(),
                question: ask.question.clone(),
                answer,
            };
            found.insert(id, q);
        }
        // Ids are ULIDs: by time.
        found.into_values().rev().collect()
    }

    /// The card the report of `work` speaks of. Two ties and no others: the report names the
    /// card's id, or else the card is of a task linked to this work and was raised after it and no
    /// later than the report, the newest of them to the person.
    pub(super) fn report_card(&self, id: &str, work: &GivenWork) -> Option<Value> {
        let GivenPhase::Answered { words, at, .. } = &work.phase else {
            return None;
        };
        let named: BTreeSet<&str> = words
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.len() == 26)
            .collect();
        let tasks: BTreeSet<&String> = work.agents.values().flat_map(|l| &l.tasks).collect();
        if named.is_empty() && tasks.is_empty() {
            return None;
        }
        let from = named.iter().copied().fold(id, Ord::min);
        let is_between = |ask: &str| ask > id && State::ulid_ts(ask) <= *at;
        let found = self.questions(from, |ask, task| {
            named.contains(ask) || (task.is_some_and(|t| tasks.contains(t)) && is_between(ask))
        });
        let for_person = |q: &&Question| match &q.answer {
            Some((_, _, by)) => by.is_none(),
            None => self.waits_for_person(&q.ask),
        };
        let is_named = |q: &&Question| named.contains(q.ask.as_str());
        let q = (found.iter().filter(is_named).find(for_person)).or_else(|| {
            let of_task = |q: &&Question| q.task.as_ref().is_some_and(|t| tasks.contains(t));
            found
                .iter()
                .filter(of_task)
                .filter(|q| is_between(&q.ask))
                .find(for_person)
        })?;
        let mut card = json!({ "id": q.ask, "question": q.question });
        match &q.answer {
            Some((words, at, _)) => {
                card["answer"] = json!(words);
                card["at"] = json!(at);
            }
            None => card["open"] = json!(true),
        }
        Some(card)
    }
}

#[cfg(test)]
mod tests;
