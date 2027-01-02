//! Whether words quoted as the person's are theirs: what a goal ended by the coordinator rests
//! on (#3306). The same rule as for a goal's words from a Start new text: they stand in what the
//! person wrote, spacing aside.

use super::*;
use crate::event::{BOARD_ACTOR, GoalOutcome, Speaker, WorkflowMode};
use crate::state::{Asked, GoalPhase, OPERATOR, PhaseEvent};

/// The newest records of the person's that a quote is looked for in, and how old one may be.
const LOOKED: usize = 2000;
const DAYS: i64 = 7;
/// A quote of fewer words than the first is no order. Of fewer than the second it stands in too
/// much to prove anything, and counts only as the whole of a record.
const LEAST: usize = 2;
const FEW: usize = 3;
/// How a tell typed into a pane starts, now and before.
const TELLS: [&str; 2] = ["[fleet ", "[agent-fleet "];
/// Stands where a paste or a tell was cut out: no quote runs across it.
const CUT: &str = "\n\u{1}\n";

/// How far back what an agent wrote is looked at: a quoted line may be [`DAYS`] old, and the
/// text it was copied from is older than the line.
const AGENTS_DAYS: i64 = 14;
/// What is not looked at: what hosts report over and over, none of it a text to copy.
const NOT_TEXT: [&str; 12] = [
    "agent.seen",
    "agent.state",
    "host.health",
    "agent.usage",
    "agent.signal",
    "agent.quota",
    "msg.delivered",
    "msg.read",
    "worktree.state",
    "worktree.procs",
    "tokens.used",
    "said.kept", // The replies are read with their texts.
];

/// Line breaks and runs of spaces are not words.
fn spaced(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn stands_in(said: &str, words: &str) -> bool {
    spaced(said).contains(&spaced(words))
}

/// Whether the word ends its sentence.
fn ends(word: &str) -> bool {
    word.trim_end_matches(['"', '\'', ')', ']', '»', '”'])
        .ends_with(['.', '!', '?', '…'])
}

/// `word` without the mark that ends it. A question mark stays: without it a question reads as
/// an order.
fn bare(word: &str) -> &str {
    word.trim_end_matches(['.', '!', '…'])
}

/// Whether `words` are all of `said`.
fn is_all_of(said: &str, words: &str) -> bool {
    let (said, words) = (spaced(said), spaced(words));
    said == words || bare(&said) == words
}

/// Whether `words` are whole sentences or lines of `said`, spacing aside: a piece of one may say
/// the opposite, as "close the goal" does out of "do not close the goal".
fn whole_in(said: &str, words: &str) -> bool {
    // Each word of `said`, and whether a sentence or a line ends with it.
    let said: Vec<(&str, bool)> = (said.lines())
        .flat_map(|line| {
            let mut of: Vec<(&str, bool)> = line.split_whitespace().map(|w| (w, ends(w))).collect();
            if let Some(last) = of.last_mut() {
                last.1 = true;
            }
            of
        })
        .collect();
    let words: Vec<&str> = words.split_whitespace().collect();
    let Some(last) = words.len().checked_sub(1) else {
        return false;
    };
    said.windows(words.len()).enumerate().any(|(at, run)| {
        (at == 0 || said[at - 1].1)
            && run[last].1
            && run.iter().zip(&words).enumerate().all(|(i, ((s, _), w))| {
                // The mark that ends the quote may be left out.
                s == w || i == last && bare(s) == *w
            })
    })
}

/// The sentences and lines of `words`, each as a quote of its own. Those of under [`FEW`]
/// words stand in too much to tell anything by; `words` themselves are the first.
fn sentences(words: &str) -> Vec<String> {
    let mut out = vec![words.to_string()];
    for line in words.lines() {
        let mut of: Vec<&str> = Vec::new();
        let all: Vec<&str> = line.split_whitespace().collect();
        for (i, word) in all.iter().enumerate() {
            of.push(word);
            if ends(word) || i + 1 == all.len() {
                if of.len() >= FEW && of.len() < words.split_whitespace().count() {
                    out.push(of.join(" "));
                }
                of.clear();
            }
        }
    }
    out
}

/// Whether a text anywhere in `value` has `words` as whole sentences or lines.
fn wrote(value: &serde_json::Value, words: &str) -> bool {
    match value {
        serde_json::Value::String(text) => whole_in(text, words),
        serde_json::Value::Array(all) => all.iter().any(|v| wrote(v, words)),
        serde_json::Value::Object(all) => all.values().any(|v| wrote(v, words)),
        _ => false,
    }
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
        own.push_str(CUT);
    }
    own.push_str(rest);
    without_tells(own)
}

/// `said` without the fleet's tells: from the first one to the end of the last `(ack <id>)` or
/// `(event <id>)`, and with none after it, to the end. Not to the first: a tell's text, an
/// agent's, may write one.
fn without_tells(said: String) -> String {
    let Some(at) = TELLS.iter().filter_map(|t| said.find(t)).min() else {
        return said;
    };
    let tells = &said[at..];
    let end = ["(ack ", "(event "]
        .iter()
        .filter_map(|m| tells.rfind(m))
        .max()
        .and_then(|i| tells[i..].find(')').map(|j| i + j + 1));
    format!("{}{CUT}{}", &said[..at], end.map_or("", |i| &tells[i..]))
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

/// What an answer on a card says in the person's own words: a pressed option is the asker's
/// wording, whole or by its label, and only the note typed behind it is theirs.
fn typed_answer(options: &[String], answer: &str) -> Option<String> {
    let pressed = |option: &String| {
        let label = option
            .split_once(" — ")
            .map_or(&**option, |(label, _)| label);
        [option.as_str(), label].into_iter().find_map(|o| {
            let rest = answer.trim().strip_prefix(o.trim())?;
            match rest.is_empty() {
                true => Some(""),
                false => rest.strip_prefix(" — "),
            }
        })
    };
    // The longest option that fits wins, so it leaves the shortest note.
    let note = options.iter().filter_map(pressed).min_by_key(|n| n.len());
    let typed = note.unwrap_or(answer);
    (!typed.is_empty()).then(|| typed.to_string())
}

impl Hub {
    /// [`persons_words`], with an answer on a card cut to what they typed: a pressed option is
    /// the asker's wording and proves nothing for another card or goal.
    fn persons_said(&self, r: &event::Event, text: Option<&str>, pane: &str) -> Option<String> {
        let said = persons_words(r, text, pane)?;
        if !matches!(r.body, event::Body::Known(Known::AskAnswered(_))) {
            return Some(said);
        }
        // An ask that cannot be read leaves no telling whose the wording is.
        let asked = self.store.event(r.re.as_deref()?).ok()??;
        let event::Body::Known(Known::AskRaised(ask)) = asked.body else {
            return None;
        };
        typed_answer(&ask.options, &said)
    }

    /// The fields whose checks are not built yet (#3306): read by every reader, and taken from
    /// no writer, so that no unchecked words get into the log.
    pub(super) fn refuses_unchecked(&self, e: &event::Envelope<Known>) -> Result<(), Reject> {
        let field = match &e.body {
            Known::AskAnswered(d) => d.said.as_ref().map(|_| "said"),
            Known::GoalAccepted(d) => d.said.as_ref().map(|_| "said"),
            Known::GoalResumed(d) => d.said.as_ref().map(|_| "said"),
            Known::GoalOrdered(d) => d.said.as_ref().map(|_| "said"),
            Known::ProjectOrdered(d) => d.said.as_ref().map(|_| "said"),
            Known::ProposalAccepted(d) => d.said.as_ref().map(|_| "said"),
            Known::DecisionStruck(d) => d.said.as_ref().map(|_| "said"),
            Known::AskRaised(d) => d.goal_yes.as_ref().map(|_| "goal_yes"),
            _ => None,
        };
        match field {
            Some(field) => Err(Reject::BadRequest(format!(
                "this hub does not take `{field}` on {} yet",
                e.body.type_name()
            ))),
            None => Ok(()),
        }
    }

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
        // Written since the goal was made and last reopened, and not long ago.
        let reopened = g.reopened.map_or(g.made, |at| at.max(g.made));
        self.quoted(
            by,
            goal,
            words,
            reopened,
            &format!("{goal} was made or reopened"),
            "its lead asks the person with a card (`agent-fleet goal close`), or quote the \
             sentence they wrote",
            |r, text| self.persons_said(r, text, by),
        )
    }

    /// The coordinator's answer to new words it proposed itself: on the person's words alone,
    /// written after the proposal (#3306). A refusal with none is the writer taking it back.
    pub(super) fn refuses_answer(&self, e: &event::Envelope<Known>) -> Result<(), Reject> {
        let (goal, words, refused) = match &e.body {
            Known::GoalChangeRefused(d) => (&d.goal, d.words.as_deref(), true),
            Known::GoalChangeAccepted(d) => (&d.goal, d.said.as_deref(), false),
            _ => return Ok(()),
        };
        if e.actor.kind != ActorKind::Agent {
            return Ok(());
        }
        let words = words.filter(|w| !w.trim().is_empty());
        let Some(words) = words else {
            return match refused {
                true => Ok(()),
                false => Err(Reject::Conflict(format!(
                    "new words of {goal} are accepted on the person's words alone"
                ))),
            };
        };
        let by = e.actor.id.as_str();
        if !self.state.is_root(by) {
            return Err(Reject::Forbidden(
                "only the coordinator answers new words on the person's quoted words; their \
                 writer takes them back with `agent-fleet goal return`"
                    .into(),
            ));
        }
        let waiting = self.state.goals.get(goal).map(|g| g.asked());
        let Some(Asked::Waiting(p)) = waiting else {
            return Err(Reject::Conflict(format!("no new words of {goal} wait")));
        };
        if e.re.as_deref() != Some(p.id.as_str()) {
            return Err(Reject::Conflict(format!(
                "other new words of {goal} wait now: read them"
            )));
        }
        if p.by != by {
            return Err(Reject::Forbidden(format!(
                "the new words of {goal} are {}'s, not yours: only the person answers them",
                p.by
            )));
        }
        let proposed = ulid::Ulid::from_string(&p.id)
            .ok()
            .and_then(|id| chrono::DateTime::from_timestamp_millis(id.timestamp_ms() as i64))
            .ok_or_else(|| Reject::Internal(format!("no date in the proposal's id {}", p.id)))?;
        // A line older than the proposal is one they dictated the new words in: all of them
        // stand in it.
        let mut dictated = vec![p.text.as_str()];
        dictated.extend(p.known.as_deref());
        // Not one from before the words that stand, which may have moved on since, or from
        // before their last no.
        let stands_since = (self.state.goals.get(goal))
            .and_then(|g| g.versions.last().map(|v| v.at).max(g.words_refused))
            .unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC);
        let theirs = |r: &event::Event, text: Option<&str>| {
            let said = self.persons_said(r, text, by)?;
            let dictates =
                !refused && r.ts > stands_since && dictated.iter().all(|new| whole_in(&said, new));
            (r.ts > proposed || dictates).then_some(said)
        };
        self.quoted(
            by,
            goal,
            words,
            chrono::DateTime::<chrono::Utc>::MIN_UTC,
            &format!("the new words of {goal} were proposed, or with those words in them"),
            "quote the sentence they wrote, or ask with a card",
            theirs,
        )
    }

    /// The coordinator's skip of a goal's questions (#3306): on words the person wrote since the
    /// goal was made, or beside the goal's own words, where "start without questions" mostly
    /// stands. Their own press needs none.
    pub(super) fn refuses_skip(&self, e: &event::Envelope<Known>) -> Result<(), Reject> {
        let Known::GoalWorkflow(d) = &e.body else {
            return Ok(());
        };
        if e.actor.kind != ActorKind::Agent || d.mode != WorkflowMode::None {
            return Ok(());
        }
        let goal = &d.goal;
        let (Some(g), Some(words)) = (self.state.goals.get(goal), d.words.as_deref()) else {
            return Ok(()); // The stages' table refuses both.
        };
        let by = e.actor.id.as_str();
        let from = [g.reopened, g.asked_first]
            .into_iter()
            .flatten()
            .fold(g.made, std::cmp::Ord::max);
        let theirs = |r: &event::Event, text: Option<&str>| {
            let said = self.persons_said(r, text, by)?;
            // Words from before a reopen, or before they asked for the questions, count for
            // nothing, wherever they stand.
            let beside = g.reopened.is_none()
                && g.asked_first.is_none()
                && (g.start.as_deref() == Some(r.id.as_str()) || whole_in(&said, &g.words.text));
            (r.ts > from || beside).then_some(said)
        };
        let instead = "quote the sentence they wrote";
        self.quoted(
            by,
            goal,
            words,
            chrono::DateTime::<chrono::Utc>::MIN_UTC,
            &format!("{goal} was made, or beside its own words"),
            instead,
            theirs,
        )
        .map_err(|why| match why {
            Reject::Conflict(why) => Reject::Conflict(format!(
                "{why} Or they press \"Start without questions\" on the goal's page, or you ask \
                 with a card that they answer in words: a pressed option is the asker's."
            )),
            other => other,
        })
    }

    /// Whether `words` are the person's: in what `theirs` gives of a record of theirs written
    /// after `from`, which `after` names.
    #[allow(clippy::too_many_arguments)]
    fn quoted(
        &self,
        by: &str,
        goal: &str,
        words: &str,
        from: chrono::DateTime<chrono::Utc>,
        after: &str,
        instead: &str,
        theirs: impl Fn(&event::Event, Option<&str>) -> Option<String>,
    ) -> Result<(), Reject> {
        let count = words.split_whitespace().count();
        if count < LEAST {
            return Err(Reject::Conflict(format!(
                "one word is no order, so {goal} stays as it is: {instead}"
            )));
        }
        let since = chrono::Utc::now() - chrono::Duration::days(DAYS);
        let records = self
            .store
            .persons_records(by, since, LOOKED)
            .map_err(|err| Reject::Internal(format!("{err:#}")))?;
        let short = count < FEW;
        // The records that say it, the newest first.
        let mut found = (records.iter()).filter(|(r, text)| {
            r.ts > since.max(from)
                && theirs(r, text.as_deref()).is_some_and(|said| match short {
                    true => is_all_of(&said, words),
                    false => whole_in(&said, words),
                })
        });
        let Some(newest) = found.next() else {
            return Err(Reject::Conflict(match short {
                true => format!(
                    "under {FEW} words prove too little inside a longer text, so {goal} stays as \
                     it is: so short a quote counts only as the whole of what they wrote at once \
                     (a line typed in your pane, a text from the board, an answer on a card) \
                     since {after}, in the last {DAYS} days. A question mark is part of it."
                ),
                false => format!(
                    "no whole sentence or line the person wrote says these words since {after}, \
                     in the last {DAYS} days, so it stays as it is. Looked in: the lines they \
                     typed in your pane (not what they pasted), their texts from the board and \
                     their answers on cards. Quote whole sentences or lines, as written; a \
                     question keeps its mark."
                ),
            }));
        };
        // The board and a card are theirs. A pane also takes what somebody pasted, so for a
        // quote found in pane lines alone, who wrote each sentence first is asked.
        let pane = |r: &event::Event| matches!(&r.body, event::Body::Known(Known::SaidKept(_)));
        if !std::iter::once(newest).chain(found).all(|(r, _)| pane(r)) {
            return Ok(());
        }
        let agents = chrono::Utc::now() - chrono::Duration::days(AGENTS_DAYS);
        for (at, sentence) in sentences(words).iter().enumerate() {
            // Of all they wrote, whatever its date against the goal: what they said before any
            // agent did, the agents quote.
            let first = (records.iter().rev()).find(|(r, text)| {
                r.ts > since
                    && (self.persons_said(r, text.as_deref(), by)).is_some_and(|said| {
                        match at == 0 && short {
                            true => is_all_of(&said, sentence),
                            false => whole_in(&said, sentence),
                        }
                    })
            });
            let Some((first, _)) = first else {
                continue; // The whole quote, over lines that are each their own.
            };
            if self.agent_wrote(sentence, agents, &first.id)? {
                return Err(Reject::Conflict(format!(
                    "an agent wrote \"{sentence}\" before any line of theirs said it, and a short \
                     text somebody pasted in your pane looks like one they typed, so {goal} stays \
                     as it is: ask with a card, or they press on the board"
                )));
            }
        }
        Ok(())
    }

    /// Whether what an agent or the fleet wrote since `since`, before the record `before`, has
    /// `words` as whole sentences or lines.
    fn agent_wrote(
        &self,
        words: &str,
        since: chrono::DateTime<chrono::Utc>,
        before: &str,
    ) -> Result<bool, Reject> {
        // The longest words narrow the read. One that JSON writes otherwise is left out.
        let mut longest: Vec<&str> = (words.split_whitespace())
            .map(bare)
            .filter(|w| !w.contains(['"', '\\']) && !w.chars().any(char::is_control))
            .collect();
        longest.sort_by_key(|w| std::cmp::Reverse(w.len()));
        let needle = |i: usize| longest.get(i).copied().unwrap_or("");
        let needles = [needle(0), needle(1), needle(2)];
        let found = self
            .store
            .agents_records(needles, since, before, &NOT_TEXT)
            .map_err(|err| Reject::Internal(format!("{err:#}")))?;
        Ok(found.iter().any(|(json, text)| match text {
            Some(text) => whole_in(text, words),
            None => serde_json::from_str::<serde_json::Value>(json)
                .is_ok_and(|e| wrote(&e["data"], words)),
        }))
    }
}

#[cfg(test)]
mod tests;
