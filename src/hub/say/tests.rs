use super::*;
use crate::event::{Actor, Envelope};
use crate::store::Store;

const ROOT: &str = "agent:h/fleet/root";
const LEAD: &str = "agent:h/recipes/lead";
const OWNER: &str = "agent:h/recipes/impl";
const TASK: &str = "task:recipes/import";

fn actor(id: &str) -> Actor {
    let kind = match id.split(':').next() {
        Some("agent") => ActorKind::Agent,
        Some("host") => ActorKind::Host,
        _ => ActorKind::Human,
    };
    Actor {
        kind,
        id: id.into(),
    }
}

/// Writes one event as `by`; its id.
fn put(h: &mut Hub, by: &str, ty: &str, task: Option<&str>, data: Value) -> String {
    put_re(h, by, ty, task, None, data)
}

fn put_re(
    h: &mut Hub,
    by: &str,
    ty: &str,
    task: Option<&str>,
    re: Option<&str>,
    data: Value,
) -> String {
    let body: Known = serde_json::from_value(json!({ "type": ty, "data": data })).unwrap();
    let mut e = Envelope::new(actor(by), "recipes", body);
    e.task = task.map(Into::into);
    e.re = re.map(Into::into);
    let id = e.id.clone();
    h.append(e.into_event()).unwrap();
    id
}

fn up(h: &mut Hub, id: &str, level: &str, lead: Option<&str>) {
    let data = json!({ "agent": id, "host": "h", "state": "idle" });
    put(h, "host:h", "agent.up", None, data);
    let data = json!({ "agent": id, "level": level, "lead": lead });
    put(h, "human:kim", "agent.role", None, data);
}

fn down(h: &mut Hub, id: &str) {
    put(h, "host:h", "agent.down", None, json!({ "agent": id }));
}

/// A coordinator, and a task with no web address that an implementer under a lead has.
fn fleet() -> Hub {
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    up(&mut h, ROOT, "root-coordinator", None);
    up(&mut h, LEAD, "domain-lead", None);
    up(&mut h, OWNER, "implementer", Some(LEAD));
    let data = json!({ "title": "Import the old cards" });
    put(&mut h, LEAD, "task.created", Some(TASK), data);
    let data = json!({ "agent": OWNER, "lead": LEAD });
    put(&mut h, OWNER, "task.assigned", Some(TASK), data);
    h
}

fn task() -> About {
    About::Task(TASK.into())
}

fn say(h: &mut Hub, about: &About, text: &str, press: &str) -> Result<(To, bool), Reject> {
    h.say(about, text, press, Utc::now(), None)
}

#[test]
fn words_go_to_the_owner_else_the_lead_else_the_coordinator() {
    let mut h = fleet();
    let to = |h: &Hub| h.say_to(&task()).map(|t| (t.agent, t.role));
    assert_eq!(to(&h), Some((OWNER.into(), "owner")));
    down(&mut h, OWNER);
    assert_eq!(to(&h), Some((LEAD.into(), "lead")));
    down(&mut h, LEAD);
    assert_eq!(to(&h), Some((ROOT.into(), "coordinator")));
    down(&mut h, ROOT);
    assert_eq!(to(&h), None);
    assert!(matches!(
        say(&mut h, &task(), "go on", "p1"),
        Err(Reject::Conflict(_))
    ));
}

#[test]
fn a_task_that_has_ended_has_no_owner_to_write_to() {
    let mut h = fleet();
    let data = json!({ "state": "completed" });
    put(&mut h, OWNER, "task.state", Some(TASK), data);
    assert!(h.state.agents.contains_key(OWNER));
    assert_eq!(h.say_to(&task()).unwrap().agent, LEAD);
}

#[test]
fn one_press_is_one_tell_and_the_page_finds_it_again() {
    let mut h = fleet();
    let (to, duplicate) = say(&mut h, &task(), " go on \n", "p1").unwrap();
    assert_eq!((to.agent.as_str(), duplicate), (OWNER, false));
    let before = h.events;
    // The owner leaves, and the retry still says whom it went to.
    down(&mut h, OWNER);
    let (to, duplicate) = say(&mut h, &task(), "go on", "p1").unwrap();
    assert_eq!((to.agent.as_str(), duplicate), (OWNER, true));
    assert_eq!(h.events, before + 1, "the agent.down alone");

    let m = h.state.mail.values().next().unwrap();
    assert_eq!((m.msg.kind.as_str(), m.msg.to.as_str()), ("DECIDE", OWNER));
    let wanted = format!("go on\n\n[about {TASK}] \"Import the old cards\"");
    assert_eq!(m.msg.text, wanted);
    let talk = h.talk(&task(), Utc::now()).unwrap();
    let said = &talk["said"][0];
    assert_eq!(
        (&said["text"], &said["state"]),
        (&json!("go on"), &json!("sent"))
    );
    assert!(say(&mut h, &task(), " ", "p2").is_err(), "no words");
    let none = About::Task("task:recipes/none".into());
    assert!(say(&mut h, &none, "go on", "p3").is_err(), "no such task");
    assert!(h.talk(&none, Utc::now()).is_err());
}

/// Hands `text` in from the board and has the coordinator report `words` on it, after `LEAD` took
/// it with the task; its id.
fn reported(h: &mut Hub, words: &str) -> String {
    let given = h.give("what is missing?", "g1", Utc::now()).unwrap().id;
    let data = json!({ "to": OWNER, "kind": "GO", "ref": given, "text": "look" });
    put(h, ROOT, "msg.sent", None, data);
    let data = json!({ "agent": OWNER, "lead": LEAD });
    put(h, OWNER, "task.assigned", Some(TASK), data);
    let data = json!({ "to": "human:board", "kind": "DONE", "ref": given, "text": words });
    put(h, ROOT, "msg.sent", None, data);
    given
}

fn ask(h: &mut Hub, task: Option<&str>, question: &str) -> String {
    let data = json!({ "question": question, "options": [] });
    put(h, ROOT, "ask.raised", task, data)
}

fn card(h: &Hub, given: &str) -> Option<Value> {
    h.report_card(given, &h.state.given_work[given])
}

#[test]
fn a_reply_to_a_report_is_a_task_of_the_coordinator_s() {
    let mut h = fleet();
    let given = reported(&mut h, "two things are missing");
    let about = About::Given(given.clone());
    let (to, _) = say(&mut h, &about, "start with the first", "p1").unwrap();
    assert_eq!((to.agent.as_str(), to.role), (ROOT, "coordinator"));
    let sent = h.given(Utc::now());
    assert_eq!(sent["says"], json!(true));
    // A line of its own, in the person's words alone: its report comes there.
    assert_eq!(sent["sent"][0]["text"], json!("start with the first"));
    let talk = h.talk(&about, Utc::now()).unwrap();
    assert_eq!(talk["said"].as_array().unwrap().len(), 1);
    assert!(talk.get("missing").is_none());
}

#[test]
fn a_report_names_its_card_by_id_or_by_a_linked_task_and_by_nothing_else() {
    let mut h = fleet();
    let named = ask(&mut h, None, "Now or later?");
    let given = reported(&mut h, &format!("Choose in the card {named}."));
    let shown = card(&h, &given).unwrap();
    assert_eq!(
        (&shown["id"], &shown["open"]),
        (&json!(named), &json!(true))
    );
    let data = json!({ "answer": "later", "msg": "m" });
    put_re(
        &mut h,
        "human:board",
        "ask.answered",
        None,
        Some(&named),
        data,
    );
    let shown = card(&h, &given).unwrap();
    assert_eq!(shown["answer"], json!("later"));
    assert!(shown.get("open").is_none());

    // By the task, and only a card raised after the text came.
    let mut h = fleet();
    ask(&mut h, Some(TASK), "An older one?");
    let given = reported(&mut h, "You can choose in the card.");
    assert_eq!(card(&h, &given), None);
    ask(&mut h, None, "You can choose in the card what comes first?");
    assert_eq!(card(&h, &given), None, "like words are no tie");
    let of_task = ask(&mut h, Some(TASK), "Which first?");
    assert_eq!(card(&h, &given).unwrap()["id"], json!(of_task));
}

#[test]
fn a_task_has_its_questions_also_those_the_state_let_go() {
    let mut h = fleet();
    h.read_book();
    let old = ask(&mut h, Some(TASK), "Pictures or text?");
    let data = json!({ "answer": "pictures", "msg": "m" });
    put_re(
        &mut h,
        "human:board",
        "ask.answered",
        None,
        Some(&old),
        data,
    );
    h.state.asks.remove(&old).unwrap();
    let open = ask(&mut h, Some(TASK), "Now or later?");
    ask(&mut h, None, "Of no task?");
    let gone = ask(&mut h, Some(TASK), "Needless?");
    let data = json!({ "reason": "settled" });
    put_re(&mut h, ROOT, "ask.withdrawn", None, Some(&gone), data);

    let talk = h.talk(&task(), Utc::now()).unwrap();
    let ids: Vec<&Value> = (talk["questions"].as_array().unwrap().iter())
        .map(|q| &q["id"])
        .collect();
    assert_eq!(ids, [&json!(open), &json!(old)]);
    assert_eq!(talk["questions"][0]["you"], json!(true));
    assert_eq!(talk["questions"][1]["answer"], json!("pictures"));
    assert!(
        talk["questions"][1].get("answeredBy").is_none(),
        "the person"
    );
    assert!(talk.get("missing").is_none());
}

#[test]
fn a_hub_that_has_not_read_its_book_says_that_questions_are_missing() {
    let h = fleet();
    let talk = h.talk(&task(), Utc::now()).unwrap();
    assert_eq!(talk["missing"], json!("reading the log"));
}
