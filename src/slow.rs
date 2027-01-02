//! Slow work is rung, not just listed: `[slow]` in fleet.toml. A task past its expected time
//! rings owner-first (`due`). A blocked task others wait behind (`chains`) and an ask left
//! open (`asks`) ring the root; a stall only a person can clear raises one ask (`escalations`).
//! Once a day the root gets a digest (`digest`). The decisions
//! are pure; the host runs them against the log.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};

use crate::brief::spawn_task;
use crate::event::{Event, Known, MsgSent, TellKind};
use crate::fleet_config::{SlowConfig, load_in};
use crate::host::Host;
use crate::hub::{FNV_START, fnv1a};
use crate::state::{Spawn, State, task_project};

/// A tell due now: `SLOW` (ref: the task), `CHAIN` (the blocker), `DECISION` (the ask) or
/// `DIGEST` (`digest:<date>`).
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub to: String,
    pub kind: &'static str,
    pub reference: String,
    pub text: String,
}

/// The expected duration a spawn carries. The flag wins; without one, the profile's p90
/// minutes-to-done over 14 days; without that history, the project's default.
pub fn resolve(
    events: &[crate::event::Event],
    now: DateTime<Utc>,
    profile: &str,
    flag: Option<u64>,
    cfg: &SlowConfig,
) -> crate::event::Expect {
    use crate::event::{Expect, ExpectSource};
    if let Some(seconds) = flag {
        return Expect {
            seconds,
            source: ExpectSource::Flag,
        };
    }
    let card = crate::scorecard::compute(
        events,
        now,
        chrono::Duration::days(14),
        crate::scorecard::By::Profile,
    );
    if let Some(row) = card.rows.iter().find(|r| r.key == profile)
        && row.to_done_min.n > 0
    {
        return Expect {
            seconds: row.to_done_min.p90.max(1).saturating_mul(60),
            source: ExpectSource::ProfileP90,
        };
    }
    Expect {
        seconds: cfg.default_expect.saturating_mul(60),
        source: ExpectSource::Default,
    }
}

fn source(source: crate::event::ExpectSource) -> &'static str {
    match source {
        crate::event::ExpectSource::Flag => "flag",
        crate::event::ExpectSource::ProfileP90 => "profile p90",
        crate::event::ExpectSource::Default => "default",
    }
}

fn text(
    s: &State,
    owner: &str,
    assigned_at: DateTime<Utc>,
    expect: crate::event::Expect,
    now: DateTime<Utc>,
) -> String {
    let state = s
        .agents
        .get(owner)
        .map(|a| format!("{:?}", a.state).to_lowercase())
        .unwrap_or_else(|| "down".into());
    let report = s.reports.get(owner).map_or_else(
        || "no report yet".to_string(),
        |r| {
            format!(
                "last {} {} ago: {}",
                r.kind,
                crate::ui::ago(now, r.since),
                r.text
            )
        },
    );
    let expected = crate::ui::ago(now, now - chrono::Duration::seconds(expect.seconds as i64));
    format!(
        "open {}; expected {} ({}); owner {} {state}; {report}",
        crate::ui::ago(now, assigned_at),
        expected,
        source(expect.source),
        crate::agent_id::short(owner),
    )
}

/// How high up the ladder an assignment has climbed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rung {
    Owner,
    Lead,
    Root,
}

/// The ladder of one assignment, derived from its age: nothing is stored, and a reassignment
/// is a new assignment with a new age, so it starts at `OnTime`. Who was already rung is the
/// log since `assigned_at` (`due`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ladder {
    OnTime,
    Rung(Rung),
}

impl Ladder {
    /// The one transition table: each rung is entered strictly past its multiplier, one step
    /// at a time and never backwards. `None`: no move.
    fn next(self, over: f64, k: &[f64; 3]) -> Option<Ladder> {
        match self {
            Ladder::OnTime if over > k[0] => Some(Ladder::Rung(Rung::Owner)),
            Ladder::Rung(Rung::Owner) if over > k[1] => Some(Ladder::Rung(Rung::Lead)),
            Ladder::Rung(Rung::Lead) if over > k[2] => Some(Ladder::Rung(Rung::Root)),
            _ => None,
        }
    }

    /// The position of an assignment `over` times its expected duration old.
    fn at(over: f64, k: &[f64; 3]) -> Ladder {
        let mut at = Ladder::OnTime;
        while let Some(next) = at.next(over, k) {
            at = next;
        }
        at
    }
}

/// The slow-task notices due now. Pure: no I/O, no clock past the `now` it is given. `cfg`
/// gives a task's project config. Every recipient rung fires at most once per assignment:
/// `unsent` over the log since `assigned_at` is the memory, so a reassigned task starts its
/// ladder again.
pub fn due(
    s: &State,
    events: &[crate::event::Event],
    host: &str,
    now: DateTime<Utc>,
    cfg: &dyn Fn(&str) -> SlowConfig,
) -> Vec<Notice> {
    let mut out = Vec::new();
    for (task_id, t) in &s.tasks {
        if t.state().is_terminal() {
            continue;
        }
        let Some(owner) = t.owner() else {
            continue;
        };
        let Some(a) = s.agents.get(owner) else {
            continue;
        };
        if a.host != host {
            continue;
        }
        if matches!(
            s.roles.get(owner).map(|r| r.level),
            Some(crate::event::Level::DomainLead | crate::event::Level::RootCoordinator)
        ) {
            continue;
        }
        // Parked on a limit that has not lifted: its task waits on the limit, not on it (#808).
        if crate::stuck::limited(s, owner, now) {
            continue;
        }
        let Some(assigned_at) = t.assigned_at() else {
            continue;
        };
        let c = cfg(&t.project);
        let expect = t.expect.unwrap_or(crate::event::Expect {
            seconds: c.default_expect.saturating_mul(60),
            source: crate::event::ExpectSource::Default,
        });
        if expect.seconds == 0 {
            continue;
        }
        let age_s = (now - assigned_at).num_seconds().max(0) as f64;
        if age_s < 30.0 * 60.0 {
            continue;
        }
        let over = age_s / expect.seconds as f64;
        let Ladder::Rung(reached) = Ladder::at(over, &c.k) else {
            continue;
        };
        let rung = reached as usize;
        // A role lead goes through `escalate`, which passes a dead one up its chain.
        let lead = lead_of(s, owner, t);
        // A lead that owns this work takes the last rung too. When it cannot read, the
        // root remains the fallback for a notice needing action.
        let last = s.reporting_lead(owner, now);
        // An owner — and an escalation — outside the fleet tree is never rung.
        // An owner that waits on someone else is not the one who is slow (#456): its lead and
        // the root (or the reporting lead) still hear on their rungs.
        let owner_rung = waiting_on(s, owner, task_id, t).is_none().then_some(owner);
        let recipients = [
            owner_rung,
            lead,
            last.as_deref().or_else(|| s.coordinator()),
        ]
        .map(|o| o.filter(|t| s.in_tree(t)));
        let text = text(s, owner, assigned_at, expect, now);
        let mut seen = std::collections::BTreeSet::new();
        for to in recipients
            .iter()
            .take(rung + 1)
            .flatten()
            .map(|to| to.to_string())
        {
            if !seen.insert(to.clone()) {
                continue;
            }
            if crate::watch::unsent(events, vec![to.clone()], "SLOW", task_id, assigned_at)
                .is_empty()
            {
                continue;
            }
            out.push(Notice {
                to,
                kind: "SLOW",
                reference: task_id.clone(),
                text: text.clone(),
            });
        }
    }
    out
}

/// What the open task `id`'s owner waits on from someone else, if anything (#456): the task
/// asks for input, a blocker or ask it raised on this task is open, or a PR it sent `READY` for
/// while on this task waits on its review, verdict or merge with no `changes` verdict at that sha.
pub fn waiting_on(s: &State, owner: &str, id: &str, t: &crate::state::Task) -> Option<String> {
    waiting(s, owner, id, t).map(|(reason, _)| reason)
}

/// Whether the lead this work's next move belongs to is the root itself: the lead the task
/// names or the owner's escalation, or the root as the fallback when neither exists. Work
/// waiting on the root is the coordinator's own decision, never noise (#456).
fn lead_is_root(s: &State, owner: &str, t: &crate::state::Task) -> bool {
    let root = s.coordinator();
    match lead_of(s, owner, t).or(t.lead.as_deref()) {
        Some(l) => Some(l) == root,
        None => true,
    }
}

/// What the task waits on, and whether the one who must move is the root itself. The
/// coordinator's digest drops a wait on anyone else but keeps its own — those are the
/// decisions, blockers and READY PRs the ring exists for (#456).
fn waiting(s: &State, owner: &str, id: &str, t: &crate::state::Task) -> Option<(String, bool)> {
    if t.state() == crate::event::TaskState::InputRequired {
        return Some(("input from its lead".into(), lead_is_root(s, owner, t)));
    }
    let this = |task: &Option<String>| task.as_deref() == Some(id);
    if let Some(b) = s
        .blockers
        .values()
        .find(|b| b.by == owner && this(&b.task) && !s.blocker_answered(owner, b))
    {
        // An unowned blocker with a pid or an `unblocks_when` lifts itself — the host resolves
        // it once the process exits or the condition holds — so only one with neither waits on
        // the root handing it out; listing a wait on a running build is the noise #456 cuts.
        let self_lifting = b.pid.is_some() || b.unblocks_when.is_some();
        let on_root = !self_lifting
            && b.owner
                .as_deref()
                .is_none_or(|o| Some(o) == s.coordinator());
        return Some((format!("its blocker: {}", b.what), on_root));
    }
    if s.asks
        .values()
        .any(|a| a.open().is_some_and(|a| a.by == owner && this(&a.task)))
    {
        // An ask waits on whoever answers — the owner's lead — never on the asker; the root
        // hears an old one as a DECISION of its own either way.
        return Some(("an answer to its ask".into(), false));
    }
    // ponytail: a READY names no task, so "of this task" is a READY sent since the assignment.
    let since = t.assigned_at()?;
    s.prs.iter().find_map(|(key, p)| match p {
        crate::pr_lifecycle::PrLifecycle::Open(open) => {
            let r = open.ready.as_ref()?;
            let changes = matches!(&open.verdict, crate::pr_lifecycle::VerdictState::Changes { sha, .. }
                if crate::pr_lifecycle::same_sha(sha, &r.sha));
            (r.worker == owner && r.at >= since && !changes).then(|| {
                // Unreviewed or approved-not-merged alike: the review and the merge are the
                // lead's move.
                (
                    format!("the review and merge of {key}"),
                    lead_is_root(s, owner, t),
                )
            })
        }
        _ => None,
    })
}

/// A task owner's lead: a role lead goes through `escalate`, which passes a dead one up its
/// chain; else the lead the task was assigned with.
fn lead_of<'a>(s: &'a State, owner: &str, t: &'a crate::state::Task) -> Option<&'a str> {
    if s.roles.get(owner).is_some_and(|r| r.lead.is_some()) {
        crate::doctor::escalate(s, owner)
    } else {
        t.lead.as_deref()
    }
}

/// The root, when it runs on `host`: the fleet-wide notices are sent once, from its host.
fn root_here<'a>(s: &'a State, host: &str) -> Option<&'a str> {
    s.coordinator()
        .filter(|r| s.agents.get(r).is_some_and(|a| a.host == host))
}

fn task_name(id: &str) -> &str {
    id.strip_prefix("task:").unwrap_or(id)
}

fn open(s: &State, id: &str) -> bool {
    s.tasks.get(id).is_some_and(|t| !t.state().is_terminal())
}

/// Open tasks that wait, directly or through others, on `head`.
fn behind<'a>(s: &'a State, head: &'a str) -> Vec<&'a str> {
    let mut waits: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
    for (id, t) in &s.tasks {
        if !t.state().is_terminal() {
            for on in &t.blocked_by {
                waits.entry(on.as_str()).or_default().push(id);
            }
        }
    }
    let mut seen = std::collections::BTreeSet::from([head]);
    let mut out: Vec<&str> = Vec::new();
    let mut todo = vec![head];
    while let Some(x) = todo.pop() {
        for id in waits.get(x).into_iter().flatten() {
            if seen.insert(*id) {
                out.push(id);
                todo.push(id);
            }
        }
    }
    out
}

/// One line per blocker that holds an open task others wait behind: the chain.
fn chain_lines(
    s: &State,
    now: DateTime<Utc>,
    min: Duration,
) -> Vec<(String, DateTime<Utc>, String)> {
    let mut out = Vec::new();
    for (id, b) in &s.blockers {
        let Some(head) = b.task.as_deref().filter(|h| open(s, h)) else {
            continue;
        };
        if now - b.since < min {
            continue;
        }
        let waiting = behind(s, head);
        if waiting.is_empty() {
            continue;
        }
        let owner = b
            .owner
            .as_deref()
            .map_or(String::new(), |o| format!(" (owner {o})"));
        let waiting: Vec<&str> = waiting.into_iter().map(task_name).collect();
        out.push((
            id.clone(),
            b.since,
            format!(
                "{} blocked {}: {}{owner}; waiting behind it: {}",
                task_name(head),
                crate::ui::ago(now, b.since),
                b.what,
                waiting.join(", ")
            ),
        ));
    }
    out.sort_by_key(|(_, since, _)| *since);
    out
}

/// `CHAIN` to the root, once per blocker: a blocker older than `chain_min` holds a task that
/// other open tasks wait behind (`task.dep.added`).
pub fn chains(
    s: &State,
    events: &[crate::event::Event],
    host: &str,
    now: DateTime<Utc>,
    cfg: &SlowConfig,
) -> Vec<Notice> {
    let Some(root) = root_here(s, host) else {
        return Vec::new();
    };
    chain_lines(s, now, Duration::minutes(cfg.chain_min as i64))
        .into_iter()
        .filter(|(id, _, _)| {
            !crate::watch::unsent(
                events,
                vec![root.to_string()],
                "CHAIN",
                id,
                DateTime::<Utc>::MIN_UTC,
            )
            .is_empty()
        })
        .map(|(id, _, text)| Notice {
            to: root.to_string(),
            kind: "CHAIN",
            reference: id,
            text,
        })
        .collect()
}

/// An ask still worth a decision: a host's escalation (withdrawn when its cause clears), its
/// asker is up, or its task is still open. An ask left by
/// an agent long gone, about nothing open, is not news.
fn live_ask(s: &State, a: &crate::state::Ask) -> bool {
    a.cause.is_some()
        || s.agents.contains_key(&a.by)
        || a.task.as_deref().is_some_and(|t| open(s, t))
}

/// What an ask holds: its own task and every open task with a blocker it owns.
fn ask_line(s: &State, id: &str, a: &crate::state::Ask, now: DateTime<Utc>) -> String {
    let mut holds: Vec<&str> = a
        .task
        .as_deref()
        .filter(|t| open(s, t))
        .into_iter()
        .collect();
    for b in s.blockers.values() {
        if b.owner.as_deref() == Some(id)
            && let Some(t) = b.task.as_deref().filter(|t| open(s, t))
            && !holds.contains(&t)
        {
            holds.push(t);
        }
    }
    let holds = if holds.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = holds.into_iter().map(task_name).collect();
        format!("; holds {}", names.join(", "))
    };
    let action = a
        .recommendation
        .as_deref()
        .filter(|_| escalation(a))
        .map_or(String::new(), |r| format!("; the one action: {r}"));
    format!(
        "open {}: {} (asked by {}){holds}{action}",
        crate::ui::ago(now, a.since),
        a.question,
        crate::agent_id::short(&a.by)
    )
}

/// Why an open ask is likely moot, when it is: its task reached a terminal state, or the
/// `<owner>/<repo>#<n>` its question or context names had its merge lifecycle end
/// (`merge.done` — the PR merged or was found closed).
fn moot(s: &State, a: &crate::state::Ask) -> Option<String> {
    if let Some(id) = a.task.as_deref()
        && let Some(t) = s.tasks.get(id)
        && t.state().is_terminal()
    {
        let state = format!("{:?}", t.state()).to_lowercase();
        return Some(format!("{} is {state}", task_name(id)));
    }
    let context = a.context.as_deref().unwrap_or_default();
    if let Some((slug, n)) = s.pr_in(&a.question, context)
        && s.pr_ended(&State::verdict_key(&slug, n))
    {
        return Some(format!("{slug}#{n} is merged or closed"));
    }
    None
}

/// A host's escalation (#567): rung at once, not after `ask_min`.
fn escalation(a: &crate::state::Ask) -> bool {
    a.by.starts_with("host:") && a.cause.is_some() && !a.no_stall()
}

/// Who an ask the Inbox does not hold goes to at once: the asker's lead when it is up, else
/// the root. `None` for an ask the Inbox holds (a host, or an implementation lead or higher).
pub(crate) fn ask_target<'a>(s: &'a State, a: &crate::state::Ask) -> Option<&'a str> {
    let role = s.roles.get(&a.by);
    if a.by.starts_with("host:")
        || role.is_some_and(|r| r.level >= crate::event::Level::ImplementationLead)
    {
        return None;
    }
    role.and_then(|r| r.lead.as_deref())
        .filter(|l| s.agents.contains_key(l))
        .or_else(|| s.coordinator())
}

/// `DECISION` to the root, once per ask open longer than `ask_min`, and once per host
/// escalation at once (a ring lost on the way is sent again on the next pass). An ask the
/// Inbox does not hold also rings its lead, or the root, at once (#920).
pub fn asks(
    s: &State,
    events: &[crate::event::Event],
    host: &str,
    now: DateTime<Utc>,
    cfg: &SlowConfig,
) -> Vec<Notice> {
    let Some(root) = root_here(s, host) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, a) in s
        .asks
        .iter()
        .filter_map(|(id, a)| s.operators_open(a).map(|a| (id, a)))
    {
        if !live_ask(s, a) {
            continue;
        }
        let late = escalation(a) || now - a.since >= Duration::minutes(cfg.ask_min as i64);
        let mut to = vec![];
        if late {
            to.push(root);
        }
        if let Some(t) = ask_target(s, a).filter(|t| !to.contains(t)) {
            to.push(t);
        }
        for t in to {
            if !crate::watch::unsent(
                events,
                vec![t.to_string()],
                "DECISION",
                id,
                DateTime::<Utc>::MIN_UTC,
            )
            .is_empty()
            {
                out.push(Notice {
                    to: t.to_string(),
                    kind: "DECISION",
                    reference: id.clone(),
                    text: ask_line(s, id, a, now),
                });
            }
        }
    }
    out
}

/// The slow-work digest: per lead, the five open tasks furthest past their expected time;
/// then the blocked chains and the open asks, oldest first.
pub fn digest(s: &State, now: DateTime<Utc>, cfg: &dyn Fn(&str) -> SlowConfig) -> String {
    use std::fmt::Write;
    let mut per: std::collections::BTreeMap<String, Vec<(f64, String)>> = Default::default();
    let mut waits: Vec<String> = Vec::new();
    for (id, t) in &s.tasks {
        let (Some(owner), Some(at)) = (t.owner(), t.assigned_at()) else {
            continue;
        };
        if t.state().is_terminal() || !s.agents.contains_key(owner) {
            continue;
        }
        if matches!(
            s.roles.get(owner).map(|r| r.level),
            Some(crate::event::Level::DomainLead | crate::event::Level::RootCoordinator)
        ) {
            continue;
        }
        // Work that waits on a person — its blocker, its ask, its lead's input, its
        // review — is not slow work however old, and barely-over work is not worth the
        // coordinator's ring either (#456). What waits on the root itself is the
        // coordinator's own decision: never dropped, listed under "waits on you".
        if let Some((reason, on_root)) = waiting(s, owner, id, t) {
            if on_root {
                waits.push(format!(
                    "{} ({}){} — {reason}",
                    task_name(id),
                    crate::agent_id::short(owner),
                    t.own_title(id).map_or(String::new(), |x| format!(": {x}"))
                ));
            }
            continue;
        }
        let expect = t
            .expect
            .map_or(cfg(&t.project).default_expect.saturating_mul(60), |e| {
                e.seconds
            })
            .max(1);
        let age = (now - at).num_seconds().max(0);
        let ratio = age as f64 / expect as f64;
        // The digest is the root's own surface: slow enough to ring the root means the
        // root's rung of the project's ladder, and anything a day old is always listed,
        // whatever its expected time (#456).
        let rung = cfg(&t.project).k.last().copied().unwrap_or(2.0);
        if ratio < rung && age < 24 * 3600 {
            continue;
        }
        let lead = lead_of(s, owner, t).map_or("(no lead)".to_string(), |l| {
            crate::agent_id::short(l).to_string()
        });
        per.entry(lead).or_default().push((
            ratio,
            format!(
                "{} {} of {} expected ({}){}",
                task_name(id),
                crate::ui::ago(now, at),
                crate::ui::ago(now, now - Duration::seconds(expect as i64)),
                crate::agent_id::short(owner),
                t.own_title(id).map_or(String::new(), |x| format!(": {x}"))
            ),
        ));
    }
    // Empty sections print nothing: a line the coordinator cannot act on is noise, and a
    // digest of only empty sections is never sent at all (#456).
    let mut o = String::new();
    if !per.is_empty() {
        let _ = writeln!(o, "Slow work, by lead (top 5 by age / expected):");
    }
    for (lead, mut rows) in per {
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        let _ = writeln!(o, "  {lead}:");
        for (ratio, line) in rows.into_iter().take(5) {
            let _ = writeln!(o, "    {ratio:.1}x {line}");
        }
    }
    if !waits.is_empty() {
        waits.sort();
        let _ = writeln!(o, "Waits on you:");
        for line in &waits {
            let _ = writeln!(o, "  {line}");
        }
    }
    let chains = chain_lines(s, now, Duration::zero());
    if !chains.is_empty() {
        let _ = writeln!(o, "Blocked chains:");
    }
    for (_, _, line) in chains {
        let _ = writeln!(o, "  {line}");
    }
    let mut open_asks: Vec<(&String, &crate::state::Ask)> = Vec::new();
    let mut moot_asks: Vec<(&String, &crate::state::Ask, String)> = Vec::new();
    for (id, a) in s
        .asks
        .iter()
        .filter_map(|(id, a)| s.operators_open(a).map(|a| (id, a)))
        .filter(|(_, a)| live_ask(s, a))
    {
        match moot(s, a) {
            Some(why) => moot_asks.push((id, a, why)),
            None => open_asks.push((id, a)),
        }
    }
    open_asks.sort_by_key(|(_, a)| a.since);
    moot_asks.sort_by_key(|(_, a, _)| a.since);
    if !open_asks.is_empty() {
        let _ = writeln!(o, "Open asks:");
    }
    for (id, a) in open_asks {
        let _ = writeln!(o, "  {}", ask_line(s, id, a, now));
    }
    if !moot_asks.is_empty() {
        let _ = writeln!(o, "Likely moot asks:");
    }
    for (id, a, why) in moot_asks {
        let _ = writeln!(
            o,
            "  {} — {why}; withdraw: agent-fleet ask withdraw {id} --reason \"<why>\"",
            ask_line(s, id, a, now)
        );
    }
    o.trim_end().to_string()
}

/// The headline of each advice on a lead (`lead_watch::advised`).
pub fn lead_lines(s: &State, config_dir: Option<&std::path::Path>) -> Vec<String> {
    let advice = crate::lead_watch::advised(s, config_dir);
    advice.into_iter().map(|a| a.headline).collect()
}

/// `digest` with a line for each lead that is over its limits (#2009).
pub fn with_leads(mut digest: String, leads: &[String]) -> String {
    if !leads.is_empty() {
        if !digest.is_empty() {
            digest.push('\n');
        }
        digest.push_str("Leads over their limits:");
        for line in leads {
            digest.push_str("\n  ");
            digest.push_str(line);
        }
    }
    digest
}

/// `DIGEST` to the root once a day, at or after `digest_at` in the host's local time.
#[allow(clippy::too_many_arguments)]
pub fn digest_due(
    s: &State,
    events: &[crate::event::Event],
    host: &str,
    now: DateTime<Utc>,
    today: NaiveDate,
    local: NaiveTime,
    cfg: &SlowConfig,
    project: &dyn Fn(&str) -> SlowConfig,
    leads: &dyn Fn() -> Vec<String>,
) -> Option<Notice> {
    let root = root_here(s, host)?;
    if local < cfg.digest_time()? {
        return None;
    }
    let reference = format!("digest:{today}");
    if crate::watch::unsent(
        events,
        vec![root.to_string()],
        "DIGEST",
        &reference,
        DateTime::<Utc>::MIN_UTC,
    )
    .is_empty()
    {
        return None;
    }
    let text = with_leads(digest(s, now, project), &leads());
    // Nothing slow, blocked or asked: the coordinator cannot act on an empty digest, so
    // none is sent — the reference stays unsent and the next pass checks again (#456).
    if text.is_empty() {
        return None;
    }
    Some(Notice {
        to: root.to_string(),
        kind: "DIGEST",
        reference,
        text,
    })
}

// ---------- #567: a stall only a person can clear ----------

/// What the root's host does about a stall only a person can clear: raise its one ask (and ring
/// the root `to` as `DECISION` at once), or withdraw the ask once the cause cleared.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Raise {
        to: String,
        cause: String,
        question: String,
        action: String,
    },
    Withdraw {
        ask: String,
        reason: String,
    },
}

/// One spawn or agent a person-only cause holds.
struct Held<'a> {
    agent: &'a str,
    since: DateTime<Utc>,
    repo: Option<&'a str>,
    prs: Vec<String>,
}

/// One card per `<cause>@<host>`: what holds, what clears it, and who waits.
#[derive(Default)]
struct Card<'a> {
    what: String,
    action: String,
    until: Option<DateTime<Utc>>,
    held: Vec<Held<'a>>,
    /// `claude-trust` alone: when the hold of each repository began.
    began: BTreeMap<Option<&'a str>, DateTime<Utc>>,
}

/// The dialogs the fleet never answers, by the cause text the spawn or stuck check gives them.
fn dialog(text: &str) -> Option<&'static str> {
    use crate::program::screen::{
        CLAUDE_OFFER_CAUSE, CLAUDE_TRUST_CAUSE, CLAUDE_WOULD_ASK, HOOK_REVIEW_CAUSE,
        SWITCH_PICKER_CAUSE,
    };
    [
        (CLAUDE_TRUST_CAUSE, "claude-trust"),
        // Refused before a pane was made (#489).
        (CLAUDE_WOULD_ASK, "claude-trust"),
        (CLAUDE_OFFER_CAUSE, "claude-renderer"),
        (HOOK_REVIEW_CAUSE, "codex-hooks"),
        (SWITCH_PICKER_CAUSE, "codex-picker"),
    ]
    .into_iter()
    .find(|(c, _)| text.contains(c))
    .map(|(_, k)| k)
}

/// The PRs an agent's work names: its spawn's `why` (a reviewer's PR) and its latest report.
fn prs_of(s: &State, agent: &str, why: Option<&str>) -> Vec<String> {
    let report = s.reports.get(agent);
    [
        why.map(|w| (w, "")),
        report.map(|r| (r.reference.as_str(), r.text.as_str())),
    ]
    .into_iter()
    .flatten()
    .filter_map(|(a, b)| s.pr_in(a, b))
    .map(|(slug, n)| format!("{slug}#{n}"))
    .collect()
}

/// The spawns refused for an untrusted folder that still hold: of each host, repository and
/// profile the newest one, until the coordinator was told the folder is trusted (#3346).
fn untrusted_spawns(s: &State) -> BTreeMap<(&str, &str, &str), (&str, &Spawn)> {
    let mut out: BTreeMap<_, (&str, &Spawn)> = BTreeMap::new();
    for (id, sp) in &s.spawns {
        if !refused_for_trust(s, sp) {
            continue;
        }
        let r = &sp.request;
        let key = (r.host.as_str(), r.repo.as_str(), r.profile.as_str());
        let newest = out.entry(key).or_insert((id.as_str(), sp));
        if sp.since > newest.1.since {
            *newest = (id.as_str(), sp);
        }
    }
    out.retain(|_, (_, sp)| !sp.trust_told && !cleared(s, sp));
    out
}

/// A spawn refused for an untrusted folder, unless its task ended before anybody heard of the
/// trust. One the coordinator was told of stays, so that it goes on hiding older ones.
fn refused_for_trust(s: &State, sp: &Spawn) -> bool {
    let refused = sp
        .result()
        .filter(|x| !x.ok)
        .and_then(|x| x.error.as_deref())
        .and_then(dialog);
    refused == Some("claude-trust") && (sp.trust_told || !ended(s, sp))
}

/// Whether `sp`'s own task ended after the start was asked for: nobody waits for that start
/// (#3359). A task the state does not know is not an ended one.
fn ended(s: &State, sp: &Spawn) -> bool {
    spawn_task(&sp.request)
        .and_then(|t| s.tasks.get(&t))
        .is_some_and(|t| t.state().is_terminal() && t.since > sp.since)
}

/// Whether what a failed spawn met is over: its agent is up, or a later spawn started in the
/// same repository on that host.
fn cleared(s: &State, sp: &Spawn) -> bool {
    let r = &sp.request;
    s.agents.contains_key(&r.agent)
        || s.spawns.values().any(|o| {
            o.request.host == r.host
                && o.request.repo == r.repo
                && o.since > sp.since
                && o.result().is_some_and(|x| x.ok)
        })
}

/// Tells the coordinator once that a folder a spawn of this host was refused for is trusted now,
/// asked of that folder with the profile's own config. Only the refusing host can see it. The
/// fleet never answers the question itself.
pub(crate) async fn tell_trusted(host: &Host, state: &State) {
    let Some(root) = state.coordinator() else {
        return;
    };
    let here = untrusted_spawns(state)
        .into_iter()
        .filter(|((h, ..), _)| *h == host.cfg.host);
    let mut checkouts = None;
    for ((_, repo, profile), (id, sp)) in here {
        // A newer start of them still stands unanswered: its end is told, not this one's.
        let standing = state.spawns.values().any(|o| {
            o.result().is_none()
                && o.since > sp.since
                && o.request.host == host.cfg.host
                && o.request.repo == repo
                && o.request.profile == profile
        });
        if standing {
            continue;
        }
        let checkouts =
            checkouts.get_or_insert_with(|| host.cfg.checkouts_now().unwrap_or_default());
        let Some((_, folder)) = checkouts.iter().find(|(r, _)| r.eq_ignore_ascii_case(repo)) else {
            continue;
        };
        // A file that does not load answers nothing: the next pass asks again.
        let Ok((cfg, _)) = load_in(folder, host.cfg.config_dir.as_deref()) else {
            continue;
        };
        let Some(prof) = cfg.profiles.get(profile) else {
            continue;
        };
        if crate::lean::trust_asked(prof, folder).is_some() {
            continue;
        }
        let mut env = host.presence(Known::MsgSent(MsgSent {
            to: root.to_string(),
            kind: TellKind::Unblocked.wire().into(),
            reference: id.to_string(),
            text: format!(
                "Claude Code trusts {repo} on {} now, so the spawn it refused can be made: \
                 if the work is still wanted, spawn {} again",
                host.cfg.host,
                crate::agent_id::short(&sp.request.agent)
            ),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        }));
        // Of the spawn alone, so the log takes it once, also from a restarted host.
        let at = sp.answered().unwrap_or(sp.since).timestamp_millis();
        let hash = fnv1a(FNV_START, format!("trusted {id}").as_bytes());
        env.id =
            ulid::Ulid::from_parts(u64::try_from(at).unwrap_or_default(), hash.into()).to_string();
        host.publish(env).await;
    }
}

/// The person-only causes holding now, by `<cause>@<host>`: a spawn that failed on, or an up
/// agent stopped at, a dialog the fleet never answers; an agent logged out; an agent out of
/// quota with no fallback running (raised only while its reset is far: `escalations`).
fn cards(s: &State, now: DateTime<Utc>) -> BTreeMap<String, Card<'_>> {
    use crate::event::StuckCause;
    let mut out: BTreeMap<String, Card> = BTreeMap::new();
    let spawn_of = |agent: &str| {
        s.spawns
            .values()
            .filter(|sp| sp.request.agent == agent)
            .max_by_key(|sp| sp.since)
    };
    let trust: BTreeSet<&str> = untrusted_spawns(s)
        .into_values()
        .map(|(id, _)| id)
        .collect();
    for (id, sp) in &s.spawns {
        let r = &sp.request;
        let Some(kind) = sp
            .result()
            .filter(|x| !x.ok)
            .and_then(|x| x.error.as_deref())
            .and_then(dialog)
        else {
            continue;
        };
        let since = sp.answered().unwrap_or(sp.since);
        let holds = match kind {
            "claude-trust" => trust.contains(id.as_str()),
            _ => !cleared(s, sp),
        };
        if !holds {
            continue;
        }
        let held = &mut out.entry(format!("{kind}@{}", r.host)).or_default().held;
        if held.iter().any(|h| h.agent == r.agent) {
            continue;
        }
        held.push(Held {
            agent: &r.agent,
            since,
            repo: Some(&r.repo),
            prs: prs_of(s, &r.agent, Some(&r.why)),
        });
    }
    // A claude reviewer refused up front (#585) holds the same cause; the fold drops it.
    for (key, r) in &s.review_trust {
        out.entry(format!("claude-trust@{}", r.host))
            .or_default()
            .held
            .push(Held {
                agent: key,
                since: r.since,
                repo: Some(&r.repo),
                prs: vec![r.pr.clone()],
            });
    }
    for (id, st) in &s.episodes {
        let Some(a) = s.agents.get(id) else { continue };
        let program = a.kind.as_deref().unwrap_or("its program");
        // A fallback still starting or running took the work.
        let fallback = || {
            s.spawns.values().any(|sp| {
                sp.request.replaces.as_deref() == Some(id.as_str())
                    && sp.result().is_none_or(|x| x.ok)
            })
        };
        let key = match (st.cause.kind(), dialog(&st.detail)) {
            (StuckCause::Quota, Some(kind)) if !fallback() => kind.to_string(),
            (StuckCause::Permission, Some(kind)) => kind.to_string(),
            (StuckCause::Account, _) => format!("login:{program}"),
            // Held until it lifts or a fallback runs; a near reset only holds back the raise.
            (StuckCause::Quota, None) if !fallback() => format!("quota:{program}"),
            _ => continue,
        };
        let sp = spawn_of(id);
        let card = out.entry(format!("{key}@{}", a.host)).or_default();
        card.until = match (card.until, st.cause.until()) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        };
        card.held.push(Held {
            agent: id,
            since: st.since,
            repo: sp.map(|sp| sp.request.repo.as_str()),
            prs: prs_of(s, id, sp.map(|sp| sp.request.why.as_str())),
        });
    }
    // The root has nobody above it to ring (#212). The card is for a root that does not react:
    // a `WAKE` reached it and no turn followed (#1852). What the tasks lack is the root's to
    // settle, so they alone raise nothing.
    if let crate::idle_state::Wake::Shown { agent, at } = &s.coordinator_wake
        && s.coordinator() == Some(agent.as_str())
        && let Some(a) = s.agents.get(agent)
        && a.state != crate::event::AgentState::Working
        && !s.coordinator_work(now).is_empty()
    {
        out.entry(format!("root-idle@{}", a.host))
            .or_default()
            .held
            .push(Held {
                agent,
                since: *at,
                repo: None,
                prs: Vec::new(),
            });
    }
    // Of each repository the first hold still standing. Only its newest refusal holds, so the
    // older ones count here, or a second one would pass for a repository new to the card.
    for (key, card) in &mut out {
        let Some(host) = key.strip_prefix("claude-trust@") else {
            continue;
        };
        let older = s.spawns.values().filter(|sp| {
            sp.request.host == host && refused_for_trust(s, sp) && !sp.trust_told && !cleared(s, sp)
        });
        for (repo, since) in card.held.iter().map(|h| (h.repo, h.since)) {
            let first = card.began.entry(repo).or_insert(since);
            *first = (*first).min(since);
        }
        for sp in older {
            if let Some(first) = card.began.get_mut(&Some(sp.request.repo.as_str())) {
                *first = (*first).min(sp.answered().unwrap_or(sp.since));
            }
        }
    }
    for (key, card) in &mut out {
        let (kind, host) = key.rsplit_once('@').unwrap_or((key, ""));
        let mut repos: Vec<&str> = card.held.iter().filter_map(|h| h.repo).collect();
        repos.sort();
        repos.dedup();
        let each = if repos.len() > 1 { "each: " } else { "" };
        let repos = if repos.is_empty() {
            "the repository".to_string()
        } else {
            repos.join(", ")
        };
        let agents: Vec<&str> = card
            .held
            .iter()
            .map(|h| crate::agent_id::short(h.agent))
            .collect();
        let agents = agents.join(", ");
        let program = kind.split_once(':').map_or("", |(_, p)| p);
        (card.what, card.action) = match kind.split_once(':').map_or(kind, |(k, _)| k) {
            "claude-trust" => (
                format!("Claude Code asks whether to trust {repos}"),
                format!(
                    "on {host}, run `claude` once in the checkout of {each}{repos} and accept that you trust the folder"
                ),
            ),
            "claude-renderer" => (
                "Claude Code offers its fullscreen renderer".to_string(),
                format!("on {host}, run `claude` once yourself and answer the offer"),
            ),
            "codex-hooks" => (
                format!("codex wants a hook in {repos} reviewed"),
                format!(
                    "on {host}, open codex once in a worktree of {repos} and trust the hook, or remove it"
                ),
            ),
            "codex-picker" => (
                "codex's model-switch picker waits".to_string(),
                format!(
                    "on {host}, answer the picker in the pane of {agents}, or give its profile an on_quota fallback"
                ),
            ),
            "root-idle" => (
                "the coordinator is idle with tasks open".to_string(),
                format!(
                    "on {host}, the coordinator took no turn on its WAKE: look at its pane and tell it to continue: {}",
                    crate::state::named_tasks(&s.coordinator_work(now))
                ),
            ),
            "login" => (
                format!("{program} is logged out"),
                format!("on {host}, run `{program}` and sign in again"),
            ),
            _ => (
                format!("{program} is out of quota with no fallback"),
                format!(
                    "give the profile an on_quota fallback with quota, or wait for {program} on {host} to reset at {}",
                    card.until
                        .map_or_else(|| "an unknown time".into(), |u| crate::ui::at(now, u))
                ),
            ),
        };
    }
    out
}

/// Review rounds after which a PR is too wide (#454).
const REVIEW_ROUNDS: u32 = 3;

/// A PR past `REVIEW_ROUNDS` whose CHANGES nobody fixed for `escalate_min` (#454): its lead splits
/// it or respawns its implementer. That is no question for a person, so it is a tell to
/// `State::review_lead`, once per CHANGES, from the implementer's host (#1326). A PR that waits
/// for nobody's fix, by a READY verdict, a newer READY or GitHub's approval, is not told (#1448).
pub fn wide_reviews(
    s: &State,
    events: &[Event],
    host: &str,
    now: DateTime<Utc>,
    cfg: &SlowConfig,
) -> Vec<Notice> {
    const ABOUT: &str = "too wide to converge";
    let mut out = Vec::new();
    for (pr, life) in &s.prs {
        let crate::pr_lifecycle::PrLifecycle::Open(o) = life else {
            continue;
        };
        let Some(who) = o.implementer.as_deref() else {
            continue;
        };
        if o.rounds <= REVIEW_ROUNDS
            || !o.changes_stand()
            || approved(s, pr, o)
            || s.agents.get(who).is_none_or(|a| a.host != host)
        {
            continue;
        }
        let Some(since) = o.open_changes().into_iter().map(|(_, at)| at).min() else {
            continue;
        };
        if now - since < Duration::minutes(cfg.escalate_min as i64) {
            continue;
        }
        // Whoever was told: a lead that is away for a while does not bring it to the root too.
        let told = events.iter().any(|e| {
            e.ts >= since
                && matches!(&e.body, crate::event::Body::Known(Known::MsgSent(m))
                    if m.kind == "NOTE" && m.reference == *pr && m.text.contains(ABOUT))
        });
        let repo = pr.rsplit_once('#').map_or(pr.as_str(), |(repo, _)| repo);
        let Some(to) = s.review_lead(who, repo, now).filter(|_| !told) else {
            continue;
        };
        out.push(Notice {
            to,
            kind: "NOTE",
            reference: pr.clone(),
            text: format!(
                "{pr} is in review round {}, {ABOUT}: its CHANGES has stood for {}. Split the PR or respawn its implementer {}, or let it go on; nobody else is asked",
                o.rounds,
                crate::ui::ago(now, since),
                crate::agent_id::short(who),
            ),
        });
    }
    out
}

/// Whether GitHub was last seen to call the PR approved at the head its READY names.
fn approved(s: &State, pr: &str, o: &crate::pr_lifecycle::OpenPr) -> bool {
    let Some(seen) = s.pr_states.get(pr).map(|p| &p.state) else {
        return false;
    };
    seen.review
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case("approved"))
        && match (&seen.head, &o.ready) {
            (Some(head), Some(ready)) => crate::pr_lifecycle::same_sha(head, &ready.sha),
            _ => false,
        }
}

/// What the escalation of `card` asks: the cause, then its cost now.
fn question(key: &str, card: &Card, now: DateTime<Utc>) -> String {
    let host = key.rsplit_once('@').map_or("", |(_, h)| h);
    let mut prs: Vec<&str> = card
        .held
        .iter()
        .flat_map(|h| h.prs.iter().map(String::as_str))
        .collect();
    prs.sort();
    prs.dedup();
    let hours: f64 = card
        .held
        .iter()
        .map(|h| (now - h.since).num_minutes().max(0) as f64 / 60.0)
        .sum();
    if key.starts_with("root-idle@") {
        return format!("{} on {host}, {hours:.1} h", card.what);
    }
    let n = card.held.len();
    let agents: Vec<&str> = card
        .held
        .iter()
        .map(|h| crate::agent_id::short(h.agent))
        .collect();
    format!(
        "{} on {host}: {n} agent{} blocked ({}), {hours:.1} h in all; PRs waiting: {}",
        card.what,
        if n == 1 { "" } else { "s" },
        agents.join(", "),
        if prs.is_empty() {
            "none".to_string()
        } else {
            prs.join(", ")
        }
    )
}

/// Minutes the root coordinator must sit idle after its `WAKE` before `root-idle` raises a card (#2352).
const ROOT_IDLE_MIN: i64 = 60;

/// The escalation steps due now, on the root's host only. A cause held for `escalate_min`
/// (`ROOT_IDLE_MIN` for `root-idle`) raises
/// one ask, unless one with that cause is open, or was answered or withdrawn since the cause
/// began: a second PR it blocks adds nothing. An escalation whose cause cleared is withdrawn.
pub fn escalations(s: &State, host: &str, now: DateTime<Utc>, cfg: &SlowConfig) -> Vec<Step> {
    let Some(root) = root_here(s, host) else {
        return Vec::new();
    };
    let min = Duration::minutes(cfg.escalate_min as i64);
    let cards = cards(s, now);
    let mut out = Vec::new();
    for (key, card) in &cards {
        let Some(since) = card.held.iter().map(|h| h.since).min() else {
            continue;
        };
        let mine = |a: &crate::state::Ask| {
            a.by.starts_with("host:") && a.cause.as_deref() == Some(key.as_str())
        };
        let open = s.asks.values().any(|x| match x {
            crate::state::AskState::Open(a) => mine(a),
            crate::state::AskState::Passed(p) => mine(&p.ask),
            crate::state::AskState::Pending(p) => mine(&p.ask),
            _ => false,
        });
        // A settled card covers what held when it was closed. A trust card covers only the
        // repositories it was raised for: one refused while it stood open is not in its text,
        // so one whose hold began after the raise is news (#3359).
        let trust = !card.began.is_empty();
        let covers = |raised: DateTime<Utc>, closed| if trust { raised } else { closed };
        let closed = s.asks.values().filter_map(|x| match x {
            crate::state::AskState::Answered(x) if mine(&x.ask) => Some(covers(x.ask.since, x.at)),
            crate::state::AskState::Withdrawn(x) if mine(&x.ask) => Some(covers(x.ask.since, x.at)),
            _ => None,
        });
        let closed = closed.max();
        let unseen = |t: &DateTime<Utc>| closed.is_none_or(|c| c < *t);
        let news = if trust {
            card.began.values().copied().filter(unseen).min()
        } else {
            Some(since).filter(unseen)
        };
        let Some(since) = news else { continue };
        let root_idle = key.starts_with("root-idle@");
        // Tasks already put before the operator, or fewer of them, are no news (#1779).
        let carded = root_idle && s.coordinator_work_ids(now).is_subset(&s.carded_for);
        let resets_soon = key.starts_with("quota:") && card.until.is_some_and(|u| u - now <= min);
        let wait = if root_idle {
            min.max(Duration::minutes(ROOT_IDLE_MIN))
        } else {
            min
        };
        if now - since < wait || open || carded || resets_soon {
            continue;
        }
        out.push(Step::Raise {
            to: root.to_string(),
            cause: key.clone(),
            question: question(key, card, now),
            action: card.action.clone(),
        });
    }
    for (id, a) in s
        .asks
        .iter()
        .filter_map(|(id, a)| a.open().map(|a| (id, a)))
    {
        if let Some(key) = a.cause.as_deref()
            && a.by.starts_with("host:")
            && !a.no_stall()
            && !cards.contains_key(key)
        {
            out.push(Step::Withdraw {
                ask: id.clone(),
                reason: format!(
                    "nothing waits on {key} any more: it cleared, or what it held is gone"
                ),
            });
        }
    }
    out
}

/// Open tasks whose age passed their expected duration are rung `SLOW`, owner first and then
/// up the escalation chain. The pure decision is `slow::due`; the log's `msg.sent` events are
/// its once-per-recipient memory.
pub(crate) async fn slow(host: &Host, state: &State, events: &[Event]) {
    let cfgs: BTreeMap<String, SlowConfig> = host
        .cfg
        .checkouts_now()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(repo, dir)| {
            let (fc, _) = load_in(&dir, host.cfg.config_dir.as_deref()).ok()?;
            Some((task_project(&repo).to_string(), fc.slow))
        })
        .collect();
    // The fleet-wide checks take the most sensitive value any repository sets.
    let mut each = cfgs.values();
    let first = each.next().cloned().unwrap_or_default();
    let fleet = each.fold(first, |mut f, c| {
        f.chain_min = f.chain_min.min(c.chain_min);
        f.ask_min = f.ask_min.min(c.ask_min);
        f.escalate_min = f.escalate_min.min(c.escalate_min);
        if c.digest_time() < f.digest_time() {
            f.digest_at = c.digest_at.clone();
        }
        f
    });
    let cfg = |project: &str| cfgs.get(project).cloned().unwrap_or_default();
    let now = Utc::now();
    let local = chrono::Local::now();
    let mut due = crate::slow::due(state, events, &host.cfg.host, now, &cfg);
    due.extend(crate::slow::chains(
        state,
        events,
        &host.cfg.host,
        now,
        &fleet,
    ));
    due.extend(crate::slow::wide_reviews(
        state,
        events,
        &host.cfg.host,
        now,
        &fleet,
    ));
    due.extend(crate::slow::asks(
        state,
        events,
        &host.cfg.host,
        now,
        &fleet,
    ));
    due.extend(crate::slow::digest_due(
        state,
        events,
        &host.cfg.host,
        now,
        local.date_naive(),
        local.time(),
        &fleet,
        &cfg,
        &|| lead_lines(state, host.cfg.config_dir.as_deref()),
    ));
    for n in due {
        host.publish(host.presence(Known::MsgSent(MsgSent {
            to: n.to,
            kind: n.kind.into(),
            reference: n.reference,
            text: n.text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        })))
        .await;
    }
    // #567: a stall only a person can clear raises one ask; `slow::asks` rings it next pass.
    for step in crate::slow::escalations(state, &host.cfg.host, now, &fleet) {
        match step {
            crate::slow::Step::Raise {
                cause,
                question,
                action,
                ..
            } => {
                host.publish(host.presence(Known::AskRaised(crate::event::AskRaised {
                    goal_yes: None,
                    addressee: None,
                    passes: vec![],
                    merge_yes: None,
                    builds: None,
                    note_options: vec![],
                    not_urgent: false,
                    rule: Some("only a person can clear it".into()),
                    why: Some("The host sees work held up that no agent can free.".into()),
                    lead: None,
                    reference: None,
                    question,
                    options: Vec::new(),
                    recommendation: Some(action),
                    context: None,
                    cause: Some(cause),
                })))
                .await;
            }
            crate::slow::Step::Withdraw { ask, reason } => {
                host.publish(
                    host.presence(Known::AskWithdrawn(crate::event::AskWithdrawn {
                        answer: None,
                        reason,
                        standing: None,
                        quoted: None,
                    }))
                    .re(ask),
                )
                .await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::State;
    use chrono::Duration;

    const WORKER: &str = "agent:h/s/worker";
    const LEAD: &str = "agent:h/s/lead";
    const ROOT: &str = "agent:h/s/root";
    const TASK: &str = "task:r/1";

    fn at(mins: i64) -> DateTime<Utc> {
        "2026-12-03T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(mins)
    }

    fn actor() -> Actor {
        Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        }
    }

    fn event(id: &str, mins: i64, project: &str, body: Known) -> Event {
        let mut e = Envelope::new(actor(), project, body);
        e.id = id.into();
        e.ts = at(mins);
        e.into_event()
    }

    fn up(id: &str, mins: i64, agent: &str) -> Event {
        event(
            id,
            mins,
            "p",
            Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Working,
                pane: None,
            }),
        )
    }

    fn role(id: &str, mins: i64, agent: &str, level: Level, lead: Option<&str>) -> Event {
        event(
            id,
            mins,
            "p",
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            }),
        )
    }

    fn assigned(mins: i64) -> Event {
        assigned_with_expect(mins, None)
    }

    fn assigned_with_expect(mins: i64, seconds: Option<u64>) -> Event {
        let expect = seconds.map(|seconds| Expect {
            seconds,
            source: ExpectSource::Flag,
        });
        let mut e = Envelope::new(
            actor(),
            "r",
            Known::TaskAssigned(TaskAssigned {
                expect,
                agent: WORKER.into(),
                lead: Some(LEAD.into()),
            }),
        )
        .task(TASK);
        e.id = "assign".into();
        e.ts = at(mins);
        e.into_event()
    }

    fn fixture() -> Vec<Event> {
        vec![
            up("up-worker", 0, WORKER),
            up("up-lead", 0, LEAD),
            up("up-root", 0, ROOT),
            role("role-worker", 0, WORKER, Level::Implementer, Some(LEAD)),
            role("role-lead", 0, LEAD, Level::DomainLead, Some(ROOT)),
            role("role-root", 0, ROOT, Level::RootCoordinator, None),
            assigned(0),
        ]
    }

    fn fold(events: &[Event]) -> State {
        let mut s = State::default();
        for e in events {
            s.apply(e);
        }
        s
    }

    fn due_at(s: &State, events: &[Event], mins: i64) -> Vec<Notice> {
        due(s, events, "h", at(mins), &|_| SlowConfig::default())
    }

    fn slow_msg(id: &str, mins: i64, to: &str) -> Event {
        event(
            id,
            mins,
            "r",
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: "SLOW".into(),
                reference: TASK.into(),
                text: "slow".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
    }

    fn report(id: &str, mins: i64, from: &str, kind: &str) -> Event {
        let mut e = event(
            id,
            mins,
            "r",
            Known::MsgSent(MsgSent {
                to: LEAD.into(),
                kind: kind.into(),
                reference: TASK.into(),
                text: "halfway".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        e.actor = Actor {
            kind: ActorKind::Agent,
            id: from.into(),
        };
        e
    }

    fn spawn_with_expect(seconds: u64) -> Event {
        event(
            "spawn",
            0,
            "r",
            Known::SpawnRequested(Box::new(SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                name: "worker".into(),
                agent: WORKER.into(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: Some(1),
                branch: "b".into(),
                profile: "p".into(),
                brief: "b".into(),
                level: None,
                lead: Some(LEAD.into()),
                worktree: None,
                replaces: None,
                handoff: None,
                takes_name: None,
                in_place: false,
                expect: Some(Expect {
                    seconds,
                    source: ExpectSource::Flag,
                }),
                mcp: Vec::new(),
                why: "w".into(),
            })),
        )
    }

    fn fixture_with_spawn(seconds: u64) -> Vec<Event> {
        let mut events = fixture();
        events.pop();
        events.push(spawn_with_expect(seconds));
        events.push(assigned_with_expect(0, Some(seconds)));
        events
    }

    #[test]
    fn escalation_reaches_the_lead_and_never_repeats_a_recipient() {
        let mut events = fixture();
        let s = fold(&events);
        assert_eq!(due_at(&s, &events, 61)[0].to, WORKER);

        events.push(slow_msg("slow-owner", 61, WORKER));
        let s = fold(&events);
        let got = due_at(&s, &events, 91);
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![LEAD],
            "the owner is already rung; past 1.5x the lead hears"
        );

        events.push(slow_msg("slow-lead", 91, LEAD));
        let s = fold(&events);
        let got = due_at(&s, &events, 121);
        assert!(got.is_empty(), "the lead owns the last rung too");

        events.push(slow_msg("slow-root", 121, ROOT));
        let s = fold(&events);
        assert!(due_at(&s, &events, 240).is_empty(), "once per assignment");
    }

    /// #808: a task whose owner is parked on a rate limit that has not lifted is not SLOW;
    /// after the reset it is.
    #[test]
    fn a_rate_limited_owners_task_is_not_slow_until_the_limit_lifts() {
        let events = fixture();
        let mut s = fold(&events);
        s.episodes.insert(
            WORKER.into(),
            crate::state::Stop {
                cause: crate::state::EpisodeCause::RateLimit {
                    until: Some(at(300)),
                },
                detail: String::new(),
                program: None,
                recorded: true,
                since: at(0),
                session: String::new(),
            },
        );
        assert!(due_at(&s, &events, 121).is_empty());
        assert!(!due_at(&s, &events, 301).is_empty());
    }

    #[test]
    fn the_ladder_climbs_one_rung_per_multiplier_and_never_back() {
        let k = [1.0, 1.5, 2.0];
        let at = |over| Ladder::at(over, &k);
        assert_eq!(at(1.0), Ladder::OnTime, "strictly past");
        assert_eq!(at(1.1), Ladder::Rung(Rung::Owner));
        assert_eq!(at(1.6), Ladder::Rung(Rung::Lead));
        assert_eq!(at(2.1), Ladder::Rung(Rung::Root));
        assert_eq!(at(99.0), Ladder::Rung(Rung::Root));
        for from in [
            Ladder::OnTime,
            Ladder::Rung(Rung::Owner),
            Ladder::Rung(Rung::Lead),
            Ladder::Rung(Rung::Root),
        ] {
            assert_eq!(
                from.next(0.0, &k),
                None,
                "a younger age never moves {from:?}"
            );
        }
        assert_eq!(
            Ladder::Rung(Rung::Root).next(99.0, &k),
            None,
            "the top is final"
        );
    }

    #[test]
    fn a_ring_for_an_earlier_assignment_does_not_satisfy_the_next_one() {
        let mut events = fixture();
        for (i, to) in [WORKER, LEAD, ROOT].into_iter().enumerate() {
            events.push(slow_msg(&format!("old-{i}"), 121, to));
        }
        let mut unassign = event(
            "unassign",
            130,
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        );
        unassign.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        unassign.task = Some(TASK.into());
        unassign.re = Some("assign".into());
        events.push(unassign);
        let mut again = assigned_with_expect(140, None);
        again.id = "assign-again".into();
        events.push(again);
        let s = fold(&events);
        let got = due_at(&s, &events, 140 + 121);
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![WORKER, LEAD],
            "the second assignment rings the whole ladder again"
        );
        let mut sent = events.clone();
        sent.push(slow_msg("new-lead", 140 + 121, LEAD));
        let s = fold(&sent);
        assert_eq!(
            due_at(&s, &sent, 140 + 122)
                .iter()
                .map(|n| n.to.as_str())
                .collect::<Vec<_>>(),
            vec![WORKER],
            "a ring of this assignment still dedupes"
        );
    }

    #[test]
    fn only_a_ring_since_the_current_assignment_counts() {
        let mut events = fixture();
        events.push(slow_msg("old-worker", 121, WORKER));
        let mut unassign = event(
            "unassign",
            130,
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        );
        unassign.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        unassign.task = Some(TASK.into());
        unassign.re = Some("assign".into());
        events.push(unassign);
        events.push(slow_msg("gap-lead", 135, LEAD));
        let mut again = assigned_with_expect(140, None);
        again.id = "assign-again".into();
        events.push(again);
        let all = |events: &[Event]| {
            due_at(&fold(events), events, 140 + 121)
                .iter()
                .map(|n| n.to.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            all(&events),
            vec![WORKER, LEAD],
            "a partial earlier ring and one in the gap before the reassignment do not count"
        );
        events.push(slow_msg("at-assign", 140, WORKER));
        assert_eq!(
            all(&events),
            vec![LEAD],
            "a ring stamped at the assignment instant counts for it"
        );
    }

    #[test]
    fn age_is_the_current_assignment_not_the_tasks_age() {
        let mut events = fixture();
        let mut unassign = event(
            "unassign",
            30,
            "r",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        );
        unassign.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        unassign.task = Some(TASK.into());
        unassign.re = Some("assign".into());
        events.push(unassign);
        let mut again = assigned_with_expect(40, None);
        again.id = "assign-again".into();
        events.push(again);
        let s = fold(&events);
        assert!(due_at(&s, &events, 100).is_empty(), "strictly past");
        assert_eq!(due_at(&s, &events, 101)[0].to, WORKER);
    }

    #[test]
    fn an_unmanaged_owner_is_never_rung_and_the_notice_starts_at_its_lead() {
        // WORKER is `agent.up` only — no spawn record, no role: a pane someone runs by hand.
        let events: Vec<Event> = fixture()
            .into_iter()
            .filter(|e| e.id != "role-worker")
            .collect();
        let s = fold(&events);
        assert!(
            due_at(&s, &events, 61).is_empty(),
            "rung 0 was the owner alone"
        );
        assert_eq!(
            due_at(&s, &events, 91)
                .iter()
                .map(|n| n.to.as_str())
                .collect::<Vec<_>>(),
            vec![LEAD],
            "its first rung is the lead's"
        );
    }

    #[test]
    fn a_domain_lead_or_root_owner_is_exempt() {
        for level in [Level::DomainLead, Level::RootCoordinator] {
            let mut events = fixture();
            events.push(role("role-again", 1, WORKER, level, Some(LEAD)));
            let s = fold(&events);
            assert!(due_at(&s, &events, 121).is_empty(), "{level:?}");
        }
    }

    /// #456: no SLOW to an owner that waits on someone else; its lead's rung still goes.
    #[test]
    fn an_owner_waiting_on_someone_else_gets_no_slow() {
        let s = fold(&fixture());
        let to_owner = |s: &State, mins| {
            due_at(s, &[], mins)
                .iter()
                .filter(|n| n.to == WORKER)
                .count()
        };
        assert_eq!(to_owner(&s, 121), 1, "a plain slow task rings its owner");
        let mut events = fixture();
        let mut input = Envelope::new(
            actor(),
            "r",
            Known::TaskState(TaskStateChanged {
                state: TaskState::InputRequired,
                reason: None,
            }),
        )
        .task(TASK);
        input.ts = at(1);
        let mut input = input.into_event();
        input.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        input.re = Some("assign".into());
        events.push(input);
        let s = fold(&events);
        assert!(waiting_on(&s, WORKER, TASK, &s.tasks[TASK]).is_some());
        assert_eq!(to_owner(&s, 121), 0);
        assert!(
            due_at(&s, &events, 10_000).iter().any(|n| n.to == LEAD),
            "the lead still hears"
        );
        // A READY for an open PR: it waits on the review and the merge.
        let mut events = fixture();
        let mut ready = report("ready", 2, WORKER, "READY");
        if let Body::Known(Known::MsgSent(m)) = &mut ready.body {
            m.reference = "o/r#7".into();
            m.text = "gates green at 0123456789abcdef0123456789abcdef01234567".into();
        }
        events.push(ready.clone());
        let s = fold(&events);
        assert!(
            waiting_on(&s, WORKER, TASK, &s.tasks[TASK]).is_some_and(|w| w.contains("o/r#7")),
            "{:?}",
            s.prs
        );
        assert_eq!(to_owner(&s, 121), 0);
        // A changes verdict at that READY's sha: the next move is the owner's own.
        let mut changes = event(
            "verdict",
            3,
            "r",
            Known::ReviewVerdict(ReviewVerdict {
                repo: "o/r".into(),
                pr: 7,
                sha: "0123456789abcdef0123456789abcdef01234567".into(),
                verdict: Verdict::Changes,
                at_head: None,
            }),
        );
        changes.actor = Actor {
            kind: ActorKind::Agent,
            id: LEAD.into(),
        };
        let mut with_changes = events.clone();
        with_changes.push(changes);
        let s = fold(&with_changes);
        assert_eq!(
            waiting_on(&s, WORKER, TASK, &s.tasks[TASK]),
            None,
            "{:?}",
            s.prs
        );
        assert_eq!(to_owner(&s, 121), 1);
        // A READY from before this task was assigned is another task's PR.
        let mut old = fixture();
        old.retain(|e| e.id != "assign");
        let mut early = ready;
        early.ts = at(-30);
        old.insert(0, early);
        old.push(assigned(0));
        let s = fold(&old);
        assert!(matches!(
            s.prs.get("o/r#7"),
            Some(crate::pr_lifecycle::PrLifecycle::Open(_))
        ));
        assert_eq!(waiting_on(&s, WORKER, TASK, &s.tasks[TASK]), None);
        // An ask or a blocker the owner raised on another task does not hold this one.
        let mut other = fixture();
        other.push(ask(WORKER, 5, Some("task:r/2")));
        let s = fold(&other);
        assert_eq!(waiting_on(&s, WORKER, TASK, &s.tasks[TASK]), None);
        let mut mine = fixture();
        mine.push(ask(WORKER, 5, Some(TASK)));
        let s = fold(&mine);
        assert!(waiting_on(&s, WORKER, TASK, &s.tasks[TASK]).is_some());
    }

    #[test]
    fn a_terminal_or_ownerless_task_is_not_slow() {
        let mut events = fixture();
        let mut terminal = Envelope::new(
            actor(),
            "r",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .task(TASK);
        terminal.id = "terminal".into();
        terminal.ts = at(62);
        let mut terminal = terminal.into_event();
        terminal.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        terminal.re = Some("assign".into());
        events.push(terminal);
        let s = fold(&events);
        assert!(due_at(&s, &events, 121).is_empty());

        let mut events = fixture();
        events.push(event(
            "down",
            62,
            "p",
            Known::AgentDown(AgentDown {
                agent: WORKER.into(),
                reason: None,
                session: None,
            }),
        ));
        let s = fold(&events);
        assert!(due_at(&s, &events, 121).is_empty(), "owner not live");
    }

    #[test]
    fn the_project_config_sets_the_default_expect_and_the_rungs() {
        let events = fixture();
        let s = fold(&events);
        let cfg = |_: &str| SlowConfig {
            k: [1.0, 2.0, 3.0],
            default_expect: 30,
            ..SlowConfig::default()
        };
        let due_at = |mins| due(&s, &events, "h", at(mins), &cfg);
        assert_eq!(due_at(31)[0].to, WORKER);
        assert_eq!(
            due_at(61).iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![WORKER, LEAD],
            "nothing sent yet, so both due rungs are returned"
        );
        assert!(
            due(&s, &events, "h", at(90), &cfg)
                .iter()
                .all(|n| n.to != ROOT)
        );
        assert!(
            due(&s, &events, "h", at(91), &cfg)
                .iter()
                .all(|n| n.to != ROOT)
        );
    }

    #[test]
    fn a_lead_who_is_also_the_root_is_not_rung_twice_in_one_tick() {
        let mut events = fixture();
        events.push(role(
            "worker-to-root",
            1,
            WORKER,
            Level::Implementer,
            Some(ROOT),
        ));
        let s = fold(&events);
        let got = due_at(&s, &events, 121);
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![WORKER, ROOT],
            "the root hears once, not once as lead and once as root"
        );
    }

    #[test]
    fn another_host_does_not_ring_the_task() {
        let events = fixture();
        let s = fold(&events);
        let got = due(&s, &events, "other", at(121), &|_| SlowConfig::default());
        assert!(got.is_empty());
    }

    #[test]
    fn an_unrelated_spawn_does_not_lend_a_manual_assignment_its_expect() {
        let mut events = fixture();
        events.insert(events.len() - 1, spawn_with_expect(30 * 60));
        let s = fold(&events);
        assert!(
            due_at(&s, &events, 31).is_empty(),
            "the spawn was for other work; the manual assignment still defaults to 60m"
        );
    }

    #[test]
    fn an_explicit_expect_is_carried_by_the_assignment_and_explained_in_the_text() {
        let mut events = fixture_with_spawn(30 * 60);
        events.push(report("report", 20, WORKER, "OPEN"));
        let s = fold(&events);
        assert!(due_at(&s, &events, 30).is_empty(), "strictly past");
        let got = due_at(&s, &events, 31);
        assert_eq!(got.len(), 1);
        assert!(got[0].text.contains("open 31m"), "{}", got[0].text);
        assert!(
            got[0].text.contains("expected 30m (flag)"),
            "{}",
            got[0].text
        );
        assert!(
            got[0].text.contains("owner worker working"),
            "{}",
            got[0].text
        );
        assert!(
            got[0].text.contains("last OPEN 11m ago: halfway"),
            "{}",
            got[0].text
        );
    }

    #[test]
    fn a_fast_expected_task_has_no_slow_notice_before_thirty_minutes() {
        let events = fixture_with_spawn(60);
        let s = fold(&events);
        assert!(due_at(&s, &events, 29).is_empty());
        assert!(!due_at(&s, &events, 30).is_empty());
    }

    /// The root stays the fallback: with the lead down, the last rung still reaches it.
    #[test]
    fn with_its_lead_down_a_slow_task_still_reaches_the_root() {
        let mut events = fixture();
        events.push(event(
            "lead-down",
            1,
            "p",
            Known::AgentDown(AgentDown {
                agent: LEAD.into(),
                reason: None,
                session: None,
            }),
        ));
        let s = fold(&events);
        let got: Vec<_> = due_at(&s, &events, 121).into_iter().map(|n| n.to).collect();
        assert!(got.contains(&ROOT.to_string()), "{got:?}");
        assert!(!got.contains(&LEAD.to_string()), "{got:?}");
    }

    #[test]
    fn a_lead_owned_slow_task_never_pages_the_root() {
        let events = fixture();
        let s = fold(&events);
        let recipients: Vec<_> = due_at(&s, &events, 121).into_iter().map(|n| n.to).collect();
        assert_eq!(recipients, vec![WORKER, LEAD]);
    }

    #[test]
    fn an_open_task_past_expect_rings_its_owner_first() {
        let events = fixture();
        let s = fold(&events);
        assert!(due_at(&s, &events, 60).is_empty(), "strictly past, not at");
        let got = due_at(&s, &events, 61);
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            vec![WORKER]
        );
        assert_eq!(got[0].reference, TASK);
    }

    fn json_ev(id: &str, mins: i64, actor: &str, ty: &str, data: serde_json::Value) -> Event {
        let kind = actor.split(':').next().unwrap();
        serde_json::from_value(serde_json::json!({
            "id": id, "v": 1, "ts": at(mins), "project": "p",
            "actor": {"kind": kind, "id": actor},
            "type": ty, "data": data,
        }))
        .unwrap()
    }

    fn finished_profile_run() -> Vec<Event> {
        vec![
            json_ev(
                "h1",
                0,
                "agent:h/s/lead",
                "spawn.requested",
                serde_json::json!({"name": "x", "agent": "agent:h/s/x", "host": "h", "session": "s",
                    "repo": "o/r", "issue": 1, "branch": "x", "profile": "fast",
                    "brief": "b", "why": "w"}),
            ),
            json_ev(
                "h2",
                0,
                "host:h",
                "spawn.result",
                serde_json::json!({"agent": "agent:h/s/x", "ok": true}),
            ),
            json_ev(
                "h3",
                1,
                "host:h",
                "agent.up",
                serde_json::json!({"agent": "agent:h/s/x", "host": "h", "kind": "claude", "state": "working"}),
            ),
            json_ev(
                "h4",
                40,
                "agent:h/s/x",
                "msg.sent",
                serde_json::json!({"to": "coordinator", "kind": "DONE", "ref": "r", "text": "done"}),
            ),
        ]
    }

    #[test]
    fn a_subminute_profile_p90_rounds_up_to_one_minute() {
        let mut events = finished_profile_run();
        events[3].ts = at(0);
        let got = resolve(&events, at(100), "fast", None, &SlowConfig::default());
        assert_eq!(got.source, ExpectSource::ProfileP90);
        assert_eq!(got.seconds, 60, "zero would switch the notice off");
    }

    #[test]
    fn expect_resolution_prefers_the_flag_then_profile_p90_then_the_default() {
        let cfg = SlowConfig::default();
        let events = finished_profile_run();
        let got = resolve(&events, at(100), "fast", Some(600), &cfg);
        assert_eq!(
            got,
            Expect {
                seconds: 600,
                source: ExpectSource::Flag
            }
        );

        let got = resolve(&events, at(100), "fast", None, &cfg);
        assert_eq!(
            got,
            Expect {
                seconds: 40 * 60,
                source: ExpectSource::ProfileP90
            },
            "the profile's 14-day p90 minutes-to-done"
        );

        let got = resolve(&events, at(100), "never-finished", None, &cfg);
        assert_eq!(
            got,
            Expect {
                seconds: 60 * 60,
                source: ExpectSource::Default
            }
        );
    }

    fn task(id: &str, mins: i64, body: Known) -> Event {
        let mut e = event(id, mins, "r", body);
        e.task = Some(TASK.into());
        e
    }

    fn other_task(id: &str, mins: i64, t: &str, body: Known) -> Event {
        let mut e = event(id, mins, "r", body);
        e.task = Some(t.into());
        e
    }

    fn blocker(mins: i64) -> Event {
        task(
            "blk",
            mins,
            Known::BlockerRaised(BlockerRaised {
                agent: None,
                what: "device unlock".into(),
                owner: Some("human".into()),
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }),
        )
    }

    fn queued_behind(id: &str, t: &str, on: &str) -> [Event; 2] {
        [
            other_task(
                &format!("{id}-c"),
                0,
                t,
                Known::TaskCreated(TaskCreated {
                    title: t.into(),
                    url: None,
                }),
            ),
            other_task(
                &format!("{id}-d"),
                0,
                t,
                Known::DepAdded(Dep { on: on.into() }),
            ),
        ]
    }

    #[test]
    fn a_blocked_task_others_wait_behind_rings_the_root_once_with_the_chain() {
        let mut log = fixture();
        log.push(blocker(10));
        let s = fold(&log);
        assert!(
            chains(&s, &log, "h", at(200), &SlowConfig::default()).is_empty(),
            "a blocker nobody waits behind is not a chain"
        );
        log.extend(queued_behind("b", "task:r/2", TASK));
        log.extend(queued_behind("c", "task:r/3", "task:r/2"));
        let s = fold(&log);
        assert!(
            chains(&s, &log, "h", at(69), &SlowConfig::default()).is_empty(),
            "under chain_min"
        );
        let got = chains(&s, &log, "h", at(70), &SlowConfig::default());
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (got[0].to.as_str(), got[0].kind, got[0].reference.as_str()),
            (ROOT, "CHAIN", "blk")
        );
        let t = &got[0].text;
        assert!(
            t.starts_with("r/1 blocked 1h00m: device unlock (owner human)"),
            "{t}"
        );
        assert!(
            t.contains("r/2") && t.contains("r/3"),
            "the whole chain: {t}"
        );
        assert!(
            chains(&s, &log, "other", at(70), &SlowConfig::default()).is_empty(),
            "only the root's host"
        );
        log.push(event(
            "sent",
            70,
            "r",
            Known::MsgSent(MsgSent {
                to: ROOT.into(),
                kind: "CHAIN".into(),
                reference: "blk".into(),
                text: String::new(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(
            chains(&s, &log, "h", at(300), &SlowConfig::default()).is_empty(),
            "once"
        );
    }

    fn ask(by: &str, mins: i64, t: Option<&str>) -> Event {
        let mut e = event(
            "ask1",
            mins,
            "r",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "ship it?".into(),
                options: Vec::new(),
                recommendation: None,
                context: None,
                cause: None,
            }),
        );
        e.task = t.map(str::to_string);
        e.actor = Actor {
            kind: ActorKind::Agent,
            id: by.into(),
        };
        e
    }

    #[test]
    fn an_implementers_ask_rings_its_lead_at_once_and_only_once() {
        let mut log = fixture();
        log.push(ask(WORKER, 5, Some(TASK)));
        let got = asks(&fold(&log), &log, "h", at(6), &SlowConfig::default());
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].to.as_str(), got[0].kind), (LEAD, "DECISION"));
        log.push(event(
            "told",
            6,
            "r",
            Known::MsgSent(MsgSent {
                to: LEAD.into(),
                kind: "DECISION".into(),
                reference: "ask1".into(),
                text: "x".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(asks(&fold(&log), &log, "h", at(7), &SlowConfig::default()).is_empty());
    }

    #[test]
    fn an_implementers_ask_goes_to_the_root_when_its_lead_is_down_or_missing() {
        let mut log = fixture();
        log.retain(|e| e.id != "up-lead" && e.id != "role-worker");
        log.push(role(
            "role-worker2",
            0,
            WORKER,
            Level::Implementer,
            Some(LEAD),
        ));
        log.push(ask(WORKER, 5, Some(TASK)));
        let got = asks(&fold(&log), &log, "h", at(6), &SlowConfig::default());
        assert_eq!(
            got.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            [ROOT]
        );
        // With no role it has no lead: the question is the coordinator's to answer (#2714).
        let mut log = fixture();
        log.retain(|e| e.id != "role-worker");
        log.push(ask(WORKER, 5, Some(TASK)));
        let s = fold(&log);
        let asked = s.asks.values().filter_map(|a| a.open()).next().unwrap();
        assert_eq!(s.answerer(asked).as_deref(), Some(ROOT));
    }

    #[test]
    fn the_board_projection_keeps_a_down_askers_role() {
        let mut log = fixture();
        log.retain(|e| e.id != "up-worker");
        log.push(ask(WORKER, 5, None));
        let p = fold(&log).board_projection(at(6), false);
        assert!(p.roles.contains_key(WORKER), "{:?}", p.roles.keys());
    }

    #[test]
    fn a_lead_level_ask_is_not_rung_early() {
        let mut log = fixture();
        log.push(ask(LEAD, 5, Some(TASK)));
        assert!(asks(&fold(&log), &log, "h", at(6), &SlowConfig::default()).is_empty());
    }

    #[test]
    fn an_open_ask_rings_the_root_after_ask_min_unless_nobody_needs_it() {
        let mut log = fixture();
        log.push(ask(WORKER, 5, Some(TASK)));
        let s = fold(&log);
        let early = asks(&s, &log, "h", at(124), &SlowConfig::default());
        assert_eq!(
            early.iter().map(|n| n.to.as_str()).collect::<Vec<_>>(),
            [LEAD]
        );
        let got: Vec<_> = asks(&s, &log, "h", at(125), &SlowConfig::default())
            .into_iter()
            .filter(|n| n.to == ROOT)
            .collect();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (got[0].kind, got[0].reference.as_str()),
            ("DECISION", "ask1")
        );
        assert!(
            got[0].text.contains("ship it?") && got[0].text.contains("holds r/1"),
            "{}",
            got[0].text
        );
        let mut gone = fixture();
        gone.push(ask("agent:h/s/gone", 5, None));
        let s = fold(&gone);
        assert!(
            asks(&s, &gone, "h", at(500), &SlowConfig::default()).is_empty(),
            "a gone asker about nothing open"
        );
    }

    #[test]
    fn the_digest_goes_once_a_day_after_digest_at_and_ranks_by_age_over_expected() {
        let log = fixture();
        let s = fold(&log);
        let day: NaiveDate = "2026-12-03".parse().unwrap();
        let t = |hm: &str| NaiveTime::parse_from_str(hm, "%H:%M").unwrap();
        let c = SlowConfig::default();
        assert!(
            digest_due(
                &s,
                &log,
                "h",
                at(90),
                day,
                t("07:59"),
                &c,
                &|_| { SlowConfig::default() },
                &Vec::new
            )
            .is_none()
        );
        let n = digest_due(
            &s,
            &log,
            "h",
            at(130),
            day,
            t("08:00"),
            &c,
            &|_| SlowConfig::default(),
            &Vec::new,
        )
        .unwrap();
        assert_eq!(
            (n.to.as_str(), n.kind, n.reference.as_str()),
            (ROOT, "DIGEST", "digest:2026-12-03")
        );
        assert!(
            n.text.contains("2.2x r/1 2h10m of 1h00m expected (worker)"),
            "{}",
            n.text
        );
        assert!(
            !n.text.contains("Blocked chains") && !n.text.contains("Open asks"),
            "empty sections print nothing (#456): {}",
            n.text
        );
        let mut sent = log.clone();
        sent.push(event(
            "dg",
            90,
            "r",
            Known::MsgSent(MsgSent {
                to: ROOT.into(),
                kind: "DIGEST".into(),
                reference: "digest:2026-12-03".into(),
                text: String::new(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(
            digest_due(
                &s,
                &sent,
                "h",
                at(600),
                day,
                t("18:00"),
                &c,
                &|_| { SlowConfig::default() },
                &Vec::new
            )
            .is_none(),
            "once a day"
        );
        assert!(
            digest_due(
                &s,
                &sent,
                "h",
                at(600),
                day.succ_opt().unwrap(),
                t("08:00"),
                &c,
                &|_| SlowConfig::default(),
                &Vec::new
            )
            .is_some()
        );
    }

    /// #456: the digest rings the coordinator only for what it can act on. Work that waits
    /// on a person — a blocker, an open ask, input its lead owes, a review — is not slow
    /// work however old, and barely-over work is not worth a ring either.
    #[test]
    fn the_digest_lists_neither_waiting_work_nor_barely_over_work() {
        let mut log = fixture();
        // The fixture task at 1.5x but waiting on its owner's open ask: not listed.
        log.push(ask(WORKER, 5, Some(TASK)));
        let s = fold(&log);
        let d = digest(&s, at(90), &|_| SlowConfig::default());
        assert!(
            !d.contains("expected (worker)"),
            "a task waiting on its ask is not slow work: {d}"
        );

        // Not waiting, but only 1.02x over: not worth the coordinator's ring.
        let log2 = fixture();
        let s2 = fold(&log2);
        let d2 = digest(&s2, at(61), &|_| SlowConfig::default());
        assert!(
            !d2.contains("r/1"),
            "1.02x is not slow work worth a ring: {d2}"
        );
        // Past the root's rung of the ladder it is.
        let d3 = digest(&s2, at(125), &|_| SlowConfig::default());
        assert!(d3.contains("r/1"), "past the root rung it is listed: {d3}");
    }

    /// #456: work waiting on the root itself is the coordinator's own decision — input the
    /// root owes as lead, a READY nobody has reviewed, an approved READY not merged, a
    /// blocker the root owns. Never dropped: listed under "waits on you". The same waits on
    /// a domain lead are the lead's, and stay out.
    #[test]
    fn the_digest_lists_what_waits_on_the_root_and_drops_what_waits_on_others() {
        // Input required, the worker's lead chain ending at the root.
        let mut log = fixture();
        log.retain(|e| e.id != "role-worker");
        log.push(role(
            "role-worker",
            0,
            WORKER,
            Level::Implementer,
            Some(ROOT),
        ));
        let mut input = Envelope::new(
            actor(),
            "r",
            Known::TaskState(TaskStateChanged {
                state: TaskState::InputRequired,
                reason: None,
            }),
        )
        .task(TASK);
        input.ts = at(1);
        let mut input = input.into_event();
        input.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        input.re = Some("assign".into());
        log.push(input.clone());
        let s = fold(&log);
        let d = digest(&s, at(90), &|_| SlowConfig::default());
        assert!(d.contains("Waits on you:"), "{d}");
        assert!(d.contains("input from its lead"), "{d}");

        // The same input owed to a domain lead: not the root's, not listed.
        let mut log2 = fixture();
        log2.push(input);
        let s2 = fold(&log2);
        let d2 = digest(&s2, at(90), &|_| SlowConfig::default());
        assert!(!d2.contains("Waits on you:"), "{d2}");
        assert!(!d2.contains("input from its lead"), "{d2}");
    }

    #[test]
    fn the_digest_lists_an_unowned_blocker() {
        // A blocker nobody owns never resolves itself: it waits on the root handing it out,
        // so the digest lists it under "waits on you" instead of dropping it (#456).
        let mut log = fixture();
        log.retain(|e| e.id != "role-worker");
        log.push(role(
            "role-worker",
            0,
            WORKER,
            Level::Implementer,
            Some(ROOT),
        ));
        let mut blocker = event(
            "blk",
            2,
            "r",
            Known::BlockerRaised(crate::event::BlockerRaised {
                agent: None,
                what: "the disk nobody owns".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }),
        );
        blocker.task = Some(TASK.into());
        blocker.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        log.push(blocker);
        let s = fold(&log);
        let d = digest(&s, at(90), &|_| SlowConfig::default());
        assert!(
            d.contains("Waits on you:") && d.contains("the disk nobody owns"),
            "an unowned blocker waits on the root: {d}"
        );

        // One with a pid lifts itself when the process exits: not the root's, never listed.
        let mut pidlog = fixture();
        pidlog.retain(|e| e.id != "role-worker");
        pidlog.push(role(
            "role-worker",
            0,
            WORKER,
            Level::Implementer,
            Some(ROOT),
        ));
        let mut pidblock = event(
            "blk",
            2,
            "r",
            Known::BlockerRaised(crate::event::BlockerRaised {
                agent: None,
                what: "the build finishing".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: Some(4242),
                started: None,
            }),
        );
        pidblock.task = Some(TASK.into());
        pidblock.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        pidlog.push(pidblock);
        let s2 = fold(&pidlog);
        let d2 = digest(&s2, at(90), &|_| SlowConfig::default());
        assert!(
            !d2.contains("the build finishing"),
            "a pid blocker lifts itself, the digest drops it: {d2}"
        );
    }

    #[test]
    fn the_digest_lists_a_root_owned_blocker_and_a_ready_awaiting_the_root() {
        // A blocker the root owns.
        let mut log = fixture();
        log.retain(|e| e.id != "role-worker");
        log.push(role(
            "role-worker",
            0,
            WORKER,
            Level::Implementer,
            Some(ROOT),
        ));
        let mut blocker = event(
            "blk",
            2,
            "r",
            Known::BlockerRaised(crate::event::BlockerRaised {
                agent: None,
                what: "the product decision".into(),
                owner: Some(ROOT.into()),
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }),
        );
        blocker.task = Some(TASK.into());
        blocker.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        log.push(blocker);
        let s = fold(&log);
        let d = digest(&s, at(90), &|_| SlowConfig::default());
        assert!(
            d.contains("Waits on you:") && d.contains("the product decision"),
            "a blocker the root owns: {d}"
        );

        // A READY nobody reviewed: the review and merge are the root-led line's move.
        let mut log3 = fixture();
        log3.retain(|e| e.id != "role-worker");
        log3.push(role(
            "role-worker",
            0,
            WORKER,
            Level::Implementer,
            Some(ROOT),
        ));
        let mut ready = report("ready", 2, WORKER, "READY");
        if let Body::Known(Known::MsgSent(m)) = &mut ready.body {
            m.reference = "o/r#7".into();
            m.text = "gates green at 0123456789abcdef0123456789abcdef01234567".into();
        }
        log3.push(ready);
        let s3 = fold(&log3);
        let d3 = digest(&s3, at(90), &|_| SlowConfig::default());
        assert!(
            d3.contains("the review and merge of o/r#7"),
            "an unreviewed READY on a root-led line: {d3}"
        );

        // Approved but not merged: still the root's move, still listed.
        let mut approved = event(
            "verdict",
            3,
            "r",
            Known::ReviewVerdict(ReviewVerdict {
                repo: "o/r".into(),
                pr: 7,
                sha: "0123456789abcdef0123456789abcdef01234567".into(),
                verdict: Verdict::Ready,
                at_head: None,
            }),
        );
        approved.actor = Actor {
            kind: ActorKind::Agent,
            id: ROOT.into(),
        };
        log3.push(approved);
        let s4 = fold(&log3);
        let d4 = digest(&s4, at(90), &|_| SlowConfig::default());
        assert!(
            d4.contains("the review and merge of o/r#7"),
            "approved-not-merged is still the root's: {d4}"
        );
    }

    /// #456: the slow-work floor is the project's own ladder — the root's rung of `[slow] k` —
    /// and anything a day old is always listed whatever its expect.
    #[test]
    fn the_digest_floor_is_the_root_rung_and_a_day_old_is_always_listed() {
        let log = fixture();
        let s = fold(&log);
        // Default ladder 1.0/1.5/2.0: at 1.8x the lead has heard but the digest stays quiet.
        let d = digest(&s, at(108), &|_| SlowConfig::default());
        assert!(!d.contains("r/1"), "1.8x is under the root rung: {d}");
        let d = digest(&s, at(121), &|_| SlowConfig::default());
        assert!(d.contains("r/1"), "past 2x it is listed: {d}");
        // Whatever the expect, a day-old task is listed.
        let mut long = fixture();
        long.retain(|e| e.id != "assign");
        long.push(assigned_with_expect(0, Some(7 * 24 * 3600)));
        let s2 = fold(&long);
        let d2 = digest(&s2, at(24 * 60 + 30), &|_| SlowConfig::default());
        assert!(
            d2.contains("r/1"),
            "a day old is always listed, expect or not: {d2}"
        );
    }

    /// #456: an empty section prints nothing — no "Blocked chains: none" — and a digest
    /// with nothing to act on in any section is not sent at all.
    #[test]
    fn the_digest_omits_empty_sections_and_an_empty_digest_is_never_sent() {
        let log = fixture();
        let s = fold(&log);
        let d = digest(&s, at(130), &|_| SlowConfig::default());
        assert!(!d.contains("none"), "no 'none' filler lines: {d}");
        assert!(
            !d.contains("Blocked chains") && !d.contains("Open asks") && !d.contains("Likely moot"),
            "empty sections are absent, not empty: {d}"
        );
        assert!(
            d.contains("Slow work"),
            "the one non-empty section stands: {d}"
        );

        // Nothing slow, nothing blocked, no asks: digest_due finds nothing to send.
        let day: NaiveDate = "2026-12-03".parse().unwrap();
        let t = |hm: &str| NaiveTime::parse_from_str(hm, "%H:%M").unwrap();
        let c = SlowConfig::default();
        assert!(
            digest_due(
                &s,
                &log,
                "h",
                at(30),
                day,
                t("08:00"),
                &c,
                &|_| { SlowConfig::default() },
                &Vec::new
            )
            .is_none(),
            "a digest with nothing to act on is not sent"
        );
    }

    #[test]
    fn the_digest_marks_an_ask_on_a_finished_task_or_a_done_pr_likely_moot() {
        let mut log = fixture();
        log.push(ask(WORKER, 5, Some(TASK)));
        let mut done = event(
            "done",
            6,
            "r",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Canceled,
                reason: None,
            }),
        );
        done.task = Some(TASK.into());
        done.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        done.re = Some("assign".into());
        log.push(done);
        let mut pr_ask = ask(WORKER, 7, None);
        pr_ask.id = "ask2".into();
        if let Body::Known(Known::AskRaised(a)) = &mut pr_ask.body {
            a.question = "merge o/r#7 now?".into();
        }
        log.push(pr_ask);
        log.push(event(
            "md",
            8,
            "r",
            Known::MergeDone(MergeDone {
                repo: "o/r".into(),
                pr: 7,
                sha: "abc".into(),
                commit: None,
                skip_review: None,
            }),
        ));
        let mut live = ask(WORKER, 9, None);
        live.id = "ask3".into();
        if let Body::Known(Known::AskRaised(a)) = &mut live.body {
            a.question = "still needs a human".into();
        }
        log.push(live);
        let s = fold(&log);
        let d = digest(&s, at(120), &|_| SlowConfig::default());
        assert!(d.contains("still needs a human"), "{d}");
        let moot = d.split("Likely moot asks:").nth(1).unwrap_or("");
        assert!(
            moot.contains("ship it?") && moot.contains("r/1 is canceled"),
            "{d}"
        );
        assert!(
            moot.contains("merge o/r#7 now?") && moot.contains("o/r#7 is merged or closed"),
            "{d}"
        );
        assert!(
            moot.contains("agent-fleet ask withdraw ask1 --reason")
                && moot.contains("agent-fleet ask withdraw ask2 --reason"),
            "{d}"
        );
        assert!(!moot.contains("still needs a human"), "{d}");
    }

    #[test]
    fn an_ask_is_moot_by_the_pr_form_and_not_by_the_issue_of_the_same_number() {
        for (asked, apart, moot) in [
            ("o/r#pr7", false, true),
            ("o/r#pr7", true, true),
            ("o/r#7", true, false),
        ] {
            let mut log = fixture();
            let mut q = ask(WORKER, 5, None);
            if let Body::Known(Known::AskRaised(a)) = &mut q.body {
                a.question = format!("merge {asked} now?");
            }
            log.push(q);
            log.push(event(
                "md",
                6,
                "r",
                Known::MergeDone(MergeDone {
                    repo: "o/r".into(),
                    pr: 7,
                    sha: "abc".into(),
                    commit: None,
                    skip_review: None,
                }),
            ));
            let mut s = fold(&log);
            if apart {
                s.numbers_apart.insert("o/r".into());
            }
            let d = digest(&s, at(120), &|_| SlowConfig::default());
            assert_eq!(d.contains("Likely moot asks:"), moot, "{asked}: {d}");
        }
    }

    // ---------- #567: a stall only a person can clear ----------

    const RV: &str = "agent:h/s/rv7";

    fn reviewer_spawn(id: &str, mins: i64, agent: &str, pr: u64) -> Event {
        let mut e = spawn_with_expect(60);
        e.id = id.into();
        e.ts = at(mins);
        if let Body::Known(Known::SpawnRequested(r)) = &mut e.body {
            r.agent = agent.into();
            r.name = agent.rsplit('/').next().unwrap().into();
            r.why = format!("{WORKER} READY o/r#{pr} at 01234567; profile p made \"rv\"");
        }
        e
    }

    fn spawn_failed(req: &str, mins: i64, agent: &str, error: &str) -> Event {
        let mut e = event(
            &format!("{req}-result"),
            mins,
            "r",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: false,
                pane: None,
                worktree: None,
                error: Some(error.into()),
                model: None,
            }),
        );
        e.re = Some(req.into());
        e
    }

    fn trust_error() -> String {
        format!(
            "{}; the screen:\nAccessing workspace:",
            crate::program::screen::CLAUDE_TRUST_CAUSE
        )
    }

    fn unblocked(spawn: &str) -> Known {
        Known::MsgSent(MsgSent {
            to: ROOT.into(),
            kind: "UNBLOCKED".into(),
            reference: spawn.into(),
            text: "trusted".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        })
    }

    /// What the refusing host writes once the folder is trusted.
    fn trusted_tell(id: &str, mins: i64, spawn: &str) -> Event {
        event(id, mins, "s", unblocked(spawn))
    }

    fn refused_before_its_pane() -> String {
        format!(
            "{} o/r on h, and the fleet never answers",
            crate::program::screen::CLAUDE_WOULD_ASK
        )
    }

    /// #3346: a spawn refused before its pane is the same stall, also where no review profile
    /// makes the health report list the repository; only a host's tell about it ends the hold.
    #[test]
    fn a_spawn_refused_before_its_pane_holds_the_trust_card_until_the_coordinator_is_told() {
        let cfg = SlowConfig::default();
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        log.push(spawn_failed("sp7", 0, RV, &refused_before_its_pane()));
        log.push(health("h1", 5, &[]));
        assert_eq!(causes(&log, 15), ["claude-trust@h"]);
        // An agent's tell with that ref says nothing of the folder.
        log.push(by("fake", WORKER, None, unblocked("sp7")));
        assert!(!fold(&log).spawns["sp7"].trust_told);
        assert_eq!(escalations(&fold(&log), "h", at(15), &cfg).len(), 1);

        log.push(trusted_tell("told", 16, "sp7"));
        let mut s = fold(&log);
        assert!(s.spawns["sp7"].trust_told);
        // The tell leaves the state before the record does: the mark stays with the record.
        s.mail.clear();
        assert!(escalations(&s, "h", at(60), &cfg).is_empty());
        assert!(untrusted_spawns(&s).is_empty());
    }

    /// A start of `agent` for issue `issue` of `repo`, refused for the trust at `mins`.
    fn refused_start(id: &str, mins: i64, agent: &str, repo: &str, issue: u64) -> [Event; 2] {
        let mut asked = reviewer_spawn(id, mins, agent, issue);
        if let Body::Known(Known::SpawnRequested(r)) = &mut asked.body {
            r.repo = repo.into();
            r.issue = Some(issue);
        }
        [asked, spawn_failed(id, mins, agent, &trust_error())]
    }

    /// Task `t` opened and cancelled at `mins`.
    fn cancelled(id: &str, mins: i64, t: &str) -> [Event; 2] {
        let created = Known::TaskCreated(TaskCreated {
            title: t.into(),
            url: None,
        });
        let ended = Known::TaskState(TaskStateChanged {
            state: TaskState::Canceled,
            reason: None,
        });
        [
            other_task(&format!("{id}-c"), mins, t, created),
            other_task(&format!("{id}-e"), mins, t, ended),
        ]
    }

    fn withdrawn(id: &str, mins: i64, ask: &str) -> Event {
        let mut w = event(
            id,
            mins,
            "s",
            Known::AskWithdrawn(AskWithdrawn {
                answer: None,
                reason: "cleared".into(),
                standing: None,
                quoted: None,
            }),
        );
        w.re = Some(ask.into());
        w
    }

    /// #3359: a refusal whose task ended since holds no card; an end from before the start was
    /// asked for, and a task the state does not know, change nothing.
    #[test]
    fn a_refused_start_whose_task_ended_holds_no_trust_card() {
        let cfg = SlowConfig::default();
        let task = crate::state::task_id("o/r", 7);
        let mut log = fixture();
        log.extend(refused_start("sp7", 1, RV, "o/r", 7));
        let got = escalations(&fold(&log), "h", at(16), &cfg);
        assert_eq!(got.len(), 1, "{got:?}");
        log.push(raised("esc1", 16, &got[0]));
        log.extend(cancelled("x", 20, &task));
        let got = escalations(&fold(&log), "h", at(21), &cfg);
        assert!(
            matches!(&got[..], [Step::Withdraw { ask, .. }] if ask == "esc1"),
            "{got:?}"
        );

        let mut log = fixture();
        log.extend(cancelled("x", 0, &task));
        log.extend(refused_start("sp7", 1, RV, "o/r", 7));
        assert_eq!(
            causes(&log, 16),
            ["claude-trust@h"],
            "ended before the start"
        );
    }

    /// #3359: once the trust is given, a cancelled start is not to be made again.
    #[tokio::test]
    async fn nobody_is_told_to_spawn_a_cancelled_start_again() {
        use crate::spawn::tests::{checkout, msgs, run};
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let config = dir.path().join("claude");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        let toml = format!(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n\
             env = {{ CLAUDE_CONFIG_DIR = \"{}\" }}\n[[rules]]\nprofile = \"p\"\n",
            config.display()
        );
        std::fs::write(co.join(".agent-fleet/fleet.toml"), toml).unwrap();
        let key = co.to_string_lossy().into_owned();
        let said = serde_json::json!({"projects": {key: {"hasTrustDialogAccepted": true}}});
        std::fs::write(config.join(".claude.json"), said.to_string()).unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut log = fixture();
        log.extend(refused_start("sp7", 1, RV, "o/r", 7));
        log.extend(cancelled("x", 20, &crate::state::task_id("o/r", 7)));
        tell_trusted(&host, &fold(&log)).await;
        assert!(msgs(&host).is_empty(), "{:?}", msgs(&host));
    }

    /// #3359: the cancelled start on record hides no later refusal of another repository.
    #[test]
    fn a_cancelled_start_hides_no_other_repositorys_refusal() {
        let cfg = SlowConfig::default();
        let mut log = fixture();
        log.extend(refused_start("sp7", 1, RV, "o/r", 7));
        let got = escalations(&fold(&log), "h", at(16), &cfg);
        log.push(raised("esc1", 16, &got[0]));
        log.extend(cancelled("x", 20, &crate::state::task_id("o/r", 7)));
        log.push(withdrawn("w1", 21, "esc1"));
        log.extend(refused_start("sp8", 30, "agent:h/s/rv8", "o/other", 8));
        let got = escalations(&fold(&log), "h", at(45), &cfg);
        let [Step::Raise { question, .. }] = &got[..] else {
            panic!("{got:?}")
        };
        assert!(question.contains("o/other"), "{question}");
        assert!(question.contains("1 agent blocked"), "{question}");
    }

    /// #3359: nor does a start still wanted, once its card was withdrawn; a second refusal of
    /// its own repository adds nothing.
    #[test]
    fn a_withdrawn_trust_card_covers_only_the_repositories_it_held() {
        let cfg = SlowConfig::default();
        let mut log = fixture();
        log.extend(refused_start("sp7", 1, RV, "o/r", 7));
        let got = escalations(&fold(&log), "h", at(16), &cfg);
        log.push(raised("esc1", 16, &got[0]));
        log.push(withdrawn("w1", 21, "esc1"));
        let mut other = log.clone();
        other.extend(refused_start("sp9", 30, "agent:h/s/rv9", "o/other", 9));
        assert_eq!(causes(&other, 45), ["claude-trust@h"], "another repository");
        log.extend(refused_start("sp8", 30, "agent:h/s/rv8", "o/r", 8));
        assert!(causes(&log, 60).is_empty(), "the same repository");
        log.extend(refused_start("sp9", 70, "agent:h/s/rv9", "o/other", 9));
        assert!(causes(&log, 84).is_empty(), "held 14 min");
        assert_eq!(causes(&log, 85), ["claude-trust@h"]);
    }

    /// #3359: a repository refused while the card stood open is not in it, so it has a card of
    /// its own once that one is answered.
    #[test]
    fn a_repository_refused_while_the_card_was_open_raises_its_own_after_the_answer() {
        let cfg = SlowConfig::default();
        let mut log = fixture();
        log.extend(refused_start("sp7", 1, RV, "o/r", 7));
        let got = escalations(&fold(&log), "h", at(16), &cfg);
        log.push(raised("esc1", 16, &got[0]));
        let mut answer = event(
            "ans1",
            30,
            "s",
            Known::AskAnswered(AskAnswered {
                said: None,
                rule: None,
                why: None,
                avoidable: None,
                answer: "done".into(),
                approve: false,
                approves: None,
                msg: "m".into(),
            }),
        );
        answer.re = Some("esc1".into());
        let mut alone = log.clone();
        alone.push(answer.clone());
        assert!(causes(&alone, 45).is_empty(), "the card named it");
        log.extend(refused_start("sp8", 20, "agent:h/s/rv8", "o/other", 8));
        assert!(causes(&log, 40).is_empty(), "one open card");
        log.push(answer);
        let got = escalations(&fold(&log), "h", at(45), &cfg);
        let [Step::Raise { question, .. }] = &got[..] else {
            panic!("{got:?}")
        };
        assert!(question.contains("o/other"), "{question}");
    }

    /// #3346: a snapshot from before the mark still loads, and an unmarked record writes none.
    #[test]
    fn a_spawn_record_without_the_trust_mark_loads() {
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        let written = serde_json::to_value(&fold(&log).spawns["sp7"]).unwrap();
        assert!(written.get("trust_told").is_none(), "{written}");
        let read: Spawn = serde_json::from_value(written).unwrap();
        assert!(!read.trust_told);
    }

    /// #3346: the refusing host asks the refused folder with the profile's own config, and tells
    /// the coordinator once it is trusted; another host says nothing.
    #[tokio::test]
    async fn the_coordinator_is_told_once_the_refused_folder_is_trusted() {
        use crate::spawn::tests::{checkout, msgs, run};
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let config = dir.path().join("claude");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        let toml = format!(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n\
             env = {{ CLAUDE_CONFIG_DIR = \"{}\" }}\n[[rules]]\nprofile = \"p\"\n",
            config.display()
        );
        std::fs::write(co.join(".agent-fleet/fleet.toml"), toml).unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        log.push(spawn_failed("sp7", 0, RV, &refused_before_its_pane()));
        let s = fold(&log);
        tell_trusted(&host, &s).await;
        assert!(msgs(&host).is_empty(), "claude would still ask");

        let key = co.to_string_lossy().into_owned();
        let said = serde_json::json!({"projects": {key: {"hasTrustDialogAccepted": true}}});
        std::fs::write(config.join(".claude.json"), said.to_string()).unwrap();
        let mut elsewhere = s.clone();
        elsewhere.spawns.get_mut("sp7").unwrap().request.host = "other".into();
        tell_trusted(&host, &elsewhere).await;
        assert!(msgs(&host).is_empty(), "not this host's folder");

        tell_trusted(&host, &s).await;
        tell_trusted(&host, &s).await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (
                got[0].to.as_str(),
                got[0].kind.as_str(),
                got[0].reference.as_str()
            ),
            (ROOT, "UNBLOCKED", "sp7")
        );
        assert!(
            got[0].text.contains("o/r") && got[0].text.contains("spawn rv7 again"),
            "{}",
            got[0].text
        );
    }

    /// #3346: beside a newer start that still stands nothing says "spawn again"; its end does,
    /// once.
    #[tokio::test]
    async fn no_retell_beside_a_newer_start_that_still_stands() {
        use crate::spawn::tests::{checkout, msgs, run};
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        let config = dir.path().join("claude");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        let toml = format!(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n\
             env = {{ CLAUDE_CONFIG_DIR = \"{}\" }}\n[[rules]]\nprofile = \"p\"\n",
            config.display()
        );
        std::fs::write(co.join(".agent-fleet/fleet.toml"), toml).unwrap();
        let key = co.to_string_lossy().into_owned();
        let said = serde_json::json!({"projects": {key: {"hasTrustDialogAccepted": true}}});
        std::fs::write(config.join(".claude.json"), said.to_string()).unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        log.push(spawn_failed("sp7", 0, RV, &refused_before_its_pane()));
        log.push(reviewer_spawn("sp9", 1, "agent:h/s/rv9", 9));
        tell_trusted(&host, &fold(&log)).await;
        assert!(msgs(&host).is_empty(), "sp9 stands");

        log.push(spawn_failed("sp9", 20, "agent:h/s/rv9", &trust_error()));
        tell_trusted(&host, &fold(&log)).await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].reference, "sp9");
    }

    /// #3346: a host's `BLOCKED` about a start is word only: no blocker, no ask, nothing that
    /// waits.
    #[test]
    fn a_hosts_blocked_about_a_start_raises_nothing() {
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        let before = fold(&log);
        log.push(event(
            "b1",
            3,
            "s",
            Known::MsgSent(MsgSent {
                to: ROOT.into(),
                kind: "BLOCKED".into(),
                reference: "sp7".into(),
                text: "not known yet".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        let after = fold(&log);
        assert_eq!(after.blockers.len(), before.blockers.len());
        assert_eq!(after.asks.len(), before.asks.len());
        assert_eq!(after.waiting.len(), before.waiting.len());
    }

    /// The ask a `Step::Raise` becomes once the host publishes it.
    fn raised(id: &str, mins: i64, step: &Step) -> Event {
        let Step::Raise {
            cause,
            question,
            action,
            ..
        } = step
        else {
            panic!("not a raise: {step:?}")
        };
        event(
            id,
            mins,
            "s",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: question.clone(),
                options: Vec::new(),
                recommendation: Some(action.clone()),
                context: None,
                cause: Some(cause.clone()),
            }),
        )
    }

    fn health(id: &str, mins: i64, untrusted: &[&str]) -> Event {
        let d = serde_json::from_value(serde_json::json!({
            "host": "h", "disk_free": 1, "disk_total": 1, "agents": 0,
            "repos": ["o/r"], "claude_untrusted": untrusted,
        }))
        .unwrap();
        event(id, mins, "s", Known::HostHealth(Box::new(d)))
    }

    /// `s` with `o/r#7` in `rounds`, its READY at 0 and a `verdict` on it.
    fn in_round(mut s: State, rounds: u32, verdict: crate::pr_lifecycle::VerdictState) -> State {
        use crate::pr_lifecycle::{OpenPr, PrLifecycle, Ready};
        let open = OpenPr {
            implementer: Some(WORKER.into()),
            ready: Some(Ready {
                told: None,
                sha: "a".repeat(40),
                worker: WORKER.into(),
                profile: None,
                repo: Some("o/r".into()),
                lead: None,
                at: at(0),
            }),
            rounds,
            verdict,
            ..OpenPr::default()
        };
        s.prs
            .insert("o/r#7".into(), PrLifecycle::Open(Box::new(open)));
        s
    }

    fn changes(sha: char, mins: i64) -> crate::pr_lifecycle::VerdictState {
        crate::pr_lifecycle::VerdictState::Changes {
            sha: sha.to_string().repeat(40),
            by: "agent:h/s/rv".into(),
            at: at(mins),
            at_head: None,
        }
    }

    fn wide(s: &State, events: &[Event], mins: i64) -> Vec<Notice> {
        wide_reviews(s, events, "h", at(mins), &SlowConfig::default())
    }

    /// #454, #1326, #1448: a PR past its 3rd round whose CHANGES stands is told to its lead,
    /// once per CHANGES, and is no question for a person.
    #[test]
    fn a_wide_review_is_told_to_the_lead_once_and_raises_no_ask() {
        let log = fixture();
        let s = in_round(fold(&log), 4, changes('a', 5));
        assert!(wide(&s, &log, 19).is_empty(), "held under escalate_min");
        assert!(
            wide_reviews(&s, &log, "elsewhere", at(60), &SlowConfig::default()).is_empty(),
            "the implementer's host only"
        );
        let got = wide(&s, &log, 60);
        let [n] = &got[..] else { panic!("{got:?}") };
        assert_eq!(
            (n.to.as_str(), n.kind, n.reference.as_str()),
            (LEAD, "NOTE", "o/r#7")
        );
        assert!(n.text.contains("review round 4"), "{}", n.text);
        assert!(escalations(&s, "h", at(60), &SlowConfig::default()).is_empty());
        let mut told = log.clone();
        told.push(event(
            "told",
            60,
            "r",
            Known::MsgSent(MsgSent {
                to: n.to.clone(),
                kind: n.kind.into(),
                reference: n.reference.clone(),
                text: n.text.clone(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert!(wide(&s, &told, 90).is_empty(), "once per CHANGES");
        let mut away = s.clone();
        away.apply(&down("lead-down", 70, LEAD));
        assert!(wide(&away, &told, 90).is_empty(), "nor to the root then");
        let next = in_round(s, 5, changes('a', 70));
        assert_eq!(wide(&next, &told, 90).len(), 1, "the next CHANGES is told");
    }

    /// #1448: a PR that waits for nobody's fix is not called too wide, whatever its round.
    #[test]
    fn a_wide_review_that_waits_for_no_fix_is_not_told() {
        use crate::pr_lifecycle::VerdictState;
        let log = fixture();
        let ready = VerdictState::Ready {
            sha: "a".repeat(40),
            by: LEAD.into(),
            at: at(5),
            at_head: None,
        };
        for (what, rounds, verdict) in [
            ("round 3", 3, changes('a', 5)),
            ("a READY verdict", 5, ready),
            ("no verdict yet", 5, VerdictState::None),
            ("a CHANGES the newer READY answers", 5, changes('b', -5)),
        ] {
            let s = in_round(fold(&log), rounds, verdict);
            assert!(wide(&s, &log, 60).is_empty(), "{what}");
        }
        let seen = |head: char, review: &str| {
            let state = serde_json::from_value(serde_json::json!({
                "repo": "o/r", "pr": 7, "state": "open",
                "head": head.to_string().repeat(40), "review": review,
            }))
            .unwrap();
            let mut s = fold(&log);
            s.apply(&event("seen", 6, "r", Known::PrState(state)));
            wide(&in_round(s, 5, changes('a', 5)), &log, 60).len()
        };
        assert_eq!(seen('a', "approved"), 0, "GitHub's approval at the head");
        assert_eq!(seen('b', "approved"), 1, "an approval of another head");
        assert_eq!(seen('a', "changes_requested"), 1);
    }

    fn down(id: &str, mins: i64, agent: &str) -> Event {
        event(
            id,
            mins,
            "p",
            Known::AgentDown(AgentDown {
                agent: agent.into(),
                reason: None,
                session: None,
            }),
        )
    }

    /// #1326: the worker's lead, else a domain lead of the repository, else the root.
    #[test]
    fn a_wide_review_goes_to_the_next_lead_up_and_then_to_the_root() {
        const SECOND: &str = "agent:h/s/second";
        let to = |log: &[Event]| {
            let s = in_round(fold(log), 4, changes('a', 5));
            wide(&s, log, 60)
                .into_iter()
                .map(|n| n.to)
                .collect::<Vec<_>>()
        };
        let mut log = fixture();
        assert_eq!(to(&log), [LEAD]);
        log.push(down("lead-down", 1, LEAD));
        assert_eq!(to(&log), [ROOT]);
        let mut second = role("role-second", 1, SECOND, Level::DomainLead, Some(ROOT));
        if let Body::Known(Known::AgentRole(r)) = &mut second.body {
            r.domain = Some("o/other".into());
        }
        log.extend([up("up-second", 1, SECOND), second.clone()]);
        assert_eq!(to(&log), [ROOT], "it leads another repository");
        second.id = "role-second-2".into();
        if let Body::Known(Known::AgentRole(r)) = &mut second.body {
            r.domain = Some("o/r".into());
        }
        log.push(second);
        assert_eq!(to(&log), [SECOND]);
    }

    /// The ask an older host raised for a wide review: the new one withdraws it, and so may the
    /// lead of that work, but no lead of another.
    #[test]
    fn an_older_hosts_wide_review_ask_is_withdrawn_and_its_lead_may_too() {
        const OTHER: &str = "agent:h/s/other-lead";
        let step = |cause: &str| Step::Raise {
            to: ROOT.into(),
            cause: cause.into(),
            question: "o/r#7 is in review round 4".into(),
            action: "split it".into(),
        };
        let mut log = fixture();
        log.extend([
            role("role-other", 0, OTHER, Level::DomainLead, Some(ROOT)),
            raised("wide", 6, &step("review-rounds:o/r#7@h")),
            raised("login", 6, &step("login:claude@h")),
        ]);
        let s = in_round(fold(&log), 4, changes('a', 5));
        let got = escalations(&s, "h", at(60), &SlowConfig::default());
        assert!(
            got.iter()
                .any(|x| matches!(x, Step::Withdraw { ask, .. } if ask == "wide")),
            "{got:?}"
        );
        let (wide, login) = (s.asks["wide"].ask(), s.asks["login"].ask());
        for (who, ask, may) in [
            (LEAD, wide, true),
            (ROOT, wide, true),
            (OTHER, wide, false),
            (WORKER, wide, false),
            (LEAD, login, false),
        ] {
            assert_eq!(s.may_withdraw(who, ask), may, "{who}: {:?}", ask.cause);
        }
    }

    /// The fixture with the root idle since 0 and its one open task's owner as `owner` says.
    fn root_idle_log(owner: Option<AgentState>) -> Vec<Event> {
        root_idle_log_at(owner, 0)
    }

    fn root_idle_log_at(owner: Option<AgentState>, owner_at: i64) -> Vec<Event> {
        let state = |id: &str, agent: &str, state| {
            event(
                id,
                if agent == ROOT { 0 } else { owner_at },
                "s",
                Known::AgentState(AgentStateChanged {
                    agent: agent.into(),
                    state,
                    session: None,
                    bg_job: None,
                }),
            )
        };
        let mut log = fixture();
        // With the domain lead up, the worker's task would be the lead's to answer for (#1779).
        log.push(gone_down("lead-down", LEAD));
        log.push(state("root-idle", ROOT, AgentState::Idle));
        match owner {
            Some(st) => log.push(state("owner", WORKER, st)),
            None => log.push(event(
                "down",
                0,
                "p",
                Known::AgentDown(AgentDown {
                    agent: WORKER.into(),
                    reason: None,
                    session: None,
                }),
            )),
        }
        log.extend(woke("wake", 0, AgentState::Idle));
        log
    }

    /// The host's `WAKE` to the idle coordinator, and its delivery, after which it was seen
    /// `observed`.
    fn woke(id: &str, mins: i64, observed: AgentState) -> [Event; 2] {
        let sent = MsgSent {
            to: ROOT.into(),
            kind: "WAKE".into(),
            reference: ROOT.into(),
            text: format!("{}1 open task(s)", crate::state::IDLE_WITH),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        };
        let body = serde_json::json!({ "to": ROOT, "observed": observed, "ack": true });
        let mut shown = event(
            &format!("{id}-shown"),
            mins,
            "s",
            Known::MsgDelivered(serde_json::from_value(body).unwrap()),
        );
        shown.re = Some(id.into());
        [event(id, mins, "s", Known::MsgSent(sent)), shown]
    }

    /// A host's `WAKE` to the coordinator is relayed in its digest.
    #[test]
    fn a_wake_delivered_in_a_digest_is_delivered() {
        let cfg = SlowConfig::default();
        let mut log = root_idle_log(Some(AgentState::Idle));
        let shown = log.pop().unwrap();
        let digest = MsgSent {
            to: ROOT.into(),
            kind: crate::state::TELL_DIGEST.into(),
            reference: "digest".into(),
            text: "1 relayed tell".into(),
            closes: vec!["wake".into()],
            group: None,
            answer_by: None,
        };
        log.push(event("digest", 0, "s", Known::MsgSent(digest)));
        let mut of_digest = shown;
        of_digest.re = Some("digest".into());
        log.push(of_digest);
        assert!(escalations(&fold(&log), "h", at(59), &cfg).is_empty());
        assert_eq!(escalations(&fold(&log), "h", at(61), &cfg).len(), 1);
    }

    #[test]
    fn a_root_idle_with_no_open_task_moving_raises_one_ask_after_60_min() {
        let cfg = SlowConfig::default();
        for owner in [Some(AgentState::Idle), None] {
            let s = fold(&root_idle_log(owner));
            assert!(escalations(&s, "h", at(59), &cfg).is_empty(), "idle 59 min");
            let got = escalations(&s, "h", at(61), &cfg);
            let [
                Step::Raise {
                    cause, question, ..
                },
            ] = &got[..]
            else {
                panic!("{got:?}")
            };
            assert_eq!(cause, "root-idle@h");
            assert!(question.contains("coordinator is idle"), "{question}");
        }
        let longer = SlowConfig {
            escalate_min: 90,
            ..SlowConfig::default()
        };
        let s = fold(&root_idle_log(Some(AgentState::Idle)));
        assert!(
            escalations(&s, "h", at(61), &longer).is_empty(),
            "escalate_min > 60 waits for escalate_min"
        );
        assert_eq!(escalations(&s, "h", at(91), &longer).len(), 1);
    }

    /// #1852: the card is for a coordinator that took no turn on a delivered `WAKE`.
    #[test]
    fn only_an_unanswered_wake_raises_the_coordinators_card() {
        let cfg = SlowConfig::default();
        let own = root_idle_log(Some(AgentState::Working));
        assert_eq!(escalations(&fold(&own), "h", at(61), &cfg).len(), 1);
        let turn = |id: &str, state| {
            let body = AgentStateChanged {
                agent: ROOT.into(),
                state,
                session: None,
                bg_job: None,
            };
            event(id, 1, "s", Known::AgentState(body))
        };
        let mut reacted = own.clone();
        reacted.extend([
            turn("t1", AgentState::Working),
            turn("t2", AgentState::Idle),
        ]);
        let mut unsent = own.clone();
        unsent.retain(|e| e.id != "wake-shown");
        let mut at_once = unsent.clone();
        at_once.push(woke("wake", 0, AgentState::Working)[1].clone());
        for (why, log) in [
            ("a turn followed", reacted),
            ("not delivered", unsent),
            ("delivered into a turn", at_once),
        ] {
            let s = fold(&log);
            assert!(!s.coordinator_work(at(61)).is_empty(), "{why}");
            assert!(escalations(&s, "h", at(61), &cfg).is_empty(), "{why}");
        }
    }

    /// #1852: a task a lead creates and gives away seconds later is no news in between.
    #[test]
    fn a_task_with_no_owner_yet_is_not_the_coordinators_for_a_moment() {
        let cfg = SlowConfig::default();
        let mut log = root_idle_log(Some(AgentState::Idle));
        let step = escalations(&fold(&log), "h", at(61), &cfg).remove(0);
        log.push(raised("card", 61, &step));
        let body = serde_json::json!({ "title": "next" });
        let body = Known::TaskCreated(serde_json::from_value(body).unwrap());
        let mut new = event("new", 70, "r", body);
        new.task = Some("task:r/2".into());
        log.push(new);
        let s = fold(&log);
        assert!(s.coordinator_work_ids(at(71)).is_subset(&s.carded_for));
        assert!(!s.coordinator_work_ids(at(72)).is_subset(&s.carded_for));
    }

    /// #1852: the `WAKE` says what is wrong with each kind and what settles it.
    #[test]
    fn the_wake_names_each_kind_and_the_commands() {
        let mut log = root_idle_log(Some(AgentState::Idle));
        let body = serde_json::json!({ "title": "next" });
        let body = Known::TaskCreated(serde_json::from_value(body).unwrap());
        let mut new = event("new", 1, "r", body);
        new.task = Some("task:r/2".into());
        log.push(new);
        let s = fold(&log);
        let text = s.idle_wake(&s.coordinator_work(at(10)));
        assert!(
            text.starts_with("idle with 2 open task(s): no owner: task:r/2; yours"),
            "{text}"
        );
        assert!(
            text.contains("agent-fleet task add <task> --to <agent>"),
            "{text}"
        );
        let gone = fold(&[log, vec![gone_down("gone", WORKER)]].concat());
        let text = gone.idle_wake(&gone.coordinator_work(at(10)));
        assert!(text.contains("its owner is gone: task:r/1"), "{text}");
    }

    fn gone_down(id: &str, agent: &str) -> Event {
        let body = AgentDown {
            agent: agent.into(),
            reason: None,
            session: None,
        };
        event(id, 0, "p", Known::AgentDown(body))
    }

    /// An event `who` wrote about `task`.
    fn by(id: &str, who: &str, task: Option<&str>, body: Known) -> Event {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: who.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        (e.id, e.ts) = (id.into(), at(1));
        e.task = task.map(str::to_string);
        e.into_event()
    }

    fn asked(id: &str, who: &str) -> Event {
        let body = serde_json::json!({ "question": "which?", "options": [] });
        let body = Known::AskRaised(serde_json::from_value(body).unwrap());
        by(id, who, Some(TASK), body)
    }

    fn blocks(id: &str, who: &str, task: Option<&str>) -> Event {
        let body = serde_json::json!({ "what": "a release" });
        let body = Known::BlockerRaised(serde_json::from_value(body).unwrap());
        by(id, who, task, body)
    }

    /// #1779: a task the coordinator cannot act on now raises no card; one it can does.
    #[test]
    fn only_the_tasks_the_coordinator_can_act_on_raise_its_card() {
        let cfg = SlowConfig::default();
        let own = root_idle_log(Some(AgentState::Idle));
        assert_eq!(fold(&own).coordinator_work(at(61)).len(), 1);
        assert_eq!(escalations(&fold(&own), "h", at(61), &cfg).len(), 1);
        let mut led = own.clone();
        led.retain(|e| e.id != "lead-down");
        let with = |more: Event| [own.clone(), vec![more]].concat();
        for (why, log) in [
            ("under a domain lead that is up", led),
            ("the coordinator asked a person", with(asked("q1", ROOT))),
            ("its owner asked a person", with(asked("q2", WORKER))),
            ("an open blocker", with(blocks("b1", WORKER, Some(TASK)))),
            ("its owner waits", with(blocks("b2", WORKER, None))),
        ] {
            let s = fold(&log);
            assert!(s.coordinator_work(at(61)).is_empty(), "{why}");
            assert!(escalations(&s, "h", at(61), &cfg).is_empty(), "{why}");
        }
    }

    /// A question to an agent is not one a person holds (#1750): the coordinator can act.
    #[test]
    fn a_question_to_an_agent_leaves_the_task_the_coordinators() {
        let body = serde_json::json!({
            "question": "which?", "options": [], "addressee": "coordinator",
        });
        let body = Known::AskRaised(serde_json::from_value(body).unwrap());
        let mut log = root_idle_log(Some(AgentState::Idle));
        log.push(by("q", WORKER, Some(TASK), body));
        assert_eq!(fold(&log).coordinator_work(at(30)).len(), 1);
    }

    /// #1779: the card of one set of tasks is raised once; another set raises it again.
    #[test]
    fn the_same_set_of_tasks_is_not_carded_twice() {
        let cfg = SlowConfig::default();
        let mut log = root_idle_log(Some(AgentState::Idle));
        let step = escalations(&fold(&log), "h", at(61), &cfg).remove(0);
        let Step::Raise { action, .. } = &step else {
            panic!("{step:?}")
        };
        assert!(
            action.ends_with(": task:r/1"),
            "it names the task: {action}"
        );
        log.push(raised("card", 61, &step));
        let gone = serde_json::json!({ "reason": "cleared" });
        let gone = Known::AskWithdrawn(serde_json::from_value(gone).unwrap());
        let mut e = event("gone", 62, "p", gone);
        e.re = Some("card".into());
        log.push(e);
        // Past the stall the withdraw answered for: it was woken again since, and did nothing.
        log.extend(woke("wake2", 70, AgentState::Idle));
        let mut s = fold(&log);
        assert!(escalations(&s, "h", at(131), &cfg).is_empty(), "same set");
        s.carded_for.insert("task:r/done".into());
        assert!(
            escalations(&s, "h", at(131), &cfg).is_empty(),
            "a smaller set"
        );
        s.carded_for.clear();
        assert_eq!(escalations(&s, "h", at(131), &cfg).len(), 1);
    }

    /// #1779: a task that was held and is free again is news, however it was held.
    #[test]
    fn a_task_freed_again_is_carded_again() {
        let cfg = SlowConfig::default();
        let mut log = root_idle_log(Some(AgentState::Idle));
        let step = escalations(&fold(&log), "h", at(61), &cfg).remove(0);
        log.push(raised("card", 61, &step));
        let end = |id: &str, re: &str, body: Known| {
            let mut e = by(id, WORKER, Some(TASK), body);
            e.re = Some(re.into());
            e
        };
        let lifted = serde_json::from_value(serde_json::json!({})).unwrap();
        let gone = serde_json::from_value(serde_json::json!({ "reason": "told" })).unwrap();
        let dep = |id: &str, kind: fn(Dep) -> Known| {
            by(
                id,
                ROOT,
                Some(TASK),
                kind(Dep {
                    on: "task:r/2".into(),
                }),
            )
        };
        for (why, held, freed) in [
            (
                "a blocker",
                blocks("b", WORKER, Some(TASK)),
                end("b-end", "b", Known::BlockerResolved(lifted)),
            ),
            (
                "a question",
                asked("q", WORKER),
                end("q-end", "q", Known::AskWithdrawn(gone)),
            ),
            (
                "a dependency",
                dep("d", Known::DepAdded),
                dep("d-end", Known::DepRemoved),
            ),
        ] {
            let mut log = log.clone();
            log.push(held);
            assert!(fold(&log).carded_for.is_empty(), "{why}");
            log.push(freed);
            let s = fold(&log);
            assert!(!s.coordinator_work(at(30)).is_empty(), "{why}");
            assert!(s.carded_for.is_empty(), "{why}: news again");
        }
        assert!(!fold(&log).carded_for.is_empty(), "nothing held it");
    }

    #[test]
    fn a_trust_blocked_reviewer_spawn_raises_one_ask_with_its_action_and_cost_then_withdraws() {
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        log.push(spawn_failed("sp7", 2, RV, &trust_error()));
        let cfg = SlowConfig::default();
        assert_eq!(cfg.escalate_min, 15);
        let s = fold(&log);
        assert!(escalations(&s, "h", at(16), &cfg).is_empty(), "held 14 min");
        assert!(
            escalations(&s, "elsewhere", at(30), &cfg).is_empty(),
            "only the root's host escalates"
        );
        let got = escalations(&s, "h", at(17), &cfg);
        assert_eq!(got.len(), 1, "{got:?}");
        let Step::Raise {
            to,
            cause,
            question,
            action,
        } = &got[0]
        else {
            panic!("{got:?}")
        };
        assert_eq!((to.as_str(), cause.as_str()), (ROOT, "claude-trust@h"));
        assert!(question.contains("o/r#7"), "the PR waiting: {question}");
        assert!(question.contains("1 agent"), "{question}");
        assert!(question.contains("0.2 h"), "15 min held: {question}");
        assert!(
            action.contains("on h") && action.contains("o/r") && action.contains("trust"),
            "{action}"
        );
        // Published, it is the one card: a second PR blocked by the same cause adds nothing.
        log.push(raised("esc1", 17, &got[0]));
        log.push(reviewer_spawn("sp8", 20, "agent:h/s/rv8", 8));
        log.push(spawn_failed("sp8", 21, "agent:h/s/rv8", &trust_error()));
        let s = fold(&log);
        assert!(s.asks["esc1"].ask().cause.is_some());
        assert!(escalations(&s, "h", at(60), &cfg).is_empty());
        // The operator trusts the folder: the refusing host tells the coordinator, and the ask
        // goes. The older refusal of the same profile does not come back.
        log.push(trusted_tell("hh", 70, "sp8"));
        let s = fold(&log);
        let got = escalations(&s, "h", at(71), &cfg);
        assert!(
            matches!(&got[..], [Step::Withdraw { ask, .. }] if ask == "esc1"),
            "{got:?}"
        );
    }

    #[test]
    fn a_reviewer_refused_for_an_untrusted_folder_raises_the_trust_ask_then_withdraws() {
        let mut log = fixture();
        log.push(health("h0", 0, &["o/r"]));
        log.push(event(
            "rt",
            1,
            "s",
            Known::MsgSent(MsgSent {
                to: LEAD.into(),
                kind: "BLOCKED".into(),
                reference: "review-trust@h o/r o/r#7".into(),
                text: "Claude Code would ask to trust o/r on h".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        let cfg = SlowConfig::default();
        let s = fold(&log);
        assert!(escalations(&s, "h", at(15), &cfg).is_empty(), "held 14 min");
        let got = escalations(&s, "h", at(17), &cfg);
        let [
            Step::Raise {
                cause, question, ..
            },
        ] = &got[..]
        else {
            panic!("{got:?}")
        };
        assert_eq!(cause, "claude-trust@h");
        assert!(question.contains("o/r#7"), "{question}");
        log.push(raised("esc1", 17, &got[0]));
        log.push(health("h1", 70, &[]));
        let got = escalations(&fold(&log), "h", at(71), &cfg);
        assert!(
            matches!(&got[..], [Step::Withdraw { ask, .. }] if ask == "esc1"),
            "{got:?}"
        );
    }

    fn trust_tell(id: &str, mins: i64, from: &str) -> Event {
        let mut e = event(
            id,
            mins,
            "s",
            Known::MsgSent(MsgSent {
                to: LEAD.into(),
                kind: "BLOCKED".into(),
                reference: "review-trust@h o/r o/r#7".into(),
                text: "Claude Code would ask to trust o/r on h".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        e.actor.id = from.into();
        e
    }

    #[test]
    fn a_review_trust_tell_counts_only_from_the_host_it_names() {
        let mut log = fixture();
        log.push(trust_tell("rt", 1, "host:other"));
        assert!(fold(&log).review_trust.is_empty());
        log.push(trust_tell("rt2", 2, "host:h"));
        assert_eq!(fold(&log).review_trust.len(), 1);
    }

    #[test]
    fn a_review_trust_entry_leaves_the_state_when_the_host_trusts_or_the_pr_ends() {
        let mut log = fixture();
        log.push(health("h0", 0, &["o/r"]));
        log.push(trust_tell("rt", 1, "host:h"));
        assert_eq!(fold(&log).review_trust.len(), 1);
        let mut trusted = log.clone();
        trusted.push(health("h1", 5, &[]));
        assert!(fold(&trusted).review_trust.is_empty());
        for (phase, open) in [
            (crate::event::PrPhase::Open, true),
            (crate::event::PrPhase::Merged, false),
            (crate::event::PrPhase::Closed, false),
        ] {
            let mut l = log.clone();
            l.push(event(
                "pr",
                5,
                "s",
                Known::PrState(crate::event::PrState {
                    repo: "o/r".into(),
                    pr: 7,
                    state: phase,
                    head: None,
                    checks: None,
                    review: None,
                    mergeable: None,
                    ci: None,
                    title: None,
                }),
            ));
            assert_eq!(!fold(&l).review_trust.is_empty(), open, "{phase:?}");
        }
    }

    #[test]
    fn a_quota_stop_raises_only_when_no_fallback_runs_and_the_reset_is_far() {
        let quota = |id: &str, agent: &str, until: i64| {
            event(
                id,
                0,
                "s",
                Known::AgentStuck(AgentStuck {
                    agent: agent.into(),
                    cause: Some(StuckCause::Quota),
                    detail: "out of quota".into(),
                    until: Some(at(until)),
                    session: None,
                }),
            )
        };
        let cfg = SlowConfig::default();
        let mut log = fixture();
        log.push(quota("q", WORKER, 300));
        let s = fold(&log);
        let got = escalations(&s, "h", at(20), &cfg);
        assert!(
            matches!(&got[..], [Step::Raise { cause, .. }] if cause.starts_with("quota:")),
            "{got:?}"
        );
        // Raised, it stays while the reset nears: only the quota lifting withdraws it.
        let mut asked = log.clone();
        asked.push(raised("esc1", 20, &got[0]));
        assert!(escalations(&fold(&asked), "h", at(290), &cfg).is_empty());
        // The reset is near: it clears itself.
        let mut near = fixture();
        near.push(quota("q", WORKER, 30));
        assert!(escalations(&fold(&near), "h", at(20), &cfg).is_empty());
        // The on_quota fallback took the work: nothing to ask.
        let mut handed = log.clone();
        let mut h = reviewer_spawn("handoff", 1, "agent:h/s/fallback", 1);
        if let Body::Known(Known::SpawnRequested(r)) = &mut h.body {
            r.replaces = Some(WORKER.into());
        }
        handed.push(h);
        assert!(escalations(&fold(&handed), "h", at(20), &cfg).is_empty());
    }

    #[test]
    fn a_host_raised_ask_is_valid_without_a_task_shows_in_the_inbox_and_the_host_withdraws_it() {
        let e = Envelope::new(
            actor(),
            "s",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "q".into(),
                options: Vec::new(),
                recommendation: None,
                context: None,
                cause: Some("claude-trust@h".into()),
            }),
        );
        assert!(parse_strict(&serde_json::to_value(&e).unwrap()).is_ok());
        let mut forged = e.clone().task(TASK);
        forged.actor = Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        };
        assert!(
            parse_strict(&serde_json::to_value(&forged).unwrap()).is_err(),
            "only a host sets cause"
        );
        let mut s = State::default();
        s.apply(&e.clone().into_event());
        let inbox = s.inbox();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].level, Level::RootCoordinator);
        let ask = s.asks[&e.id].ask();
        assert!(s.may_withdraw("host:other", ask), "the root may move hosts");
        assert!(!s.may_withdraw("agent:h/s/x", ask));
        s.apply(&role("role-root", 0, ROOT, Level::RootCoordinator, None));
        assert!(s.may_withdraw(ROOT, &s.asks[&e.id].ask().clone()));
    }

    const CX: &str = "agent:h/s/cx";

    fn codex_up() -> Event {
        let mut e = up("up-cx", 0, CX);
        if let Body::Known(Known::AgentUp(u)) = &mut e.body {
            u.kind = Some("codex".into());
        }
        e
    }

    fn stuck_on(id: &str, cause: StuckCause, detail: &str) -> Event {
        event(
            id,
            0,
            "s",
            Known::AgentStuck(AgentStuck {
                agent: CX.into(),
                cause: Some(cause),
                detail: detail.into(),
                until: None,
                session: None,
            }),
        )
    }

    fn causes(log: &[Event], mins: i64) -> Vec<String> {
        escalations(&fold(log), "h", at(mins), &SlowConfig::default())
            .into_iter()
            .filter_map(|s| match s {
                Step::Raise { cause, .. } => Some(cause),
                Step::Withdraw { .. } => None,
            })
            .collect()
    }

    #[test]
    fn an_agent_stopped_at_a_dialog_or_logged_out_raises_its_cause_and_a_plain_prompt_does_not() {
        use crate::program::screen::{HOOK_REVIEW_CAUSE, SWITCH_PICKER_CAUSE};
        let with = |e: Event| {
            let mut log = fixture();
            log.push(codex_up());
            log.push(e);
            log
        };
        let hooks = with(stuck_on("st", StuckCause::Permission, HOOK_REVIEW_CAUSE));
        assert_eq!(causes(&hooks, 15), ["codex-hooks@h"]);
        let login = with(stuck_on("st", StuckCause::Account, "not logged in"));
        assert_eq!(causes(&login, 15), ["login:codex@h"]);
        let mut picker = with(stuck_on("st", StuckCause::Quota, SWITCH_PICKER_CAUSE));
        assert_eq!(causes(&picker, 15), ["codex-picker@h"]);
        // The fleet answers nothing, but a plain permission prompt is the lead's tell, not an ask.
        let plain = with(stuck_on(
            "st",
            StuckCause::Permission,
            "a permission or trust prompt waits",
        ));
        assert!(causes(&plain, 60).is_empty());
        // The picker's on_quota fallback took the work.
        let mut h = reviewer_spawn("handoff", 1, "agent:h/s/fallback", 1);
        if let Body::Known(Known::SpawnRequested(r)) = &mut h.body {
            r.replaces = Some(CX.into());
        }
        picker.push(h);
        assert!(causes(&picker, 15).is_empty());
    }

    #[test]
    fn an_answered_escalation_is_not_raised_again_until_its_cause_clears_and_comes_back() {
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        log.push(spawn_failed("sp7", 0, RV, &trust_error()));
        let got = escalations(&fold(&log), "h", at(15), &SlowConfig::default());
        log.push(raised("esc1", 15, &got[0]));
        let mut answer = event(
            "ans1",
            20,
            "s",
            Known::AskAnswered(AskAnswered {
                said: None,
                rule: None,
                why: None,
                avoidable: None,
                answer: "on it".into(),
                approve: false,
                approves: None,
                msg: "m".into(),
            }),
        );
        answer.re = Some("esc1".into());
        log.push(answer);
        assert!(causes(&log, 60).is_empty(), "answered: not asked again");
        // Cleared and withdrawn, then a new spawn stalls on the same dialog: a new ask.
        log.push(trusted_tell("hh", 70, "sp7"));
        let mut w = event(
            "w1",
            71,
            "s",
            Known::AskWithdrawn(AskWithdrawn {
                answer: None,
                reason: "cleared".into(),
                standing: None,
                quoted: None,
            }),
        );
        w.re = Some("esc1".into());
        log.push(w);
        log.push(reviewer_spawn("sp9", 80, "agent:h/s/rv9", 9));
        log.push(spawn_failed("sp9", 81, "agent:h/s/rv9", &trust_error()));
        assert!(causes(&log, 95).is_empty(), "held 14 min");
        assert_eq!(causes(&log, 96), ["claude-trust@h"]);
    }

    #[test]
    fn a_host_escalation_rings_the_root_at_once_with_its_action_and_once() {
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        log.push(spawn_failed("sp7", 0, RV, &trust_error()));
        let got = escalations(&fold(&log), "h", at(15), &SlowConfig::default());
        log.push(raised("esc1", 15, &got[0]));
        let s = fold(&log);
        let rung = asks(&s, &log, "h", at(15), &SlowConfig::default());
        assert_eq!(rung.len(), 1, "not after ask_min: {rung:?}");
        assert_eq!(
            (rung[0].kind, rung[0].reference.as_str()),
            ("DECISION", "esc1")
        );
        assert!(
            rung[0].text.contains("the one action: on h"),
            "{}",
            rung[0].text
        );
        let mut sent = event(
            "dec1",
            15,
            "s",
            Known::MsgSent(MsgSent {
                to: ROOT.into(),
                kind: "DECISION".into(),
                reference: "esc1".into(),
                text: rung[0].text.clone(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        sent.re = None;
        log.push(sent);
        assert!(asks(&fold(&log), &log, "h", at(16), &SlowConfig::default()).is_empty());
    }

    /// #1891: a host's offer to write a cleanup is no stall: the root's host leaves it open,
    /// nobody is rung at once, and it blocks no work.
    #[test]
    fn a_cleanup_offer_is_neither_withdrawn_nor_rung_as_an_escalation() {
        let mut log = fixture();
        log.push(raised(
            "c1",
            0,
            &Step::Raise {
                to: ROOT.into(),
                cause: "cleanup:fails:o/r@h".into(),
                question: "o/r: its cleanup fails".into(),
                action: "have an agent write it".into(),
            },
        ));
        let s = fold(&log);
        let cfg = SlowConfig::default();
        assert!(escalations(&s, "h", at(15), &cfg).is_empty());
        assert!(asks(&s, &log, "h", at(1), &cfg).is_empty());
        assert!(!s.ask_blocks(s.asks["c1"].ask()));
        // The card of the worktrees nobody owns (#1830) is one more.
        log.push(raised(
            "c2",
            0,
            &Step::Raise {
                to: ROOT.into(),
                cause: "ownerless@h".into(),
                question: "1. /w/a | 1 MB".into(),
                action: "keep or give up".into(),
            },
        ));
        let s = fold(&log);
        assert!(escalations(&s, "h", at(15), &cfg).is_empty());
        assert!(!s.ask_blocks(s.asks["c2"].ask()));
        // So is the one for a `since` line the host cannot read (#2968), by its own cause.
        let mut card = raised(
            "c3",
            0,
            &Step::Raise {
                to: ROOT.into(),
                cause: String::new(),
                question: String::new(),
                action: String::new(),
            },
        );
        card.body = Body::Known(Known::AskRaised(crate::host::unsure::card("h")));
        log.push(card);
        let s = fold(&log);
        assert!(escalations(&s, "h", at(15), &cfg).is_empty());
        assert!(!s.ask_blocks(s.asks["c3"].ask()));
        // And the one about the worktrees from before the fleet. A host of an older version knows
        // only how the cause begins.
        let ask = crate::leftovers::old::card(&crate::old_trees::About::Start, "h", &[]);
        assert!(ask.cause.as_ref().unwrap().starts_with("ownerless@"));
        let mut card = log.last().unwrap().clone();
        card.id = "c4".into();
        card.body = Body::Known(Known::AskRaised(ask));
        log.push(card);
        let s = fold(&log);
        assert!(escalations(&s, "h", at(15), &cfg).is_empty());
        assert!(!s.ask_blocks(s.asks["c4"].ask()));
    }

    #[test]
    fn a_later_spawn_that_starts_in_the_same_repository_clears_a_dialog_failure() {
        let hooks = format!("{}; the screen:", crate::program::screen::HOOK_REVIEW_CAUSE);
        let mut log = fixture();
        log.push(reviewer_spawn("sp7", 0, RV, 7));
        log.push(spawn_failed("sp7", 0, RV, &hooks));
        assert_eq!(causes(&log, 15), ["codex-hooks@h"]);
        let got = escalations(&fold(&log), "h", at(15), &SlowConfig::default());
        log.push(raised("esc1", 15, &got[0]));
        log.push(reviewer_spawn("sp8", 30, "agent:h/s/rv8", 8));
        let mut ok = spawn_failed("sp8", 31, "agent:h/s/rv8", "");
        if let Body::Known(Known::SpawnResult(r)) = &mut ok.body {
            (r.ok, r.error) = (true, None);
        }
        log.push(ok);
        let got = escalations(&fold(&log), "h", at(32), &SlowConfig::default());
        assert!(
            matches!(&got[..], [Step::Withdraw { ask, .. }] if ask == "esc1"),
            "{got:?}"
        );
    }
}
