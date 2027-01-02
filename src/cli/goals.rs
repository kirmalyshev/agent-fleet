//! `agent-fleet goal` and `goals`, `--goal` on `task add`, `spawn` and a `GO` (#2130), and taking a
//! task off its goal (#2501).
//!
//! The fold drops a goal event its writer may not write, in silence. So each is folded on the
//! hub's state first, and written only if it changes what it is about.

mod interview;

use std::collections::BTreeSet;

use crate::cli::writes;
use crate::event::{
    GoalChangeRefused, GoalPaused, GoalResumed, GoalRoundAnswered, GoalRoundAsked, GoalStage,
    GoalSummedUp, GoalWorkflow, MAX_REACHED, Question, RoundAnswer, WorkflowMode, over_goal_limit,
};
use crate::state::{Answers, Asked, Course, Goal, GoalPhase, Step};
use crate::*;

/// The goal, question and answer of `goal decide`.
fn note(words: &[String], whole_project: bool) -> Result<(Option<String>, Option<String>, String)> {
    let (goal, rest) = match (whole_project, words) {
        (true, rest) => (None, rest),
        (false, [goal, rest @ ..]) => (Some(goal_id(goal)), rest),
        (false, []) => (None, words),
    };
    match rest {
        [answer] => Ok((goal, None, answer.clone())),
        [question, answer] => Ok((goal, Some(question.clone()), answer.clone())),
        _ => bail!(
            "goal decide <goal> [\"<question>\"] \"<answer>\", or with --whole-project no goal"
        ),
    }
}

async fn decide(
    ctx: &Ctx,
    (goal, question, answer): (Option<String>, Option<String>, String),
    said: &str,
    (changes, corrects): (Option<String>, Option<String>),
    (new_project, from_now_on): (bool, bool),
) -> Result<()> {
    let me = ctx.me().await?;
    let client = ctx.client()?;
    let state = client.state().await.map_err(|err| {
        anyhow::anyhow!("hub unreachable ({err}); a note is refused, not spooled")
    })?;
    // A goal's note is of the goal's project.
    let project = match &goal {
        None => writers_project(ctx, &state, &me.id, new_project).await?,
        Some(id) => {
            let held = state.goals.get(id);
            held.with_context(|| format!("no goal {id}"))?
                .project
                .clone()
        }
    };
    // A note of no goal went to a project the writer may not have typed: a refusal says which.
    let whole = goal.is_none().then(|| {
        let from = taken_from(&state, &me.id, &project, ctx.cli.project_given);
        format!("not written down for the project `{project}` (from {from})")
    });
    let body = DecisionNoted {
        words: crate::cli::chat::words_or_stdin(answer)?,
        question,
        goal,
        said: said.into(),
        corrects,
        changes,
        standing: Some(from_now_on),
        quoted: None,
    };
    let e = Envelope::new(me, &project, Known::DecisionNoted(body));
    let written = client.write_exclusive_id(&e).await;
    let written = match whole {
        Some(whole) => written.context(whole),
        None => written,
    };
    match written? {
        (true, id) => println!("written down already: {id}"),
        // Also a note said again to add the flag: the hub wrote it as a correction.
        (false, id) if from_now_on => println!("decision.noted {id}: it now holds from now on"),
        (false, id) => println!("decision.noted {id}"),
    }
    Ok(())
}

/// `x` or `goal:x`.
pub(crate) fn goal_id(name: &str) -> String {
    match name.strip_prefix("goal:") {
        Some(_) => name.into(),
        None => format!("goal:{name}"),
    }
}

/// Where a goal stands, for a refusal and for `goals`.
fn stands(g: &Goal) -> String {
    let phase = match g.phase() {
        GoalPhase::Proposed => "proposed",
        GoalPhase::Open => "open",
        GoalPhase::Closing(_) => "asks to be closed",
        GoalPhase::Reached { .. } => "reached",
        GoalPhase::Dropped { .. } => "dropped",
    };
    let lead = g.answers().lead().unwrap_or("none");
    let asked = match g.asked() {
        Asked::None => "",
        _ => ", a change waits for the person",
    };
    format!("version {}, {phase}, lead {lead}{asked}", g.words.version)
}

/// Refuses a goal no task can hang on, before anything else is written.
pub(crate) fn open_goal<'a>(state: &'a State, goal: &str) -> Result<&'a Goal> {
    match state.goals.get(goal) {
        Some(g) if !g.phase().ended() => Ok(g),
        Some(g) => bail!("{goal} is closed ({})", stands(g)),
        None => bail!("no {goal} (`agent-fleet goals` lists them)"),
    }
}

/// The goal new work of `me` is for, unnamed: the one of its own open tasks, else the one it
/// leads. Never a proposed one, and no guess between two: that is said.
pub(crate) fn inherited(state: &State, me: &str) -> Option<String> {
    let taken_up = |id: &str| {
        let g = state.goals.get(id);
        g.is_some_and(|g| matches!(g.phase(), GoalPhase::Open | GoalPhase::Closing(_)))
    };
    let mut goals: BTreeSet<&str> = (state.tasks.values())
        .filter(|t| t.owner() == Some(me) && !t.state().is_terminal())
        .filter_map(|t| t.goal.as_ref())
        .map(|g| g.goal.as_str())
        .filter(|g| taken_up(g))
        .collect();
    if goals.is_empty() {
        goals = (state.goals.iter())
            .filter(|(id, g)| g.answers().lead() == Some(me) && taken_up(id))
            .map(|(id, _)| id.as_str())
            .collect();
    }
    if goals.len() > 1 {
        let goals = Vec::from_iter(goals).join(", ");
        eprintln!("agent-fleet: no goal set, you have several ({goals}): name it with --goal");
        return None;
    }
    goals.pop_first().map(str::to_string)
}

/// What a brief starts with where the work has a goal.
pub(crate) fn brief_head(state: &State, goal: &str, lead: bool) -> Result<String> {
    let g = open_goal(state, goal)?;
    let v = g.words.version;
    let mut head = format!("Your goal, {goal} (version {v}): {}\n", g.words.text);
    if let Some(known) = &g.words.known {
        head += &format!("How we will know it: {known}\n");
    }
    if *g.phase() == GoalPhase::Proposed {
        head += "Proposed: the person has not accepted it. Confirm nothing and change nothing \
                 for it.\n";
    } else if lead {
        head += &format!(
            "Confirm the words you work to (`agent-fleet goal confirm {goal} {v}`) and write \
             `agent-fleet goal said {goal} \"...\"` when its state changes, not at each turn. When it is \
             reached, ask with `agent-fleet goal close`; what waits on someone is `goal wait`.\n\
             What the person says in a chat about it, write down in their words: `agent-fleet goal \
             decide {goal} \"...\"`. A note is no approval.\n"
        );
    }
    Ok(head + "\n")
}

fn listed(state: &State, mine: Option<&str>) -> String {
    let mut out = String::new();
    for (id, g) in &state.goals {
        if g.phase().ended() || mine.is_some_and(|me| g.answers().lead() != Some(me)) {
            continue;
        }
        let (stands, text) = (stands(g), &g.words.text);
        out += &format!("{id} in {} ({stands})\n  {text}\n", g.project);
        if let Some(known) = &g.words.known {
            out += &format!("  known when: {known}\n");
        }
        if let Some(said) = &g.said {
            out += &format!("  lead said: {}\n", said.text);
        }
        let c = state.goal_counts(id);
        out += &format!(
            "  tasks: {} done, {} in work, {} blocked, {} not started\n",
            c.done, c.in_work, c.blocked, c.not_started
        );
        for (wait, w) in &g.waits {
            out += &format!("  waits on {}: {} ({wait})\n", w.on, w.what);
        }
    }
    out
}

pub(crate) async fn goals(ctx: &Ctx) -> Result<()> {
    let Cmd::Goals { mine } = &ctx.cli.cmd else {
        unreachable!()
    };
    let me = if *mine { Some(ctx.me().await?) } else { None };
    let state = ctx.state().await?;
    print!("{}", listed(&state, me.as_ref().map(|a| a.id.as_str())));
    Ok(())
}

/// Whether `agent`, the goal's lead, has confirmed `version`, the newest one.
fn confirmed_by(state: &State, goal: &str, agent: &str, version: u32) -> bool {
    state.goals.get(goal).is_some_and(|g| {
        let theirs = Answers::Confirmed {
            lead: agent.into(),
            version,
        };
        g.words.version == version && *g.answers() == theirs
    })
}

/// The proposal to close that `goal return` of `me` answers.
fn returns(state: &State, goal: &str, me: &Actor) -> Result<String> {
    let g = open_goal(state, goal)?;
    let agent = me.kind == ActorKind::Agent;
    match (g.phase(), g.asked()) {
        (GoalPhase::Closing(c), _) if agent && c.by != me.id => bail!(
            "the close of {goal} is {}'s proposal: only they take it back, or the person answers \
             it on the board",
            c.by
        ),
        (GoalPhase::Closing(c), _) => Ok(c.id.clone()),
        (_, Asked::Waiting(p)) => bail!(
            "new words of {goal} wait, written by {}, not by you: only they take them back, or \
             the person answers them",
            p.by
        ),
        _ => bail!("{goal} does not ask to be closed"),
    }
}

/// The lead to tell of a goal, if that is not the writer.
fn lead_to_tell<'a>(g: &'a crate::state::Goal, me: &str) -> Option<&'a str> {
    g.answers().lead().filter(|lead| *lead != me)
}

/// The project of a new goal where `--project` was not typed: of `me`'s own open work, else
/// `folder`, the repository one stands in. The coordinator writes a goal for a lead, so its own
/// work says nothing, and the folder only where that repository is connected.
fn new_project(state: &State, me: &str, folder: Option<&str>, connected: bool) -> Result<String> {
    if state.is_root(me) {
        return match folder {
            Some(folder) if connected => Ok(folder.into()),
            _ => bail!(
                "which project? What a coordinator writes is for a lead's project: name it with --project, or \
                 stand in the folder of a connected repository"
            ),
        };
    }
    let mine = open_work(state, me);
    match (mine.len(), folder) {
        (1, _) => Ok(mine.into_iter().collect()),
        (0, Some(folder)) => Ok(folder.into()),
        (0, None) => bail!(
            "which project? You have no open work and this folder is no repository with an \
             origin: name it with --project"
        ),
        _ => bail!(
            "which project? Your open work is in several ({}): name it with --project",
            Vec::from_iter(mine).join(", ")
        ),
    }
}

/// The projects of `me`'s open tasks.
fn open_work<'a>(state: &'a State, me: &str) -> BTreeSet<&'a str> {
    (state.tasks.iter())
        .filter(|(_, t)| t.owner() == Some(me) && !t.state().is_terminal())
        .filter_map(|(id, _)| Some(id.strip_prefix("task:")?.split_once('/')?.0))
        .filter(|p| *p != "default")
        .collect()
}

/// Where [`writers_project`] took `project` from, to say with a refusal of it.
fn taken_from(state: &State, me: &str, project: &str, typed: bool) -> &'static str {
    let work = open_work(state, me);
    if typed {
        "--project"
    } else if !state.is_root(me) && work.len() == 1 && work.contains(project) {
        "your open work"
    } else {
        "this folder"
    }
}

/// The projects the fleet knows: of a connected repository, of a task, of a goal.
pub(super) fn projects<'a>(state: &'a State, repos: &'a [String]) -> BTreeSet<&'a str> {
    let of_tasks =
        (state.tasks.keys()).filter_map(|id| Some(id.strip_prefix("task:")?.split_once('/')?.0));
    (repos.iter().map(|slug| crate::state::task_project(slug)))
        .chain(of_tasks)
        .chain(state.goals.values().map(|g| g.project.as_str()))
        .collect()
}

/// A typed project that nothing has is most likely a typing slip, and a goal there would stand
/// in a section of its own on the page: refused, with the names that are nearest.
fn known_project(known: &BTreeSet<&str>, project: &str) -> Result<()> {
    if known.contains(project) {
        return Ok(());
    }
    let mut near: Vec<&str> = known.iter().copied().collect();
    near.sort_by_key(|name| (apart(name, project), *name));
    near.truncate(3);
    let near = match near.is_empty() {
        true => String::new(),
        false => format!(" The nearest are: {}.", near.join(", ")),
    };
    bail!(
        "no connected repository, task or goal is in a project `{project}`.{near} For a new \
         project, add --new-project"
    )
}

/// How many letters to add, drop, change or swap with the next to make `a` into `b`.
fn apart(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            d[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let change = d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
                let one = change.min(d[i - 1][j] + 1).min(d[i][j - 1] + 1);
                match i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    true => one.min(d[i - 2][j - 2] + 1),
                    false => one,
                }
            };
        }
    }
    d[a.len()][b.len()]
}

/// The slugs of the repositories connected on this machine.
pub(super) fn connected_repos(ctx: &Ctx) -> Result<Vec<String>> {
    Ok(match crate::fleet_config::machine_dir(&ctx.cli.instance) {
        Some(dir) => crate::fleet_config::registered(&dir)?.into_keys().collect(),
        None => Vec::new(),
    })
}

/// The project of something new that `me` writes: the typed `--project`, else what
/// [`new_project`] makes of the open work and of this folder, or its refusal. A typed project
/// nothing has yet is refused unless `insist` (`--new-project`).
pub(crate) async fn writers_project(
    ctx: &Ctx,
    state: &State,
    me: &str,
    insist: bool,
) -> Result<String> {
    let repos = connected_repos(ctx)?;
    if ctx.cli.project_given {
        if !insist {
            known_project(&projects(state, &repos), &ctx.cli.project)?;
        }
        return Ok(ctx.cli.project.clone());
    }
    let cwd = std::env::current_dir()?;
    let slug = scan::repo_of(&cwd.to_string_lossy())
        .await
        .and_then(|top| crate::fleet_config::slug_of(std::path::Path::new(&top)));
    let connected = slug.as_ref().is_some_and(|slug| repos.contains(slug));
    let folder = slug.as_deref().map(crate::state::task_project);
    new_project(state, me, folder, connected)
}

/// Why a text of `k` is too long for the hub and the fold, with its length and the limit.
pub(super) fn too_long(k: &Known) -> Option<String> {
    let (field, max) = over_goal_limit(k)?;
    let chars = |v: &serde_json::Value| v.as_str().map_or(0, |s| s.chars().count());
    let data = serde_json::to_value(k).ok()?;
    let what = match &data["data"][field] {
        serde_json::Value::Array(lines) => match lines.iter().map(chars).find(|n| *n > max) {
            // Over its number of lines, not over the length of one.
            _ if max == MAX_REACHED && lines.len() > max => {
                let n = lines.len();
                return Some(format!("{n} `{field}` lines, the limit is {max}"));
            }
            n => format!("a `{field}` line is {} characters", n.unwrap_or_default()),
        },
        text => format!("`{field}` is {} characters", chars(text)),
    };
    Some(format!("{what}, the limit is {max}: shorten it"))
}

/// The event if the fold takes it, else why not.
fn taken(state: &State, e: &Envelope<Known>, goal: &str) -> Result<()> {
    let mut after = state.clone();
    after.apply(&e.clone().into_event());
    if state.goals.get(goal) != after.goals.get(goal) {
        return Ok(());
    }
    match state.goals.get(goal) {
        None => bail!(
            "{goal} was not created: a lead, the coordinator or the person writes a goal, and \
             only the coordinator a proposed one"
        ),
        Some(g) => bail!(
            "not taken: {goal} is at {}. Read it again (`agent-fleet goals`); this may be for \
             its lead or a lead above it",
            stands(g)
        ),
    }
}

/// The goal, the event and its `re` that a command of a goal's stages (#3035) writes; `None`:
/// another command.
fn stage_command(state: &State, cmd: &GoalCmd) -> Result<Option<(String, Known, Option<String>)>> {
    let open = |goal: &str| {
        let goal = goal_id(goal);
        let course = open_goal(state, &goal)?.course().clone();
        Ok::<_, anyhow::Error>((goal, course))
    };
    Ok(Some(match cmd {
        GoalCmd::Ask { goal, file } => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Asked {
                round: u32,
                questions: Vec<Question>,
            }
            let text = std::fs::read_to_string(file)
                .with_context(|| format!("cannot read {}", file.display()))?;
            let asked: Asked = serde_json::from_str(&text)
                .with_context(|| format!("{} is no round of questions", file.display()))?;
            let goal = goal_id(goal);
            let body = Known::GoalRoundAsked(GoalRoundAsked {
                goal: goal.clone(),
                round: asked.round,
                questions: asked.questions,
            });
            (goal, body, None)
        }
        GoalCmd::Answered {
            goal,
            q,
            words,
            picked,
            recommended,
        } => {
            let (goal, course) = open(goal)?;
            let round = match course {
                Course::Active {
                    at: Step::Interview { round: Some(r) },
                } => r.id,
                _ => bail!("{goal} has no round that waits for an answer"),
            };
            let body = Known::GoalRoundAnswered(GoalRoundAnswered {
                goal: goal.clone(),
                answers: vec![RoundAnswer {
                    q: *q,
                    picked: picked.clone(),
                    words: words.clone(),
                    as_recommended: *recommended,
                }],
                rest_as_recommended: false,
                not_yet: None,
                via: "pane".into(),
            });
            (goal, body, Some(round))
        }
        GoalCmd::Summary {
            goal,
            means,
            reached_when,
            form,
            not_wanted,
            risks,
        } => {
            let goal = goal_id(goal);
            let body = Known::GoalSummedUp(GoalSummedUp {
                goal: goal.clone(),
                means: means.clone(),
                reached_when: reached_when.clone(),
                form: form.clone(),
                not_wanted: not_wanted.clone(),
                risks: risks.clone(),
            });
            (goal, body, None)
        }
        GoalCmd::Stage { goal, stage, why } => {
            let goal = goal_id(goal);
            let stage =
                serde_json::from_value(serde_json::Value::String(stage.clone())).map_err(|_| {
                    anyhow::anyhow!("a stage is design, architecture, breakdown or work")
                })?;
            let body = Known::GoalStage(GoalStage {
                goal: goal.clone(),
                stage,
                why: why.clone(),
            });
            (goal, body, None)
        }
        GoalCmd::Pause {
            goal,
            why,
            ends,
            until,
        } => {
            let goal = goal_id(goal);
            let body = Known::GoalPaused(GoalPaused {
                goal: goal.clone(),
                why: why.clone(),
                ends: ends.clone(),
                until: *until,
            });
            (goal, body, None)
        }
        GoalCmd::Resume { goal } => {
            let goal = goal_id(goal);
            (
                goal.clone(),
                Known::GoalResumed(GoalResumed { said: None, goal }),
                None,
            )
        }
        GoalCmd::Skip { goal, said } => {
            let goal = goal_id(goal);
            let body = Known::GoalWorkflow(GoalWorkflow {
                goal: goal.clone(),
                mode: WorkflowMode::None,
                words: Some(said.clone()),
            });
            (goal, body, None)
        }
        _ => return Ok(None),
    }))
}

/// Sends one event of a goal's stages, or says why the table or a limit refuses it.
async fn send_stage(client: &Client, state: &State, e: Envelope<Known>, goal: &str) -> Result<()> {
    if let Some(why) = too_long(&e.body) {
        bail!("{why}");
    }
    if let Some(Err(why)) = state.refuses_course(&e.clone().into_event()) {
        bail!(why);
    }
    let ty = e.body.type_name();
    client.write_exclusive(&e).await?;
    println!("{ty} {goal}");
    Ok(())
}

/// The goal `task` can be taken off by `me`; `None`: it hangs on none. The hub takes a
/// `task.goal` of anyone and the fold drops it unsaid, so who may is asked here.
pub(crate) fn hung(state: &State, me: &Actor, task: &str) -> Result<Option<String>> {
    let Some(t) = state.tasks.get(task) else {
        bail!("no {task}");
    };
    let Some(goal) = t.goal.as_ref().map(|g| g.goal.clone()) else {
        return Ok(None);
    };
    if !state.may_set_goal(me, t) {
        bail!(
            "{task} hangs on {goal}: only its owner, who made it, a lead above either, the \
             coordinator or the person takes it off"
        );
    }
    Ok(Some(goal))
}

/// Takes `task` off the goal it hangs on; the goal it was, if any.
pub(crate) async fn take_off(ctx: &Ctx, me: &Actor, task: &str) -> Result<Option<String>> {
    let client = ctx.client()?;
    let goal = hung(&client.state().await?, me, task)?;
    if goal.is_some() {
        let body = Known::TaskGoalSet(TaskGoalSet { goal: None });
        let e = Envelope::new(me.clone(), ctx.project_of(task), body).task(task);
        client.write_exclusive(&e).await?;
    }
    Ok(goal)
}

/// Hangs `task` on `goal`. `false`: it hung there already.
pub(crate) async fn hang(ctx: &Ctx, me: &Actor, task: &str, goal: &str) -> Result<bool> {
    let client = ctx.client()?;
    let state = client.state().await?;
    let stands = stands(open_goal(&state, goal)?);
    let on = |s: &State| {
        let g = s.tasks.get(task).and_then(|t| t.goal.as_ref());
        g.map(|g| g.goal.clone())
    };
    if on(&state).as_deref() == Some(goal) {
        return Ok(false);
    }
    let body = Known::TaskGoalSet(TaskGoalSet {
        goal: Some(goal.into()),
    });
    let e = Envelope::new(me.clone(), ctx.project_of(task), body).task(task);
    let mut after = state;
    after.apply(&e.clone().into_event());
    if on(&after).as_deref() != Some(goal) {
        bail!(
            "{task} was not put under {goal} ({stands}): its owner, who made it, a lead above \
             either or the coordinator does that"
        );
    }
    client.write_exclusive(&e).await?;
    println!("{task} is under {goal}");
    Ok(true)
}

/// Writes a `goal.ordered` or a `task.ordered`: sent or refused with the hub's words.
pub(crate) async fn order(ctx: &Ctx, e: Envelope<Known>) -> Result<()> {
    let ty = e.body.type_name();
    ctx.client()?.write_exclusive(&e).await?;
    println!("{ty}");
    Ok(())
}

/// What of a hub's schema says it checks the words it is sent: [`Goal`]'s end, and the quoted
/// words of an accepted change. Asked before the write, as `hand-in` does: an older hub takes
/// the event and checks nothing, and a newer fold would then apply it.
const ENDS: [&str; 3] = ["state", "Goal", "ended"];
const ANSWERS: [&str; 3] = ["event", "GoalChangeAccepted", "said"];

fn knows(schema: &serde_json::Value, [of, name, field]: [&str; 3]) -> Result<()> {
    if schema["schemas"][of]["$defs"][name]["properties"][field].is_null() {
        bail!("this hub is older than the command");
    }
    Ok(())
}

/// What the person just typed in this pane reaches the hub at the turn's end: sent first.
async fn keep_words(
    ctx: &Ctx,
    client: &crate::client::Client,
    state: &State,
    me: &Actor,
    project: &str,
) -> Result<()> {
    let kind = state.agents.get(&me.id).and_then(|a| a.kind.as_deref());
    if let Some(kind) = kind {
        crate::signal::keep_typed_now(&ctx.paths, project, &me.id, kind, client).await?;
    }
    Ok(())
}

/// The new words that wait on `goal` are not taken (#3306): with `said`, the person's quoted
/// refusal, which the hub checks; with none, their writer takes them back.
async fn refuse_words(
    ctx: &Ctx,
    me: Actor,
    state: &State,
    goal: &str,
    said: Option<&str>,
) -> Result<()> {
    let g = open_goal(state, goal)?;
    let Asked::Waiting(p) = g.asked() else {
        bail!("no new words of {goal} wait");
    };
    let said = said
        .map(|s| crate::cli::chat::words_or_stdin(s.to_string()))
        .transpose()?;
    if said.as_deref().is_some_and(|s| s.trim().is_empty()) {
        bail!("--said takes the person's words");
    }
    let client = ctx.client()?;
    knows(&client.schema().await?, ANSWERS).context("nothing written")?;
    if said.is_some() {
        keep_words(ctx, &client, state, &me, &g.project).await?;
    }
    let body = Known::GoalChangeRefused(GoalChangeRefused {
        goal: goal.into(),
        words: said,
    });
    let tells = lead_to_tell(g, &me.id).map(str::to_string);
    let mut e = Envelope::new(me, g.project.clone(), body);
    e.re = Some(p.id.clone());
    if let Some(why) = too_long(&e.body) {
        bail!("{why}");
    }
    client.write_exclusive(&e).await?;
    println!("goal.change_refused {goal}");
    if let Some(lead) = tells {
        println!("tell its lead: {lead}");
    }
    Ok(())
}

#[cfg(test)]
mod hub_age_tests {
    use super::*;
    use serde_json::json;

    /// A hub from before a command is asked for nothing: the schema of this program has what the
    /// command looks for, an older one lacks it.
    #[test]
    fn an_older_hub_is_told_apart_before_anything_is_written() {
        let now = crate::event::api_schema();
        let older = json!({"schemas": {"state": {"$defs": {"Goal": {"properties": {}}}}}});
        for asked in [ENDS, ANSWERS] {
            assert!(knows(&now, asked).is_ok(), "{asked:?}");
            let refused = knows(&older, asked).unwrap_err().to_string();
            assert_eq!(refused, "this hub is older than the command");
        }
    }
}

/// `goal end` (#3306): the coordinator ends a goal on the person's words, which the hub checks.
async fn end(
    ctx: &Ctx,
    me: Actor,
    state: &State,
    goal: &str,
    reached: bool,
    said: &str,
) -> Result<()> {
    let g = open_goal(state, goal)?;
    let said = crate::cli::chat::words_or_stdin(said.to_string())?;
    if said.trim().is_empty() {
        bail!("--said takes the person's words");
    }
    let client = ctx.client()?;
    knows(&client.schema().await?, ENDS).context("nothing ended")?;
    keep_words(ctx, &client, state, &me, &g.project).await?;
    let body = Known::GoalClosed(GoalClosed {
        goal: goal.into(),
        outcome: match reached {
            true => GoalOutcome::Reached,
            false => GoalOutcome::Dropped,
        },
        why: Some(said),
    });
    let mut e = Envelope::new(me, g.project.clone(), body);
    if let GoalPhase::Closing(c) = g.phase() {
        e.re = Some(c.id.clone());
    }
    if let Some(why) = too_long(&e.body) {
        bail!("{why}");
    }
    client.write_exclusive(&e).await?;
    println!("goal.closed {goal}");
    if let Some(lead) = g.answers().lead() {
        println!("tell its lead: {lead}");
    }
    Ok(())
}

pub(crate) async fn goal(ctx: &Ctx) -> Result<()> {
    let Cmd::Goal { cmd } = &ctx.cli.cmd else {
        unreachable!()
    };
    if let GoalCmd::Decide {
        words,
        whole_project,
        new_project,
        changes,
        corrects,
        re,
        from_now_on,
    } = cmd
    {
        let note = note(words, *whole_project)?;
        let said = re.as_deref().unwrap_or("chat");
        let of = (changes.clone(), corrects.clone());
        return decide(ctx, note, said, of, (*new_project, *from_now_on)).await;
    }
    if let GoalCmd::Link {
        goal,
        url,
        title,
        source,
        remove,
    } = cmd
    {
        let link = writes::NewLink::of(url, title.as_deref(), *source, *remove);
        return writes::goal_link(ctx, &goal_id(goal), link).await;
    }
    if let GoalCmd::Check {
        goal,
        version,
        seen,
    } = cmd
    {
        return writes::goal_check(ctx, &goal_id(goal), *version, seen.as_deref()).await;
    }
    if let GoalCmd::Before { goal, before } = cmd {
        let body = Known::GoalOrdered(GoalOrdered {
            said: None,
            goal: goal_id(goal),
            before: before.as_deref().map(goal_id),
        });
        let e = Envelope::new(ctx.me().await?, &ctx.cli.project, body);
        return order(ctx, e).await;
    }
    if let GoalCmd::Interview { goal } = cmd {
        let events = ctx.client()?.events_of(&interview::TYPES, None).await?;
        println!("{}", interview::read(&goal_id(goal), &events));
        return Ok(());
    }
    let me = ctx.me().await?;
    let client = ctx.client()?;
    let state = client.state().await.map_err(|err| {
        anyhow::anyhow!("hub unreachable ({err}); a goal is refused, not spooled")
    })?;
    if let GoalCmd::End {
        goal,
        reached,
        given_up: _,
        said,
    } = cmd
    {
        return end(ctx, me, &state, &goal_id(goal), *reached, said).await;
    }
    if let GoalCmd::Answer { goal, said, .. } = cmd {
        return refuse_words(ctx, me, &state, &goal_id(goal), Some(said)).await;
    }
    // `return` takes back new words too: a goal never waits on both.
    if let GoalCmd::Return { goal, why } = cmd {
        let goal = goal_id(goal);
        let g = open_goal(&state, &goal)?;
        if matches!(g.asked(), Asked::Waiting(p) if p.by == me.id) {
            if why.is_some() {
                bail!("new words are taken back with no why: leave it out");
            }
            return refuse_words(ctx, me, &state, &goal, None).await;
        }
    }
    if let Some(body) = stage_command(&state, cmd)? {
        // A resume only ends a hold: a release with the stages off takes it too, for a goal that
        // was paused before one went back to it.
        let resume = matches!(cmd, GoalCmd::Resume { .. });
        crate::writers::require_if(crate::writers::STAGES_ON || resume, "a goal's stages")?;
        let (goal, body, re) = body;
        let project = open_goal(&state, &goal)?.project.clone();
        // A skip quotes the person, whose line of this turn the hub may not have yet.
        if matches!(cmd, GoalCmd::Skip { .. }) {
            keep_words(ctx, &client, &state, &me, &project).await?;
        }
        let mut e = Envelope::new(me, project, body);
        e.re = re;
        send_stage(&client, &state, e, &goal).await?;
        return Ok(());
    }
    // Where two events say it, the first the fold takes is written.
    let mut or = None;
    // The project of a goal being added.
    let mut added = None;
    let (goal, body) = match cmd {
        GoalCmd::Decide { .. } => unreachable!("answered above"),
        GoalCmd::Interview { .. } => unreachable!("answered above"),
        GoalCmd::Ask { .. }
        | GoalCmd::Answered { .. }
        | GoalCmd::Summary { .. }
        | GoalCmd::Stage { .. }
        | GoalCmd::Pause { .. }
        | GoalCmd::Resume { .. }
        | GoalCmd::Skip { .. }
        | GoalCmd::End { .. }
        | GoalCmd::Answer { .. } => unreachable!("answered above"),
        GoalCmd::Add {
            name,
            text,
            known,
            proposed,
            new_project,
            re: _,
        } => {
            let goal = goal_id(name);
            if state.goals.contains_key(&goal) {
                bail!("there is a {goal} already");
            }
            let project = writers_project(ctx, &state, &me.id, *new_project).await?;
            added = Some(project.clone());
            let created = GoalCreated {
                goal: goal.clone(),
                project,
                text: text.clone(),
                known: known.clone(),
                proposed: *proposed,
            };
            (goal, Known::GoalCreated(created))
        }
        GoalCmd::Give { goal, agent } => {
            let goal = goal_id(goal);
            let given = GoalGiven {
                goal: goal.clone(),
                lead: ctx.resolve_agent(agent).await?,
            };
            let held = open_goal(&state, &goal)?;
            if held.answers().lead() == Some(given.lead.as_str()) {
                println!("{}", held.has_already(&goal, &given.lead));
                return Ok(());
            }
            (goal, Known::GoalGiven(given))
        }
        GoalCmd::Move {
            goal,
            project,
            new_project,
        } => {
            let goal = goal_id(goal);
            if open_goal(&state, &goal)?.project == *project {
                println!("{goal} is in {project} already");
                return Ok(());
            }
            if !new_project {
                known_project(&projects(&state, &connected_repos(ctx)?), project)?;
            }
            let moved = GoalMoved {
                goal: goal.clone(),
                project: project.clone(),
            };
            (goal, Known::GoalMoved(moved))
        }
        GoalCmd::Confirm { goal, version } => {
            let goal = goal_id(goal);
            // A lead's own new goal is confirmed as it is created: asking again is no error.
            if confirmed_by(&state, &goal, &me.id, *version) {
                println!("{goal} is confirmed already at version {version}");
                return Ok(());
            }
            let confirmed = GoalConfirmed {
                goal: goal.clone(),
                version: *version,
            };
            (goal, Known::GoalConfirmed(confirmed))
        }
        GoalCmd::Said { goal, text } => {
            let goal = goal_id(goal);
            let said = GoalSaid {
                goal: goal.clone(),
                text: text.clone(),
            };
            (goal, Known::GoalSaid(said))
        }
        GoalCmd::Change {
            goal,
            version,
            text,
            known,
            why,
        } => {
            let goal = goal_id(goal);
            or = Some(Known::GoalChangeProposed(GoalChangeProposed {
                goal: goal.clone(),
                on: *version,
                text: text.clone(),
                known: known.clone(),
                again: None,
                why: why.clone(),
            }));
            let changed = GoalChanged {
                goal: goal.clone(),
                on: *version,
                text: text.clone(),
                known: known.clone(),
                again: None,
                why: Some(why.clone()),
            };
            (goal, Known::GoalChanged(changed))
        }
        GoalCmd::Close {
            goal,
            version,
            reached,
            left,
        } => {
            let goal = goal_id(goal);
            let closing = GoalCloseProposed {
                goal: goal.clone(),
                version: *version,
                reached: reached.clone(),
                left: left.clone(),
            };
            (goal, Known::GoalCloseProposed(closing))
        }
        GoalCmd::Return { goal, why } => {
            let goal = goal_id(goal);
            let back = GoalReturned {
                goal: goal.clone(),
                words: why.clone(),
            };
            (goal, Known::GoalReturned(back))
        }
        GoalCmd::Wait { goal, what, on, pr } => {
            let goal = goal_id(goal);
            let wait = GoalWaitAdded {
                goal: goal.clone(),
                what: what.clone(),
                on: on.clone(),
                pr: pr.clone(),
                since: None,
            };
            (goal, Known::GoalWaitAdded(wait))
        }
        GoalCmd::Before { .. } | GoalCmd::Check { .. } | GoalCmd::Link { .. } => {
            unreachable!("written above")
        }
        GoalCmd::Waited { wait } => {
            let goal = (state.goals.iter())
                .find(|(_, g)| g.waits.contains_key(wait))
                .map(|(id, _)| id.clone())
                .with_context(|| format!("no open wait {wait} (`agent-fleet goals` lists them)"))?;
            (goal, Known::GoalWaitEnded(GoalWaitEnded {}))
        }
    };
    let project = (state.goals.get(&goal))
        .map(|g| g.project.clone())
        .or(added)
        .unwrap_or_else(|| ctx.cli.project.clone());
    let mut e = Envelope::new(me, project, body);
    match cmd {
        GoalCmd::Add { re, .. } => e.re = re.clone(),
        GoalCmd::Waited { wait } => e.re = Some(wait.clone()),
        GoalCmd::Return { .. } => e.re = Some(returns(&state, &goal, &e.actor)?),
        _ => {}
    }
    if let Some(why) = too_long(&e.body) {
        bail!("{why}");
    }
    if let Some(other) = or
        && taken(&state, &e, &goal).is_err()
    {
        e.body = other;
    }
    taken(&state, &e, &goal)?;
    let ty = e.body.type_name();
    client.write_exclusive(&e).await?;
    match &e.body {
        Known::GoalCreated(c) => println!("{ty} {goal} in {}", c.project),
        _ => println!("{ty} {goal}"),
    }
    // A lead does not watch the goals: it is told. Not of a proposed one, which nobody works to
    // before the person's yes.
    if let Known::GoalGiven(given) = &e.body
        && given.lead != e.actor.id
        && *open_goal(&state, &goal)?.phase() != GoalPhase::Proposed
    {
        let tell = MsgSent {
            to: given.lead.clone(),
            kind: "INFO".into(),
            reference: goal.clone(),
            text: brief_head(&state, &goal, true)?.trim_end().into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        };
        let tell = Envelope::new(e.actor.clone(), &e.project, Known::MsgSent(tell));
        ctx.write(tell).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{MAX_GOAL_NAME, MAX_GOAL_SAID, MAX_GOAL_WORDS, MAX_REACHED_LINE};

    fn says(state: &mut State, actor: &str, body: Known, task: Option<&str>) {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: actor.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.task = task.map(str::to_string);
        state.apply(&e.into_event());
    }

    fn leads(state: &mut State, lead: &str) {
        let role = Known::AgentRole(AgentRole {
            agent: lead.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        says(state, lead, role, None);
    }

    fn goal(state: &mut State, lead: &str, id: &str) {
        let created = Known::GoalCreated(GoalCreated {
            goal: id.into(),
            project: "p".into(),
            text: "t".into(),
            known: None,
            proposed: false,
        });
        says(state, lead, created, None);
    }

    #[test]
    fn a_refused_note_of_no_goal_says_where_its_project_came_from() {
        let mut s = State::default();
        let lead = "agent:h/s/lead";
        leads(&mut s, lead);
        assert_eq!(taken_from(&s, lead, "shop", false), "this folder");
        own(&mut s, lead, "task:web/1");
        assert_eq!(taken_from(&s, lead, "web", false), "your open work");
        assert_eq!(taken_from(&s, lead, "web", true), "--project");
    }

    #[test]
    fn ask_mark_with_no_flag_names_both() {
        let why = crate::cli::Cli::try_parse_from(["agent-fleet", "ask", "mark", "a"]);
        let why = why.err().unwrap().to_string();
        assert!(
            why.contains("--comment") && why.contains("--decision"),
            "{why}"
        );
    }

    #[test]
    fn decide_takes_the_flag_its_refusal_names() {
        let said = ["agent-fleet", "goal", "decide", "--whole-project", "yes"];
        let flags = ["--project", "shop", "--new-project"];
        crate::cli::Cli::try_parse_from(said.iter().chain(&flags)).unwrap();
    }

    #[test]
    fn a_project_nothing_has_is_refused_with_the_nearest_names() {
        let mut s = State::default();
        leads(&mut s, "agent:h/s/lead");
        goal(&mut s, "agent:h/s/lead", "goal:a");
        own(&mut s, "agent:h/s/lead", "task:web/1");
        let repos = vec!["owner/shop".to_string(), "owner/docs".to_string()];
        let known = projects(&s, &repos);
        // Of a connected repository, of a task, of a goal.
        for name in ["shop", "web", "p"] {
            known_project(&known, name).unwrap();
        }
        let why = known_project(&known, "shpo").unwrap_err().to_string();
        assert!(why.contains("a project `shpo`"), "{why}");
        assert!(why.contains("nearest are: shop,"), "{why}");
        assert!(why.ends_with("add --new-project"), "{why}");
        let first = known_project(&BTreeSet::new(), "shop").unwrap_err();
        assert!(!first.to_string().contains("nearest"), "{first}");
        assert_eq!(apart("shpo", "shop"), 1);
        assert_eq!(apart("", "web"), 3);
    }

    #[test]
    fn the_list_of_goals_names_each_ones_project() {
        let mut s = State::default();
        leads(&mut s, "agent:h/s/lead");
        goal(&mut s, "agent:h/s/lead", "goal:a");
        assert!(listed(&s, None).starts_with("goal:a in p (version 1, open,"));
    }

    #[test]
    fn new_work_is_for_the_goal_of_the_writers_task_else_the_one_it_leads() {
        let mut s = State::default();
        let lead = "agent:h/s/lead";
        let role = Known::AgentRole(AgentRole {
            agent: lead.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        says(&mut s, lead, role, None);
        assert_eq!(inherited(&s, lead), None);
        goal(&mut s, lead, "goal:a");
        assert_eq!(inherited(&s, lead).as_deref(), Some("goal:a"));
        // Two it leads: no guess.
        goal(&mut s, lead, "goal:b");
        assert_eq!(inherited(&s, lead), None);
        let new = Known::TaskCreated(TaskCreated {
            title: "t".into(),
            url: None,
        });
        says(&mut s, lead, new, Some("task:p/1"));
        let assigned = Known::TaskAssigned(TaskAssigned {
            agent: lead.into(),
            lead: None,
            expect: None,
        });
        says(&mut s, lead, assigned, Some("task:p/1"));
        let hung = Known::TaskGoalSet(TaskGoalSet {
            goal: Some("goal:b".into()),
        });
        says(&mut s, lead, hung, Some("task:p/1"));
        assert_eq!(inherited(&s, lead).as_deref(), Some("goal:b"));
        assert!(
            listed(&s, Some(lead)).contains("goal:a in p (version 1, open, lead agent:h/s/lead)")
        );
        let said = Known::GoalSaid(GoalSaid {
            goal: "goal:b".into(),
            text: "halfway".into(),
        });
        says(&mut s, lead, said, None);
        let all = listed(&s, Some(lead));
        assert!(all.contains("lead said: halfway"), "{all}");
        assert!(all.contains("1 in work"), "{all}");
        assert!(confirmed_by(&s, "goal:a", lead, 1));
        assert!(!confirmed_by(&s, "goal:a", "agent:h/s/other", 1));
        assert!(
            brief_head(&s, "goal:b", true)
                .unwrap()
                .contains("goal confirm goal:b 1")
        );
    }

    #[test]
    fn the_lead_that_asked_to_close_takes_it_back() {
        let mut s = State::default();
        let lead = "agent:h/s/lead";
        let role = Known::AgentRole(AgentRole {
            agent: lead.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        says(&mut s, lead, role, None);
        goal(&mut s, lead, "goal:a");
        let given = Known::GoalGiven(GoalGiven {
            goal: "goal:a".into(),
            lead: lead.into(),
        });
        says(&mut s, lead, given, None);
        let confirmed = Known::GoalConfirmed(GoalConfirmed {
            goal: "goal:a".into(),
            version: 1,
        });
        says(&mut s, lead, confirmed, None);
        let closing = Known::GoalCloseProposed(GoalCloseProposed {
            goal: "goal:a".into(),
            version: 1,
            reached: vec!["done".into()],
            left: None,
        });
        says(&mut s, lead, closing, None);
        let held = s.goals["goal:a"].has_already("goal:a", lead);
        assert!(held.contains("asks to close it"), "{held}");

        let back = Known::GoalReturned(GoalReturned {
            goal: "goal:a".into(),
            words: Some("tests are missing".into()),
        });
        let actor = Actor {
            kind: ActorKind::Agent,
            id: lead.into(),
        };
        let mut e = Envelope::new(actor, "p", back);
        // #3328: another agent, the coordinator too, is told whose proposal it is.
        let root = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/coordinator".into(),
        };
        let why = returns(&s, "goal:a", &root).unwrap_err().to_string();
        assert!(why.contains(&format!("is {lead}'s proposal")), "{why}");
        // A lead is not told to tell itself.
        assert_eq!(lead_to_tell(&s.goals["goal:a"], lead), None);
        assert_eq!(lead_to_tell(&s.goals["goal:a"], &root.id), Some(lead));
        e.re = Some(returns(&s, "goal:a", &e.actor).unwrap());
        taken(&s, &e, "goal:a").unwrap();
        let by_lead = e.actor.clone();
        s.apply(&e.into_event());
        assert_eq!(*s.goals["goal:a"].phase(), GoalPhase::Open);
        assert!(returns(&s, "goal:a", &by_lead).is_err());
        // Another's new words wait: that is what is said, not that nothing asks to be closed.
        // The person's yes makes the words theirs, so a change of them waits for one.
        let yes = Known::GoalAccepted(crate::event::GoalAccepted {
            said: None,
            goal: "goal:a".into(),
            version: 1,
        });
        let person = Actor {
            kind: ActorKind::Human,
            id: crate::event::BOARD_ACTOR.into(),
        };
        let yes = Envelope::new(person, "p", yes);
        s.apply(&yes.into_event());
        let words = Known::GoalChangeProposed(GoalChangeProposed {
            goal: "goal:a".into(),
            on: 1,
            text: Some("u".into()),
            known: None,
            again: None,
            why: "it moved".into(),
        });
        says(&mut s, lead, words, None);
        let why = returns(&s, "goal:a", &root).unwrap_err().to_string();
        assert!(why.contains(&format!("written by {lead}")), "{why}");
    }

    #[test]
    fn a_lead_changes_its_own_words_and_asks_for_the_persons() {
        let mut s = State::default();
        let lead = "agent:h/s/lead";
        let role = Known::AgentRole(AgentRole {
            agent: lead.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        says(&mut s, lead, role, None);
        goal(&mut s, lead, "goal:a");
        let actor = Actor {
            kind: ActorKind::Agent,
            id: lead.into(),
        };
        let changed = Known::GoalChanged(GoalChanged {
            goal: "goal:a".into(),
            on: 1,
            text: Some("u".into()),
            known: None,
            again: None,
            why: None,
        });
        assert!(taken(&s, &Envelope::new(actor, "p", changed), "goal:a").is_ok());
        for n in 0..21 {
            let wait = Known::GoalWaitAdded(GoalWaitAdded {
                goal: "goal:a".into(),
                what: "w".into(),
                on: "operator".into(),
                pr: None,
                since: None,
            });
            assert_eq!(s.refuses_goal(&wait).is_some(), n == 20);
            says(&mut s, lead, wait, None);
        }
    }

    #[test]
    fn a_new_goals_project_is_of_the_open_work_else_the_folder_and_never_default() {
        let mut s = State::default();
        let (lead, root) = ("agent:h/s/lead", "agent:h/s/coordinator");
        for (agent, level) in [(lead, Level::DomainLead), (root, Level::RootCoordinator)] {
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: None,
                domain: None,
            });
            says(&mut s, agent, role, None);
        }
        let new = |s: &State, me, folder, connected| {
            new_project(s, me, folder, connected).map_err(|e| e.to_string())
        };
        assert_eq!(new(&s, lead, Some("shop"), false), Ok("shop".into()));
        assert!(
            new(&s, lead, None, false)
                .unwrap_err()
                .contains("--project")
        );
        // The coordinator: only a connected repository's folder.
        assert_eq!(new(&s, root, Some("shop"), true), Ok("shop".into()));
        for (folder, connected) in [(Some("shop"), false), (None, false)] {
            let why = new(&s, root, folder, connected).unwrap_err();
            assert!(
                why.contains("--project") && why.contains("connected"),
                "{why}"
            );
        }
        for (task, says_it) in [("task:default/1", None), ("task:app/1", Some("app"))] {
            own(&mut s, lead, task);
            let want = says_it.unwrap_or("shop").to_string();
            assert_eq!(new(&s, lead, Some("shop"), false), Ok(want));
        }
        own(&mut s, lead, "task:web/1");
        let why = new(&s, lead, Some("shop"), false).unwrap_err();
        assert!(why.contains("app, web"), "{why}");
    }

    fn own(state: &mut State, lead: &str, task: &str) {
        let new = Known::TaskCreated(TaskCreated {
            title: "t".into(),
            url: None,
        });
        says(state, lead, new, Some(task));
        let assigned = Known::TaskAssigned(TaskAssigned {
            agent: lead.into(),
            lead: None,
            expect: None,
        });
        says(state, lead, assigned, Some(task));
    }

    #[test]
    fn only_a_typed_project_counts_as_given() {
        use clap::parser::ValueSource;
        let source = |words: &[&str]| {
            let all = ["agent-fleet", "goal", "add", "g", "t"].iter().chain(words);
            let matches = Cli::command().try_get_matches_from(all).unwrap();
            matches.value_source("project")
        };
        assert_eq!(source(&["--project", "p"]), Some(ValueSource::CommandLine));
        assert_ne!(source(&[]), Some(ValueSource::CommandLine));
    }

    #[test]
    fn a_goals_lead_moves_it_and_no_other_agent() {
        let mut s = State::default();
        let lead = "agent:h/s/lead";
        let role = Known::AgentRole(AgentRole {
            agent: lead.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        says(&mut s, lead, role, None);
        goal(&mut s, lead, "goal:a");
        let moved = |by: &str| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: by.into(),
            };
            let body = Known::GoalMoved(GoalMoved {
                goal: "goal:a".into(),
                project: "q".into(),
            });
            Envelope::new(actor, "p", body)
        };
        assert!(taken(&s, &moved("agent:h/s/worker"), "goal:a").is_err());
        taken(&s, &moved(lead), "goal:a").unwrap();
    }

    #[test]
    fn a_text_over_its_limit_is_named_with_both_numbers_and_the_help_states_the_limits() {
        let said = |n| {
            too_long(&Known::GoalSaid(GoalSaid {
                goal: "goal:a".into(),
                text: "é".repeat(n),
            }))
        };
        assert_eq!(said(MAX_GOAL_SAID), None);
        assert_eq!(
            said(MAX_GOAL_SAID + 1).unwrap(),
            "`text` is 301 characters, the limit is 300: shorten it"
        );
        let close = |reached: Vec<String>| {
            too_long(&Known::GoalCloseProposed(GoalCloseProposed {
                goal: "goal:a".into(),
                version: 1,
                reached,
                left: None,
            }))
            .unwrap()
        };
        let many = vec!["x".into(); MAX_REACHED + 1];
        assert_eq!(close(many), "11 `reached` lines, the limit is 10");
        let long = vec!["ok".into(), "x".repeat(MAX_REACHED_LINE + 1)];
        assert!(close(long).starts_with("a `reached` line is 201 characters, the limit is 200"));

        let help = |command: &str| {
            let mut cli = Cli::command();
            let goal = cli.find_subcommand_mut("goal").unwrap();
            let sub = goal.find_subcommand_mut(command).unwrap();
            sub.render_long_help().to_string()
        };
        for (command, limits) in [
            ("add", vec![MAX_GOAL_WORDS]),
            ("said", vec![MAX_GOAL_SAID]),
            ("change", vec![MAX_GOAL_WORDS]),
            ("close", vec![MAX_REACHED, MAX_REACHED_LINE, MAX_GOAL_WORDS]),
            ("return", vec![MAX_GOAL_WORDS]),
            ("wait", vec![MAX_GOAL_WORDS, MAX_GOAL_NAME]),
            ("move", vec![MAX_GOAL_NAME]),
        ] {
            let help = help(command);
            for max in limits {
                assert!(help.contains(&max.to_string()), "{command}: {max}\n{help}");
            }
        }
    }

    #[test]
    fn a_goal_event_the_fold_drops_is_refused() {
        let s = State::default();
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/worker".into(),
        };
        let body = Known::GoalCreated(GoalCreated {
            goal: "goal:a".into(),
            project: "p".into(),
            text: "t".into(),
            known: None,
            proposed: false,
        });
        assert!(taken(&s, &Envelope::new(actor, "p", body), "goal:a").is_err());
        // A refusal of a goal that is there names its version and lead.
        let mut s = State::default();
        let lead = "agent:h/s/lead";
        let role = Known::AgentRole(AgentRole {
            agent: lead.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        says(&mut s, lead, role, None);
        goal(&mut s, lead, "goal:a");
        let stale = Known::GoalConfirmed(GoalConfirmed {
            goal: "goal:a".into(),
            version: 7,
        });
        let actor = Actor {
            kind: ActorKind::Agent,
            id: lead.into(),
        };
        let why = taken(&s, &Envelope::new(actor, "p", stale), "goal:a").unwrap_err();
        assert!(
            why.to_string()
                .contains("version 1, open, lead agent:h/s/lead"),
            "{why}"
        );
        assert_eq!(goal_id("a"), goal_id("goal:a"));
    }

    /// #3035: what the commands of a goal's stages write, and against what.
    #[test]
    fn a_stage_command_names_the_open_round_and_says_it_was_said_in_the_pane() {
        let mut s = State::default();
        leads(&mut s, "agent:h/s/lead");
        goal(&mut s, "agent:h/s/lead", "goal:a");
        let parsed = |args: &[&str]| {
            let args = ["agent-fleet", "goal"].iter().chain(args);
            match Cli::try_parse_from(args).unwrap().cmd {
                Cmd::Goal { cmd } => cmd,
                _ => unreachable!(),
            }
        };
        let answered = parsed(&["answered", "a", "--q", "1", "yes"]);
        let no = stage_command(&s, &answered).unwrap_err().to_string();
        assert!(no.contains("no round"), "{no}");
        let pause = parsed(&["pause", "a", "--why", "w", "--ends", "e"]);
        let (id, body, re) = stage_command(&s, &pause).unwrap().unwrap();
        assert_eq!(
            (id.as_str(), body.type_name(), re),
            ("goal:a", "goal.paused", None)
        );
        let skip = parsed(&["skip", "goal:a", "--said", "just do it"]);
        let (_, body, _) = stage_command(&s, &skip).unwrap().unwrap();
        assert_eq!(body.type_name(), "goal.workflow");
        let no = stage_command(&s, &parsed(&["stage", "a", "done"])).unwrap_err();
        assert!(no.to_string().contains("a stage is design"), "{no}");
        assert!(
            stage_command(&s, &parsed(&["said", "a", "x"]))
                .unwrap()
                .is_none()
        );
    }
}
