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
        goal_yes: None,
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
        merge_yes: None,
        builds: None,
    });
    // Raised after everything in the folder was written.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let id = say(&mut f.s, (ActorKind::Agent, BOSS), None, ask);
    let answered = Known::AskAnswered(AskAnswered {
        said: None,
        rule: None,
        why: None,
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
    let view = || Ok(f.s.clone());
    run_on(f, &view, card, by).await
}

async fn run_on(f: &Fx, view: &View<'_>, card: &str, by: &str) -> (bool, String) {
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
    give_up(view, "h", &places(f), &g, card).await
}

/// The real look for open files, without the processes this user cannot read: another test's,
/// started a moment ago, would keep every folder (#1121).
fn holders_only(p: &Path) -> Look<'_> {
    Box::pin(async move {
        let mut got = crate::scan::open_in(p).await?;
        got.unseen.clear();
        Ok(got)
    })
}

type Look<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<crate::scan::Probe, String>> + Send + 'a>,
>;

fn places(f: &Fx) -> Places {
    let root = f.base.parent().unwrap().parent().unwrap();
    Places {
        base: Some(f.base.clone()),
        pads: root.join("claude-1"),
        configs: Ok(vec![root.join("config")]),
        probe: holders_only,
    }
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
        assert!(ok, "{question}: {text}");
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
    assert!(f.s.card_to_give_up(&id, "h", &f.folder, &resolved).is_ok());
    let mut f = fx();
    let ask = card(
        &mut f,
        "Look at {}?",
        "",
        "Yes, delete it",
        ActorKind::Human,
    );
    assert!(f.s.card_to_give_up(&ask, "h", &f.folder, &resolved).is_ok());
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
async fn a_later_write_an_open_file_and_a_worktree_keep_the_folder() {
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

#[tokio::test]
async fn a_link_that_leads_out_or_nowhere_goes_and_what_it_names_stays_whole() {
    let mut f = fx();
    let outside = f.base.parent().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("mine"), "mine").unwrap();
    let folder = PathBuf::from(&f.folder);
    std::os::unix::fs::symlink(&outside, folder.join("out")).unwrap();
    std::os::unix::fs::symlink("/nowhere/at/all", folder.join("dangling")).unwrap();
    let id = yes(&mut f);
    let (ok, text) = run(&f, &id, BOSS).await;
    assert!(ok, "{text}");
    assert!(!folder.exists());
    assert_eq!(
        std::fs::read_to_string(outside.join("mine")).unwrap(),
        "mine"
    );
}

/// A submodule somebody looked at since: only its index and git's folders changed. Its work is
/// listed, and so are the files in no repository.
#[tokio::test]
async fn a_submodule_looked_at_after_the_card_is_no_write_and_its_work_is_listed() {
    let mut f = fx();
    let folder = PathBuf::from(&f.folder);
    let lib = f.base.parent().unwrap().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    git(&lib, &["init", "-q", "-b", "main"]);
    git(&lib, &["commit", "-q", "--allow-empty", "-m", "lib"]);
    let allow = "protocol.file.allow=always";
    git(
        &folder,
        &[
            "-c",
            allow,
            "submodule",
            "add",
            "-q",
            lib.to_str().unwrap(),
            "sub",
        ],
    );
    git(
        &folder.join("sub"),
        &["commit", "-q", "--allow-empty", "-m", "in-the-submodule"],
    );
    // The clone's parent folder is the scratch: a note beside the clone is in no repository.
    f.folder = folder.parent().unwrap().to_string_lossy().into_owned();
    std::fs::write(Path::new(&f.folder).join("note"), "n").unwrap();
    let id = yes(&mut f);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let index = folder.join(".git/modules/sub/index");
    std::fs::copy(&index, index.with_extension("lock")).unwrap();
    std::fs::rename(index.with_extension("lock"), &index).unwrap();
    let (ok, text) = run(&f, &id, BOSS).await;
    assert!(ok, "{text}");
    assert!(
        text.contains("clone/sub: unpushed: ") && text.contains("in-the-submodule"),
        "{text}"
    );
    assert!(text.contains("outside any repository: note"), "{text}");
}

#[tokio::test]
async fn a_lost_agent_and_one_that_works_on_under_a_new_name_keep_the_scratch() {
    let dv = "agent:h/s/dv";
    let mut f = fx();
    let id = yes(&mut f);
    let down = crate::event::AgentDown {
        agent: dv.into(),
        reason: Some("gone from herdr".into()),
        session: None,
    };
    let up = |agent: &str| {
        Known::AgentUp(crate::event::AgentUp {
            agent: agent.into(),
            host: "h".into(),
            kind: None,
            state: crate::event::AgentState::Idle,
            pane: None,
        })
    };
    let by = (ActorKind::Host, "host:h");
    say(&mut f.s, by, None, up(dv));
    say(&mut f.s, by, None, Known::AgentDown(down));
    assert!(f.s.agents.lost_until(dv, Utc::now()).is_some());
    refused(&f, &id, BOSS, "is not gone").await;

    let mut f = fx();
    let id = yes(&mut f);
    f.s.renamed.insert(dv.into(), "agent:h/s/new".into());
    say(&mut f.s, by, None, up("agent:h/s/new"));
    refused(&f, &id, BOSS, "is not gone").await;
}

#[tokio::test]
async fn an_owner_that_comes_up_while_the_work_is_listed_keeps_the_folder() {
    let mut f = fx();
    let id = yes(&mut f);
    let mut back = f.s.clone();
    let up = crate::event::AgentUp {
        agent: "agent:h/s/dv".into(),
        host: "h".into(),
        kind: None,
        state: crate::event::AgentState::Idle,
        pane: None,
    };
    say(
        &mut back,
        (ActorKind::Host, "host:h"),
        None,
        Known::AgentUp(up),
    );
    let rounds = std::sync::atomic::AtomicUsize::new(0);
    let view = || match rounds.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
        0 => Ok(f.s.clone()),
        _ => Ok(back.clone()),
    };
    let (ok, text) = run_on(&f, &view, &id, BOSS).await;
    assert!(!ok && text.contains("is not gone"), "{text}");
    assert!(Path::new(&f.folder).join("a.txt").exists());
    let unread = || Err("the fleet state cannot be read".to_string());
    let (ok, text) = run_on(&f, &unread, &id, BOSS).await;
    assert!(!ok && text.contains("cannot be read"), "{text}");
}

/// A Mac's `/tmp` is a link: the card's path and the asked one are compared as they resolve.
#[tokio::test]
async fn a_path_through_a_link_names_the_same_folder() {
    let mut f = fx();
    let via = f.base.parent().unwrap().join("via");
    std::os::unix::fs::symlink(&f.base, &via).unwrap();
    let real = f.folder.clone();
    f.folder = via.join("s/dv/clone").to_string_lossy().into_owned();
    let id = yes(&mut f);
    let (ok, text) = run(&f, &id, BOSS).await;
    assert!(ok, "{text}");
    assert!(!Path::new(&real).exists());
}

#[tokio::test]
async fn a_folder_of_an_ended_sessions_scratchpad_goes_and_a_live_ones_stays() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = fx();
    let root = f.base.parent().unwrap().parent().unwrap().to_path_buf();
    let mut dir = root.join("claude-1");
    for part in ["", "s", "0001", "scratchpad"] {
        dir.push(part);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let folder = dir.join("clone");
    std::fs::rename(&f.folder, &folder).unwrap();
    f.folder = folder.to_string_lossy().into_owned();
    let id = yes(&mut f);
    let config = root.join("config");
    for d in ["sessions", "projects/p"] {
        std::fs::create_dir_all(config.join(d)).unwrap();
    }
    let session = format!("{{\"pid\":{},\"sessionId\":\"sid\"}}", std::process::id());
    std::fs::write(config.join("sessions/1.json"), session).unwrap();
    let pad = serde_json::json!({ "scratchpadDirectory": dir });
    std::fs::write(config.join("projects/p/sid.jsonl"), format!("{pad}\n")).unwrap();
    refused(&f, &id, BOSS, "is live").await;
    std::fs::remove_file(config.join("sessions/1.json")).unwrap();
    let (ok, text) = run(&f, &id, BOSS).await;
    assert!(ok, "{text}");
    assert!(!folder.exists());
}

#[test]
fn a_long_list_is_cut_to_what_one_answer_takes() {
    let work: Vec<String> = (0..2000)
        .map(|i| format!("r: differs: file-{i:04}"))
        .collect();
    let text = said(&work);
    assert!(
        text.len() < LISTED + 100 && text.contains(" more, in the host's log"),
        "{}",
        text.len()
    );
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
