//! Work the operator said yes to (#3172): which card asks for it, which answer is that yes, and
//! the issues agreed so far. A yes to a merge is `merge_card`'s, and approves; this one does not.

use super::merge_card::wants_note;
use super::*;
use crate::event::{Builds, RecordState};

/// How long an issue that has ended stays among the agreed ones after the yes.
const ENDED_KEPT: chrono::Duration = chrono::Duration::days(90);

/// The operator's yes to one issue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Agreed {
    /// The card, by its `ask.raised` id.
    pub ask: String,
    pub at: DateTime<Utc>,
    /// What they wrote behind the option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Builds {
    /// The yes in `answer`, with the note behind it if there is one, as the page joins it.
    fn yes<'a>(&self, answer: &'a str) -> Option<Option<&'a str>> {
        match answer.strip_prefix(self.option.as_str())? {
            "" => Some(None),
            rest => rest.strip_prefix(" \u{2014} ").map(Some),
        }
    }
}

/// `owner/repo#n`, written as the state's keys are.
fn issue_named(name: &str) -> Option<(&str, u64)> {
    let (repo, n) = name.split_once('#')?;
    let (owner, of) = repo.split_once('/')?;
    let part = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    let plain = n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0');
    let n = n.parse().ok()?;
    (part(owner) && part(of) && plain).then_some((repo, n))
}

impl State {
    /// Why the hub takes no card with these `builds`; `None`: it does, or there are none.
    pub(crate) fn refuses_builds(&self, d: &crate::event::AskRaised) -> Option<String> {
        let builds = d.builds.as_ref()?;
        Some(format!("builds: {}", wrong(d, builds)?))
    }

    /// After an answer to the card `ask`: the operator's yes puts its issues among the agreed
    /// ones, any other answer of theirs takes them out.
    pub(super) fn note_agreed(&mut self, ask: &str, now: DateTime<Utc>) {
        let Some(AskState::Answered(a)) = self.asks.get(ask) else {
            return;
        };
        let Some(builds) = a.ask.builds.clone().filter(|_| a.by.is_none()) else {
            return;
        };
        let (at, yes) = (a.at, builds.yes(&a.answer));
        let agreed = yes.map(|note| Agreed {
            ask: ask.to_string(),
            at,
            note: note.map(str::to_string),
        });
        for issue in builds.issues {
            let key = issue.to_ascii_lowercase();
            match &agreed {
                Some(yes) => self.agreed.insert(key, yes.clone()),
                None => self.agreed.remove(&key),
            };
        }
        let old: Vec<String> = (self.agreed.iter())
            .filter(|(issue, a)| now - a.at > ENDED_KEPT && self.issue_ended(issue))
            .map(|(issue, _)| issue.clone())
            .collect();
        for issue in old {
            self.agreed.remove(&issue);
        }
    }

    /// Whether the forge said of a task of `issue` that the issue has ended.
    fn issue_ended(&self, issue: &str) -> bool {
        let Some((repo, n)) = issue_named(issue) else {
            return false;
        };
        let connected = self.connected_repos();
        self.tasks.iter().any(|(id, t)| {
            (t.record.as_ref()).is_some_and(|r| r.state != RecordState::Open)
                && record_of(id, t.url.as_deref(), &connected).is_some_and(|r| {
                    r.kind == RecordKind::Issue && r.n == n && r.repo.eq_ignore_ascii_case(repo)
                })
        })
    }
}

fn wrong(d: &crate::event::AskRaised, builds: &Builds) -> Option<String> {
    let option = &builds.option;
    if d.addressee.is_some() || d.cause.is_some() {
        return Some("only a card to the operator asks for a yes to work".into());
    }
    if option.is_empty() || option.trim() != option {
        return Some("the marked option is empty, or has a space at an end".into());
    }
    if d.options.iter().filter(|o| *o == option).count() != 1 {
        return Some(format!(
            "{option:?} is not exactly one of the card's options"
        ));
    }
    if d.note_options.contains(option) || wants_note(option) {
        return Some(format!(
            "the board sends {option:?} only with a note: word it as a plain yes"
        ));
    }
    if builds.issues.is_empty() {
        return Some("it names no issue".into());
    }
    let text = format!("{}\n{}", d.question, d.context.as_deref().unwrap_or(""));
    let text = text.to_ascii_lowercase();
    let mut seen = BTreeSet::new();
    for issue in &builds.issues {
        if issue_named(issue).is_none() {
            return Some(format!("{issue:?} is not written owner/repo#n"));
        }
        let name = issue.to_ascii_lowercase();
        if !super::pr::names_pr(&text, &name) {
            return Some(format!(
                "neither the question nor the context names {issue}: the operator must see what \
                 the yes is to"
            ));
        }
        if !seen.insert(name) {
            return Some(format!("{issue} is in it twice"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, AskRaised, Envelope};
    use serde_json::json;

    fn put(
        s: &mut State,
        by: ActorKind,
        id: &str,
        at: &str,
        re: Option<&str>,
        data: serde_json::Value,
    ) -> String {
        let body: Known = serde_json::from_value(data).unwrap();
        let actor = Actor {
            kind: by,
            id: id.into(),
        };
        let mut e = Envelope::new(actor, "r", body);
        e.ts = at.parse().unwrap();
        e.re = re.map(str::to_string);
        let id = e.id.clone();
        s.apply(&e.into_event());
        id
    }

    fn card(change: serde_json::Value) -> serde_json::Value {
        let mut card = json!({
            "question": "Build the page of o/r#7 and O/R#8?",
            "options": ["Yes, both", "Later", "Other"],
            "builds": {"option": "Yes, both", "issues": ["o/r#7", "o/r#8"]},
        });
        for (k, v) in change.as_object().unwrap() {
            match k.strip_prefix("b.") {
                Some(k) => card["builds"][k] = v.clone(),
                None => card[k.as_str()] = v.clone(),
            }
        }
        card
    }

    fn raise(s: &mut State, at: &str) -> String {
        let data = json!({"type": "ask.raised", "data": card(json!({}))});
        put(s, ActorKind::Agent, "agent:h/s/lead", at, None, data)
    }

    fn answer(s: &mut State, ask: &str, at: &str, by: ActorKind, words: &str) {
        let id = match by {
            ActorKind::Human => "human:op",
            _ => "agent:h/s/root",
        };
        let data = json!({"type": "ask.answered", "data": {"answer": words, "msg": "m"}});
        put(s, by, id, at, Some(ask), data);
    }

    #[test]
    fn builds_that_do_not_fit_their_card_are_refused() {
        let s = State::default();
        let said = |change| {
            let d: AskRaised = serde_json::from_value(card(change)).unwrap();
            s.refuses_builds(&d)
        };
        for taken in [
            json!({}),
            json!({"builds": null}),
            json!({"question": "Build it?", "context": "- o/r#7: a\n- `o/r#8`: b"}),
        ] {
            assert_eq!(said(taken.clone()), None, "{taken}");
        }
        for (change, why) in [
            (json!({"addressee": "coordinator"}), "to the operator"),
            (json!({"b.option": "Yes"}), "exactly one"),
            (json!({"b.option": ""}), "empty"),
            (
                json!({"options": ["Yes, both", "Yes, both"]}),
                "exactly one",
            ),
            (json!({"note_options": ["Yes, both"]}), "with a note"),
            (json!({"b.option": "Other"}), "with a note"),
            (json!({"b.issues": []}), "no issue"),
            (json!({"b.issues": ["o/r#7", "O/r#7"]}), "twice"),
            (json!({"b.issues": ["#7"]}), "owner/repo#n"),
            (json!({"b.issues": ["o/r#07"]}), "owner/repo#n"),
            (json!({"b.issues": ["o/r#9"]}), "names o/r#9"),
            (
                json!({"question": "Build o/r#70 and o/r#8?"}),
                "names o/r#7",
            ),
        ] {
            let got = said(change.clone()).unwrap_or_default();
            assert!(got.contains(why), "{change}: {got:?}");
        }
    }

    #[test]
    fn the_operators_newest_word_says_what_is_agreed() {
        let mut s = State::default();
        let ask = raise(&mut s, "2026-03-01T10:00:00Z");
        assert!(s.agreed.is_empty(), "a question is no yes");
        answer(
            &mut s,
            &ask,
            "2026-03-01T10:30:00Z",
            ActorKind::Human,
            "Later",
        );
        assert!(s.agreed.is_empty());
        answer(
            &mut s,
            &ask,
            "2026-03-01T11:00:00Z",
            ActorKind::Human,
            "Yes, both",
        );
        let keys: Vec<_> = s.agreed.keys().map(String::as_str).collect();
        assert_eq!(keys, ["o/r#7", "o/r#8"]);
        let yes = &s.agreed["o/r#7"];
        assert_eq!((&yes.ask, &yes.note), (&ask, &None));
        assert_eq!(yes.at.to_rfc3339(), "2026-03-01T11:00:00+00:00");
        // With a note it is a yes, and the note is kept. A word that only begins alike is none.
        let words = "Yes, both \u{2014} the page first";
        answer(
            &mut s,
            &ask,
            "2026-03-01T12:00:00Z",
            ActorKind::Human,
            words,
        );
        assert_eq!(s.agreed["o/r#8"].note.as_deref(), Some("the page first"));
        answer(
            &mut s,
            &ask,
            "2026-03-01T13:00:00Z",
            ActorKind::Human,
            "Yes, both of them",
        );
        assert!(s.agreed.is_empty());
    }

    #[test]
    fn an_agreed_issue_goes_only_long_after_it_ended() {
        let mut s = State::default();
        let first = raise(&mut s, "2026-03-01T10:00:00Z");
        answer(
            &mut s,
            &first,
            "2026-03-01T11:00:00Z",
            ActorKind::Human,
            "Yes, both",
        );
        let task = |s: &mut State, data| {
            let body: Known = serde_json::from_value(data).unwrap();
            let host = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            s.apply(&Envelope::new(host, "r", body).task("task:r/7").into_event());
        };
        let url = "https://github.com/O/R/issues/7";
        task(
            &mut s,
            json!({"type": "task.created", "data": {"title": "x", "url": url}}),
        );
        task(
            &mut s,
            json!({"type": "task.record", "data": {"state": "completed", "at": "2026-03-05T10:00:00Z"}}),
        );
        s.agreed.insert("o/r#9".into(), s.agreed["o/r#7"].clone());
        let other = |s: &mut State, at: &str| {
            let mut data = card(json!({"question": "Build o/r#10?", "b.issues": ["o/r#10"]}));
            data["builds"]["issues"] = json!(["o/r#10"]);
            let data = json!({"type": "ask.raised", "data": data});
            let ask = put(s, ActorKind::Agent, "agent:h/s/lead", at, None, data);
            answer(s, &ask, at, ActorKind::Human, "Yes, both");
        };
        other(&mut s, "2026-05-01T10:00:00Z");
        assert!(s.agreed.contains_key("o/r#7"));
        other(&mut s, "2026-06-01T10:00:00Z");
        let keys: Vec<_> = s.agreed.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["o/r#10", "o/r#8", "o/r#9"],
            "work that goes on stays"
        );
    }

    /// Both shapes are read, and a card with none is written as it always was.
    #[test]
    fn a_card_and_a_state_from_before_read_as_they_did() {
        let old = json!({"question": "q", "options": ["a"]});
        let d: AskRaised = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(d.builds, None);
        assert_eq!(serde_json::to_value(&d).unwrap(), old);
        let mut state = serde_json::to_value(State::default()).unwrap();
        assert!(state.as_object_mut().unwrap().remove("agreed").is_none());
        let s: State = serde_json::from_value(state).unwrap();
        assert!(s.agreed.is_empty());
    }
}
