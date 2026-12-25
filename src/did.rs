//! What the fleet did (#2008), read off the log: PRs merged, PRs sent back before the merge, the
//! time from the first `READY` to the merge, and the questions that went to a lead or to the
//! operator. Pure, like the reducer: no I/O, no clock. A `Tally` only grows, so a reader adds
//! what the log got since it last looked. One fact counts once, and a renamed lead is one lead.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::agent_id::short;
use crate::event::{ActorKind, Body, COORDINATOR, Event, Known, Level, PrPhase};
use crate::stats::Dist;

/// The event types a `Tally` reads: a reader of the log asks for these and no others.
pub const TYPES: [&str; 7] = [
    "agent.renamed",
    "agent.role",
    "ask.raised",
    "merge.done",
    "msg.sent",
    "pr.state",
    "review.posted",
];

/// `agent.renamed` of this rule gives a successor the name its predecessor had: the name stays
/// the same lead, so nothing moves.
const SUCCEED: &str = crate::state::SUCCEED;

#[derive(Debug, Default, Clone)]
struct Pr {
    /// The first `READY` an agent told for it.
    ready: Option<DateTime<Utc>>,
    merged: Option<DateTime<Utc>>,
    /// The first sign that it was reviewed: a `CHANGES`, a posted review or a merge by the fleet.
    reviewed: Option<DateTime<Utc>>,
    sent_back: bool,
}

impl Pr {
    fn saw(&mut self, at: DateTime<Utc>) {
        self.reviewed = Some(self.reviewed.map_or(at, |r| r.min(at)));
    }

    fn done(&mut self, at: DateTime<Utc>) {
        self.merged = Some(self.merged.map_or(at, |m| m.min(at)));
    }
}

/// One question: its day and whom it was for, `None` the operator.
#[derive(Debug, Clone)]
struct Asked {
    day: NaiveDate,
    lead: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct Tally {
    /// By `owner/repo` in lower case and number.
    prs: BTreeMap<(String, u64), Pr>,
    asked: Vec<Asked>,
    /// The agents declared a lead or named as one, under the name they have now.
    leads: BTreeSet<String>,
    /// Who holds the root coordinator's role: what the role name `coordinator` means.
    root: Option<String>,
}

impl Tally {
    fn pr(&mut self, repo: &str, pr: u64) -> &mut Pr {
        self.prs.entry((repo.to_ascii_lowercase(), pr)).or_default()
    }

    /// Events are added in log order.
    pub fn add(&mut self, e: &Event) {
        let Body::Known(k) = &e.body else { return };
        let person = e.actor.kind != ActorKind::Host;
        match k {
            Known::MsgSent(m) if person => {
                let is = |kind: &str| m.kind.eq_ignore_ascii_case(kind);
                if is("ASK") || is("QUESTION") {
                    // The card the hub makes of a question is counted as `ask.raised`.
                    if !m.text.contains(crate::asklog::CARD_MARK) {
                        self.told(e, &m.to);
                    }
                    return;
                }
                if !is("READY") && !is("CHANGES") {
                    return;
                }
                let Some((repo, n)) = crate::state::pr::pr_of(&m.reference, &m.text) else {
                    return;
                };
                let at = e.ts;
                if is("READY") {
                    if e.actor.kind == ActorKind::Agent {
                        self.pr(&repo, n).ready.get_or_insert(at);
                    }
                } else {
                    let pr = self.pr(&repo, n);
                    pr.sent_back = true;
                    pr.saw(at);
                }
            }
            Known::ReviewPosted(r) => self.pr(&r.repo, r.pr).saw(e.ts),
            // No commit: `merge` found the PR closed.
            Known::MergeDone(d) if d.commit.is_some() => {
                let pr = self.pr(&d.repo, d.pr);
                pr.done(e.ts);
                pr.saw(e.ts);
            }
            // Merged on GitHub itself: nothing says it was reviewed.
            Known::PrState(s) if s.state == PrPhase::Merged => self.pr(&s.repo, s.pr).done(e.ts),
            Known::AskRaised(a) if e.actor.kind == ActorKind::Agent => self.asked.push(Asked {
                day: e.ts.date_naive(),
                lead: a.addressee.clone(),
            }),
            Known::AgentRole(r) => {
                match r.level {
                    Some(Level::Implementer) | None => {}
                    Some(level) => {
                        self.leads.insert(r.agent.clone());
                        if level == Level::RootCoordinator {
                            self.root = Some(r.agent.clone());
                        }
                    }
                }
                self.leads.extend(r.lead.clone());
            }
            Known::AgentRenamed(r) if r.rule != SUCCEED => {
                if let Some(from) = &r.from {
                    self.rename(from, &r.agent);
                }
            }
            _ => {}
        }
    }

    /// A question told to a lead by one who is none: an implementer's.
    fn told(&mut self, e: &Event, to: &str) {
        if self.leads.contains(&e.actor.id) {
            return;
        }
        let to = match &self.root {
            Some(root) if to == COORDINATOR => root,
            _ => to,
        };
        if to == COORDINATOR || self.leads.contains(to) {
            self.asked.push(Asked {
                day: e.ts.date_naive(),
                lead: Some(to.to_string()),
            });
        }
    }

    fn rename(&mut self, from: &str, to: &str) {
        for lead in self.asked.iter_mut().filter_map(|a| a.lead.as_mut()) {
            if lead == from {
                *lead = to.to_string();
            }
        }
        if self.leads.remove(from) {
            self.leads.insert(to.to_string());
        }
        if self.root.as_deref() == Some(from) {
            self.root = Some(to.to_string());
        }
    }

    pub fn report(&self, now: DateTime<Utc>) -> Report {
        let day = |at: DateTime<Utc>| at.date_naive();
        let prs: Vec<Done> = self
            .prs
            .iter()
            .filter(|(_, p)| p.merged.is_some() || p.reviewed.is_some())
            .map(|((repo, pr), p)| Done {
                repo: repo.clone(),
                pr: *pr,
                merged: p.merged.map(day),
                ready_min: p
                    .ready
                    .zip(p.merged)
                    .filter(|(ready, merged)| ready <= merged)
                    .map(|(ready, merged)| (merged - ready).num_minutes() as u64),
                reviewed: p.reviewed.map(day),
                sent_back: p.sent_back,
            })
            .collect();
        let mut asked: BTreeMap<(NaiveDate, Option<&str>), u64> = BTreeMap::new();
        for a in &self.asked {
            *asked.entry((a.day, a.lead.as_deref())).or_default() += 1;
        }
        let first = |to_lead: bool| {
            self.asked
                .iter()
                .filter(|a| a.lead.is_some() == to_lead)
                .map(|a| a.day)
                .min()
        };
        Report {
            today: now.date_naive(),
            since: Since {
                merges: prs.iter().filter_map(|p| p.merged).min(),
                reviews: prs.iter().filter_map(|p| p.reviewed).min(),
                asked_operator: first(false),
                asked_leads: first(true),
            },
            prs,
            questions: asked
                .into_iter()
                .map(|((day, lead), n)| Questions {
                    day,
                    lead: lead.map(String::from),
                    n,
                })
                .collect(),
        }
    }
}

/// `GET /did` and `agent-fleet stats --did`. The days are UTC.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub today: NaiveDate,
    /// The day each number is first recorded; absent where the log has none.
    pub since: Since,
    /// The PRs merged or reviewed.
    pub prs: Vec<Done>,
    /// By day and whom they were for.
    pub questions: Vec<Questions>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Since {
    pub merges: Option<NaiveDate>,
    pub reviews: Option<NaiveDate>,
    pub asked_operator: Option<NaiveDate>,
    pub asked_leads: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Done {
    pub repo: String,
    pub pr: u64,
    pub merged: Option<NaiveDate>,
    /// Minutes from the first `READY` to the merge.
    pub ready_min: Option<u64>,
    pub reviewed: Option<NaiveDate>,
    /// It got at least one `CHANGES`.
    pub sent_back: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Questions {
    pub day: NaiveDate,
    /// `None`: the operator.
    pub lead: Option<String>,
    pub n: u64,
}

/// Whether a day is in a period.
type Within<'a> = &'a dyn Fn(NaiveDate) -> bool;

/// The same numbers over the last 7 and 30 days, today counted, and all of the log.
pub fn render(r: &Report) -> String {
    let periods = [
        ("7 days", Some(7)),
        ("30 days", Some(30)),
        ("all time", None),
    ]
    .map(|(name, days): (&str, Option<u64>)| {
        let start = days.map(|n| r.today - chrono::Days::new(n - 1));
        (name, move |d: NaiveDate| start.is_none_or(|s| d >= s))
    });
    let mut out = format!("{:<28}", "what the fleet did");
    for (name, _) in &periods {
        out.push_str(&format!("{name:>10}"));
    }
    out.push('\n');
    let mut row = |label: &str, of: &dyn Fn(Within) -> String| {
        out.push_str(&format!("{label:<28}"));
        for (_, within) in &periods {
            out.push_str(&format!("{:>10}", of(within)));
        }
        out.push('\n');
    };
    let merged = |within: Within| -> Vec<&Done> {
        r.prs
            .iter()
            .filter(|p| p.merged.is_some_and(within))
            .collect()
    };
    let reviewed = |within: Within| -> Vec<&Done> {
        r.prs
            .iter()
            .filter(|p| p.reviewed.is_some_and(within))
            .collect()
    };
    let asked = |within: &dyn Fn(NaiveDate) -> bool, lead: &dyn Fn(Option<&str>) -> bool| -> u64 {
        r.questions
            .iter()
            .filter(|q| within(q.day) && lead(q.lead.as_deref()))
            .map(|q| q.n)
            .sum()
    };
    let ready =
        |within: Within| Dist::of(merged(within).iter().filter_map(|p| p.ready_min).collect());
    row("PRs merged", &|w| merged(w).len().to_string());
    row("reviewed PRs", &|w| reviewed(w).len().to_string());
    row("  of them sent back", &|w| {
        reviewed(w)
            .iter()
            .filter(|p| p.sent_back)
            .count()
            .to_string()
    });
    row("READY to merged, p50 min", &|w| ready(w).p50.to_string());
    row("READY to merged, p90 min", &|w| ready(w).p90.to_string());
    row("questions to you", &|w| {
        asked(w, &|l| l.is_none()).to_string()
    });
    row("questions to a lead", &|w| {
        asked(w, &|l| l.is_some()).to_string()
    });
    let leads: BTreeSet<&str> = r
        .questions
        .iter()
        .filter_map(|q| q.lead.as_deref())
        .collect();
    for lead in leads {
        row(&format!("  {}", short(lead)), &|w| {
            asked(w, &|l| l == Some(lead)).to_string()
        });
    }
    let since = |label: &str, day: Option<NaiveDate>| {
        day.map_or_else(String::new, |d| format!("  {label} {d}\n"))
    };
    out.push_str("recorded since:\n");
    out.push_str(&since("merges", r.since.merges));
    out.push_str(&since("reviews", r.since.reviews));
    out.push_str(&since("questions to you", r.since.asked_operator));
    out.push_str(&since("questions to a lead", r.since.asked_leads));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAD: &str = "agent:h/s/lead";
    const WORKER: &str = "agent:h/s/worker";

    fn event(n: u32, day: u32, kind: &str, actor: &str, body: serde_json::Value) -> Event {
        let mut v = serde_json::json!({
            "id": format!("01J{n:023}"), "v": 1, "ts": format!("2026-03-{day:02}T10:{n:02}:00Z"),
            "actor": {"kind": kind, "id": actor}, "project": "p",
        });
        v.as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    fn tell(n: u32, day: u32, from: &str, to: &str, kind: &str, text: &str) -> Event {
        let body = serde_json::json!({"type": "msg.sent",
            "data": {"to": to, "kind": kind, "ref": "o/r#1", "text": text}});
        event(n, day, "agent", from, body)
    }

    fn role(n: u32, agent: &str, level: &str) -> Event {
        let body = serde_json::json!({"type": "agent.role",
            "data": {"agent": agent, "level": level}});
        event(n, 1, "host", "host:h", body)
    }

    fn tally(events: Vec<Event>) -> Report {
        let mut t = Tally::default();
        for e in &events {
            assert!(matches!(e.body, Body::Known(_)), "{e:?}");
            t.add(e);
        }
        t.report("2026-03-20T12:00:00Z".parse().unwrap())
    }

    /// A PR told ready twice, sent back twice, merged by the fleet and then seen merged on
    /// GitHub is one of each. One merged on GitHub alone was not reviewed here, and a closed one
    /// is not merged.
    #[test]
    fn one_fact_counts_once() {
        let done = |n, pr, commit: serde_json::Value| {
            let body = serde_json::json!({"type": "merge.done",
                "data": {"repo": "O/R", "pr": pr, "sha": "a".repeat(40), "commit": commit}});
            event(n, 3, "agent", LEAD, body)
        };
        let seen = |n, pr| {
            let body = serde_json::json!({"type": "pr.state",
                "data": {"repo": "o/r", "pr": pr, "state": "merged"}});
            event(n, 4, "host", "host:h", body)
        };
        let r = tally(vec![
            tell(1, 2, WORKER, LEAD, "READY", "ready"),
            tell(2, 2, LEAD, WORKER, "CHANGES", "one"),
            tell(3, 2, WORKER, LEAD, "READY", "again"),
            tell(4, 2, LEAD, WORKER, "CHANGES", "two"),
            done(5, 1, "c".repeat(40).into()),
            seen(6, 1),
            seen(7, 2),
            seen(8, 2),
            done(9, 3, serde_json::Value::Null),
        ]);
        let got: Vec<_> = r
            .prs
            .iter()
            .map(|p| (p.pr, p.merged.is_some(), p.reviewed.is_some(), p.sent_back))
            .collect();
        assert_eq!(got, [(1, true, true, true), (2, true, false, false)]);
        // From the first READY, a day before.
        assert_eq!(r.prs[0].ready_min, Some(24 * 60 + 4));
        assert_eq!(r.since.merges, r.prs[0].merged);
    }

    #[test]
    fn questions_go_to_a_lead_or_the_operator_and_a_renamed_lead_is_one() {
        let ask = |n, to: Option<&str>| {
            let mut data = serde_json::json!({"question": "?", "options": []});
            if let Some(to) = to {
                data["addressee"] = to.into();
            }
            event(
                n,
                6,
                "agent",
                WORKER,
                serde_json::json!({"type": "ask.raised", "data": data}),
            )
        };
        let renamed = {
            let body = serde_json::json!({"type": "agent.renamed", "data": {
                "agent": "agent:h/s/boss", "pane": "1", "from": LEAD, "rule": "rename"}});
            event(20, 7, "host", "host:h", body)
        };
        let r = tally(vec![
            role(1, LEAD, "implementation-lead"),
            role(2, "agent:h/s/root", "root-coordinator"),
            tell(3, 5, WORKER, LEAD, "ASK", "which?"),
            tell(4, 5, WORKER, COORDINATOR, "QUESTION", "and?"),
            // Not an implementer's, not to a lead, and the tell of a card.
            tell(5, 5, LEAD, "agent:h/s/root", "ASK", "a lead's own"),
            tell(6, 5, WORKER, "agent:h/s/peer", "ASK", "a peer"),
            tell(
                7,
                5,
                WORKER,
                LEAD,
                "ASK",
                &format!("x {}", crate::asklog::CARD_MARK),
            ),
            ask(8, None),
            ask(9, Some(LEAD)),
            renamed,
            tell(21, 8, WORKER, "agent:h/s/boss", "ASK", "later"),
        ]);
        let got: Vec<_> = r
            .questions
            .iter()
            .map(|q| (q.day.format("%d").to_string(), q.lead.as_deref(), q.n))
            .collect();
        let day = |d: &str| d.to_string();
        assert_eq!(
            got,
            [
                (day("05"), Some("agent:h/s/boss"), 1),
                (day("05"), Some("agent:h/s/root"), 1),
                (day("06"), None, 1),
                (day("06"), Some("agent:h/s/boss"), 1),
                (day("08"), Some("agent:h/s/boss"), 1),
            ]
        );
        let text = render(&r);
        assert!(
            text.contains("questions to a lead                  0         4         4\n"),
            "{text}"
        );
        assert!(
            text.contains("questions to you                     0         1         1\n"),
            "{text}"
        );
    }
}
