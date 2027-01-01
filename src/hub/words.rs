//! Whether words quoted as the person's are theirs: what a goal ended by the coordinator rests
//! on (#3306). The same rule as for a goal's words from a Start new text: they stand in what the
//! person wrote, spacing aside.

use super::*;
use crate::event::{BOARD_ACTOR, GoalOutcome, Speaker};
use crate::state::{GoalPhase, OPERATOR, PhaseEvent};

/// The newest records of the person's that a quote is looked for in.
const LOOKED: usize = 2000;

/// Line breaks and runs of spaces are not words.
fn spaced(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn stands_in(said: &str, words: &str) -> bool {
    spaced(said).contains(&spaced(words))
}

/// What of a line of a pane is the person's own: not a text they pasted, which may be an
/// agent's, and no tell of the fleet's.
fn own_lines(said: &str) -> String {
    let mut own = String::new();
    let mut rest = said;
    while let Some(at) = rest.find("<pasted_content") {
        own.push_str(&rest[..at]);
        let after = &rest[at..];
        let end = after
            .find("</pasted_content")
            .and_then(|i| after[i..].find('>').map(|j| i + j + 1));
        // A paste cut before its end is a paste to the end.
        rest = end.map_or("", |i| &after[i..]);
        // A paste splits what stands around it: no quote runs across it.
        own.push('\u{1}');
    }
    own.push_str(rest);
    own.lines()
        .map(|l| match l.trim_start().starts_with("[fleet ") {
            true => "\u{1}",
            false => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The person's words in one record of the log; `None` for everything an agent or the hub wrote.
/// `pane`: the agent whose pane counts.
fn persons_words(e: &event::Event, text: Option<&str>, pane: &str) -> Option<String> {
    let person =
        e.actor.kind == ActorKind::Human && (e.actor.id == BOARD_ACTOR || e.actor.id == OPERATOR);
    let event::Body::Known(body) = &e.body else {
        return None;
    };
    match body {
        Known::AskAnswered(d) if person => Some(d.answer.clone()),
        // A text of Start new, and one written under a task or a report, whose last line is the
        // hub's and may name a title an agent wrote. The board's other tells are the hub's words.
        Known::MsgSent(m) if person => {
            let words = say::words_of(&m.text);
            (words.len() < m.text.len() || m.kind == BOARD_TASK).then(|| words.to_string())
        }
        Known::SaidKept(s) if s.speaker == Speaker::Person && e.actor.id == pane => {
            text.map(own_lines)
        }
        _ => None,
    }
}

impl Hub {
    /// A goal an agent ends: the coordinator alone, on words the person wrote. A proposed goal
    /// may be dropped without any, as before.
    pub(super) fn refuses_close(&self, e: &event::Envelope<Known>) -> Result<(), Reject> {
        let Known::GoalClosed(d) = &e.body else {
            return Ok(());
        };
        if e.actor.kind != ActorKind::Agent {
            return Ok(());
        }
        let by = e.actor.id.as_str();
        if !self.state.is_root(by) {
            return Err(Reject::Forbidden(
                "only the coordinator ends a goal, on the person's quoted words; its lead asks \
                 the person with `agent-fleet goal close`"
                    .into(),
            ));
        }
        let goal = &d.goal;
        let Some(g) = self.state.goals.get(goal) else {
            return Err(Reject::Conflict(format!("no goal {goal}")));
        };
        let words = d.why.as_deref().filter(|w| !w.trim().is_empty());
        let proposed = *g.phase() == GoalPhase::Proposed;
        if proposed && d.outcome == GoalOutcome::Dropped && e.re.is_none() && words.is_none() {
            return Ok(());
        }
        let Some(words) = words else {
            return Err(Reject::Conflict(format!(
                "{goal} ends on the person's words alone: `agent-fleet goal end {goal} --said`"
            )));
        };
        let close = PhaseEvent::Close {
            re: e.re.as_deref(),
            outcome: d.outcome,
            id: &e.id,
            at: e.ts,
            quoted: true,
        };
        let by_root = self.state.goal_root(by);
        if g.phase().next(&close, by_root).is_none() {
            return Err(Reject::Conflict(format!(
                "{goal} is not open: nothing to end"
            )));
        }
        let records = self
            .store
            .persons_records(by, LOOKED)
            .map_err(|err| Reject::Internal(format!("{err:#}")))?;
        let found = records.iter().any(|(r, text)| {
            persons_words(r, text.as_deref(), by).is_some_and(|said| stands_in(&said, words))
        });
        match found {
            true => Ok(()),
            false => Err(Reject::Conflict(format!(
                "these words are nowhere the person wrote them, so {goal} stays as it is. Looked \
                 in: the lines they typed in your pane (not what they pasted), their texts from \
                 the board and their answers on cards, the newest {LOOKED} of these records. \
                 Quote them as written."
            ))),
        }
    }
}

#[cfg(test)]
mod tests;
