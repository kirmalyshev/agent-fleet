//! The goals, their marks and what they ask of the person, on invented ones.

use super::inbox::*;
use super::*;
use crate::event::{
    Actor, ActorKind, AgentRole, BOARD_ACTOR, BlockerRaised, Event, GoalAccepted,
    GoalChangeProposed, GoalCloseProposed, GoalConfirmed, GoalCreated, GoalGiven, GoalSaid,
    GoalWaitAdded, Level, TaskAssigned, TaskCreated, TaskGoalSet,
};

const DAY: i64 = 24 * 60;

struct Log(Vec<Event>);

impl Log {
    fn say(&mut self, by: &str, minutes: i64, body: Known, task: Option<&str>) {
        let mut e = event(by, minutes, body, task);
        if by == BOARD_ACTOR {
            e.actor = Actor {
                kind: ActorKind::Human,
                id: by.into(),
            };
        }
        self.0.push(e);
    }

    /// A goal the person said yes to; `lead` answers for it.
    fn goal(&mut self, name: &str, project: &str, text: &str, lead: Option<&str>, minutes: i64) {
        let goal = format!("goal:{name}");
        let created = GoalCreated {
            goal: goal.clone(),
            project: project.into(),
            text: text.into(),
            known: Some("an order goes through on a phone in under a minute.".into()),
            proposed: false,
        };
        self.say("coordinator", minutes, Known::GoalCreated(created), None);
        let yes = GoalAccepted {
            said: None,
            goal: goal.clone(),
            version: 1,
        };
        self.say(BOARD_ACTOR, minutes, Known::GoalAccepted(yes), None);
        if let Some(lead) = lead {
            let role = AgentRole {
                agent: agent(lead),
                level: Some(Level::DomainLead),
                lead: None,
                domain: None,
            };
            self.say("coordinator", minutes, Known::AgentRole(role), None);
            let given = GoalGiven {
                goal: goal.clone(),
                lead: agent(lead),
            };
            self.say("coordinator", minutes, Known::GoalGiven(given), None);
            let version = 1;
            let confirmed = GoalConfirmed { goal, version };
            self.say(lead, minutes, Known::GoalConfirmed(confirmed), None);
        }
    }

    fn task(&mut self, goal: &str, id: &str, title: &str, stands: &str) {
        let t = Some(id);
        let created = TaskCreated {
            title: title.into(),
            url: None,
        };
        self.say("coordinator", 100, Known::TaskCreated(created), t);
        let on = TaskGoalSet {
            goal: Some(format!("goal:{goal}")),
        };
        self.say("coordinator", 100, Known::TaskGoalSet(on), t);
        let body = match stands {
            "work" => Known::TaskAssigned(TaskAssigned {
                agent: agent("checkout-lead"),
                lead: None,
                expect: None,
            }),
            "blocked" => Known::BlockerRaised(BlockerRaised {
                agent: None,
                what: "the rates are not known".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }),
            "done" => Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
            "failed" => Known::TaskState(TaskStateChanged {
                state: TaskState::Failed,
                reason: None,
            }),
            _ => return,
        };
        self.say("coordinator", 90, body, t);
    }
}

/// `inbox::events` and six goals of two projects: one asks to be closed, one has no lead, one a
/// lead that is gone, one does not move, one has a wait on the person, one asks for new words.
pub(super) fn goal_events() -> Vec<Event> {
    let mut l = Log(events());
    l.goal(
        "one-page",
        "storefront",
        "A customer can pay on one page, without an account and without going back.",
        Some("checkout-lead"),
        2 * DAY,
    );
    for n in 0..9 {
        l.task("one-page", &format!("task:shop/{n}"), "A step", "done");
    }
    l.task("one-page", "task:shop/10", "Card field", "work");
    l.task("one-page", "task:shop/11", "Guest order", "work");
    l.task(
        "one-page",
        "task:shop/12",
        "Tax rates for two countries",
        "blocked",
    );
    let question = Known::AskRaised(ask("May a guest order without an address?", &["Yes", "No"]));
    l.say("checkout-lead", 50, question, Some("task:shop/10"));
    let said = GoalSaid {
        goal: "goal:one-page".into(),
        text: "Address, delivery and card are on one page now.".into(),
    };
    l.say("checkout-lead", 120, Known::GoalSaid(said), None);

    let fast = "Product pages open in under a second on a phone with a slow connection.";
    l.goal("fast", "storefront", fast, Some("search-lead"), 2 * DAY);
    let close = GoalCloseProposed {
        goal: "goal:fast".into(),
        version: 1,
        reached: vec!["0.8 s in the slowest of 200 tries".into()],
        left: None,
    };
    l.say("search-lead", 300, Known::GoalCloseProposed(close), None);

    let returns = "Returns work without writing to support.";
    l.goal("returns", "storefront", returns, None, DAY);
    let up = "The site is never down for a release.";
    l.goal("never-down", "storefront", up, Some("release-lead"), DAY);
    let see = "Someone who cannot see can buy without help.";
    l.goal("see", "storefront", see, Some("prices-lead"), 6 * DAY);

    let find = "A customer finds a product even with a spelling mistake.";
    l.goal("find", "search", find, Some("search-lead"), DAY);
    let wait = GoalWaitAdded {
        goal: "goal:find".into(),
        what: "the word list from the shop floor".into(),
        on: "operator".into(),
        pr: None,
        since: None,
    };
    l.say("search-lead", 200, Known::GoalWaitAdded(wait), None);
    let words = GoalChangeProposed {
        goal: "goal:find".into(),
        on: 1,
        text: Some("A customer finds a product in any of three languages.".into()),
        known: None,
        again: None,
        why: "two of three shops need it".into(),
    };
    l.say("search-lead", 190, Known::GoalChangeProposed(words), None);
    l.0
}

pub(super) async fn with_goals() -> (App, [Hub; 1]) {
    let hub = Hub::new(with_agents(State::fold(&goal_events())));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    (app, hub)
}

fn goal_row<'a>(app: &'a App, name: &str) -> &'a GoalRow {
    let id = format!("goal:{name}");
    app.goals.rows.iter().find(|g| g.id == id).expect("a goal")
}

#[tokio::test]
async fn the_goals_say_who_leads_how_far_and_if_they_move() {
    let (mut app, hub) = with_goals().await;
    app.tab = Tab::Goals;
    assert!(app.choose(Tab::Goals, "goal:one-page"));
    for (w, h) in SIZES {
        let shown = drawn(&app, &hub, w, h);
        for want in [
            "GOAL",
            "  storefront\n",
            "  search\n",
            "› A customer can pay on one page",
            "9 of 12",
            "nobody",
            "gone",
            "no task",
            "A customer can pay on one page, without an account",
            "Reached when: an order goes through on a phone in under a minute.",
            "1 waits for you · 2 in work · 1 blocked: Tax rates for two countries",
            "checkout-lead, 2h ago: “Address, delivery and card",
            "L another lead",
        ] {
            assert!(shown.contains(want), "{w}x{h} lacks {want:?}\n{shown}");
        }
    }
    assert!(app.choose(Tab::Goals, "goal:see"));
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("It has not moved for 6d."), "{shown}");
    assert!(app.choose(Tab::Goals, "goal:never-down"));
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Its lead release-lead is gone."), "{shown}");
    assert!(app.choose(Tab::Goals, "goal:returns"));
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Nobody leads it."), "{shown}");
}

/// The numbers are the state's own, and the top line, the tab and the board have the same one.
#[tokio::test]
async fn a_goal_that_waits_counts_once_everywhere() {
    let (app, hub) = with_goals().await;
    let s = &app.state;
    // Five questions, a goal called reached, a wait and new words.
    assert_eq!((s.waits_for_operator(), app.goals.waits), (8, 8));
    for g in &app.goals.rows {
        let c = s.goal_counts(&g.id);
        assert_eq!((g.done, g.in_work), (c.done, c.in_work), "{}", g.id);
        assert_eq!(g.blocked.len(), c.blocked, "{}", g.id);
        assert_eq!(g.waits, s.goal_waits_for_operator(&g.id), "{}", g.id);
    }
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.starts_with("8 wait for you · 1 goal does not move"),
        "{shown}"
    );
    assert!(shown.contains(" 1 Inbox 8 "), "{shown}");
    // An answer that was pressed no longer waits for the person, though its Undo runs.
    answer_plan(&hub, "Yearly first — the saving is shown next to the price");
    let after = goals_of(&hub[0].state.lock().unwrap(), Utc::now());
    assert_eq!(after.waits, 7);
}

/// What waits first, then what needs a look, then what moved last; by project.
#[tokio::test]
async fn the_goals_stand_in_the_boards_order() {
    let (app, _) = with_goals().await;
    let ids: Vec<&str> = app.goals.rows.iter().map(|g| &g.id[5..]).collect();
    let at = |name| ids.iter().position(|i| *i == name).unwrap();
    assert!(at("one-page") < at("returns") && at("fast") < at("returns"));
    assert!(at("returns") < at("see"), "{ids:?}");
    for (i, g) in app.goals.rows.iter().enumerate() {
        let first = app.goals.rows.iter().position(|o| o.project == g.project);
        let apart = app.goals.rows[first.unwrap()..i].iter();
        assert!(apart.into_iter().all(|o| o.project == g.project), "{ids:?}");
    }
}

#[tokio::test]
async fn what_a_goal_asks_stands_in_the_inbox_before_the_answered() {
    let (mut app, hub) = with_goals().await;
    answer_plan(&hub, "Yearly first — the saving is shown next to the price");
    refresh(&mut app, &hub).await;
    let groups: Vec<_> = entries(&app).iter().map(Entry::group).collect();
    let want = [&["Questions"; 4][..], &["Goals"; 3], &["Answered"]].concat();
    assert_eq!(groups, want);
    let shown = drawn(&app, &hub, 120, 40);
    let find = |w: &str| {
        shown
            .find(w)
            .unwrap_or_else(|| panic!("lacks {w}\n{shown}"))
    };
    assert!(find("  Questions\n") < find("  Goals\n") && find("  Goals\n") < find("  Answered\n"));
    let shown = drawn(&app, &hub, 80, 24);
    // The end stands even where the goal is cut.
    assert!(shown.contains("…: reached?"), "{shown}");
    for (what, wants) in [
        ("goal:fast close", "Is it reached? search-lead says yes."),
        ("goal:fast close", "- 0.8 s in the slowest of 200 tries"),
        ("goal:find change", "new words: “A customer finds a product"),
        ("goal:find change", "Why: two of three shops need it"),
    ] {
        assert!(app.choose(Tab::Inbox, what), "{what}");
        let shown = drawn(&app, &hub, 80, 40);
        assert!(shown.contains(wants), "{what} lacks {wants}\n{shown}");
    }
    let wait = app.goals.asks.iter().find(|a| {
        let id = a.id.strip_prefix("goal:find ");
        id.is_some_and(|w| w != "change")
    });
    let wait = wait.expect("the wait").id.clone();
    assert!(app.choose(Tab::Inbox, &wait));
    let shown = drawn(&app, &hub, 80, 40);
    assert!(shown.contains("Waits for you: the word list from the shop floor"));
}

/// The names between the rows are no rows: every key that moves lands on a real one, and a
/// refresh keeps the choice on it.
#[tokio::test]
async fn a_name_between_the_rows_is_never_chosen() {
    let (mut app, hub) = with_goals().await;
    for tab in [Tab::Inbox, Tab::Goals] {
        app.tab = tab;
        app.tables[tab as usize].select(Some(0));
        let names: Vec<String> = groups(&app).into_iter().map(|(_, n)| n).collect();
        assert!(names.len() >= 2, "{names:?}");
        let n = app.rows();
        let moves = [
            KeyCode::Down,
            KeyCode::PageDown,
            KeyCode::PageUp,
            KeyCode::Up,
        ];
        for code in (0..n).flat_map(|_| moves).chain(vec![KeyCode::Down; n]) {
            assert!(press(&mut app, &hub, code).await);
            let shown = drawn(&app, &hub, 80, 24);
            let row = shown.lines().find(|l| l.starts_with("› ")).expect("a row");
            let row = row.trim_start_matches("› ").to_string();
            assert!(!names.contains(&row), "{row}");
            let chosen = app.chosen();
            refresh(&mut app, &hub).await;
            assert_eq!(app.chosen(), chosen);
            // The row on the screen is the one the keys act on.
            if tab == Tab::Goals {
                let g = goal_row(&app, &chosen.unwrap()[5..]);
                assert!(row.starts_with(&g.text[..20]), "{row}");
            }
        }
    }
}

#[tokio::test]
async fn l_gives_the_goal_with_a_command_the_cli_parses() {
    let (mut app, hub) = with_goals().await;
    app.tab = Tab::Goals;
    assert!(app.choose(Tab::Goals, "goal:returns"));
    keys(&mut app, &hub, "L").await;
    let args = line(&app, "checkout-lead");
    assert_eq!(args.join(" "), "goal give goal:returns checkout-lead");
    let argv = std::iter::once("agent-fleet".to_string()).chain(args);
    assert!(crate::Cli::try_parse_from(argv).is_ok());
    // The leads who are up stand over the keys, and Tab knows only these.
    let shown = drawn(&app, &hub, 120, 40);
    let who = "\nType who leads it: checkout-lead  prices-lead  search-lead   or Esc, then o: the coordinator chooses\n";
    assert!(shown.contains(who), "{shown}");
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("\nor Esc, then o: the coordinator chooses\n"),
        "{shown}"
    );
    assert!(press(&mut app, &hub, KeyCode::Tab).await);
    let typed = |app: &App| match &app.mode {
        Mode::Input(_, buf) => buf.clone(),
        _ => panic!("no line"),
    };
    assert_eq!(typed(&app), "goal give goal:returns ", "three can take it");
    keys(&mut app, &hub, "c").await;
    assert!(press(&mut app, &hub, KeyCode::Tab).await);
    assert_eq!(typed(&app), "goal give goal:returns checkout-lead ");
    // It asks before it runs.
    keys(&mut app, &hub, "⏎").await;
    assert!(matches!(app.mode, Mode::Confirm(_, Pending::Run(_))));
}

#[tokio::test]
async fn with_nothing_to_answer_the_goals_stand_below() {
    let mut l = Log(events().into_iter().take(4).collect());
    let returns = "Returns work without writing to support.";
    l.goal("returns", "shop", returns, Some("prices-lead"), 60);
    let hub = Hub::new(with_agents(State::fold(&l.0)));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    assert!(
        footer(&app, "studio", 80)
            .to_string()
            .starts_with("2 goals   ? ")
    );
    app.goals.rows[0].does_not_move = true;
    let marked = |app: &App| {
        let below = goals_below(app, Utc::now(), 80);
        let bold = |s: &&Span| s.style.add_modifier.contains(Modifier::BOLD);
        below[1].spans.iter().filter(bold).count()
    };
    assert_eq!(marked(&app), 1);
    app.goals.rows[0].lead = Lead::Nobody;
    assert_eq!(marked(&app), 2);
    refresh(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Nothing waits for you."), "{shown}");
    assert!(
        shown.contains(returns) && shown.contains("prices-lead"),
        "{shown}"
    );
}

/// A goal nobody said yes to is shown and, as on the board, not counted.
#[tokio::test]
async fn a_new_goal_is_shown_and_not_counted() {
    let mut l = Log(events().into_iter().take(4).collect());
    let created = GoalCreated {
        goal: "goal:gifts".into(),
        project: "shop".into(),
        text: "A customer can send a gift.".into(),
        known: None,
        proposed: true,
    };
    l.say("coordinator", 30, Known::GoalCreated(created), None);
    let hub = Hub::new(with_agents(State::fold(&l.0)));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    assert_eq!(app.goals.waits, 0);
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("send a gift: start it?"), "{shown}");
    assert!(
        !shown.contains("for you ·") && shown.contains(" 1 Inbox   2"),
        "{shown}"
    );
    app.tab = Tab::Goals;
    assert!(drawn(&app, &hub, 80, 24).contains("new goal"));
}

/// A narrow or low screen shows less and never ends the app.
#[tokio::test]
async fn no_screen_is_too_small_to_draw() {
    let (mut app, hub) = with_goals().await;
    {
        let now = Utc::now();
        let mut s = hub[0].state.lock().unwrap();
        let tree = serde_json::json!({"state": {"host": "mini", "path": "/work/shop/a", "repo": "/work/shop/main", "branch": "a", "head": "1f2e3d4c5b6a", "unpushed": 1, "dirty": 2, "files": [], "last_commit": now}, "since": now});
        let tree = serde_json::from_value(tree).unwrap();
        s.worktrees
            .insert(worktree_key("mini", "/work/shop/a"), tree);
        let host = serde_json::json!({"ts": now, "agents": 4, "disk_free": 1, "disk_total": 2, "machine": {"load1": 11.4, "load5": 1.0, "load15": 1.0, "cores": 12, "memory_used": 1, "memory_total": 2, "swap_used": 0, "swap_total": 0}});
        s.hosts
            .insert("mini".into(), serde_json::from_value(host).unwrap());
        let limit = serde_json::json!({"host": "mini", "name": "native", "resources": ["simulator"], "max": 1});
        let limit = serde_json::from_value(limit).unwrap();
        s.limits.insert("mini:native".into(), limit);
    }
    refresh(&mut app, &hub).await;
    let found = |kind| crate::doctor::finding(kind, "mini", "14%, not charging".into());
    app.found = vec![found("battery"), found("hung")];
    let mut ended = Vec::new();
    let mut try_all = |app: &App, hub: &[Hub; 1], what: &str| {
        for (w, h) in [(20, 8), (30, 10), (40, 12)] {
            let draws = std::panic::AssertUnwindSafe(|| drawn(app, hub, w, h));
            if std::panic::catch_unwind(draws).is_err() {
                ended.push(format!("{what} at {w}x{h}"));
            }
        }
    };
    for (tab, name) in TABS {
        app.turn(tab);
        for at in 0..app.ids(tab).len().max(1) {
            app.tables[tab as usize].select(Some(at));
            try_all(&app, &hub, &format!("{name}, row {at}"));
        }
    }
    app.turn(Tab::Goals);
    app.choose(Tab::Goals, "goal:one-page");
    keys(&mut app, &hub, "t").await;
    try_all(&app, &hub, "the tasks of a goal");
    let shown = drawn(&app, &hub, 80, 24);
    let blocked = "\nblocked: the rates are not known\n";
    assert!(shown.contains(blocked), "nobody has it: no owner\n{shown}");
    app.turn(Tab::Inbox);
    app.tables[0].select(Some(0));
    for (press, name) in [("⏎", "a question"), ("w", "own words"), ("Larger", "words")] {
        keys(&mut app, &hub, press).await;
        try_all(&app, &hub, name);
    }
    app.mode = Mode::Help;
    try_all(&app, &hub, "the help");
    let quiet = goal_events().into_iter().filter(|e| {
        let crate::event::Body::Known(k) = &e.body else {
            return true;
        };
        !matches!(
            k,
            Known::AskRaised(_)
                | Known::GoalWaitAdded(_)
                | Known::GoalCloseProposed(_)
                | Known::GoalChangeProposed(_)
        )
    });
    let hub = Hub::new(with_agents(State::fold(&quiet.collect::<Vec<_>>())));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    assert!(app.ids(Tab::Inbox).is_empty() && !app.goals.rows.is_empty());
    try_all(&app, &hub, "the empty Inbox");
    assert!(ended.is_empty(), "{ended:#?}");
}

/// The one it has is not offered again, a goal nobody said yes to has no coordinator's choice on
/// the board, and many names end in "…" on their line.
#[tokio::test]
async fn the_leads_offered_are_those_who_can_take_it() {
    let (mut app, _) = with_goals().await;
    app.turn(Tab::Goals);
    app.choose(Tab::Goals, "goal:one-page");
    let line = |app: &App, id: &str, width| {
        let g = app.goals.rows.iter().find(|g| g.id == id).unwrap();
        let lines = leads_line(app, g, width);
        lines.iter().map(Line::to_string).collect::<Vec<_>>()
    };
    let end = "or Esc, then o: the coordinator chooses";
    let two = "Type who leads it: prices-lead  search-lead";
    assert_eq!(line(&app, "goal:one-page", 80), [two, end]);
    // Typed by hand on another row, `o` would open that one.
    assert_eq!(line(&app, "goal:see", 80).len(), 1);
    app.goals.rows[0].lead = Lead::New;
    let new = app.goals.rows[0].id.clone();
    app.choose(Tab::Goals, &new);
    assert_eq!(line(&app, &new, 80).len(), 1);
    app.goals.leads = (0..20).map(|n| agent(&format!("lead-{n}"))).collect();
    let many = &line(&app, &new, 80)[0];
    assert!(many.ends_with('…') && many.chars().count() <= 80, "{many}");
}

#[tokio::test]
async fn the_last_line_goes_by_the_goal() {
    let (mut app, hub) = with_goals().await;
    app.turn(Tab::Goals);
    let foot = |app: &App| footer(app, "studio", 80).to_string();
    for (id, want) in [
        (
            "one-page",
            "Enter questions   t tasks   p lead's pane   L another lead   ? keys   q quit",
        ),
        (
            "fast",
            "o answer it on the board   p lead's pane   L another lead   ? keys   q quit",
        ),
        ("see", "p lead's pane   L another lead   ? keys   q quit"),
        (
            "returns",
            "L give to a lead   o on the board   ? keys   q quit",
        ),
        (
            "never-down",
            "L give to a lead   o on the board   ? keys   q quit",
        ),
    ] {
        assert!(app.choose(Tab::Goals, &format!("goal:{id}")));
        assert_eq!(foot(&app), want);
    }
    // From a question there is a way back, and it stands when others must go.
    let guest = id_of(&app.state, "May a guest order without an address?");
    app.turn(Tab::Inbox);
    app.choose(Tab::Inbox, &guest);
    keys(&mut app, &hub, "g").await;
    let want = "Enter questions   t tasks   p lead's pane   L another lead   Esc back   ? keys";
    assert_eq!(foot(&app), want);
    assert_eq!(footer(&app, "studio", 30).to_string(), "Esc back   ? keys");
    // A new goal waits for a yes alone.
    let new = app.at();
    app.goals.rows[new].lead = Lead::New;
    assert!(!foot(&app).contains(" lead"), "{}", foot(&app));
}

/// Its numbers count a failed task as blocked, so its list has it, and `t` leads to a row.
#[tokio::test]
async fn a_goals_failed_task_stands_on_its_list_alone() {
    let mut l = Log(goal_events());
    l.task("returns", "task:shop/70", "Print the label", "failed");
    let hub = Hub::new(with_agents(State::fold(&l.0)));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    app.turn(Tab::Goals);
    assert!(app.choose(Tab::Goals, "goal:returns"));
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("1 blocked: Print the label") && shown.contains("t tasks"),
        "{shown}"
    );
    keys(&mut app, &hub, "t").await;
    let shown = drawn(&app, &hub, 80, 24);
    let row = shown.lines().find(|l| l.starts_with('›')).unwrap();
    assert!(row.contains("shop/70") && row.contains("Failed"), "{row}");
    assert!(
        !shown.contains("d done") && !shown.contains("a assign"),
        "{shown}"
    );
    for key in ["a", "d", "x", "u", "b"] {
        keys(&mut app, &hub, key).await;
        assert!(matches!(app.mode, Mode::Normal), "{key}");
    }
    // Among all open tasks it does not stand, and a goal with no row offers no `t`.
    app.turn(Tab::Tasks);
    assert!(!app.ids(Tab::Tasks).contains(&"task:shop/70".to_string()));
    for g in &app.goals.rows {
        let of = tasks_of(&app, Some(&g.id)).len();
        assert_eq!(of, g.in_work + g.not_started + g.blocked.len(), "{}", g.id);
    }
}

/// A Chinese letter takes two cells: a name that is cut above is whole below, and columns stand.
#[tokio::test]
async fn a_wide_goal_is_measured_in_cells() {
    let mut l = Log(events());
    let text = "顾客可以在一个页面上付款而不需要注册账户也不需要返回上一页重新填写地址和银行卡信息"
        .to_string();
    l.goal("wide", "storefront", &text, Some("prices-lead"), DAY);
    let close = GoalCloseProposed {
        goal: "goal:wide".into(),
        version: 1,
        reached: vec!["tried".into()],
        left: None,
    };
    l.say("prices-lead", 30, Known::GoalCloseProposed(close), None);
    let hub = Hub::new(with_agents(State::fold(&l.0)));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    app.go(Tab::Inbox, None, Some("goal:wide".into()));
    assert!(!is_named_above(&app, 80) && is_named_above(&app, 120));
    for line in goals_below(&app, Utc::now(), 80) {
        assert!(line.width() <= 80, "{line}");
    }
    assert_eq!((cells_of("页面"), pad("页面", 6).as_str()), (4, "页面  "));
}
