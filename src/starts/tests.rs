use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::event::{RetireOutcome, RetireRequested};
use crate::retire_state::Retire;

const A: &str = "agent:h/s/a";
const B: &str = "agent:h/s/b";

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn record(agent: &str, folder: &Path) -> Record {
    Record {
        agent: agent.into(),
        kind: "claude".into(),
        args: Some(s(&["--no-chrome"])),
        folder: folder.to_string_lossy().into_owned(),
        origin: Origin::Fleet,
        at: Some(Utc::now()),
        ..Default::default()
    }
}

fn found(data: &Path, agent: &str) -> Record {
    match read(data, agent) {
        Read::Found(r) => *r,
        other => panic!("{agent}: {other:?}"),
    }
}

#[test]
fn a_record_is_its_users_only_and_replaced_whole() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(read(d.path(), A), Read::Missing);
    let mut r = record(A, d.path());
    save(d.path(), &r);
    r.model = Some("opus".into());
    save(d.path(), &r);
    assert_eq!(found(d.path(), A), r);
    let dir = d.path().join("starts/s");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir.join("a.json")), 0o600);
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "no temporary file left"
    );
}

#[test]
fn an_older_file_reads_and_a_broken_one_is_said_to_be_unreadable() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("starts/s");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.json"), r#"{"agent":"agent:h/s/a","later":1}"#).unwrap();
    let old = found(d.path(), A);
    assert_eq!(old.origin, Origin::Unknown, "not said is not the fleet's");
    assert_eq!(old.args, None);
    let taken = r#"{"origin":{"by":"taken_in"}}"#;
    std::fs::write(dir.join("a.json"), taken).unwrap();
    assert_eq!(
        found(d.path(), A).origin,
        Origin::TakenIn { may_return: false }
    );
    for broken in ["", "{", r#"{"origin":{"by":"somebody_else"}}"#] {
        std::fs::write(dir.join("a.json"), broken).unwrap();
        assert!(
            matches!(read(d.path(), A), Read::Unreadable(_)),
            "{broken:?}"
        );
    }
}

#[test]
fn a_rename_moves_the_record_and_the_scratch_keeps_its_name() {
    let d = tempfile::tempdir().unwrap();
    let mut r = record(A, d.path());
    r.scratch = Some("/x/tmp/s/a".into());
    save(d.path(), &r);
    let mut state = State::default();
    state.renamed.insert(A.into(), B.into());
    reconcile(d.path(), &state, "h", &BTreeMap::new());
    assert_eq!(read(d.path(), A), Read::Missing);
    let moved = found(d.path(), B);
    assert_eq!((moved.agent.as_str(), moved.scratch), (B, r.scratch));
}

/// A retire that ran for `A` and answered `outcome`.
fn retired(outcome: RetireOutcome) -> State {
    let request = RetireRequested {
        agent: A.into(),
        host: "h".into(),
        decide: None,
        rule: None,
        replace_lead: None,
    };
    let asked = Utc::now() + chrono::Duration::seconds(1);
    let r = Retire::requested(request, A.into(), "p".into(), asked, None).answered(outcome);
    let mut state = State::default();
    state.retires.insert("r1".into(), r);
    state
}

#[test]
fn a_retire_and_a_gone_folder_remove_it_and_a_down_agent_keeps_it() {
    let d = tempfile::tempdir().unwrap();
    let there = d.path().to_path_buf();
    let gone = d.path().join("gone");

    save(d.path(), &record(A, &there));
    reconcile(d.path(), &State::default(), "h", &BTreeMap::new());
    found(d.path(), A);
    reconcile(
        d.path(),
        &retired(RetireOutcome::Kept),
        "h",
        &BTreeMap::new(),
    );
    found(d.path(), A);
    reconcile(
        d.path(),
        &retired(RetireOutcome::Retired),
        "h",
        &BTreeMap::new(),
    );
    assert_eq!(read(d.path(), A), Read::Missing);

    // A start after the retire was asked is another life's.
    let mut later = record(A, &there);
    later.at = Some(Utc::now() + chrono::Duration::minutes(1));
    save(d.path(), &later);
    reconcile(
        d.path(),
        &retired(RetireOutcome::Retired),
        "h",
        &BTreeMap::new(),
    );
    found(d.path(), A);

    save(d.path(), &record(A, &gone));
    let mut up = State::default();
    up.agents.insert_away(A.into(), Utc::now());
    reconcile(d.path(), &up, "h", &BTreeMap::new());
    assert_eq!(read(d.path(), A), Read::Missing, "its folder is gone");
}

#[test]
fn an_unreadable_record_stays_while_the_log_knows_the_agent() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("starts/s");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.json"), "{").unwrap();
    let mut known = State::default();
    known.agents.insert_away(A.into(), Utc::now());
    reconcile(d.path(), &known, "h", &BTreeMap::new());
    assert!(dir.join("a.json").exists());
    reconcile(d.path(), &State::default(), "h", &BTreeMap::new());
    assert!(!dir.join("a.json").exists());
}

fn own() -> Own {
    Own {
        dirs: vec!["/x/tmp/s/a".into()],
        data: "/x/data".into(),
    }
}

#[test]
fn running_arguments_keep_the_fleets_and_name_what_is_lost() {
    let running = s(&[
        "--resume",
        "old",
        "--model",
        "opus",
        "--verbose",
        "--setting-sources",
        "project,local",
        "--settings",
        "/x/tmp/s/a/fleet-settings.json",
        "--strict-mcp-config",
        "--mcp-config",
        "/x/tmp/s/a/mcp.json",
        "--add-dir",
        "/srv/other",
        "--api-key=sk-made-up-flag",
        "--",
        "go",
    ]);
    let (fleet, model, lost) = from_running("claude", &running, &s(&["--verbose"]), &own());
    assert_eq!(
        fleet,
        s(&[
            "--setting-sources",
            "project,local",
            "--settings",
            "/x/tmp/s/a/fleet-settings.json",
            "--strict-mcp-config",
            "--mcp-config",
            "/x/tmp/s/a/mcp.json",
        ])
    );
    assert_eq!(model.as_deref(), Some("opus"));
    assert_eq!(lost, s(&["--add-dir", "--api-key"]));
}

#[test]
fn a_key_in_running_arguments_is_never_stored() {
    let settings = r#"{"env":{"K":"sk-made-up-inline"}}"#;
    let claude = s(&["--settings", settings]);
    let codex = s(&[
        "resume",
        "old",
        "-c",
        "model_providers.x.key=sk-made-up-codex",
    ]);
    for (kind, running, source) in [
        ("claude", &claude, claude.clone()),
        ("claude", &claude, Vec::new()),
        (
            "codex",
            &codex,
            s(&["-c", "model_providers.x.key=sk-made-up-codex"]),
        ),
        ("codex", &codex, Vec::new()),
    ] {
        let (fleet, model, lost) = from_running(kind, running, &source, &own());
        let all = format!("{fleet:?} {model:?} {lost:?}");
        assert!(!all.contains("sk-made-up"), "{all}");
    }
}

#[test]
fn the_coordinators_record_has_its_model_and_no_first_message() {
    let d = tempfile::tempdir().unwrap();
    let id = "agent:h/s/coordinator";
    let argv = crate::setup::claude_argv(
        Path::new("/c/prompt.md"),
        None,
        "first message",
        Some("opus"),
        &s(&["--no-chrome"]),
    );
    coordinator(d.path(), id, "claude", &argv[1..], d.path());
    let r = found(d.path(), id);
    assert_eq!(r.model.as_deref(), Some("opus"));
    assert_eq!(r.source, Source::Coordinator);
    let args = r.args.unwrap();
    assert_eq!(
        args,
        s(&[
            "--name",
            "coordinator",
            "--append-system-prompt-file",
            "/c/prompt.md",
            "--no-chrome"
        ])
    );
}

#[test]
fn a_handoff_leaves_no_record_of_the_replaced_agent() {
    let d = tempfile::tempdir().unwrap();
    save(d.path(), &record(A, d.path()));
    let mut state = State::default();
    state.successors.insert(A.into(), B.into());
    reconcile(d.path(), &state, "h", &BTreeMap::new());
    assert_eq!(read(d.path(), A), Read::Missing);
}

/// The flags the lean start really writes are all known as the fleet's: a new one that is not
/// would be named lost here.
#[test]
fn the_lean_starts_own_arguments_are_all_the_fleets() {
    let d = tempfile::tempdir().unwrap();
    let keep = crate::lean::Keep {
        received: None,
        mcp: &[],
        connectors: false,
        checkout: None,
        ..Default::default()
    };
    let args = crate::lean::root_args(d.path(), &keep).unwrap();
    let own = Own {
        dirs: vec![d.path().into()],
        data: "/x/data".into(),
    };
    let (fleet, _, lost) = from_running("claude", &args, &[], &own);
    assert_eq!((fleet, lost), (args, Vec::new()));
}

#[test]
fn a_rename_onto_a_name_with_an_earlier_record_replaces_it() {
    let d = tempfile::tempdir().unwrap();
    let mut a = record(A, d.path());
    a.scratch = Some("/x/tmp/s/a".into());
    // `b` went down and was not retired; its start is even the later one.
    let mut b = record(B, d.path());
    b.scratch = Some("/x/tmp/s/b".into());
    b.at = a.at.map(|t| t + chrono::Duration::minutes(1));
    b.model = Some("another".into());
    save(d.path(), &a);
    save(d.path(), &b);
    let mut state = State::default();
    state.renamed.insert(A.into(), B.into());
    reconcile(d.path(), &state, "h", &BTreeMap::new());
    assert_eq!(read(d.path(), A), Read::Missing);
    a.agent = B.into();
    assert_eq!(found(d.path(), B), a);

    // The agent's own later start under the new name stays.
    let mut later = a.clone();
    later.at = a.at.map(|t| t + chrono::Duration::minutes(1));
    later.model = Some("newer".into());
    save(d.path(), &later);
    a.agent = A.into();
    save(d.path(), &a);
    reconcile(d.path(), &state, "h", &BTreeMap::new());
    assert_eq!(read(d.path(), A), Read::Missing);
    assert_eq!(found(d.path(), B), later);
}

/// A disk not mounted yet: the folder is not there, and neither is what would prove it gone.
#[test]
fn a_folder_is_gone_only_when_its_parent_and_its_checkout_are_there() {
    let d = tempfile::tempdir().unwrap();
    let data = d.path().join("data");
    let checkout = d.path().join("co");
    let trees = d.path().join("trees");
    std::fs::create_dir_all(&trees).unwrap();
    // An empty folder where the disk is to be mounted.
    std::fs::create_dir_all(&checkout).unwrap();
    let checkouts = BTreeMap::from([("o/r".to_string(), checkout.clone())]);
    let spawned = |folder: &Path| Record {
        source: Source::Profile {
            profile: "p".into(),
            repo: "o/r".into(),
        },
        ..record(A, folder)
    };
    let kept = |r: &Record| {
        save(&data, r);
        reconcile(&data, &State::default(), "h", &checkouts);
        matches!(read(&data, A), Read::Found(_))
    };
    assert!(
        kept(&spawned(&trees.join("t"))),
        "the checkout is not there"
    );
    std::fs::create_dir(checkout.join(".git")).unwrap();
    let no_parent = d.path().join("unmounted/t");
    assert!(kept(&spawned(&no_parent)), "its parent is not there");
    assert!(!kept(&spawned(&trees.join("t"))), "gone");
}
