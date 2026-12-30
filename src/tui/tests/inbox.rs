//! The Inbox, the open question and its answer, on invented questions.

use super::*;
use crate::event::{
    Actor, ActorKind, AgentRole, AnswerHeld, AskAnswered, AskRaised, AskWithdrawn, Envelope, Event,
    Level, TaskCreated,
};
use question::Step as At;

/// A hub that keeps what it is sent and says what it is told to.
pub(super) struct Hub {
    pub(super) state: std::sync::Mutex<State>,
    pub(super) got: std::sync::Mutex<Vec<(String, String, bool)>>,
    pub(super) refuses: std::sync::Mutex<Option<anyhow::Error>>,
}

impl Hub {
    pub(super) fn new(state: State) -> [Hub; 1] {
        [Hub {
            state: std::sync::Mutex::new(state),
            got: Default::default(),
            refuses: Default::default(),
        }]
    }

    fn got(&self) -> Vec<(String, bool)> {
        let got = self.got.lock().unwrap();
        got.iter()
            .map(|(_, text, yes)| (text.clone(), *yes))
            .collect()
    }
}

impl Fleet for Hub {
    async fn snapshot(&self) -> Result<(State, Option<String>)> {
        Ok((self.state.lock().unwrap().clone(), None))
    }
    async fn task(&self, _: &str, _: Known, _: Option<String>) -> Result<String> {
        unreachable!()
    }
    async fn tell(&self, _: &str, _: &str) -> Result<String> {
        unreachable!()
    }
    async fn answer(&self, ask: &str, text: &str, approve: bool) -> Result<String> {
        self.got
            .lock()
            .unwrap()
            .push((ask.into(), text.into(), approve));
        match self.refuses.lock().unwrap().take() {
            Some(e) => Err(e),
            None => Ok("e1".into()),
        }
    }
    fn cli(&self) -> Vec<String> {
        ["sh", "-c", "echo one; echo two", "agent-fleet"]
            .map(str::to_string)
            .to_vec()
    }
    fn instance(&self) -> &str {
        "demo"
    }
    fn hub(&self) -> String {
        String::new()
    }
    fn host(&self) -> String {
        "studio".into()
    }
}

pub(super) fn agent(name: &str) -> String {
    format!("agent:studio/shop/{name}")
}

pub(super) fn event(by: &str, minutes: i64, body: Known, task: Option<&str>) -> Event {
    let by = Actor {
        kind: ActorKind::Agent,
        id: agent(by),
    };
    let e = Envelope::new(by, "shop", body);
    let mut e = task.map_or(e.clone(), |t| e.task(t)).into_event();
    e.ts = Utc::now() - chrono::Duration::minutes(minutes);
    e
}

pub(super) fn ask(question: &str, options: &[&str]) -> AskRaised {
    AskRaised {
        addressee: None,
        passes: vec![],
        merge_yes: None,
        note_options: vec![],
        not_urgent: false,
        rule: None,
        why: None,
        lead: None,
        reference: None,
        question: question.into(),
        options: options.iter().map(|s| s.to_string()).collect(),
        recommendation: None,
        context: None,
        cause: None,
    }
}

const GOAL: &str = "Visitors see what a plan costs in a year";
const PLAN: &str = "Which plan should the pricing page show first?";
const BUTTON: &str = "What should the order button say?";
const MERGE: &str = "Merge the new price table at 1f2e3d4c?";

/// Four open questions; the one about the plan blocks another task and is not the oldest.
pub(super) fn events() -> Vec<Event> {
    let role = |name: &str, level| {
        let agent = agent(name);
        let role = AgentRole {
            agent,
            level: Some(level),
            lead: None,
            domain: None,
        };
        event("coordinator", 400, Known::AgentRole(role), None)
    };
    let task = |by: &str, id: &str, title: &str| {
        let t = TaskCreated {
            title: title.into(),
            url: None,
        };
        event(by, 300, Known::TaskCreated(t), Some(id))
    };
    let plan = AskRaised {
        context: Some(
            "Both versions are built. Yearly first shows the lower price; monthly first is what \
             visitors see today.\n- example.com/preview/yearly: the lower price is on top\n\
             - example.com/preview/monthly: as it is today\nNothing is public until you choose."
                .into(),
        ),
        recommendation: Some("Yearly first".into()),
        rule: Some("product choice".into()),
        ..ask(
            PLAN,
            &[
                "Yearly first — the saving is shown next to the price",
                "Monthly first — keep it as it is today",
                "Something else — say what to change",
            ],
        )
    };
    let merge = AskRaised {
        rule: Some("Merge approval".into()),
        reference: Some("acme/shop#101".into()),
        ..ask(MERGE, &["Yes, merge", "No, wait"])
    };
    let dep = Known::DepAdded(crate::event::Dep {
        on: "task:shop/88".into(),
    });
    vec![
        role("coordinator", Level::RootCoordinator),
        role("prices-lead", Level::DomainLead),
        role("checkout-lead", Level::DomainLead),
        role("search-lead", Level::DomainLead),
        task(
            "prices-lead",
            "task:shop/88",
            "Compare the plans side by side",
        ),
        task("prices-lead", "task:shop/90", "Publish the pricing page"),
        event("prices-lead", 290, dep, Some("task:shop/90")),
        event(
            "prices-lead",
            285,
            Known::TaskAssigned(crate::event::TaskAssigned {
                agent: agent("prices-lead"),
                lead: None,
                expect: None,
            }),
            Some("task:shop/88"),
        ),
        event(
            "coordinator",
            295,
            Known::GoalCreated(crate::event::GoalCreated {
                goal: "goal:yearly-price".into(),
                project: "shop".into(),
                text: GOAL.into(),
                known: None,
                proposed: false,
            }),
            None,
        ),
        event(
            "prices-lead",
            292,
            Known::TaskGoalSet(crate::event::TaskGoalSet {
                goal: Some("goal:yearly-price".into()),
            }),
            Some("task:shop/88"),
        ),
        event(
            "checkout-lead",
            180,
            Known::AskRaised(ask(BUTTON, &[])),
            None,
        ),
        event(
            "prices-lead",
            130,
            Known::AskRaised(plan),
            Some("task:shop/88"),
        ),
        event("prices-lead", 60, Known::AskRaised(merge), None),
        event(
            "search-lead",
            20,
            Known::AskRaised(AskRaised {
                not_urgent: true,
                ..ask(
                    "Delete the 2024 import files?",
                    &["Yes, delete them", "Keep them"],
                )
            }),
            None,
        ),
    ]
}

pub(super) fn with_agents(mut s: State) -> State {
    for name in ["coordinator", "prices-lead", "checkout-lead", "search-lead"] {
        let mut one = one_agent();
        let mut a = one.agents.remove("agent:h/s/builder").unwrap();
        a.host = "studio".into();
        s.agents.insert(agent(name), a);
    }
    s
}

fn id_of(s: &State, question: &str) -> String {
    let found = s.asks.iter().find(|(_, a)| a.ask().question == question);
    found.unwrap().0.clone()
}

pub(super) async fn keys(app: &mut App, hub: &[Hub; 1], keys: &str) {
    for c in keys.chars() {
        let code = match c {
            '⏎' => KeyCode::Enter,
            '⎋' => KeyCode::Esc,
            '↓' => KeyCode::Down,
            '↑' => KeyCode::Up,
            c => KeyCode::Char(c),
        };
        assert!(press(app, hub, code).await, "{c} ended the app");
    }
}

/// Sends what is under way, as the main loop does between keys.
pub(super) async fn send(app: &mut App, hub: &[Hub; 1]) {
    let (ask, a) = question::sending(app).expect("an answer under way");
    let got = hub[0].answer(&ask, &a.text, a.approves()).await;
    question::answered(app, got);
}

pub(super) async fn started() -> (App, [Hub; 1]) {
    let hub = Hub::new(with_agents(State::fold(&events())));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    (app, hub)
}

fn drawn(app: &App, hub: &[Hub; 1], w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| draw(f, app, hub, Utc::now())).unwrap();
    let cells = term.backend().buffer().content();
    let line = |l: &[ratatui::buffer::Cell]| l.iter().map(|c| c.symbol()).collect::<String>();
    let lines = cells.chunks(w as usize).map(line);
    lines.map(|l| l.trim_end().to_string() + "\n").collect()
}

fn step(app: &App) -> &At {
    &app.open.as_ref().expect("a question open").step
}

const SIZES: [(u16, u16); 2] = [(80, 24), (120, 40)];

#[tokio::test]
async fn it_opens_on_what_waits_and_says_how_much() {
    let (app, hub) = started().await;
    for (w, h) in SIZES {
        let shown = drawn(&app, &hub, w, h);
        for want in [
            "4 questions wait for you",
            " 1 Inbox 4 ",
            " 9 Usage",
            "› Which plan should the pricing page show",
            "Blocks work",
            "Not urgent",
            "prices-lead",
            "1  Yearly first · the saving is shown next to the price   recommended",
            "For: Visitors see what a plan costs in a year",
            "Enter open and answer",
            "? all keys",
            "q quit",
        ] {
            assert!(shown.contains(want), "{w}x{h} lacks {want:?}\n{shown}");
        }
        assert!(
            !shown.contains("alarm") && !shown.contains("demo"),
            "{shown}"
        );
    }
}

#[tokio::test]
async fn nothing_is_promised_before_the_fleet_was_read() {
    let hub = Hub::new(State::default());
    let mut app = App::new();
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Reading the fleet") && !shown.contains("waits for you"));
    app.instances = vec![summary(
        "demo".into(),
        &Err(anyhow::anyhow!("")),
        Utc::now(),
    )];
    loaded(
        &mut app,
        0,
        Err(anyhow::anyhow!("no route to the hub")),
        Utc::now(),
    );
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("cannot be read") && shown.contains("no route to the hub"));
    assert!(!shown.contains("waits for you"), "{shown}");
    refresh(&mut app, &hub).await;
    // Said once, on the page: the line above leaves a zero out.
    let shown = drawn(&app, &hub, 80, 24);
    assert_eq!(
        shown.matches("No question waits for you.").count(),
        1,
        "{shown}"
    );
    assert!(shown.starts_with(" 1 Inbox "), "{shown}");
}

#[tokio::test]
async fn an_option_goes_out_in_three_presses_and_once() {
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎").await;
    for (w, h) in SIZES {
        let shown = drawn(&app, &hub, w, h);
        for want in [
            "Inbox › question 1 of 4",
            "prices-lead asks you, 2h ago · blocks work",
            "For: Visitors see what a plan costs in a year",
            "- example.com/preview/monthly: as it is today",
            "3  Something else",
            "w  Answer in your own words",
            "n next question",
            "Esc back",
        ] {
            assert!(shown.contains(want), "{w}x{h} lacks {want:?}\n{shown}");
        }
    }
    keys(&mut app, &hub, "1").await;
    let shown = drawn(&app, &hub, 80, 24);
    let asked = "Send “Yearly first” to prices-lead?   y send   any other key do not send";
    assert!(shown.contains(asked), "{shown}");
    assert!(hub[0].got().is_empty(), "nothing goes before y");
    // Each y after the first finds nothing to send.
    keys(&mut app, &hub, "yyy1y").await;
    assert!(drawn(&app, &hub, 80, 24).contains("Sending to prices-lead"));
    send(&mut app, &hub).await;
    keys(&mut app, &hub, "y1yyw").await;
    assert!(question::sending(&app).is_none());
    assert!(drawn(&app, &hub, 80, 24).contains("Sent to prices-lead."));
    let sent = "Yearly first — the saving is shown next to the price";
    assert_eq!(hub[0].got(), [(sent.to_string(), false)]);
}

#[tokio::test]
async fn any_other_key_sends_nothing() {
    let (mut app, hub) = started().await;
    for other in ["n", "Y", "⏎", "⎋", "2", "q"] {
        keys(&mut app, &hub, "⏎1").await;
        assert!(matches!(step(&app), At::Asking(_)));
        keys(&mut app, &hub, other).await;
        assert_eq!(*step(&app), At::Reading, "{other}");
        keys(&mut app, &hub, "⎋").await;
        assert!(app.open.is_none());
    }
    assert!(hub[0].got().is_empty());
}

#[tokio::test]
async fn an_option_that_asks_for_words_is_never_sent_bare() {
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎3").await;
    assert!(matches!(step(&app), At::Writing(question::For::Option(_))));
    keys(&mut app, &hub, "⏎").await;
    assert!(matches!(step(&app), At::Writing(_)), "no words yet");
    keys(&mut app, &hub, "both, 1 and 2⏎").await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("both, 1 and 2” to prices-lead?"), "{shown}");
    keys(&mut app, &hub, "y").await;
    send(&mut app, &hub).await;
    let sent = "Something else — say what to change — both, 1 and 2";
    assert_eq!(hub[0].got(), [(sent.to_string(), false)]);
}

#[tokio::test]
async fn words_stay_in_the_field_when_they_do_not_go_out() {
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎wYearly, but larger⏎y").await;
    *hub[0].refuses.lock().unwrap() = Some(
        crate::client::Refused {
            status: reqwest::StatusCode::CONFLICT,
            message: "it is passed on".into(),
        }
        .into(),
    );
    send(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Not sent: it is passed on."), "{shown}");
    assert!(shown.contains("Your words: Yearly, but larger█"), "{shown}");
    // Left and opened again, they are still there; so they are after a no.
    keys(&mut app, &hub, "⎋⎋⏎w").await;
    assert!(drawn(&app, &hub, 80, 24).contains("Your words: Yearly, but larger█"));
    keys(&mut app, &hub, "⏎n").await;
    assert_eq!(
        app.open.as_ref().unwrap().words[&question::For::Own],
        "Yearly, but larger"
    );
    assert_eq!(hub[0].got().len(), 1);
}

#[tokio::test]
async fn a_lost_reply_is_not_called_a_refusal() {
    let (mut app, hub) = started().await;
    // A server that takes the request and says nothing.
    let deaf = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", deaf.local_addr().unwrap());
    let get = |at: String| {
        let http = reqwest::Client::new();
        async move {
            let sent = http.get(at).timeout(Duration::from_millis(50)).send().await;
            anyhow::Error::from(sent.unwrap_err())
        }
    };
    let broken = crate::client::Refused {
        status: reqwest::StatusCode::BAD_GATEWAY,
        message: String::new(),
    };
    for (e, want) in [
        (get(at).await, "Not confirmed as sent"),
        (
            broken.into(),
            "Not confirmed as sent: the hub said 502 Bad Gateway. You may send it",
        ),
        (away().await, "Not sent: the fleet cannot be reached.\n"),
    ] {
        keys(&mut app, &hub, "⏎1y").await;
        *hub[0].refuses.lock().unwrap() = Some(e);
        send(&mut app, &hub).await;
        let shown = drawn(&app, &hub, 80, 24);
        assert!(shown.contains(want), "{want}\n{shown}");
        assert_eq!(*step(&app), At::Reading, "it can be picked again");
        keys(&mut app, &hub, "⎋").await;
    }
    keys(&mut app, &hub, "⏎wLarger⏎y").await;
    *hub[0].refuses.lock().unwrap() = Some(away().await);
    send(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    let want = "Not sent: the fleet cannot be reached. Your words are kept.\nYour words: Larger█";
    assert!(shown.contains(want), "{shown}");
}

/// What a client says when nothing listens where the hub was.
pub(super) async fn away() -> anyhow::Error {
    reqwest::Client::new()
        .get("http://127.0.0.1:1")
        .send()
        .await
        .unwrap_err()
        .into()
}

/// The hub refuses in its own words; the state read after it says why in the person's.
#[tokio::test]
async fn a_refusal_names_the_answer_that_came_first() {
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎1y").await;
    *hub[0].refuses.lock().unwrap() = Some(
        crate::client::Refused {
            status: reqwest::StatusCode::CONFLICT,
            message: "the held answer changed".into(),
        }
        .into(),
    );
    send(&mut app, &hub).await;
    assert!(drawn(&app, &hub, 80, 24).contains("Not sent: the held answer changed."));
    assert!(app.loaded.is_none(), "it is read again at once");
    answer_plan(&hub, "Monthly first — keep it as it is today");
    refresh(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    let want = "Not sent: this question is already answered: “Monthly first”.";
    assert!(shown.contains(want), "{shown}");
}

/// Somebody answers the question about the plan on the board.
pub(super) fn answer_plan(hub: &[Hub; 1], answer: &str) {
    let mut s = hub[0].state.lock().unwrap();
    let body = serde_json::json!({"answer": answer, "msg": "m1"});
    let by = Actor {
        kind: ActorKind::Human,
        id: crate::event::BOARD_ACTOR.into(),
    };
    let body = Known::AskAnswered(serde_json::from_value::<AskAnswered>(body).unwrap());
    let plan = id_of(&s, PLAN);
    s.apply(&Envelope::new(by, "shop", body).re(&plan).into_event());
}

#[tokio::test]
async fn an_approval_reads_approved_and_any_other_answer_answered() {
    let base = events();
    let plan = id_of(&State::fold(&base), PLAN);
    let given = |body: Known| {
        let by = Actor {
            kind: ActorKind::Human,
            id: crate::event::BOARD_ACTOR.into(),
        };
        let e = Envelope::new(by, "shop", body).re(&plan).into_event();
        with_agents(State::fold(base.iter().chain([&e])))
    };
    let answered = |approve: bool| {
        let body = serde_json::json!({"answer": "yes, go", "approve": approve, "msg": "m1"});
        given(Known::AskAnswered(serde_json::from_value(body).unwrap()))
    };
    // Pressed on the board and still in its Undo time.
    let held = |approve: bool| {
        let until = Utc::now() + chrono::Duration::seconds(5);
        let body = serde_json::json!({"answer": "yes, go", "approve": approve, "press": "p1", "until": until});
        given(Known::AnswerHeld(serde_json::from_value(body).unwrap()))
    };
    for (state, says, not) in [
        (answered(true), "Approved", "Answered"),
        (answered(false), "Answered", "Approved"),
        (held(true), "Approved", "Answered"),
        (held(false), "Answered", "Approved"),
    ] {
        let hub = Hub::new(state);
        let mut app = App::new();
        refresh(&mut app, &hub).await;
        assert!(app.choose(Tab::Inbox, &plan));
        let list = drawn(&app, &hub, 80, 24);
        let row = list.lines().find(|l| l.starts_with('›')).unwrap();
        assert!(row.ends_with(says), "{row}");
        keys(&mut app, &hub, "⏎").await;
        let open = drawn(&app, &hub, 80, 24);
        let head = format!("ago · {}\n", says.to_lowercase());
        assert!(open.contains(&head), "{open}");
        assert!(open.contains(&format!("\n{says} ")), "{open}");
        assert!(!(list + &open).contains(not), "{open}");
    }
}

/// The one way to say yes to a merge that needs it, on any question as before; nothing else
/// approves, whatever an option or typed words say.
#[tokio::test]
async fn only_what_is_typed_after_a_approves() {
    let (mut app, hub) = started().await;
    let merge = id_of(&app.state, MERGE);
    assert!(app.choose(Tab::Inbox, &merge));
    keys(&mut app, &hub, "⏎1").await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("Send “Yes, merge” to prices-lead?"),
        "{shown}"
    );
    keys(&mut app, &hub, "y").await;
    *hub[0].refuses.lock().unwrap() = Some(away().await);
    send(&mut app, &hub).await;
    keys(&mut app, &hub, "wApproved, merge it⏎y").await;
    *hub[0].refuses.lock().unwrap() = Some(away().await);
    send(&mut app, &hub).await;
    keys(&mut app, &hub, "⎋⎋").await;
    // From the list too. An approval has words, and none of those above are in its field.
    keys(&mut app, &hub, "A").await;
    assert!(drawn(&app, &hub, 80, 24).contains("Approve: █"));
    keys(&mut app, &hub, "⏎").await;
    assert!(matches!(step(&app), At::Writing(_)), "nothing to ask back");
    keys(&mut app, &hub, "yes, go⏎").await;
    let shown = drawn(&app, &hub, 80, 24);
    let want = "Approve, and tell prices-lead “yes, go”?   y approve   any other key do not send";
    assert!(shown.contains(want), "{shown}");
    keys(&mut app, &hub, "n").await;
    assert!(drawn(&app, &hub, 80, 24).contains("Approve: yes, go█"));
    keys(&mut app, &hub, "⏎y").await;
    *hub[0].refuses.lock().unwrap() = Some(away().await);
    send(&mut app, &hub).await;
    assert!(
        drawn(&app, &hub, 80, 24).contains("Approve: yes, go█"),
        "still one"
    );
    keys(&mut app, &hub, "⏎y").await;
    send(&mut app, &hub).await;
    let sent = [
        ("Yes, merge", false),
        ("Approved, merge it", false),
        ("yes, go", true),
        ("yes, go", true),
    ];
    assert_eq!(hub[0].got(), sent.map(|(t, yes)| (t.to_string(), yes)));
}

/// The field on the screen: its head and what is in it.
fn field(app: &App, hub: &[Hub; 1]) -> String {
    let shown = drawn(app, hub, 80, 24);
    let line = shown.lines().find(|l| l.ends_with('█'));
    line.unwrap_or_else(|| panic!("no field\n{shown}")).into()
}

/// Whatever was begun before, and however it ended, a field opens with its own words or none.
#[tokio::test]
async fn words_are_only_ever_in_the_field_they_were_typed_for() {
    const ALL: [(&str, &str); 4] = [
        ("w", "Your words: "),
        ("A", "Approve: "),
        ("3", "Something else: "),
        ("2", "Other: "),
    ];
    let raised = || {
        let options = [
            "First",
            "Other — say what",
            "Something else — say what to change",
        ];
        let two = [PLAN, BUTTON].map(|q| Known::AskRaised(ask(q, &options)));
        let events = two.map(|body| event("prices-lead", 5, body, None));
        Hub::new(State::fold(&events))
    };
    let lost = || {
        anyhow::Error::from(crate::client::Refused {
            status: reqwest::StatusCode::BAD_GATEWAY,
            message: String::new(),
        })
    };
    let refused = || {
        anyhow::Error::from(crate::client::Refused {
            status: reqwest::StatusCode::CONFLICT,
            message: "it is passed on".into(),
        })
    };
    for (key, head) in ALL {
        // Left with Esc; asked back and not sent; refused; the reply lost.
        for end in ["esc", "no", "refused", "lost"] {
            let hub = raised();
            let mut app = App::new();
            refresh(&mut app, &hub).await;
            let first = app.chosen().unwrap();
            keys(&mut app, &hub, &format!("⏎{key}no, wait")).await;
            match end {
                "esc" => {}
                "no" => keys(&mut app, &hub, "⏎x").await,
                _ => {
                    keys(&mut app, &hub, "⏎y").await;
                    let e = if end == "lost" { lost() } else { refused() };
                    *hub[0].refuses.lock().unwrap() = Some(e);
                    send(&mut app, &hub).await;
                }
            }
            assert_eq!(field(&app, &hub), format!("{head}no, wait█"), "{end}");
            for back in ["⎋", "⎋⎋⏎"] {
                keys(&mut app, &hub, back).await;
                for (other, its) in ALL {
                    let own = if other == key { "no, wait" } else { "" };
                    keys(&mut app, &hub, other).await;
                    let at = format!("{key} {end} {back} {other}");
                    assert_eq!(field(&app, &hub), format!("{its}{own}█"), "{at}");
                    // Nothing to ask back, so a y is only a letter in the field.
                    if other != key {
                        keys(&mut app, &hub, "⏎").await;
                        assert!(matches!(step(&app), At::Writing(_)), "{at}");
                    }
                    keys(&mut app, &hub, "⎋").await;
                }
                keys(&mut app, &hub, key).await;
            }
            // `A` on the list opens the same field.
            keys(&mut app, &hub, "⎋⎋A").await;
            let own = if key == "A" { "no, wait" } else { "" };
            assert_eq!(field(&app, &hub), format!("Approve: {own}█"), "{key} {end}");
            // Another question has none of them.
            keys(&mut app, &hub, "⎋nA").await;
            assert_ne!(app.open.as_ref().unwrap().item.id, first);
            assert_eq!(field(&app, &hub), "Approve: █");
            let approved = hub[0].got().iter().any(|(_, yes)| *yes);
            let meant = key == "A" && matches!(end, "refused" | "lost");
            assert_eq!(approved, meant, "{key} {end}");
        }
    }
}

#[tokio::test]
async fn under_all_the_instance_is_named_where_an_answer_is_asked_back_and_sent() {
    let (mut app, hub) = started().await;
    let line = |app: &App, want: &str| {
        let shown = drawn(app, &hub, 120, 40);
        assert!(shown.contains(&format!("\n{want}")), "{want}\n{shown}");
    };
    app.instances = ["demo", "night"]
        .map(|name| Summary {
            name: name.into(),
            text: String::new(),
            style: Style::new(),
            busy: vec![],
        })
        .into();
    keys(&mut app, &hub, "⏎Ayes").await;
    line(&app, "demo: Approve: yes█");
    keys(&mut app, &hub, "⏎").await;
    line(&app, "demo: Approve, and tell prices-lead “yes”?");
    keys(&mut app, &hub, "n⎋1").await;
    line(&app, "demo: Send “Yearly first” to prices-lead?");
    keys(&mut app, &hub, "y").await;
    line(&app, "demo: Sending to prices-lead …");
    *hub[0].refuses.lock().unwrap() = Some(away().await);
    send(&mut app, &hub).await;
    line(&app, "demo: Not sent: the fleet cannot be reached.");
    keys(&mut app, &hub, "1y").await;
    send(&mut app, &hub).await;
    line(&app, "demo: Sent to prices-lead.");
}

#[tokio::test]
async fn options_with_one_label_are_asked_back_whole_and_line_ends_are_spaces() {
    let asked = AskRaised {
        rule: Some("product\nchoice".into()),
        why: Some("It is\r\nseen".into()),
        ..ask(
            "First line\nsecond line",
            &["Yes — merge A", "Yes — merge\nB", "No — wait"],
        )
    };
    let hub = Hub::new(State::fold(&[event(
        "prices-lead",
        5,
        Known::AskRaised(asked),
        None,
    )]));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    keys(&mut app, &hub, "⏎").await;
    let shown = drawn(&app, &hub, 80, 24);
    for want in [
        "First line second line",
        "2  Yes · merge B",
        "Why you: product choice. It is seen",
    ] {
        assert!(shown.contains(want), "{want}\n{shown}");
    }
    for (key, want) in [
        ("1", "Send “Yes — merge A” to prices-lead?"),
        ("2", "Send “Yes — merge B” to prices-lead?"),
        ("3", "Send “No” to prices-lead?"),
    ] {
        keys(&mut app, &hub, key).await;
        let shown = drawn(&app, &hub, 80, 24);
        assert!(shown.contains(want), "{want}\n{shown}");
        keys(&mut app, &hub, "n").await;
    }
    // What goes out is the option as the asker wrote it.
    keys(&mut app, &hub, "2y").await;
    let (_, sent) = question::sending(&app).unwrap();
    assert_eq!(sent.text, "Yes — merge\nB");
}

/// At every size either all of what is asked back is on the screen, or `y` sends nothing.
#[tokio::test]
async fn y_sends_only_what_can_be_read() {
    let long = "word ".repeat(60);
    for (typed, said) in [("1", "Yearly first"), (&*format!("w{long}⏎"), long.trim())] {
        let (mut some, mut none) = (0, 0);
        for w in [12, 20, 40, 80, 200] {
            for h in 1..=24 {
                let (mut app, hub) = started().await;
                keys(&mut app, &hub, &format!("⏎{typed}")).await;
                let shown = drawn(&app, &hub, w, h);
                let flat = shown.split_whitespace().collect::<String>();
                let whole = format!("Send“{said}”toprices-lead?ysend").replace(' ', "");
                let read = flat.contains(&whole);
                keys(&mut app, &hub, "y").await;
                let goes = question::sending(&app).is_some();
                assert_eq!(goes, read, "{w}x{h}\n{shown}");
                if goes {
                    some += 1
                } else {
                    none += 1
                }
                if !goes {
                    assert!(matches!(step(&app), At::Asking(_)), "a larger window helps");
                }
            }
        }
        assert!(some > 0 && none > 0, "{some} {none}");
        // Usual sizes have room.
        let (mut app, hub) = started().await;
        keys(&mut app, &hub, &format!("⏎{typed}")).await;
        drawn(&app, &hub, 80, 24);
        keys(&mut app, &hub, "y").await;
        assert!(question::sending(&app).is_some());
    }
}

#[tokio::test]
async fn esc_after_an_answer_lands_on_the_next_open_question() {
    let (mut app, hub) = started().await;
    let id = |app: &App, question: &str| id_of(&app.state, question);
    // Without an answer, Esc comes back to the same row.
    keys(&mut app, &hub, "⏎1n⎋").await;
    assert_eq!(app.chosen(), Some(id(&app, PLAN)));
    keys(&mut app, &hub, "⏎1y").await;
    send(&mut app, &hub).await;
    keys(&mut app, &hub, "⎋").await;
    assert_eq!(app.chosen(), Some(id(&app, BUTTON)), "not read again yet");
    // Read again before Esc, and so out of the open ones.
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎1y").await;
    send(&mut app, &hub).await;
    answer_plan(&hub, "Yearly first");
    refresh(&mut app, &hub).await;
    keys(&mut app, &hub, "⎋").await;
    assert_eq!(app.chosen(), Some(id(&app, BUTTON)));
    // The last one: there is no other to go to.
    let raised = Known::AskRaised(ask(PLAN, &["Yearly first"]));
    let hub = Hub::new(State::fold(&[event("prices-lead", 5, raised, None)]));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    keys(&mut app, &hub, "⏎1y").await;
    send(&mut app, &hub).await;
    answer_plan(&hub, "Yearly first");
    refresh(&mut app, &hub).await;
    keys(&mut app, &hub, "⎋").await;
    assert_eq!(app.chosen(), Some(id(&app, PLAN)));
    // The answered one is still listed, and the page says that nothing waits.
    let shown = drawn(&app, &hub, 80, 24);
    let said = shown.matches("No question waits for you.").count();
    assert_eq!((said, shown.contains("Answered")), (1, true), "{shown}");
}

#[tokio::test]
async fn a_cut_question_is_whole_below_and_a_long_ask_back_keeps_its_line() {
    let (mut app, hub) = started().await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("Which plan should the pricing page show fi…"),
        "{shown}"
    );
    assert!(shown.contains(&format!("\n{PLAN}\nFor: ")), "{shown}");
    // Whole in its row, it is not said again.
    assert_eq!(drawn(&app, &hub, 120, 40).matches(PLAN).count(), 1);
    keys(&mut app, &hub, "⏎wPay now and see the total⏎").await;
    let shown = drawn(&app, &hub, 80, 24);
    let want = "Send “Pay now and see the total” to prices-lead?   y send   any other key: no\n";
    assert!(shown.contains(want), "{shown}");
}

#[tokio::test]
async fn findings_offer_only_the_keys_that_work_on_the_row() {
    let (mut app, _) = started().await;
    app.tab = Tab::Findings;
    let to = agent("prices-lead");
    for (kind, subject, detail, go, kill) in [
        ("battery", "mini", "14%", false, false),
        ("duplicate", to.as_str(), "twice", true, false),
        (
            "hung",
            "studio:4121",
            "run `agent-fleet kill 4121",
            false,
            true,
        ),
        (
            "hung",
            "mini:4121",
            "run `agent-fleet kill 4121",
            false,
            false,
        ),
    ] {
        app.found = vec![crate::doctor::finding(kind, subject, detail.into())];
        app.tables[Tab::Findings as usize].select(Some(0));
        let line = footer(&app, "studio").to_string();
        assert_eq!(line.contains("Enter go to it"), go, "{subject}: {line}");
        assert_eq!(line.contains("K kill"), kill, "{subject}: {line}");
    }
}

#[tokio::test]
async fn a_long_kind_of_finding_is_whole_or_marked() {
    let (mut app, hub) = started().await;
    app.tab = Tab::Findings;
    let long = |kind| crate::doctor::finding(kind, "mini", "detail ".repeat(20));
    app.found = crate::doctor::ONLY_YOU.map(long).to_vec();
    for kind in crate::doctor::ONLY_YOU {
        app.found = vec![long(kind)];
        let shown = drawn(&app, &hub, 80, 24);
        let row = shown.lines().find(|l| l.contains("mini")).unwrap();
        assert!(
            row.contains(&format!("{kind} ")) || row.contains('…'),
            "{row}"
        );
        assert!(row.ends_with('…'), "{row}");
    }
}

#[tokio::test]
async fn an_answer_given_or_a_question_taken_back_meanwhile_stops_the_send() {
    let base = events();
    let plan = (base
        .iter()
        .find(|e| e.id == id_of(&State::fold(&base), PLAN)))
    .unwrap();
    let after = |body: Known, kind: ActorKind, by: &str| {
        let actor = Actor {
            kind,
            id: by.into(),
        };
        let e = Envelope::new(actor, "shop", body).re(&plan.id).into_event();
        let all: Vec<Event> = base.iter().cloned().chain([e]).collect();
        with_agents(State::fold(&all))
    };
    let held = after(
        Known::AnswerHeld(
            serde_json::from_value::<AnswerHeld>(serde_json::json!({
                "answer": "Monthly first", "press": "p1", "until": Utc::now() + chrono::Duration::seconds(5),
            }))
            .unwrap(),
        ),
        ActorKind::Human,
        crate::event::BOARD_ACTOR,
    );
    let answered = after(
        Known::AskAnswered(
            serde_json::from_value::<AskAnswered>(serde_json::json!({
                "answer": "Monthly first", "msg": "m1",
            }))
            .unwrap(),
        ),
        ActorKind::Human,
        crate::event::BOARD_ACTOR,
    );
    let withdrawn = after(
        Known::AskWithdrawn(
            serde_json::from_value::<AskWithdrawn>(serde_json::json!({
                "reason": "decided",
            }))
            .unwrap(),
        ),
        ActorKind::Agent,
        &agent("prices-lead"),
    );
    for (now, want) in [
        (
            held,
            "Not sent: this question is already answered: “Monthly first”.",
        ),
        (
            answered,
            "Not sent: this question is already answered: “Monthly first”.",
        ),
        (
            withdrawn,
            "Not sent: this question no longer waits for you.",
        ),
    ] {
        let hub = Hub::new(with_agents(State::fold(&base)));
        let mut app = App::new();
        refresh(&mut app, &hub).await;
        keys(&mut app, &hub, "⏎1").await;
        *hub[0].state.lock().unwrap() = now;
        refresh(&mut app, &hub).await;
        let shown = drawn(&app, &hub, 80, 24);
        assert!(shown.contains(PLAN), "the same question stays\n{shown}");
        keys(&mut app, &hub, "y").await;
        assert!(question::sending(&app).is_none(), "{want}");
        let shown = drawn(&app, &hub, 80, 24);
        assert!(shown.contains(want), "{want}\n{shown}");
        assert!(hub[0].got().is_empty());
    }
}

#[tokio::test]
async fn a_long_question_scrolls_to_its_last_line() {
    let long: Vec<String> = (0..40).map(|n| format!("- fact {n}")).collect();
    let raised = Known::AskRaised(AskRaised {
        context: Some(long.join("\n")),
        ..ask("Long?", &["First", "Last one"])
    });
    let hub = Hub::new(State::fold(&[event("prices-lead", 5, raised, None)]));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    keys(&mut app, &hub, "⏎").await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("↓ more below") && !shown.contains("Last one"),
        "{shown}"
    );
    for _ in 0..60 {
        keys(&mut app, &hub, "↓").await;
        drawn(&app, &hub, 80, 24);
    }
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("2  Last one") && !shown.contains("more below"),
        "{shown}"
    );
    keys(&mut app, &hub, "↑").await;
    assert!(
        drawn(&app, &hub, 80, 24).contains("more below"),
        "one press is one line"
    );
}

#[tokio::test]
async fn n_goes_on_and_esc_goes_back_and_never_ends_the_app() {
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎n").await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains(BUTTON) && shown.contains("question 2 of 4"),
        "{shown}"
    );
    keys(&mut app, &hub, "nnn").await;
    assert!(
        drawn(&app, &hub, 80, 24).contains(PLAN),
        "round to the first"
    );
    keys(&mut app, &hub, "n⎋").await;
    assert_eq!(app.chosen(), Some(id_of(&app.state, BUTTON)));
    keys(&mut app, &hub, "⎋⎋").await;
    assert!(app.open.is_none() && app.tab == Tab::Inbox);
    assert!(!press(&mut app, &hub, KeyCode::Char('q')).await);
}

#[tokio::test]
async fn nothing_opens_over_a_question() {
    // A command that ends with a longer output, or a spawn behind `y`, waits for `o`.
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎1").await;
    let done = Done {
        args: w2("spawn o/r#5 --dry-run"),
        ok: true,
        out: "one\ntwo\n".into(),
        then: Some(w2("spawn o/r#5")),
        on: None,
        at: 0,
    };
    finished(&mut app, done);
    assert!(matches!(app.mode, Mode::Normal) && app.jobs.is_empty());
    keys(&mut app, &hub, "y").await;
    assert!(app.jobs.is_empty() && question::sending(&app).is_some());
}

#[tokio::test]
async fn a_line_end_in_pasted_words_sends_nothing() {
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎w").await;
    question::paste(&mut app, "one\ny\r\ntwo");
    assert!(matches!(step(&app), At::Writing(_)));
    let words = &app.open.as_ref().unwrap().words;
    assert_eq!(words[&question::For::Own], "one y two");
}

/// The transition table: from each step, the moves it takes; every other is refused.
#[test]
fn the_steps_of_an_answer() {
    use question::Move;
    let (app, a) = {
        let mut app = App {
            state: with_agents(State::fold(&events())),
            ..App::new()
        };
        let first = app.state.inbox_ordered().remove(0);
        question::open(&mut app, first);
        question::key(&mut app, KeyCode::Char('1'));
        let At::Asking(a) = step(&app).clone() else {
            panic!("not asked back")
        };
        (app, a)
    };
    drop(app);
    let moves = || {
        [
            Move::Pick(a.clone()),
            Move::Write(question::For::Own),
            Move::Say(a.clone()),
            Move::Yes,
            Move::No,
            Move::Sent,
            Move::Failed,
        ]
    };
    for (from, takes) in [
        (At::Reading, [true, true, false, false, false, false, false]),
        (
            At::Writing(question::For::Own),
            [false, false, true, false, true, false, false],
        ),
        (
            At::Asking(a.clone()),
            [false, false, false, true, true, false, false],
        ),
        (
            At::Sending(a.clone()),
            [false, false, false, false, false, true, true],
        ),
        (At::Sent(a.clone()), [false; 7]),
    ] {
        let taken = moves().map(|m| from.next(m).is_some());
        assert_eq!(taken, takes, "{from:?}");
    }
}

/// The examples of `needsNote` in the board's own test hold here too.
#[test]
fn the_board_and_the_terminal_ask_for_words_on_the_same_options() {
    let test = include_str!("../../../web/test/inbox.test.ts");
    let listed = |name: &str| -> Vec<String> {
        let from = &test[test.find(name).unwrap()..];
        let from = &from[from.find("for (const option of [").unwrap()..];
        let list = &from[..from.find("\n  ])").unwrap()];
        let line = |l: &str| Some(l.trim().strip_prefix('\'')?.strip_suffix("',")?.to_string());
        list.lines().filter_map(line).collect()
    };
    let bare = State::fold(&events());
    let a = bare.asks[&id_of(&bare, BUTTON)].ask();
    let (needs, plain) = (
        listed("an option that asks for a note needs one"),
        listed("a plain pick needs none"),
    );
    assert!(needs.len() > 10 && plain.len() > 10);
    for o in &needs {
        assert!(needs_words(a, o), "needs words: {o}");
    }
    for o in &plain {
        assert!(!needs_words(a, o), "a plain pick: {o}");
    }
    let marked = crate::state::Ask {
        note_options: vec!["Yes".into()],
        ..a.clone()
    };
    assert!(needs_words(&marked, "Yes") && !needs_words(a, "Yes"));
}

#[test]
fn the_words_are_the_boards() {
    let page = [
        include_str!("../../../web/src/PhoneInbox.tsx"),
        include_str!("../../../web/src/inbox.ts"),
        include_str!("../../../web/src/tabs/Inbox.tsx"),
    ]
    .concat();
    for word in [BLOCKS, NOT_URGENT, ANSWERED, APPROVED, WHY_YOU] {
        assert!(page.contains(word), "the board does not say {word:?}");
    }
}

#[tokio::test]
async fn red_is_only_what_the_person_alone_can_fix() {
    let (mut app, hub) = started().await;
    let found = |kind| crate::doctor::finding(kind, "studio:1", "detail".into());
    let red = |app: &App| {
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| draw(f, app, &hub, Utc::now())).unwrap();
        let cells = term.backend().buffer().content().to_vec();
        let red = cells.iter().filter(|c| c.fg == Color::Red);
        red.map(|c| c.symbol()).collect::<String>()
    };
    app.found = ["hung", "orphan", "duplicate", "breach"]
        .map(found)
        .to_vec();
    for (tab, name) in TABS {
        app.tab = tab;
        assert_eq!(red(&app), "", "{name}");
    }
    app.tab = Tab::Inbox;
    app.found.push(found("battery"));
    assert_eq!(red(&app), "1 alarm only you can fix: see 5 Findings");
}

/// Reads on a light and on a dark ground: no cell has a fixed colour, and only the chosen row
/// and the tab on screen are swapped.
#[tokio::test]
async fn no_tab_has_a_ground_of_its_own() {
    let (mut app, hub) = started().await;
    app.found = findings(&app.state, Utc::now());
    for (tab, name) in TABS {
        app.tab = tab;
        for (w, h) in SIZES {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| draw(f, &app, &hub, Utc::now())).unwrap();
            for c in term.backend().buffer().content() {
                assert_eq!(c.bg, Color::Reset, "{name}");
                assert!(!matches!(
                    c.fg,
                    Color::Indexed(_) | Color::Black | Color::White
                ));
            }
        }
    }
}

#[tokio::test]
async fn agents_and_tasks_begin_with_what_is_blocked_and_a_refresh_keeps_the_choice() {
    let (mut app, hub) = started().await;
    let set = |s: &mut State, name: &str, to: AgentState| {
        s.agents.get_mut(&agent(name)).unwrap().state = to;
    };
    {
        let mut s = hub[0].state.lock().unwrap();
        set(&mut s, "checkout-lead", AgentState::Idle);
        set(&mut s, "search-lead", AgentState::Blocked);
    }
    refresh(&mut app, &hub).await;
    let order = |app: &App, tab| {
        let ids = app.ids(tab).into_iter();
        ids.map(|id| short(&id).to_string()).collect::<Vec<_>>()
    };
    let want = ["search-lead", "coordinator", "prices-lead", "checkout-lead"];
    assert_eq!(order(&app, Tab::Agents), want);
    let tasks = app.ids(Tab::Tasks);
    assert_eq!(
        tasks,
        ["task:shop/90", "task:shop/88"],
        "the blocked one first"
    );

    // The choice stays on the agent when it moves, and the key still means it.
    app.tab = Tab::Agents;
    assert!(app.choose(Tab::Agents, &agent("prices-lead")));
    set(
        &mut hub[0].state.lock().unwrap(),
        "prices-lead",
        AgentState::Blocked,
    );
    refresh(&mut app, &hub).await;
    assert_eq!(order(&app, Tab::Agents)[0], "prices-lead");
    assert_eq!(app.chosen(), Some(agent("prices-lead")));
    keys(&mut app, &hub, "t").await;
    assert!(matches!(&app.mode, Mode::Input(Input::Tell(a), _) if *a == agent("prices-lead")));
    app.mode = Mode::Normal;
    for (w, wide) in [(80, false), (120, true)] {
        let shown = drawn(&app, &hub, w, 24);
        assert!(shown.contains("checkout-lead") && shown.contains("blocked"));
        assert_eq!(
            shown.contains("BRANCH") && shown.contains("HOST"),
            wide,
            "{shown}"
        );
    }
}

#[tokio::test]
async fn what_is_cut_has_a_mark_and_what_is_not_known_is_left_out() {
    let (mut app, hub) = started().await;
    app.tab = Tab::Tasks;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains(" Publish the pricing p…\n"), "{shown}");
    assert!(
        shown.contains("task:shop/90  Publish the pricing page\n"),
        "{shown}"
    );
    app.tab = Tab::Agents;
    assert!(app.choose(Tab::Agents, &agent("prices-lead")));
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains(" 88 Compare the plans side b…\n"), "{shown}");
    assert!(
        !shown.contains("· pane") && !shown.contains(" · -"),
        "{shown}"
    );
    assert!(shown.contains("prices-lead  working for 0s\n"), "{shown}");
    keys(&mut app, &hub, "t").await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("Enter check and send   Esc cancel"),
        "{shown}"
    );
}

#[tokio::test]
async fn a_refresh_keeps_the_second_of_two_like_findings() {
    let (mut app, _) = started().await;
    let like = |n: u32| crate::doctor::finding("missing", "gh", format!("line {n}"));
    let ids = vec!["missing gh".to_string(); 2];
    app.found = vec![like(1), like(2)];
    assert_eq!(app.ids(Tab::Findings), ids);
    app.tables[Tab::Findings as usize].select(Some(1));
    app.keep(vec![(Tab::Findings, Some(ids[1].clone()))]);
    assert_eq!(app.tables[Tab::Findings as usize].selected(), Some(1));
    // Gone from its place, the choice follows the id; gone altogether, it stays in the table.
    app.found = vec![like(1), crate::doctor::finding("tick", "h", String::new())];
    app.keep(vec![(Tab::Findings, Some(ids[1].clone()))]);
    assert_eq!(app.tables[Tab::Findings as usize].selected(), Some(0));
}

#[test]
fn the_help_fits_the_smallest_screen_and_names_every_tab() {
    let shown = drawn(
        &App {
            mode: Mode::Help,
            ..App::new()
        },
        &Hub::new(State::default()),
        80,
        24,
    );
    for line in HELP.lines() {
        assert!(line.chars().count() <= 76, "{line}");
        assert!(shown.contains(line.trim_end()), "cut: {line}\n{shown}");
    }
    for (i, (_, name)) in TABS.iter().enumerate() {
        assert!(HELP.contains(&format!("\n{} {name}", i + 1)), "{name}");
    }
}

#[tokio::test]
async fn every_footer_is_whole_and_short_at_80_columns() {
    let (mut app, _) = started().await;
    for (tab, name) in TABS {
        app.tab = tab;
        let line = footer(&app, "studio");
        assert!(line.width() <= 80, "{name}");
        let text = line.to_string();
        assert!(
            text.contains("? all keys") && text.contains("q quit"),
            "{name}"
        );
        assert!(
            line.spans
                .iter()
                .filter(|s| s.style.add_modifier.contains(Modifier::BOLD))
                .count()
                <= 5
        );
    }
}

#[test]
fn an_empty_tab_says_what_is_not_there() {
    let hub = Hub::new(State::default());
    for (tab, want) in [
        (Tab::Findings, "No finding."),
        (Tab::Worktrees, "No worktree."),
        (Tab::Tasks, "No open task."),
        (Tab::Agents, "No agent is up."),
    ] {
        let mut app = App { tab, ..App::new() };
        assert!(!drawn(&app, &hub, 80, 24).contains(want), "not read yet");
        app.known = true;
        assert!(drawn(&app, &hub, 80, 24).contains(want), "{want}");
    }
}

#[test]
fn text_is_wrapped_at_words_and_cut_with_a_mark() {
    let line = Line::from(vec!["one two ".bold(), "three four".into()]);
    let got: Vec<String> = wrap(&line, 10, 2).iter().map(Line::to_string).collect();
    assert_eq!(got, ["one two", "  three", "  four"]);
    let long: Vec<String> = (wrap(&Line::raw("a".repeat(25)), 10, 0).iter())
        .map(Line::to_string)
        .collect();
    assert_eq!(long.concat(), "a".repeat(25));
    assert!(long.iter().all(|l| l.len() <= 10));
    assert_eq!(wrap(&Line::raw(""), 10, 0).len(), 1);
    assert_eq!(
        (cut("prices-lead", 7), cut("short", 7)),
        ("prices…".into(), "short".into())
    );
}
