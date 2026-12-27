//! A give-up asked of another host (#1830): `giveup.requested` and the one `giveup.result` the
//! tree's host answers with. Whether the asker may is that host's to judge, on its own record.

use super::*;
use crate::event::{ActorKind, GiveupRequested, GiveupResult};

/// How many requests the state remembers; the oldest go first (the key is a ULID).
pub const MAX_GIVEUPS: usize = 64;

/// A give-up asked of a host, keyed in `State.giveups` by its `giveup.requested` event id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Giveup {
    pub request: GiveupRequested,
    pub by: String,
    pub by_kind: ActorKind,
    pub since: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<GiveupResult>,
    /// The card with a person's yes, the request's `re`: asks for one scratch folder (#2797).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
}

/// The words a card is read by, whole and in any case. A yes is the option's first word.
const YES: [&str; 2] = ["yes", "да"];
const TAKEN_BACK: [&str; 21] = [
    "not",
    "don't",
    "dont",
    "keep",
    "only",
    "except",
    "but",
    "first",
    "later",
    "after",
    "не",
    "оставить",
    "оставь",
    "оставьте",
    "оставим",
    "только",
    "кроме",
    "но",
    "сначала",
    "потом",
    "после",
];
const DELETE: [&str; 23] = [
    "delete",
    "deletes",
    "deleted",
    "deleting",
    "remove",
    "removes",
    "removed",
    "removing",
    "удалить",
    "удали",
    "удалите",
    "удаляем",
    "удалять",
    "удаление",
    "удаления",
    "удалением",
    "удалено",
    "убрать",
    "убери",
    "уберите",
    "уберем",
    "уберём",
    "убираем",
];

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase().replace('’', "'"))
}

fn any_of(text: &str, list: &[&str]) -> bool {
    words(text).any(|w| list.contains(&w.as_str()))
}

/// The parts of `text` that can be a path: a whole one each, its quotes and stops taken off.
fn paths(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "\"'`()[]<>{},;=«»“”".contains(c))
        .map(|p| p.trim_end_matches(['.', ':', '!', '?', '/']))
        .filter(|p| p.contains('/'))
}

/// What a person's yes was: the card's words, for the log, and when it was raised.
#[derive(Debug, PartialEq)]
pub struct CardYes {
    pub question: String,
    pub answer: String,
    pub raised: DateTime<Utc>,
}

impl State {
    pub(super) fn fold_giveups(&mut self, e: &Event, k: &Known) {
        match k {
            Known::GiveupRequested(d) => {
                self.giveups.insert(
                    e.id.clone(),
                    Giveup {
                        request: d.clone(),
                        by: e.actor.id.clone(),
                        by_kind: e.actor.kind,
                        since: e.ts,
                        result: None,
                        card: e.re.clone(),
                    },
                );
                while self.giveups.len() > MAX_GIVEUPS {
                    self.giveups.pop_first();
                }
            }
            // Only the host it names answers, and only once.
            Known::GiveupResult(d) => {
                if let Some(re) = &e.re
                    && let Some(g) = self.giveups.get_mut(re)
                    && g.result.is_none()
                    && e.actor.id == format!("host:{}", g.request.host)
                {
                    g.result = Some(d.clone());
                }
            }
            _ => {}
        }
    }
}

impl State {
    /// Whether `card` is a person's yes to deleting the one folder `folder` of `host`, not used
    /// yet (#2797). It says nothing of the folder itself. `real` is a path as the host resolves
    /// it, so a link on the way (a Mac's `/tmp`) says the same folder; `folder` is resolved.
    pub fn card_to_give_up(
        &self,
        card: &str,
        host: &str,
        folder: &str,
        real: &dyn Fn(&str) -> String,
    ) -> Result<CardYes, String> {
        let ask = self
            .asks
            .get(card)
            .ok_or(format!("there is no card {card}"))?;
        let a = match ask {
            // `by` is the agent that answered; a press has none.
            AskState::Answered(a) if a.by.is_none() => a,
            AskState::Answered(_) => {
                return Err(format!(
                    "card {card} was answered by an agent, not a person"
                ));
            }
            AskState::Withdrawn(_) => return Err(format!("card {card} is withdrawn")),
            _ => return Err(format!("card {card} is not answered yet")),
        };
        let label = |o: &str| o.split(" — ").next().unwrap_or(o).to_string();
        let Some(option) = (a.ask.options.iter()).find(|o| **o == a.answer || label(o) == a.answer)
        else {
            return Err(format!(
                "card {card} was not answered with one of its options"
            ));
        };
        let first = words(option).next();
        if !first.is_some_and(|w| YES.contains(&w.as_str())) {
            return Err(format!("card {card} is answered {:?}, not a yes", a.answer));
        }
        if any_of(option, &TAKEN_BACK) {
            return Err(format!("card {card}: {option:?} takes its yes back"));
        }
        let context = a.ask.context.as_deref().unwrap_or_default();
        let lines = || std::iter::once(a.ask.question.as_str()).chain(context.lines());
        if !lines().flat_map(paths).any(|p| real(p) == folder) {
            return Err(format!("card {card} does not name {folder}"));
        }
        // A scratch or kept folder, or a tree on record: with a second one the yes is not clear.
        let kept = |p: &str| {
            ["agent-fleet/tmp/", "/.held/", "/scratchpad", "/tmp/claude-"]
                .iter()
                .any(|part| p.contains(part))
                || self.worktrees.contains_key(&format!("{host}:{p}"))
        };
        let another = |named: &str| {
            let p = real(named);
            p != folder && !p.starts_with(&format!("{folder}/")) && (kept(named) || kept(&p))
        };
        if let Some(p) = lines().flat_map(paths).find(|p| another(p)) {
            return Err(format!("card {card} names another folder too: {p}"));
        }
        let command = |l: &str| l.starts_with("$ ") && paths(l).any(|p| real(p) == folder);
        if !any_of(&a.ask.question, &DELETE)
            && !any_of(option, &DELETE)
            && !context.lines().any(|l| command(l) && any_of(l, &DELETE))
        {
            return Err(format!("card {card} does not ask to delete {folder}"));
        }
        let used = self.giveups.iter().find(|(_, g)| {
            g.card.as_deref() == Some(card) && g.result.as_ref().is_some_and(|r| r.ok)
        });
        if let Some((id, _)) = used {
            return Err(format!("card {card} is used by the give-up {id}"));
        }
        Ok(CardYes {
            question: a.ask.question.clone(),
            answer: a.answer.clone(),
            raised: a.ask.since,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, Envelope};

    #[test]
    fn a_give_up_is_answered_once_by_the_host_it_names() {
        let ev = |kind: ActorKind, by: &str, k: Known| {
            let actor = Actor {
                kind,
                id: by.into(),
            };
            Envelope::new(actor, "p", k).into_event()
        };
        let mut s = State::default();
        let request = GiveupRequested {
            host: "h".into(),
            path: "/w/a".into(),
        };
        let asked = Known::GiveupRequested(request);
        s.apply(&ev(ActorKind::Agent, "agent:other/s/lead", asked));
        let id = s.giveups.keys().next().unwrap().clone();
        for (by, text) in [("host:other", "no"), ("host:h", "yes"), ("host:h", "again")] {
            let answer = GiveupResult {
                ok: true,
                text: text.into(),
            };
            let mut e = ev(ActorKind::Host, by, Known::GiveupResult(answer));
            e.re = Some(id.clone());
            s.apply(&e);
        }
        assert_eq!(s.giveups[&id].result.as_ref().unwrap().text, "yes");
    }
}
