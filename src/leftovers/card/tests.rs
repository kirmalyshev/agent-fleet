use super::*;
use crate::event::{Actor, AskAnswered, AskRaised, Envelope, GiveupRequested, Known, Level};
use crate::state::Role;

const BOSS: &str = "agent:h/s/boss";

/// A state with a root coordinator, a gone agent's scratch holding a clone with unpushed work,
/// and a card about it that a person answered.
struct Fx {
    _d: tempfile::TempDir,
    base: PathBuf,
    folder: String,
    s: State,
}

fn say(s: &mut State, actor: (ActorKind, &str), re: Option<&str>, body: Known) -> String {
    let actor = Actor {
        kind: actor.0,
        id: actor.1.into(),
    };
    let mut e = Envelope::new(actor, "p", body).into_event();
    e.re = re.map(str::to_string);
    let id = e.id.clone();
    s.apply(&e);
    id
}

fn git(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok, "{args:?}");
}

fn fx() -> Fx {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap().join("agent-fleet/tmp");
    let folder = base.join("s/dv/clone");
    std::fs::create_dir_all(&folder).unwrap();
    git(&folder, &["init", "-q", "-b", "main"]);
    std::fs::write(folder.join("a.txt"), "a\n").unwrap();
    git(&folder, &["add", "a.txt"]);
    git(&folder, &["commit", "-qm", "only-here"]);
    std::fs::write(folder.join("a.txt"), "changed\n").unwrap();
    let mut s = State::default();
    s.roles.insert(
        BOSS.into(),
        Role {
            level: Level::RootCoordinator,
            lead: None,
            domain: None,
            by: BOSS.into(),
            since: Utc::now(),
        },
    );
    let up = crate::event::AgentUp {
        agent: BOSS.into(),
        host: "h".into(),
        kind: None,
        state: crate::event::AgentState::Idle,
        pane: None,
    };
    say(
        &mut s,
        (ActorKind::Host, "host:h"),
        None,
        Known::AgentUp(up),
    );
    Fx {
        folder: folder.to_string_lossy().into_owned(),
        _d: d,
        base,
        s,
    }
}

/// A card with `question`, `context` and `options`, answered `answer` by `by`.
fn card(f: &mut Fx, question: &str, context: &str, answer: &str, by: ActorKind) -> String {
    let ask = Known::AskRaised(AskRaised {
        question: question.replace("{}", &f.folder),
        options: [
            "Yes, delete it",
            "Да, удалить",
            "Yes, but keep it",
            "No",
            "Да, не надо",
        ]
        .map(String::from)
        .to_vec(),
        context: Some(context.replace("{}", &f.folder)),
        recommendation: None,
        cause: None,
        note_options: vec![],
        not_urgent: false,
        lead: None,
        reference: None,
        rule: None,
        why: None,
        addressee: None,
        passes: vec![],
    });
    // Raised after everything in the folder was written.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let id = say(&mut f.s, (ActorKind::Agent, BOSS), None, ask);
    let answered = Known::AskAnswered(AskAnswered {
        answer: answer.into(),
        approve: false,
        approves: None,
        msg: ulid::Ulid::new().to_string(),
        avoidable: None,
    });
    let actor = match by {
        ActorKind::Human => (ActorKind::Human, "human:board"),
        _ => (by, BOSS),
    };
    say(&mut f.s, actor, Some(&id), answered);
    id
}

fn yes(f: &mut Fx) -> String {
    card(f, "Delete {}?", "", "Yes, delete it", ActorKind::Human)
}

async fn run(f: &Fx, card: &str, by: &str) -> (bool, String) {
    let g = Giveup {
        request: GiveupRequested {
            host: "h".into(),
            path: f.folder.clone(),
        },
        by: by.into(),
        by_kind: ActorKind::Agent,
        since: Utc::now(),
        result: None,
        card: Some(card.into()),
    };
    give_up(&f.s, "h", Some(&f.base), &g, card).await
}

/// Whether this machine hid a process from the proof: another test's, started a moment ago
/// (#1121). The folder then stays, rightly.
fn unproven(text: &str) -> bool {
    text.contains("cannot be read; nothing removed")
}

async fn refused(f: &Fx, card: &str, by: &str, why: &str) {
    let (ok, text) = run(f, card, by).await;
    assert!(!ok && text.contains(why), "{why}: {text}");
    assert!(Path::new(&f.folder).join("a.txt").exists(), "{why}");
}

#[tokio::test]
async fn a_yes_removes_the_folder_and_lists_what_went_with_it() {
    let mut f = fx();
    let id = yes(&mut f);
    let (ok, text) = run(&f, &id, BOSS).await;
    if unproven(&text) {
        return;
    }
    assert!(ok, "{text}");
    assert!(text.contains("differs:  M a.txt"), "{text}");
    assert!(
        text.contains("unpushed: ") && text.contains("only-here"),
        "{text}"
    );
    assert!(!Path::new(&f.folder).exists());
}

#[tokio::test]
async fn a_card_in_russian_and_one_that_names_the_folder_in_a_command_hold() {
    for (question, context, answer) in [
        ("Папка {} не нужна. Удалить?", "", "Да, удалить"),
        ("Clean up?", "$ host: rm -r {} # delete", "Yes, delete it"),
    ] {
        let mut f = fx();
        let id = card(&mut f, question, context, answer, ActorKind::Human);
        let (ok, text) = run(&f, &id, BOSS).await;
        assert!(ok || unproven(&text), "{question}: {text}");
    }
}

#[tokio::test]
async fn a_card_that_is_not_a_persons_yes_to_this_folder_removes_nothing() {
    let other = "Delete {}-2?";
    for (question, context, answer, by, why) in [
        (
            "Delete {}?",
            "",
            "Yes, delete it",
            ActorKind::Agent,
            "not answered yet",
        ),
        ("Delete {}?", "", "No", ActorKind::Human, "not a yes"),
        (
            "Delete {}?",
            "",
            "yes please",
            ActorKind::Human,
            "one of its options",
        ),
        (
            "Delete {}?",
            "",
            "Yes, but keep it",
            ActorKind::Human,
            "takes its yes back",
        ),
        (
            "Удалить {}?",
            "",
            "Да, не надо",
            ActorKind::Human,
            "takes its yes back",
        ),
        (
            other,
            "",
            "Yes, delete it",
            ActorKind::Human,
            "does not name",
        ),
        (
            "Delete {}/a.txt?",
            "",
            "Yes, delete it",
            ActorKind::Human,
            "does not name",
        ),
        (
            "Delete {} and /x/agent-fleet/tmp/s/dv2?",
            "",
            "Yes, delete it",
            ActorKind::Human,
            "another folder",
        ),
    ] {
        let mut f = fx();
        let id = card(&mut f, question, context, answer, by);
        refused(&f, &id, BOSS, why).await;
    }
    let mut f = fx();
    let id = card(
        &mut f,
        "Дать доступ к {}?",
        "",
        "Да, удалить",
        ActorKind::Human,
    );
    // The option asks for it; a question about access alone would not.
    assert!(f.s.card_to_give_up(&id, "h", &f.folder).is_ok());
    let mut f = fx();
    let ask = card(
        &mut f,
        "Look at {}?",
        "",
        "Yes, delete it",
        ActorKind::Human,
    );
    assert!(f.s.card_to_give_up(&ask, "h", &f.folder).is_ok());
    refused(&f, "01NOCARD", BOSS, "there is no card").await;
    let id = yes(&mut f);
    refused(&f, &id, "agent:h/s/other", "root coordinator").await;
}

#[tokio::test]
async fn a_used_card_removes_nothing() {
    let mut f = fx();
    let id = yes(&mut f);
    let request = GiveupRequested {
        host: "h".into(),
        path: f.folder.clone(),
    };
    let asked = say(
        &mut f.s,
        (ActorKind::Agent, BOSS),
        Some(&id),
        Known::GiveupRequested(request),
    );
    let done = crate::event::GiveupResult {
        ok: true,
        text: String::new(),
    };
    say(
        &mut f.s,
        (ActorKind::Host, "host:h"),
        Some(&asked),
        Known::GiveupResult(done),
    );
    refused(&f, &id, BOSS, "is used").await;
}

#[tokio::test]
async fn an_agent_that_is_up_or_due_back_keeps_its_scratch() {
    let mut f = fx();
    let id = yes(&mut f);
    f.s.agents.insert_away("agent:h/s/dv".into(), Utc::now());
    assert!(!f.s.agents.returning("agent:h/s/dv"));
    let up = crate::event::AgentUp {
        agent: "agent:h/s/dv".into(),
        host: "h".into(),
        kind: None,
        state: crate::event::AgentState::Idle,
        pane: None,
    };
    say(
        &mut f.s,
        (ActorKind::Host, "host:h"),
        None,
        Known::AgentUp(up),
    );
    refused(&f, &id, BOSS, "is not gone").await;
}

#[tokio::test]
async fn a_link_out_a_later_write_an_open_file_and_a_worktree_keep_the_folder() {
    let mut f = fx();
    std::os::unix::fs::symlink(f.base.parent().unwrap(), Path::new(&f.folder).join("out")).unwrap();
    let id = yes(&mut f);
    refused(&f, &id, BOSS, "link out of the folder").await;

    let mut f = fx();
    let id = yes(&mut f);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(Path::new(&f.folder).join("new.txt"), "n\n").unwrap();
    refused(&f, &id, BOSS, "written to after the card").await;

    let mut f = fx();
    let folder = PathBuf::from(&f.folder);
    let outside = f.base.join("s/dv/wt");
    git(
        &folder,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            outside.to_str().unwrap(),
        ],
    );
    let id = yes(&mut f);
    refused(&f, &id, BOSS, "git worktree outside").await;

    let mut f = fx();
    let id = yes(&mut f);
    let mut held = std::process::Command::new("sleep")
        .arg("30")
        .stdin(std::fs::File::open(Path::new(&f.folder).join("a.txt")).unwrap())
        .spawn()
        .unwrap();
    refused(&f, &id, BOSS, "open").await;
    held.kill().unwrap();
    held.wait().unwrap();
}

#[test]
fn only_a_folder_of_an_agents_scratch_has_an_owner() {
    let base = Path::new("/b");
    let of = |p: &str| owner(base, "h", Path::new(p));
    for p in ["/b/s/dv", "/b/s/dv/clone", "/b/.held/s/dv@12/clone"] {
        assert_eq!(of(p).as_deref(), Some("agent:h/s/dv"), "{p}");
    }
    for p in [
        "/b",
        "/b/s",
        "/b/.held/s",
        "/b/.other/s/dv",
        "/c/s/dv",
        "/b/.held/s/dv",
    ] {
        assert_eq!(of(p), None, "{p}");
    }
}
