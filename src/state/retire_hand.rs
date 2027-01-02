//! Whether an agent may retire another by hand (#2674): the maintainer's order is that none is,
//! without their yes. The `retire` command asks here, and the hub will.

use super::*;

/// The option `ask retire` offers that lets the retire through.
pub(crate) const YES: &str = "yes";

/// The question `ask retire` writes about `agent`. It is the card's mark: an agent that writes
/// the same with a plain `ask` has asked the person the very same thing.
pub(crate) fn retire_question(agent: &str, standing_lead: bool) -> String {
    let lead = if standing_lead {
        ", a standing lead"
    } else {
        ""
    };
    format!("Retire {agent}{lead}?")
}

/// Whether `ask` is the card to retire `agent`; `lead`: it is a standing lead now, so only the
/// card that says so will do.
fn asks_to_retire(ask: &Ask, agent: &str, lead: bool) -> bool {
    ask.options == [YES, "no"]
        && (ask.question == retire_question(agent, true)
            || !lead && ask.question == retire_question(agent, false))
}

impl State {
    /// Whether `agent` is a standing lead: one a handoff replaced is not, the role moved on.
    pub(crate) fn standing_lead(&self, agent: &str) -> bool {
        use crate::event::Level::{DomainLead, RootCoordinator};
        self.superseded(agent).is_none()
            && matches!(
                self.roles.get(agent).map(|r| r.level),
                Some(DomainLead | RootCoordinator)
            )
    }

    /// Whether `card` is a card to retire `agent`, in either form and any state.
    pub(crate) fn is_retire_card(&self, card: &str, agent: &str) -> bool {
        self.asks
            .get(card)
            .is_some_and(|a| asks_to_retire(a.ask(), agent, false))
    }

    /// The open card to retire `agent` that would still do, if there is one.
    pub fn open_retire_card(&self, agent: &str) -> Option<&str> {
        let lead = self.standing_lead(agent);
        self.asks
            .iter()
            .find(|(id, a)| {
                !matches!(a, AskState::Answered(_) | AskState::Withdrawn(_))
                    && asks_to_retire(a.ask(), agent, lead)
                    && !self.predates_this_life(id, agent)
            })
            .map(|(id, _)| id.as_str())
    }

    /// Ids are ULIDs: a card from before this life sorts before the `agent.up` that began it.
    fn predates_this_life(&self, card: &str, agent: &str) -> bool {
        self.agents
            .get(agent)
            .is_some_and(|a| card <= a.life.as_str())
    }

    /// What a lead is told closes this agent (#2674): the cleanup, where it will come for it and
    /// with what is still owed; else the card. Never a bare `retire`, which would be refused.
    /// `on` is its repository's `auto_retire`, `None` where the caller cannot read it.
    pub fn how_it_closes(&self, agent: &str, on: Option<bool>) -> String {
        let name = crate::agent_id::short(agent);
        let card = format!("by hand, the person's yes: agent-fleet ask retire {name} '<why>'");
        let owes = |t: &Task| t.owner() == Some(agent) && !t.state().is_terminal();
        // First: no setting and no start by hand makes its end a person's question (#1390). With
        // nobody up to take the work over its host only waits, so that is no end.
        if let Some(by) = self.superseded(agent)
            && (self.heir(agent).is_some() || self.name_due(agent).is_some())
            && !self.tasks.values().any(owes)
        {
            let by = crate::agent_id::short(by);
            return format!("{by} replaced it; its host closes it once nothing keeps it");
        }
        if on == Some(false) || !self.spawn_of(agent).is_some_and(|sp| !sp.adopted) {
            return format!("the cleanup does not take it; {card}");
        }
        let mut owed = self.tasks.iter().filter(|(_, t)| owes(t));
        let had = self
            .tasks
            .values()
            .any(|t| t.owner_or_finisher() == Some(agent));
        let next = owed.next();
        let done = match next {
            Some((id, _)) => match owed.count() {
                0 => format!("still owed: {id}"),
                n => format!("still owed: {id} and {n} more"),
            },
            None if had => "task done".into(),
            None => return format!("it has no task: give it one, or close it {card}"),
        };
        // Its PR, an unread word or a kept program hold it too: no promise of when.
        let text = format!("{done}; the cleanup takes it once nothing keeps it");
        match on {
            Some(_) => text,
            None => format!("{text} (where auto_retire is off for its repository, {card})"),
        }
    }

    /// Whether `card` lets an agent retire `agent`: the card `ask retire` raised about it, since
    /// its present life began, answered `yes` by a press, and not used yet. `Err` says which.
    pub fn card_to_retire(&self, card: &str, agent: &str) -> Result<(), String> {
        let ask = self
            .asks
            .get(card)
            .ok_or(format!("there is no card {card}"))?;
        if !asks_to_retire(ask.ask(), agent, self.standing_lead(agent)) {
            return Err(format!("card {card} is not about retiring {agent}"));
        }
        match ask {
            // `by` is the agent that answered; a press has none.
            AskState::Answered(a) if a.by.is_none() && a.answer == YES => {}
            AskState::Answered(a) => {
                return Err(format!("card {card} is answered {:?}, not {YES}", a.answer));
            }
            AskState::Withdrawn(_) => return Err(format!("card {card} is withdrawn")),
            _ => return Err(format!("card {card} is not answered yet")),
        }
        if self.predates_this_life(card, agent) {
            return Err(format!(
                "card {card} is older than {agent}'s present life: ask again"
            ));
        }
        let used = self
            .retires
            .iter()
            .find(|(_, r)| r.card.as_deref() == Some(card) && (r.open() || r.removed()));
        match used {
            Some((id, _)) => Err(format!("card {card} is used by the retire {id}")),
            None => Ok(()),
        }
    }

    /// Whether `by` is the chat of a `setup` test retiring the agent started for that test.
    pub fn retires_setup_probe(&self, by: &str, agent: &str) -> bool {
        self.given_work.iter().any(|(task, work)| {
            work.is_setup_test()
                && work.chat.as_deref() == Some(by)
                && self.started_for(task, agent)
        })
    }

    /// Whether `agent` was started for the given work `task` and does nothing else.
    pub(crate) fn started_for(&self, task: &str, agent: &str) -> bool {
        let Some(work) = self.given_work.get(task) else {
            return false;
        };
        let coordinator = self.coordinator();
        let asked = self.spawns.values().any(|s| {
            s.request.agent == agent
                && s.since >= work.since
                && s.request.replaces.is_none()
                && s.request.issue.is_none()
                && (Some(s.by.as_str()) == coordinator || work.agents.contains_key(&s.by))
        });
        let elsewhere = self
            .given_work
            .iter()
            .any(|(id, w)| id != task && w.agents.contains_key(agent));
        work.agents.get(agent).is_some_and(|l| l.is_new && !l.ended) && asked && !elsewhere
    }

    /// The agent, up or away, that was spawned into the tree at `path` on `host`.
    pub fn agent_in_tree(&self, host: &str, path: &str) -> Option<&str> {
        self.spawns
            .values()
            .filter(|s| s.request.host == host)
            .find(|s| {
                let agent = &s.request.agent;
                s.result().and_then(|r| r.worktree.as_deref()) == Some(path)
                    && (self.agents.contains_key(agent) || self.agents.away_since(agent).is_some())
            })
            .map(|s| s.request.agent.as_str())
    }
}

#[cfg(test)]
mod tests {
    /// #2674: what closes an agent, by what the cleanup will do with it; never a bare `retire`.
    #[test]
    fn what_closes_an_agent_is_never_a_bare_retire() {
        use crate::event::TaskState::{Completed, Working};
        const A: &str = "agent:h/s/a";
        let mut s = crate::state::State::default();
        let says = |s: &crate::state::State, on, want: &str| {
            let got = s.how_it_closes(A, on);
            assert!(got.contains(want), "{got}");
            assert!(!got.contains("agent-fleet retire"), "{got}");
        };
        says(&s, Some(true), "agent-fleet ask retire a");
        let req = serde_json::from_value(serde_json::json!({
            "agent": A, "name": "a", "host": "h", "session": "s", "profile": "p",
            "repo": "o/r", "branch": "b", "brief": "x", "why": "t"
        }))
        .unwrap();
        let sp = crate::state::Spawn::requested(req, A.into(), "p".into(), chrono::Utc::now());
        s.spawns.insert("sp".into(), sp);
        says(&s, Some(true), "it has no task");
        let at = chrono::Utc::now();
        let owned = |state| crate::state::task_for_test("p", "t", state, Some(A.into()), at);
        s.tasks.insert("task:p/t".into(), owned(Working));
        says(&s, Some(true), "still owed: task:p/t;");
        s.tasks.insert("task:p/u".into(), owned(Working));
        says(&s, Some(true), "still owed: task:p/t and 1 more;");
        s.tasks.remove("task:p/u");
        s.tasks.insert("task:p/t".into(), owned(Completed));
        says(
            &s,
            Some(true),
            "task done; the cleanup takes it once nothing keeps it",
        );
        says(&s, None, "where auto_retire is off");
        says(&s, Some(false), "the cleanup does not take it");
        s.tasks.clear();
        s.spawns.get_mut("sp").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/a-2".into(),
            old_closed: false,
            name: Default::default(),
        };
        let up = serde_json::json!({"host": "h", "state": "idle", "since": at});
        let up = serde_json::from_value(up).unwrap();
        s.agents.insert("agent:h/s/a-2".into(), up);
        // #1390: whatever its repository says, and whoever started it: no card.
        for (on, adopted) in [
            (Some(true), false),
            (Some(false), false),
            (None, false),
            (Some(false), true),
        ] {
            s.spawns.get_mut("sp").unwrap().adopted = adopted;
            let got = s.how_it_closes(A, on);
            assert!(got.contains("a-2 replaced it"), "{on:?} {adopted}: {got}");
            assert!(!got.contains("ask retire"), "{on:?} {adopted}: {got}");
        }
    }

    /// #1390: with the successor gone too its host only waits, so the way out is said again.
    #[test]
    fn a_replaced_agent_whose_successor_is_down_is_told_how_it_is_closed() {
        let req = serde_json::from_value(serde_json::json!({
            "agent": AGENT, "name": "a", "host": "h", "session": "s", "profile": "p",
            "repo": "o/r", "branch": "b", "brief": "x", "why": "t"
        }))
        .unwrap();
        let mut sp = Spawn::requested(req, LEAD.into(), "p".into(), Utc::now());
        sp.handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/a-2".into(),
            old_closed: false,
            name: Default::default(),
        };
        let mut s = State::default();
        s.spawns.insert("sp".into(), sp);
        let got = s.how_it_closes(AGENT, Some(false));
        assert!(got.contains("agent-fleet ask retire a"), "{got}");
        // Up, and still to take the name: the host closes it once that is done.
        let up = serde_json::json!({"host": "h", "state": "idle", "since": Utc::now()});
        let up = serde_json::from_value(up).unwrap();
        s.agents.insert("agent:h/s/a-2".into(), up);
        let sp = s.spawns.get_mut("sp").unwrap();
        if let crate::handoff::Handoff::Replaced { name, .. } = &mut sp.handoff {
            *name = crate::handoff::NameMove::Due;
        }
        let got = s.how_it_closes(AGENT, Some(false));
        assert!(got.contains("its host closes it"), "{got}");
    }

    use super::*;
    use crate::event::{Actor, ActorKind, Envelope};
    use crate::event::{AgentUp, AskAnswered, AskRaised, Known, RetireRequested};

    const AGENT: &str = "agent:h/s/a";
    const LEAD: &str = "agent:h/s/lead";

    fn ev(id: &str, kind: ActorKind, by: &str, body: Known, re: Option<&str>) -> Event {
        let actor = Actor {
            kind,
            id: by.into(),
        };
        let mut e = Envelope::new(actor, "p", body).into_event();
        e.id = id.into();
        e.re = re.map(Into::into);
        e
    }

    fn up(id: &str) -> Event {
        let body = serde_json::json!({"agent": AGENT, "host": "h", "state": "idle"});
        let up: AgentUp = serde_json::from_value(body).unwrap();
        ev(id, ActorKind::Host, "host:h", Known::AgentUp(up), None)
    }

    fn card(id: &str, about: &str) -> Event {
        let body = serde_json::json!({
            "question": retire_question(about, false), "options": ["yes", "no"]
        });
        let ask: AskRaised = serde_json::from_value(body).unwrap();
        ev(id, ActorKind::Agent, LEAD, Known::AskRaised(ask), None)
    }

    fn answer(id: &str, card: &str, words: &str, agent: bool) -> Event {
        let body = Known::AskAnswered(AskAnswered {
            said: None,
            rule: None,
            why: None,
            answer: words.into(),
            approve: false,
            approves: None,
            msg: format!("{id}m"),
            avoidable: None,
        });
        let (kind, by) = match agent {
            true => (ActorKind::Agent, "agent:h/s/root"),
            false => (ActorKind::Human, "human:board"),
        };
        ev(id, kind, by, body, Some(card))
    }

    #[test]
    fn a_card_lets_one_retire_through_and_each_condition_alone_refuses() {
        let good = vec![
            up("01"),
            card("02", AGENT),
            answer("03", "02", "yes", false),
        ];
        let why = |log: &[Event]| State::fold(log).card_to_retire("02", AGENT).unwrap_err();
        assert_eq!(State::fold(&good).card_to_retire("02", AGENT), Ok(()));
        assert!(why(&good[..1]).contains("no card"));
        assert!(why(&good[..2]).contains("not answered yet"));
        let other = [up("01"), card("02", LEAD), good[2].clone()];
        assert!(why(&other).contains("not about retiring"));
        for words in ["no", "yes, but later", "Yes"] {
            let said = [
                up("01"),
                card("02", AGENT),
                answer("03", "02", words, false),
            ];
            assert!(why(&said).contains("not yes"), "{words}");
        }
        let chat = [up("01"), card("02", AGENT), answer("03", "02", "yes", true)];
        assert!(State::fold(&chat).card_to_retire("02", AGENT).is_err());
        // The agent came up anew after the card was raised.
        let newer = [card("02", AGENT), good[2].clone(), up("04")];
        assert!(why(&newer).contains("older than"));
    }

    #[test]
    fn a_standing_lead_takes_the_card_that_says_so() {
        let role = serde_json::json!({"agent": AGENT, "level": "domain-lead"});
        let role = Known::AgentRole(serde_json::from_value(role).unwrap());
        let plain = |id: &str, lead: bool| {
            let body = serde_json::json!({
                "question": retire_question(AGENT, lead), "options": ["yes", "no"]
            });
            let ask: AskRaised = serde_json::from_value(body).unwrap();
            ev(id, ActorKind::Agent, LEAD, Known::AskRaised(ask), None)
        };
        let log = [
            up("01"),
            ev("011", ActorKind::Agent, LEAD, role, None),
            plain("02", false),
            answer("03", "02", "yes", false),
            plain("04", true),
        ];
        let s = State::fold(&log);
        assert!(s.card_to_retire("02", AGENT).is_err());
        assert_eq!(s.open_retire_card(AGENT), Some("04"));
    }

    #[test]
    fn a_card_serves_again_only_while_no_retire_with_it_stands() {
        let request = Known::RetireRequested(RetireRequested {
            agent: AGENT.into(),
            host: "h".into(),
            decide: None,
            rule: None,
            replace_lead: None,
        });
        let asked = ev("04", ActorKind::Agent, LEAD, request, Some("02"));
        let mut log = vec![
            up("01"),
            card("02", AGENT),
            answer("03", "02", "yes", false),
        ];
        log.push(asked);
        let s = State::fold(&log);
        assert_eq!(s.retires["04"].card.as_deref(), Some("02"));
        assert!(s.card_to_retire("02", AGENT).unwrap_err().contains("used"));
        let answered = |outcome| {
            let mut s = s.clone();
            let r = s.retires.remove("04").unwrap();
            let mut r = r.answered(outcome);
            r.card = Some("02".into());
            s.retires.insert("04".into(), r);
            s.card_to_retire("02", AGENT).is_ok()
        };
        use crate::event::RetireOutcome::*;
        assert!(answered(Refused) && answered(Kept) && answered(Expired));
        assert!(!answered(Retired) && !answered(Stashed) && !answered(Gone));
    }
}
