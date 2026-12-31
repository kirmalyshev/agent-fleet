use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::super::tests::{kept_board_server, write_task};
use super::*;

/// Boards given one after the other, each a second after the last.
struct Given {
    deltas: Deltas,
    start: Instant,
    count: u64,
}

/// Room, so that a small change is under half of the board.
const PAD: &str = "a text long enough that what changes in a test is less than half of the board, \
    whatever the test does: the hub sends the whole board for a change larger than that, and only \
    one test here wants to see it do so. A few more words, to be sure that it holds for them all, \
    also for the one that lists every key of an object again because their order is another one.";

impl Given {
    fn new() -> Self {
        Self::with(Deltas::default())
    }

    fn with(deltas: Deltas) -> Self {
        Self {
            deltas,
            start: Instant::now(),
            count: 0,
        }
    }

    /// `rest` is what follows the first key of the board, as written.
    fn board(rest: &str) -> String {
        format!("{{\"pad\":\"{PAD}\",{rest}}}")
    }

    fn ask(&mut self, tag: &str, rest: &str, since: &str, whole: bool) -> (String, String) {
        self.count += 1;
        let newest = Newest {
            at: self.start + Duration::from_secs(self.count),
            etag: format!("W/\"{tag}\""),
            body: Self::board(rest).into(),
        };
        let (etag, body) = self.deltas.answer(newest, since, whole);
        (etag, String::from_utf8(body.to_vec()).unwrap())
    }
}

/// A JSON value whose objects keep their order, as in a browser.
#[derive(Clone, Debug, PartialEq)]
enum Json {
    Object(Vec<(String, Json)>),
    Other(Value),
}

fn parse(text: &str) -> Json {
    if text.starts_with('{') {
        let pairs = serde_json::from_str::<Pairs>(text).unwrap().0;
        Json::Object(
            pairs
                .into_iter()
                .map(|(k, v)| (k, parse(v.get())))
                .collect(),
        )
    } else {
        Json::Other(serde_json::from_str(text).unwrap())
    }
}

/// What the page has to do with a delta (docs/PROTOCOL.md, `GET /board`).
fn merge(base: &str, answer: &str) -> Json {
    merged(parse(base), answer)
}

fn merged(mut board: Json, answer: &str) -> Json {
    #[derive(Deserialize)]
    struct Answer<'a> {
        #[serde(borrow)]
        delta: Vec<Change<'a>>,
    }
    #[derive(Deserialize)]
    struct Change<'a> {
        at: Vec<String>,
        #[serde(borrow)]
        set: Option<&'a RawValue>,
        #[serde(default)]
        gone: Vec<String>,
        order: Option<Vec<String>>,
    }
    for change in serde_json::from_str::<Answer>(answer).unwrap().delta {
        let mut object = &mut board;
        for key in &change.at {
            let Json::Object(entries) = object else {
                panic!("{key} of no object");
            };
            object = &mut entries.iter_mut().find(|(k, _)| k == key).unwrap().1;
        }
        let Json::Object(entries) = object else {
            panic!("a change of no object");
        };
        entries.retain(|(key, _)| !change.gone.contains(key));
        let mut has_new = false;
        let set = change.set.map(|set| parse(set.get()));
        if let Some(Json::Object(set)) = set {
            for (key, value) in set {
                match entries.iter_mut().find(|(k, _)| *k == key) {
                    Some(entry) => entry.1 = value,
                    None => {
                        entries.push((key, value));
                        has_new = true;
                    }
                }
            }
        }
        if let Some(order) = change.order {
            entries.sort_by_key(|(key, _)| order.iter().position(|k| k == key).unwrap());
        } else if has_new {
            entries.sort_by(|a, b| a.0.cmp(&b.0));
        }
    }
    board
}

fn changes(answer: &str) -> Value {
    serde_json::from_str::<Value>(answer).unwrap()["delta"].take()
}

/// `after` as an asker that holds `before` gets it; the merge gives `after`, keys in order.
fn from_to(before: &str, after: &str) -> Value {
    let mut given = Given::new();
    given.ask("1", before, "", false);
    let (etag, answer) = given.ask("2", after, "W/\"1\"", false);
    assert_eq!(etag, "W/\"2\"");
    let merged = merge(&Given::board(before), &answer);
    assert_eq!(merged, parse(&Given::board(after)), "{answer}");
    changes(&answer)
}

#[test]
fn an_answer_has_only_the_entries_that_changed() {
    let changes = from_to(
        r#""findings":[1],"state":{"agents":{"a":{"n":1},"b":{"n":1}},"tasks":{"t":1}}"#,
        r#""findings":[2],"state":{"agents":{"a":{"n":1},"b":{"n":2}},"tasks":{"t":1,"u":2}}"#,
    );
    assert_eq!(
        changes,
        json!([
            { "at": [], "set": { "findings": [2] } },
            { "at": ["state", "agents"], "set": { "b": { "n": 2 } } },
            { "at": ["state", "tasks"], "set": { "u": 2 } },
        ])
    );
}

#[test]
fn an_entry_removed_and_added_again_is_there() {
    let with = r#""state":{"tasks":{"a":1,"b":{"x":2},"c":3}}"#;
    let without = r#""state":{"tasks":{"a":1,"c":3}}"#;
    let mut given = Given::new();
    given.ask("1", with, "", false);
    let (_, gone) = given.ask("2", without, "W/\"1\"", false);
    assert_eq!(
        changes(&gone),
        json!([{ "at": ["state", "tasks"], "gone": ["b"] }])
    );
    assert_eq!(
        merge(&Given::board(with), &gone),
        parse(&Given::board(without))
    );

    // Another one of the same key: who saw the first, who saw none and who saw it gone.
    let again = r#""state":{"tasks":{"a":1,"b":{"x":4},"c":3}}"#;
    let (_, back) = given.ask("3", again, "W/\"2\"", false);
    assert_eq!(
        merge(&Given::board(without), &back),
        parse(&Given::board(again))
    );
    let (_, slept) = given.ask("3", again, "W/\"1\"", false);
    assert_eq!(
        merge(&Given::board(with), &slept),
        parse(&Given::board(again))
    );
    assert_eq!(
        changes(&slept),
        json!([{ "at": ["state", "tasks"], "set": { "b": { "x": 4 } } }])
    );

    // The very same board once more, under its old `ETag`.
    let (etag, same) = given.ask("1", with, "W/\"3\"", false);
    assert_eq!(etag, "W/\"1\"");
    assert_eq!(
        merge(&Given::board(again), &same),
        parse(&Given::board(with))
    );
    assert_eq!(
        changes(&given.ask("1", with, "W/\"1\"", false).1),
        json!([])
    );
}

#[test]
fn an_entry_moved_to_another_map_is_only_there() {
    let changes = from_to(
        r#""state":{"open":{"a":1,"b":2},"over":{"c":3}}"#,
        r#""state":{"open":{"a":1},"over":{"b":2,"c":3}}"#,
    );
    assert_eq!(
        changes,
        json!([
            { "at": ["state", "open"], "gone": ["b"] },
            { "at": ["state", "over"], "set": { "b": 2 } },
        ])
    );
}

#[test]
fn the_keys_stay_in_the_boards_order() {
    // Ascending: no order is sent, and the asker sorts a new key in.
    let sorted = from_to(r#""state":{"a":1,"c":3}"#, r#""state":{"a":1,"b":2,"c":3}"#);
    assert_eq!(sorted, json!([{ "at": ["state"], "set": { "b": 2 } }]));
    // Fields as a struct writes them: the order comes along when a key does.
    let fields = from_to(r#""state":{"z":1,"c":3}"#, r#""state":{"z":1,"b":2,"c":3}"#);
    assert_eq!(
        fields,
        json!([{ "at": ["state"], "set": { "b": 2 }, "order": ["z", "b", "c"] }])
    );
    // Only the order is another one, to ascending and from it.
    from_to(r#""state":{"z":1,"c":3}"#, r#""state":{"c":3,"z":1}"#);
    from_to(r#""state":{"c":3,"z":1}"#, r#""state":{"z":1,"c":3}"#);
    // Unsorted for a while, between two boards that are not.
    let (one, last) = (r#""state":{"a":1,"c":3}"#, r#""state":{"a":1,"b":0,"c":3}"#);
    let mut given = Given::new();
    given.ask("1", one, "", false);
    given.ask("2", r#""state":{"c":3,"a":1}"#, "", false);
    let (_, answer) = given.ask("3", last, "W/\"1\"", false);
    assert_eq!(
        merge(&Given::board(one), &answer),
        parse(&Given::board(last))
    );
}

#[test]
fn null_is_a_value_and_not_a_removal() {
    let to_null = from_to(
        r#""state":{"m":{"a":1,"b":2}}"#,
        r#""state":{"m":{"a":null,"b":2}}"#,
    );
    assert_eq!(
        to_null,
        json!([{ "at": ["state", "m"], "set": { "a": null } }])
    );
    let gone = from_to(
        r#""state":{"m":{"a":null,"b":2}}"#,
        r#""state":{"m":{"b":2}}"#,
    );
    assert_eq!(gone, json!([{ "at": ["state", "m"], "gone": ["a"] }]));
    from_to(r#""state":{"m":{"a":null}}"#, r#""state":{"m":null}"#);
    from_to(r#""state":{"m":null}"#, r#""state":{"m":{"a":null}}"#);
    from_to(r#""state":{"m":null}"#, r#""state":{}"#);
    from_to(r#""state":{"m":[1]}"#, r#""state":{"m":{}}"#);
}

#[test]
fn what_the_hub_does_not_know_gets_the_whole() {
    let mut given = Given::new();
    let whole = |rest| parse(&Given::board(rest));
    let (_, first) = given.ask("1", r#""a":1"#, "", false);
    assert_eq!(parse(&first), whole(r#""a":1"#));
    // A hub that was started again.
    let (_, unknown) = given.ask("2", r#""a":2"#, "W/\"other\"", true);
    assert_eq!(parse(&unknown), whole(r#""a":2"#));
    // The name alone is enough.
    assert!(
        given
            .ask("2", r#""a":2"#, "1", false)
            .1
            .contains("\"delta\"")
    );
}

#[test]
fn a_delta_over_half_the_board_is_the_whole() {
    let mut given = Given::new();
    given.ask("1", r#""a":1"#, "", false);
    let large = format!("\"a\":\"{}\"", "x".repeat(2 * PAD.len()));
    for whole in [false, true] {
        let (_, answer) = given.ask("2", &large, "W/\"1\"", whole);
        assert_eq!(answer, Given::board(&large));
    }
}

#[test]
fn a_board_out_of_the_ring_gets_the_whole() {
    let mut given = Given::with(Deltas::with_limits(3, 100));
    for n in 1..=4 {
        given.ask(&n.to_string(), &format!("\"a\":{n}"), "", false);
    }
    assert_eq!(given.deltas.now.as_ref().unwrap().ring.len(), 3);
    let (_, fell) = given.ask("4", r#""a":4"#, "W/\"1\"", false);
    assert_eq!(fell, Given::board(r#""a":4"#));
    let (_, kept) = given.ask("4", r#""a":4"#, "W/\"2\"", false);
    assert_eq!(changes(&kept), json!([{ "at": [], "set": { "a": 4 } }]));
}

#[test]
fn a_removal_past_the_limit_is_forgotten_and_its_askers_get_the_whole() {
    let mut given = Given::with(Deltas::with_limits(100, 2));
    let boards = [
        r#""m":{"a":1,"b":1,"c":1,"d":1}"#,
        r#""m":{"b":1,"c":1,"d":1}"#,
        r#""m":{"c":1,"d":1}"#,
        r#""m":{"d":1}"#,
    ];
    for (n, board) in boards.iter().enumerate() {
        given.ask(&n.to_string(), board, "", false);
    }
    let (_, missed) = given.ask("3", boards[3], "W/\"0\"", false);
    assert_eq!(
        missed,
        Given::board(boards[3]),
        "the removal of `a` is forgotten"
    );
    let (_, answer) = given.ask("3", boards[3], "W/\"1\"", false);
    assert_eq!(
        changes(&answer),
        json!([{ "at": ["m"], "gone": ["b", "c"] }])
    );
}

#[test]
fn a_check_has_the_changes_and_the_whole_of_one_build() {
    let mut given = Given::new();
    let (before, after) = (r#""m":{"a":1,"b":1}"#, r#""m":{"b":2}"#);
    given.ask("1", before, "", false);
    let (etag, answer) = given.ask("2", after, "W/\"1\"", true);
    assert_eq!(etag, "W/\"2\"");
    let Json::Object(fields) = parse(&answer) else {
        panic!("{answer}");
    };
    let names: Vec<&str> = fields.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(names, ["since", "delta", "whole"]);
    assert_eq!(fields[0].1, Json::Other(json!("W/\"1\"")));
    assert_eq!(fields[2].1, parse(&Given::board(after)));
    assert_eq!(merge(&Given::board(before), &answer), fields[2].1);
}

/// Two requests may bring their boards the other way round.
#[test]
fn an_older_board_that_comes_later_is_answered_with_the_newest() {
    let mut given = Given::new();
    given.ask("1", r#""a":1"#, "", false);
    given.ask("3", r#""a":3"#, "", false);
    given.count = 1; // the next one was built before that
    given.start -= Duration::from_millis(500);
    let (etag, answer) = given.ask("2", r#""a":2"#, "W/\"1\"", false);
    assert_eq!(etag, "W/\"3\"");
    assert_eq!(changes(&answer), json!([{ "at": [], "set": { "a": 3 } }]));
}

/// An asker over HTTP.
struct Page {
    http: reqwest::Client,
    base: String,
    etag: Option<String>,
}

impl Page {
    fn new(base: &str) -> Self {
        Self {
            http: reqwest::Client::new(),
            base: base.into(),
            etag: None,
        }
    }

    /// The answer's status and body, without its `now`.
    async fn get(&mut self, query: &str) -> (u16, String) {
        let answer = self
            .http
            .get(format!("{}/board{query}", self.base))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap();
        let status = answer.status().as_u16();
        self.etag = Some(answer.headers()["etag"].to_str().unwrap().to_string());
        let body = answer.text().await.unwrap();
        let rest = body.split_once(',').expect("`now` comes first").1;
        assert!(body.starts_with("{\"now\":"), "{body}");
        (status, format!("{{{rest}"))
    }

    fn since(&self) -> String {
        // `W/"…"` as a browser writes it into a query.
        let etag = self.etag.as_ref().unwrap();
        etag.replace('/', "%2F").replace('"', "%22")
    }
}

/// Only who asks with `since` gets anything new, and the board with all tasks is another one.
#[tokio::test]
async fn only_since_is_answered_with_changes_and_each_mode_has_its_own() {
    let (shared, base) = kept_board_server().await;
    for n in 0..40 {
        write_task(&mut shared.lock().unwrap(), &format!("task:p/{n}"), None);
    }
    let old = Some(chrono::Duration::days(30));
    write_task(&mut shared.lock().unwrap(), "task:p/old", old);

    let (mut window, mut all) = (Page::new(&base), Page::new(&base));
    let (_, held) = window.get("?since=").await;
    let (_, held_all) = all.get("?all=1&since=").await;
    assert!(!held.contains("task:p/old") && held_all.contains("task:p/old"));
    write_task(&mut shared.lock().unwrap(), "task:p/new", None);

    let (_, whole) = Page::new(&base).get("").await;
    let (_, whole_all) = Page::new(&base).get("?all=1").await;
    // An `ETag` of the other mode is not known: the whole.
    let crossed = format!("?all=1&since={}", window.since());
    assert_eq!(Page::new(&base).get(&crossed).await.1, whole_all);

    let (status, delta) = window.get(&format!("?since={}", window.since())).await;
    assert_eq!(status, 200);
    assert!(delta.len() * 4 < whole.len(), "{delta}");
    assert_eq!(merge(&held, &delta), parse(&whole));
    let (_, delta) = all.get(&format!("?all=1&since={}", all.since())).await;
    assert_eq!(merge(&held_all, &delta), parse(&whole_all));

    // `whole` alone is as today's.
    assert_eq!(Page::new(&base).get("?whole=1").await.1, whole);
    let unchanged = reqwest::Client::new()
        .get(format!("{base}/board?since={}", window.since()))
        .bearer_auth("tok")
        .header("if-none-match", window.etag.as_ref().unwrap())
        .send();
    assert_eq!(unchanged.await.unwrap().status(), 304);
}

/// #3117: table, ring and `ETag` are always of one build, whoever builds meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn base_and_delta_are_the_whole_while_the_board_changes() {
    let (shared, base) = kept_board_server().await;
    for n in 0..60 {
        write_task(&mut shared.lock().unwrap(), &format!("task:p/{n}"), None);
    }
    let writes = Arc::new(AtomicBool::new(true));
    let writer = tokio::task::spawn_blocking({
        let writes = writes.clone();
        move || {
            for n in 0.. {
                if !writes.load(Ordering::Relaxed) {
                    return;
                }
                // New ones, and ones too old for the board's window: they leave it.
                let old = (n % 3 == 0).then(|| chrono::Duration::days(30));
                let task = format!("task:p/{}", if old.is_some() { n / 3 } else { 1000 + n });
                write_task(&mut shared.lock().unwrap(), &task, old);
                std::thread::sleep(Duration::from_millis(3));
            }
        }
    });
    let askers: Vec<_> = (0..4)
        .map(|_| {
            let mut page = Page::new(&base);
            tokio::spawn(async move {
                let mut held = parse(&page.get("?since=").await.1);
                let mut deltas = 0;
                for n in 0..40 {
                    let whole = if n % 2 == 1 { "&whole=1" } else { "" };
                    let query = format!("?since={}{whole}", page.since());
                    let (_, answer) = page.get(&query).await;
                    let Some(fields) = answer.strip_prefix("{\"since\":") else {
                        held = parse(&answer);
                        continue;
                    };
                    deltas += 1;
                    held = merged(held, &answer);
                    if let Some((_, whole)) = fields.split_once(",\"whole\":") {
                        let whole = whole.strip_suffix('}').unwrap();
                        assert_eq!(held, parse(whole));
                        let etag = super::super::content_etag(whole.as_bytes());
                        assert_eq!(page.etag.as_deref(), Some(etag.as_str()));
                    }
                }
                deltas
            })
        })
        .collect();
    let mut ended = Vec::new();
    for asker in askers {
        ended.push(asker.await);
    }
    // Before any of them is looked at: the test would wait for the writer and never say why.
    writes.store(false, Ordering::Relaxed);
    writer.await.unwrap();
    for deltas in ended {
        let deltas = deltas.unwrap();
        assert!(deltas > 30, "{deltas} of 40 answers were changes");
    }
}
