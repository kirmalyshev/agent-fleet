//! A question the operator has had before (#2509): the card a task had within the hour, and an
//! answer that says only that it was decided. `ask` refuses or reroutes on these; a named new
//! fact gets past both. Read off the state, which keeps an answered ask for [`ANSWER_KEPT`].

use super::*;

/// A second card on a task within this is a repeat.
pub const REPEAT_WITHIN: chrono::Duration = chrono::Duration::hours(1);

/// The asker's next card within this after an "already decided" goes to its lead.
pub const FOLLOW_UP: chrono::Duration = chrono::Duration::minutes(15);

/// Whether `answer` says that it was decided and not what: "already decided", with at most a
/// complaint ("why ...?") after it. ponytail: a list of English words; one that slips through
/// reaches the asker as any answer does.
pub fn only_says_decided(answer: &str) -> bool {
    const SAID: &[&str] = &[
        "decided",
        "answered",
        "discussed",
        "said",
        "told",
        "agreed",
        "settled",
    ];
    const AROUND: &[&str] = &[
        "about", "agent", "already", "been", "before", "has", "have", "i", "is", "it", "lead",
        "me", "that", "the", "this", "too", "was", "we", "with", "you",
    ];
    let answer = answer.to_lowercase();
    let mut sentences = answer
        .split(['.', '!', '?', ';', ':', '\n'])
        .map(|s| {
            s.split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|s| !s.is_empty());
    let Some(first) = sentences.next() else {
        return false;
    };
    first.contains(&"already")
        && first.iter().any(|w| SAID.contains(w))
        && first.iter().all(|w| SAID.contains(w) || AROUND.contains(w))
        && sentences.all(|s| s[0] == "why")
}

impl State {
    /// The newest card to the operator on `task` raised within [`REPEAT_WITHIN`] of `now`. A
    /// host's escalation is none, nor is one withdrawn with no answer: it decided nothing, and
    /// a badly worded card is withdrawn to be raised again.
    pub fn recent_card(&self, task: &str, now: DateTime<Utc>) -> Option<(&str, &Ask)> {
        let task = self.renamed_to(task).map_or(task, String::as_str);
        self.asks
            .iter()
            .filter(|(_, a)| !matches!(a, AskState::Withdrawn(w) if w.answer.is_none()))
            .map(|(id, a)| (id.as_str(), a.ask()))
            .filter(|(_, a)| a.addressee.is_none() && !a.by.starts_with("host:"))
            .filter(|(_, a)| now - a.since < REPEAT_WITHIN)
            .filter(|(_, a)| {
                a.task
                    .as_deref()
                    .is_some_and(|t| self.renamed_to(t).map_or(t, String::as_str) == task)
            })
            .max_by_key(|(_, a)| a.since)
    }

    /// The question of `me` that the operator answered within [`FOLLOW_UP`] of `now` with only
    /// "already decided", the newest one.
    pub fn told_it_was_decided(&self, me: &str, now: DateTime<Utc>) -> Option<(&str, &Ask)> {
        let me = self.current(me);
        self.asks
            .iter()
            .filter_map(|(id, a)| {
                let (answer, at) = match a {
                    AskState::Answered(a) if a.by.is_none() => (&a.answer, a.at),
                    AskState::Pending(p) => (&p.answer, p.at),
                    _ => return None,
                };
                let a = a.ask();
                (self.current(&a.by) == me && now - at < FOLLOW_UP && only_says_decided(answer))
                    .then_some((at, id.as_str(), a))
            })
            .max_by_key(|(at, ..)| *at)
            .map(|(_, id, a)| (id, a))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_answer_with_no_decision_in_it_says_only_that_it_was_decided() {
        for yes in [
            "already decided",
            "Already decided. WHY DOES THE FLEET NOT TRACK DECISIONS",
            "I already discussed this with that lead.",
            "you have already been told!",
        ] {
            assert!(only_says_decided(yes), "{yes}");
        }
        for no in [
            "",
            "yes",
            "already decided: use the second account",
            "already decided. Use the second account.",
            "I have already paid it, send the invite",
            "already answered in section 7",
            "not decided",
        ] {
            assert!(!only_says_decided(no), "{no}");
        }
    }
}
