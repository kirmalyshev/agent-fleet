//! A question the operator has had before (#2509): a card the task had within the hour, and an
//! answer that says only that it was decided. `ask` refuses or reroutes on these; a named new
//! fact gets past both. A lead raises unrelated questions on its one standing task, so there
//! the words have to match too. Read off the state, which keeps an answered ask for [`ANSWER_KEPT`].

use super::decisions::search::{same_question, words};
use super::*;
use crate::event::MergeYes;

/// A second card on a task within this is a repeat.
pub const REPEAT_WITHIN: chrono::Duration = chrono::Duration::hours(1);

/// The asker's next card within this after an "already decided" goes to its lead.
pub const FOLLOW_UP: chrono::Duration = chrono::Duration::minutes(15);

/// The words of an answer that say it was said before, in English and in Russian.
const SAID: &[&str] = &[
    "agreed",
    "answered",
    "decided",
    "discussed",
    "said",
    "settled",
    "told",
    "говорил",
    "говорила",
    "говорили",
    "обсуждал",
    "обсуждала",
    "обсуждали",
    "отвечал",
    "отвечала",
    "отвечали",
    "просил",
    "просила",
    "просили",
    "решал",
    "решала",
    "решали",
    "решен",
    "решена",
    "решено",
    "решил",
    "решила",
    "решили",
];

/// The words that may stand around them without saying anything more.
const AROUND: &[&str] = &[
    "about", "agent", "already", "been", "before", "has", "have", "i", "is", "it", "lead", "me",
    "that", "the", "this", "too", "was", "we", "with", "you", "вам", "вы", "же", "мы", "об", "он",
    "она", "про", "с", "тебе", "тебя", "ты", "уже", "это", "этом", "я",
];

/// The sentences of `text`, as lower-case words.
fn sentences(text: &str) -> Vec<Vec<String>> {
    text.to_lowercase()
        .replace('ё', "е")
        .split(['.', '!', '?', ';', ':', '\n'])
        .map(|s| {
            s.split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// Whether the words say "already decided", or the like of it.
fn says_already(words: &[String]) -> bool {
    words.iter().any(|w| w == "already" || w == "уже")
        && words.iter().any(|w| SAID.contains(&w.as_str()))
}

/// Whether `answer` says that it was decided and not what: "already decided", with at most a
/// complaint ("why ...?") after it. ponytail: lists of English and Russian words; one that slips
/// through reaches the asker as any answer does.
pub fn only_says_decided(answer: &str) -> bool {
    let sentences = sentences(answer);
    let Some((first, rest)) = sentences.split_first() else {
        return false;
    };
    says_already(first)
        && first
            .iter()
            .all(|w| SAID.contains(&w.as_str()) || AROUND.contains(&w.as_str()))
        && rest
            .iter()
            .all(|s| ["why", "почему", "зачем"].contains(&s[0].as_str()))
}

/// Whether two questions share two of the words that say what they are about.
fn share_two(a: &str, b: &str) -> bool {
    words(a).intersection(&words(b)).count() >= 2
}

impl State {
    /// Whether `task` is `me`'s own standing task: a lead's or the root coordinator's, and no
    /// issue's. A task the state has no owner of counts as the asker's.
    fn is_standing_of(&self, task: &str, me: &str) -> bool {
        let lead = self.is_root(me) || self.roles.get(me).is_some_and(|r| is_lead_level(r.level));
        let own = self
            .tasks
            .get(task)
            .and_then(|t| t.owner_or_last_owner())
            .is_none_or(|o| self.current(o) == self.current(me));
        lead && own && issue_of(task).is_none()
    }

    /// The card to the operator that makes `me`'s `question` on `task` a repeat, raised within
    /// [`REPEAT_WITHIN`] of `now`, and whether it is still open; the newest one. An open card
    /// refuses only the same question. An answered one refuses any question on an issue's task,
    /// and on a standing task only one that shares two words. A host's escalation is none, nor
    /// is one withdrawn with no answer: it decided nothing, and a badly worded card is
    /// withdrawn to be raised again. Two cards that mark a yes to other merges, or to other
    /// heads, are different questions, whatever their words: `mark` is the new card's (#2898).
    /// While a card that marks the same merges at the same heads is open, whoever raised it and
    /// whenever, the new one is a repeat in any words.
    pub fn repeated_card(
        &self,
        task: &str,
        me: &str,
        question: &str,
        mark: Option<&MergeYes>,
        now: DateTime<Utc>,
    ) -> Option<(&str, bool)> {
        let task = self.renamed_to(task).map_or(task, String::as_str);
        let standing = self.is_standing_of(task, me);
        self.asks
            .iter()
            .filter(|(_, a)| !matches!(a, AskState::Withdrawn(w) if w.answer.is_none()))
            .filter_map(|(id, state)| {
                let a = state.ask();
                let open = matches!(state, AskState::Open(_) | AskState::Passed(_));
                if open
                    && (a.merge_yes.as_ref().zip(mark))
                        .is_some_and(|(old, new)| old.same_merges(new))
                {
                    return Some((a.since, id.as_str(), true));
                }
                let here = a
                    .task
                    .as_deref()
                    .is_some_and(|t| self.renamed_to(t).map_or(t, String::as_str) == task);
                if !here
                    || a.addressee.is_some()
                    || a.by.starts_with("host:")
                    || now - a.since >= REPEAT_WITHIN
                    || self.asks_other_merges(id, mark)
                {
                    return None;
                }
                let same =
                    a.question.trim() == question.trim() || same_question(&a.question, question);
                let refuses = same || (!open && (!standing || share_two(&a.question, question)));
                refuses.then_some((a.since, id.as_str(), open))
            })
            .max_by_key(|(since, ..)| *since)
            .map(|(_, id, open)| (id, open))
    }

    /// Whether the card `id` marks a yes to other merges or heads than `mark` (#2898).
    pub fn asks_other_merges(&self, id: &str, mark: Option<&MergeYes>) -> bool {
        let of_card = (self.asks.get(id)).and_then(|a| a.ask().merge_yes.as_ref());
        (of_card.zip(mark)).is_some_and(|(a, b)| !a.same_merges(b))
    }

    /// The question of `me` on `task` that the operator answered within [`FOLLOW_UP`] of `now`
    /// with only "already decided", when `question` follows it up: any on an issue's task; on a
    /// standing task one that shares two words with it or speaks of that answer. The newest one.
    pub fn told_it_was_decided(
        &self,
        task: &str,
        me: &str,
        question: &str,
        now: DateTime<Utc>,
    ) -> Option<&str> {
        let task = self.renamed_to(task).map_or(task, String::as_str);
        let standing = self.is_standing_of(task, me);
        let me = self.current(me);
        let speaks_of_it = sentences(question).iter().any(|s| says_already(s));
        self.asks
            .iter()
            .filter_map(|(id, a)| {
                let (answer, at) = match a {
                    AskState::Answered(a) if a.by.is_none() => (&a.answer, a.at),
                    AskState::Pending(p) => (&p.answer, p.at),
                    _ => return None,
                };
                let a = a.ask();
                let here = a
                    .task
                    .as_deref()
                    .is_some_and(|t| self.renamed_to(t).map_or(t, String::as_str) == task);
                let follows = !standing || speaks_of_it || share_two(&a.question, question);
                (here
                    && follows
                    && self.current(&a.by) == me
                    && now - at < FOLLOW_UP
                    && only_says_decided(answer))
                .then_some((at, id.as_str()))
            })
            .max_by_key(|(at, _)| *at)
            .map(|(_, id)| id)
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
            "уже решили",
            "Уже решено. Почему флот не помнит решения?",
            "я уже просил об этом",
            "мы это уже обсуждали",
            "уже отвечала!",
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
            "уже решили: берём второй аккаунт",
            "уже говорил, отправляй приглашение",
            "ещё не решили",
        ] {
            assert!(!only_says_decided(no), "{no}");
        }
    }
}
