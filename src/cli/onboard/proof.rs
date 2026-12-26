//! The last test of `setup` (#2151 1c): one small task, handed in as a chat's (#2192), done by an
//! agent in a worktree of its own and told to the person as one card. Here are its words and what
//! the fleet's state says of how far it is; nothing is read or written from here.

use crate::state::{AskState, GivenPhase, GivenWork, Outcome, State};

/// The task, in the words the person reads.
pub(super) const TASK: &str =
    "Read the project and say in one sentence what it is. Change nothing.";

/// What the chat id of a test starts with: by it the test is told from work of a person.
const CHAT: &str = "setuptest";

/// The chat id of one try, from a new ULID: its end, as its start is the time.
pub(super) fn chat_id(new: &str) -> String {
    let end = &new[new.len().saturating_sub(8)..];
    format!("{CHAT}{}", end.to_ascii_lowercase())
}

/// What the coordinator is told beside [`TASK`]. In the tell, not in its role file: a machine's
/// own copy of that may be older than this program.
pub(super) fn note(repo: &str) -> String {
    format!(
        "This is setup's own test of the fleet on {repo}, not work of the person. In this order:\n\
         1. Start one agent for it in a worktree of its own, with `GO <this task's id>`. It reads, \
         changes nothing and answers you in one sentence of at most 200 characters. Leave it \
         running: setup retires it.\n\
         2. When it has answered, run `git -C <its worktree> status --porcelain`.\n\
         3. Raise one card: `agent-fleet ask setup-test \"Your fleet works. Did it get your \
         project right?\" --rule \"setup's test\" --why \"only you know what your project is\" \
         --option \"Yes, that is right\" --option \"Not quite, say what is wrong…\" --context \
         <three lines>`. The lines: `- This is setup's test. An agent read {repo}. It says: \
         \"<its sentence>\"`, `- Nothing was changed.` (leave it out if step 2 printed anything) \
         and `- You can also write a note, or your first real task.`\n\
         4. Report once, and the report is the card's id alone: `agent-fleet tell human:board DONE \
         <this task's id> \"<card id>\"`.\n\
         If you must ask the person something before you start the agent, ask as you always do."
    )
}

/// How far a test is.
#[derive(Debug, PartialEq)]
pub(super) enum Seen {
    /// The coordinator has not read the task.
    NotRead,
    /// Read, and no agent yet.
    NoAgent,
    /// No agent yet, as the coordinator asks the person something first.
    CoordinatorAsks,
    /// No agent yet, as its spawn waits: why.
    Queued(String),
    Started(String),
    /// The agent waits for a sign-in, a permission or an answer.
    AgentWaits(String),
    Answered(String),
    /// The card is there and the report names it: the test is passed.
    Card {
        agent: String,
        card: String,
    },
    /// It ended otherwise: the report's words, when there is one.
    Failed(Option<String>),
}

/// What `state` says of the test handed in as `task`.
pub(super) fn seen(state: &State, task: &str) -> Seen {
    let Some(work) = state.given_work.get(task) else {
        return Seen::NotRead;
    };
    // A report does not hide that the work failed.
    let without_report = GivenWork {
        phase: GivenPhase::Open,
        ..work.clone()
    };
    let failed = state.outcome_of(&without_report) == Outcome::Failed;
    let agent = work.agents.keys().next();
    if let GivenPhase::Answered { words, .. } = &work.phase {
        let card = words.trim();
        return match agent {
            Some(agent) if !failed && state.asks.contains_key(card) => Seen::Card {
                agent: agent.clone(),
                card: card.into(),
            },
            _ => Seen::Failed(Some(words.clone())),
        };
    }
    if failed {
        return Seen::Failed(None);
    }
    let Some(agent) = agent else {
        return before_an_agent(state, task, work);
    };
    // A question of it, or what its host read off the screen.
    let asks = state
        .asks
        .values()
        .any(|a| a.open().is_some_and(|a| &a.by == agent));
    let blocked = state
        .agents
        .get(agent)
        .is_some_and(|a| a.state == crate::event::AgentState::Blocked);
    let told = state
        .reports
        .get(agent)
        .is_some_and(|r| r.since >= work.since);
    match () {
        _ if asks || blocked || state.episodes.contains_key(agent) => {
            Seen::AgentWaits(agent.clone())
        }
        _ if told => Seen::Answered(agent.clone()),
        _ => Seen::Started(agent.clone()),
    }
}

fn before_an_agent(state: &State, task: &str, work: &GivenWork) -> Seen {
    if state.mail.get(task).is_some_and(|m| m.queued()) {
        return Seen::NotRead;
    }
    let coordinator = state.coordinator();
    // Ids are ULIDs, so a later one sorts after the task's.
    let asks = state.asks.iter().any(|(id, a)| {
        matches!(a, AskState::Open(a) if Some(a.by.as_str()) == coordinator && id.as_str() > task)
    });
    if asks {
        return Seen::CoordinatorAsks;
    }
    let queued = state
        .queued
        .values()
        .find(|q| q.phase.open() && Some(q.by.as_str()) == coordinator && q.since >= work.since);
    match queued {
        Some(q) => Seen::Queued(q.request.reason.clone()),
        None => Seen::NoAgent,
    }
}

impl Seen {
    /// The lines `setup` has said once a test is this far.
    pub(super) fn passed(&self) -> &'static [&'static str] {
        const LINES: [&str; 3] = [
            "The coordinator started an agent for it",
            "The agent answered",
            "The answer is in your Inbox",
        ];
        let n = match self {
            Seen::Started(_) | Seen::AgentWaits(_) => 1,
            Seen::Answered(_) => 2,
            Seen::Card { .. } => 3,
            _ => 0,
        };
        &LINES[..n]
    }

    /// Why there is no card, when the wait is over. None once it is there.
    pub(super) fn why_not(&self) -> Option<String> {
        Some(match self {
            Seen::Card { .. } => return None,
            Seen::NotRead => "the coordinator has not read it".into(),
            Seen::NoAgent => "the coordinator has started no agent for it".into(),
            Seen::CoordinatorAsks => {
                "the coordinator asks you something first; answer it on the board, then run \
                 `agent-fleet setup --test`"
                    .into()
            }
            Seen::Queued(why) => format!("the agent waits to be started: {why}"),
            Seen::Started(_) => "the agent has not answered".into(),
            Seen::AgentWaits(agent) => {
                format!("the agent {agent} waits for a sign-in or an answer")
            }
            Seen::Answered(_) => "the agent answered, and there is no card yet".into(),
            Seen::Failed(Some(words)) => {
                format!("the coordinator reported: {}", crate::ui::visible(words))
            }
            Seen::Failed(None) => "the agent's task failed".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known};
    use serde_json::json;

    const ROOT: &str = "agent:h/s/root";
    const A: &str = "agent:h/s/a";
    const CHAT_ACTOR: &str = "agent:h/chat/setuptestab12cd34";

    fn apply(s: &mut State, by: &str, kind: &str, data: serde_json::Value) -> String {
        let body: Known = serde_json::from_value(json!({ "type": kind, "data": data })).unwrap();
        let actor = Actor {
            kind: match by {
                "human:board" => ActorKind::Human,
                _ => ActorKind::Agent,
            },
            id: by.into(),
        };
        let e = Envelope::new(actor, "p", body).into_event();
        s.apply(&e);
        e.id
    }

    fn tell(s: &mut State, by: &str, to: &str, kind: &str, reference: &str, text: &str) -> String {
        let data = json!({"to": to, "kind": kind, "ref": reference, "text": text});
        apply(s, by, "msg.sent", data)
    }

    /// The coordinator reads the tell `task`.
    fn read(s: &mut State, task: &str) {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: ROOT.into(),
        };
        let body = Known::MsgRead(crate::event::MsgRead {});
        let mut e = Envelope::new(actor, "p", body);
        e.re = Some(task.into());
        s.apply(&e.into_event());
    }

    fn handed_in() -> (State, String) {
        let mut s = State::default();
        let role = json!({"agent": ROOT, "level": "root-coordinator"});
        apply(&mut s, ROOT, "agent.role", role);
        apply(
            &mut s,
            ROOT,
            "agent.up",
            json!({"agent": ROOT, "host": "h", "state": "idle"}),
        );
        let reference = "chat:setuptestab12cd34";
        let task = tell(&mut s, CHAT_ACTOR, "coordinator", "TASK", reference, TASK);
        (s, task)
    }

    fn card(s: &mut State, by: &str) -> String {
        apply(
            s,
            by,
            "ask.raised",
            json!({"question": "Your fleet works. Right?"}),
        )
    }

    fn started(s: &mut State, task: &str) {
        apply(
            s,
            ROOT,
            "agent.up",
            json!({"agent": A, "host": "h", "state": "working"}),
        );
        tell(s, ROOT, A, "GO", task, "read it");
    }

    #[test]
    fn a_test_goes_from_unread_to_the_card() {
        let (mut s, task) = handed_in();
        assert_eq!(seen(&s, &task), Seen::NotRead);
        read(&mut s, &task);
        assert_eq!(seen(&s, &task), Seen::NoAgent);
        started(&mut s, &task);
        assert_eq!(seen(&s, &task), Seen::Started(A.into()));
        tell(&mut s, A, ROOT, "DONE", "o/r", "A recipe app.");
        assert_eq!(seen(&s, &task), Seen::Answered(A.into()));
        let card = card(&mut s, ROOT);
        assert_eq!(
            seen(&s, &task),
            Seen::Answered(A.into()),
            "not reported yet"
        );
        tell(&mut s, ROOT, "human:board", "DONE", &task, &card);
        let end = seen(&s, &task);
        assert_eq!(
            end,
            Seen::Card {
                agent: A.into(),
                card
            }
        );
        assert_eq!(end.passed().len(), 3);
        assert_eq!(end.why_not(), None);
    }

    /// A report that names no card is not a pass, and its words are said.
    #[test]
    fn a_report_without_a_card_is_a_failure() {
        let (mut s, task) = handed_in();
        started(&mut s, &task);
        tell(
            &mut s,
            ROOT,
            "human:board",
            "DONE",
            &task,
            "I could not do it",
        );
        let end = seen(&s, &task);
        assert_eq!(end, Seen::Failed(Some("I could not do it".into())));
        assert!(end.why_not().unwrap().ends_with("I could not do it"));
    }

    #[test]
    fn a_coordinator_that_asks_first_is_an_end_of_its_own() {
        let (mut s, task) = handed_in();
        read(&mut s, &task);
        card(&mut s, ROOT);
        assert_eq!(seen(&s, &task), Seen::CoordinatorAsks);
    }

    #[test]
    fn an_agent_that_asks_is_waited_for() {
        let (mut s, task) = handed_in();
        started(&mut s, &task);
        card(&mut s, A);
        assert_eq!(seen(&s, &task), Seen::AgentWaits(A.into()));
    }

    #[test]
    fn each_try_has_a_chat_id_of_its_own_and_the_note_names_the_repository() {
        assert_eq!(chat_id("01JZZZZZZZZZZZZZZZAB12CD34"), "setuptestab12cd34");
        let note = note("o/r");
        assert!(note.contains("An agent read o/r."), "{note}");
        assert!(note.contains("the card's id alone"), "{note}");
    }
}
