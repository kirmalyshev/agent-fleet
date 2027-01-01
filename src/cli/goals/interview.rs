//! `goal interview <goal>` (#3035): the rounds asked, the answers given and the summaries, from
//! the log. `State` keeps the open round only, so this is where a lead, also a new one after a
//! handover, reads what was answered.

use std::collections::BTreeMap;

use crate::event::{Body, Event, Known, Question, RoundAnswer};

/// The event types the reading needs.
pub(super) const TYPES: [&str; 4] = [
    "goal.round_asked",
    "goal.round_answered",
    "goal.summed_up",
    "goal.understood",
];

struct Round {
    id: String,
    number: u32,
    questions: Vec<Question>,
    /// The last answer of each question, with how it was given.
    answers: BTreeMap<u32, (RoundAnswer, String)>,
}

enum Entry {
    Round(Round),
    /// A summary, its five parts, and what the person said of it.
    Summary {
        id: String,
        parts: [(&'static str, String); 5],
        said: Option<String>,
    },
}

/// What `events` (oldest first) hold of `goal`'s interview.
pub(super) fn read(goal: &str, events: &[Event]) -> String {
    let mut entries: Vec<Entry> = Vec::new();
    for e in events {
        let Body::Known(k) = &e.body else {
            continue;
        };
        if k.goal() != Some(goal) {
            continue;
        }
        let re = e.re.as_deref().unwrap_or_default();
        match k {
            Known::GoalRoundAsked(d) => entries.push(Entry::Round(Round {
                id: e.id.clone(),
                number: d.round,
                questions: d.questions.clone(),
                answers: BTreeMap::new(),
            })),
            Known::GoalSummedUp(d) => entries.push(Entry::Summary {
                id: e.id.clone(),
                parts: [
                    ("Means", d.means.clone()),
                    ("Reached when", d.reached_when.clone()),
                    ("Form of the solution", d.form.clone()),
                    ("Not wanted", d.not_wanted.clone()),
                    ("Open risks", d.risks.clone()),
                ],
                said: None,
            }),
            Known::GoalUnderstood(_) => {
                if let Some(said) = said_of(&mut entries, re) {
                    *said = Some("The person said yes.".into());
                }
            }
            Known::GoalRoundAnswered(d) => {
                if let Some(words) = &d.not_yet {
                    if let Some(said) = said_of(&mut entries, re) {
                        *said = Some(format!("The person said not yet: {words}"));
                    }
                    continue;
                }
                let round = entries.iter_mut().find_map(|x| match x {
                    Entry::Round(r) if r.id == re => Some(r),
                    _ => None,
                });
                let Some(round) = round else {
                    continue;
                };
                for a in &d.answers {
                    round.answers.insert(a.q, (a.clone(), d.via.clone()));
                }
                if d.rest_as_recommended {
                    for q in &round.questions {
                        let rest = RoundAnswer {
                            q: q.q,
                            picked: Vec::new(),
                            words: None,
                            as_recommended: true,
                        };
                        round.answers.entry(q.q).or_insert((rest, d.via.clone()));
                    }
                }
            }
            _ => {}
        }
    }
    if entries.is_empty() {
        return format!("{goal}: no round was asked and no summary written");
    }
    entries.iter().map(text).collect::<Vec<_>>().join("\n\n")
}

fn said_of<'a>(entries: &'a mut [Entry], summary: &str) -> Option<&'a mut Option<String>> {
    entries.iter_mut().find_map(|x| match x {
        Entry::Summary { id, said, .. } if id == summary => Some(said),
        _ => None,
    })
}

fn text(entry: &Entry) -> String {
    match entry {
        Entry::Round(r) => {
            let mut out = format!("Round {}", r.number);
            for q in &r.questions {
                out += &format!("\n{}. {}: {}", q.q, q.title, q.text);
                let answer = match r.answers.get(&q.q) {
                    None => "no answer yet".into(),
                    Some((a, via)) if a.as_recommended => {
                        format!("{} (as recommended, {via})", q.recommended.join(", "))
                    }
                    Some((a, via)) => {
                        let mut said = a.picked.clone();
                        said.extend(a.words.clone());
                        format!("{} ({via})", said.join(" · "))
                    }
                };
                out += &format!("\n   Answer: {answer}");
            }
            out
        }
        Entry::Summary { parts, said, .. } => {
            let mut out = "Summary".to_string();
            for (name, part) in parts {
                out += &format!("\n{name}: {part}");
            }
            out + "\n" + said.as_deref().unwrap_or("Waits for the person's yes.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn event(id: &str, kind: &str, re: Option<&str>, data: Value) -> Event {
        let mut e = json!({"id": id, "v": 1, "ts": "2030-01-01T00:00:00Z",
            "actor": {"kind": "human", "id": "human:board"}, "project": "p", "type": kind,
            "data": data});
        if let Some(re) = re {
            e["re"] = json!(re);
        }
        serde_json::from_value(e).unwrap()
    }

    #[test]
    fn every_round_and_summary_reads_with_the_last_answer_of_each_question() {
        let q = |n: u32| {
            json!({"q": n, "title": format!("T{n}"), "text": "Which?", "options": ["a", "b"],
                "recommended": ["a"]})
        };
        let summary = json!({"goal": "goal:x", "means": "m", "reached_when": "r", "form": "f",
            "not_wanted": "n", "risks": "k"});
        let ids: Vec<String> = (0..6).map(|_| crate::event::new_id()).collect();
        let answer = |id: &str, answers: Value, rest: bool| {
            let data = json!({"goal": "goal:x", "answers": answers,
                "rest_as_recommended": rest, "via": "board"});
            event(id, "goal.round_answered", Some(&ids[0]), data)
        };
        let events = [
            event(
                &ids[0],
                "goal.round_asked",
                None,
                json!({"goal": "goal:x", "round": 1, "questions": [q(1), q(2)]}),
            ),
            answer(&ids[1], json!([{"q": 1, "picked": ["a"]}]), false),
            answer(
                &ids[2],
                json!([{"q": 1, "picked": ["b"], "words": "and c"}]),
                true,
            ),
            event(&ids[3], "goal.summed_up", None, summary.clone()),
            event(
                &ids[4],
                "goal.round_answered",
                Some(&ids[3]),
                json!({"goal": "goal:x", "not_yet": "the price", "via": "board"}),
            ),
            event(&ids[5], "goal.summed_up", None, summary),
        ];
        let said = read("goal:x", &events);
        for part in [
            "Round 1\n1. T1: Which?\n   Answer: b · and c (board)",
            "2. T2: Which?\n   Answer: a (as recommended, board)",
            "Means: m\n",
            "The person said not yet: the price",
            "Open risks: k\nWaits for the person's yes.",
        ] {
            assert!(said.contains(part), "{part}\n---\n{said}");
        }
        assert_eq!(
            read("goal:y", &events),
            "goal:y: no round was asked and no summary written"
        );
    }
}
