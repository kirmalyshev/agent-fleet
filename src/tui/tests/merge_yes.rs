//! A card whose asker marked the yes to a merge (#2898), from the key to what the hub records.

use super::inbox::*;
use super::*;
use crate::event::{Actor, ActorKind, Envelope};

const HEAD: &str = "0123456789012345678901234567890123456789";
const OTHER: &str = "abcdef0123abcdef0123abcdef0123abcdef0123";
const NO_MERGE: &str = "Your words approve no merge.";

/// The hub itself, asked over its own routes by the client the terminal has.
pub(super) struct Real {
    client: crate::client::Client,
    http: reqwest::Client,
    base: String,
    _spool: tempfile::TempDir,
}

impl Real {
    pub(super) async fn new() -> [Real; 1] {
        let hub = crate::hub::Hub::new(crate::store::Store::memory().unwrap()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(hub, "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let spool = tempfile::tempdir().unwrap();
        [Real {
            client: crate::client::Client::new(&base, "tok".into(), spool.path().into()),
            http: reqwest::Client::new(),
            base,
            _spool: spool,
        }]
    }

    /// Raises a card and returns its id. `merges`: those its option `yes` is marked for.
    async fn raise(
        &self,
        question: &str,
        options: &[&str],
        yes: &str,
        merges: &[(u64, &str)],
    ) -> String {
        let mut data = serde_json::json!({"question": question, "options": options,
            "reference": "acme/shop#7", "rule": "merge approval"});
        if !merges.is_empty() {
            let merges: Vec<_> = (merges.iter())
                .map(|(pr, head)| serde_json::json!({"repo": "acme/shop", "pr": pr, "head": head}))
                .collect();
            data["merge_yes"] = serde_json::json!({"option": yes, "merges": merges});
        }
        let body = serde_json::json!({"type": "ask.raised", "data": data});
        self.post(serde_json::from_value(body).unwrap()).await
    }

    async fn post(&self, body: Known) -> String {
        let by = Actor {
            kind: ActorKind::Agent,
            id: agent("prices-lead"),
        };
        let e = Envelope::new(by, "shop", body).task("task:shop/1");
        let to = self.http.post(format!("{}/events", self.base));
        let got = to.bearer_auth("tok").json(&e).send().await.unwrap();
        let ok = got.status().is_success();
        assert!(ok, "{}", got.text().await.unwrap());
        e.id
    }

    /// Whether the hub has the answer to `ask` as an approval; `None`: it has none. One it holds
    /// counts: it is sent as it is held.
    async fn record(&self, ask: &str) -> Option<(String, bool)> {
        let s = self.client.state().await.unwrap();
        if let Some(p) = s.asks[ask].pending() {
            assert_eq!(s.asks[ask].merge_yes_at(), None, "not yet a yes");
            return Some((p.answer.clone(), p.approve));
        }
        let a = s.asks[ask].answered()?;
        // The merge's own reading of the card agrees with the flag wherever a mark is.
        if a.ask.merge_yes.is_some() {
            assert_eq!(s.asks[ask].merge_yes_at().is_some(), a.approve);
        }
        Some((a.answer.clone(), a.approve))
    }
}

impl Fleet for Real {
    async fn snapshot(&self) -> Result<(State, Option<String>)> {
        Ok((self.client.state().await?, None))
    }
    async fn rules(&self, project: &str) -> Result<serde_json::Value> {
        self.client.rules(project).await
    }
    async fn task(&self, _: &str, _: Known, _: Option<String>) -> Result<String> {
        unreachable!()
    }
    async fn tell(&self, _: &str, _: &str) -> Result<String> {
        unreachable!()
    }
    async fn answer(&self, ask: &str, press: &Press) -> Result<Option<Held>> {
        self.client.answer(ask, press).await
    }
    async fn undo(&self, ask: &str, held: &str) -> Result<()> {
        self.client.undo(ask, held).await
    }
    fn cli(&self) -> Vec<String> {
        vec!["agent-fleet".into()]
    }
    fn instance(&self) -> &str {
        "demo"
    }
    async fn hub(&self) -> String {
        self.base.clone()
    }
    fn host(&self) -> String {
        "studio".into()
    }
}

/// The screen as one line, however it is wrapped.
fn screen(app: &App, hub: &[Real; 1], (w, h): (u16, u16)) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| draw(f, app, hub, Utc::now())).unwrap();
    let cells = term.backend().buffer().content();
    let text: String = (cells.chunks(w as usize))
        .flat_map(|l| l.iter().map(|c| c.symbol()).chain([" "]))
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn typed(app: &mut App, hub: &[Real; 1], keys: &str) {
    for c in keys.chars() {
        let code = match c {
            '⏎' => KeyCode::Enter,
            '⎋' => KeyCode::Esc,
            c => KeyCode::Char(c),
        };
        assert!(press(app, hub, code).await, "{c} ended the app");
    }
}

/// Sends what is under way and reads the fleet again, as the main loop does.
async fn sent(app: &mut App, hub: &[Real; 1]) {
    let job = question::job(app).expect("a write under way");
    let got = question::run(&hub[0], job).await;
    question::done(app, got);
    refresh(app, hub).await;
}

async fn opened_on(hub: &[Real; 1], ask: &str) -> App {
    let mut app = App::new();
    refresh(&mut app, hub).await;
    assert!(app.choose(Tab::Inbox, ask));
    app
}

const OPTIONS: [&str; 3] = ["Yes, merge", "Yes, merge — after the release", "No, wait"];

/// Each way to answer: what is asked back, and what the hub then has.
#[tokio::test]
async fn on_a_marked_card_the_marked_option_alone_approves() {
    let yes = "Approve the merge of acme/shop#7 at 01234567? y approve";
    let to = "to prices-lead?";
    for (keys, asked, answer, approves) in [
        ("⏎1", yes.to_string(), "Yes, merge", true),
        (
            "⏎2",
            format!("Send “Yes, merge — after the release” {to} y send"),
            OPTIONS[1],
            false,
        ),
        (
            "⏎3",
            format!("Send “No, wait” {to} y send"),
            "No, wait",
            false,
        ),
        (
            "⏎wFine, merge it⏎",
            format!("Send “Fine, merge it” {to} {NO_MERGE} y send"),
            "Fine, merge it",
            false,
        ),
        (
            "⏎wYes, merge — the title first⏎",
            format!("Send “Yes, merge — the title first” {to} {NO_MERGE} y send"),
            "Yes, merge — the title first",
            false,
        ),
        // The option's own text, to the letter, is the yes for the hub: so it is said.
        ("⏎w Yes, merge ⏎", yes.into(), "Yes, merge", true),
    ] {
        for size in SIZES {
            let hub = Real::new().await;
            let question = "Merge acme/shop#7?";
            let ask = hub[0]
                .raise(question, &OPTIONS, OPTIONS[0], &[(7, HEAD)])
                .await;
            let mut app = opened_on(&hub, &ask).await;
            typed(&mut app, &hub, keys).await;
            let shown = screen(&app, &hub, size);
            assert!(shown.contains(&asked), "{keys}: {asked}\n{shown}");
            assert_eq!(shown.contains("Approve"), approves, "{keys}\n{shown}");
            assert_eq!(hub[0].record(&ask).await, None, "nothing goes before y");
            typed(&mut app, &hub, "y").await;
            sent(&mut app, &hub).await;
            let has = hub[0].record(&ask).await.unwrap();
            assert_eq!(has, (answer.to_string(), approves), "{keys}");
            // Once the question is read again, its Undo time over.
            time_over(&mut app, &hub).await;
            // On the question and on the list: the word is the record's.
            for back in ["", "⎋"] {
                typed(&mut app, &hub, back).await;
                assert!(app.choose(Tab::Inbox, &ask));
                let shown = screen(&app, &hub, size);
                assert_eq!(shown.contains("Approved "), approves, "{keys}\n{shown}");
            }
        }
    }
}

#[tokio::test]
async fn a_card_of_two_merges_names_both_and_its_yes_is_of_both() {
    let hub = Real::new().await;
    let question = "Merge acme/shop#7 and acme/shop#8?";
    let options = ["Merge both", "Only the first", "No"];
    let both = [(7, HEAD), (8, OTHER)];
    let ask = hub[0].raise(question, &options, options[0], &both).await;
    let mut app = opened_on(&hub, &ask).await;
    typed(&mut app, &hub, "⏎2").await;
    let shown = screen(&app, &hub, SIZES[0]);
    assert!(
        shown.contains("Send “Only the first” to prices-lead? y send"),
        "{shown}"
    );
    assert!(!shown.contains("Approve"), "{shown}");
    typed(&mut app, &hub, "x1").await;
    let want = "Approve the merges of acme/shop#7 at 01234567 and acme/shop#8 at abcdef01? \
                    y approve any other key";
    let shown = screen(&app, &hub, SIZES[0]);
    assert!(shown.contains(want), "{shown}");
    // Where it is not whole on the screen, y sends nothing.
    screen(&app, &hub, (30, 3));
    typed(&mut app, &hub, "y").await;
    assert!(question::job(&app).is_none());
    screen(&app, &hub, SIZES[0]);
    typed(&mut app, &hub, "y").await;
    sent(&mut app, &hub).await;
    assert_eq!(hub[0].record(&ask).await, Some(("Merge both".into(), true)));
    let ended = &app.state.asks[&ask];
    for (pr, head) in both {
        let about = app
            .state
            .merge_about(ended.ask(), question, "acme/shop", pr);
        assert_eq!(about, Some(crate::state::MergeAbout::One(head.into())));
    }
}

/// The yes is of the head the card names, and that one is asked back: not the one of today.
#[tokio::test]
async fn a_head_that_moved_is_not_what_is_approved() {
    let hub = Real::new().await;
    let question = "Merge acme/shop#7?";
    let ask = hub[0]
        .raise(question, &OPTIONS, OPTIONS[0], &[(7, HEAD)])
        .await;
    let mut app = opened_on(&hub, &ask).await;
    typed(&mut app, &hub, "⏎1").await;
    let moved = serde_json::json!({"type": "pr.state", "data":
        {"repo": "acme/shop", "pr": 7, "state": "open", "head": OTHER}});
    hub[0].post(serde_json::from_value(moved).unwrap()).await;
    refresh(&mut app, &hub).await;
    let key = State::verdict_key("acme/shop", 7);
    assert_eq!(app.state.pr_states[&key].state.head.as_deref(), Some(OTHER));
    let shown = screen(&app, &hub, SIZES[0]);
    assert!(
        shown.contains("Approve the merge of acme/shop#7 at 01234567?"),
        "{shown}"
    );
    typed(&mut app, &hub, "y").await;
    sent(&mut app, &hub).await;
    assert_eq!(hub[0].record(&ask).await, Some(("Yes, merge".into(), true)));
    let about = (app.state).merge_about(app.state.asks[&ask].ask(), question, "acme/shop", 7);
    assert_eq!(about, Some(crate::state::MergeAbout::One(HEAD.into())));
}

/// Without a mark a pick approves nothing and `A` takes words, as before.
#[tokio::test]
async fn a_card_without_the_mark_is_as_it_was() {
    for (keys, asked, answer, approves) in [
        (
            "⏎1",
            "Send “Yes, merge” to prices-lead? y send",
            "Yes, merge",
            false,
        ),
        (
            "⏎wfine⏎",
            "Send “fine” to prices-lead? y send",
            "fine",
            false,
        ),
        (
            "Ayes, go⏎",
            "Approve the merge, and tell prices-lead “yes, go”? y approve",
            "yes, go",
            true,
        ),
    ] {
        let hub = Real::new().await;
        let options = ["Yes, merge", "No, wait"];
        let ask = hub[0].raise("Merge acme/shop#7?", &options, "", &[]).await;
        let mut app = opened_on(&hub, &ask).await;
        typed(&mut app, &hub, keys).await;
        let shown = screen(&app, &hub, SIZES[0]);
        assert!(shown.contains(asked), "{asked}\n{shown}");
        typed(&mut app, &hub, "y").await;
        sent(&mut app, &hub).await;
        let has = hub[0].record(&ask).await;
        assert_eq!(has, Some((answer.to_string(), approves)), "{keys}");
    }
}

/// Any keys in any order, on cards with a mark and without: an answer goes out only after it was
/// asked back, and the hub has it as an approval exactly where that line said Approve.
#[tokio::test]
async fn whatever_is_pressed_the_screen_says_what_the_hub_will_have() {
    const KEYS: [&str; 14] = [
        "1",
        "2",
        "3",
        "w",
        "A",
        "y",
        "y",
        "⏎",
        "⏎",
        "⎋",
        "n",
        "Yes, merge",
        " — so",
        "o",
    ];
    let (mut yes, mut no, mut marked) = (0, 0, 0);
    let mut seed = 2898_u32;
    let mut any = |of: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize % of
    };
    for round in 0..12 {
        let hub = Real::new().await;
        for n in 0..6 {
            let merges: &[(u64, &str)] = match n % 3 {
                0 => &[],
                1 => &[(7, HEAD)],
                _ => &[(7, HEAD), (8, OTHER)],
            };
            let at = any(2);
            let question = format!("Merge acme/shop#7 and acme/shop#8, part {n}?");
            hub[0].raise(&question, &OPTIONS, OPTIONS[at], merges).await;
        }
        let mut app = App::new();
        refresh(&mut app, &hub).await;
        for _ in 0..300 {
            typed(&mut app, &hub, KEYS[any(KEYS.len())]).await;
            let shown = screen(&app, &hub, SIZES[0]);
            let Some(question::Job::Answer(ask, press)) = question::job(&app) else {
                continue;
            };
            assert!(shown.contains("Sending to"), "{shown}");
            // Back to the line `y` was pressed on.
            let refused = question::Got::Answered(Err(anyhow::anyhow!("not yet")));
            question::done(&mut app, refused);
            let text = press.text;
            let o = app.open.as_mut().unwrap();
            let has_mark = o.item.ask.merge_yes.is_some();
            if matches!(o.step, question::Step::Writing(_)) {
                typed(&mut app, &hub, "⏎").await;
            } else {
                let at = OPTIONS.iter().position(|o| *o == text).unwrap();
                typed(&mut app, &hub, &(at + 1).to_string()).await;
            }
            let asked = screen(&app, &hub, SIZES[0]);
            let says = asked.contains("y approve");
            assert_eq!(says, asked.contains("Approve the merge"));
            typed(&mut app, &hub, "y").await;
            sent(&mut app, &hub).await;
            let (answer, approves) = hub[0].record(&ask).await.unwrap();
            assert_eq!((&answer, approves), (&text, says), "round {round}\n{asked}");
            marked += usize::from(has_mark);
            if approves { yes += 1 } else { no += 1 }
        }
    }
    assert!(yes > 5 && no > 5 && marked > 10, "{yes} {no} {marked}");
}

/// The terminal sends as the board does: held, so an approval taken back leaves none, and one
/// left alone is sent as the approval.
#[tokio::test]
async fn an_approval_undone_leaves_no_approval() {
    let hub = Real::new().await;
    let ask = hub[0]
        .raise("Merge acme/shop#7?", &OPTIONS, OPTIONS[0], &[(7, HEAD)])
        .await;
    let mut app = opened_on(&hub, &ask).await;
    typed(&mut app, &hub, "⏎1y").await;
    sent(&mut app, &hub).await;
    assert_eq!(hub[0].record(&ask).await, Some(("Yes, merge".into(), true)));
    let shown = screen(&app, &hub, SIZES[0]);
    assert!(shown.contains("Sent. u undo"), "{shown}");

    typed(&mut app, &hub, "u").await;
    sent(&mut app, &hub).await;
    assert_eq!(hub[0].record(&ask).await, None, "no approval is left");
    let s = hub[0].client.state().await.unwrap();
    assert_eq!(s.asks[&ask].merge_yes_at(), None);
    assert!(s.asks[&ask].answered().is_none());
    let shown = screen(&app, &hub, SIZES[0]);
    assert!(shown.contains("Taken back: nothing was sent."), "{shown}");

    // Pressed again it is a new press. Left alone it is sent, as the approval.
    typed(&mut app, &hub, "1y").await;
    sent(&mut app, &hub).await;
    tokio::time::sleep(std::time::Duration::from_millis(5100)).await;
    // Any press sends what is due first.
    let late = hub[0].client.undo(&ask, "none").await.unwrap_err();
    assert!(late.to_string().contains("too late to undo"), "{late}");
    let s = hub[0].client.state().await.unwrap();
    let a = s.asks[&ask].answered().expect("sent");
    assert!(a.approve && s.asks[&ask].merge_yes_at().is_some());
    typed(&mut app, &hub, "u").await;
    assert!(question::job(&app).is_none(), "its time is over");
}

/// The press goes, the hub holds it, and the reply is lost on the way back.
async fn reply_lost(app: &mut App, hub: &[Real; 1]) {
    let job = question::job(app).expect("a write under way");
    question::run(&hub[0], job).await;
    let lost = crate::client::Refused {
        status: reqwest::StatusCode::BAD_GATEWAY,
        message: String::new(),
    };
    question::done(app, question::Got::Answered(Err(lost.into())));
}

/// The same words under `A` and under `w` are two presses: neither goes out under the other's
/// id, and neither beside the one the hub holds.
#[tokio::test]
async fn the_same_words_with_another_meaning_are_another_press() {
    for (first, second, approved) in [("A", "w", true), ("w", "A", false)] {
        // With the fleet read again after the lost reply, and before that.
        for read_again in [true, false] {
            let hub = Real::new().await;
            let ask = (hub[0].raise("Merge acme/shop#7?", &OPTIONS, "", &[])).await;
            let mut app = opened_on(&hub, &ask).await;
            typed(&mut app, &hub, &format!("⏎{first}yes⏎y")).await;
            reply_lost(&mut app, &hub).await;
            // The field of the second has no words of the first.
            typed(&mut app, &hub, &format!("⎋{second}yes")).await;
            if read_again {
                refresh(&mut app, &hub).await;
            }
            typed(&mut app, &hub, "⏎y").await;
            if !read_again {
                // The screen cannot know yet: the hub refuses it.
                sent(&mut app, &hub).await;
                typed(&mut app, &hub, "⎋").await;
            }
            assert!(question::job(&app).is_none());
            let has = hub[0].record(&ask).await;
            assert_eq!(has, Some(("yes".into(), approved)), "{first} then {second}");
            let shown = screen(&app, &hub, SIZES[1]);
            assert!(shown.contains("already answered"), "{shown}");
            assert!(shown.contains("u undo"), "{shown}");
            typed(&mut app, &hub, "u").await;
            sent(&mut app, &hub).await;
            assert_eq!(hub[0].record(&ask).await, None);
        }
    }
}

/// The very same press again after a lost reply is taken once, and can still be taken back.
#[tokio::test]
async fn the_same_press_after_a_lost_reply_is_the_one_the_hub_holds() {
    let hub = Real::new().await;
    let ask = (hub[0].raise("Merge acme/shop#7?", &OPTIONS, "", &[])).await;
    let mut app = opened_on(&hub, &ask).await;
    typed(&mut app, &hub, "⏎Ayes⏎y").await;
    reply_lost(&mut app, &hub).await;
    refresh(&mut app, &hub).await;
    typed(&mut app, &hub, "⏎y").await;
    sent(&mut app, &hub).await;
    let at = &app.open.as_ref().expect("open").step;
    assert!(matches!(at, question::Step::Sent(_, Some(_))), "{at:?}");
    assert_eq!(hub[0].record(&ask).await, Some(("yes".into(), true)));
}

/// `u` on an answer another device took back meanwhile: nothing was sent, and that is said.
#[tokio::test]
async fn an_undo_of_what_was_taken_back_elsewhere_does_not_say_it_was_sent() {
    let hub = Real::new().await;
    let ask = (hub[0].raise("Merge acme/shop#7?", &OPTIONS, "", &[])).await;
    let mut app = opened_on(&hub, &ask).await;
    typed(&mut app, &hub, "⏎1y").await;
    sent(&mut app, &hub).await;
    let at = &app.open.as_ref().expect("open").step;
    let question::Step::Sent(_, Some(held)) = at else {
        panic!("{at:?}")
    };
    hub[0].client.undo(&ask, &held.held).await.unwrap();
    typed(&mut app, &hub, "u").await;
    sent(&mut app, &hub).await;
    let shown = screen(&app, &hub, SIZES[0]);
    assert!(shown.contains("Taken back: nothing was sent."), "{shown}");
    assert!(!shown.contains("already sent"), "{shown}");
}

/// On a real hub the held answer shows at once in the fleet: the screen stays as it was answered,
/// with its number and its lines, until the Undo time is over.
#[tokio::test]
async fn the_question_stays_as_it_was_answered_while_it_can_be_taken_back() {
    let hub = Real::new().await;
    let ask = (hub[0].raise("Merge acme/shop#7?", &OPTIONS, "", &[])).await;
    let mut app = opened_on(&hub, &ask).await;
    typed(&mut app, &hub, "⏎1y").await;
    sent(&mut app, &hub).await;
    let held = screen(&app, &hub, SIZES[0]);
    for want in [
        "question 1 of 1",
        "w Answer in your own words",
        "Sent. u undo",
    ] {
        assert!(held.contains(want), "{want}\n{held}");
    }
    assert!(!held.contains("answered"), "{held}");
    // Its time is over: the screen takes in what the hub has.
    time_over(&mut app, &hub).await;
    let over = screen(&app, &hub, SIZES[0]);
    assert!(over.contains("Sent to prices-lead."), "{over}");
    assert!(!over.contains("Answer in your own words"), "{over}");
}

/// A 409 that does not say which answer stands, as a proxy sends, is no word that none does,
/// nor that one was sent (#1523).
#[tokio::test]
async fn an_empty_conflict_is_not_an_undo() {
    let json = "application/json";
    let bodies = [
        ("text/plain", ""),
        (json, ""),
        (json, "{}"),
        ("text/html", "<p>no</p>"),
    ];
    for (kind, body) in bodies {
        let reply = move || async move {
            let kind = [("content-type", kind)];
            (axum::http::StatusCode::CONFLICT, kind, body)
        };
        let app = axum::Router::new().route("/board/undo", axum::routing::post(reply));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let spool = tempfile::tempdir().unwrap();
        let client = crate::client::Client::new(&base, "tok".into(), spool.path().into());
        let e = client.undo("a", "h").await.expect_err(body);
        assert!(e.downcast_ref::<crate::client::Late>().is_none(), "{e}");
        assert!(e.to_string().contains("not from a hub"), "{e}");
    }
}

/// Ends the Undo time of the answer just sent, as the screen counts it, and reads the fleet.
async fn time_over(app: &mut App, hub: &[Real; 1]) {
    let o = app.open.as_mut().expect("open");
    let question::Step::Sent(_, Some(undo)) = &mut o.step else {
        panic!("{:?}", o.step)
    };
    undo.until = Instant::now();
    refresh(app, hub).await;
}

/// `u` on a held answer the hub has sent by now: the screen had read that already, and still
/// says what went.
#[tokio::test]
async fn a_late_undo_of_an_answer_already_read_as_sent_says_what_went() {
    let hub = Real::new().await;
    let ask = (hub[0].raise("Merge acme/shop#7?", &OPTIONS, "", &[])).await;
    let mut app = opened_on(&hub, &ask).await;
    typed(&mut app, &hub, "⏎3y").await;
    sent(&mut app, &hub).await;
    typed(&mut app, &hub, "⎋").await;
    assert!(app.choose(Tab::Inbox, &ask));
    typed(&mut app, &hub, "⏎u").await;
    let job = question::job(&app).expect("an Undo under way");
    tokio::time::sleep(std::time::Duration::from_millis(5100)).await;
    let got = question::run(&hub[0], job).await;
    refresh(&mut app, &hub).await;
    question::done(&mut app, got);
    let shown = screen(&app, &hub, SIZES[1]);
    let late = "Undo came too late: “No, wait” was already sent.";
    assert!(shown.contains(late), "{shown}");
}

/// A web server at the hub's old address answers 200 to everything: none of the three takes it
/// for the hub's word, and none calls it a refusal (#1523).
#[tokio::test]
async fn a_strangers_200_confirms_nothing() {
    let page = ("text/html", "<html>welcome</html>");
    let other = ("application/json", r#"{"ok":true}"#);
    for (kind, body) in [page, other] {
        let reply = move || async move { ([("content-type", kind)], body) };
        let app = axum::Router::new().fallback(reply);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let spool = tempfile::tempdir().unwrap();
        let client = crate::client::Client::new(&base, "tok".into(), spool.path().into());
        let press = crate::client::Press {
            id: "p1".into(),
            text: "Yes".into(),
            approve: false,
            avoidable: false,
        };
        let answered = client.answer("a", &press).await.map(drop);
        let undone = client.undo("a", "h").await;
        let sent_back = client.send_back("a").await.map(drop);
        for got in [answered, undone, sent_back] {
            let e = got.expect_err(body);
            assert!(e.downcast_ref::<crate::client::Refused>().is_none(), "{e}");
            assert!(e.to_string().contains("not from a hub"), "{e}");
        }
    }
}
