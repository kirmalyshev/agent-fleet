//! From a row to what belongs to it, and back.

use super::goals::with_goals;
use super::inbox::step;
use super::inbox::*;
use super::*;
use question::Step as At;

fn note(app: &App) -> &str {
    app.fresh_note().unwrap_or_default()
}

/// Every key on every list: it goes there, or says in a sentence that there is nothing.
#[tokio::test]
async fn every_list_takes_the_four_keys() {
    let (mut app, hub) = with_goals().await;
    let found = |s: &str| crate::doctor::finding("hung", s, "detail".into());
    app.found = vec![found(&agent("checkout-lead")), found("studio:1")];
    for (tab, name) in TABS {
        for at in 0..app.ids(tab).len().max(1) {
            for c in "gpto".chars() {
                app.turn(tab);
                app.note = None;
                app.tables[tab as usize].select(Some(at));
                let was = app.chosen();
                keys(&mut app, &hub, &c.to_string()).await;
                let went = !app.back.is_empty();
                assert!(
                    went != app.note.is_some(),
                    "{name} {at} {c}: {}",
                    note(&app)
                );
                assert!(matches!(app.mode, Mode::Normal) && app.open.is_none());
                keys(&mut app, &hub, "⎋").await;
                assert!(app.tab == tab && app.chosen() == was, "{name} {at} {c}");
            }
        }
    }
}

#[tokio::test]
async fn a_row_leads_to_its_goal_and_its_task_and_esc_back_step_by_step() {
    let (mut app, hub) = with_goals().await;
    let guest = id_of(&app.state, "May a guest order without an address?");
    assert!(app.choose(Tab::Inbox, &guest));
    keys(&mut app, &hub, "g").await;
    assert!(app.tab == Tab::Goals && app.chosen().as_deref() == Some("goal:one-page"));
    keys(&mut app, &hub, "t").await;
    assert!(app.tab == Tab::Tasks);
    // Of this goal alone, and it says so on any height.
    assert_eq!(app.rows(), 3);
    for h in [10, 24, 40] {
        let shown = drawn(&app, &hub, 80, h);
        assert!(
            shown.contains(" For: A customer can pay on one page"),
            "{shown}"
        );
    }
    keys(&mut app, &hub, "↓").await;
    let second = app.chosen();
    keys(&mut app, &hub, "p").await;
    assert!(note(&app).contains("herdr session"), "{}", note(&app));
    keys(&mut app, &hub, "g⎋").await;
    assert!(app.tab == Tab::Tasks && app.chosen() == second && app.rows() == 3);
    // A refresh in between changes nothing of the way back.
    refresh(&mut app, &hub).await;
    keys(&mut app, &hub, "⎋").await;
    assert!(app.tab == Tab::Goals && app.chosen().as_deref() == Some("goal:one-page"));
    keys(&mut app, &hub, "⎋").await;
    assert!(app.tab == Tab::Inbox && app.chosen() == Some(guest));
    keys(&mut app, &hub, "⎋").await;
    assert!(
        app.tab == Tab::Inbox,
        "with nothing to go back to, Esc does nothing"
    );
}

#[tokio::test]
async fn enter_on_a_goal_lists_its_questions_alone() {
    let (mut app, hub) = with_goals().await;
    app.tab = Tab::Goals;
    assert!(app.choose(Tab::Goals, "goal:find"));
    keys(&mut app, &hub, "⏎").await;
    assert!(app.tab == Tab::Inbox && app.rows() == 2);
    // The number is of all that waits.
    assert!(drawn(&app, &hub, 80, 24).contains(" 1 Inbox 8 "));
    // What the goal itself asks opens nothing here.
    keys(&mut app, &hub, "⏎").await;
    assert_eq!(note(&app), "Answer it on the board: o");
    assert!(app.tab == Tab::Inbox && app.back.len() == 1);
    keys(&mut app, &hub, "⎋").await;
    assert_eq!(app.chosen().as_deref(), Some("goal:find"));

    assert!(app.choose(Tab::Goals, "goal:returns"));
    keys(&mut app, &hub, "⏎").await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("No question of this goal waits for you."),
        "{shown}"
    );
    assert!(shown.contains(" For: Returns work"), "{shown}");
    keys(&mut app, &hub, "⎋t").await;
    assert!(drawn(&app, &hub, 80, 24).contains("This goal has no open task."));
    keys(&mut app, &hub, "⎋").await;
    assert_eq!(app.chosen().as_deref(), Some("goal:returns"));
    // Another tab by its number shows all again.
    keys(&mut app, &hub, "t4").await;
    assert!(app.of.is_none() && app.back.is_empty() && app.rows() > 0);
}

/// An open question and typed words outlast every way out of it and back.
#[tokio::test]
async fn an_open_question_and_its_words_wait_for_the_way_back() {
    let (mut app, hub) = with_goals().await;
    keys(&mut app, &hub, "⏎w").await;
    // While one writes, the four are letters.
    keys(&mut app, &hub, "gpto").await;
    let o = app.open.as_ref().unwrap();
    assert!(o.words == "gpto" && matches!(o.step, At::Writing(_)));
    keys(&mut app, &hub, "⎋").await;
    for (there, tab) in [("g", Tab::Goals), ("t", Tab::Tasks)] {
        keys(&mut app, &hub, there).await;
        assert!(app.open.is_none() && app.tab == tab, "{there}");
        refresh(&mut app, &hub).await;
        keys(&mut app, &hub, "⎋").await;
        let o = app.open.as_ref().expect("the question again");
        assert_eq!(
            (o.item.ask.question.as_str(), o.words.as_str()),
            (PLAN, "gpto")
        );
        assert_eq!(o.step, At::Reading);
    }
    // Through its own goal's questions into the same one, and by a number out of it all.
    keys(&mut app, &hub, "g⏎⏎").await;
    assert_eq!(app.open.as_ref().unwrap().words, "gpto");
    keys(&mut app, &hub, "g1").await;
    assert!(app.back.is_empty());
    let plan = id_of(&app.state, PLAN);
    assert!(app.choose(Tab::Inbox, &plan));
    keys(&mut app, &hub, "⏎").await;
    assert_eq!(app.open.as_ref().unwrap().words, "gpto");
    // Asked back, a letter is still "any other key": nothing goes out and nothing is left.
    keys(&mut app, &hub, "1g").await;
    assert_eq!(step(&app), &At::Reading);
    keys(&mut app, &hub, "1y").await;
    keys(&mut app, &hub, "g").await;
    assert!(
        matches!(step(&app), At::Sending(_)),
        "on its way, no key moves it"
    );
    send(&mut app, &hub).await;
    keys(&mut app, &hub, "g⎋").await;
    assert!(matches!(step(&app), At::Sent(_)));
}

#[tokio::test]
async fn where_there_is_none_it_says_so() {
    let (mut app, hub) = with_goals().await;
    let button = id_of(&app.state, BUTTON);
    assert!(app.choose(Tab::Inbox, &button));
    for open in ["", "⏎"] {
        keys(&mut app, &hub, open).await;
        for (c, want) in [
            ("g", "This question has no goal."),
            ("t", "This question has no task."),
        ] {
            keys(&mut app, &hub, c).await;
            let shown = drawn(&app, &hub, 80, 24);
            assert!(shown.contains(want), "{shown}");
        }
    }
    keys(&mut app, &hub, "⎋2").await;
    assert!(app.choose(Tab::Goals, "goal:returns"));
    keys(&mut app, &hub, "p").await;
    assert_eq!(note(&app), "Nobody leads this goal, so it has no pane.");
    assert!(app.choose(Tab::Goals, "goal:never-down"));
    keys(&mut app, &hub, "p").await;
    assert_eq!(note(&app), "release-lead is not up, so it has no pane.");
}

#[tokio::test]
async fn o_opens_the_plain_address_or_shows_it_whole() {
    let (mut app, hub) = with_goals().await;
    let plan = id_of(&app.state, PLAN);
    assert!(app.choose(Tab::Inbox, &plan));
    keys(&mut app, &hub, "o").await;
    let address = format!("http://127.0.0.1:7710/#inbox/{plan}");
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("No browser opens here."), "{shown}");
    assert!(shown.contains(&address), "whole on one line\n{shown}");

    *hub[0].browser.lock().unwrap() = Some(true);
    for (tab, id, end) in [
        (Tab::Goals, "goal:fast".to_string(), "goals/goal:fast"),
        (
            Tab::Tasks,
            "task:shop/10".into(),
            "tasks/q=task%3Ashop%2F10",
        ),
        (Tab::Agents, agent("coordinator"), "panes/coordinator"),
        (
            Tab::Agents,
            agent("prices-lead"),
            "panes/agent%3Astudio%2Fshop%2Fprices-lead",
        ),
    ] {
        app.turn(tab);
        assert!(app.choose(tab, &id));
        keys(&mut app, &hub, "o").await;
        let last = hub[0].pages.lock().unwrap().last().unwrap().clone();
        assert_eq!(last, format!("http://127.0.0.1:7710/#{end}"));
        opened(&mut app);
        assert!(note(&app).starts_with("Opening ") && app.opening.is_none());
    }
    // A browser that fails: the address stays to be copied.
    *hub[0].browser.lock().unwrap() = Some(false);
    keys(&mut app, &hub, "o").await;
    opened(&mut app);
    assert!(note(&app).starts_with("No browser took it. The address: http"));
}

/// The keys of before: none of them does something else at once.
#[tokio::test]
async fn an_old_key_never_acts() {
    let (mut app, hub) = with_goals().await;
    for (tab, old) in [(Tab::Agents, "tf"), (Tab::Tasks, "pP"), (Tab::Inbox, "o")] {
        for c in old.chars() {
            app.turn(tab);
            app.tables[tab as usize].select(Some(0));
            keys(&mut app, &hub, &c.to_string()).await;
            assert!(matches!(app.mode, Mode::Normal), "{c}");
            assert!(app.jobs.is_empty());
        }
    }
}
