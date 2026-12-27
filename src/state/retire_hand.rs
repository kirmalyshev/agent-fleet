//! Whether an agent may retire another by hand (#2674): the maintainer's order is that none is,
//! without their yes. The `retire` command asks here, and the hub will.

use super::*;

/// What `ask retire` writes as a card's cause, before the agent's id.
pub(crate) const RETIRE_CARD: &str = "retire:";
/// The option `ask retire` offers that lets the retire through.
pub(crate) const YES: &str = "yes";

impl State {
    /// Whether `card` lets an agent retire `agent`: the card `ask retire` raised about it, since
    /// its present life began, answered `yes` by a press, and not used yet. `Err` says which.
    pub fn card_to_retire(&self, card: &str, agent: &str) -> Result<(), String> {
        let ask = self
            .asks
            .get(card)
            .ok_or(format!("there is no card {card}"))?;
        if ask.ask().cause.as_deref() != Some(&format!("{RETIRE_CARD}{agent}")) {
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
        // Ids are ULIDs: a card from before this life sorts before the `agent.up` that began it.
        if self.agents.get(agent).is_some_and(|a| *card <= *a.life) {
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
            "question": "Retire?", "options": ["yes", "no"], "cause": format!("retire:{about}")
        });
        let ask: AskRaised = serde_json::from_value(body).unwrap();
        ev(id, ActorKind::Agent, LEAD, Known::AskRaised(ask), None)
    }

    fn answer(id: &str, card: &str, words: &str, agent: bool) -> Event {
        let body = Known::AskAnswered(AskAnswered {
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
