//! Tokens spent (#1721): per task, or per agent with none, per day and host, per model.
//! A `tokens.used` event carries a total so far, so the fold keeps the larger number and a
//! report sent again counts nothing twice.

use super::*;
use crate::event::{TokenCounts, TokenGap};
use chrono::NaiveDate;

/// How many days of answers the state holds. The log keeps every report.
pub const TOKEN_DAYS: i64 = 90;

/// `State.tokens`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Tokens {
    /// Days before this one are dropped and no longer taken: a late report of a dropped day
    /// must not start its count again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<NaiveDate>,
    /// By task id, or by agent id for what was spent with no task.
    #[serde(default)]
    pub owners: BTreeMap<String, TokenOwner>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TokenOwner {
    /// The agent the newest report names; its lead chain says whose team spent this.
    #[serde(default)]
    pub agent: String,
    /// By the day of the answers, then by the host that counted them.
    #[serde(default)]
    pub days: BTreeMap<NaiveDate, BTreeMap<String, TokenDay>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TokenDay {
    /// By model name. A count that is absent is unknown, never zero.
    #[serde(default)]
    pub models: BTreeMap<String, TokenCounts>,
    /// Why the counts are partial, as of the newest report; empty when they are whole.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub gaps: BTreeSet<TokenGap>,
}

/// The larger of each count; a known one over an unknown one.
fn keep_larger(have: &mut TokenCounts, new: &TokenCounts) {
    have.input = have.input.max(new.input);
    have.cache_write = have.cache_write.max(new.cache_write);
    have.cache_read = have.cache_read.max(new.cache_read);
    have.output = have.output.max(new.output);
}

impl Tokens {
    pub(super) fn is_empty(&self) -> bool {
        self.from.is_none() && self.owners.is_empty()
    }

    /// Moves what `from` names to `to`: an owner's key and the agent an owner names. By hand,
    /// as the generic swap would overwrite what `to` already holds.
    pub(super) fn rename(&mut self, from: &str, to: &str) {
        if let Some(old) = self.owners.remove(from) {
            let into = self.owners.entry(to.to_string()).or_default();
            into.agent = old.agent;
            for (day, hosts) in old.days {
                for (host, d) in hosts {
                    let have = into.days.entry(day).or_default().entry(host).or_default();
                    have.gaps.extend(d.gaps);
                    for (model, c) in d.models {
                        keep_larger(have.models.entry(model).or_default(), &c);
                    }
                }
            }
        }
        for o in self.owners.values_mut().filter(|o| o.agent == from) {
            o.agent = to.to_string();
        }
    }

    /// Drops the days older than `from`, once per day it advances.
    fn drop_before(&mut self, from: NaiveDate) {
        if self.from.is_some_and(|f| f >= from) {
            return;
        }
        self.from = Some(from);
        self.owners.retain(|_, o| {
            o.days.retain(|day, _| *day >= from);
            !o.days.is_empty()
        });
    }
}

impl State {
    /// The fold of the events only the token counts read. `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_tokens(&mut self, e: &Event, k: &Known) {
        match k {
            // Only the host it names may report what it counted.
            Known::TokensUsed(d)
                if e.actor.kind != crate::event::ActorKind::Host
                    || e.actor.id != format!("host:{}", d.host) => {}
            Known::TokensUsed(d) => {
                let today = e.ts.date_naive();
                self.tokens
                    .drop_before(today - chrono::Duration::days(TOKEN_DAYS));
                // A day further ahead than any clock's offset would outlive the age limit.
                let too_old = self.tokens.from.is_some_and(|f| d.day < f);
                if too_old || d.day > today + chrono::Duration::days(1) {
                    return;
                }
                let owner = e.task.clone().unwrap_or_else(|| d.agent.clone());
                let owner = self.tokens.owners.entry(owner).or_default();
                owner.agent = d.agent.clone();
                let day = owner
                    .days
                    .entry(d.day)
                    .or_default()
                    .entry(d.host.clone())
                    .or_default();
                day.gaps = d.gaps.iter().copied().collect();
                for m in &d.models {
                    keep_larger(day.models.entry(m.model.clone()).or_default(), &m.counts);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, ModelTokens, TokensUsed};

    fn used(task: Option<&str>, day: &str, output: Option<u64>, gaps: &[TokenGap]) -> Event {
        let e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TokensUsed(TokensUsed {
                host: "h".into(),
                agent: "agent:h/s/a".into(),
                day: day.parse().unwrap(),
                models: vec![ModelTokens {
                    model: "m".into(),
                    counts: TokenCounts {
                        output,
                        ..Default::default()
                    },
                }],
                gaps: gaps.to_vec(),
            }),
        );
        let mut e = match task {
            Some(t) => e.task(t),
            None => e,
        }
        .into_event();
        e.ts = "2026-12-24T12:00:00Z".parse().unwrap();
        e
    }

    fn output(s: &State, owner: &str, day: &str) -> Option<u64> {
        let day: NaiveDate = day.parse().unwrap();
        s.tokens.owners.get(owner)?.days.get(&day)?["h"].models["m"].output
    }

    #[test]
    fn a_total_never_goes_down_and_a_resend_adds_nothing() {
        let d = "2026-12-24";
        let mut s = State::default();
        for n in [Some(10), Some(30), Some(30), Some(5), None] {
            s.apply(&used(Some("task:p/1"), d, n, &[]));
        }
        assert_eq!(output(&s, "task:p/1", d), Some(30));
        let c = &s.tokens.owners["task:p/1"].days[&d.parse().unwrap()]["h"].models["m"];
        assert_eq!(c.input, None, "unknown stays unknown, not zero");
    }

    #[test]
    fn without_a_task_the_agent_owns_it_and_the_newest_report_says_the_gaps() {
        let d = "2026-12-24";
        let mut s = State::default();
        s.apply(&used(None, d, Some(1), &[TokenGap::Unread]));
        let gaps = |s: &State| {
            s.tokens.owners["agent:h/s/a"].days[&d.parse().unwrap()]["h"]
                .gaps
                .clone()
        };
        assert_eq!(gaps(&s), BTreeSet::from([TokenGap::Unread]));
        s.apply(&used(None, d, Some(2), &[]));
        assert!(gaps(&s).is_empty());
    }

    #[test]
    fn days_past_the_age_limit_go_and_do_not_come_back() {
        let mut s = State::default();
        s.apply(&used(Some("task:p/1"), "2026-09-30", Some(7), &[]));
        let mut later = used(Some("task:p/2"), "2026-12-30", Some(1), &[]);
        later.ts = "2026-12-30T12:00:00Z".parse().unwrap();
        s.apply(&later);
        assert!(!s.tokens.owners.contains_key("task:p/1"));
        // A late report with an older clock does not start the dropped day again.
        s.apply(&used(Some("task:p/1"), "2026-09-30", Some(7), &[]));
        // Nor is a day in the future taken.
        s.apply(&used(Some("task:p/3"), "2027-01-30", Some(7), &[]));
        assert_eq!(s.tokens.owners.len(), 1);
    }

    #[test]
    fn only_the_host_it_names_is_folded() {
        let mut e = used(None, "2026-12-24", Some(1), &[]);
        e.actor.id = "host:other".into();
        let mut s = State::default();
        s.apply(&e);
        assert!(s.tokens.is_empty());
    }

    #[test]
    fn a_rename_moves_the_counts_and_keeps_what_the_new_id_holds() {
        let d = "2026-12-24";
        let mut s = State::default();
        s.apply(&used(Some("task:p/old"), d, Some(9), &[]));
        s.apply(&used(Some("task:p/new"), d, Some(4), &[]));
        s.tokens.rename("task:p/old", "task:p/new");
        s.tokens.rename("agent:h/s/a", "agent:h/s/b");
        assert_eq!(output(&s, "task:p/new", d), Some(9));
        assert_eq!(s.tokens.owners.len(), 1);
        assert_eq!(s.tokens.owners["task:p/new"].agent, "agent:h/s/b");
    }

    #[test]
    fn an_old_snapshot_loads_and_an_empty_count_is_left_out() {
        let json = serde_json::to_string(&State::default()).unwrap();
        assert!(!json.contains("\"tokens\""));
        let old: State = serde_json::from_str(&json).unwrap();
        assert!(old.tokens.is_empty());
    }
}
