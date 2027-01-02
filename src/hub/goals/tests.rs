use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::event::*;

mod groups;

pub(in crate::hub) const ROOT: &str = "agent:h/s/root";
pub(in crate::hub) const LEAD: &str = "agent:h/s/lead";
const IDLE: &str = "agent:h/s/idle";
const WORKER: &str = "agent:h/s/worker";

pub(in crate::hub) struct Log {
    pub(in crate::hub) s: State,
    at: DateTime<Utc>,
}

impl Log {
    pub(in crate::hub) fn new() -> Self {
        let mut l = Log {
            s: State::default(),
            at: "2026-01-05T10:00:00Z".parse().unwrap(),
        };
        for (agent, level, lead) in [
            (ROOT, Level::RootCoordinator, None),
            (LEAD, Level::DomainLead, Some(ROOT)),
            (IDLE, Level::DomainLead, Some(ROOT)),
            (WORKER, Level::Implementer, Some(LEAD)),
        ] {
            let up = Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: Some("w".into()),
            });
            l.say("host:h", up, None);
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            });
            l.say(ROOT, role, None);
        }
        l
    }

    fn say(&mut self, actor: &str, body: Known, task: Option<&str>) -> String {
        self.said(actor, body, task, None)
    }

    fn say_re(&mut self, actor: &str, body: Known, re: Option<String>) -> String {
        self.said(actor, body, None, re)
    }

    fn said(&mut self, actor: &str, body: Known, task: Option<&str>, re: Option<String>) -> String {
        self.at += Duration::minutes(1);
        let kind = match actor.split(':').next() {
            Some("human") => ActorKind::Human,
            Some("host") => ActorKind::Host,
            _ => ActorKind::Agent,
        };
        let actor = Actor {
            kind,
            id: actor.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.id = ulid::Ulid::from_datetime(self.at.into()).to_string();
        e.ts = self.at;
        e.task = task.map(str::to_string);
        e.re = re;
        let e = e.into_event();
        self.s.apply(&e);
        e.id
    }

    fn goal(&mut self, actor: &str, id: &str, text: &str, proposed: bool) {
        let created = Known::GoalCreated(GoalCreated {
            goal: id.into(),
            project: "p".into(),
            text: text.into(),
            known: None,
            proposed,
        });
        self.say(actor, created, None);
    }

    fn task(&mut self, id: &str, goal: Option<&str>) {
        let created = Known::TaskCreated(TaskCreated {
            title: id.into(),
            url: Some("https://github.com/o/r/issues/7".into()),
        });
        self.say(LEAD, created, Some(id));
        if let Some(goal) = goal {
            let set = Known::TaskGoalSet(TaskGoalSet {
                goal: Some(goal.into()),
            });
            self.say(LEAD, set, Some(id));
        }
    }

    fn board(&self) -> Value {
        serde_json::to_value(board(&self.s, &Default::default(), None, self.at)).unwrap()
    }

    fn page(&self, id: &str) -> Value {
        serde_json::to_value(page(&self.s, id, None, self.at).unwrap()).unwrap()
    }
}

#[test]
fn with_no_goal_the_board_has_the_goals_block_all_the_same() {
    let mut l = Log::new();
    l.task("task:p/1", None);
    let b = l.board();
    assert_eq!(b["rows"], json!([]));
    assert_eq!(b["counts"]["goals"], 0);
    assert_eq!(b["inbox"], 0);
    assert_eq!(b["waiting"], json!([]));
    assert!(page(&l.s, "goal:none", None, l.at).is_none());
}

#[test]
fn a_goals_page_says_who_said_the_lead_line() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "Faster", false);
    let said = Known::GoalSaid(GoalSaid {
        goal: "goal:a".into(),
        text: "Half of it is done.".into(),
    });
    l.say(LEAD, said, None);
    let page = l.page("goal:a");
    assert_eq!(page["said"]["text"], "Half of it is done.");
    assert_eq!(page["said"]["by"], LEAD);
}

#[test]
fn a_goals_page_carries_its_web_links_and_offers_new_ones() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "Faster", false);
    assert!(l.page("goal:a").get("links").is_none());
    for url in ["https://example.com/1", "javascript:alert(1)"] {
        let linked = Known::GoalLinked(GoalLinked {
            goal: "goal:a".into(),
            url: url.into(),
            title: None,
            role: Default::default(),
            removed: false,
        });
        l.say(LEAD, linked, None);
    }
    let page = l.page("goal:a");
    assert_eq!(page["links"], json!([{"url": "https://example.com/1"}]));
    assert_eq!(page["writes"], true);
}

#[test]
fn the_board_sends_who_leads_a_project_and_says_when_that_one_is_gone() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "Faster", false);
    let b = l.board();
    assert!(b["projects"][0].get("lead").is_none());
    assert_eq!(b["writes"], true, "the page offers the new");
    let named = Known::ProjectLead(ProjectLead {
        project: "p".into(),
        lead: Some(IDLE.into()),
    });
    l.say(ROOT, named, None);
    assert_eq!(l.board()["projects"][0]["lead"], json!({"agent": IDLE}));
    // Named, and no such agent here: as gone as a lead of a goal.
    let named = Known::ProjectLead(ProjectLead {
        project: "p".into(),
        lead: Some("agent:h/s/ghost".into()),
    });
    l.say(ROOT, named, None);
    // Everywhere it is nobody, as the questions go.
    assert!(l.board()["projects"][0].get("lead").is_none());
    assert!(l.page("goal:a").get("projectLead").is_none());
    assert!(project_lead(&l.s, "p", l.at).is_none());
}

#[test]
fn a_question_between_the_leads_shows_until_the_coordinator_is_rung_and_after() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "Faster", false);
    l.task("task:p/1", Some("goal:a"));
    let q = json!({"question": "keep it?", "addressee": LEAD});
    let q = Known::AskRaised(serde_json::from_value(q).unwrap());
    l.say(IDLE, q, Some("task:p/1"));
    let page = l.page("goal:a");
    assert_eq!(page["between"][0]["to"], LEAD);
    assert!(page["between"][0].get("escalated").is_none());
    assert!(
        unanswered(&l.s, Utc::now()).is_empty(),
        "the coordinator has not had it"
    );
    let marks: Vec<_> = page["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["is"].clone())
        .collect();
    assert_eq!(marks, ["proposed", "yes", "open", "close"]);
}

#[test]
fn a_leads_decision_the_person_claimed_says_when() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "Faster", false);
    l.task("task:p/1", Some("goal:a"));
    let q = json!({"question": "keep it?", "addressee": LEAD});
    let q = Known::AskRaised(serde_json::from_value(q).unwrap());
    let ask = l.say(IDLE, q, Some("task:p/1"));
    let a = json!({"answer": "yes", "msg": "m"});
    let a = Known::AskAnswered(serde_json::from_value(a).unwrap());
    let answer = l.say_re(LEAD, a, Some(ask));
    let page = l.page("goal:a");
    assert_eq!(page["decided"][0]["claimable"], true);
    assert!(page["decided"][0].get("claimedAt").is_none());
    let claim = Known::DecisionClaimed(Default::default());
    l.say_re(crate::event::BOARD_ACTOR, claim, Some(answer));
    let page = l.page("goal:a");
    assert!(page["decided"][0].get("claimable").is_none());
    assert!(page["decided"][0]["claimedAt"].is_string(), "{page}");
}

#[test]
fn goals_that_all_ended_leave_their_project_with_each_outcome_counted() {
    let mut l = Log::new();
    for (id, outcome) in [
        ("goal:a", GoalOutcome::Reached),
        ("goal:b", GoalOutcome::Dropped),
    ] {
        l.goal(ROOT, id, id, false);
        // Only a reached one is closed on the lead's proposal.
        let re = matches!(outcome, GoalOutcome::Reached).then(|| {
            let given = Known::GoalGiven(GoalGiven {
                goal: id.into(),
                lead: LEAD.into(),
            });
            l.say(crate::event::BOARD_ACTOR, given, None);
            let confirmed = Known::GoalConfirmed(GoalConfirmed {
                goal: id.into(),
                version: 1,
            });
            l.say(LEAD, confirmed, None);
            let proposal = Known::GoalCloseProposed(GoalCloseProposed {
                goal: id.into(),
                version: 1,
                reached: vec!["done".into()],
                left: None,
            });
            l.say(LEAD, proposal, None)
        });
        let closed = Known::GoalClosed(GoalClosed {
            goal: id.into(),
            outcome,
            why: None,
        });
        l.say_re(crate::event::BOARD_ACTOR, closed, re);
    }
    let b = l.board();
    assert_eq!(b["rows"], json!([]));
    assert_eq!(b["projects"][0]["reached"], 1);
    assert_eq!(b["projects"][0]["dropped"], 1);
}

#[test]
fn a_proposed_goal_is_counted_apart_and_waits_for_nothing() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(ROOT, "goal:b", "B", true);
    let b = l.board();
    let order: Vec<&Value> = b["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["id"])
        .collect();
    // The proposed goal stands above the one in work.
    assert_eq!(order, ["goal:b", "goal:a"]);
    assert_eq!(b["rows"][0]["waits"], json!({"n": 0, "ask": "accept"}));
    assert_eq!(
        b["counts"],
        json!({"goals": 1, "proposed": 1, "waits": 0, "still": 0, "nobody": 0})
    );
    assert_eq!(b["inbox"], 0);
    // A lead's own words are shown as new until the person accepts them.
    assert_eq!(b["fresh"][0]["id"], "goal:a");
    assert_eq!(b["fresh"].as_array().unwrap().len(), 1);
    assert_eq!(l.page("goal:b")["words"]["canAccept"], true);
}

#[test]
fn every_row_is_in_one_group_by_lead_and_an_idle_lead_is_listed() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(ROOT, "goal:b", "B", true);
    l.at += Duration::hours(1);
    let b = l.board();
    let groups = b["byLead"].as_array().unwrap();
    assert_eq!(groups[0]["goals"], json!(["goal:b"]));
    assert!(groups[0].get("lead").is_none());
    let of = |agent: &str| groups.iter().find(|g| g["lead"]["agent"] == agent).unwrap();
    assert_eq!(of(LEAD)["goals"], json!(["goal:a"]));
    assert_eq!(of(IDLE)["goals"], json!([]));
    assert!(of(IDLE)["noGoalSince"].is_string());
    assert_eq!(b["leads"], json!([IDLE, LEAD]));
}

#[test]
fn the_tasks_of_a_goal_are_counted_and_the_rest_are_work_with_no_goal() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.task("task:p/1", Some("goal:a"));
    l.task("task:p/2", None);
    let b = l.board();
    assert_eq!(
        b["rows"][0]["tasks"],
        json!({"done": 0, "all": 1, "blocked": 0})
    );
    assert_eq!(b["rows"][0]["mark"], "idle");
    assert_eq!(b["projects"][0]["noGoal"], json!({"open": 1, "working": 0}));
    let page = l.page("goal:a");
    assert_eq!(page["tasks"][0]["kind"], "todo");
    assert_eq!(page["tasks"][0]["ref"], "o/r#7");
    assert_eq!(page["counts"]["todo"], 1);
}

#[test]
fn a_change_asked_for_shows_its_words_beside_the_old_ones() {
    let mut l = Log::new();
    l.goal(BOARD_ACTOR, "goal:a", "Order in two minutes", false);
    let given = Known::GoalGiven(GoalGiven {
        goal: "goal:a".into(),
        lead: LEAD.into(),
    });
    l.say(BOARD_ACTOR, given, None);
    let proposed = Known::GoalChangeProposed(GoalChangeProposed {
        goal: "goal:a".into(),
        on: 1,
        text: Some("Order in one minute".into()),
        known: None,
        why: "faster".into(),
        again: None,
    });
    l.say(LEAD, proposed, None);
    let b = l.board();
    assert_eq!(b["rows"][0]["waits"], json!({"n": 1, "ask": "change"}));
    assert_eq!(b["waiting"][0]["kind"], "change");
    assert_eq!(b["inbox"], 1);
    let change = &l.page("goal:a")["change"];
    assert_eq!(
        change["diff"]["text"],
        json!({
            "was": [{"text": "Order in"}, {"text": "two minutes", "mark": "gone"}],
            "now": [{"text": "Order in"}, {"text": "one minute", "mark": "new"}],
        })
    );
    assert!(change["diff"].get("known").is_none());
}

impl Log {
    fn owned(&mut self, id: &str, goal: &str, owner: &str) {
        self.task(id, Some(goal));
        let assigned = Known::TaskAssigned(TaskAssigned {
            agent: owner.into(),
            lead: None,
            expect: None,
        });
        self.say(LEAD, assigned, Some(id));
    }

    fn asks(&mut self, task: &str) {
        let ask = Known::AskRaised(AskRaised {
            goal_yes: None,
            question: "which?".into(),
            options: vec![],
            recommendation: None,
            context: None,
            cause: None,
            note_options: vec![],
            not_urgent: false,
            lead: None,
            reference: None,
            rule: None,
            why: None,
            addressee: None,
            passes: vec![],
            merge_yes: None,
            builds: None,
        });
        self.say(LEAD, ask, Some(task));
    }

    fn open_pr(&mut self, n: u64, implementer: &str) {
        let open = crate::pr_lifecycle::OpenPr {
            implementer: Some(implementer.into()),
            ..Default::default()
        };
        let life = PrLifecycle::Open(Box::new(open));
        self.s.prs.insert(State::verdict_key("o/r", n), life);
    }

    fn down(&mut self, agent: &str) {
        let down = Known::AgentDown(AgentDown {
            agent: agent.into(),
            reason: None,
            session: None,
        });
        self.say("host:h", down, None);
    }

    fn given(&mut self, goal: &str, lead: &str) {
        let given = Known::GoalGiven(GoalGiven {
            goal: goal.into(),
            lead: lead.into(),
        });
        self.say(BOARD_ACTOR, given, None);
    }

    fn confirmed(&mut self, goal: &str) {
        let d = GoalConfirmed {
            goal: goal.into(),
            version: self.s.goals[goal].words.version,
        };
        self.say(LEAD, Known::GoalConfirmed(d), None);
    }
}

#[test]
fn a_real_question_under_a_proposed_goal_counts_as_anywhere() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(ROOT, "goal:b", "B", true);
    l.task("task:p/1", Some("goal:b"));
    l.task("task:p/2", None);
    l.asks("task:p/1");
    l.asks("task:p/2");
    let b = l.board();
    assert_eq!(b["rows"][0]["id"], "goal:b");
    assert_eq!(b["rows"][0]["waits"], json!({"n": 1, "ask": "accept"}));
    assert_eq!(l.page("goal:b")["waits"], 1);
    // With the question that has no goal, what waits on goals is the Inbox's number.
    assert_eq!(b["counts"]["waits"], 1);
    assert_eq!(b["inbox"], 2);
}

#[test]
fn a_gone_lead_is_said_with_its_time_only_where_the_log_has_one() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(BOARD_ACTOR, "goal:b", "B", false);
    l.given("goal:b", "agent:h/s/ghost");
    l.down(LEAD);
    let went = l.at;
    let lead_of = |b: &Value, id: &str| {
        let rows = b["rows"].as_array().unwrap();
        rows.iter().find(|r| r["id"] == id).unwrap()["lead"].clone()
    };
    // Not yet: it has not been down for `GONE_AFTER`.
    assert!(lead_of(&l.board(), "goal:a").get("gone").is_none());
    l.at += Duration::hours(1);
    let b = l.board();
    let a = lead_of(&b, "goal:a");
    assert_eq!(a["gone"], true);
    assert_eq!(a["goneSince"], serde_json::to_value(went).unwrap());
    let ghost = json!({"agent": "agent:h/s/ghost", "gone": true});
    assert_eq!(lead_of(&b, "goal:b"), ghost);
    assert_eq!(b["counts"]["nobody"], 2);
}

#[test]
fn a_goal_that_asks_to_be_closed_shows_what_is_left_and_why() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.confirmed("goal:a");
    l.task("task:p/1", Some("goal:a"));
    let proposed = Known::GoalCloseProposed(GoalCloseProposed {
        goal: "goal:a".into(),
        version: 1,
        reached: vec!["it works".into()],
        left: Some("one small thing".into()),
    });
    l.say(LEAD, proposed, None);
    let b = l.board();
    assert_eq!(b["rows"][0]["waits"], json!({"n": 1, "ask": "close"}));
    assert_eq!(b["waiting"][0]["kind"], "close");
    let closing = &l.page("goal:a")["closing"];
    assert_eq!(closing["reached"], json!(["it works"]));
    assert_eq!(closing["left"][0]["title"], "task:p/1");
    assert_eq!(closing["why"], "one small thing");
}

#[test]
fn a_wait_on_the_person_shows_its_pull_request_and_whether_its_agent_is_gone() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.open_pr(9, WORKER);
    let wait = Known::GoalWaitAdded(GoalWaitAdded {
        goal: "goal:a".into(),
        what: "Look at it".into(),
        on: "operator".into(),
        pr: Some("o/r#9".into()),
        since: None,
    });
    l.say(LEAD, wait, None);
    let w = l.page("goal:a")["forYou"][0].clone();
    assert_eq!(w["pr"]["url"], "https://github.com/o/r/pull/9");
    assert!(w.get("agentGone").is_none());
    l.down(WORKER);
    // Down for a moment is not gone, as for a lead.
    assert!(l.page("goal:a")["forYou"][0].get("agentGone").is_none());
    l.at += Duration::hours(1);
    assert_eq!(l.page("goal:a")["forYou"][0]["agentGone"], true);
}

#[test]
fn a_reached_goal_leaves_the_rows_and_is_counted() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(LEAD, "goal:b", "B", false);
    let closed = Known::GoalClosed(GoalClosed {
        goal: "goal:a".into(),
        outcome: GoalOutcome::Reached,
        why: None,
    });
    l.say(BOARD_ACTOR, closed, None);
    let b = l.board();
    assert_eq!(b["rows"].as_array().unwrap().len(), 1);
    assert_eq!(b["projects"][0]["reached"], 1);
}

#[test]
fn a_goals_page_dates_a_reached_goals_close() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    let closed = Known::GoalClosed(GoalClosed {
        goal: "goal:a".into(),
        outcome: GoalOutcome::Reached,
        why: None,
    });
    l.say(BOARD_ACTOR, closed, None);
    let steps = l.page("goal:a")["steps"].clone();
    let close = steps.as_array().unwrap().last().unwrap();
    assert_eq!(close["at"], json!(l.at), "{steps}");
}

#[test]
fn a_goals_page_names_the_task_a_question_holds() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.task("task:p/1", Some("goal:a"));
    let q = json!({"question": "keep it?", "addressee": crate::state::OPERATOR});
    let q = Known::AskRaised(serde_json::from_value(q).unwrap());
    l.say(ROOT, q, Some("task:p/1"));
    assert_eq!(l.page("goal:a")["asks"][0]["holds"]["task"], "task:p/1");
}

#[test]
fn a_task_shows_a_pull_request_only_when_it_is_certain() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.owned("task:p/1", "goal:a", WORKER);
    l.open_pr(9, WORKER);
    assert_eq!(l.page("goal:a")["tasks"][0]["pr"]["number"], 9);
    l.open_pr(10, WORKER);
    assert!(l.page("goal:a")["tasks"][0].get("pr").is_none());
    l.s.prs.remove(&State::verdict_key("o/r", 10));
    l.owned("task:p/2", "goal:a", WORKER);
    for task in l.page("goal:a")["tasks"].as_array().unwrap() {
        assert!(task.get("pr").is_none(), "{task}");
    }
}

#[test]
fn the_card_says_what_the_lead_confirmed() {
    let mut l = Log::new();
    l.goal(BOARD_ACTOR, "goal:a", "A", false);
    l.given("goal:a", LEAD);
    assert_eq!(l.page("goal:a")["behind"], json!({"notLooked": 0}));
    l.confirmed("goal:a");
    assert!(l.page("goal:a").get("behind").is_none());
}

#[tokio::test]
async fn the_goal_page_is_the_operators_and_a_paired_phones() {
    let mut h = crate::hub::Hub::new(crate::store::Store::memory().unwrap()).unwrap();
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    h.state = l.s;
    let shared: Shared = std::sync::Arc::new(std::sync::Mutex::new(h));
    let dir = tempfile::tempdir().unwrap();
    let table = dir.path().join("tokens");
    std::fs::write(&table, "host:h hosttok\n").unwrap();
    let tokens = crate::hub::Tokens::load("tok".into(), &table).unwrap();
    let (peer, _phones) = crate::hub::phones::test_peer(dir.path());
    let operator = Scope::Shared(Default::default());
    let phone = crate::hub::phones::phone_router(shared.clone(), operator)
        .layer(axum::Extension(axum::extract::ConnectInfo(peer)));
    let board = crate::hub::router_shared(shared.clone(), tokens);
    let client = reqwest::Client::new();
    for (app, token) in [(board, "tok"), (phone, "")] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/board/goals/goal", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let get = async |id: &str, token: &str| {
            let r = client.get(format!("{base}?id={id}")).bearer_auth(token);
            r.send().await.unwrap().status().as_u16()
        };
        assert_eq!(get("goal:a", token).await, 200);
        assert_eq!(get("goal:none", token).await, 404);
        let press = client
            .post(base.trim_end_matches("/goal"))
            .bearer_auth(token);
        let press = press.json(&json!({"press": "p", "do": "accept", "goal": "goal:a",
            "version": 1}));
        assert_eq!(press.send().await.unwrap().status().as_u16(), 200);
        if !token.is_empty() {
            assert_eq!(get("goal:a", "hosttok").await, 403);
        }
    }
}

#[test]
fn a_dropped_proposals_tasks_stay_as_work_with_no_goal() {
    let mut l = Log::new();
    l.goal(ROOT, "goal:a", "A", true);
    l.task("task:p/1", Some("goal:a"));
    assert_eq!(l.board()["projects"][0]["noGoal"]["open"], 0);
    let closed = Known::GoalClosed(GoalClosed {
        goal: "goal:a".into(),
        outcome: GoalOutcome::Dropped,
        why: None,
    });
    l.say(BOARD_ACTOR, closed, None);
    assert_eq!(l.board()["projects"][0]["noGoal"]["open"], 1);
}

#[test]
fn a_lead_handed_over_without_its_name_is_not_gone_and_its_successor_is_named() {
    const OLD: &str = "agent:h/s/old";
    const NEW: &str = "agent:h/s/new";
    let mut l = Log::new();
    let spawn = |l: &mut Log, agent: &str, replaces: Option<&str>| {
        let r = json!({"name": crate::agent_id::short(agent), "agent": agent, "host": "h",
            "session": "s", "repo": "o/r", "branch": "b", "profile": "p", "brief": "x",
            "why": "t", "level": "domain-lead", "replaces": replaces});
        let r = Known::SpawnRequested(Box::new(serde_json::from_value(r).unwrap()));
        l.say("host:h", r, None)
    };
    let answer = |l: &mut Log, agent: &str, request: String, ok: bool| {
        let r = json!({"agent": agent, "ok": ok, "pane": "w"});
        let r = Known::SpawnResult(serde_json::from_value(r).unwrap());
        l.say_re("host:h", r, Some(request));
    };
    let up = |l: &mut Log, agent: &str| {
        let up = json!({"agent": agent, "host": "h", "state": "idle"});
        let up = Known::AgentUp(serde_json::from_value(up).unwrap());
        l.say("host:h", up, None);
        let role = json!({"agent": agent, "level": "domain-lead", "lead": ROOT});
        let role = Known::AgentRole(serde_json::from_value(role).unwrap());
        l.say("host:h", role, None);
    };
    let asked = spawn(&mut l, OLD, None);
    answer(&mut l, OLD, asked, true);
    up(&mut l, OLD);
    l.goal(BOARD_ACTOR, "goal:a", "A", false);
    l.given("goal:a", OLD);
    let named = Known::ProjectLead(ProjectLead {
        project: "p".into(),
        lead: Some(OLD.into()),
    });
    l.say(ROOT, named, None);
    let gone = |l: &Log| crate::lead_advice::gone_leads(&l.s, l.at);

    // Asked, and the replacement is not up yet: the old one down is no lead lost.
    let asked = spawn(&mut l, NEW, Some(OLD));
    let started = json!({"agent": NEW, "run": "r1"});
    let started = Known::SpawnStarted(serde_json::from_value(started).unwrap());
    l.say_re("host:h", started, Some(asked.clone()));
    l.down(OLD);
    l.at += Duration::hours(2);
    let mut waiting = Log {
        s: l.s.clone(),
        at: l.at,
    };
    assert!(gone(&l).is_empty(), "{:?}", gone(&l));
    // A handover that failed is under way no more.
    answer(&mut waiting, NEW, asked.clone(), false);
    waiting.at += Duration::hours(2);
    assert_eq!(gone(&waiting).keys().collect::<Vec<_>>(), [OLD]);

    answer(&mut l, NEW, asked, true);
    up(&mut l, NEW);
    l.at += Duration::hours(2);
    assert!(gone(&l).is_empty(), "{:?}", gone(&l));
    let page = l.page("goal:a");
    assert_eq!(page["projectLead"], json!({"agent": NEW}));
    assert_eq!(page["lead"]["agent"], NEW);
    assert!(page["lead"].get("gone").is_none());
    assert_eq!(project_lead(&l.s, "p", l.at).unwrap().agent, NEW);
    let found = crate::doctor::findings(&l.s, l.at);
    let text = format!("{found:?}");
    assert!(!text.contains("still leads"), "{text}");

    // The successor gone too: one ring, and it is the one named.
    l.down(NEW);
    l.at += Duration::hours(2);
    assert_eq!(gone(&l).keys().collect::<Vec<_>>(), [NEW]);
    assert_eq!(gone(&l)[NEW].len(), 2);
}

/// #2576: every row has its bar and its one line, and the line over the lists counts each once.
#[test]
fn a_row_says_how_far_its_goal_is_and_why_it_stands() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(LEAD, "goal:b", "B", false);
    l.goal(ROOT, "goal:c", "C", true);
    l.task("task:p/1", Some("goal:a"));
    let wait = Known::GoalWaitAdded(GoalWaitAdded {
        goal: "goal:b".into(),
        what: "Say which bank".into(),
        on: "operator".into(),
        pr: None,
        since: None,
    });
    l.say(LEAD, wait, None);
    let b = l.board();
    let row = |id: &str| {
        let rows = b["rows"].as_array().unwrap();
        let found = rows.iter().find(|r| r["id"] == id);
        found.unwrap_or_else(|| panic!("{id}: {rows:?}")).clone()
    };
    let a = row("goal:a");
    assert_eq!(a["way"]["todo"], 1, "{a}");
    assert_eq!(a["holds"]["line"], "stuck");
    assert_eq!(a["mark"], "idle");
    assert_eq!(row("goal:b")["mark"], "asking");
    assert_eq!(a["holds"]["text"], "Nobody works on it");
    let waits = row("goal:b")["holds"].clone();
    assert_eq!(waits["line"], "operator");
    assert_eq!(waits["text"], "Waits for you");
    assert_eq!(waits["rest"], "Say which bank");
    assert!(waits["since"].is_string());
    // A proposed goal stands nowhere yet.
    assert!(row("goal:c").get("holds").is_none());
    assert_eq!(
        b["sums"],
        json!({"goals": 2, "moving": 0, "waiting": 1, "stuck": 1})
    );
    // "In order" takes both from the row of the same id.
    assert!(b["inOrder"]["goals"][0].get("holds").is_none());
}

/// Nobody works, and a lead that holds a task was at it a moment ago: the row says when, never
/// that it works, and names it "its lead" only where it leads this goal. The line over the lists
/// counts it where its mark says.
#[test]
fn a_row_whose_lead_was_at_work_a_while_ago_says_who_and_when() {
    for (holder, says) in [
        (LEAD, "Its lead was at work 12 min ago"),
        (IDLE, "idle was at work 12 min ago"),
    ] {
        let mut l = Log::new();
        l.goal(LEAD, "goal:a", "A", false);
        l.owned("task:p/1", "goal:a", holder);
        for state in [AgentState::Working, AgentState::Done] {
            let turn = Known::AgentState(AgentStateChanged {
                agent: holder.into(),
                state,
                session: None,
                bg_job: None,
            });
            l.say("host:h", turn, None);
        }
        l.at += Duration::minutes(12);
        let b = l.board();
        let row = &b["rows"][0];
        assert_eq!(row["holds"]["text"], says, "{row}");
        assert!(row["holds"].get("since").is_none());
        assert_eq!(row["holds"]["line"], "moves");
        assert_eq!(row["mark"], "working");
        assert_eq!(
            b["sums"],
            json!({"goals": 1, "moving": 1, "waiting": 0, "stuck": 0})
        );
    }
}

/// #3254: one that is no lead has ten minutes, and what it was told is said with its own time.
#[test]
fn a_row_whose_agent_was_told_something_says_so_until_it_has_not_answered() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.owned("task:p/1", "goal:a", WORKER);
    for state in [AgentState::Working, AgentState::Done] {
        let turn = Known::AgentState(AgentStateChanged {
            agent: WORKER.into(),
            state,
            session: None,
            bg_job: None,
        });
        l.say("host:h", turn, None);
    }
    let says = |l: &Log, line: &str, text: &str| {
        let row = l.board()["rows"][0].clone();
        assert_eq!(row["holds"]["text"], text, "{row}");
        assert_eq!(row["holds"]["line"], line, "{row}");
        let mark = if line == "moves" { "working" } else { "idle" };
        assert_eq!(row["mark"], mark, "{row}");
        row["holds"]["since"].is_string()
    };
    l.at += Duration::minutes(7);
    assert!(!says(&l, "moves", "worker was at work 7 min ago"));
    let tell = Known::MsgSent(crate::event::MsgSent {
        to: WORKER.into(),
        kind: "FYI".into(),
        reference: "task:p/1".into(),
        text: "look at it".into(),
        closes: vec![],
        group: None,
        answer_by: None,
    });
    l.say(LEAD, tell, None);
    l.at += Duration::minutes(3);
    assert!(!says(&l, "moves", "worker was told something 3 min ago"));
    l.at += Duration::minutes(7);
    let after = "worker was told something and has not answered";
    assert!(says(&l, "stuck", after), "with its time");
}

/// #3035: a paused goal is counted apart, and "In order" offers nothing of it, nor of one before
/// the person's yes, as anybody's next.
#[test]
fn a_paused_goal_is_said_counted_apart_and_offers_no_next_task() {
    let mut l = Log::new();
    l.goal(LEAD, "goal:a", "A", false);
    l.goal(LEAD, "goal:b", "B", false);
    l.given("goal:a", LEAD);
    l.given("goal:b", LEAD);
    l.task("task:p/1", Some("goal:a"));
    l.task("task:p/2", Some("goal:b"));
    let next = |l: &Log| {
        let b = l.board();
        let goals = b["inOrder"]["goals"].as_array().unwrap().clone();
        let next = goals.iter().filter(|g| !g["next"].is_null());
        next.map(|g| g["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(next(&l), ["goal:a"]);

    let interview = Known::GoalWorkflow(GoalWorkflow {
        goal: "goal:a".into(),
        mode: WorkflowMode::Interview,
        words: None,
    });
    l.say(BOARD_ACTOR, interview, None);
    assert_eq!(next(&l), ["goal:b"], "before the yes");

    let paused = Known::GoalPaused(GoalPaused {
        goal: "goal:a".into(),
        why: "the bank".into(),
        ends: "its answer".into(),
        until: None,
    });
    l.say(BOARD_ACTOR, paused, None);
    assert_eq!(next(&l), ["goal:b"], "paused");

    let b = l.board();
    let rows = b["rows"].as_array().unwrap();
    let a = rows.iter().find(|r| r["id"] == "goal:a").unwrap();
    assert_eq!(a["holds"]["line"], "paused", "{a}");
    assert_eq!(a["holds"]["text"], "Paused by you");
    assert_eq!(a["holds"]["rest"], "the bank");
    assert!(a["holds"]["since"].is_string());
    assert_eq!(a["mark"], "idle");
    assert_eq!(
        b["sums"],
        json!({"goals": 2, "moving": 0, "waiting": 0, "stuck": 1, "paused": 1})
    );
}
