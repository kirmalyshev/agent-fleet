//! The check over turns of real coordinator transcripts of 23 Dec 2026, cut to the lines it
//! reads, names and paths replaced.

use super::*;
use crate::event::*;

const ME: &str = "agent:h/s/coordinator";

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/", $name, ".jsonl"))
    };
}

fn apply(s: &mut State, at: &str, body: Known) -> String {
    apply_as(ME, s, at, body)
}

fn apply_as(id: &str, s: &mut State, at: &str, body: Known) -> String {
    let actor = Actor {
        kind: ActorKind::Agent,
        id: id.into(),
    };
    let mut e = Envelope::new(actor, "p", body);
    e.ts = at.parse().unwrap();
    s.apply(&e.clone().into_event());
    e.id
}

fn state(level: Level) -> State {
    let mut s = State::default();
    let role = AgentRole {
        agent: ME.into(),
        level: Some(level),
        lead: None,
        domain: None,
    };
    apply(&mut s, "2026-12-23T00:00:00Z", Known::AgentRole(role));
    s
}

fn raise(s: &mut State, at: &str) -> String {
    let ask = serde_json::from_value(json!({ "question": "which?" })).unwrap();
    apply(s, at, Known::AskRaised(ask))
}

/// The fixture's last text: what the `Stop` input's `last_assistant_message` holds.
fn last_message(transcript: &str) -> String {
    let e: Value = serde_json::from_str(transcript.lines().last().unwrap()).unwrap();
    e["message"]["content"][0]["text"].as_str().unwrap().into()
}

fn refused(s: &State, transcript: &str) -> bool {
    let message = last_message(transcript);
    let steps = steps(&message);
    !steps.is_empty() && uncarded(s, ME, &message, &steps, &turn(transcript).unwrap())
}

fn carded_not(s: &State, message: &str, turn: &Turn) -> bool {
    uncarded(s, ME, message, &steps(message), turn)
}

const MISSED: [&str; 4] = [
    fixture!("missed-description"),
    fixture!("missed-description-again"),
    fixture!("missed-history"),
    fixture!("missed-limit"),
];

#[test]
fn the_missed_questions_are_caught() {
    for level in [
        Level::RootCoordinator,
        Level::DomainLead,
        Level::ImplementationLead,
    ] {
        let mut s = state(level);
        // An older card of another question is open, and the turn does not name it.
        raise(&mut s, "2026-12-23T10:00:00Z");
        for t in MISSED {
            assert!(refused(&s, t), "{level:?}: {t}");
        }
    }
}

#[test]
fn ordinary_reports_pass() {
    let s = state(Level::RootCoordinator);
    for t in [
        fixture!("report-nothing-needed"),
        fixture!("report-link-later"),
        fixture!("report-offer"),
        fixture!("report-cards-left"),
    ] {
        assert!(!refused(&s, t), "{t}");
    }
}

#[test]
fn a_card_raised_in_the_turn_passes() {
    let t = fixture!("carded");
    let mut s = state(Level::RootCoordinator);
    assert!(refused(&s, t));
    raise(&mut s, "2026-12-23T22:15:22Z");
    // It asks two things: one card does not cover both (#2565).
    assert!(refused(&s, t));
    raise(&mut s, "2026-12-23T22:15:23Z");
    assert!(!refused(&s, t));
}

#[test]
fn an_open_card_named_in_the_turn_or_the_message_passes() {
    let mut s = state(Level::RootCoordinator);
    let id = raise(&mut s, "2026-12-23T10:00:00Z");
    let t = fixture!("missed-limit");
    let turn = turn(t).unwrap();
    let message = format!("{} ({id})", last_message(t));
    assert!(!carded_not(&s, &message, &turn));
    let called = Turn {
        said: format!("agent-fleet ask ls | grep {id}"),
        ..turn
    };
    assert!(!carded_not(&s, &last_message(t), &called));
}

/// #1461: three of the first seven refusals named the worker's own card to the operator.
#[test]
fn another_agents_card_passes_when_the_message_names_it_to_the_operator() {
    const WORKER: &str = "agent:h/s/worker";
    let mut s = state(Level::RootCoordinator);
    let mut raise = |ask: Value| {
        let ask = serde_json::from_value(ask).unwrap();
        apply_as(
            WORKER,
            &mut s,
            "2026-12-23T23:59:00Z",
            Known::AskRaised(ask),
        )
    };
    let mine = raise(json!({ "question": "which?" }));
    let for_agent = raise(json!({ "question": "which?", "addressee": "coordinator" }));
    let t = fixture!("missed-limit");
    let naming = |id: &str| format!("{} ({id})", last_message(t));
    let turn = turn(t).unwrap();
    assert!(!carded_not(&s, &naming(&mine), &turn));
    assert!(
        carded_not(&s, &naming(&for_agent), &turn),
        "the operator is not asked by it"
    );
    let looked_up = Turn {
        said: format!("agent-fleet ask show {mine}"),
        ..turn
    };
    assert!(
        carded_not(&s, &last_message(t), &looked_up),
        "the operator does not see the id"
    );
    let withdrawn = serde_json::from_value(json!({ "reason": "moot" })).unwrap();
    let mut e = Envelope::new(
        Actor {
            kind: ActorKind::Agent,
            id: WORKER.into(),
        },
        "p",
        Known::AskWithdrawn(withdrawn),
    );
    e.re = Some(mine.clone());
    s.apply(&e.into_event());
    assert!(
        carded_not(&s, &naming(&mine), &looked_up),
        "a closed card asks nothing"
    );
}

#[test]
fn implementers_and_agents_without_a_role_are_not_checked() {
    for s in [state(Level::Implementer), State::default()] {
        for t in MISSED {
            assert!(!refused(&s, t));
        }
    }
}

#[test]
fn the_turn_starts_at_the_last_prompt_not_at_a_note_or_a_tool_result() {
    let t = [
        r#"{"type":"user","timestamp":"2026-12-23T10:00:00Z","isMeta":true,"promptSource":"system","message":{"content":"scheduled check"}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"first"}]}}"#,
        r#"{"type":"user","timestamp":"2026-12-23T11:00:00Z","isMeta":true,"message":{"content":[{"type":"text","text":"a skill's body"}]}}"#,
        r#"{"type":"user","timestamp":"2026-12-23T12:00:00Z","message":{"content":[{"type":"tool_result","content":"ask ls: 01X"}]}}"#,
    ]
    .join("\n");
    let turn = turn(&t).unwrap();
    assert_eq!(turn.start.to_rfc3339(), "2026-12-23T10:00:00+00:00");
    assert_eq!(turn.said, "first\n");
}

#[test]
fn only_a_question_of_the_message_itself_counts() {
    for yes in [
        "Merge it?",
        "**Ship it?** My advice: yes.",
        "Ставим три? Да.",
        "- the limit: five?\n- no more",
    ] {
        assert!(!steps(yes).is_empty(), "{yes}");
    }
    for no in [
        "Done.",
        "```\nis it?\n```",
        "> why?",
        "He asked \"why?\" and I answered.",
        "The card «Ставим три?» is answered.",
        "The script tests `test -f x ?` twice.",
        "[the page](https://example.com/a?b=1) is up: https://example.com/?c=2",
    ] {
        assert!(steps(no).is_empty(), "{no}");
    }
}

/// Once a turn, and never for a subagent or another event: refused before anything is asked of
/// herdr or the hub.
#[tokio::test]
async fn the_hook_is_silent_on_a_retry_a_subagent_and_other_events() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        dir: dir.path().into(),
    };
    let stop = json!({ "hook_event_name": "Stop", "last_assistant_message": "Merge it?",
        "transcript_path": "/nowhere" });
    for (key, value) in [
        ("stop_hook_active", json!(true)),
        ("agent_id", json!("a1")),
        ("hook_event_name", json!("SubagentStop")),
    ] {
        let mut v = stop.clone();
        v[key] = value;
        let got = hook(&paths, None, None, "h", None, &v.to_string(), |_| {
            panic!("{key}: nothing is looked up")
        })
        .await;
        assert_eq!(got, None, "{key}");
    }
}

/// #2565: two turns that ended with a step for the operator and no `?`.
const SIGN_IN: &str = "The file was not uploaded: the store's sign-in has run out. Please run the sign-in when you are at the Mac. Paste this here:\n\n`! tool auth login --oauth && zsh scripts/upload.sh`";

const MORNING: &str = "**What waits for you when you wake up:**\n\n1. Sign-in to the billing service: `! tool auth login --oauth && zsh scripts/upload.sh`\n2. A card from another lead on the board, `CARD`";

fn others_card(s: &mut State) -> String {
    let ask = serde_json::from_value(json!({ "question": "which?" })).unwrap();
    apply_as(
        "agent:h/s/lead",
        s,
        "2026-12-23T09:00:00Z",
        Known::AskRaised(ask),
    )
}

fn turn_at_noon() -> Turn {
    Turn {
        start: "2026-12-23T12:00:00Z".parse().unwrap(),
        said: String::new(),
    }
}

#[test]
fn a_command_to_type_and_a_list_of_what_waits_need_a_card_each() {
    let mut s = state(Level::RootCoordinator);
    let other = others_card(&mut s);
    let turn = turn_at_noon();
    let morning = MORNING.replace("CARD", &other);
    assert_eq!(steps(SIGN_IN).len(), 1, "{:?}", steps(SIGN_IN));
    assert_eq!(steps(&morning).len(), 2, "{:?}", steps(&morning));
    assert!(carded_not(&s, SIGN_IN, &turn));
    // The card of the second step does not cover the first.
    assert!(carded_not(&s, &morning, &turn));
    let mine = raise(&mut s, "2026-12-23T12:01:00Z");
    assert!(!carded_not(&s, SIGN_IN, &turn));
    assert!(!carded_not(&s, &morning, &turn));
    // The same card named in the next turn, beside the step.
    let later = Turn {
        start: "2026-12-23T13:00:00Z".parse().unwrap(),
        ..turn_at_noon()
    };
    assert!(carded_not(&s, SIGN_IN, &later));
    assert!(!carded_not(&s, &format!("{SIGN_IN} (card {mine})"), &later));
    assert!(!carded_not(
        &s,
        &morning.replace("Sign-in", &format!("Sign-in ({mine})")),
        &later
    ));
}

#[test]
fn one_card_does_not_cover_two_steps() {
    let mut s = state(Level::RootCoordinator);
    let two = "Merge the first one?\n\nAnd sign in to the store.\n\n`! tool login`";
    assert_eq!(steps(two).len(), 2, "{:?}", steps(two));
    raise(&mut s, "2026-12-23T12:01:00Z");
    assert!(carded_not(&s, two, &turn_at_noon()));
    raise(&mut s, "2026-12-23T12:02:00Z");
    assert!(!carded_not(&s, two, &turn_at_noon()));
}

#[test]
fn steps_are_read_from_orders_commands_and_what_waits() {
    for yes in [
        "Run this when you can: `tool login`",
        "Paste this here:\n\n```\n! tool auth login\n```",
        "Type `! gh auth login` at the prompt.",
        "You need to approve the request on your phone.",
        "Sign in to the console, then tell me.",
        "Открой страницу и нажми «Разрешить».",
        "С тебя только вход в консоль.",
        "What waits for you:\n- the sign-in\n- the key",
        "Waiting for you: the sign-in and the key.",
        "If you have a minute, please open the board on your phone.",
        "If the check fails I stop. Sign in to the console.",
        "If it is busy, I wait. Should I kill it?",
        "От тебя нужно одно: вход в консоль.",
        "Что ждёт тебя:\n\n1. вход в консоль",
    ] {
        assert!(!steps(yes).is_empty(), "{yes}");
    }
    for no in [
        "Done. The PR is open and its checks pass.",
        "I ran the tests and opened the PR.",
        "Next I will run the Mac job, then paste the result on the PR.",
        "Nothing waits for you.",
        "Nothing here needs you.",
        "What waits for you: nothing.",
        "**What waits for you:**\n- nothing",
        "От тебя ничего не нужно.",
        "Ничего от тебя не нужно, я запустил проверку и открыл PR.",
        "Run time: 40 s. Open: two PRs.",
        "You can open the page at https://example.com/board.",
        "The script prints `! <command>` in its help.",
        "> Run the sign-in, please.",
        "```\nrun the tests?\nif ! grep -q x f; then\n```",
        "I told the agent to run the sweep and report back.",
        "The page shows what waits for you and who owns it.",
        "Теперь видно, когда координатор ждёт вас.",
        "| Change | Time |\n|---|---|\n| Run the three checks as one job | 11 s |",
        "It tells you the one command you need to run instead.",
        "If it happens again, please send me a picture.",
        "Если порт занят, откройте страницу на другом порту.",
        "Если страница не открывается, туннеля нет. Тогда выполните вторую команду.",
        "If the port is busy, run this:\n\n`! tool tunnel`",
    ] {
        assert!(steps(no).is_empty(), "{no}: {:?}", steps(no));
    }
}

#[tokio::test]
async fn the_turn_is_refused_also_where_the_log_never_answers() {
    let dir = tempfile::tempdir().unwrap();
    let git = |at: &std::path::Path, args: &[&str]| {
        let mut git = std::process::Command::new("git");
        git.current_dir(at)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
        assert!(
            git.args(args).output().unwrap().status.success(),
            "{args:?}"
        );
    };
    let (origin, co) = (dir.path().join("origin"), dir.path().join("co"));
    std::fs::create_dir_all(origin.join(".agent-fleet")).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]);
    let theirs = "[decide]\nuser_sees = \"lead\"\n";
    std::fs::write(origin.join(".agent-fleet/fleet.toml"), theirs).unwrap();
    git(&origin, &["add", "-A"]);
    git(&origin, &["commit", "-q", "-m", "rules"]);
    git(dir.path(), &["clone", "-q", "origin", "co"]);
    // It takes the connection and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", silent.local_addr().unwrap());
    let paths = Paths {
        dir: dir.path().into(),
    };
    let client = crate::client::Client::new(&url, "t".into(), paths.spool());
    let began = std::time::Instant::now();
    let left = Duration::from_millis(300);
    let at = Some(("o/shop", co.as_path()));
    let got = reason_within(left, &client, Some(dir.path()), at, false, true).await;
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "{:?}",
        began.elapsed()
    );
    let (persons, _) = got.split_once("All else").unwrap();
    assert!(persons.contains("what a user sees"), "{got}");
}
