//! The last test of `setup` (#2151 1c): one small task, handed in as a chat's (#2192), done by an
//! agent in a worktree of its own and told to the person as one card. Its words, what the fleet's
//! state says of how far it is, and the step of `setup` that runs it.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use super::run::{self, Agreed, Journal, Step};
use super::steps::{run_own_within, say, state, until};
use super::stop::Halt;
use super::{good, note as noted};
use crate::cli::chat::{chat_actor, give};
use crate::cli::ctx::Ctx;
use crate::state::{
    AskState, GivenPhase, GivenWork, Outcome, SETUP_TEST_CHAT, State, chat_task_text, find_spawn,
};

/// The task, in the words the person reads.
pub(super) const TASK: &str =
    "Read the project and say in one sentence what it is. Change nothing.";

/// The chat id of one try, from a new ULID: its end, as its start is the time.
pub(super) fn chat_id(new: &str) -> String {
    let end = &new[new.len().saturating_sub(8)..];
    format!("{SETUP_TEST_CHAT}{}", end.to_ascii_lowercase())
}

/// What the coordinator is told beside [`TASK`]. In the tell, not in its role file: a machine's
/// own copy of that may be older than this program.
pub(super) fn note(repo: &str) -> String {
    format!(
        "This is setup's own test of the fleet on {repo}, not work of the person. In this order:\n\
         1. Start one agent for it in a worktree of its own, with `GO <this task's id>`. It reads, \
         changes nothing and answers you in one sentence of at most 200 characters. Leave it \
         running: setup retires it.\n\
         2. When it has answered, run `git -C <its worktree> status --porcelain`.\n\
         3. Raise one card: `agent-fleet ask setup-test \"Your fleet works. Did it get your \
         project right?\" --rule \"setup's test\" --why \"only you know what your project is\" \
         --option \"Yes, that is right\" --option \"Not quite, say what is wrong…\" --context \
         <three lines>`. The lines: `- This is setup's test. An agent read {repo}. It says: \
         \"<its sentence>\"`, `- Nothing was changed.` (leave it out if step 2 printed anything) \
         and `- You can also write a note, or your first real task.`\n\
         4. Report once, and the report is the card's id alone: `agent-fleet tell human:board DONE \
         <this task's id> \"<card id>\"`.\n\
         If you must ask the person something before you start the agent, ask as you always do."
    )
}

/// How long the whole test may take before `setup` says why it did not pass.
const WAIT: Duration = Duration::from_secs(10 * 60);
const RETIRE_WAIT: Duration = Duration::from_secs(5 * 60);

fn wait() -> Duration {
    let set = std::env::var("AGENT_FLEET_TEST_PROOF_WAIT_S").ok();
    let set = set.and_then(|s| s.parse().ok());
    set.map_or(WAIT, Duration::from_secs)
}

/// What the command says of the test.
pub(super) struct Wanted {
    /// The yes was said in this run.
    pub agreed: bool,
    /// `--test`: the yes of a run before counts.
    pub asked: bool,
    /// `--again`: test a fleet that already passed.
    pub again: bool,
}

/// Runs the test, or says why not. An error is a test that did not pass.
pub(super) async fn run(
    ctx: &Ctx,
    journal: &mut Journal,
    slug: &str,
    checkout: &Path,
    wanted: Wanted,
) -> Result<()> {
    let data = &ctx.paths.dir;
    if !wanted.again
        && let Some(proof) = run::proof(data)?
    {
        journal.reached(Step::Testing)?;
        journal.reached(Step::Proven)?;
        say(good(format!(
            "the fleet passed its test on {} (`agent-fleet setup --test --again` tests again)",
            proof.at.format("%Y-%m-%d")
        )));
        return Ok(());
    }
    if !wanted.agreed && !(wanted.asked && run::said_yes(data, Agreed::TestTask)?) {
        say(noted(
            "not tested: the test is one small task on your agent program's plan; \
             `agent-fleet setup --agreed test-task` runs it",
        ));
        return Ok(());
    }
    journal.doing = Step::Testing;
    let limit = wait();
    let now = state(ctx).await.context("the hub does not answer")?;
    // A try that is not over is waited for, not doubled.
    let earlier = now
        .given_work
        .iter()
        .rfind(|(_, w)| w.is_setup_test())
        .map(|(id, _)| id.clone())
        .filter(|id| !wanted.again && !matches!(seen(&now, id), Seen::Failed(_)));
    // An old try that ends another wait may never move again.
    let stale = earlier.as_ref().is_some_and(|id| {
        let age = |w: &GivenWork| (Utc::now() - w.since).to_std().unwrap_or_default();
        now.given_work.get(id).is_some_and(|w| age(w) > limit)
    });
    let task = match earlier {
        Some(task) => task,
        None => {
            let project = now
                .coordinator()
                .and_then(|c| c.split('/').nth(1))
                .context("no coordinator is up")?;
            let actor = chat_actor(ctx, &chat_id(&ulid::Ulid::new().to_string()));
            let text = chat_task_text(slug, TASK, Some(&note(slug)));
            give(ctx, actor, project, text, Utc::now()).await?
        }
    };
    journal.reached(Step::Testing)?;
    println!("Now the test. The coordinator has one small task: \"{TASK}\"");
    say(noted(format!(
        "waiting up to {} minutes for it",
        limit.as_secs().div_ceil(60)
    )));
    let (mut said, mut last, mut told) = (0, Seen::NotRead, false);
    let mut told_chat = false;
    until(limit, async || {
        let now = state(ctx).await?;
        last = seen(&now, &task);
        for line in last.passed().iter().skip(said) {
            say(good(*line));
            said += 1;
        }
        // Its card may be about other work, so it does not end the wait.
        if last == Seen::CoordinatorAsks && !told {
            say(noted(
                "the coordinator asks you something: if it is about the test, answer it on \
                 the board",
            ));
            told = true;
        }
        if last == Seen::ChatWaits && !told_chat {
            say(noted(
                "the coordinator waits for your yes in its chat in T3 Code: approve it there",
            ));
            told_chat = true;
        }
        matches!(last, Seen::Card { .. } | Seen::Failed(_)).then_some(())
    })
    .await;
    let now = state(ctx).await;
    let why = match (&last, now) {
        (Seen::Failed(Some(words)), Some(now)) => Some(failed_words(&now, &task, words)),
        _ => last.why_not(),
    };
    if let Some(why) = why {
        let stale = stale && !matches!(last, Seen::Failed(_));
        return Err(Halt::failed_alone(
            format!("the test did not pass: {why}"),
            next_step(stale, limit),
        ));
    }
    run::note_proof(data, &task)?;
    journal.reached(Step::Proven)?;
    clean_up(ctx, slug, checkout, &task).await;
    Ok(())
}

/// What to do about a test that did not pass; `stale`: it waited on a try older than `limit`.
fn next_step(stale: bool, limit: Duration) -> String {
    let next = "the fleet keeps running; look at its board (`agent-fleet ui`), then run \
                `agent-fleet setup --test`";
    match stale {
        false => next.into(),
        true => format!(
            "{next}\nthis try was handed in more than {} minutes ago and may stand still: \
             `agent-fleet setup --test --again` starts a new one, which spends again",
            limit.as_secs().div_ceil(60)
        ),
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new("git");
    let out = command.arg("-C").arg(dir).args(args).output().ok()?;
    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
    out.status.success().then_some(said)
}

/// Whether the report of `task` is older than the wait: a `setup` that was cut off and comes
/// back later may find the test's agent with other work by now.
fn reported_long_ago(state: &State, task: &str, now: DateTime<Utc>, limit: Duration) -> bool {
    let phase = state.given_work.get(task).map(|w| &w.phase);
    !matches!(phase, Some(GivenPhase::Answered { at, .. })
        if (now - *at).to_std().unwrap_or_default() <= limit)
}

/// Retires each agent that was started for the test, and names each other one as staying.
async fn clean_up(ctx: &Ctx, slug: &str, checkout: &Path, task: &str) {
    let Some(now) = state(ctx).await else {
        return say(noted(
            "the hub does not answer, so the test's agent stays; `agent-fleet ps` names it",
        ));
    };
    let late = reported_long_ago(&now, task, Utc::now(), wait());
    let mut linked = agents(&now, task);
    // The latest first: an agent it started itself goes before it.
    linked.sort_by_key(|(a, _)| std::cmp::Reverse(find_spawn(&now, a).map(|s| s.since)));
    for (agent, its_own) in linked {
        if its_own && late {
            if now.agents.contains_key(agent) {
                say(noted(format!(
                    "the test's agent {agent} stays: it reported a while ago and may have other \
                     work since; `agent-fleet retire {agent}` if not"
                )));
            }
        } else if its_own {
            retire(ctx, slug, checkout, task, agent).await;
        } else if now.agents.contains_key(agent) {
            say(noted(format!(
                "{agent} stays: it was not started for this test"
            )));
        }
    }
}

/// Takes away the test's agent, its worktree and its branch, each only when it proves that the
/// agent changed nothing; else says what stays.
async fn retire(ctx: &Ctx, slug: &str, checkout: &Path, task: &str, agent: &str) {
    let state = state(ctx).await;
    let spawn = state.as_ref().and_then(|s| find_spawn(s, agent));
    let tree = spawn.and_then(|s| s.result()?.worktree.clone());
    let Some(tree) = tree.as_deref().map(Path::new).filter(|t| t.is_dir()) else {
        // Nothing to look at, so nothing is taken away. One already gone needs no word.
        if state.as_ref().is_none_or(|s| s.agents.contains_key(agent)) {
            say(noted(format!(
                "the test's agent {agent} stays: its worktree is not here to look at; \
                 `agent-fleet retire {agent}`"
            )));
        }
        return;
    };
    // The branch, and the commit it was made at.
    let name = git(tree, &["symbolic-ref", "-q", "--short", "HEAD"]);
    let tip = git(tree, &["rev-parse", "HEAD"]);
    let start = name.as_deref().and_then(|b| {
        let log = git(tree, &["log", "-g", "--format=%H", b])?;
        log.lines().last().map(str::to_string)
    });
    let clean = git(tree, &["status", "--porcelain"]).is_some_and(|s| s.is_empty());
    if !clean || start.is_none() || start != tip {
        say(noted(format!(
            "the test's agent changed something in {}: nothing of it was deleted; look there, \
             then `agent-fleet retire {agent}`",
            tree.display()
        )));
        return;
    }
    let branch = name.zip(tip);
    // The retire is asked in the name of the chat that handed the test in.
    let by = state
        .as_ref()
        .and_then(|s| s.given_work.get(task)?.chat.clone());
    let mut args = vec!["retire", agent];
    if let Some(by) = &by {
        args.extend(["--as", by]);
    }
    if let Err(e) = run_own_within(RETIRE_WAIT, ctx, checkout, None, &args) {
        say(noted(format!(
            "the test's agent {agent} was not retired ({e:#}); `agent-fleet retire {agent}`"
        )));
        return;
    }
    say(good("the test's agent is retired"));
    if let Some((name, tip)) = branch
        && git(
            checkout,
            &["rev-parse", "-q", "--verify", &format!("refs/heads/{name}")],
        )
        .is_some()
        && let Err(why) = crate::worktree::delete_if_finished(slug, checkout, &name, &tip)
    {
        say(noted(format!(
            "the test's branch {name} stays in {} ({why}); `git branch -d {name}` there deletes it",
            checkout.display()
        )));
    }
}

/// How far a test is.
#[derive(Debug, PartialEq)]
pub(super) enum Seen {
    /// The coordinator has not read the task.
    NotRead,
    /// Read, and no agent yet.
    NoAgent,
    /// No agent yet, as the coordinator asks the person something first.
    CoordinatorAsks,
    /// No agent yet, as the coordinator's chat in T3 Code waits for the person.
    ChatWaits,
    /// No agent yet, as its spawn waits: why.
    Queued(String),
    Started(String),
    /// The agent waits for a sign-in, a permission or an answer.
    AgentWaits(String),
    Answered(String),
    /// The card is there and the report names it: the test is passed.
    Card {
        agent: String,
        card: String,
    },
    /// It ended otherwise: the report's words, when there is one.
    Failed(Option<String>),
}

/// Why a test whose report is `words` did not pass, in the coordinator's words: a report that
/// is a card's id is said as what the card says, never as the id.
fn failed_words(state: &State, task: &str, words: &str) -> String {
    let report = words.trim();
    let Some(card) = state.asks.get(report).map(AskState::ask) else {
        return match ulid::Ulid::from_string(report) {
            Ok(_) => "the coordinator reported a card that is not there".into(),
            Err(_) => format!("the coordinator reported: {}", crate::ui::visible(words)),
        };
    };
    let why = match agents(state, task).is_empty() {
        true => "no agent is on the test's task",
        false => "the coordinator's card does not count for this test",
    };
    let said = card.context.as_deref().unwrap_or(&card.question);
    let said: Vec<&str> = said.lines().map(|l| l.trim_start_matches("- ")).collect();
    format!(
        "{why}; the card says: {}",
        crate::ui::visible(&said.join(" "))
    )
}

/// What `state` says of the test handed in as `task`.
pub(super) fn seen(state: &State, task: &str) -> Seen {
    let Some(work) = state.given_work.get(task) else {
        return Seen::NotRead;
    };
    // A report does not hide that the work failed.
    let without_report = GivenWork {
        phase: GivenPhase::Open,
        ..work.clone()
    };
    let failed = state.outcome_of(&without_report) == Outcome::Failed;
    // How far it is, is what the test's own agent does, when there is one.
    let agent = agents(state, task)
        .into_iter()
        .max_by_key(|(_, its_own)| *its_own)
        .map(|(agent, _)| agent);
    if let GivenPhase::Answered { words, .. } = &work.phase {
        return match (agent, state.test_card(task, work)) {
            (Some(agent), Some(card)) if !failed => Seen::Card {
                agent: agent.into(),
                card: card.into(),
            },
            _ => Seen::Failed(Some(words.clone())),
        };
    }
    if failed {
        return Seen::Failed(None);
    }
    let Some(agent) = agent else {
        return before_an_agent(state, task, work);
    };
    // A question of it, or what its host read off the screen.
    let asks = state
        .asks
        .values()
        .any(|a| a.open().is_some_and(|a| a.by == agent));
    let blocked = state
        .agents
        .get(agent)
        .is_some_and(|a| a.state == crate::event::AgentState::Blocked);
    let told = state
        .reports
        .get(agent)
        .is_some_and(|r| r.since >= work.since);
    match () {
        _ if asks || blocked || state.episodes.contains_key(agent) => {
            Seen::AgentWaits(agent.into())
        }
        _ if told => Seen::Answered(agent.into()),
        _ => Seen::Started(agent.into()),
    }
}

/// The agents linked to the test `task`, each with whether it was started for this test alone:
/// since the task, asked by the coordinator or by another of its agents, for no issue, and in no
/// other work. Only such a one may `setup` retire; a coordinator may hand the task to an agent
/// that was there before, and that one stays.
fn agents<'a>(state: &'a State, task: &str) -> Vec<(&'a str, bool)> {
    let Some(work) = state.given_work.get(task) else {
        return Vec::new();
    };
    let coordinator = state.coordinator();
    let its_own = |agent: &str| {
        let asked = state.spawns.values().any(|s| {
            s.request.agent == agent
                && s.since >= work.since
                && s.request.replaces.is_none()
                && s.request.issue.is_none()
                && (Some(s.by.as_str()) == coordinator || work.agents.contains_key(&s.by))
        });
        let elsewhere = state
            .given_work
            .iter()
            .any(|(id, w)| id != task && w.agents.contains_key(agent));
        work.agents.get(agent).is_some_and(|l| l.is_new && !l.ended) && asked && !elsewhere
    };
    let linked = work.agents.keys();
    linked.map(|a| (a.as_str(), its_own(a))).collect()
}

fn before_an_agent(state: &State, task: &str, work: &GivenWork) -> Seen {
    if state.mail.get(task).is_some_and(|m| m.queued()) {
        return Seen::NotRead;
    }
    let coordinator = state.coordinator();
    // Ids are ULIDs, so a later one sorts after the task's.
    let asks = state.asks.iter().any(|(id, a)| {
        matches!(a, AskState::Open(a) if Some(a.by.as_str()) == coordinator && id.as_str() > task)
    });
    if asks {
        return Seen::CoordinatorAsks;
    }
    let in_chat = coordinator
        .and_then(|c| state.agents.get(c))
        .is_some_and(|a| {
            a.state == crate::event::AgentState::Blocked
                && a.pane.as_deref() == Some(crate::mux::SEAT_PANE)
        });
    if in_chat {
        return Seen::ChatWaits;
    }
    let queued = state
        .queued
        .values()
        .find(|q| q.phase.open() && Some(q.by.as_str()) == coordinator && q.since >= work.since);
    match queued {
        Some(q) => Seen::Queued(q.request.reason.clone()),
        None => Seen::NoAgent,
    }
}

impl Seen {
    /// The lines `setup` has said once a test is this far.
    pub(super) fn passed(&self) -> &'static [&'static str] {
        const LINES: [&str; 3] = [
            "The coordinator started an agent for it",
            "The agent answered",
            "The answer is in your Inbox",
        ];
        let n = match self {
            Seen::Started(_) | Seen::AgentWaits(_) => 1,
            Seen::Answered(_) => 2,
            Seen::Card { .. } => 3,
            _ => 0,
        };
        &LINES[..n]
    }

    /// Why there is no card, when the wait is over. None once it is there.
    pub(super) fn why_not(&self) -> Option<String> {
        Some(match self {
            Seen::Card { .. } => return None,
            Seen::NotRead => "the coordinator has not read it".into(),
            Seen::NoAgent => "the coordinator has started no agent for it".into(),
            Seen::CoordinatorAsks => {
                "the coordinator asks you something first; answer it on the board, then run \
                 `agent-fleet setup --test`"
                    .into()
            }
            Seen::ChatWaits => {
                "the coordinator waits for your yes in its chat in T3 Code; approve it there, \
                 then run `agent-fleet setup --test`"
                    .into()
            }
            Seen::Queued(why) => format!("the agent waits to be started: {why}"),
            Seen::Started(_) => "the agent has not answered".into(),
            Seen::AgentWaits(agent) => {
                format!("the agent {agent} waits for a sign-in or an answer")
            }
            Seen::Answered(_) => "the agent answered, and there is no card yet".into(),
            Seen::Failed(Some(words)) => {
                format!("the coordinator reported: {}", crate::ui::visible(words))
            }
            Seen::Failed(None) => "the agent's task failed".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known};
    use serde_json::json;

    const ROOT: &str = "agent:h/s/root";
    const A: &str = "agent:h/s/a";
    const CHAT_ACTOR: &str = "agent:h/chat/setuptestab12cd34";

    fn apply(s: &mut State, by: &str, kind: &str, data: serde_json::Value) -> String {
        let body: Known = serde_json::from_value(json!({ "type": kind, "data": data })).unwrap();
        let actor = Actor {
            kind: match by {
                "human:board" => ActorKind::Human,
                _ => ActorKind::Agent,
            },
            id: by.into(),
        };
        let e = Envelope::new(actor, "p", body).into_event();
        s.apply(&e);
        e.id
    }

    fn tell(s: &mut State, by: &str, to: &str, kind: &str, reference: &str, text: &str) -> String {
        let data = json!({"to": to, "kind": kind, "ref": reference, "text": text});
        apply(s, by, "msg.sent", data)
    }

    /// The coordinator reads the tell `task`.
    fn read(s: &mut State, task: &str) {
        let actor = Actor {
            kind: ActorKind::Agent,
            id: ROOT.into(),
        };
        let body = Known::MsgRead(crate::event::MsgRead {});
        let mut e = Envelope::new(actor, "p", body);
        e.re = Some(task.into());
        s.apply(&e.into_event());
    }

    fn handed_in() -> (State, String) {
        let mut s = State::default();
        let role = json!({"agent": ROOT, "level": "root-coordinator"});
        apply(&mut s, ROOT, "agent.role", role);
        apply(
            &mut s,
            ROOT,
            "agent.up",
            json!({"agent": ROOT, "host": "h", "state": "idle"}),
        );
        let reference = "chat:setuptestab12cd34";
        let task = tell(&mut s, CHAT_ACTOR, "coordinator", "TASK", reference, TASK);
        (s, task)
    }

    #[test]
    fn only_a_stale_try_is_offered_again() {
        let ten = Duration::from_secs(600);
        assert!(!next_step(false, ten).contains("--again"));
        let said = next_step(true, ten);
        assert!(said.contains("more than 10 minutes"), "{said}");
        assert!(
            said.contains("--test --again") && said.contains("spends"),
            "{said}"
        );
    }

    /// The card is one the coordinator that reports raised, after the task.
    #[test]
    fn another_agents_card_or_an_older_one_does_not_pass() {
        let (mut s, task) = handed_in();
        started(&mut s, &task);
        let other = card(&mut s, A);
        tell(&mut s, ROOT, "human:board", "DONE", &task, &other);
        let said = failed_words(&s, &task, &other);
        assert!(!said.contains(&other), "{said}");
        assert!(said.contains("does not count"), "{said}");
        assert_eq!(seen(&s, &task), Seen::Failed(Some(other)));

        let mut s = handed_in().0;
        let older = card(&mut s, ROOT);
        let task = tell(
            &mut s,
            CHAT_ACTOR,
            "coordinator",
            "TASK",
            "chat:setuptestab12cd34",
            TASK,
        );
        started(&mut s, &task);
        tell(&mut s, ROOT, "human:board", "DONE", &task, &older);
        assert_eq!(seen(&s, &task), Seen::Failed(Some(older)));
    }

    /// A hub from before the reporter was kept sends a report without it.
    #[test]
    fn a_report_with_no_reporter_passes_on_the_coordinators_card() {
        for (asker, passes) in [(ROOT, true), (A, false)] {
            let (mut s, task) = handed_in();
            started(&mut s, &task);
            let card = card(&mut s, asker);
            tell(&mut s, ROOT, "human:board", "DONE", &task, &card);
            let work = s.given_work.get_mut(&task).unwrap();
            let GivenPhase::Answered { by, .. } = &mut work.phase else {
                panic!("not reported");
            };
            *by = None;
            assert_eq!(
                matches!(seen(&s, &task), Seen::Card { .. }),
                passes,
                "{asker}"
            );
        }
    }

    #[test]
    fn an_agent_of_a_report_older_than_the_wait_is_left() {
        let (mut s, task) = handed_in();
        let ten = Duration::from_secs(600);
        assert!(reported_long_ago(&s, &task, Utc::now(), ten), "no report");
        tell(&mut s, ROOT, "human:board", "DONE", &task, "done");
        assert!(!reported_long_ago(&s, &task, Utc::now(), ten));
        let later = Utc::now() + chrono::Duration::days(3);
        assert!(reported_long_ago(&s, &task, later, ten));
    }

    fn up(s: &mut State, agent: &str) {
        let data = json!({"agent": agent, "host": "h", "state": "idle"});
        apply(s, agent, "agent.up", data);
    }

    fn spawn(s: &mut State, by: &str, agent: &str, issue: Option<u64>) {
        let data = json!({"name": "n", "agent": agent, "host": "h", "session": "s",
            "repo": "o/r", "issue": issue, "branch": "b", "profile": "p", "brief": "x", "why": "w"});
        apply(s, by, "spawn.requested", data);
        up(s, agent);
    }

    /// A coordinator may hand the test to an agent that was there before: that one is never
    /// `setup`'s to retire, also when its name sorts first; one it started for the test is.
    #[test]
    fn only_an_agent_started_for_the_test_is_its_own() {
        const LEAD: &str = "agent:h/s/0lead";
        let (mut s, task) = handed_in();
        up(&mut s, LEAD);
        tell(&mut s, ROOT, LEAD, "GO", &task, "see to it");
        assert_eq!(agents(&s, &task), [(LEAD, false)]);
        spawn(&mut s, LEAD, A, None);
        tell(&mut s, LEAD, A, "GO", &task, "read it");
        assert_eq!(agents(&s, &task), [(LEAD, false), (A, true)]);
        assert_eq!(seen(&s, &task), Seen::Started(A.into()));

        // Started since the task, and still not for the test: by another, or for an issue.
        for (by, issue) in [("agent:h/s/me", None), (ROOT, Some(7))] {
            let (mut s, task) = handed_in();
            spawn(&mut s, by, A, issue);
            tell(&mut s, ROOT, A, "GO", &task, "read it");
            assert_eq!(agents(&s, &task), [(A, false)], "{by} {issue:?}");
        }
    }

    fn card(s: &mut State, by: &str) -> String {
        apply(
            s,
            by,
            "ask.raised",
            json!({"question": "Your fleet works. Right?"}),
        )
    }

    fn started(s: &mut State, task: &str) {
        apply(
            s,
            ROOT,
            "agent.up",
            json!({"agent": A, "host": "h", "state": "working"}),
        );
        tell(s, ROOT, A, "GO", task, "read it");
    }

    #[test]
    fn a_test_goes_from_unread_to_the_card() {
        let (mut s, task) = handed_in();
        assert_eq!(seen(&s, &task), Seen::NotRead);
        read(&mut s, &task);
        assert_eq!(seen(&s, &task), Seen::NoAgent);
        started(&mut s, &task);
        assert_eq!(seen(&s, &task), Seen::Started(A.into()));
        tell(&mut s, A, ROOT, "DONE", "o/r", "A recipe app.");
        assert_eq!(seen(&s, &task), Seen::Answered(A.into()));
        let card = card(&mut s, ROOT);
        assert_eq!(
            seen(&s, &task),
            Seen::Answered(A.into()),
            "not reported yet"
        );
        tell(&mut s, ROOT, "human:board", "DONE", &task, &card);
        let end = seen(&s, &task);
        assert_eq!(
            end,
            Seen::Card {
                agent: A.into(),
                card
            }
        );
        assert_eq!(end.passed().len(), 3);
        assert_eq!(end.why_not(), None);
    }

    /// A report that names no card is not a pass, and its words are said.
    #[test]
    fn a_report_without_a_card_is_a_failure() {
        let (mut s, task) = handed_in();
        started(&mut s, &task);
        tell(
            &mut s,
            ROOT,
            "human:board",
            "DONE",
            &task,
            "I could not do it",
        );
        let end = seen(&s, &task);
        assert_eq!(end, Seen::Failed(Some("I could not do it".into())));
        assert!(end.why_not().unwrap().ends_with("I could not do it"));
        assert_eq!(
            failed_words(&s, &task, "I could not do it"),
            "the coordinator reported: I could not do it"
        );
        let gone = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        assert!(!failed_words(&s, &task, gone).contains(gone));
    }

    #[test]
    fn a_coordinator_that_asks_first_is_seen() {
        let (mut s, task) = handed_in();
        read(&mut s, &task);
        card(&mut s, ROOT);
        assert_eq!(seen(&s, &task), Seen::CoordinatorAsks);
    }

    #[test]
    fn a_coordinator_whose_chat_waits_for_a_yes_is_said() {
        let (mut s, task) = handed_in();
        read(&mut s, &task);
        let root = s.agents.get_mut(ROOT).unwrap();
        root.state = crate::event::AgentState::Blocked;
        // In a pane its screen is the person's to see; only a chat is said.
        assert_eq!(seen(&s, &task), Seen::NoAgent);
        let root = s.agents.get_mut(ROOT).unwrap();
        root.pane = Some(crate::mux::SEAT_PANE.into());
        assert_eq!(seen(&s, &task), Seen::ChatWaits);
        assert!(seen(&s, &task).why_not().unwrap().contains("in T3 Code"));
    }

    #[test]
    fn an_agent_that_asks_is_waited_for() {
        let (mut s, task) = handed_in();
        started(&mut s, &task);
        card(&mut s, A);
        assert_eq!(seen(&s, &task), Seen::AgentWaits(A.into()));
    }

    #[test]
    fn each_try_has_a_chat_id_of_its_own_and_the_note_names_the_repository() {
        assert_eq!(chat_id("01JZZZZZZZZZZZZZZZAB12CD34"), "setuptestab12cd34");
        let note = note("o/r");
        assert!(note.contains("An agent read o/r."), "{note}");
        assert!(note.contains("the card's id alone"), "{note}");
    }
}
