//! The groups of "In order" (#3299).

use super::super::groups::name;
use super::*;

const FAR: &str = "2026-02-01T09:00:00Z";

impl Log {
    fn holds_it(&mut self, task: &str, what: &str, owner: Option<&str>, until: Option<&str>) {
        let raised = Known::BlockerRaised(BlockerRaised {
            agent: None,
            what: what.into(),
            owner: owner.map(str::to_string),
            unblocks_when: until.map(str::to_string),
            wake_at: None,
            pid: None,
            started: None,
        });
        self.say(LEAD, raised, Some(task));
    }

    fn order(&self) -> Value {
        self.board()["inOrder"].clone()
    }
}

/// Goal A with the tasks `p/1` to `p/<n>`, held by nobody.
fn with_tasks(n: usize) -> Log {
    let mut l = Log::new();
    l.goal(
        LEAD,
        "goal:sell-bread-online",
        "Bread is sold online.",
        false,
    );
    for i in 1..=n {
        l.task(&format!("task:p/{i}"), Some("goal:sell-bread-online"));
    }
    l
}

fn ids(waits: &Value) -> Vec<&str> {
    let tasks = waits["tasks"].as_array().unwrap();
    tasks.iter().map(|t| t["id"].as_str().unwrap()).collect()
}

#[test]
fn what_waits_outside_is_one_line_over_all_goals_and_work_with_none() {
    let mut l = with_tasks(3);
    l.task("task:p/none", None);
    l.holds_it(
        "task:p/1",
        "its numbers",
        Some("The bank"),
        Some("they answer"),
    );
    l.holds_it("task:p/none", "its yes", Some("the bank"), Some(FAR));
    l.holds_it("task:p/2", "a week of notes", None, Some(FAR));
    l.holds_it("task:p/3", "the plan", Some("worker"), None);
    let order = l.order();
    let outside = order["outside"].as_array().unwrap();
    assert_eq!(outside.len(), 2, "{outside:?}");

    let bank = &outside[0];
    assert_eq!(
        (&bank["kind"], &bank["who"]),
        (&json!("outside"), &json!("The bank"))
    );
    assert_eq!(
        ids(bank),
        ["task:p/1", "task:p/none"],
        "the longest wait first"
    );
    let [with_words, with_time] = [&bank["tasks"][0], &bank["tasks"][1]];
    assert_eq!(with_words["goal"], "goal:sell-bread-online");
    assert_eq!(with_words["ends"], "they answer");
    assert!(with_words.get("until").is_none() && with_words.get("looks").is_none());
    assert!(with_time.get("goal").is_none() && with_time.get("ends").is_none());
    assert_eq!(
        (&with_time["until"], &with_time["looks"]),
        (&json!(FAR), &json!("lead"))
    );

    let time = &outside[1];
    assert_eq!(time["kind"], "time");
    assert!(time.get("who").is_none());
    assert_eq!(ids(time), ["task:p/2"]);

    let own = order["goals"][0]["own"].as_array().unwrap();
    assert_eq!(own.len(), 1, "what is outside is not our own: {own:?}");
    assert_eq!(
        (&own[0]["kind"], &own[0]["who"]),
        (&json!("who"), &json!("worker"))
    );
}

#[test]
fn what_waits_for_our_own_work_is_one_line_a_reason() {
    let mut l = with_tasks(6);
    let on = Known::DepAdded(Dep {
        on: "task:p/6".into(),
    });
    l.say(LEAD, on, Some("task:p/1"));
    l.holds_it("task:p/2", "the same files", Some("task:p/6"), None);
    l.holds_it("task:p/3", "something", None, Some("Monday"));
    l.holds_it("task:p/4", "its plan", Some(WORKER), None);
    l.holds_it("task:p/5", "its review", Some("worker"), None);
    let own = l.order()["goals"][0]["own"].clone();
    let of = |kind: &str| {
        let all = own.as_array().unwrap();
        let found = all.iter().find(|w| w["kind"] == kind);
        found.unwrap_or_else(|| panic!("{kind}: {own}")).clone()
    };
    assert_eq!(own.as_array().unwrap().len(), 3);
    assert_eq!(
        ids(&of("task")),
        ["task:p/2", "task:p/1"],
        "with no time last"
    );
    assert_eq!(
        of("task")["tasks"][0]["after"],
        "Task 6",
        "the one before it"
    );
    assert_eq!(
        ids(&of("who")),
        ["task:p/4", "task:p/5"],
        "one agent, two spellings"
    );
    assert_eq!(
        of("not-said")["tasks"][0]["ends"],
        "Monday",
        "a day in words is no time"
    );
}

#[test]
fn a_wait_past_its_time_says_so_and_a_time_with_no_zone_is_words() {
    let mut l = with_tasks(2);
    l.holds_it("task:p/1", "a", Some("the bank"), Some("2026-01-05T10:30Z"));
    l.holds_it("task:p/2", "b", Some("the shop"), Some("2026-01-05 10:30"));
    let past = |l: &Log| l.order()["outside"][0]["tasks"][0].get("past").is_some();
    assert!(!past(&l));
    l.at += Duration::hours(1);
    assert!(past(&l));
    let shop = l.order()["outside"][1]["tasks"][0].clone();
    assert_eq!(shop["ends"], "2026-01-05 10:30");
    assert!(shop.get("until").is_none() && shop.get("past").is_none());
}

#[test]
fn work_says_who_is_at_it_and_who_rests() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.owned("task:p/1", "goal:a", WORKER);
    l.owned("task:p/2", "goal:a", LEAD);
    l.owned("task:p/3", "goal:a", LEAD);
    for agent in [WORKER, LEAD] {
        let turn = Known::AgentState(AgentStateChanged {
            agent: agent.into(),
            state: AgentState::Working,
            session: None,
            bg_job: None,
        });
        l.say("host:h", turn, None);
    }
    let does = |l: &Log| {
        let work = l.order()["goals"][0]["work"].clone();
        let row = |w: &Value| {
            (
                w["id"].as_str().unwrap()[7..].to_string(),
                w["does"].clone(),
                w["of"].clone(),
            )
        };
        let mut all: Vec<_> = work.as_array().unwrap().iter().map(row).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    };
    let row = |id: &str, does: &str, of: Value| (id.to_string(), json!(does), of);
    let shared = json!(2);
    assert_eq!(
        does(&l),
        [
            row("1", "works", Value::Null),
            row("2", "shared", shared.clone()),
            row("3", "shared", shared)
        ]
    );
    let done = Known::AgentState(AgentStateChanged {
        agent: WORKER.into(),
        state: AgentState::Done,
        session: None,
        bg_job: None,
    });
    l.say("host:h", done, None);
    assert_eq!(does(&l)[0], row("1", "rests", Value::Null));
}

/// A blocker that the operator has to end, with no card: the goal's line and bar say it, its
/// groups do not, and the Inbox's number stays.
#[test]
fn a_step_of_the_operator_is_the_goals_line_and_no_number_of_the_inbox() {
    let mut l = with_tasks(1);
    let row = |l: &Log| l.board()["rows"][0].clone();
    l.holds_it(
        "task:p/1",
        "Paste one command on your computer",
        Some("human:operator"),
        None,
    );
    let r = row(&l);
    assert_eq!(r["holds"]["line"], "operator", "{r}");
    assert_eq!(r["holds"]["rest"], "Paste one command on your computer");
    assert_eq!(
        (&r["way"]["yours"], &r["way"]["held"]),
        (&json!(1), &json!(0))
    );
    let b = l.board();
    assert_eq!(b["sums"]["waiting"], 1);
    assert_eq!(b["inbox"], 0);
    assert!(b["inOrder"].get("outside").is_none());
    assert!(b["inOrder"]["goals"][0].get("own").is_none());

    let steps = l.order()["goals"][0]["steps"].clone();
    assert_eq!(steps, json!(["Paste one command on your computer"]));
    let beside = |l: &Log| l.order()["goals"][0]["beside"].clone();
    assert!(beside(&l).is_null(), "nothing else is open");
    l.task("task:p/2", Some("goal:sell-bread-online"));
    assert_eq!(beside(&l)["text"], "Nobody works on it");

    // With its question open it is one thing, not two.
    let ask: AskRaised = serde_json::from_value(json!({"question": "Did it run?"})).unwrap();
    l.say(LEAD, Known::AskRaised(ask), Some("task:p/1"));
    let r = row(&l);
    assert_eq!(r["holds"]["rest"], "Did it run?", "no \"and 1 more\"");
    assert_eq!(l.board()["inbox"], 1);
    let goal = l.order()["goals"][0].clone();
    assert!(goal.get("steps").is_none(), "its card says it: {goal}");
}

#[test]
fn a_held_goal_says_held_once_and_its_time_apart() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.owned("task:p/1", "goal:a", WORKER);
    let wait = Known::BlockerRaised(BlockerRaised {
        agent: None,
        what: "not before the new week".into(),
        owner: None,
        unblocks_when: Some(FAR.into()),
        wake_at: None,
        pid: None,
        started: None,
    });
    l.say(WORKER, wait, Some("task:p/1"));
    l.at += Duration::hours(2);
    let holds = l.board()["rows"][0]["holds"].clone();
    assert_eq!(holds["text"], "Held: not before the new week", "{holds}");
    assert_eq!(holds["until"], FAR);

    // The agent's own wait, on no task: its words begin with "held" for `ps`, not here.
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.owned("task:p/1", "goal:a", WORKER);
    let wait = Known::BlockerRaised(BlockerRaised {
        agent: None,
        what: "the release".into(),
        owner: None,
        unblocks_when: Some("it is out".into()),
        wake_at: None,
        pid: None,
        started: None,
    });
    l.say(WORKER, wait, None);
    l.at += Duration::hours(2);
    let holds = l.board()["rows"][0]["holds"].clone();
    assert_eq!(
        holds["text"], "Held: the release · until it is out",
        "{holds}"
    );
    assert!(holds.get("until").is_none());
}

#[test]
fn a_long_title_is_cut_and_a_goal_is_named_by_its_id_when_that_says_something() {
    let mut l = with_tasks(1);
    let title = "Хлеб продаётся на сайте, и заказ оплачивают на одной странице без входа";
    let renamed = Known::TaskRenamed(TaskRenamed {
        to: None,
        title: Some(title.into()),
    });
    l.s.follows_renames("h");
    l.say(LEAD, renamed, Some("task:p/1"));
    let goal = l.order()["goals"][0].clone();
    let short = "Хлеб продаётся на сайте, и заказ оплачивают на одной…";
    assert_eq!(goal["free"][0]["title"], short);
    assert_eq!(goal["name"], "Sell bread online");

    assert_eq!(name("goal:ship", "The shop ships."), "The shop ships.");
    assert_eq!(
        name("goal:3299-2", "Two words say it."),
        "Two words say it."
    );
    assert_eq!(
        name("goal:q-3-plan", "The plan is kept."),
        "The plan is kept."
    );
    let long = format!("goal:{}", ["bread"; 20].join("-"));
    assert!(name(&long, "w").chars().count() <= 60);
}

/// A goal before its yes whose lead was just told of it, with one thing that waits for the person.
fn asked_before_the_yes(waits: &str, lead: AgentState) -> Log {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.given("goal:a", LEAD);
    let interview = Known::GoalWorkflow(GoalWorkflow {
        goal: "goal:a".into(),
        mode: WorkflowMode::Interview,
        words: None,
    });
    l.say(BOARD_ACTOR, interview, None);
    let turn = Known::AgentState(AgentStateChanged {
        agent: LEAD.into(),
        state: lead,
        session: None,
        bg_job: None,
    });
    l.say("host:h", turn, None);
    let wait = Known::GoalWaitAdded(GoalWaitAdded {
        goal: "goal:a".into(),
        what: waits.into(),
        on: "operator".into(),
        pr: None,
        since: None,
    });
    l.say(LEAD, wait, None);
    l
}

fn beside_the_wait(l: &Log) -> Value {
    l.order()["goals"][0]["beside"]["text"].clone()
}

/// #3035: a round or a summary that waits for the person is prepared already.
#[test]
fn nothing_says_the_lead_prepares_what_waits_for_the_person() {
    for waits in [
        "Questions on the board: round 1",
        "The summary on the board waits for your yes",
    ] {
        for lead in [AgentState::Working, AgentState::Idle] {
            let l = asked_before_the_yes(waits, lead);
            assert_eq!(beside_the_wait(&l), Value::Null, "{waits}, {lead:?}");
        }
        let mut l = asked_before_the_yes(waits, AgentState::Idle);
        l.down(LEAD);
        // Down this long is gone, not restarting.
        l.at += Duration::hours(2);
        assert_eq!(beside_the_wait(&l), "Its lead is gone", "{waits}");
    }
}

#[test]
fn a_card_beside_a_lead_that_still_prepares_keeps_its_line() {
    let l = asked_before_the_yes("Paste one command", AgentState::Working);
    assert_eq!(beside_the_wait(&l), "Its lead prepares the questions");
}
