//! Tokens spent (#1721): per day of the answers, one entry for each agent, task or none, and
//! host, with its counts per model and effort. A task's or a team's sum is added up when read.
//! A `tokens.used` event carries a total so far, so the fold keeps the larger number and a
//! report sent again counts nothing twice.

use super::*;
use crate::event::{ModelTokens, TokenBilling, TokenGap, TokensAbove, TokensOffList};
use chrono::NaiveDate;

/// How many days that hold something the state keeps. The log keeps every report.
pub const TOKEN_DAYS: usize = 90;

/// `State.tokens`: the newest `TOKEN_DAYS` days of answers. Counted in days that hold
/// something, not from a clock: a report from a wrong clock takes one place, no more.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Tokens {
    #[serde(default)]
    pub days: BTreeMap<NaiveDate, Vec<TokenEntry>>,
}

/// What one agent spent on one task, or on none, as one host counted it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TokenEntry {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub host: String,
    /// The role its spawn named, kept here as the spawn record goes long before these days do
    /// (#2823).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub models: Vec<TokenCount>,
    /// Why the counts are partial, as of the newest report; empty when they are whole.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub gaps: BTreeSet<TokenGap>,
}

/// One model's counts at one effort. A count that is absent is unknown, never zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TokenCount {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<Billing>,
}

/// `TokenBilling` as the state keeps it: it takes fields it does not know.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Billing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_long: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub above: Vec<Above>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off_list: Vec<OffList>,
}

/// `TokensAbove` as the state keeps it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Above {
    pub prompt_over: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_long: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

/// `TokensOffList` as the state keeps it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OffList {
    pub why: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

impl From<&TokensOffList> for OffList {
    fn from(o: &TokensOffList) -> Self {
        Self {
            why: o.why.clone(),
            input: o.input,
            cache_write: o.cache_write,
            cache_read: o.cache_read,
            output: o.output,
        }
    }
}

impl From<&TokenBilling> for Billing {
    fn from(b: &TokenBilling) -> Self {
        Self {
            cache_write_long: b.cache_write_long,
            above: b.above.iter().map(Above::from).collect(),
            off_list: b.off_list.iter().map(OffList::from).collect(),
        }
    }
}

impl From<&TokensAbove> for Above {
    fn from(a: &TokensAbove) -> Self {
        Self {
            prompt_over: a.prompt_over,
            input: a.input,
            cache_write: a.cache_write,
            cache_write_long: a.cache_write_long,
            cache_read: a.cache_read,
            output: a.output,
        }
    }
}

impl TokenCount {
    fn counts(&self) -> [Option<u64>; 4] {
        [self.input, self.cache_write, self.cache_read, self.output]
    }
}

impl From<&ModelTokens> for TokenCount {
    fn from(m: &ModelTokens) -> Self {
        Self {
            model: m.model.clone(),
            effort: m.effort.clone(),
            input: m.input,
            cache_write: m.cache_write,
            cache_read: m.cache_read,
            output: m.output,
            billing: m.billing.as_ref().map(Billing::from),
        }
    }
}

impl TokenEntry {
    /// Takes `new`'s counts: the larger of each, a known one over an unknown one. `billing`
    /// says something of the counts beside it, so it is the one of the report that holds them
    /// all, the newer of two equal ones, and none when neither does.
    fn keep_larger(&mut self, new: impl IntoIterator<Item = TokenCount>) {
        for n in new {
            let same = |c: &&mut TokenCount| c.model == n.model && c.effort == n.effort;
            match self.models.iter_mut().find(same) {
                Some(c) => {
                    let holds = |a: &TokenCount, b: &TokenCount| {
                        a.counts().into_iter().zip(b.counts()).all(|(a, b)| a >= b)
                    };
                    if holds(&n, c) {
                        c.billing = n.billing.clone();
                    } else if !holds(c, &n) {
                        c.billing = None;
                    }
                    c.input = c.input.max(n.input);
                    c.cache_write = c.cache_write.max(n.cache_write);
                    c.cache_read = c.cache_read.max(n.cache_read);
                    c.output = c.output.max(n.output);
                }
                None => self.models.push(n),
            }
        }
    }
}

/// The entry of `day`'s list for this agent, task and host, made when it has none.
fn entry<'a>(
    day: &'a mut Vec<TokenEntry>,
    agent: &str,
    task: Option<&str>,
    host: &str,
) -> &'a mut TokenEntry {
    let at = day
        .iter()
        .position(|e| e.agent == agent && e.task.as_deref() == task && e.host == host);
    let at = at.unwrap_or_else(|| {
        day.push(TokenEntry {
            agent: agent.into(),
            task: task.map(Into::into),
            host: host.into(),
            ..Default::default()
        });
        day.len() - 1
    });
    &mut day[at]
}

impl Tokens {
    pub(super) fn is_empty(&self) -> bool {
        self.days.is_empty()
    }

    /// Moves what names `from`, an agent or a task, to `to`. By hand, as the generic swap
    /// would leave two entries of one key where `to` already has one.
    pub(super) fn rename(&mut self, from: &str, to: &str) {
        for day in self.days.values_mut() {
            for mut old in std::mem::take(day) {
                if old.agent == from {
                    old.agent = to.into();
                }
                if old.task.as_deref() == Some(from) {
                    old.task = Some(to.into());
                }
                let into = entry(day, &old.agent, old.task.as_deref(), &old.host);
                into.gaps.extend(old.gaps);
                into.keep_larger(old.models);
            }
        }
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
                let role = self
                    .spawn_of(&d.agent)
                    .and_then(|sp| sp.request.role.clone());
                let day = self.tokens.days.entry(d.day).or_default();
                let into = entry(day, &d.agent, e.task.as_deref(), &d.host);
                into.role = role.or(into.role.take());
                into.gaps = d.gaps.iter().copied().collect();
                into.keep_larger(d.models.iter().map(TokenCount::from));
                while self.tokens.days.len() > TOKEN_DAYS {
                    self.tokens.days.pop_first();
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, TokensUsed};

    fn report(
        agent: &str,
        task: Option<&str>,
        day: &str,
        effort: Option<&str>,
        output: Option<u64>,
        gaps: &[TokenGap],
    ) -> Event {
        let e = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TokensUsed(TokensUsed {
                host: "h".into(),
                agent: format!("agent:h/s/{agent}"),
                day: day.parse().unwrap(),
                models: vec![ModelTokens {
                    model: "m".into(),
                    effort: effort.map(Into::into),
                    input: None,
                    cache_write: None,
                    cache_read: None,
                    output,
                    billing: None,
                }],
                gaps: gaps.to_vec(),
            }),
        );
        match task {
            Some(t) => e.task(t),
            None => e,
        }
        .into_event()
    }

    fn used(task: Option<&str>, day: &str, output: Option<u64>) -> Event {
        report("a", task, day, None, output, &[])
    }

    /// `(agent, task, effort, output)`.
    type Row = (String, Option<String>, Option<String>, Option<u64>);

    /// Every count of a day.
    fn counts(s: &State, day: &str) -> Vec<Row> {
        let day: NaiveDate = day.parse().unwrap();
        let mut out = vec![];
        for e in s.tokens.days.get(&day).into_iter().flatten() {
            let agent = e.agent.rsplit('/').next().unwrap();
            for c in &e.models {
                out.push((agent.into(), e.task.clone(), c.effort.clone(), c.output));
            }
        }
        out
    }

    const D: &str = "2026-12-24";

    fn row(agent: &str, task: Option<&str>, effort: Option<&str>, output: u64) -> Row {
        (
            agent.into(),
            task.map(Into::into),
            effort.map(Into::into),
            Some(output),
        )
    }

    #[test]
    fn a_total_never_goes_down_and_a_resend_adds_nothing() {
        let mut s = State::default();
        for n in [Some(10), Some(30), Some(30), Some(5), None] {
            s.apply(&used(Some("task:p/1"), D, n));
        }
        assert_eq!(counts(&s, D), [row("a", Some("task:p/1"), None, 30)]);
        let c = &s.tokens.days[&D.parse().unwrap()][0].models[0];
        assert_eq!(c.input, None, "unknown stays unknown, not zero");
    }

    #[test]
    fn each_agent_and_each_effort_of_a_task_is_counted_apart() {
        let mut s = State::default();
        let t = Some("task:p/1");
        s.apply(&report("a", t, D, Some("high"), Some(5), &[]));
        s.apply(&report("a", t, D, Some("low"), Some(2), &[]));
        s.apply(&report("b", t, D, Some("high"), Some(3), &[]));
        s.apply(&report("b", None, D, None, Some(1), &[]));
        assert_eq!(
            counts(&s, D),
            [
                row("a", t, Some("high"), 5),
                row("a", t, Some("low"), 2),
                row("b", t, Some("high"), 3),
                row("b", None, None, 1),
            ]
        );
    }

    #[test]
    fn the_newest_report_says_the_gaps() {
        let mut s = State::default();
        let gaps = |s: &State| s.tokens.days[&D.parse().unwrap()][0].gaps.clone();
        s.apply(&report("a", None, D, None, Some(1), &[TokenGap::Unread]));
        assert_eq!(gaps(&s), BTreeSet::from([TokenGap::Unread]));
        s.apply(&used(None, D, Some(2)));
        assert!(gaps(&s).is_empty());
    }

    #[test]
    fn the_newest_days_that_hold_something_stay_whatever_a_clock_says() {
        let mut s = State::default();
        let first: NaiveDate = "2026-01-01".parse().unwrap();
        let day = |n: u64| (first + chrono::Days::new(n)).to_string();
        for n in 0..TOKEN_DAYS as u64 {
            s.apply(&used(None, &day(n), Some(1)));
        }
        let mut wrong = used(None, "2030-01-01", Some(1));
        wrong.ts = "2030-01-01T00:00:00Z".parse().unwrap();
        s.apply(&wrong);
        // It took one place: the oldest day, and no other.
        assert_eq!(s.tokens.days.len(), TOKEN_DAYS);
        assert!(counts(&s, &day(0)).is_empty());
        assert_eq!(counts(&s, &day(1)).len(), 1);
        // Right reports are still taken, and a dropped day does not come back.
        s.apply(&used(None, &day(TOKEN_DAYS as u64), Some(1)));
        assert_eq!(counts(&s, &day(TOKEN_DAYS as u64)).len(), 1);
        s.apply(&used(None, &day(0), Some(1)));
        assert!(counts(&s, &day(0)).is_empty());
    }

    #[test]
    fn only_the_host_it_names_is_folded() {
        let mut e = used(None, D, Some(1));
        e.actor.id = "host:other".into();
        let mut s = State::default();
        s.apply(&e);
        assert!(s.tokens.is_empty());
    }

    #[test]
    fn a_rename_moves_the_counts_and_keeps_what_the_new_id_holds() {
        let mut s = State::default();
        s.apply(&used(Some("task:p/old"), D, Some(9)));
        s.apply(&used(Some("task:p/new"), D, Some(4)));
        s.tokens.rename("task:p/old", "task:p/new");
        s.tokens.rename("agent:h/s/a", "agent:h/s/b");
        assert_eq!(counts(&s, D), [row("b", Some("task:p/new"), None, 9)]);
    }

    fn billed(output: u64, billing: serde_json::Value) -> Event {
        let mut e = used(None, D, Some(output));
        let mut v = serde_json::to_value(&e.body).unwrap();
        v["data"]["models"][0]["billing"] = billing;
        e.body = serde_json::from_value(v).unwrap();
        e
    }

    fn billing(s: &State) -> Option<Billing> {
        s.tokens.days[&D.parse().unwrap()][0].models[0]
            .billing
            .clone()
    }

    #[test]
    fn what_a_price_needs_stays_with_the_counts_it_speaks_of() {
        let full = serde_json::json!({
            "cache_write_long": 4,
            "above": [{ "prompt_over": 100000, "output": 0 }],
            "off_list": [{ "why": "fast", "output": 3 }, { "why": "a-later-word", "input": 1 }],
        });
        let mut s = State::default();
        s.apply(&billed(10, full));
        let kept = billing(&s).unwrap();
        assert_eq!(kept.cache_write_long, Some(4));
        assert_eq!(kept.above[0].prompt_over, 100_000);
        assert_eq!(kept.above[0].output, Some(0));
        let off: Vec<_> = kept
            .off_list
            .iter()
            .map(|o| (o.why.as_str(), o.input, o.output))
            .collect();
        assert_eq!(
            off,
            [("fast", None, Some(3)), ("a-later-word", Some(1), None)]
        );
        // A stale resend with a smaller total and nothing about the price.
        s.apply(&used(None, D, Some(5)));
        assert_eq!(billing(&s), Some(kept));
        // A larger total from a host that says nothing about the price, as one rolled back.
        s.apply(&used(None, D, Some(20)));
        assert_eq!(billing(&s), None);
        s.apply(&billed(
            30,
            serde_json::json!({ "off_list": [{ "why": "batch" }] }),
        ));
        assert_eq!(billing(&s).unwrap().off_list[0].why, "batch");
    }

    /// The event refuses a field it does not know; the state, which a newer binary may have
    /// written, takes it.
    #[test]
    fn a_later_field_is_refused_in_the_event_and_passed_over_in_the_state() {
        let later = serde_json::json!({
            "later": 1,
            "above": [{ "prompt_over": 1, "later": 1 }],
            "off_list": [{ "why": "w", "later": 1 }],
        });
        assert!(serde_json::from_value::<TokenBilling>(later.clone()).is_err());
        assert!(serde_json::from_value::<Billing>(later).is_ok());
        let old = serde_json::json!({ "model": "m", "output": 1 });
        let count: TokenCount = serde_json::from_value(old).unwrap();
        assert_eq!(count.billing, None);
    }

    /// The wire rule: an unknown field in the event is refused, also inside its counts.
    #[test]
    fn a_count_with_an_unknown_field_is_refused() {
        let ok = serde_json::json!({ "model": "m", "output": 1 });
        assert!(serde_json::from_value::<ModelTokens>(ok).is_ok());
        let extra = serde_json::json!({ "model": "m", "reasoning": 1 });
        assert!(serde_json::from_value::<ModelTokens>(extra).is_err());
    }

    #[test]
    fn an_old_snapshot_loads_and_an_empty_count_is_left_out() {
        let json = serde_json::to_string(&State::default()).unwrap();
        assert!(!json.contains("\"tokens\""));
        let old: State = serde_json::from_str(&json).unwrap();
        assert!(old.tokens.is_empty());
    }
}
