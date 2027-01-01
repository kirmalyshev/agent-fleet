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
    /// Each press as it arrived, and each Undo, by the held answer it named.
    pub(super) presses: std::sync::Mutex<Vec<Press>>,
    pub(super) undone: std::sync::Mutex<Vec<String>>,
    /// How long it holds an answer; `None`: a hub that holds none.
    pub(super) holds: std::sync::Mutex<Option<Duration>>,
    /// The board's "Send it back"; `None`: a hub with no such button.
    pub(super) offers: std::sync::Mutex<Option<String>>,
    /// How often it was asked for the board, and whether it refuses that.
    pub(super) asked: std::sync::Mutex<usize>,
    pub(super) board_fails: std::sync::Mutex<bool>,
    /// The pages handed to a browser, and whether there is one and it takes them.
    pub(super) pages: std::sync::Mutex<Vec<String>>,
    pub(super) browser: std::sync::Mutex<Option<bool>>,
}

impl Hub {
    pub(super) fn new(state: State) -> [Hub; 1] {
        [Hub {
            state: std::sync::Mutex::new(state),
            got: Default::default(),
            refuses: Default::default(),
            presses: Default::default(),
            undone: Default::default(),
            holds: Default::default(),
            offers: Default::default(),
            asked: Default::default(),
            board_fails: Default::default(),
            pages: Default::default(),
            browser: Default::default(),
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
    async fn answer(&self, ask: &str, press: &Press) -> Result<Option<Held>> {
        self.got
            .lock()
            .unwrap()
            .push((ask.into(), press.text.clone(), press.approve));
        self.presses.lock().unwrap().push(press.clone());
        match self.refuses.lock().unwrap().take() {
            Some(e) => Err(e),
            None => Ok(self.holds.lock().unwrap().map(|left| Held {
                held: "h1".into(),
                left,
            })),
        }
    }
    async fn undo(&self, _: &str, held: &str) -> Result<()> {
        self.undone.lock().unwrap().push(held.into());
        match self.refuses.lock().unwrap().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
    async fn send_back(&self, _: &str) -> Result<Option<String>> {
        *self.asked.lock().unwrap() += 1;
        if *self.board_fails.lock().unwrap() {
            anyhow::bail!("refused");
        }
        Ok(self.offers.lock().unwrap().clone())
    }
    fn open_page(&self, address: &str) -> Option<mpsc::Receiver<bool>> {
        self.pages.lock().unwrap().push(address.into());
        let takes = (*self.browser.lock().unwrap())?;
        let (tx, rx) = mpsc::channel();
        tx.send(takes).unwrap();
        Some(rx)
    }
    fn cli(&self) -> Vec<String> {
        ["sh", "-c", "echo one; echo two", "agent-fleet"]
            .map(str::to_string)
            .to_vec()
    }
    fn instance(&self) -> &str {
        "demo"
    }
    async fn hub(&self) -> String {
        "http://127.0.0.1:7710".into()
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
        builds: None,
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
pub(super) const PLAN: &str = "Which plan should the pricing page show first?";
pub(super) const BUTTON: &str = "What should the order button say?";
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

pub(super) fn id_of(s: &State, question: &str) -> String {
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
    let job = question::job(app).expect("a write under way");
    let got = question::run(&hub[0], job).await;
    question::done(app, got);
}

/// Asks the hub about the button, as the main loop does after a key.
pub(super) async fn offer(app: &mut App, hub: &[Hub; 1]) {
    if let Some(job) = question::to_offer(app) {
        let got = question::run(&hub[0], job).await;
        question::done(app, got);
    }
}

pub(super) async fn started() -> (App, [Hub; 1]) {
    let hub = Hub::new(with_agents(State::fold(&events())));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    (app, hub)
}

pub(super) fn drawn(app: &App, hub: &[Hub; 1], w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| draw(f, app, hub, Utc::now())).unwrap();
    let cells = term.backend().buffer().content();
    let line = |l: &[ratatui::buffer::Cell]| l.iter().map(|c| c.symbol()).collect::<String>();
    let lines = cells.chunks(w as usize).map(line);
    lines.map(|l| l.trim_end().to_string() + "\n").collect()
}

pub(super) fn step(app: &App) -> &At {
    &app.open.as_ref().expect("a question open").step
}

pub(super) const SIZES: [(u16, u16); 2] = [(80, 24), (120, 40)];

#[tokio::test]
async fn it_opens_on_what_waits_and_says_how_much() {
    let (app, hub) = started().await;
    for (w, h) in SIZES {
        let shown = drawn(&app, &hub, w, h);
        for want in [
            "4 wait for you",
            " 1 Inbox 4 ",
            " 7 Health",
            "› Which plan should the pricing page show",
            "Blocks work",
            "Not urgent",
            "prices-lead",
            "1  Yearly first · the saving is shown next to the price   recommended",
            "For: Visitors see what a plan costs in a year",
            "Enter open and answer",
            "? keys",
            "q quit",
        ] {
            assert!(shown.contains(want), "{w}x{h} lacks {want:?}\n{shown}");
        }
        // The chosen question is no merge card.
        assert!(!shown.contains("A approve"), "{shown}");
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
        shown.matches("Nothing waits for you.").count(),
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
    assert!(question::job(&app).is_none());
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

/// What a client says when nothing listens where the hub was. Port 1, not a port just freed: a
/// test beside this one may take that.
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
        // It stands under "Answered", so only an approval has a word of its own.
        assert!(list.contains("\n  Answered\n"), "{list}");
        assert_eq!(row.ends_with("Approved"), says == "Approved", "{row}");
        assert!(!row.contains("Answered"), "{row}");
        keys(&mut app, &hub, "⏎").await;
        let open = drawn(&app, &hub, 80, 24);
        let head = format!("ago · {}\n", says.to_lowercase());
        assert!(open.contains(&head), "{open}");
        assert!(open.contains(&format!("\n{says} ")), "{open}");
        assert!(!open.contains(not), "{open}");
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
    // Wrapped at 80 columns, and whole.
    let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    let want = "Approve the merge, and tell prices-lead “yes, go”? y approve any other key: no";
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
        let merge = |q| AskRaised {
            rule: Some("merge approval".into()),
            ..ask(q, &options)
        };
        let two = [PLAN, BUTTON].map(|q| Known::AskRaised(merge(q)));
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
    let merge = id_of(&app.state, MERGE);
    assert!(app.choose(Tab::Inbox, &merge));
    keys(&mut app, &hub, "⏎Ayes").await;
    line(&app, "demo: Approve: yes█");
    keys(&mut app, &hub, "⏎").await;
    line(&app, "demo: Approve the merge, and tell prices-lead “yes”?");
    keys(&mut app, &hub, "n⎋⎋").await;
    let plan = id_of(&app.state, PLAN);
    assert!(app.choose(Tab::Inbox, &plan));
    keys(&mut app, &hub, "⏎1").await;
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
    let Some(question::Job::Answer(_, press)) = question::job(&app) else {
        panic!("an answer under way");
    };
    let sent = press.text;
    assert_eq!(sent, "Yes — merge\nB");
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
                let goes = question::job(&app).is_some();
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
        assert!(question::job(&app).is_some());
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
    let said = shown.matches("Nothing waits for you.").count();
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
            "no output — kill: agent-fleet kill 4121",
            false,
            true,
        ),
        (
            "hung",
            "mini:4121",
            "no output — kill: agent-fleet kill 4121",
            false,
            false,
        ),
    ] {
        app.found = vec![crate::doctor::finding(kind, subject, detail.into())];
        app.tables[Tab::Findings as usize].select(Some(0));
        let line = footer(&app, "studio", 80).to_string();
        assert_eq!(line.contains("Enter go to it"), go, "{subject}: {line}");
        assert_eq!(line.contains("K kill"), kill, "{subject}: {line}");
    }
}

#[tokio::test]
async fn a_long_kind_of_finding_is_whole_or_marked() {
    let (mut app, hub) = started().await;
    app.tab = Tab::Findings;
    let long = |kind| crate::doctor::finding(kind, "mini", "detail ".repeat(20));
    app.found = crate::doctor::ONLY_YOU.map(|(kind, _)| long(kind)).to_vec();
    for (kind, _) in crate::doctor::ONLY_YOU {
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
        assert!(question::job(&app).is_none(), "{want}");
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
    assert!(app.jobs.is_empty() && question::job(&app).is_some());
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
    let undo = question::Undo {
        held: "h1".into(),
        until: Instant::now(),
    };
    let moves = || {
        [
            Move::Pick(a.clone()),
            Move::Write(question::For::Own),
            Move::Say(a.clone()),
            Move::Yes,
            Move::No,
            Move::Sent(None),
            Move::Failed,
            Move::Undo,
            Move::Undone,
            Move::Late,
        ]
    };
    for (from, takes) in [
        (At::Reading, &[0, 1][..]),
        (At::Writing(question::For::Own), &[2, 4]),
        (At::Asking(a.clone()), &[3, 4]),
        (At::Sending(a.clone()), &[5, 6]),
        (At::Sent(a.clone(), None), &[]),
        (At::Sent(a.clone(), Some(undo.clone())), &[7]),
        (At::Undoing(a.clone(), undo.clone()), &[6, 8, 9]),
    ] {
        let taken: Vec<usize> = (moves().map(|m| from.next(m).is_some()).iter().enumerate())
            .filter_map(|(at, yes)| yes.then_some(at))
            .collect();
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
    assert_eq!(red(&app), "1 alarm only you can fix: see 7 Health");
}

#[tokio::test]
async fn an_alarm_only_you_can_fix_says_what_to_do() {
    let (mut app, hub) = started().await;
    let found = |kind| crate::doctor::finding(kind, "mini", "14%, not charging".into());
    app.found = vec![found("battery"), found("hung")];
    app.tab = Tab::Findings;
    for (at, says) in [(0, true), (1, false)] {
        app.tables[Tab::Findings as usize].select(Some(at));
        let shown = drawn(&app, &hub, 80, 24);
        assert_eq!(shown.contains("What to do: "), says, "{shown}");
        assert_eq!(shown.contains("Plug it in: at 0%"), says);
        assert!(shown.contains("14%, not charging"));
    }
    // A command in the words has no quotes and is heavier.
    let line = what_to_do("Run `agent-fleet doctor` there.");
    assert_eq!(
        line.to_string(),
        "What to do: Run agent-fleet doctor there."
    );
    assert!(line.spans[2].style.add_modifier.contains(Modifier::BOLD));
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
    keys(&mut app, &hub, "m").await;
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
    keys(&mut app, &hub, "m").await;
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
    for page in &PAGES {
        let named = format!("\n{} {}", page.number, page.name);
        assert!(HELP.contains(&named), "{named}");
        for list in page.lists.iter().filter(|_| page.lists.len() > 1) {
            assert!(HELP.contains(&format!("{}: ", list.name())));
        }
    }
}

/// Every list is in one tab, and `TABS` stands in the order of `Tab`: a table is found by it.
#[test]
fn every_list_has_its_place() {
    for (i, (tab, name)) in TABS.iter().enumerate() {
        assert_eq!((*tab as usize, tab.name()), (i, *name));
        assert_eq!(PAGES.iter().filter(|p| p.lists.contains(tab)).count(), 1);
    }
}

#[tokio::test]
async fn the_tabs_are_one_line_and_a_tab_of_three_names_them() {
    let (mut app, hub) = started().await;
    for (tab, _) in TABS {
        app.tab = tab;
        let lines: Vec<String> = tab_lines(&app, 80).iter().map(Line::to_string).collect();
        assert!(
            lines[0].starts_with(" 1 Inbox 4 ") && lines[0].contains(" 7 Health "),
            "{lines:?}"
        );
        let three = PAGES[tab.page()].lists.len() == 3;
        assert_eq!(lines.len(), 1 + usize::from(three), "{lines:?}");
    }
    let press = async |app: &mut App, code| {
        assert!(press(app, &hub, code).await);
        app.tab
    };
    app.tab = Tab::Inbox;
    let one = |c| KeyCode::Char(c);
    assert!(press(&mut app, one('6')).await == Tab::Worktrees);
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("Worktrees   Resources   Flow   Tab next"),
        "{shown}"
    );
    assert!(press(&mut app, KeyCode::Tab).await == Tab::Resources);
    assert!(press(&mut app, KeyCode::Tab).await == Tab::Flow);
    assert!(press(&mut app, KeyCode::Tab).await == Tab::Worktrees);
    assert!(press(&mut app, KeyCode::BackTab).await == Tab::Flow);
    assert!(press(&mut app, KeyCode::Right).await == Tab::Findings);
    assert!(press(&mut app, KeyCode::Right).await == Tab::Inbox);
    assert!(press(&mut app, KeyCode::Left).await == Tab::Findings);
    assert!(press(&mut app, KeyCode::Tab).await == Tab::Machines);
    assert!(press(&mut app, one('7')).await == Tab::Findings);
    assert!(press(&mut app, one('5')).await == Tab::Rules);
    // No tab has this number: nothing happens, and nothing speaks of it.
    assert!(press(&mut app, one('8')).await == Tab::Rules);
    assert_eq!(app.fresh_note(), None);
}

#[tokio::test]
async fn a_machines_numbers_are_whole_at_80_columns() {
    let (mut app, hub) = started().await;
    let host = serde_json::json!({
        "ts": Utc::now(), "agents": 3,
        "disk_free": 1_210_400_000_000u64, "disk_total": 3_994_700_000_000u64,
        "machine": {
            "load1": 112.4, "load5": 101.5, "load15": 100.2, "cores": 128,
            "memory_used": 128_100_000_000u64, "memory_total": 274_900_000_000u64,
            "swap_used": 0, "swap_total": 0,
        },
    });
    let host: crate::state::Host = serde_json::from_value(host).unwrap();
    app.state
        .hosts
        .insert("a-machine-with-a-long-name".into(), host);
    app.tab = Tab::Machines;
    let shown = drawn(&app, &hub, 80, 24);
    for whole in [
        "112.4/101.5/100.2 · 128",
        "128.1/274.9 GB",
        "1210.4/3994.7 GB",
        " 0s",
        "…",
    ] {
        assert!(shown.contains(whole), "lacks {whole}\n{shown}");
    }
}

#[tokio::test]
async fn a_limit_is_removed_only_where_one_is_chosen() {
    let (mut app, hub) = started().await;
    let hold = serde_json::json!({
        "host": "studio", "resource": "sim", "holder": null, "waiting": [],
    });
    let limit = serde_json::json!({
        "host": "studio", "name": "native", "resources": ["sim"], "max": 1,
    });
    let held = serde_json::from_value(hold).unwrap();
    app.state.resources.insert("studio:sim".into(), held);
    let limit = serde_json::from_value(limit).unwrap();
    app.state.limits.insert("studio:native".into(), limit);
    app.tab = Tab::Resources;
    for (at, offered) in [(0, false), (1, true)] {
        app.tables[Tab::Resources as usize].select(Some(at));
        assert_eq!(drawn(&app, &hub, 80, 24).contains("U remove it"), offered);
        keys(&mut app, &hub, "U").await;
        assert_eq!(matches!(app.mode, Mode::Confirm(..)), offered);
    }
}

#[tokio::test]
async fn every_footer_is_whole_and_short_at_80_columns() {
    let (mut app, _) = super::goals::with_goals().await;
    for (tab, name) in TABS {
        app.tab = tab;
        let line = footer(&app, "studio", 80);
        assert!(line.width() <= 80, "{name}");
        let text = line.to_string();
        assert!(text.contains("? ") && text.contains("q quit"), "{name}");
        assert!(
            line.spans
                .iter()
                .filter(|s| s.style.add_modifier.contains(Modifier::BOLD))
                .count()
                <= 6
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

/// What does not fit in a list is counted under it, its names apart, and so is a lower part cut.
#[tokio::test]
async fn a_cut_list_says_how_many_more() {
    let (mut app, hub) = super::goals::with_goals().await;
    let count = |rule: &str, word: &str| -> usize {
        let before = rule.split_once(word).map(|(b, _)| b);
        let n = before.and_then(|b| b.split(' ').next_back());
        n.map_or(0, |n| n.parse().unwrap())
    };
    for tab in [Tab::Inbox, Tab::Goals, Tab::Agents, Tab::Tasks] {
        app.turn(tab);
        for h in [14, 16, 24, 40] {
            let mut heights = std::collections::HashSet::new();
            for at in 0..app.rows() {
                app.tables[tab as usize].select(Some(at));
                let shown = drawn(&app, &hub, 80, h);
                let lines: Vec<&str> = shown.lines().collect();
                let under = lines.iter().position(|l| l.starts_with('─')).unwrap();
                heights.insert(under);
                let names: Vec<_> = groups(&app).into_iter().map(|(_, n)| n).collect();
                let rows = lines[..under].iter().skip(3).filter(|l| {
                    let is_name = names.iter().any(|n| l.trim() == n);
                    !l.is_empty()
                        && !is_name
                        && !l.starts_with("  GOAL")
                        && !l.starts_with("  AGENT")
                        && !l.starts_with("  TASK")
                });
                let all = rows.count()
                    + count(lines[under], " more above ↑")
                    + count(lines[under], " more below ↓");
                assert_eq!(all, app.rows(), "{h} {at}\n{shown}");
            }
            assert_eq!(heights.len(), 1, "the list is as high for every row");
        }
    }
    app.turn(Tab::Inbox);
    app.tables[0].select(Some(0));
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("─ 1 more below ↓\n"), "{shown}");
    // The lower part ends after the first of three choices.
    assert!(shown.contains("─ more below ↓\n"), "{shown}");
    assert!(!drawn(&app, &hub, 120, 40).contains("more below"));
}

/// A key stands in the last line only on a row where it does something.
#[tokio::test]
async fn the_keys_go_by_the_row() {
    let (mut app, hub) = super::goals::with_goals().await;
    let foot = |app: &App| footer(app, "studio", 80).to_string();
    app.turn(Tab::Tasks);
    app.choose(Tab::Tasks, "task:shop/12");
    assert!(
        foot(&app).starts_with("B unblock   a assign   g its goal   ?"),
        "{}",
        foot(&app)
    );
    app.choose(Tab::Tasks, "task:shop/10");
    let work = "a assign   d done   p its pane   g its goal   ?";
    assert!(foot(&app).starts_with(work), "{}", foot(&app));

    let folder = tempfile::tempdir().unwrap();
    for (path, host, left) in [
        (folder.path().join("gone"), "studio", true),
        (folder.path().join("gone"), "mini", false),
        (folder.path().to_path_buf(), "studio", false),
    ] {
        let procs = serde_json::json!({"procs": {
            "host": host, "path": path, "procs": 1, "rss_kb": 1, "cpu_pct": 0,
            "names": ["node"], "pids": [41], "orphaned": true,
        }, "ts": Utc::now()});
        app.state.worktree_procs.clear();
        let procs = serde_json::from_value(procs).unwrap();
        app.state.worktree_procs.insert("studio:left".into(), procs);
        app.turn(Tab::Worktrees);
        assert!(app.choose(Tab::Worktrees, "studio:left"));
        assert_eq!(foot(&app).contains("K kill what it left"), left);
        assert!(!foot(&app).contains("x remove"));
        keys(&mut app, &hub, "K").await;
        assert_eq!(matches!(app.mode, Mode::Confirm(..)), left);
        app.mode = Mode::Normal;
    }
}

#[tokio::test]
async fn a_process_of_another_machine_says_where_its_command_is_run() {
    let (mut app, hub) = started().await;
    app.turn(Tab::Findings);
    let here = hub[0].host();
    for (subject, detail, there) in [
        (
            "far:41",
            "node (pid 41) hung 9m: no output — kill: agent-fleet kill 41 42",
            true,
        ),
        (
            "far:/w/gone",
            "2 processes (node) still running, 9 MB: kill 41 42",
            true,
        ),
        (
            &*format!("{here}:41"),
            "hung 9m — kill: agent-fleet kill 41 42",
            false,
        ),
    ] {
        app.found = vec![crate::doctor::finding("hung", subject, detail.into())];
        app.tables[Tab::Findings as usize].select(Some(0));
        let shown = drawn(&app, &hub, 120, 40);
        let line = "\nOn far, run agent-fleet --instance demo kill 41 42\n";
        assert_eq!(shown.contains(line), there, "{shown}");
        let end = detail.split([':', '—']).next().unwrap().trim_end();
        assert!(shown.contains(&format!("\n{end}")), "{shown}");
    }
}

/// One the fleet only reports: `agent-fleet kill` refuses it, so no key offers it and no line
/// names that command.
#[tokio::test]
async fn a_process_the_fleet_only_reports_is_a_persons_to_end() {
    let (mut app, hub) = started().await;
    app.turn(Tab::Findings);
    let here = hub[0].host();
    let detail = "reparented 42, its folders still exist; started 3h ago — a person can: kill 42";
    for on in ["far", &here] {
        app.found = vec![crate::doctor::finding(
            "orphan",
            format!("{on}:42"),
            detail.into(),
        )];
        app.tables[Tab::Findings as usize].select(Some(0));
        let shown = drawn(&app, &hub, 120, 40);
        assert!(shown.contains(&format!("\n{detail}\n")), "{shown}");
        assert_eq!(
            shown.contains("\nOn far, run kill 42\n"),
            on == "far",
            "{shown}"
        );
        assert!(
            !shown.contains("agent-fleet kill") && !shown.contains("K kill"),
            "{shown}"
        );
        keys(&mut app, &hub, "K").await;
        assert!(matches!(app.mode, Mode::Normal));
        let why = format!("The fleet may not stop it. A person can, on {on}: kill 42");
        assert_eq!(app.fresh_note(), Some(&*why));
    }
}

/// `b` is there only where the hub's board has the button, and sends what that button sends.
#[tokio::test]
async fn b_sends_a_card_back_only_where_the_board_has_the_button() {
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "⏎").await;
    // A hub older than the button names nobody.
    offer(&mut app, &hub).await;
    for size in SIZES {
        let shown = drawn(&app, &hub, size.0, size.1);
        assert!(!shown.contains("Send it back"), "{shown}");
    }
    keys(&mut app, &hub, "b").await;
    assert_eq!(*step(&app), At::Reading);

    *hub[0].offers.lock().unwrap() = Some(agent("prices-lead"));
    keys(&mut app, &hub, "⎋⏎").await;
    offer(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(
        shown.contains("  b  Send it back: prices-lead decides"),
        "{shown}"
    );
    keys(&mut app, &hub, "b").await;
    let shown = drawn(&app, &hub, 80, 24);
    let asked = "Send it back: prices-lead decides?   y send   any other key do not send";
    assert!(shown.contains(asked), "{shown}");
    assert!(hub[0].got().is_empty(), "nothing goes before y");
    keys(&mut app, &hub, "y").await;
    send(&mut app, &hub).await;
    let press = hub[0].presses.lock().unwrap()[0].clone();
    assert_eq!(
        (press.text.as_str(), press.approve, press.avoidable),
        ("Decide this yourself", false, true)
    );
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Sent back: prices-lead decides"), "{shown}");
}

#[tokio::test]
async fn words_typed_go_with_a_card_sent_back() {
    let (mut app, hub) = started().await;
    *hub[0].offers.lock().unwrap() = Some(agent("prices-lead"));
    keys(&mut app, &hub, "⏎").await;
    offer(&mut app, &hub).await;
    keys(&mut app, &hub, "wkeep it cheap⎋b").await;
    let shown = drawn(&app, &hub, 120, 40);
    let asked = "Send it back: prices-lead decides, with “keep it cheap”?";
    assert!(shown.contains(asked), "{shown}");
    keys(&mut app, &hub, "y").await;
    send(&mut app, &hub).await;
    assert_eq!(
        hub[0].got(),
        [("Decide this yourself — keep it cheap".to_string(), false)]
    );
}

/// A merge card has no such button, so the hub is not even asked for one.
#[tokio::test]
async fn a_merge_card_has_no_send_back() {
    let (mut app, hub) = started().await;
    *hub[0].offers.lock().unwrap() = Some(agent("prices-lead"));
    let merge = id_of(&app.state, MERGE);
    assert!(app.choose(Tab::Inbox, &merge));
    keys(&mut app, &hub, "⏎").await;
    assert!(question::to_offer(&mut app).is_none());
    keys(&mut app, &hub, "b").await;
    assert_eq!(*step(&app), At::Reading);
}

#[tokio::test]
async fn a_card_that_was_sent_back_says_so() {
    let mut log = events();
    let ask = id_of(&State::fold(&log), PLAN);
    let mut back = event(
        "prices-lead",
        1,
        Known::AskAnswered(AskAnswered {
            answer: "Decide this yourself".into(),
            approve: false,
            approves: None,
            msg: "m1".into(),
            rule: None,
            why: None,
            avoidable: Some(true),
        }),
        None,
    );
    back.re = Some(ask.clone());
    // Only the board writes as the person.
    back.actor = Actor {
        kind: ActorKind::Human,
        id: crate::event::BOARD_ACTOR.into(),
    };
    log.push(back);
    let hub = Hub::new(with_agents(State::fold(&log)));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    assert!(app.choose(Tab::Inbox, &ask));
    keys(&mut app, &hub, "⏎").await;
    for size in SIZES {
        let shown = drawn(&app, &hub, size.0, size.1);
        assert!(shown.contains("Sent back: prices-lead decides"), "{shown}");
        assert!(!shown.contains("Decide this yourself"), "{shown}");
    }
}

/// An answer the hub holds can be taken back; the same words pressed again are a new press.
#[tokio::test]
async fn u_takes_back_an_answer_the_hub_holds() {
    let (mut app, hub) = started().await;
    *hub[0].holds.lock().unwrap() = Some(Duration::from_secs(60));
    keys(&mut app, &hub, "⏎1y").await;
    send(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Sent.   u undo"), "{shown}");

    // The Undo that does not arrive leaves the key.
    *hub[0].refuses.lock().unwrap() = Some(away().await);
    keys(&mut app, &hub, "u").await;
    send(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 120, 40);
    assert!(shown.contains("Undo not confirmed"), "{shown}");
    assert!(shown.contains("u undo"), "{shown}");

    keys(&mut app, &hub, "u").await;
    assert!(drawn(&app, &hub, 80, 24).contains("Taking it back"));
    send(&mut app, &hub).await;
    assert_eq!(*step(&app), At::Reading);
    assert_eq!(*hub[0].undone.lock().unwrap(), ["h1", "h1"]);
    assert!(drawn(&app, &hub, 80, 24).contains("Taken back: nothing was sent."));
    keys(&mut app, &hub, "1y").await;
    send(&mut app, &hub).await;
    let presses = hub[0].presses.lock().unwrap();
    assert_ne!(presses[0].id, presses[1].id);
}

#[tokio::test]
async fn an_undo_that_came_too_late_says_what_went() {
    let (mut app, hub) = started().await;
    *hub[0].holds.lock().unwrap() = Some(Duration::from_secs(60));
    keys(&mut app, &hub, "⏎1y").await;
    send(&mut app, &hub).await;
    *hub[0].refuses.lock().unwrap() = Some(
        crate::client::Refused {
            status: reqwest::StatusCode::CONFLICT,
            message: "too late to undo".into(),
        }
        .into(),
    );
    keys(&mut app, &hub, "u").await;
    send(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 120, 40);
    let late = "Undo came too late: “Yearly first” was already sent.";
    assert!(shown.contains(late), "{shown}");
    assert!(!shown.contains("u undo"), "{shown}");
}

#[tokio::test]
async fn an_answer_whose_time_is_over_offers_no_undo() {
    let (mut app, hub) = started().await;
    *hub[0].holds.lock().unwrap() = Some(Duration::ZERO);
    keys(&mut app, &hub, "⏎1y").await;
    send(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Sent to prices-lead."), "{shown}");
    assert!(!shown.contains("u undo"), "{shown}");
    keys(&mut app, &hub, "u").await;
    assert!(question::job(&app).is_none());
}

/// The same words after a lost reply are the same press: the hub takes it once.
#[tokio::test]
async fn a_lost_reply_is_sent_again_as_the_same_press() {
    let (mut app, hub) = started().await;
    *hub[0].refuses.lock().unwrap() = Some(anyhow::Error::new(crate::client::Refused {
        status: reqwest::StatusCode::BAD_GATEWAY,
        message: String::new(),
    }));
    keys(&mut app, &hub, "⏎1y").await;
    send(&mut app, &hub).await;
    keys(&mut app, &hub, "1y").await;
    send(&mut app, &hub).await;
    let presses = hub[0].presses.lock().unwrap();
    assert_eq!(presses[0].id, presses[1].id);
}

/// `A` is left only on a merge card that marks no yes: nothing else can approve that one.
#[tokio::test]
async fn a_stands_only_on_a_merge_card_without_a_marked_yes() {
    let (mut app, hub) = started().await;
    keys(&mut app, &hub, "A").await;
    assert!(app.open.is_none(), "the plan is no merge card");
    keys(&mut app, &hub, "⏎A").await;
    assert_eq!(*step(&app), At::Reading);
    assert!(!drawn(&app, &hub, 80, 24).contains("A approve"));
    keys(&mut app, &hub, "⎋").await;
    let merge = id_of(&app.state, MERGE);
    assert!(app.choose(Tab::Inbox, &merge));
    assert!(drawn(&app, &hub, 80, 24).contains("A approve"));
}

/// The newest three proposals stand last in the Inbox and are not counted.
#[tokio::test]
async fn proposed_work_stands_last_and_is_not_counted() {
    let mut log = events();
    for (n, text) in [
        "Oldest idea",
        "Older idea",
        "Newer idea",
        "Cache the pages at the edge",
    ]
    .iter()
    .enumerate()
    {
        let made = crate::event::ProposalMade {
            proposal: format!("idea-{n}"),
            project: "shop".into(),
            text: (*text).into(),
            gain: Some("pages open sooner".into()),
            cost: Some("two days".into()),
        };
        let at = 100 - n as i64;
        log.push(event("prices-lead", at, Known::ProposalMade(made), None));
    }
    let hub = Hub::new(with_agents(State::fold(&log)));
    let mut app = App::new();
    refresh(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 120, 40);
    assert!(shown.contains(" 1 Inbox 4 "), "{shown}");
    assert!(shown.contains("4 wait for you"), "{shown}");
    assert!(shown.contains("Proposed by agents"), "{shown}");
    assert!(!shown.contains("Oldest idea"), "{shown}");
    let last = app.ids(Tab::Inbox).pop().unwrap();
    assert_eq!(last, "proposal idea-1");
    assert!(app.choose(Tab::Inbox, "proposal idea-3"));
    for size in SIZES {
        let shown = drawn(&app, &hub, size.0, size.1);
        for want in ["Enter read", "o on the board", "p its pane"] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
    }
    keys(&mut app, &hub, "⏎").await;
    let shown = drawn(&app, &hub, 80, 24);
    for want in [
        "Proposed by agents",
        "Cache the pages at the edge",
        "Gain pages open sooner",
        "Cost two days",
        "1 more in shop",
    ] {
        assert!(shown.contains(want), "{want}\n{shown}");
    }
    keys(&mut app, &hub, "⎋gA").await;
    assert!(app.open.is_none() && app.tab == Tab::Inbox);
    assert!(hub[0].got().is_empty());
}

/// A hub that refuses the board at once is not asked for it at every turn of the loop.
#[tokio::test]
async fn a_board_that_fails_is_asked_again_only_at_the_next_refresh() {
    let (mut app, hub) = started().await;
    *hub[0].board_fails.lock().unwrap() = true;
    keys(&mut app, &hub, "⏎").await;
    let turns = |app: &App| {
        let o = app.open.as_ref().unwrap();
        o.ask_again
            .map(|at| at.saturating_duration_since(Instant::now()))
    };
    for _ in 0..50 {
        offer(&mut app, &hub).await;
    }
    assert_eq!(*hub[0].asked.lock().unwrap(), 1);
    let wait = turns(&app).expect("asked again later");
    assert!(wait > REFRESH / 2 && wait <= REFRESH, "{wait:?}");
    // The wait is over.
    app.open.as_mut().unwrap().ask_again = Some(Instant::now());
    *hub[0].board_fails.lock().unwrap() = false;
    *hub[0].offers.lock().unwrap() = Some(agent("prices-lead"));
    for _ in 0..50 {
        offer(&mut app, &hub).await;
    }
    assert_eq!(*hub[0].asked.lock().unwrap(), 2);
    assert!(drawn(&app, &hub, 80, 24).contains("Send it back"));
}

/// A typed answer taken back is in its field again, and it says that nothing was sent; the next
/// press says nothing of it.
#[tokio::test]
async fn a_typed_answer_taken_back_says_so_over_its_field() {
    let (mut app, hub) = started().await;
    *hub[0].holds.lock().unwrap() = Some(Duration::from_secs(60));
    keys(&mut app, &hub, "⏎wlater⏎y").await;
    send(&mut app, &hub).await;
    keys(&mut app, &hub, "u").await;
    send(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Taken back: nothing was sent."), "{shown}");
    assert!(shown.contains("Your words: later█"), "{shown}");
    keys(&mut app, &hub, "⏎y").await;
    send(&mut app, &hub).await;
    let shown = drawn(&app, &hub, 80, 24);
    assert!(shown.contains("Sent.   u undo"), "{shown}");
    assert!(!shown.contains("Taken back"), "{shown}");
}

/// An answer held from before is taken back while a new one goes out: the late reply moves
/// nothing of the new one, whatever it says.
#[tokio::test]
async fn the_reply_of_an_older_undo_leaves_the_answer_on_its_way_alone() {
    for fails in [false, true] {
        let mut log = events();
        let ask = id_of(&State::fold(&log), PLAN);
        let until = Utc::now() + chrono::Duration::seconds(60);
        let held = serde_json::json!({"answer": "Yearly first", "approve": false,
            "press": "p1", "until": until});
        let held = Known::AnswerHeld(serde_json::from_value::<AnswerHeld>(held).unwrap());
        let mut held = event("prices-lead", 0, held, None);
        held.re = Some(ask.clone());
        held.actor = Actor {
            kind: ActorKind::Human,
            id: crate::event::BOARD_ACTOR.into(),
        };
        log.push(held);
        let hub = Hub::new(with_agents(State::fold(&log)));
        let mut app = App::new();
        refresh(&mut app, &hub).await;
        assert!(app.choose(Tab::Inbox, &ask));
        keys(&mut app, &hub, "⏎u").await;
        let undo = question::job(&app).expect("an Undo under way");
        // The fleet reads as open before the reply is back, and the next answer is pressed.
        *hub[0].state.lock().unwrap() = with_agents(State::fold(&events_of(&log, &ask)));
        refresh(&mut app, &hub).await;
        keys(&mut app, &hub, "1y").await;
        assert!(matches!(step(&app), At::Sending(_)), "{:?}", step(&app));
        if fails {
            *hub[0].refuses.lock().unwrap() = Some(away().await);
        }
        let got = question::run(&hub[0], undo).await;
        question::done(&mut app, got);
        assert!(matches!(step(&app), At::Sending(_)), "{:?}", step(&app));
        send(&mut app, &hub).await;
        assert!(matches!(step(&app), At::Sent(..)), "{:?}", step(&app));
    }
}

/// The log as it was before the held answer on `ask`.
fn events_of(log: &[Event], ask: &str) -> Vec<Event> {
    let before = log.iter().filter(|e| e.re.as_deref() != Some(ask));
    before.cloned().collect()
}
