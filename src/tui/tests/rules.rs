//! Who decides what, on invented projects, as the hub gives it.

use super::goals::with_goals;
use super::inbox::*;
use super::*;
use crate::client::Refused;
use serde_json::{Value, json};

/// What the hub gives for a project with nothing set, before any Save can be pressed.
pub(super) fn plain(project: &str) -> Value {
    let row = |decision: &str, key: Option<&str>, who: &str| {
        let source = if key.is_some() { "Default" } else { "Built in" };
        let mut row = json!({"decision": decision, "who": who, "source": source});
        if let Some(key) = key {
            row["key"] = key.into();
        }
        row
    };
    json!({
        "project": project,
        "mode": {"word": "visible", "from": "yours"},
        "rows": [
            row("Money, new keys and access", None, "You"),
            row("What a user sees", Some("user_sees"), "You"),
            row("Deploy, rollout", Some("deploy"), "You"),
            row("Shared test server", Some("test_server"), "Goal lead"),
            row("Code design, size of a pull request, cleanup, starting agents", Some("code"), "Goal lead"),
        ],
        "models": [
            {"role": "Project lead", "model": "Opus", "key": "project-lead"},
            {"role": "Reviewer", "model": "Opus", "repo": {"file": ".agent-fleet/fleet.toml"}},
        ],
        "writes": false,
        "projectLead": {"agent": agent("checkout-lead")},
    })
}

pub(super) fn refused(status: u16, message: &str) -> anyhow::Error {
    let status = reqwest::StatusCode::from_u16(status).unwrap();
    let message = message.into();
    Refused { status, message }.into()
}

fn waits(value: &str, is: &str, mine: bool, holds: bool) -> Value {
    json!({"number": 142, "url": "https://example.com/142", "value": value, "is": is,
        "mine": mine, "holds": holds})
}

/// The tab, its projects asked for and none answered.
async fn on_rules() -> (App, [Hub; 1], Vec<String>) {
    let (mut app, hub) = with_goals().await;
    keys(&mut app, &hub, "5").await;
    let asked = to_ask(&mut app);
    (app, hub, asked)
}

/// The screen as one line, however it is wrapped.
fn flat_screen(app: &App, hub: &[Hub; 1]) -> String {
    let shown = drawn(app, hub, 80, 40);
    shown.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[tokio::test]
async fn each_project_has_its_row_in_the_boards_order_and_is_asked_for_itself() {
    let (mut app, hub, asked) = on_rules().await;
    let goals: Vec<String> = app.goals.rows.iter().map(|g| g.project.clone()).collect();
    assert_eq!(asked[0], goals[0], "the first goal's project is first");
    assert!(asked.len() > 1 && asked == app.ids(Tab::Rules));
    assert!(drawn(&app, &hub, 80, 24).contains("Reading…"));
    // Under way: not asked twice, nor again within ten seconds, unless `r` says so.
    assert!(to_ask(&mut app).is_empty());
    took(&mut app, &asked[1], Ok(plain(&asked[1])));
    assert!(to_ask(&mut app).is_empty());
    keys(&mut app, &hub, "r").await;
    assert_eq!(to_ask(&mut app), [asked[1].clone()]);
    // One that cannot be read says why, and the others stay.
    let why = format!("no repository of {} is connected on the hub", asked[0]);
    took(&mut app, &asked[0], Err(refused(404, &why)));
    let shown = flat_screen(&app, &hub);
    assert!(shown.contains(&format!("Cannot be read: {why}")), "{shown}");
    assert!(shown.contains("You, for what a user sees"), "{shown}");
    // A new project does not wait for the ten seconds of the others.
    app.goals.projects.push("new".into());
    assert_eq!(to_ask(&mut app), ["new"]);
    // Nothing is asked from another tab.
    app.rules.again();
    keys(&mut app, &hub, "4").await;
    assert!(to_ask(&mut app).is_empty());
}

#[tokio::test]
async fn the_row_and_the_words_below_fit_both_sizes() {
    let (mut app, hub, asked) = on_rules().await;
    took(&mut app, &asked[0], Ok(plain(&asked[0])));
    for (w, h) in SIZES {
        let shown = drawn(&app, &hub, w, h);
        for want in [
            "What a repository says itself is not read",
            "Who says yes to a merge: Ask me about what a user sees. Set in: Your settings",
            "Reviewer Opus, from the repository",
            "Enter all its rules",
        ] {
            assert!(shown.contains(want), "{want:?} at {w}:\n{shown}");
        }
        // Two cells between the columns where there is room.
        let columns = match w >= 120 {
            false => [
                "WHAT A USER SEES DEPLOY    TEST SERVER",
                "You, for what a user sees You              You       Goal lead",
            ],
            true => [
                "WHAT A USER SEES  DEPLOY     TEST SERVER  PROJECT LEAD",
                "You, for what a user sees  You               You        Goal lead    checkout-lead",
            ],
        };
        for want in columns {
            assert!(shown.contains(want), "{want:?} at {w}:\n{shown}");
        }
        assert_eq!(shown.contains("PROJECT LEAD"), w >= 120, "{shown}");
        assert_eq!(shown.contains("Project lead: checkout-lead"), w < 120);
    }
    for (w, h) in [(20, 8), (30, 10), (40, 12)] {
        drawn(&app, &hub, w, h);
        keys(&mut app, &hub, "⏎").await;
        drawn(&app, &hub, w, h);
        keys(&mut app, &hub, "⎋").await;
    }
}

/// Only one that parses and has no keys is an older hub's: "update it" would be wrong here.
#[tokio::test]
async fn an_answer_of_another_shape_cannot_be_read() {
    let (mut app, hub, asked) = on_rules().await;
    let mut later = plain(&asked[0]);
    later["rows"] = json!({"user_sees": "You"});
    took(&mut app, &asked[0], Ok(later));
    took(&mut app, &asked[1], Ok(plain(&asked[1])));
    let shown = flat_screen(&app, &hub);
    let why = "Cannot be read: the hub's answer has a shape this app does not know";
    assert!(shown.contains(why), "{shown}");
    assert!(!shown.contains("older"), "{shown}");
    assert!(shown.contains("You, for what a user sees"), "{shown}");
}

/// Below 80 columns the other columns go, the last first; `Enter` has them all.
#[tokio::test]
async fn a_narrow_screen_still_names_every_project() {
    let (mut app, hub, asked) = on_rules().await;
    for project in &asked {
        took(&mut app, project, Ok(plain(project)));
    }
    for (w, last) in [
        (80, "TEST SERVER"),
        (72, "DEPLOY"),
        (66, "DEPLOY"),
        (60, "WHAT A USER SEES"),
        (50, "MERGE"),
        (40, "MERGE"),
        (30, "PROJECT"),
    ] {
        let shown = drawn(&app, &hub, w, 24);
        let mut lines = shown.lines().skip_while(|l| !l.contains("PROJECT"));
        let head = lines.next().unwrap();
        assert!(head.trim_end().ends_with(last), "{w}: {head:?}");
        for (project, line) in asked.iter().zip(lines) {
            let name: String = project.chars().take(9).collect();
            assert!(line.contains(&name), "{project} at {w}:\n{shown}");
        }
    }
}

#[tokio::test]
async fn every_merge_mode_has_its_words_and_an_unknown_one_its_own() {
    let (mut app, hub, asked) = on_rules().await;
    for (word, cell, label) in [
        ("ask", "You, each one", "Ask me every time"),
        (
            "visible",
            "You, for what a user sees",
            "Ask me about what a user sees",
        ),
        ("leads", "Goal lead", "Leads decide"),
        ("never", "People, not the fleet", "The fleet does not merge"),
        ("quorum", "quorum", "quorum"),
    ] {
        let mut got = plain(&asked[0]);
        got["mode"] = json!({"word": word, "from": "repository"});
        took(&mut app, &asked[0], Ok(got));
        let shown = drawn(&app, &hub, 80, 24);
        let row = format!("{cell:<25} You ");
        assert!(shown.contains(&row), "{row:?}\n{shown}");
        let said = format!("merge: {label}. Set in: Repository");
        assert!(shown.contains(&said), "{said:?}\n{shown}");
    }
    let mut got = plain(&asked[0]);
    got.as_object_mut().unwrap().remove("mode");
    took(&mut app, &asked[0], Ok(got));
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("Who says yes to a merge: Not set"),
        "{shown}"
    );
}

/// Every word of a Save, a source and an asked mode, on the screen and in the board's own code.
#[tokio::test]
async fn what_became_of_a_save_is_said_in_the_boards_words() {
    let page = [
        include_str!("../../../web/src/tabs/Rules.tsx"),
        include_str!("../../../web/src/tabs/RulesTable.tsx"),
    ]
    .concat();
    let (mut app, hub, asked) = on_rules().await;
    // Between the pieces the board has the pull request or its choice of words.
    let cases: [(&str, bool, bool, &[&str]); 9] = [
        (
            "open",
            false,
            false,
            &[
                "Saved. ",
                "The goal lead decides",
                " merges. Nothing for you to do.",
            ],
        ),
        ("open", true, false, &["Saved. Merge "]),
        (
            "open",
            false,
            true,
            &[
                "Saved. It holds now; ",
                " puts it in the repository. Nothing for you to do.",
            ],
        ),
        (
            "open",
            true,
            true,
            &[" puts it in the repository once you merge it."],
        ),
        (
            "moved",
            false,
            false,
            &[
                " changed after your yes. It waits for your yes again: ",
                "press Change to save again",
            ],
        ),
        (
            "moved",
            true,
            false,
            &[" changed after your yes. Look at it before you merge it."],
        ),
        ("closed", false, false, &[" was closed. Nothing changed; "]),
        (
            "closed",
            false,
            true,
            &[" was closed. The rule still holds here; the repository’s file does not say it."],
        ),
        (
            "merged",
            false,
            false,
            &[" is merged. It holds in a minute."],
        ),
    ];
    for (is, mine, holds, said) in cases {
        let mut got = plain(&asked[0]);
        got["writes"] = true.into();
        got["rows"][2]["waits"] = waits("lead", is, mine, holds);
        took(&mut app, &asked[0], Ok(got));
        let list = flat_screen(&app, &hub);
        assert!(list.contains("Deploy, rollout: "), "{list}");
        keys(&mut app, &hub, "⏎").await;
        let Mode::Output(out, _) = &app.mode else {
            panic!("not open")
        };
        let whole = out.text.split_whitespace().collect::<Vec<_>>().join(" ");
        for piece in said {
            assert!(page.contains(piece), "the board does not say {piece:?}");
            for shown in [&list, &whole] {
                assert!(shown.contains(piece.trim()), "{is} {piece:?}\n{shown}");
            }
        }
        assert!(list.contains("ull request #142"), "{list}");
        keys(&mut app, &hub, "⎋").await;
    }
    let mut got = plain(&asked[0]);
    got["asked"] = "leads".into();
    got["waits"] = waits("leads", "open", false, false);
    for (writes, so) in [
        (false, "yours holds"),
        (true, "it is off until you say yes"),
    ] {
        got["writes"] = writes.into();
        took(&mut app, &asked[0], Ok(got.clone()));
        let shown = flat_screen(&app, &hub);
        let asks = "The repository asks for “Leads decide”. That is softer than your setting, so ";
        assert!(shown.contains(&format!("{asks}{so}.")), "{shown}");
        assert!(shown.contains("The new rule holds once pull request #142 merges."));
        assert_eq!(shown.contains("these are the defaults"), !writes);
        assert!(page.contains(so));
    }
    for (source, from) in [
        ("Your settings", "from your settings"),
        ("Repository", "from the repository"),
        (
            "Repository, waits for your yes",
            "from the repository, waits for your yes",
        ),
    ] {
        got["rows"][1]["source"] = source.into();
        took(&mut app, &asked[0], Ok(got.clone()));
        keys(&mut app, &hub, "⏎").await;
        let shown = drawn(&app, &hub, 80, 40);
        assert!(shown.contains(&format!("│  {from} ")), "{shown}");
        assert!(page.contains(&format!("'{source}'")) || page.contains(&format!("{source}: '")));
        assert!(page.contains(&format!("'{from}'")));
        keys(&mut app, &hub, "⎋").await;
    }
    for word in [
        "You, each one",
        "You, for what a user sees",
        "Goal lead",
        "People, not the fleet",
        "Not set",
        "Nobody",
        "Cannot be read",
        "Reading…",
        "Who says yes to a merge",
        "Ask me every time",
        "Ask me about what a user sees",
        "Leads decide",
        "The fleet does not merge",
        "Set in: ",
        "The new rule holds",
        "You decide again",
        "Who decides: these are the defaults. What a repository says itself is not read yet.",
        "This hub is older than the Rules screen",
        "Update it to see them.",
        "No project yet",
        "Every project with a goal or open work shows here.",
    ] {
        assert!(page.contains(word), "the board does not say {word:?}");
    }
}

#[tokio::test]
async fn where_there_is_none_the_list_says_why_once() {
    let (_, hub, asked) = on_rules().await;
    let mut older = plain("shop");
    for row in older["rows"].as_array_mut().unwrap() {
        row.as_object_mut().unwrap().remove("key");
    }
    let older_hub = "This hub is older than the Rules screen. Update it to see them.";
    let not_shared = "only the shared token answers the board";
    let away = || Err(anyhow::anyhow!("connection refused"));
    type Got<'a> = &'a dyn Fn() -> Result<Value>;
    let cases: [(Got, &str); 5] = [
        (&|| Ok(older.clone()), older_hub),
        (&|| Err(refused(404, "")), older_hub),
        (
            &|| Err(refused(403, not_shared)),
            "Cannot be read: only the shared token answers the board",
        ),
        (&away, "Not known: the fleet cannot be read."),
        (
            &|| Err(refused(504, "")),
            "Not known: the fleet cannot be read.",
        ),
    ];
    for (got, want) in cases {
        let (mut app, ..) = on_rules().await;
        for project in &asked {
            took(&mut app, project, got());
        }
        let shown = drawn(&app, &hub, 80, 24);
        assert_eq!(shown.matches(want).count(), 1, "{want}\n{shown}");
        assert!(app.ids(Tab::Rules).is_empty() && !shown.contains("PROJECT"));
        // The hub is updated or back: the list is there, with a row chosen.
        app.rules.again();
        assert_eq!(to_ask(&mut app), asked);
        for project in &asked {
            took(&mut app, project, Ok(plain(project)));
        }
        assert_eq!(app.tables[Tab::Rules as usize].selected(), Some(0));
        // What was read stays while the hub is away, a proxy's word for it too.
        for gone in [away(), Err(refused(502, "")), Err(refused(503, ""))] {
            took(&mut app, &asked[0], gone);
            let shown = drawn(&app, &hub, 80, 24);
            assert!(shown.contains("You, for what a user sees"), "{shown}");
            assert!(!shown.contains("Cannot be read"), "{shown}");
        }
        // The hub's own error has words, and they are shown.
        took(&mut app, &asked[0], Err(refused(500, "the file is broken")));
        let shown = drawn(&app, &hub, 80, 24);
        assert!(
            shown.contains("Cannot be read: the file is broken"),
            "{shown}"
        );
    }
    let hub = Hub::new(State::default());
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    keys(&mut app, &hub, "5").await;
    assert!(to_ask(&mut app).is_empty());
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("No project yet. Every project with a goal or open work shows here."));
}

#[tokio::test]
async fn the_keys_lead_on_and_none_writes() {
    let (mut app, hub, asked) = on_rules().await;
    let at = |app: &App| app.note.as_ref().map(|n| n.0.clone()).unwrap_or_default();
    keys(&mut app, &hub, "⏎").await;
    assert_eq!(at(&app), "Not read yet.");
    assert!(!footer(&app, "studio", 80).to_string().contains("Enter"));
    let mut got = plain(&asked[0]);
    got["writes"] = true.into();
    took(&mut app, &asked[0], Ok(got.clone()));
    assert_eq!(
        footer(&app, "studio", 80).to_string(),
        "Enter all its rules   p lead's pane   o on the board   ? all keys   q quit"
    );
    for (key, want) in [
        ("g", "The goals of a project are in 2 Goals."),
        ("t", "The tasks of a project are in 4 Tasks."),
    ] {
        keys(&mut app, &hub, key).await;
        assert_eq!(at(&app), want);
    }
    keys(&mut app, &hub, "o").await;
    let page = hub[0].pages.lock().unwrap().pop().unwrap();
    assert_eq!(page, format!("http://127.0.0.1:7710/#rules/{}", asked[0]));
    got.as_object_mut().unwrap().remove("projectLead");
    took(&mut app, &asked[0], Ok(got.clone()));
    keys(&mut app, &hub, "p").await;
    assert_eq!(at(&app), "This project has no pane.");
    assert!(drawn(&app, &hub, 80, 24).contains("Project lead: Nobody"));
    got["projectLead"] = json!({"agent": agent("old-lead"), "gone": true});
    took(&mut app, &asked[0], Ok(got));
    assert!(drawn(&app, &hub, 80, 24).contains("Project lead: old-lead, gone"));
    // No letter but the general ones opens a field or a question here.
    for c in ('a'..='z')
        .chain('A'..='Z')
        .filter(|c| !"qcSO".contains(*c))
    {
        app.turn(Tab::Rules);
        keys(&mut app, &hub, &c.to_string()).await;
        assert!(matches!(app.mode, Mode::Normal), "{c}");
    }
    assert!(hub[0].got.lock().unwrap().is_empty());
}

/// Over the hub's own route, by the client the terminal has.
#[tokio::test]
async fn the_hub_refuses_a_project_with_no_repository_by_its_name() {
    let hub = super::merge_yes::Real::new().await;
    let (mut app, screen, asked) = on_rules().await;
    let got = hub[0].rules("shop & co").await;
    took(&mut app, &asked[0], got);
    let shown = flat_screen(&app, &screen);
    let want = "Cannot be read: no repository of shop & co is connected on the hub";
    assert!(shown.contains(want), "{shown}");
}
