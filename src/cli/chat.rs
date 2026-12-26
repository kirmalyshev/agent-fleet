//! A chat outside the fleet, as in T3 Code, hands work in and hears of it (#2192): `hand-in`
//! writes a `TASK` as `agent:<host>/chat/<id>`, `follow` waits for its questions and its report.
//! The chat is never up and nothing is mailed to it: it reads the hub.

use crate::event::{ActorKind, BOARD_ACTOR};
use crate::state::{ANSWERS, BOARD_TASK, CHAT_REF, GivenPhase, GivenWork};
use crate::*;
use std::time::Duration;

/// How long `follow` waits for news before it ends: within the 2 hours a chat lets it run.
const WAIT: Duration = Duration::from_secs(110 * 60);
/// The state is megabytes on a busy fleet, and the chat is told nothing in between.
const LOOK: Duration = Duration::from_secs(60);

/// The fleet to hand `repo` in to when `--instance` does not say: the one that has it.
/// None: the default stands.
pub(crate) fn instance_for(repo: &str) -> Result<Option<String>> {
    let all = Paths::instances()?;
    if all.len() < 2 {
        return Ok(None);
    }
    let has: Vec<String> = all
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| {
            crate::fleet_config::machine_dir(name)
                .and_then(|d| crate::fleet_config::registered(&d).ok())
                .is_some_and(|repos| repos.keys().any(|r| r.eq_ignore_ascii_case(repo)))
        })
        .collect();
    match has.as_slice() {
        [one] => Ok(Some(one.clone())),
        [] => bail!("which fleet? none of this computer's lists {repo}: pass --instance <name>"),
        many => bail!(
            "which fleet? {repo} is in {}: pass --instance <name>",
            many.join(", ")
        ),
    }
}

/// The chat's own id: the thread's, where the program says it.
fn chat_id(var: impl Fn(&str) -> Option<String>) -> String {
    let thread = ["T3CODE_THREAD_ID", "CODEX_THREAD_ID"]
        .iter()
        .find_map(|k| var(k));
    let id: String = thread
        .unwrap_or_else(|| ulid::Ulid::new().to_string())
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    // The end: the start of a thread id is its time, which chats of one minute share.
    id[id.len().saturating_sub(12)..].to_ascii_lowercase()
}

/// The person's words as they were said, apart from what the chat's agent adds.
fn task_text(repo: &str, words: &str, note: Option<&str>) -> String {
    let mut text = format!("Repository: {repo}\n\nThe person said:\n{words}");
    if let Some(note) = note {
        text += &format!("\n\nAdded by the chat's agent, not the person's words:\n{note}");
    }
    text
}

/// ` --instance <name>` for the commands printed, where one is needed.
fn instance_flag(ctx: &Ctx) -> String {
    match ctx.cli.instance.as_str() {
        client::DEFAULT_INSTANCE => String::new(),
        name => format!(" --instance {name}"),
    }
}

pub(crate) async fn hand_in(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    let Cmd::HandIn { repo, note, words } = &ctx.cli.cmd else {
        unreachable!()
    };
    let words = words.join(" ");
    if words.trim().is_empty() {
        bail!("nothing to hand in: say what the person wants");
    }
    // Asked first: an older hub would take the task and then refuse its report.
    let schema = ctx.client()?.schema().await?;
    if schema["schemas"]["state"]["$defs"]["GivenWork"]["properties"]["chat"].is_null() {
        bail!(
            "nothing handed in: this hub is too old to bring a report back to a chat; update agent-fleet on the hub's machine and try again"
        );
    }
    let state = ctx.state_to_show().await?;
    let served = |h: &state::Host| h.repos.iter().any(|r| r.eq_ignore_ascii_case(repo));
    if !state.hosts.values().any(served) {
        bail!("nothing handed in: no host of this fleet has {repo} (`agent-fleet repo ls`)");
    }
    let Some(project) = state.coordinator().and_then(|c| c.split('/').nth(1)) else {
        bail!(
            "nothing handed in: no coordinator is up; `agent-fleet coordinator claude` starts one"
        );
    };
    let id = chat_id(|k| std::env::var(k).ok());
    let actor = event::Actor {
        kind: ActorKind::Agent,
        id: format!("agent:{}/chat/{id}", ctx.host_name()),
    };
    let mut e = Envelope::new(
        actor,
        project,
        Known::MsgSent(event::MsgSent {
            to: event::COORDINATOR.into(),
            kind: BOARD_TASK.into(),
            reference: format!("{CHAT_REF}{id}"),
            text: task_text(repo, &words, note.as_deref()),
            closes: Vec::new(),
            group: None,
        }),
    );
    e.ts = now;
    // Never spooled: the person is told it is in only when it is.
    ctx.client()?.write_unspooled(&e).await?;
    let (task, flag) = (&e.id, instance_flag(ctx));
    println!("handed to the fleet as task {task}");
    println!("how is it going: agent-fleet follow {task} --now{flag}");
    println!("wait for news (in the background): agent-fleet follow {task}{flag}");
    Ok(())
}

/// What `follow` has to say of a task.
#[derive(Debug, Default)]
struct News {
    text: String,
    /// The questions in `text`, by id.
    asked: Vec<String>,
    /// Nothing more will come: the report is in `text`, or nobody will take the task up.
    over: bool,
}

/// The open questions of the agents started for `work`, but those in `seen`.
fn questions(s: &State, work: &GivenWork, seen: &[String], now: DateTime<Utc>) -> News {
    let tasks = |t: &str| work.agents.values().any(|l| l.tasks.contains(t));
    let mut news = News::default();
    for ask in s.asks.keys().filter(|id| !seen.contains(id)) {
        let Some(card) = ui::Card::of(s, ask, now) else {
            continue;
        };
        if card
            .open_by()
            .is_some_and(|(by, task)| work.agents.contains_key(by) || task.is_some_and(tasks))
        {
            news.text += &card.text();
            news.asked.push(ask.clone());
        }
    }
    news
}

/// The news of the chat task `id` since the questions in `seen` were shown. `logged` is the
/// report read from the log, for a task the state no longer follows.
fn news(
    s: &State,
    id: &str,
    seen: &[String],
    logged: Option<&str>,
    now: DateTime<Utc>,
) -> Result<News> {
    let work = s.given_work.get(id).filter(|w| w.chat.is_some());
    let report = logged.or_else(|| match &work?.phase {
        GivenPhase::Answered { words, .. } => Some(words),
        GivenPhase::Open => None,
    });
    if let Some(words) = report {
        let mut text = format!(
            "Report on {id}:\n  {}\n",
            ui::visible(words).replace('\n', "\n  ")
        );
        let open = work.map(|w| questions(s, w, &[], now)).unwrap_or_default();
        if !open.asked.is_empty() {
            text += &format!("\nStill open:\n{}", open.text);
        }
        return Ok(News {
            text,
            asked: open.asked,
            over: true,
        });
    }
    let Some(work) = work else {
        bail!(
            "no task {} from a chat: the id is unknown, or it was closed too long ago to be kept",
            ui::visible(id)
        );
    };
    if s.mail
        .get(id)
        .is_some_and(|m| matches!(m.state(), crate::tell::MailState::DeadLettered { .. }))
    {
        return Ok(News {
            text: "The coordinator never read this task. Hand it in again.\n".into(),
            over: true,
            ..News::default()
        });
    }
    Ok(questions(s, work, seen, now))
}

/// The present state in a line, for `--now`.
fn standing(s: &State, id: &str) -> Option<String> {
    let work = s.given_work.get(id)?;
    if !matches!(work.phase, GivenPhase::Open) {
        return None;
    }
    let read = !s.mail.get(id).is_some_and(|m| {
        matches!(
            m.state(),
            crate::tell::MailState::Sent | crate::tell::MailState::Delivered { .. }
        )
    });
    let agents: Vec<&str> = work.agents.keys().map(|a| short(a)).collect();
    Some(match (s.outcome_of(work), read) {
        (_, false) if agents.is_empty() => "The coordinator has not read it yet.".into(),
        (state::Outcome::Unlinked, _) => "The coordinator has it; no agent is started yet.".into(),
        (state::Outcome::Done, _) => "The work is done; the report is to come.".into(),
        (state::Outcome::Failed, _) => {
            format!("A part of the work failed ({}).", agents.join(", "))
        }
        _ => format!("Being worked on by {}.", agents.join(", ")),
    })
}

/// The report as the log has it, for a task no longer followed. The hub writes no other answer.
async fn logged_report(ctx: &Ctx, id: &str) -> Result<Option<String>> {
    let events = ctx.client()?.events_of(&["msg.sent"], Some(id)).await?;
    Ok(events.iter().find_map(|e| match &e.body {
        event::Body::Known(Known::MsgSent(m))
            if m.to == BOARD_ACTOR && m.kind == ANSWERS && m.reference == id =>
        {
            Some(m.text.clone())
        }
        _ => None,
    }))
}

pub(crate) async fn follow(ctx: &Ctx) -> Result<()> {
    let Cmd::Follow {
        task,
        seen,
        now: at_once,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let started = std::time::Instant::now();
    let mut state = ctx.state_to_show().await?;
    let mut logged = None;
    let again = |seen: &[String]| {
        let seen = match seen.is_empty() {
            true => String::new(),
            false => format!(" --seen {}", seen.join(",")),
        };
        format!("agent-fleet follow {task}{seen}{}", instance_flag(ctx))
    };
    loop {
        // Also when the task leaves the state while this waits.
        if logged.is_none() && !state.given_work.contains_key(task) {
            logged = logged_report(ctx, task).await?;
        }
        let found = news(&state, task, seen, logged.as_deref(), Utc::now())?;
        if *at_once || found.over || !found.asked.is_empty() {
            if *at_once && let Some(line) = standing(&state, task) {
                println!("{line}");
            }
            print!("{}", found.text);
            if !found.over {
                let shown: Vec<String> = seen.iter().chain(&found.asked).cloned().collect();
                println!("\nwait for the next news: {}", again(&shown));
            }
            return Ok(());
        }
        if started.elapsed() >= WAIT {
            println!("no news yet\nwait on: {}", again(seen));
            return Ok(());
        }
        tokio::time::sleep(LOOK).await;
        // A hub that restarts is waited out.
        if let Ok(next) = ctx.state_to_show().await {
            state = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, AskRaised, Level, MsgSent, TaskAssigned};

    const ROOT: &str = "agent:h/s/root";

    fn apply(s: &mut State, by: &str, body: Known) -> String {
        let kind = match by {
            BOARD_ACTOR => ActorKind::Human,
            _ => ActorKind::Agent,
        };
        let e = Envelope::new(
            Actor {
                kind,
                id: by.into(),
            },
            "p",
            body,
        )
        .into_event();
        s.apply(&e);
        e.id
    }

    fn tell(to: &str, kind: &str, reference: &str, text: &str) -> Known {
        Known::MsgSent(MsgSent {
            to: to.into(),
            kind: kind.into(),
            reference: reference.into(),
            text: text.into(),
            closes: Vec::new(),
            group: None,
        })
    }

    fn question(text: &str) -> Known {
        Known::AskRaised(AskRaised {
            question: text.into(),
            options: Vec::new(),
            recommendation: None,
            context: None,
            cause: None,
            note_options: Vec::new(),
            rule: None,
            why: None,
            not_urgent: false,
            lead: None,
            reference: None,
            addressee: None,
            passes: Vec::new(),
        })
    }

    /// A task from `chat`, taken up by `agent`, who asks `what`.
    fn worked(s: &mut State, chat: &str, agent: &str, what: &str) -> (String, String) {
        let by = format!("agent:h/chat/{chat}");
        let task = apply(s, &by, tell("coordinator", BOARD_TASK, "chat:x", "do it"));
        apply(s, ROOT, tell(agent, "GO", &task, "go"));
        let assigned = Known::TaskAssigned(TaskAssigned {
            agent: agent.into(),
            lead: None,
            expect: None,
        });
        apply(s, agent, assigned);
        (task, apply(s, agent, question(what)))
    }

    /// #2192: two chats see only their own, a question is told once, and a report that came
    /// while nobody followed is there whole, with the question still open.
    #[test]
    fn each_chat_hears_its_own_questions_once_and_gets_its_report_later() {
        let mut s = State::default();
        let role = Known::AgentRole(event::AgentRole {
            agent: ROOT.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        apply(&mut s, ROOT, role);
        let (one, asked) = worked(&mut s, "aa", "agent:h/s/a", "red or blue?");
        let (two, _) = worked(&mut s, "bb", "agent:h/s/b", "tea or coffee?");
        let now = Utc::now();
        let first = news(&s, &one, &[], None, now).unwrap();
        assert!(first.text.contains("red or blue?") && !first.text.contains("coffee"));
        assert_eq!(first.asked, vec![asked.clone()]);
        assert!(
            news(&s, &one, &first.asked, None, now)
                .unwrap()
                .asked
                .is_empty()
        );
        assert!(
            news(&s, &two, &[], None, now)
                .unwrap()
                .text
                .contains("coffee")
        );
        assert!(news(&s, "nothing", &[], None, now).is_err());

        let words = format!("Done.\n{}\u{1b}[2J", "x".repeat(1500));
        apply(&mut s, ROOT, tell(BOARD_ACTOR, ANSWERS, &one, &words));
        let later = news(
            &s,
            &one,
            &first.asked,
            None,
            now + chrono::Duration::days(1),
        )
        .unwrap();
        assert!(later.over);
        let gone = news(&State::default(), &one, &[], Some("Done."), now).unwrap();
        assert!(gone.over && gone.text.contains("Done."));
        assert!(later.text.contains(&"x".repeat(1500)) && !later.text.contains('\u{1b}'));
        assert!(later.text.contains("Still open:") && later.text.contains("red or blue?"));
    }

    /// The commands against a hub in this process: handed in, followed for its task, the report
    /// refused in words when too long, then taken and followed to its end.
    #[tokio::test]
    async fn a_task_goes_to_the_hub_and_its_report_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let store = crate::store::Store::open(&dir.path().join("hub.db")).unwrap();
        let app = hub::router(hub::Hub::new(store).unwrap(), "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let ctx = |command: &[&str]| {
            let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend(command);
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths {
                    dir: dir.path().to_path_buf(),
                },
            }
        };
        let hand_in_args = ["hand-in", "--repo", "o/shop", "add", "dark mode"];
        let cli = ctx(&hand_in_args);
        let write = async |kind: ActorKind, by: &str, body: Known| {
            let actor = Actor {
                kind,
                id: by.into(),
            };
            let e = Envelope::new(actor, "s", body);
            cli.client().unwrap().write_unspooled(&e).await
        };
        let now = Utc::now();
        assert!(
            hand_in(&cli, now).await.is_err(),
            "no host has the repository"
        );
        let up = Known::AgentUp(event::AgentUp {
            agent: ROOT.into(),
            host: "h".into(),
            kind: None,
            state: event::AgentState::Idle,
            pane: None,
        });
        write(ActorKind::Host, "host:h", up).await.unwrap();
        let role = Known::AgentRole(event::AgentRole {
            agent: ROOT.into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        write(ActorKind::Agent, ROOT, role).await.unwrap();
        let health = serde_json::from_value(serde_json::json!({
            "host": "h", "disk_free": 1, "disk_total": 1, "agents": 1, "repos": ["o/shop"] }))
        .unwrap();
        write(ActorKind::Host, "host:h", Known::HostHealth(health))
            .await
            .unwrap();
        hand_in(&cli, now).await.unwrap();
        let state = cli.state_to_show().await.unwrap();
        let (task, work) = state.given_work.iter().next().expect("a chat task");
        assert!(work.chat.is_some() && work.text.contains("The person said:\nadd dark mode"));
        follow(&ctx(&["follow", task, "--now"])).await.unwrap();

        let report = |words: String| tell(BOARD_ACTOR, ANSWERS, task, &words);
        let long = write(ActorKind::Agent, ROOT, report("x".repeat(2001))).await;
        let why = format!("{:#}", long.unwrap_err());
        assert!(why.contains("1 to 2000 characters, not 2001"), "{why}");
        write(ActorKind::Agent, ROOT, report("Done.".into()))
            .await
            .unwrap();
        // Ends at once: nothing is waited for once the report is in.
        follow(&ctx(&["follow", task])).await.unwrap();
        assert_eq!(
            logged_report(&cli, task).await.unwrap().as_deref(),
            Some("Done.")
        );
        server.abort();
    }

    /// `hand-in` asks the hub's schema for this before it writes: the path must stay.
    #[test]
    fn the_schema_says_that_a_hub_follows_chats() {
        let schema = crate::event::api_schema();
        assert!(!schema["schemas"]["state"]["$defs"]["GivenWork"]["properties"]["chat"].is_null());
    }

    #[test]
    fn a_chat_id_is_the_end_of_its_thread_and_the_person_s_words_stay_apart() {
        let thread = |k: &str| {
            (k == "T3CODE_THREAD_ID").then(|| "01890000-aaaa-7bbb-8ccc-0123456789AB".to_string())
        };
        assert_eq!(chat_id(thread), "0123456789ab");
        let text = task_text("o/r", "fix  it", Some("in src/a.rs"));
        assert!(text.contains("The person said:\nfix  it\n\nAdded by the chat's agent"));
    }
}
