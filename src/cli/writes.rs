//! The commands that write what #2823 added to the log. Each is behind `writers::WRITERS_ON`,
//! and refuses, read off the state, what the fold would drop without a word.

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::cli::ctx::Ctx;
use crate::cli::goals::{connected_repos, goal_id, projects, too_long, writers_project};
use crate::cli::{Cmd, ProposalCmd};
use crate::decide;
use crate::event::{
    Actor, ActorKind, Envelope, GoalChecked, GoalLinked, Known, LinkRole, MsgSent, ProjectLead,
    ProjectOrdered, ProposalAccepted, ProposalDeclined, ProposalEnded, ProposalMade, TaskLinked,
};
use crate::state::{
    GoalPhase, Link, MAX_LINKS, ProposalMove, State, WorkProposal, WorkProposalState,
    is_lead_level, web_address,
};
use crate::writers;

/// The writer and the state a command is checked against. Not spooled: what cannot be checked
/// is not written.
async fn read(ctx: &Ctx) -> Result<(Actor, State)> {
    let me = ctx.me().await?;
    let state =
        ctx.client()?.state().await.map_err(|err| {
            anyhow::anyhow!("hub unreachable ({err}); this is refused, not spooled")
        })?;
    Ok((me, state))
}

async fn send(ctx: &Ctx, e: Envelope<Known>) -> Result<()> {
    if let Some(why) = too_long(&e.body) {
        bail!("{why}");
    }
    ctx.client()?.write_unspooled(&e).await
}

fn root(state: &State, me: &Actor) -> bool {
    me.kind == ActorKind::Agent && state.is_root(&me.id)
}

/// A name that no connected repository, task or goal has is most likely a typing slip.
fn known_project(state: &State, repos: &[String], project: &str) -> Result<()> {
    let known = projects(state, repos);
    if known.contains(project) {
        return Ok(());
    }
    let known: Vec<&str> = known.into_iter().collect();
    bail!(
        "no connected repository, task or goal is in a project `{project}`; there are: {}",
        known.join(", ")
    )
}

/// What `role <agent> --leads` writes; `None`: it is so already.
fn lead_named(
    state: &State,
    me: &Actor,
    agent: &str,
    project: &str,
    repos: &[String],
    now: DateTime<Utc>,
) -> Result<Option<ProjectLead>> {
    may_name_leads(state, me)?;
    known_project(state, repos, project)?;
    let id = state.running_now(agent);
    state
        .refuses_project_lead(&id, now)
        .map_err(anyhow::Error::msg)?;
    if state.project_lead(project).as_ref() == Some(&id) {
        return Ok(None);
    }
    Ok(Some(ProjectLead {
        project: project.into(),
        lead: Some(id),
    }))
}

/// What `role <agent> --no-longer-leads` writes.
fn lead_ended(state: &State, me: &Actor, agent: &str, project: &str) -> Result<ProjectLead> {
    may_name_leads(state, me)?;
    match state.project_lead(project) {
        Some(lead) if lead == state.running_now(agent) => Ok(ProjectLead {
            project: project.into(),
            lead: None,
        }),
        Some(lead) => bail!("{agent} does not lead `{project}`: {lead} does"),
        None => bail!("nobody leads `{project}`"),
    }
}

fn may_name_leads(state: &State, me: &Actor) -> Result<()> {
    if !root(state, me) {
        bail!("only the coordinator names who leads a project");
    }
    Ok(())
}

pub(crate) async fn project_lead(
    ctx: &Ctx,
    agent: &str,
    named: Option<&str>,
    ended: Option<&str>,
    now: DateTime<Utc>,
) -> Result<()> {
    writers::require("who leads a project")?;
    let id = ctx.role_agent(agent).await?;
    let (me, state) = read(ctx).await?;
    let (project, body) = match (named, ended) {
        (Some(project), _) => {
            let repos = connected_repos(ctx)?;
            match lead_named(&state, &me, &id, project, &repos, now)? {
                Some(body) => (project, body),
                None => {
                    println!("{id} leads {project} already");
                    return Ok(());
                }
            }
        }
        (None, Some(project)) => (project, lead_ended(&state, &me, &id, project)?),
        (None, None) => unreachable!("one of the two flags"),
    };
    let said = match &body.lead {
        Some(lead) => format!("{lead} leads {project}"),
        None => format!("nobody leads {project}"),
    };
    let was = state.project_lead(project);
    let tells = state.lead_tells(
        project,
        was.as_deref(),
        body.lead.as_deref(),
        "the coordinator",
        now,
    );
    send(
        ctx,
        Envelope::new(me.clone(), project, Known::ProjectLead(body)),
    )
    .await?;
    println!("lead.project: {said}");
    for (to, text) in tells.into_iter().filter(|(to, _)| *to != me.id) {
        let tell = Known::MsgSent(MsgSent {
            to,
            kind: "FYI".into(),
            reference: project.into(),
            text,
            closes: Vec::new(),
            group: None,
        });
        send(ctx, Envelope::new(me.clone(), project, tell)).await?;
    }
    Ok(())
}

/// What `goal check` writes: the version that stands, by the goal's one checker, once.
fn checked(
    state: &State,
    me: &Actor,
    goal: &str,
    version: u32,
    seen: Option<&str>,
) -> Result<GoalChecked> {
    let Some(g) = state.goals.get(goal) else {
        bail!("no {goal}");
    };
    let Some(lead) = state.project_lead(&g.project) else {
        bail!(
            "nobody is named to lead `{}`, so nobody checks {goal}",
            g.project
        );
    };
    let Some(checker) = state.goal_checker(g) else {
        bail!("{lead} leads {goal} itself: nobody checks its own goal");
    };
    if me.kind != ActorKind::Agent || me.id != checker {
        bail!("only {checker} checks {goal}");
    }
    if *g.phase() != GoalPhase::Proposed {
        bail!("{goal} is not proposed: a check comes before the person's yes");
    }
    if version != g.words.version {
        let now = g.words.version;
        bail!("{goal} is at version {now}: read it again (`agent-fleet goals`)");
    }
    if (g.versions.last()).is_none_or(|v| v.checked.is_some()) {
        bail!("version {version} of {goal} is checked already");
    }
    Ok(GoalChecked {
        goal: goal.into(),
        version,
        words: seen
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Into::into),
    })
}

pub(crate) async fn goal_check(
    ctx: &Ctx,
    goal: &str,
    version: u32,
    seen: Option<&str>,
) -> Result<()> {
    writers::require("a goal's check")?;
    let (me, state) = read(ctx).await?;
    let body = checked(&state, &me, goal, version, seen)?;
    let project = state.goals[goal].project.clone();
    send(ctx, Envelope::new(me, project, Known::GoalChecked(body))).await?;
    println!("goal.checked {goal}; it opens nothing, the person still says yes");
    Ok(())
}

/// The row and the reason an agent's `ask answer` records, each as it was given before or
/// after `answer`. A flag given is written or refused, never dropped.
pub(crate) fn answered_by(
    rule: [Option<&str>; 2],
    why: [Option<&str>; 2],
) -> Result<(Option<String>, Option<String>)> {
    answered_by_if(writers::WRITERS_ON, rule, why)
}

/// With the release's switch off (`on`), `ask`'s own `--rule` and `--why`, the first of each
/// pair, are left unread before `answer`, as they were; those after it are refused.
fn answered_by_if(
    on: bool,
    rule: [Option<&str>; 2],
    why: [Option<&str>; 2],
) -> Result<(Option<String>, Option<String>)> {
    let read = if on { &[rule, why][..] } else { &[] };
    let none = read.iter().flatten().all(Option::is_none) && rule[1].is_none() && why[1].is_none();
    if none {
        return Ok((None, None));
    }
    writers::require_if(on, "the rule of an answer")?;
    by_row(rule, why)
}

/// The rows an agent decides by are the leads' of `decide`, by the names `ask` gives them.
fn by_row(
    rule: [Option<&str>; 2],
    why: [Option<&str>; 2],
) -> Result<(Option<String>, Option<String>)> {
    let one = |flag: &str, [a, b]: [Option<&str>; 2]| match (a, b) {
        (Some(_), Some(_)) => bail!("--{flag} is given twice"),
        (a, b) => Ok(a
            .or(b)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)),
    };
    let (Some(rule), Some(why)) = (one("rule", rule)?, one("why", why)?) else {
        bail!("--rule and --why go together: the row you decided by, and one sentence why");
    };
    let names = || {
        decide::rows()
            .iter()
            .flat_map(|r| r.leads_rules.iter().copied())
    };
    let Some(name) = names().find(|n| n.eq_ignore_ascii_case(&rule)) else {
        let names: Vec<&str> = names().collect();
        bail!(
            "`{rule}` is no row you decide by; --rule takes one of: {}",
            names.join(", ")
        );
    };
    Ok((Some(name.into()), Some(why)))
}

/// One `link` as it was typed.
pub(crate) struct NewLink {
    url: String,
    title: Option<String>,
    role: LinkRole,
    removed: bool,
}

impl NewLink {
    pub(crate) fn of(url: &str, title: Option<&str>, source: bool, removed: bool) -> Self {
        Self {
            url: url.into(),
            title: title.map(Into::into),
            role: match source {
                true => LinkRole::Source,
                false => LinkRole::Related,
            },
            removed,
        }
    }
}

/// Any agent links: the event says who. What the fold leaves as it is, the command refuses.
fn may_link(me: &Actor, what: &str, links: &[Link], link: &NewLink) -> Result<()> {
    if me.kind != ActorKind::Agent {
        bail!("only an agent of the fleet writes a link");
    }
    let url = &link.url;
    let held = links.iter().any(|l| l.url == *url);
    match () {
        _ if link.removed && !held => bail!("{what} has no link {url}"),
        _ if link.removed => Ok(()),
        _ if !web_address(url) => bail!("a link is an http:// or https:// address, not `{url}`"),
        _ if !held && links.len() >= MAX_LINKS => {
            bail!("{what} has {MAX_LINKS} links already: take one away first")
        }
        _ => Ok(()),
    }
}

fn goal_linked(state: &State, me: &Actor, goal: &str, link: NewLink) -> Result<GoalLinked> {
    let Some(g) = state.goals.get(goal) else {
        bail!("no {goal}");
    };
    may_link(me, goal, &g.links, &link)?;
    Ok(GoalLinked {
        goal: goal.into(),
        url: link.url,
        title: link.title,
        role: link.role,
        removed: link.removed,
    })
}

pub(crate) async fn goal_link(ctx: &Ctx, goal: &str, link: NewLink) -> Result<()> {
    writers::require("a goal's link")?;
    let (me, state) = read(ctx).await?;
    let body = goal_linked(&state, &me, goal, link)?;
    let project = state.goals[goal].project.clone();
    send(ctx, Envelope::new(me, project, Known::GoalLinked(body))).await?;
    println!("goal.linked {goal}");
    Ok(())
}

/// The task by the id it has now, with what `task link` writes on it.
fn task_linked(
    state: &State,
    me: &Actor,
    task: &str,
    link: NewLink,
) -> Result<(String, TaskLinked)> {
    let id = state.renamed_to(task).map_or(task, String::as_str);
    let Some(t) = state.tasks.get(id) else {
        bail!("no {task}");
    };
    may_link(me, id, &t.links, &link)?;
    let body = TaskLinked {
        url: link.url,
        title: link.title,
        role: link.role,
        removed: link.removed,
    };
    Ok((id.into(), body))
}

pub(crate) async fn task_link(ctx: &Ctx, task: &str, link: NewLink) -> Result<()> {
    writers::require("a task's link")?;
    let (me, state) = read(ctx).await?;
    let (id, body) = task_linked(&state, &me, task, link)?;
    let e = Envelope::new(me, ctx.project_of(&id), Known::TaskLinked(body)).task(&id);
    send(ctx, e).await?;
    println!("task.linked {id}");
    Ok(())
}

/// What `priority before` writes.
fn project_placed(
    state: &State,
    me: &Actor,
    project: &str,
    before: Option<&str>,
    repos: &[String],
) -> Result<ProjectOrdered> {
    let body = ProjectOrdered {
        project: project.into(),
        before: before.map(Into::into),
    };
    let moved = state.project_move(me, &body);
    // Who may is said before what is wrong with a name.
    if root(state, me) {
        for name in [Some(project), before].into_iter().flatten() {
            known_project(state, repos, name)?;
        }
    }
    moved.map_err(anyhow::Error::msg)?;
    Ok(body)
}

pub(crate) async fn project_before(ctx: &Ctx, project: &str, before: Option<&str>) -> Result<()> {
    writers::require("the order of projects")?;
    let (me, state) = read(ctx).await?;
    let repos = connected_repos(ctx)?;
    let body = project_placed(&state, &me, project, before, &repos)?;
    send(ctx, Envelope::new(me, project, Known::ProjectOrdered(body))).await?;
    println!("project.ordered {project}");
    Ok(())
}

/// One proposal as `proposal ls` shows it.
#[derive(Serialize)]
struct Listed<'a> {
    name: &'a str,
    #[serde(flatten)]
    proposal: &'a WorkProposal,
}

/// The oldest first. Without `all`, those somebody still owes a word on: not decided, or
/// accepted with no outcome.
fn listed<'a>(state: &'a State, project: Option<&str>, all: bool) -> Vec<Listed<'a>> {
    use WorkProposalState::{Accepted, Made};
    let mut found: Vec<Listed> = (state.proposals.iter())
        .filter(|(_, p)| project.is_none_or(|only| p.project == only))
        .filter(|(_, p)| all || matches!(p.state, Made | Accepted { .. }))
        .map(|(name, proposal)| Listed { name, proposal })
        .collect();
    found.sort_by_key(|l| (l.proposal.at, l.name));
    found
}

/// Another agent's words: what cannot be seen is written out, and a further line stays under its
/// own proposal.
fn rendered(found: &[Listed]) -> String {
    let shown = |text: &str| crate::ui::visible(text).replace('\n', "\n      ");
    let mut out = String::new();
    for Listed { name, proposal: p } in found {
        let state = match &p.state {
            WorkProposalState::Made => "not decided".into(),
            WorkProposalState::Accepted { goal, task, .. } => {
                let became: Vec<&str> = [goal, task]
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .collect();
                match became.is_empty() {
                    true => "accepted".into(),
                    false => format!("accepted as {}", became.join(", ")),
                }
            }
            WorkProposalState::Declined { why, .. } => match why {
                Some(why) => format!("declined: {why}"),
                None => "declined".into(),
            },
            WorkProposalState::Ended { outcome, .. } => format!("ended: {outcome}"),
        };
        out += &format!(
            "{}  [{}]  {}  by {}\n    {}\n",
            shown(name),
            shown(&p.project),
            shown(&state),
            shown(&p.by),
            shown(&p.text),
        );
        for (word, text) in [("gain", &p.gain), ("cost", &p.cost)] {
            if let Some(text) = text {
                out += &format!("    {word}: {}\n", shown(text));
            }
        }
    }
    if out.is_empty() {
        out = "no proposals\n".into();
    }
    out
}

/// What `proposal add` writes: a name is taken once, and the fold leaves a second one.
fn proposed(state: &State, me: &Actor, body: ProposalMade) -> Result<ProposalMade> {
    let name = &body.proposal;
    if me.kind != ActorKind::Agent {
        bail!("only an agent of the fleet proposes work");
    }
    if name.trim().is_empty() || body.text.trim().is_empty() {
        bail!("a proposal has a name and words");
    }
    if state.proposals.contains_key(name) {
        bail!("there is a proposal {name} already");
    }
    Ok(body)
}

pub(crate) async fn proposal(ctx: &Ctx) -> Result<()> {
    let Cmd::Proposal { cmd } = &ctx.cli.cmd else {
        unreachable!()
    };
    writers::require("a proposal")?;
    if let ProposalCmd::Ls { all, json } = cmd {
        let state = ctx.state_to_show().await?;
        let project = ctx.cli.project_given.then_some(ctx.cli.project.as_str());
        let found = listed(&state, project, *all);
        match json {
            true => println!("{}", serde_json::to_string_pretty(&found)?),
            false => print!("{}", rendered(&found)),
        }
        return Ok(());
    }
    let (me, state) = read(ctx).await?;
    match cmd {
        ProposalCmd::Ls { .. } => unreachable!("answered above"),
        ProposalCmd::Add {
            name,
            text,
            gain,
            cost,
            new_project,
        } => {
            let project = writers_project(ctx, &state, &me.id, *new_project).await?;
            let body = ProposalMade {
                proposal: name.clone(),
                project: project.clone(),
                text: text.clone(),
                gain: gain.clone(),
                cost: cost.clone(),
            };
            let body = Known::ProposalMade(proposed(&state, &me, body)?);
            send(ctx, Envelope::new(me, &project, body)).await?;
            println!(
                "proposal.made {name} in {project}. Nobody is told of it: tell your lead, who \
                 takes it or turns it down"
            );
        }
        ProposalCmd::Accept { name, goal, task } => {
            let goal = goal.as_deref().map(goal_id);
            let task = task.as_deref().map(|t| ctx.task_id(t));
            let (project, body) = accepted(&state, &me, name, goal, task)?;
            let body = Known::ProposalAccepted(body);
            send(ctx, Envelope::new(me.clone(), project.clone(), body)).await?;
            println!(
                "proposal.accepted {name}. Nothing starts by this: no goal, task or agent is made"
            );
            tell_proposer(ctx, &state, me, &project, name, true).await?;
        }
        ProposalCmd::Decline { name, why } => {
            let (project, body) = declined(&state, &me, name, why.as_deref())?;
            let body = Known::ProposalDeclined(body);
            send(ctx, Envelope::new(me.clone(), project.clone(), body)).await?;
            println!("proposal.declined {name}");
            tell_proposer(ctx, &state, me, &project, name, false).await?;
        }
        ProposalCmd::End { name, outcome } => {
            let (project, body) = ended(&state, &me, name, outcome)?;
            let body = Known::ProposalEnded(body);
            send(ctx, Envelope::new(me, project, body)).await?;
            println!("proposal.ended {name}");
        }
    }
    Ok(())
}

/// What `proposal accept|decline` tells: nothing to the one who decided it.
fn decided_tell(
    state: &State,
    me: &Actor,
    name: &str,
    accept: bool,
    now: DateTime<Utc>,
) -> Option<(String, String)> {
    let is_root = root(state, me);
    let by = match is_root {
        true => "the coordinator",
        false => me.id.as_str(),
    };
    let (to, text) = state.proposal_tell(name, accept, by, now)?;
    let own = to == me.id || to == crate::event::COORDINATOR && is_root;
    (!own).then_some((to, text))
}

/// Tells who proposed `name` what `me` made of it.
async fn tell_proposer(
    ctx: &Ctx,
    state: &State,
    me: Actor,
    project: &str,
    name: &str,
    accept: bool,
) -> Result<()> {
    let Some((to, text)) = decided_tell(state, &me, name, accept, Utc::now()) else {
        return Ok(());
    };
    let tell = Known::MsgSent(MsgSent {
        to,
        kind: "FYI".into(),
        reference: project.into(),
        text,
        closes: Vec::new(),
        group: None,
    });
    send(ctx, Envelope::new(me, project, tell)).await
}

/// Whether `me` may take `step` on the proposal `name`: the person, the coordinator or any
/// lead says what becomes of one, and the table of `WorkProposalState` which steps there are.
fn may_decide(state: &State, me: &Actor, name: &str, step: ProposalMove<'_>) -> Result<String> {
    let lead = (state.roles.get(&me.id)).is_some_and(|r| is_lead_level(r.level));
    if !(root(state, me) || me.kind == ActorKind::Agent && lead) {
        bail!("a lead or the coordinator decides a proposal");
    }
    let Some(p) = state.proposals.get(name) else {
        bail!("no proposal {name}");
    };
    if p.state.next(&step).is_none() {
        let now = match p.state {
            WorkProposalState::Made => "not accepted yet: only an accepted one ends",
            WorkProposalState::Accepted { .. } => {
                "accepted already: what is left is `proposal end`"
            }
            WorkProposalState::Declined { .. } => "declined: what is proposed again is new",
            WorkProposalState::Ended { .. } => "ended",
        };
        bail!("proposal {name} is {now}");
    }
    Ok(p.project.clone())
}

/// What `proposal accept` writes. What it names as becoming of it has to be there.
fn accepted(
    state: &State,
    me: &Actor,
    name: &str,
    goal: Option<String>,
    task: Option<String>,
) -> Result<(String, ProposalAccepted)> {
    let step = ProposalMove::Accept {
        goal: goal.as_deref(),
        task: task.as_deref(),
        by: &me.id,
        at: Utc::now(),
    };
    let project = may_decide(state, me, name, step)?;
    if let Some(goal) = &goal
        && !state.goals.contains_key(goal)
    {
        bail!("no {goal}");
    }
    let task = match task {
        Some(t) => {
            let id = state.renamed_to(&t).cloned().unwrap_or(t);
            if !state.tasks.contains_key(&id) {
                bail!("no {id}");
            }
            Some(id)
        }
        None => None,
    };
    let body = ProposalAccepted {
        proposal: name.into(),
        goal,
        task,
    };
    Ok((project, body))
}

fn declined(
    state: &State,
    me: &Actor,
    name: &str,
    why: Option<&str>,
) -> Result<(String, ProposalDeclined)> {
    let step = ProposalMove::Decline {
        why,
        by: &me.id,
        at: Utc::now(),
    };
    let project = may_decide(state, me, name, step)?;
    let body = ProposalDeclined {
        proposal: name.into(),
        why: why.map(Into::into),
    };
    Ok((project, body))
}

fn ended(state: &State, me: &Actor, name: &str, outcome: &str) -> Result<(String, ProposalEnded)> {
    let step = ProposalMove::End {
        outcome,
        at: Utc::now(),
    };
    let project = may_decide(state, me, name, step)?;
    if outcome.trim().is_empty() {
        bail!("say what came of it");
    }
    let body = ProposalEnded {
        proposal: name.into(),
        outcome: outcome.into(),
    };
    Ok((project, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const ROOT: &str = "agent:h/s/root";
    const LEAD: &str = "agent:h/s/lead";
    const WORKER: &str = "agent:h/s/worker";

    fn agent(id: &str) -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        }
    }

    fn says(state: &mut State, actor: &str, body: Known) {
        state.apply(&Envelope::new(agent(actor), "p", body).into_event());
    }

    fn known(kind: &str, data: Value) -> Known {
        serde_json::from_value(json!({"type": kind, "data": data})).unwrap()
    }

    /// A root, a lead and a worker, all up, and a goal of the project `p`.
    fn fleet() -> State {
        let mut s = State::default();
        for (id, level) in [
            (ROOT, "root-coordinator"),
            (LEAD, "domain-lead"),
            (WORKER, "implementer"),
        ] {
            let up = json!({"agent": id, "host": "h", "state": "idle"});
            says(&mut s, id, known("agent.up", up));
            let role = json!({"agent": id, "level": level});
            says(&mut s, ROOT, known("agent.role", role));
        }
        let goal = json!({"goal": "goal:a", "project": "p", "text": "t"});
        says(&mut s, LEAD, known("goal.created", goal));
        s
    }

    fn why<T: std::fmt::Debug>(r: Result<T>) -> String {
        r.unwrap_err().to_string()
    }

    #[test]
    fn the_coordinator_names_a_project_lead_and_the_fold_takes_it() {
        let (mut s, now) = (fleet(), Utc::now());
        let body = lead_named(&s, &agent(ROOT), LEAD, "p", &[], now);
        says(&mut s, ROOT, Known::ProjectLead(body.unwrap().unwrap()));
        assert_eq!(s.project_lead("p").as_deref(), Some(LEAD));
        let again = lead_named(&s, &agent(ROOT), LEAD, "p", &[], now);
        assert_eq!(again.unwrap(), None);

        let other = why(lead_ended(&s, &agent(ROOT), WORKER, "p"));
        assert!(other.contains(LEAD), "{other}");
        let ended = lead_ended(&s, &agent(ROOT), LEAD, "p").unwrap();
        says(&mut s, ROOT, Known::ProjectLead(ended));
        assert_eq!(s.project_lead("p"), None);
        let nobody = why(lead_ended(&s, &agent(ROOT), LEAD, "p"));
        assert!(nobody.contains("nobody leads"), "{nobody}");
    }

    /// The command tells what the board's press tells, and not the one who decided.
    #[test]
    fn a_decided_proposal_is_told_to_who_proposed_it() {
        let (mut s, now) = (fleet(), Utc::now());
        let made = json!({"proposal": "one", "project": "p", "text": "Cache it"});
        says(&mut s, WORKER, known("proposal.made", made));
        let (to, text) = decided_tell(&s, &agent(ROOT), "one", true, now).unwrap();
        assert_eq!(to, WORKER);
        assert_eq!(
            text,
            "the coordinator accepted your proposal one \"Cache it\": make it a goal or a \
             task, nothing starts by itself"
        );
        let (_, text) = decided_tell(&s, &agent(LEAD), "one", false, now).unwrap();
        assert_eq!(
            text,
            format!("{LEAD} declined your proposal one \"Cache it\"")
        );
        assert_eq!(decided_tell(&s, &agent(WORKER), "one", true, now), None);
        s.proposals.get_mut("one").unwrap().by = "agent:h/s/ghost".into();
        let (to, _) = decided_tell(&s, &agent(LEAD), "one", true, now).unwrap();
        assert_eq!(to, crate::event::COORDINATOR);
        assert_eq!(decided_tell(&s, &agent(ROOT), "one", true, now), None);
    }

    #[test]
    fn who_may_not_name_a_project_lead_and_who_may_not_be_one() {
        let (s, now) = (fleet(), Utc::now());
        for me in [LEAD, WORKER] {
            let refused = why(lead_named(&s, &agent(me), LEAD, "p", &[], now));
            assert!(refused.starts_with("only the coordinator"), "{refused}");
            assert!(why(lead_ended(&s, &agent(me), LEAD, "p")).starts_with("only"));
            let mut dropped = s.clone();
            let body = json!({"project": "p", "lead": LEAD});
            says(&mut dropped, me, known("lead.project", body));
            assert_eq!(dropped.project_lead("p"), None);
        }
        let named = |who, project| why(lead_named(&s, &agent(ROOT), who, project, &[], now));
        assert!(named(WORKER, "p").contains("has no lead's role"));
        assert!(named("agent:h/s/nobody", "p").contains("knows no agent"));
        assert!(named(LEAD, "q").contains("a project `q`"));
    }

    #[test]
    fn only_the_project_lead_checks_the_proposed_version_once() {
        const TOP: &str = "agent:h/s/top";
        let mut s = fleet();
        let proposed = json!({"goal": "goal:b", "project": "p", "text": "t", "proposed": true});
        says(&mut s, ROOT, known("goal.created", proposed));
        let none = why(checked(&s, &agent(LEAD), "goal:b", 1, None));
        assert!(none.contains("nobody is named"), "{none}");
        let named = json!({"project": "p", "lead": TOP});
        says(&mut s, ROOT, known("lead.project", named));

        let other = why(checked(&s, &agent(ROOT), "goal:b", 1, None));
        assert_eq!(other, format!("only {TOP} checks goal:b"));
        let open = why(checked(&s, &agent(TOP), "goal:a", 1, None));
        assert!(open.contains("not proposed"), "{open}");
        let old = why(checked(&s, &agent(TOP), "goal:b", 2, None));
        assert!(old.contains("is at version 1"), "{old}");

        let body = checked(&s, &agent(TOP), "goal:b", 1, Some(" seen ")).unwrap();
        says(&mut s, TOP, Known::GoalChecked(body));
        let kept = s.goals["goal:b"].versions.last().unwrap();
        assert_eq!(
            kept.checked.as_ref().unwrap().words.as_deref(),
            Some("seen")
        );
        let again = why(checked(&s, &agent(TOP), "goal:b", 1, None));
        assert!(again.contains("checked already"), "{again}");
    }

    #[test]
    fn an_answer_records_a_leads_row_and_no_other() {
        let by = |rule, why| by_row([rule, None], [None, why]);
        let taken = by(Some(" Cleanup "), Some(" ours "));
        assert_eq!(
            taken.unwrap(),
            (Some("cleanup".into()), Some("ours".into()))
        );
        for row in decide::rows().iter().flat_map(|r| r.leads_rules) {
            by(Some(row), Some("y")).unwrap();
        }
        let persons = why(by(Some("money"), Some("y")));
        assert!(persons.contains("starting agents"), "{persons}");
        for half in [
            by(Some("cleanup"), None),
            by(None, Some("y")),
            by(Some("cleanup"), Some(" ")),
        ] {
            assert!(why(half).contains("go together"));
        }
        let twice = by_row([Some("cleanup"); 2], [Some("y"), None]);
        assert_eq!(why(twice), "--rule is given twice");
    }

    #[test]
    fn priority_keeps_its_help_beside_the_new_commands() {
        let cli = <crate::cli::Cli as clap::CommandFactory>::command();
        let about = |name| {
            cli.find_subcommand(name)
                .unwrap()
                .get_about()
                .unwrap()
                .to_string()
        };
        assert!(about("priority").starts_with("The one order the queues go by"));
        assert!(!about("proposal").contains("queues"));
    }

    #[test]
    fn with_the_switch_off_a_given_rule_is_refused_only_where_it_is_new() {
        assert_eq!(answered_by([None; 2], [None; 2]).unwrap(), (None, None));
        // `ask`'s own flags before `answer`: left unread, as they were.
        let asks_own = answered_by([Some("cleanup"), None], [Some("y"), None]);
        assert_eq!(asks_own.unwrap(), (None, None));
        for flags in [[None, Some("cleanup")], [Some("x"), Some("cleanup")]] {
            let refused = why(answered_by(flags, [None; 2]));
            assert_eq!(
                refused,
                "this release does not write the rule of an answer yet"
            );
        }
        for line in [
            "agent-fleet ask --rule cleanup answer a yes --why y",
            "agent-fleet ask answer a yes --rule cleanup --why y",
        ] {
            crate::cli::Cli::try_parse_from(line.split(' ')).unwrap();
        }
    }

    #[test]
    fn the_fold_keeps_the_row_and_reason_of_an_agents_answer() {
        let mut s = fleet();
        let ask = json!({"question": "q?", "options": [], "addressee": LEAD});
        let e = Envelope::new(agent(WORKER), "p", known("ask.raised", ask)).into_event();
        s.apply(&e);
        let answer = json!({"answer": "yes", "approve": false, "msg": "m", "rule": "cleanup", "why": "ours"});
        let answered = Envelope::new(agent(LEAD), "p", known("ask.answered", answer)).re(&e.id);
        s.apply(&answered.into_event());
        let crate::state::AskState::Answered(a) = &s.asks[&e.id] else {
            panic!("not answered");
        };
        assert_eq!(
            (a.rule.as_deref(), a.why.as_deref()),
            (Some("cleanup"), Some("ours"))
        );
    }

    fn link(url: &str, removed: bool) -> NewLink {
        NewLink::of(url, None, false, removed)
    }

    #[test]
    fn any_agent_links_a_goal_and_the_command_refuses_what_the_fold_leaves() {
        let mut s = fleet();
        let add = |s: &mut State, url: &str, removed| {
            let body = goal_linked(s, &agent(WORKER), "goal:a", link(url, removed))?;
            says(s, WORKER, Known::GoalLinked(body));
            Ok::<_, anyhow::Error>(s.goals["goal:a"].links.len())
        };
        assert_eq!(add(&mut s, "https://a.example/0", false).unwrap(), 1);
        assert_eq!(add(&mut s, "https://a.example/0", true).unwrap(), 0);
        assert!(why(add(&mut s, "https://a.example/0", true)).contains("has no link"));
        assert!(why(add(&mut s, "a.example", false)).contains("http:// or https://"));
        for n in 0..MAX_LINKS {
            add(&mut s, &format!("https://a.example/{n}"), false).unwrap();
        }
        assert!(why(add(&mut s, "https://a.example/more", false)).contains("links already"));
        // One it holds takes a new title and role.
        assert_eq!(
            add(&mut s, "https://a.example/0", false).unwrap(),
            MAX_LINKS
        );
        let none = goal_linked(
            &s,
            &agent(WORKER),
            "goal:x",
            link("https://a.example", false),
        );
        assert_eq!(none.unwrap_err().to_string(), "no goal:x");
    }

    #[test]
    fn any_agent_links_a_task_there_is() {
        let mut s = fleet();
        let made = Envelope::new(
            agent(LEAD),
            "p",
            known("task.created", json!({"title": "t"})),
        );
        s.apply(&made.task("task:p/1").into_event());
        let url = "https://a.example";
        let (id, body) = task_linked(&s, &agent(WORKER), "task:p/1", link(url, false)).unwrap();
        let written = Envelope::new(agent(WORKER), "p", Known::TaskLinked(body));
        s.apply(&written.task(id).into_event());
        assert_eq!(s.tasks["task:p/1"].links[0].url, url);
        let none = task_linked(&s, &agent(WORKER), "task:p/2", link(url, false));
        assert_eq!(why(none.map(|(id, _)| id)), "no task:p/2");
    }

    #[test]
    fn only_the_coordinator_orders_the_projects_there_are() {
        let mut s = fleet();
        let repos = ["owner/shop".to_string()];
        let body = project_placed(&s, &agent(ROOT), "shop", Some("p"), &repos).unwrap();
        says(&mut s, ROOT, Known::ProjectOrdered(body));
        let order: Vec<&str> = s.project_order.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(order, ["shop", "p"]);

        let lead = why(project_placed(&s, &agent(LEAD), "p", None, &repos));
        assert_eq!(lead, "only the coordinator sets the order of projects");
        let slip = why(project_placed(&s, &agent(ROOT), "shpo", None, &repos));
        assert!(slip.contains("a project `shpo`"), "{slip}");
        let itself = why(project_placed(&s, &agent(ROOT), "p", Some("p"), &repos));
        assert!(itself.contains("cannot stand before"), "{itself}");
        s.project_order[0].person = true;
        let held = why(project_placed(&s, &agent(ROOT), "shop", None, &repos));
        assert!(held.contains("the person placed it"), "{held}");
        let e = Envelope::new(
            agent(ROOT),
            "p",
            known("project.ordered", json!({"project": "shop"})),
        );
        let e = e.into_event();
        let asked = |on| {
            let d = crate::event::ProjectOrdered {
                project: "shop".into(),
                before: None,
            };
            s.refuses_project_order(on, &e.actor, &d)
        };
        assert_eq!(asked(true), Some(held));
        // Switch off: the hub takes it, as it did, and the fold leaves the order.
        assert_eq!(asked(false), None);
        assert_eq!(s.refuses_order(&e), None);
    }

    fn work(name: &str, text: &str) -> ProposalMade {
        ProposalMade {
            proposal: name.into(),
            project: "p".into(),
            text: text.into(),
            gain: None,
            cost: None,
        }
    }

    #[test]
    fn any_agent_proposes_under_a_name_of_its_own() {
        let mut s = fleet();
        let body = proposed(&s, &agent(WORKER), work("faster", "cache it")).unwrap();
        says(&mut s, WORKER, Known::ProposalMade(body));
        assert_eq!(s.proposals["faster"].by, WORKER);
        let again = why(proposed(&s, &agent(LEAD), work("faster", "other")));
        assert_eq!(again, "there is a proposal faster already");
        assert!(why(proposed(&s, &agent(LEAD), work("x", " "))).contains("name and words"));
    }

    #[test]
    fn a_lead_or_the_coordinator_decides_a_proposal_along_its_table() {
        let mut s = fleet();
        for name in ["a", "b"] {
            let body = proposed(&s, &agent(WORKER), work(name, "t")).unwrap();
            says(&mut s, WORKER, Known::ProposalMade(body));
        }
        let worker = why(accepted(&s, &agent(WORKER), "a", None, None));
        assert_eq!(worker, "a lead or the coordinator decides a proposal");
        let early = why(ended(&s, &agent(LEAD), "a", "done"));
        assert!(early.contains("not accepted yet"), "{early}");
        let lost = why(accepted(&s, &agent(LEAD), "a", Some("goal:x".into()), None));
        assert_eq!(lost, "no goal:x");

        let goal = Some("goal:a".into());
        let (_, body) = accepted(&s, &agent(LEAD), "a", goal, None).unwrap();
        says(&mut s, LEAD, Known::ProposalAccepted(body));
        let late = why(declined(&s, &agent(LEAD), "a", None));
        assert!(late.contains("accepted already"), "{late}");
        let (_, body) = ended(&s, &agent(ROOT), "a", "shipped").unwrap();
        says(&mut s, ROOT, Known::ProposalEnded(body));
        assert!(matches!(
            s.proposals["a"].state,
            WorkProposalState::Ended { .. }
        ));

        // Neither goal nor task: the fold takes it.
        let (_, body) = accepted(&s, &agent(LEAD), "b", None, None).unwrap();
        says(&mut s, LEAD, Known::ProposalAccepted(body));
        assert!(matches!(
            s.proposals["b"].state,
            WorkProposalState::Accepted { .. }
        ));
    }

    #[test]
    fn the_list_shows_what_still_waits_and_all_shows_the_rest() {
        let mut s = fleet();
        for name in ["a", "b"] {
            let body = ProposalMade {
                gain: Some("speed".into()),
                ..work(name, "first\nsecond\u{202e}")
            };
            let body = proposed(&s, &agent(WORKER), body).unwrap();
            says(&mut s, WORKER, Known::ProposalMade(body));
        }
        let (_, body) = declined(&s, &agent(LEAD), "b", Some("no")).unwrap();
        says(&mut s, LEAD, Known::ProposalDeclined(body));
        let names =
            |found: Vec<Listed>| found.iter().map(|l| l.name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(listed(&s, None, false)), ["a"]);
        assert_eq!(names(listed(&s, Some("p"), true)), ["a", "b"]);
        assert!(listed(&s, Some("q"), true).is_empty());
        let (_, body) = accepted(&s, &agent(LEAD), "a", Some("goal:a".into()), None).unwrap();
        says(&mut s, LEAD, Known::ProposalAccepted(body));

        let found = listed(&s, None, false);
        let text = rendered(&found);
        assert_eq!(
            text,
            format!(
                "a  [p]  accepted as goal:a  by {WORKER}\n    first\n      second⟨U+202E⟩\n    gain: speed\n"
            )
        );
        let json = serde_json::to_value(&found).unwrap();
        assert_eq!(json[0]["name"], "a");
        assert_eq!(json[0]["state"]["state"], "accepted");
        assert_eq!(rendered(&[]), "no proposals\n");
    }
}
