//! What the Agents page says of agents at rest and of work nobody has (#2576): data, with the
//! page's words left to the page, except why one agent rests, which only the state can word.

use std::collections::BTreeMap;

use chrono::DurationRound;
use serde::Serialize;

use super::*;
use crate::fleet_config::LeadLimits;
use crate::pr_lifecycle::Ready;

/// What the coordinator's host keeps beside its log. The hub has it when it runs on that machine.
#[derive(Debug, Default)]
pub struct Read {
    /// When its pass read all this.
    pub at: DateTime<Utc>,
    pub list: List,
    pub pace: Pace,
    pub room: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Page {
    /// By agent at rest.
    agents: BTreeMap<String, Row>,
    counts: Counts,
    nobody: Nobody,
    /// Why no new agent starts now; absent where nothing is known to stop one.
    #[serde(skip_serializing_if = "Option::is_none")]
    no_new: Option<NoNew>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Row {
    kind: Kind,
    /// Why it waits; `None` for one that waits for nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Waits,
    Free,
    /// It holds a task and nothing explains its rest.
    Unexplained,
    /// Its context is full.
    Full,
    /// It holds no task and handed nothing in.
    Over,
    /// A lead or the coordinator with nothing of its own to wait for: its work comes to it.
    Lead,
}

/// Each agent up is in one of these: together they are `up`.
#[derive(Debug, Default, PartialEq, Serialize)]
struct Counts {
    up: usize,
    working: usize,
    blocked: usize,
    waits: usize,
    free: usize,
    unexplained: usize,
    full: usize,
    over: usize,
    leads: usize,
    /// No host says what it does.
    unknown: usize,
}

#[derive(Debug, Serialize)]
struct Nobody {
    n: usize,
    /// Whether open issues are counted too; without it the hub knows of tasks alone.
    issues: bool,
    /// Repositories whose issues could not be read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unread: Vec<String>,
    next: Vec<Next>,
}

/// The next pieces of work, ranked once a minute: ranking costs more than the rest of the page.
#[derive(Debug, Default)]
pub struct Ranked {
    minute: i64,
    /// How much had nobody then.
    of: usize,
    next: Vec<Next>,
    #[cfg(test)]
    pub(super) times: usize,
}

#[derive(Debug, Clone, Serialize)]
struct Next {
    #[serde(skip)]
    task: String,
    name: String,
    /// Of an issue a stranger's words: the page draws them as plain text.
    title: crate::event::ForgeTitle,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Debug, Serialize)]
struct NoNew {
    window: String,
    /// When it ends at the pace of the last day; with `lasts`, when it resets.
    ends: DateTime<Utc>,
    /// It is just enough for those at work until it resets.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    lasts: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    room: Option<u64>,
}

/// `read`: `None` when this machine has no such files of late.
pub fn page(s: &State, read: Option<&Read>, ranked: &mut Ranked, now: DateTime<Utc>) -> Page {
    let (none, gates) = (List::default(), Gates::default());
    let work = Work::read(s, read.map_or(&none, |r| &r.list), &gates, now);
    let queued: BTreeSet<&str> = (crate::broadcast::queues(s).into_iter())
        .flat_map(|q| q.waiting)
        .filter_map(|j| j.agent)
        .collect();
    let mut counts = Counts {
        up: s.agents.len(),
        ..Default::default()
    };
    let mut agents = BTreeMap::new();
    let mut free = BTreeSet::new();
    for (id, a) in s.agents.iter() {
        match a.state {
            AgentState::Working => counts.working += 1,
            AgentState::Blocked => counts.blocked += 1,
            AgentState::Unknown => counts.unknown += 1,
            AgentState::Idle | AgentState::Done => {
                let row = row(s, id, queued.contains(id.as_str()), now);
                *match row.kind {
                    Kind::Waits => &mut counts.waits,
                    Kind::Free => &mut counts.free,
                    Kind::Unexplained => &mut counts.unexplained,
                    Kind::Full => &mut counts.full,
                    Kind::Over => &mut counts.over,
                    Kind::Lead => &mut counts.leads,
                } += 1;
                let lead = s.roles.get(id).and_then(|r| r.lead.as_deref());
                if let Some(lead) = lead.filter(|_| row.kind == Kind::Free) {
                    free.extend(s.recipient(lead).map(|l| s.current(l).to_string()));
                }
                agents.insert(id.clone(), row);
            }
        }
    }
    // What somebody took since is out at once, also between two rankings.
    let had = !ranked.next.is_empty();
    ranked.next.retain(|p| work.has(&p.task));
    let minute = now.timestamp() / 60;
    // With no piece left or none found: only when something changed, not at each build.
    let anew = ranked.next.is_empty() && (had || ranked.of != work.len());
    if ranked.minute != minute || anew {
        *ranked = Ranked {
            minute,
            of: work.len(),
            next: next(s, &work, &free, now),
            #[cfg(test)]
            times: ranked.times + 1,
        };
    }
    let unread = work.list.unread().map(|(repo, _)| repo.to_string());
    let nobody = Nobody {
        n: work.len(),
        issues: read.is_some(),
        unread: unread.collect(),
        next: ranked.next.clone(),
    };
    let no_new = read.and_then(|r| {
        let keys = (s.agents.iter())
            .filter(|(id, _)| (s.roles.get(*id)).is_some_and(|r| r.level == Level::Implementer))
            .filter_map(|(_, a)| Some(format!("{}:{}", a.host, a.kind.as_deref()?)))
            .collect();
        // Counted from the pass and to 10 minutes: from the clock of each build the board would be
        // another one each time, and every page that waits for a change would be answered.
        let until = r.pace.until(&keys, r.at)?;
        let ends = match until.lasts {
            true => until.at,
            false => until.at.duration_trunc(Duration::minutes(10)).ok()?,
        };
        Some(NoNew {
            window: until.window,
            ends,
            lasts: until.lasts,
            room: r.room,
        })
    });
    Page {
        agents,
        counts,
        nobody,
        no_new,
    }
}

/// One agent that is idle or done. `queued`: a heavy job of its waits for the machine, which the
/// page words itself.
fn row(s: &State, id: &str, queued: bool, now: DateTime<Utc>) -> Row {
    let waits = |why| Row {
        kind: Kind::Waits,
        why,
    };
    if queued {
        return waits(None);
    }
    let why = rest(s, id, now).map_or(Why::OwesTask, |r| r.why);
    let leads = (s.roles.get(id)).is_some_and(|r| r.level != Level::Implementer);
    // A lead has many tasks: what blocks one of them does not hold the lead.
    let own = |h: AgentHold| matches!(h, AgentHold::Wait(_) | AgentHold::Kept { .. });
    let a_tasks =
        leads && matches!(why, Why::Held(_)) && !crate::doctor::holds_of(s, id, now).any(own);
    if !a_tasks && let Some(words) = words(s, id, &why, now) {
        return waits(Some(words));
    }
    let kind = match why {
        _ if leads => Kind::Lead,
        Why::Free => Kind::Free,
        Why::Full => Kind::Full,
        Why::Ended => Kind::Over,
        _ => Kind::Unexplained,
    };
    Row { kind, why: None }
}

/// The pieces to give first: one of each lead in turn, those with a free agent ahead.
fn next(s: &State, work: &Work, free: &BTreeSet<String>, now: DateTime<Utc>) -> Vec<Next> {
    if work.len() == 0 {
        return Vec::new();
    }
    let mut leads = crate::lead_advice::leads(s, None, &|_| LeadLimits::default(), now);
    leads.sort_by_key(|l| !free.contains(&l.id));
    let mut lists = Vec::new();
    let mut names = BTreeSet::new();
    for l in &leads {
        // Ranking the work of a lead costs, so no more are asked than are shown.
        if !free.contains(&l.id) && names.len() >= NAMED {
            break;
        }
        let mut of = work.of(l);
        of.truncate(NAMED);
        names.extend(of.iter().map(|p| p.task.clone()));
        lists.push(of.into_iter());
    }
    let mut out: Vec<Piece> = Vec::new();
    while out.len() < NAMED {
        let mut turn = Vec::new();
        for list in &mut lists {
            turn.extend(list.next());
        }
        if turn.is_empty() {
            break;
        }
        for p in turn {
            if out.len() < NAMED && !out.iter().any(|o| o.task == p.task) {
                out.push(p);
            }
        }
    }
    let link = |p: &Piece| match s.tasks.get(&p.task) {
        Some(t) => t.url.clone(),
        None => (p.name.split_once('#')).map(|(r, n)| format!("https://github.com/{r}/issues/{n}")),
    };
    out.into_iter()
        .map(|p| Next {
            url: link(&p),
            task: p.task,
            name: p.name,
            title: p.title,
        })
        .collect()
}

#[cfg(test)]
pub(super) fn said(s: &State, id: &str, now: DateTime<Utc>) -> Option<String> {
    row(s, id, false, now).why
}

/// What `id` waits for, for its row; `None` where it waits for nothing the state knows.
fn words(s: &State, id: &str, why: &Why, now: DateTime<Utc>) -> Option<String> {
    let pull = |judged: bool| {
        s.prs.iter().find_map(|(name, p)| match p {
            PrLifecycle::Open(o) if o.implementer.as_deref() == Some(id) => {
                let told = |r: &Ready| matches!(r.told, Some(ToldSince::Changes(_)));
                let changes = matches!(o.verdict, VerdictState::Changes { .. })
                    || o.ready.as_ref().is_some_and(told);
                let ready = o.ready.is_some() && o.verdict == VerdictState::None;
                let (_, name) = name.rsplit_once('/').unwrap_or(("", name));
                (if judged { changes } else { ready }).then(|| name.to_string())
            }
            _ => None,
        })
    };
    Some(match why {
        Why::Limit => "waits: quota".into(),
        Why::Asked => {
            let open = s.asks.values().filter_map(|a| Some((a, a.open()?)));
            let mine: Vec<_> = open.filter(|(_, q)| q.by == id).collect();
            if mine.iter().any(|(a, _)| s.operators_open(a).is_some()) {
                "waits: your answer".into()
            } else if let Some(who) = mine.iter().find_map(|(_, q)| s.answerer(q)) {
                format!("waits: an answer of {}", short(&who))
            } else {
                "waits: an answer".into()
            }
        }
        Why::Held(_)
            if let Some(AgentHold::Kept { b, .. }) = crate::doctor::holds_of(s, id, now).next() =>
        {
            let until = b.quiet_until().format("%-d %b %H:%MZ");
            format!("kept at rest until {until}: {}", b.what)
        }
        Why::Held(what) => {
            let what = what.strip_prefix("held: ").unwrap_or(what);
            // The row has room for what holds it; who and until when are in its task.
            let what = what.split(" · ").next().unwrap_or(what);
            let what = what.strip_prefix("waits for ").unwrap_or(what);
            format!("waits: {what}")
        }
        Why::OwnJob => "waits: its own job".into(),
        Why::ReviewToAnswer => format!("has a review of {} to answer", pull(true)?),
        Why::InReview => format!("waits: review of {}", pull(false)?),
        Why::Told => "was told something and has not answered".into(),
        Why::OwesTask | Why::Ended | Why::Full | Why::Free => return None,
    })
}

#[cfg(test)]
mod told {
    use super::*;

    /// The rest holds for half an hour, so its words name no moment.
    #[test]
    fn an_agent_told_something_has_not_answered() {
        let said = words(&State::default(), "agent:h/s/a", &Why::Told, Utc::now());
        assert_eq!(
            said.as_deref(),
            Some("was told something and has not answered")
        );
    }
}
