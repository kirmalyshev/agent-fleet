//! Asks: an ask's state and its transition table, its wire maps, and the lead-level inbox.

use super::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ask {
    #[serde(default)]
    pub project: String,
    pub task: Option<String>,
    pub by: String,
    pub question: String,
    pub options: Vec<String>,
    pub recommendation: Option<String>,
    pub context: Option<String>,
    /// A host's escalation (#567): `<cause>@<host>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// `ask.raised`'s `note_options` (#1239).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_options: Vec<String>,
    /// `ask.raised`'s `not_urgent` (#1239).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_urgent: bool,
    /// `ask.raised`'s `lead` (#1252).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// `ask.raised`'s `reference` (#1252).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub since: DateTime<Utc>,
}

/// An ask the operator answered on the board, and how far the answer got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Answered {
    pub ask: Ask,
    pub answer: String,
    pub approve: bool,
    /// For an approval: the exact question text it applies to.
    pub approves: Option<String>,
    /// The `msg.sent` that carries the answer to the asker.
    pub msg: String,
    pub at: DateTime<Utc>,
    /// When the host saw the asker take the message; `None` while it is only sent.
    pub acked: Option<DateTime<Utc>>,
}

/// An ask withdrawn unanswered (`ask.withdrawn`): it decided nothing, so it is kept for the
/// record alone — who wrote it and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Withdrawn {
    pub ask: Ask,
    pub reason: String,
    /// The actor that wrote the `ask.withdrawn`.
    pub by: String,
    pub at: DateTime<Utc>,
}

/// An `ask.raised` and how far it got, as one state. The wire writes the three as the
/// `asks`/`answers`/`withdrawn` maps it always had.
#[derive(Debug, Clone, PartialEq)]
pub enum AskState {
    /// Open on the board.
    Open(Ask),
    /// The operator answered; `acked` flips when the asker's host saw it take the tell.
    Answered(Answered),
    /// Withdrawn unanswered: the record alone.
    Withdrawn(Withdrawn),
}

/// What may move an ask: the `ask.answered`/`ask.withdrawn` bodies, or a `msg.delivered` of
/// the answer's own tell (`msg` is its event id).
pub enum AskMove<'a> {
    Answered {
        d: &'a crate::event::AskAnswered,
        at: DateTime<Utc>,
    },
    Withdrawn {
        reason: &'a str,
        by: &'a str,
        at: DateTime<Utc>,
    },
    Delivered {
        msg: &'a str,
        at: DateTime<Utc>,
    },
}

impl AskState {
    /// The transition table; `None`: refused — a withdrawn ask moves no more. An answered one
    /// takes a new answer (it replaces the old and waits for its own tell's ack) or the one
    /// `msg.delivered` of its own tell that flips the ack.
    pub fn next(&self, e: &AskMove) -> Option<AskState> {
        match (self, e) {
            (
                AskState::Open(ask) | AskState::Answered(Answered { ask, .. }),
                AskMove::Answered { d, at },
            ) => Some(AskState::Answered(Answered {
                ask: ask.clone(),
                answer: d.answer.clone(),
                approve: d.approve,
                approves: d.approves.clone(),
                msg: d.msg.clone(),
                at: *at,
                acked: None,
            })),
            (AskState::Open(ask), AskMove::Withdrawn { reason, by, at }) => {
                Some(AskState::Withdrawn(Withdrawn {
                    ask: ask.clone(),
                    reason: (*reason).into(),
                    by: (*by).into(),
                    at: *at,
                }))
            }
            (AskState::Answered(a), AskMove::Delivered { msg, at })
                if a.msg == *msg && a.acked.is_none() =>
            {
                let mut a = a.clone();
                a.acked = Some(*at);
                Some(AskState::Answered(a))
            }
            _ => None,
        }
    }

    /// The ask itself, however far it got.
    #[cfg(test)]
    pub fn ask(&self) -> &Ask {
        match self {
            AskState::Open(a) => a,
            AskState::Answered(a) => &a.ask,
            AskState::Withdrawn(w) => &w.ask,
        }
    }

    /// While it is still open.
    pub fn open(&self) -> Option<&Ask> {
        match self {
            AskState::Open(a) => Some(a),
            _ => None,
        }
    }

    /// The answer record, once there is one.
    #[cfg(test)]
    pub fn answered(&self) -> Option<&Answered> {
        match self {
            AskState::Answered(a) => Some(a),
            _ => None,
        }
    }

    /// The withdrawal record, once there is one.
    #[cfg(test)]
    pub fn withdrawal(&self) -> Option<&Withdrawn> {
        match self {
            AskState::Withdrawn(w) => Some(w),
            _ => None,
        }
    }
}

// `State.asks` on the wire: the three maps it always was, so an older peer and a rollback
// read them; one enum inside. `//`, not `///`: flattened, a doc comment here would describe
// the whole `/state`.
#[derive(Default, Serialize, Deserialize, JsonSchema)]
pub struct AskWire {
    /// Open asks by the id of their `ask.raised`.
    pub asks: BTreeMap<String, Ask>,
    /// Asks answered on the board; kept for 24 h after the ack.
    #[serde(default)]
    pub answers: BTreeMap<String, Answered>,
    /// Asks withdrawn; kept for 24 h.
    #[serde(default)]
    pub withdrawn: BTreeMap<String, Withdrawn>,
}

pub mod ask_wire {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        asks: &BTreeMap<String, AskState>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let mut w = AskWire::default();
        for (id, a) in asks {
            match a {
                AskState::Open(ask) => {
                    w.asks.insert(id.clone(), ask.clone());
                }
                AskState::Answered(a) => {
                    w.answers.insert(id.clone(), a.clone());
                }
                AskState::Withdrawn(x) => {
                    w.withdrawn.insert(id.clone(), x.clone());
                }
            }
        }
        w.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<String, AskState>, D::Error> {
        let w = AskWire::deserialize(d)?;
        let mut out = BTreeMap::new();
        out.extend(w.asks.into_iter().map(|(id, a)| (id, AskState::Open(a))));
        out.extend(
            w.answers
                .into_iter()
                .map(|(id, a)| (id, AskState::Answered(a))),
        );
        out.extend(
            w.withdrawn
                .into_iter()
                .map(|(id, x)| (id, AskState::Withdrawn(x))),
        );
        Ok(out)
    }
}

/// How long an acked answer stays in the state, measured against later events' `ts`.
pub const ANSWER_KEPT: chrono::Duration = chrono::Duration::hours(24);

/// One Inbox row: a question from a lead or the root coordinator, open or answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxItem {
    /// The `ask.raised` id.
    pub id: String,
    pub level: Level,
    pub ask: Ask,
    pub answer: Option<Answered>,
    /// Whether answering it unblocks work (#1239): a host's escalation, or an ask on a task that
    /// another open task waits on. Such cards come first.
    #[serde(default)]
    pub blocks: bool,
    /// Who runs the work the question is about, now (#1252): `None` when the ask names no lead
    /// and no work ("lead not named" on the board).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<InboxLead>,
}

/// The lead of an Inbox card's work (#1252), after renames and handoffs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxLead {
    /// The agent id running the work now.
    pub agent: String,
    /// The title of the task `reference` names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The link to its issue or PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

impl State {
    /// Whether `writer` may write the `ask.withdrawn` for `ask`: it is the asker, sits on the
    /// asker's lead chain, or holds the root-coordinator role; a host's escalation, any host or
    /// the root coordinator.
    /// The hub refuses anyone else.
    pub fn may_withdraw(&self, writer: &str, ask: &Ask) -> bool {
        let root = self
            .roles
            .get(writer)
            .is_some_and(|r| r.level == Level::RootCoordinator);
        // A host's escalation is the root's host's to withdraw, and the root may have moved.
        if ask.by.starts_with("host:") {
            return root || writer.starts_with("host:");
        }
        writer == ask.by || self.chain(&ask.by).contains(&writer) || root
    }

    /// The questions the board's Inbox shows: asks from any agent with a declared role (an
    /// implementer's too, #1181) or a host's escalation (#567), open first, then the answered
    /// ones. Agents with no declared role go through their lead.
    pub fn inbox(&self) -> Vec<InboxItem> {
        // A host's escalation rings the root: it shows at the root's level.
        let level = |by: &str| {
            if by.starts_with("host:") {
                return Some(Level::RootCoordinator);
            }
            self.roles.get(by).map(|r| r.level)
        };
        self.asks
            .iter()
            .filter_map(|(id, a)| match a {
                AskState::Open(ask) => Some(InboxItem {
                    id: id.clone(),
                    level: level(&ask.by)?,
                    ask: ask.clone(),
                    answer: None,
                    blocks: self.ask_blocks(ask),
                    lead: self.ask_lead(ask),
                }),
                AskState::Answered(a) => Some(InboxItem {
                    id: id.clone(),
                    level: level(&a.ask.by)?,
                    ask: a.ask.clone(),
                    answer: Some(a.clone()),
                    blocks: false,
                    lead: self.ask_lead(&a.ask),
                }),
                AskState::Withdrawn(_) => None,
            })
            .collect()
    }

    /// Who runs the work `ask` is about, now (#1252): its `lead`, else the lead (or, with none,
    /// the owner) of the task its `reference` names; either followed through renames and
    /// handoffs. The work's title and link come from that task; a reference with no task (a PR)
    /// still links, GitHub sends an issue's address on to the PR of that number.
    pub fn ask_lead(&self, ask: &Ask) -> Option<InboxLead> {
        let work = ask.reference.as_deref().and_then(|r| {
            let (repo, n) = r.split_once('#')?;
            Some((repo, n.parse::<u64>().ok()?))
        });
        let task = work.and_then(|(repo, n)| self.tasks.get(&crate::spawn::task_id(repo, n)));
        let named = ask
            .lead
            .clone()
            .or_else(|| self.reference_lead(ask.reference.as_deref()))?;
        Some(InboxLead {
            agent: self.running_now(&named),
            title: task.map(|t| t.title.clone()),
            url: task
                .and_then(|t| t.url.clone())
                .or_else(|| work.map(|(repo, n)| format!("https://github.com/{repo}/issues/{n}"))),
            reference: ask.reference.clone(),
        })
    }

    /// The `lead` and `reference` an ask of `me` on `task` carries (#1252). `reference` is as
    /// given, else the task's issue. `lead` is as given; else, when only a reference was given,
    /// left out if its task names one (the reader follows that task); else `me` when it leads
    /// itself, its own lead when it does not, or the task's lead when `me` is the root.
    pub fn ask_names(
        &self,
        me: &str,
        task: &str,
        lead: Option<String>,
        reference: Option<String>,
    ) -> (Option<String>, Option<String>) {
        let task = self.renamed_to(task).map_or(task, String::as_str);
        let given = reference.is_some();
        let reference = reference.or_else(|| self.issue_ref(task));
        if lead.is_some() {
            return (lead, reference);
        }
        if given && self.reference_lead(reference.as_deref()).is_some() {
            return (None, reference);
        }
        let of_task = || {
            let t = self.tasks.get(task)?;
            t.lead.clone().or(t.owner().map(str::to_string))
        };
        let lead = match self.roles.get(me).map(|r| r.level) {
            _ if self.is_root(me) => of_task(),
            Some(Level::DomainLead | Level::ImplementationLead) => Some(me.to_string()),
            _ => (self.roles.get(me).and_then(|r| r.lead.clone()))
                .or_else(|| {
                    let l = crate::state::lead_of(self.spawn_of(me)?);
                    // An alias (`coordinator`) nobody holds names no one.
                    self.recipient(&l).map(str::to_string)
                })
                .or_else(of_task),
        };
        (lead, reference)
    }

    /// The `owner/repo#n` of an issue's task: the repository from its link, else from its
    /// owner's spawn.
    fn issue_ref(&self, task: &str) -> Option<String> {
        let (project, n) = crate::state::issue_of(task)?;
        let t = self.tasks.get(task)?;
        let linked = t.url.as_deref().and_then(|u| {
            let mut p = u.strip_prefix("https://github.com/")?.split('/');
            Some(format!("{}/{}", p.next()?, p.next()?))
        });
        let spawned = || {
            let sp = self.spawn_of(t.owner_or_last_owner()?)?;
            Some(sp.request.repo.clone())
        };
        let repo = linked
            .or_else(spawned)
            .filter(|r| crate::state::task_project(r) == project)?;
        Some(format!("{repo}#{n}"))
    }

    /// The lead (or, with none, the owner) of the task `reference` names.
    pub fn reference_lead(&self, reference: Option<&str>) -> Option<String> {
        let (repo, n) = reference?.split_once('#')?;
        let id = crate::spawn::task_id(repo, n.parse().ok()?);
        let t = self.tasks.get(&id)?;
        t.lead.clone().or(t.owner().map(str::to_string))
    }

    /// The agent that runs `agent`'s work now: through renames, and through handoffs.
    pub fn running_now(&self, agent: &str) -> String {
        let id = self.renamed_to(agent).map_or(agent, String::as_str);
        self.successors.get(id).map_or(id, String::as_str).into()
    }

    /// Whether answering `ask` unblocks work: a host's escalation (a stall only a person can
    /// clear), or its task is in the `blocked_by` of another task that is still open.
    pub fn ask_blocks(&self, ask: &Ask) -> bool {
        ask.cause.is_some()
            || ask.task.as_ref().is_some_and(|t| {
                self.tasks.values().any(|o| {
                    o.blocked_by.contains(t) && !matches!(o.phase, TaskPhase::Finished { .. })
                })
            })
    }

    /// The Inbox in the order a person answers it (#1239): open asks that block work, then the
    /// other open ones, each oldest first, then the asks marked not urgent, then the answered
    /// ones, newest answer first. The board sorts its cards the same way.
    pub fn inbox_ordered(&self) -> Vec<InboxItem> {
        let mut items = self.inbox();
        items.sort_by_key(|i| match &i.answer {
            None => (
                0,
                i.ask.not_urgent,
                !i.blocks,
                i.ask.since.timestamp_millis(),
            ),
            Some(a) => (1, false, false, -a.at.timestamp_millis()),
        });
        items
    }
}

impl State {
    /// The fold of the events only asks read: an ask raised, answered or withdrawn.
    /// Moved verbatim from `fold_one`, in the order it held them; `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_asks(&mut self, e: &Event, k: &Known) {
        let ts = e.ts;
        match k {
            Known::AskRaised(d) => {
                self.asks.insert(
                    e.id.clone(),
                    AskState::Open(Ask {
                        project: e.project.clone(),
                        task: e.task.clone(),
                        by: e.actor.id.clone(),
                        question: d.question.clone(),
                        options: d.options.clone(),
                        recommendation: d.recommendation.clone(),
                        context: d.context.clone(),
                        cause: d.cause.clone(),
                        note_options: d.note_options.clone(),
                        not_urgent: d.not_urgent,
                        lead: d.lead.clone(),
                        reference: d.reference.clone(),
                        since: ts,
                    }),
                );
            }
            Known::AskAnswered(d) => {
                if let Some(re) = &e.re
                    && let Some(ask) = self.asks.get_mut(re)
                    && let Some(next) = ask.next(&AskMove::Answered { d, at: ts })
                {
                    *ask = next;
                }
            }
            Known::AskWithdrawn(d) => {
                if let Some(re) = &e.re
                    && let Some(ask) = self.asks.get_mut(re)
                    && let Some(next) = ask.next(&AskMove::Withdrawn {
                        reason: &d.reason,
                        by: &e.actor.id,
                        at: ts,
                    })
                {
                    *ask = next;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::{agent_ev, ev, role, role_led};

    fn raised(question: &str) -> AskRaised {
        AskRaised {
            note_options: vec![],
            not_urgent: false,
            lead: None,
            reference: None,
            question: question.into(),
            options: vec![],
            recommendation: None,
            context: None,
            cause: None,
        }
    }

    /// #1239, wire rule step 1: an `ask.raised` without the new fields reads, a writer of today
    /// writes none of them, and a newer writer's `note_options` and `not_urgent` reach the Inbox.
    #[test]
    fn an_old_ask_raised_reads_and_the_new_fields_reach_the_inbox() {
        let old: AskRaised = serde_json::from_str(r#"{"question":"q","options":["a"]}"#).unwrap();
        assert!(old.note_options.is_empty() && !old.not_urgent);
        let out = serde_json::to_value(&old).unwrap();
        assert!(out.get("note_options").is_none() && out.get("not_urgent").is_none());
        let new: AskRaised = serde_json::from_str(
            r#"{"question":"q","options":["a","Other"],"note_options":["Other"],"not_urgent":true}"#,
        )
        .unwrap();
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::DomainLead));
        let e = agent_ev(Known::AskRaised(new));
        let id = e.id.clone();
        s.apply(&e.into_event());
        let i = s.inbox().into_iter().find(|i| i.id == id).unwrap();
        assert_eq!(i.ask.note_options, vec!["Other".to_string()]);
        assert!(i.ask.not_urgent);
    }

    /// #1252: a card names the lead who runs the work: the ask's `lead`, else its `reference`
    /// task's lead; an old ask names none; the old shape reads and is what is written.
    #[test]
    fn an_inbox_card_names_the_lead_of_its_work() {
        let old: AskRaised = serde_json::from_str(r#"{"question":"q"}"#).unwrap();
        assert!(old.lead.is_none() && old.reference.is_none());
        let out = serde_json::to_value(&old).unwrap();
        assert!(out.get("lead").is_none() && out.get("reference").is_none());
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::RootCoordinator));
        let t0 = chrono::Utc::now();
        let mut work =
            crate::state::task_for_test("r", "Fix the login", TaskState::Working, None, t0);
        work.lead = Some("agent:h/s/lead-1".into());
        work.url = Some("https://github.com/o/r/issues/7".into());
        s.tasks.insert(crate::spawn::task_id("o/r", 7), work);
        let raise = |s: &mut State, r: AskRaised| {
            let e = agent_ev(Known::AskRaised(r));
            let id = e.id.clone();
            s.apply(&e.into_event());
            id
        };
        let none = raise(&mut s, raised("no lead"));
        let mut by_ref = raised("by reference");
        by_ref.reference = Some("o/r#7".into());
        let by_ref = raise(&mut s, by_ref);
        let mut named = raised("named");
        named.lead = Some("agent:h/s/other".into());
        let named = raise(&mut s, named);
        let lead = |s: &State, id: &str| s.inbox().into_iter().find(|i| i.id == id).unwrap().lead;
        assert_eq!(lead(&s, &none), None, "lead not named");
        let l = lead(&s, &by_ref).unwrap();
        assert_eq!(l.agent, "agent:h/s/lead-1");
        assert_eq!(l.title.as_deref(), Some("Fix the login"));
        assert_eq!(l.url.as_deref(), Some("https://github.com/o/r/issues/7"));
        assert_eq!(lead(&s, &named).unwrap().agent, "agent:h/s/other");
    }

    /// #1252: a reference to a PR (no task of that number) keeps the named lead and still
    /// links; with no lead named either, the card names none.
    #[test]
    fn a_reference_with_no_task_links_and_names_only_a_named_lead() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::RootCoordinator));
        for lead in [None, Some("agent:h/s/lead")] {
            let mut r = raised("q");
            r.reference = Some("o/r#9".into());
            r.lead = lead.map(str::to_string);
            let e = agent_ev(Known::AskRaised(r));
            let id = e.id.clone();
            s.apply(&e.into_event());
            let got = s.inbox().into_iter().find(|i| i.id == id).unwrap().lead;
            assert_eq!(got.as_ref().map(|l| l.agent.as_str()), lead);
            if let Some(l) = got {
                assert_eq!(l.title, None);
                assert_eq!(l.url.as_deref(), Some("https://github.com/o/r/issues/9"));
            }
        }
    }

    /// #1252: a card follows its lead through a handoff that names the replaced spawn (#640),
    /// a second handoff and a rename, and still does once the replaced leads are gone and
    /// their spawn records pruned.
    #[test]
    fn a_cards_lead_follows_handoffs_and_a_rename_past_the_spawn_records() {
        use crate::state::tests::{spawn_req_ev, spawn_result_ev, up_ev};
        let (l1, l2, l3) = ("agent:h/s/lead-1", "agent:h/s/lead-2", "agent:h/s/lead-3");
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::RootCoordinator));
        let mut r = raised("q");
        r.lead = Some(l1.into());
        s.apply(&agent_ev(Known::AskRaised(r)).into_event());
        let lead = |s: &State| s.inbox()[0].lead.clone().unwrap().agent;
        let start = |s: &mut State, agent: &str, replaces: Option<&str>, ok: bool| {
            let req = spawn_req_ev(agent, replaces);
            s.apply(&req);
            s.apply(&spawn_result_ev(&req, agent, ok, None));
            req.id
        };
        let first = start(&mut s, l1, None, true);
        // A handoff that failed moves nothing.
        start(&mut s, "agent:h/s/lead-x", Some(&first), false);
        assert_eq!(lead(&s), l1);
        let second = start(&mut s, l2, Some(&first), true);
        assert_eq!(lead(&s), l2);
        start(&mut s, l3, Some(&second), true);
        assert_eq!(lead(&s), l3);
        s.apply(&up_ev(l3));
        // Two days on, nothing but the successor is left of the chain.
        let mut late = ev(ActorKind::Agent, Known::AskRaised(raised("later")))
            .task("task:p/1")
            .into_event();
        late.ts += chrono::Duration::days(2);
        s.apply(&late);
        assert!(!s.spawns.contains_key(&first) && !s.spawns.contains_key(&second));
        let first_card = |s: &State| {
            let i = s.inbox().into_iter().find(|i| i.ask.question == "q");
            i.unwrap().lead.unwrap().agent
        };
        assert_eq!(first_card(&s), l3);
        s.rename(l3, "agent:h/s/lead");
        assert_eq!(first_card(&s), "agent:h/s/lead");
        // The first id is spawned again: it is its own agent, not a replaced one.
        s.apply(&spawn_req_ev(l1, None));
        assert_eq!(s.running_now(l1), l1);
    }

    /// #1252: what `ask` fills in, by who asks.
    #[test]
    fn an_ask_defaults_to_the_callers_lead_and_its_tasks_issue() {
        let (root, lead, worker) = ("agent:h/s/root", "agent:h/s/lead", "agent:h/s/w");
        let mut s = State::default();
        s.apply(&role(root, Level::RootCoordinator));
        s.apply(&role_led(lead, Level::DomainLead, Some(root)));
        s.apply(&role_led(worker, Level::Implementer, Some(lead)));
        let t0 = chrono::Utc::now();
        let mut work = crate::state::task_for_test("r", "t", TaskState::Working, None, t0);
        work.url = Some("https://github.com/o/r/issues/7".into());
        s.tasks.insert("task:r/7".into(), work.clone());
        work.lead = Some("agent:h/s/other".into());
        s.tasks.insert("task:r/8".into(), work);
        let names = |me: &str, task: &str, l: Option<&str>, r: Option<&str>| {
            s.ask_names(me, task, l.map(str::to_string), r.map(str::to_string))
        };
        let own = |l: Option<&str>, r: &str| (l.map(str::to_string), Some(r.to_string()));
        assert_eq!(
            names(worker, "task:r/7", None, None),
            own(Some(lead), "o/r#7")
        );
        // A lead runs its own work; its lead, the root, only asks for it.
        assert_eq!(
            names(lead, "task:r/7", None, None),
            own(Some(lead), "o/r#7")
        );
        // The root asks for somebody else: the task's lead, or nobody.
        assert_eq!(
            names(root, "task:r/8", None, None),
            own(Some("agent:h/s/other"), "o/r#8")
        );
        assert_eq!(names(root, "task:r/7", None, None), own(None, "o/r#7"));
        // Only a reference: the reader takes its task's lead from the log.
        assert_eq!(
            names(worker, "task:r/7", None, Some("o/r#8")),
            own(None, "o/r#8")
        );
        // As given.
        assert_eq!(
            names(worker, "task:r/7", Some("agent:h/s/x"), Some("o/q#1")),
            own(Some("agent:h/s/x"), "o/q#1")
        );
        // A task with no issue has no reference.
        assert_eq!(
            names(worker, "task:r/slug", None, None),
            (Some(lead.into()), None)
        );
    }

    /// #1239 item 4: an ask on a task another open task waits on, or a host's escalation,
    /// blocks work and comes first; then oldest; not urgent after; answered last.
    #[test]
    fn the_inbox_order_puts_what_blocks_work_first() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::DomainLead));
        let t0 = chrono::Utc::now();
        let mut waiting = crate::state::task_for_test("p", "w", TaskState::Working, None, t0);
        waiting.blocked_by.insert("task:p/blocker".into());
        s.tasks.insert("task:p/waits".into(), waiting);
        let mut ids = vec![];
        for (n, (task, q, later)) in [
            ("task:p/old", "old", false),
            ("task:p/blocker", "blocks", false),
            ("task:p/mid", "mid", false),
            ("task:p/later", "later", true),
        ]
        .into_iter()
        .enumerate()
        {
            let mut r = raised(q);
            r.not_urgent = later;
            let mut e = ev(ActorKind::Agent, Known::AskRaised(r)).task(task);
            e.ts = t0 + chrono::Duration::seconds(n as i64);
            ids.push(e.id.clone());
            s.apply(&e.into_event());
        }
        let order: Vec<String> = s
            .inbox_ordered()
            .into_iter()
            .map(|i| i.ask.question)
            .collect();
        assert_eq!(order, ["blocks", "old", "mid", "later"]);
        let blocker = s.inbox().into_iter().find(|i| i.id == ids[1]).unwrap();
        assert!(blocker.blocks);
        // Once the waiting task finishes, nothing waits on the blocker any more.
        let done = crate::state::task_for_test("p", "w", TaskState::Completed, None, t0);
        let mut done = done;
        done.blocked_by.insert("task:p/blocker".into());
        s.tasks.insert("task:p/waits".into(), done);
        assert!(
            !s.inbox()
                .into_iter()
                .find(|i| i.id == ids[1])
                .unwrap()
                .blocks
        );
    }

    #[test]
    fn blockers_asks_msgs_open_and_close() {
        let mut s = State::default();
        let b = agent_ev(Known::BlockerRaised(BlockerRaised {
            what: "sim".into(),
            owner: None,
            unblocks_when: None,
            wake_at: None,
            pid: None,
            started: None,
        }));
        let bid = b.id.clone();
        s.apply(&b.into_event());
        let ask = agent_ev(Known::AskRaised(AskRaised {
            note_options: vec![],
            not_urgent: false,
            lead: None,
            reference: None,
            question: "a or b?".into(),
            options: vec!["a".into(), "b".into()],
            recommendation: Some("a".into()),
            context: None,
            cause: None,
        }));
        s.apply(&ask.into_event());
        let m = ev(
            ActorKind::Agent,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: "FYI".into(),
                reference: "task:p/1".into(),
                text: "hi".into(),
                closes: Vec::new(),
                group: None,
            }),
        );
        let mid = m.id.clone();
        s.apply(&m.into_event());
        assert_eq!((s.blockers.len(), s.asks.len(), s.msgs().len()), (1, 1, 1));

        s.apply(
            &ev(
                ActorKind::Agent,
                Known::BlockerResolved(BlockerResolved { note: None }),
            )
            .re(&bid)
            .into_event(),
        );
        s.apply(
            &ev(
                ActorKind::Host,
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/b".into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: None,
                    ack: false,
                    session: None,
                    taken: false,
                }),
            )
            .re(&mid)
            .into_event(),
        );
        assert_eq!((s.blockers.len(), s.msgs().len()), (0, 0));
    }

    fn ask_by(agent: &str, q: &str) -> Event {
        let mut e = ev(
            ActorKind::Agent,
            Known::AskRaised(AskRaised {
                note_options: vec![],
                not_urgent: false,
                lead: None,
                reference: None,
                question: q.into(),
                options: vec!["a".into(), "b".into(), "c".into()],
                recommendation: None,
                context: None,
                cause: None,
            }),
        )
        .task("task:p/1");
        e.actor.id = agent.into();
        e.into_event()
    }

    #[test]
    fn the_inbox_holds_every_asker_with_a_role() {
        let mut s = State::default();
        for (agent, level) in [
            ("agent:h/s/impl", Level::Implementer),
            ("agent:h/s/il", Level::ImplementationLead),
            ("agent:h/s/dl", Level::DomainLead),
            ("agent:h/s/rc", Level::RootCoordinator),
        ] {
            s.apply(&role(agent, level));
            s.apply(&ask_by(agent, agent));
        }
        s.apply(&ask_by("agent:h/s/norole", "no role declared"));
        let by: Vec<_> = s.inbox().into_iter().map(|i| i.ask.by).collect();
        assert_eq!(
            by.len(),
            4,
            "an implementer's ask is in; a role-less one stays out: {by:?}"
        );
        assert!(!by.iter().any(|b| b.ends_with("/norole")));
        assert_eq!(
            s.asks.len(),
            5,
            "they are still open asks for everyone else"
        );
    }

    #[test]
    fn a_withdrawn_ask_leaves_the_open_asks_and_is_kept_with_its_reason() {
        let mut s = State::default();
        let ask = ask_by("agent:h/s/dl", "ship it?");
        let aid = ask.id.clone();
        s.apply(&ask);
        let mut w = ev(
            ActorKind::Agent,
            Known::AskWithdrawn(AskWithdrawn {
                reason: "merged already".into(),
            }),
        )
        .re(&aid);
        w.actor.id = "agent:h/s/dl".into();
        s.apply(&w.into_event());
        assert!(s.asks[&aid].open().is_none(), "gone from the open asks");
        let w = s.asks[&aid].withdrawal().unwrap();
        assert_eq!(w.reason, "merged already");
        assert_eq!(w.by, "agent:h/s/dl");
        assert_eq!(w.ask.question, "ship it?", "the ask itself is kept");

        // A withdrawn ask prunes like an answered one: 24 h after it was written.
        let mut late = ask_by("agent:h/s/dl", "later");
        late.ts = w.at + ANSWER_KEPT + chrono::Duration::seconds(1);
        s.apply(&late);
        assert!(!s.asks.contains_key(&aid));
    }

    #[test]
    fn may_withdraw_is_the_asker_its_lead_chain_or_the_root() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&role_led(
            "agent:h/s/lead",
            Level::DomainLead,
            Some("agent:h/s/root"),
        ));
        s.apply(&role_led(
            "agent:h/s/worker",
            Level::Implementer,
            Some("agent:h/s/lead"),
        ));
        let ask = ask_by("agent:h/s/worker", "ship it?");
        s.apply(&ask);
        let a = s.asks[&ask.id].ask();
        assert!(s.may_withdraw("agent:h/s/worker", a), "the asker");
        assert!(s.may_withdraw("agent:h/s/lead", a), "its lead");
        assert!(s.may_withdraw("agent:h/s/root", a), "the root");
        assert!(!s.may_withdraw("agent:h/s/other", a), "a stranger");
        assert!(!s.may_withdraw("agent:h/s/lead2", a), "off the chain");
    }

    #[test]
    fn an_answer_is_sent_then_acked_and_leaves_the_open_asks() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/dl", Level::DomainLead));
        let ask = ask_by("agent:h/s/dl", "ship it?");
        let aid = ask.id.clone();
        s.apply(&ask);
        let mut msg = ev(
            ActorKind::Human,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/dl".into(),
                kind: "ANSWER".into(),
                reference: aid.clone(),
                text: "b".into(),
                closes: Vec::new(),
                group: None,
            }),
        );
        msg.actor.id = "human:board".into();
        let mid = msg.id.clone();
        s.apply(&msg.into_event());
        let mut ans = ev(
            ActorKind::Human,
            Known::AskAnswered(AskAnswered {
                answer: "b".into(),
                approve: false,
                approves: None,
                msg: mid.clone(),
            }),
        )
        .re(&aid);
        ans.actor.id = "human:board".into();
        s.apply(&ans.into_event());
        assert!(
            s.asks[&aid].answered().is_some(),
            "an answered ask is no longer open"
        );
        let item = &s.inbox()[0];
        assert_eq!(item.answer.as_ref().map(|a| a.answer.as_str()), Some("b"));
        assert_eq!(item.answer.as_ref().and_then(|a| a.acked), None, "sent");

        s.apply(
            &ev(
                ActorKind::Host,
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/dl".into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: None,
                    ack: false,
                    session: None,
                    taken: false,
                }),
            )
            .re(&mid)
            .into_event(),
        );
        assert!(
            s.inbox()[0].answer.as_ref().unwrap().acked.is_some(),
            "acked"
        );
    }

    #[test]
    fn the_ask_table_replaces_an_answer_and_refuses_late_moves() {
        let mut s = State::default();
        let ask = ask_by("agent:h/s/dl", "ship it?");
        let aid = ask.id.clone();
        s.apply(&ask);
        let answered = |re: &str, answer: &str, msg: &str| {
            ev(
                ActorKind::Human,
                Known::AskAnswered(AskAnswered {
                    answer: answer.into(),
                    approve: false,
                    approves: None,
                    msg: msg.into(),
                }),
            )
            .re(re)
            .into_event()
        };
        let delivered = |re: &str| {
            ev(
                ActorKind::Host,
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/dl".into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: None,
                    ack: false,
                    session: None,
                    taken: false,
                }),
            )
            .re(re)
            .into_event()
        };
        s.apply(&answered(&aid, "b", "m1"));
        s.apply(&delivered("m1"));
        assert!(s.asks[&aid].answered().unwrap().acked.is_some());
        // A second answer replaces the first: its text and tell, back to un-acked.
        s.apply(&answered(&aid, "c", "m2"));
        let an = s.asks[&aid].answered().unwrap().clone();
        assert_eq!((an.answer.as_str(), an.msg.as_str()), ("c", "m2"));
        assert_eq!(an.acked, None, "the new answer waits for its tell's ack");
        // A delivered of the replaced tell, a late withdrawal and one of another tell move nothing.
        s.apply(&delivered("m1"));
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AskWithdrawn(AskWithdrawn { reason: "x".into() }),
            )
            .re(&aid)
            .into_event(),
        );
        s.apply(&delivered("m-other"));
        assert_eq!(s.asks[&aid].answered(), Some(&an));
        // The new tell acks it once; a second delivered does not move the time.
        s.apply(&delivered("m2"));
        let first = s.asks[&aid].answered().unwrap().acked.unwrap();
        let mut later = delivered("m2");
        later.ts = first + chrono::Duration::seconds(1);
        s.apply(&later);
        assert_eq!(s.asks[&aid].answered().unwrap().acked, Some(first));
        // A withdrawn ask refuses everything too.
        let ask2 = ask_by("agent:h/s/dl", "another?");
        s.apply(&ask2);
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AskWithdrawn(AskWithdrawn { reason: "x".into() }),
            )
            .re(&ask2.id)
            .into_event(),
        );
        s.apply(&answered(&ask2.id, "b", "m3"));
        assert!(s.asks[&ask2.id].withdrawal().is_some());
    }

    #[test]
    fn asks_answers_and_withdrawn_keep_their_wire_maps() {
        let old = serde_json::json!({
            "asks": {"a1": {"project": "", "task": null, "by": "agent:h/s/a", "question": "q?",
                            "options": [], "recommendation": null, "context": null,
                            "since": "2026-01-01T00:00:00Z"}},
            "answers": {"a2": {"ask": {"project": "", "task": null, "by": "agent:h/s/a",
                                       "question": "q2?", "options": [], "recommendation": null,
                                       "context": null, "since": "2026-01-01T00:00:00Z"},
                               "answer": "yes", "approve": true, "approves": "q2?", "msg": "m1",
                               "at": "2026-01-01T00:01:00Z", "acked": "2026-01-01T00:02:00Z"}},
            "withdrawn": {"a3": {"ask": {"project": "", "task": null, "by": "agent:h/s/a",
                                         "question": "q3?", "options": [], "recommendation": null,
                                         "context": null, "since": "2026-01-01T00:00:00Z"},
                                 "reason": "moot", "by": "agent:h/s/a",
                                 "at": "2026-01-01T00:03:00Z"}},
        });
        #[derive(Serialize, Deserialize)]
        struct Holder {
            #[serde(flatten, with = "crate::state::ask_wire")]
            asks: BTreeMap<String, AskState>,
        }
        let h: Holder = serde_json::from_value(old.clone()).unwrap();
        assert!(h.asks["a1"].open().is_some());
        assert!(h.asks["a2"].answered().unwrap().approve);
        assert_eq!(h.asks["a3"].withdrawal().unwrap().reason, "moot");
        assert_eq!(serde_json::to_value(&h).unwrap(), old);
    }
}
