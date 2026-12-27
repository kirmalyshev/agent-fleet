//! The search of the book by words (#2509), for `agent-fleet decisions` and for what `ask` shows
//! before it raises. Only what holds is found: a struck or corrected decision would mislead.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{Book, Entry, Whose};
use crate::state::State;

/// The most a search answers with.
pub const MOST: usize = 20;

/// Words that say nothing about what a question is about.
const EMPTY: &[&str] = &[
    "a",
    "about",
    "after",
    "all",
    "already",
    "am",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "been",
    "before",
    "but",
    "by",
    "can",
    "did",
    "do",
    "does",
    "first",
    "for",
    "from",
    "has",
    "have",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "may",
    "me",
    "my",
    "new",
    "no",
    "not",
    "now",
    "of",
    "on",
    "one",
    "or",
    "our",
    "out",
    "shall",
    "should",
    "so",
    "that",
    "the",
    "their",
    "them",
    "then",
    "there",
    "this",
    "to",
    "up",
    "us",
    "was",
    "we",
    "what",
    "when",
    "which",
    "who",
    "why",
    "will",
    "with",
    "would",
    "yes",
    "you",
    "your",
    // The operator writes in Russian too; `ё` is folded to `е` before the words are compared.
    "а",
    "без",
    "был",
    "была",
    "были",
    "было",
    "быть",
    "бы",
    "в",
    "вам",
    "ваш",
    "во",
    "все",
    "вы",
    "где",
    "да",
    "для",
    "до",
    "его",
    "ее",
    "если",
    "есть",
    "еще",
    "же",
    "за",
    "и",
    "из",
    "или",
    "их",
    "к",
    "как",
    "какая",
    "какие",
    "какой",
    "ко",
    "когда",
    "кто",
    "ли",
    "мне",
    "можно",
    "мой",
    "мы",
    "на",
    "надо",
    "нам",
    "наш",
    "не",
    "нет",
    "но",
    "ну",
    "нужно",
    "о",
    "об",
    "он",
    "она",
    "они",
    "оно",
    "от",
    "по",
    "при",
    "с",
    "со",
    "так",
    "там",
    "тебе",
    "то",
    "тоже",
    "только",
    "тот",
    "тут",
    "ты",
    "у",
    "уже",
    "что",
    "чтобы",
    "эта",
    "эти",
    "это",
    "этот",
    "я",
];

/// The words of `text` that say what it is about: lower case, each once. A number is one, as
/// #12 and #13 are not the same question; a plural `s` is dropped.
pub fn words(text: &str) -> BTreeSet<String> {
    text.to_lowercase()
        .replace('ё', "е")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !EMPTY.contains(w))
        .map(|w| match w.strip_suffix('s') {
            Some(one) if one.len() >= 3 && !one.ends_with('s') => one.to_string(),
            _ => w.to_string(),
        })
        .collect()
}

/// Whether two questions are the same one in other words: nearly all words shared, and the same
/// numbers. ponytail: word sets only; a question said wholly otherwise is not seen.
pub fn same_question(a: &str, b: &str) -> bool {
    let (a, b) = (words(a), words(b));
    let numbers = |w: &BTreeSet<String>| -> BTreeSet<String> {
        w.iter()
            .filter(|w| w.chars().any(|c| c.is_ascii_digit()))
            .cloned()
            .collect()
    };
    let shared = a.intersection(&b).count();
    let all = a.union(&b).count();
    all >= 3 && shared * 5 >= all * 4 && numbers(&a) == numbers(&b)
}

/// One decision that was found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Found {
    pub id: String,
    /// The `ask.raised` it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    pub at: DateTime<Utc>,
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// `operator`, `chat` (an agent wrote down what the operator said) or `agent`.
    pub whose: String,
    /// Who pressed, answered or wrote it down.
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    pub words: String,
}

/// What to look for.
#[derive(Debug, Clone, Default)]
pub struct Sought<'a> {
    pub words: &'a str,
    /// Everything of this task is found, whatever its words.
    pub task: Option<&'a str>,
    /// Narrows the word matches to the questions of this agent and its project's decisions.
    pub asker: Option<&'a str>,
    /// Every word has to be there: a person's search. Else two shared words are enough.
    pub all: bool,
}

impl Book {
    /// The decisions that hold and match, the task's first, then by shared words, then newest.
    pub fn search(&self, s: &State, sought: &Sought) -> Vec<Found> {
        let wanted = words(sought.words);
        let holding = self.holding();
        let asker = sought.asker.map(|a| s.current(a));
        let task = sought
            .task
            .map(|t| s.renamed_to(t).map_or(t, String::as_str));
        let project = task
            .and_then(|t| s.tasks.get(t))
            .map(|t| t.project.as_str());
        let mut found: Vec<((bool, usize, usize), &String, &Entry)> = self
            .entries
            .iter()
            .filter(|(id, _)| holding.contains(id.as_str()))
            .filter_map(|(id, e)| {
                let of_task = task.is_some()
                    && e.task
                        .as_deref()
                        .is_some_and(|t| Some(s.renamed_to(t).map_or(t, String::as_str)) == task);
                let near = asker.is_none_or(|a| {
                    e.asker.as_deref().is_some_and(|x| s.current(x) == a)
                        || project.is_some_and(|p| self.project_of(s, e) == p)
                });
                let said = words(&format!(
                    "{} {} {}",
                    e.question.as_deref().unwrap_or_default(),
                    e.words,
                    e.task.as_deref().unwrap_or_default()
                ));
                let shared = wanted.intersection(&said).count();
                let matches = match sought.all {
                    true => !wanted.is_empty() && shared == wanted.len(),
                    false => near && shared >= 2,
                };
                (of_task || matches).then_some(((of_task, shared, e.order()), id, e))
            })
            .collect();
        found.sort_by_key(|f| std::cmp::Reverse(f.0));
        found
            .into_iter()
            .take(MOST)
            .map(|(_, id, e)| Found {
                id: id.clone(),
                ask: e.ask.clone(),
                at: e.at,
                project: self.project_of(s, e).to_string(),
                task: e.task.clone(),
                whose: match e.whose() {
                    Whose::Person => "operator",
                    Whose::Chat => "chat",
                    Whose::Agent => "agent",
                }
                .into(),
                by: e.by.clone(),
                asker: e.asker.clone(),
                question: e.question.clone(),
                words: e.words.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_question_shares_nearly_every_word_and_every_number() {
        let q = "May I send the invite for the API user?";
        assert!(same_question(q, "May I send the API users invite now?"));
        assert!(!same_question(q, "Which account do I create for the API?"));
        assert!(!same_question(
            "Merge the docs pull request 12?",
            "Merge the docs pull request 13?"
        ));
    }
}
