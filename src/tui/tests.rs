use super::*;
use crate::state::Agent;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// A fleet with a root coordinator that records what it is told.
struct Told(std::sync::Mutex<Vec<(String, String)>>);

impl Fleet for Told {
    async fn snapshot(&self) -> Result<(State, Option<String>)> {
        let mut s = State::default();
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: crate::event::Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "x".into(),
                since: Utc::now(),
            },
        );
        Ok((s, None))
    }
    async fn task(&self, _: &str, _: Known, _: Option<String>) -> Result<String> {
        unreachable!()
    }
    async fn tell(&self, a: &str, t: &str) -> Result<String> {
        self.0.lock().unwrap().push((a.into(), t.into()));
        Ok(String::new())
    }
    async fn answer(&self, ask: &str, t: &str, approve: bool) -> Result<String> {
        self.0
            .lock()
            .unwrap()
            .push((ask.into(), format!("{t} {approve}")));
        Ok("e1".into())
    }
    fn cli(&self) -> Vec<String> {
        // Prints the command line it was given, as the CLI's outcome line.
        ["sh", "-c", "echo \"$@\"", "agent-fleet"]
            .map(str::to_string)
            .to_vec()
    }
    fn instance(&self) -> &str {
        "i"
    }
    fn hub(&self) -> String {
        String::new()
    }
    fn host(&self) -> String {
        "h".into()
    }
}

#[tokio::test]
async fn x_refuses_a_tree_with_uncommitted_work_and_removes_a_clean_one() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let wt = dir.path().join("wt");
    let g = |d: &Path, a: &[&str]| {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(d)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(a)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{a:?}");
    };
    std::fs::create_dir(&repo).unwrap();
    g(&repo, &["init", "-q", "-b", "main"]);
    g(&repo, &["commit", "-q", "--allow-empty", "-m", "i"]);
    g(
        &repo,
        &["worktree", "add", "-q", "-b", "w", wt.to_str().unwrap()],
    );
    std::fs::write(wt.join("work.txt"), "x").unwrap();
    let (r, w) = (repo.to_str().unwrap(), wt.to_str().unwrap());
    let e = retire(r, w, None).await.unwrap_err().to_string();
    assert!(e.starts_with("refused") && wt.exists(), "{e}");
    std::fs::remove_file(wt.join("work.txt")).unwrap();
    // A clean, pushed submodule is no reason to keep it, though plain git wants `--force`.
    let up = dir.path().join("up");
    std::fs::create_dir(&up).unwrap();
    g(&up, &["init", "-q", "-b", "main"]);
    g(&up, &["commit", "-q", "--allow-empty", "-m", "up"]);
    let allow = "protocol.file.allow=always";
    let url = up.to_str().unwrap();
    g(&wt, &["-c", allow, "submodule", "add", "-q", url, "s"]);
    g(&wt, &["commit", "-q", "-m", "sub"]);
    std::fs::write(wt.join("s/work.txt"), "x").unwrap();
    let e = retire(r, w, None).await.unwrap_err().to_string();
    assert!(e.starts_with("refused") && wt.exists(), "{e}");
    std::fs::remove_file(wt.join("s/work.txt")).unwrap();
    retire(r, w, None).await.unwrap();
    assert!(!wt.exists());
}

/// Runs the removal step under way, as the main loop does between keys.
async fn settle<F: Fleet>(app: &mut App, fleets: &[F]) {
    let r = app.removal.clone().expect("a removal under way");
    let got = step(&fleets[r.at], r).await;
    stepped(app, got);
}

#[tokio::test]
async fn x_checks_ownership_before_it_asks_and_again_after_the_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (repo, wt) = (root.join("repo"), root.join("wt"));
    let (r, w) = (repo.to_str().unwrap(), wt.to_str().unwrap());
    let g = |d: &str, a: &[&str]| {
        let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let args = [&id[..], &["-c", "commit.gpgsign=false"], a].concat();
        crate::worktree::git(Path::new(d), &args).unwrap_or_else(|| panic!("{a:?}"));
    };
    std::fs::create_dir(&repo).unwrap();
    g(r, &["init", "-q", "-b", "main"]);
    g(r, &["commit", "-q", "--allow-empty", "-m", "i"]);
    g(r, &["worktree", "add", "-q", "-b", "w", w]);
    let tree: crate::state::Worktree = serde_json::from_value(serde_json::json!({
        "state": {
            "host": "h", "path": w, "repo": r, "head": "abc",
            "unpushed": 0, "dirty": 0, "files": [], "last_commit": Utc::now(),
        },
        "since": Utc::now(),
    }))
    .unwrap();
    let mut state = State::default();
    state.worktrees.insert(worktree_key("h", w), tree);
    let fleets = [Inst::new("alpha", Some(state), None)];
    let mut app = App {
        tab: Tab::Worktrees,
        ..App::new()
    };
    refresh(&mut app, &fleets).await;
    let note = |app: &App| app.note.as_ref().unwrap().0.clone();
    let mark = crate::scan::worktree_gitdir(w)
        .unwrap()
        .join(crate::scan::SPAWN_MARK);

    // A booting spawn: its marker is in the tree, no agent is up, the state has not heard.
    std::fs::write(&mark, "agent:h/s/new").unwrap();
    press(&mut app, &fleets, KeyCode::Char('x')).await;
    settle(&mut app, &fleets).await;
    assert!(matches!(app.mode, Mode::Normal));
    assert!(note(&app).contains("marked for new"), "{}", note(&app));
    std::fs::remove_file(&mark).unwrap();

    // The tree changes while the question is open: a spawn moves in, a file, a commit.
    type Change<'a> = (&'a dyn Fn(), &'a str);
    let spawn = || std::fs::write(&mark, "agent:h/s/new").unwrap();
    let file = || std::fs::write(wt.join("work.txt"), "x").unwrap();
    let commit = || g(w, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let changes: [Change; 3] = [
        (&spawn, "marked for new"),
        (&file, "1 uncommitted files"),
        (&commit, "it moved since it was checked"),
    ];
    for (change, why) in changes {
        press(&mut app, &fleets, KeyCode::Char('x')).await;
        settle(&mut app, &fleets).await;
        assert!(matches!(app.mode, Mode::Confirm(..)), "{}", note(&app));
        change();
        press(&mut app, &fleets, KeyCode::Char('y')).await;
        // No quitting over a removal under way.
        assert!(press(&mut app, &fleets, KeyCode::Char('q')).await);
        settle(&mut app, &fleets).await;
        assert!(note(&app).contains(why) && wt.exists(), "{}", note(&app));
        assert!(app.jobs.is_empty() && app.removal.is_none());
        let _ = std::fs::remove_file(&mark);
        let _ = std::fs::remove_file(wt.join("work.txt"));
    }

    // Nothing stands against it: asked, then removed.
    press(&mut app, &fleets, KeyCode::Char('x')).await;
    settle(&mut app, &fleets).await;
    press(&mut app, &fleets, KeyCode::Char('y')).await;
    settle(&mut app, &fleets).await;
    assert!(!wt.exists(), "{}", note(&app));
    assert!(note(&app).starts_with("removed "), "{}", note(&app));
}

#[tokio::test]
async fn a_retired_worktree_with_an_open_pr_says_so_and_tells_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["remote", "add", "origin", "https://github.com/o/r"],
    ] {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
    let gh = dir.path().join("gh");
    crate::write_script(
        &gh,
        "#!/bin/sh\ncase \"$*\" in *\"--head s-1 \"*) echo '[{\"number\":7}]' ;; *) echo '[]' ;; esac\n",
    );
    let (gh, repo) = (gh.to_str().unwrap(), repo.to_str().unwrap());
    let fleet = Told(Default::default());
    let line = removed_line(&fleet, gh, repo, "/w/s-1", Some("s-1")).await;
    assert!(line.starts_with("removed "), "{line}");
    assert!(line.contains("o/r#7 is still open"), "{line}");
    assert!(line.ends_with("(coordinator told)"), "{line}");
    let told = fleet.0.lock().unwrap().clone();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].0, "agent:h/s/root");
    // No open PR (or no branch): the plain line, nobody told.
    let fleet = Told(Default::default());
    let line = removed_line(&fleet, gh, repo, "/w/s-2", Some("s-2")).await;
    assert!(!line.contains("still open") && fleet.0.lock().unwrap().is_empty());
    assert!(
        !removed_line(&fleet, gh, repo, "/w/x", None)
            .await
            .contains(';')
    );
}

struct Stub;

impl Fleet for Stub {
    async fn snapshot(&self) -> Result<(State, Option<String>)> {
        unreachable!()
    }
    async fn task(&self, _: &str, _: Known, _: Option<String>) -> Result<String> {
        unreachable!()
    }
    async fn tell(&self, _: &str, _: &str) -> Result<String> {
        unreachable!()
    }
    async fn answer(&self, _: &str, _: &str, _: bool) -> Result<String> {
        unreachable!()
    }
    fn cli(&self) -> Vec<String> {
        unreachable!()
    }
    fn instance(&self) -> &str {
        "demo"
    }
    fn hub(&self) -> String {
        "http://hub".into()
    }
    fn host(&self) -> String {
        "h".into()
    }
}

#[test]
fn the_board_draws_agents_and_their_findings() {
    let now = Utc::now();
    let mut state = State::default();
    state.agents.insert(
        "agent:h/s/builder".into(),
        Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: Some("claude".into()),
            pane: Some("w:1".into()),
            state: AgentState::Idle,
            since: now - chrono::Duration::hours(3),
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        },
    );
    let app = App {
        found: findings(&state, now),
        state,
        warn: Some("hub unreachable; local replica".into()),
        ..App::new()
    };
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| draw(f, &app, std::slice::from_ref(&Stub), now))
        .unwrap();
    let screen: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    for want in [
        "agent-fleet demo",
        "1 findings",
        "hub unreachable",
        "builder",
        "idle",
        "q Quit",
    ] {
        assert!(screen.contains(want), "missing {want:?}");
    }
}

#[test]
fn a_rule_row_puts_expiry_in_for_and_explains_itself() {
    use crate::event::{Actor, ActorKind, Envelope, Event, ResourceHold, ResourceLimit};
    let now = Utc::now();
    let until = now + chrono::Duration::hours(3);
    let far = now + chrono::Duration::hours(30);
    let old = now - chrono::Duration::hours(2);
    let ev = |body| {
        Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            body,
        )
        .into_event()
    };
    let hold = |pid: u32, cwd: &str, mins: i64, waiting: bool| {
        let h = ResourceHold {
            host: "h".into(),
            resource: "sim".into(),
            pid,
            started: None,
            cwd: Some(cwd.into()),
            scope: None,
            since: now - chrono::Duration::minutes(mins),
        };
        if waiting {
            Known::ResourceWaiting(h)
        } else {
            Known::ResourceTaken(h)
        }
    };
    let rule = |name: &str, until| {
        Known::ResourceLimit(ResourceLimit {
            host: "h".into(),
            name: name.into(),
            resources: vec!["sim".into()],
            max: 1,
            until,
        })
    };
    let events: Vec<Event> = [
        hold(42, "/w/a", 5, false),
        hold(43, "/w/b", 1, true),
        rule("native", Some(until)),
        rule("far", Some(far)),
        rule("old", Some(old)),
    ]
    .into_iter()
    .map(ev)
    .collect();
    let state = State::fold(&events);
    let mut tables: [TableState; 9] = Default::default();
    tables[Tab::Resources as usize].select(Some(1));
    let mut app = App {
        tab: Tab::Resources,
        tables,
        found: findings(&state, now),
        state,
        ..App::new()
    };
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let local = |t: DateTime<Utc>| t.with_timezone(&chrono::Local);
    let today = |t: DateTime<Utc>| local(t).date_naive() == local(now).date_naive();
    let want_for = |u: DateTime<Utc>| {
        format!(
            "→{}",
            local(u).format(if today(u) { "%H:%M" } else { "%b%d" })
        )
    };
    let rows = |term: &Terminal<TestBackend>| -> Vec<String> {
        term.backend()
            .buffer()
            .content()
            .chunks(120)
            .map(|r| r.iter().map(|c| c.symbol()).collect())
            .collect()
    };
    term.draw(|f| draw(f, &app, std::slice::from_ref(&Stub), now))
        .unwrap();
    let screen = rows(&term);
    let find = |name: &str| screen.iter().find(|r| r.contains(name)).unwrap();
    assert!(
        find("h:native").contains(&want_for(until)),
        "FOR has the expiry"
    );
    let old_row = find("h:old");
    assert!(old_row.contains("expired") && !old_row.contains('→'));
    assert!(find("h:far").contains(&want_for(far)), "FOR has the date");
    let detail = screen.join("\n");
    assert!(detail.contains(&format!("until {}", crate::ui::at(now, far))));
    app.tables[Tab::Resources as usize].select(Some(2));
    term.draw(|f| draw(f, &app, std::slice::from_ref(&Stub), now))
        .unwrap();
    let screen = rows(&term).join("\n");
    for want in [
        "at most 1 of sim".to_string(),
        format!("until {}", crate::ui::at(now, until)),
        "sim: held by pid 42 in a".to_string(),
        "1 waiting".to_string(),
    ] {
        assert!(screen.contains(&want), "missing {want:?}");
    }
    app.tables[Tab::Resources as usize].select(Some(3));
    term.draw(|f| draw(f, &app, std::slice::from_ref(&Stub), now))
        .unwrap();
    let screen = rows(&term).join("\n");
    assert!(screen.contains(&format!("expired at {}", crate::ui::at(now, old))));
}

/// A fleet: a lead agent up, a task with a blocker and a dependency, a lead's open ask, a
/// capacity rule and a hung process on this host.
fn fleet_state() -> State {
    use crate::event::{
        Actor, ActorKind, AgentRole, AskRaised, BlockerRaised, Dep, Envelope, Level, ProcessHung,
        ResourceLimit, TaskCreated,
    };
    let lead = "agent:h/s/lead";
    let by = Actor {
        kind: ActorKind::Agent,
        id: lead.into(),
    };
    let ev = |body, task: Option<&str>| {
        let e = Envelope::new(by.clone(), "p", body);
        match task {
            Some(t) => e.task(t),
            None => e,
        }
        .into_event()
    };
    let t = Some("task:p/1");
    let created = |title: &str| {
        Known::TaskCreated(TaskCreated {
            title: title.into(),
            url: None,
        })
    };
    let mut s = State::fold(&[
        ev(created("first"), Some("task:p/0")),
        ev(created("second"), t),
        ev(
            Known::DepAdded(Dep {
                on: "task:p/0".into(),
            }),
            t,
        ),
        ev(
            Known::BlockerRaised(BlockerRaised {
                what: "CI".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }),
            t,
        ),
        ev(
            Known::AgentRole(AgentRole {
                agent: lead.into(),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            }),
            None,
        ),
        ev(
            Known::AskRaised(AskRaised {
                addressee: None,
                passes: vec![],
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "ship it?".into(),
                options: vec!["yes".into(), "no".into()],
                recommendation: Some("yes".into()),
                context: None,
                cause: None,
            }),
            t,
        ),
        ev(
            Known::ResourceLimit(ResourceLimit {
                host: "h".into(),
                name: "native".into(),
                resources: vec!["sim".into()],
                max: 1,
                until: None,
            }),
            None,
        ),
    ]);
    s.agents.insert(
        lead.into(),
        Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: AgentState::Working,
            since: Utc::now(),
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        },
    );
    s.hung.insert(
        "h:30".into(),
        ProcessHung {
            host: "h".into(),
            pid: 30,
            pids: vec![30, 31],
            agent: Some(lead.into()),
            command: Some("sleep 999".into()),
            started: None,
            evidence: Some("no output".into()),
            since: Some(Utc::now()),
            checked: Some(Utc::now()),
            notice: None,
        },
    );
    s
}

/// The command line an action left: typed (plus what the operator would add), or waiting
/// for `y`.
fn line(app: &App, rest: &str) -> Vec<String> {
    match &app.mode {
        Mode::Input(Input::Command, buf) => words(&format!("{buf}{rest}")).unwrap(),
        Mode::Confirm(_, Pending::Run(args)) => args.clone(),
        _ => panic!("no command"),
    }
}

#[tokio::test]
async fn k_on_a_worktree_asks_kill_for_a_gone_folder_only() {
    let note = |app: &App| app.note.as_ref().unwrap().0.clone();
    let fleet = Told(Default::default());
    let there = tempfile::tempdir().unwrap();
    let gone = there.path().join("gone");
    let gone_path = gone.to_str().unwrap().to_string();
    for (path, want) in [(gone.as_path(), Some("kill 41 42")), (there.path(), None)] {
        let mut app = App::new();
        app.state.worktree_procs.insert(
            "h:w".into(),
            crate::state::Procs {
                procs: crate::event::WorktreeProcs {
                    host: "h".into(),
                    path: path.to_str().unwrap().into(),
                    procs: 2,
                    rss_kb: 1,
                    cpu_pct: 0,
                    names: vec!["node".into()],
                    pids: vec![41, 42],
                    orphaned: true,
                    read_at: None,
                },
                ts: Utc::now(),
            },
        );
        app.tab = Tab::Worktrees;
        app.tables[Tab::Worktrees as usize].select(Some(0));
        action(&mut app, 'K', &fleet).await;
        match want {
            Some(want) => {
                assert_eq!(line(&app, "").join(" "), want);
                let Mode::Confirm(ask, _) = &app.mode else {
                    panic!("no question")
                };
                let named = format!("agent-fleet {want} (node, in {})?", home(&gone_path));
                assert!(ask.starts_with(&named), "{ask}");
            }
            None => {
                assert!(matches!(app.mode, Mode::Normal), "{}", note(&app));
                assert!(note(&app).contains("still there"), "{}", note(&app));
            }
        }
    }
}

#[tokio::test]
async fn every_action_builds_a_command_the_cli_parses() {
    let fleet = Told(Default::default());
    let mut app = App {
        state: fleet_state(),
        ..App::new()
    };
    app.found = findings(&app.state, Utc::now());
    let hung = app.found.iter().position(|f| f.subject == "h:30").unwrap();
    app.tables[Tab::Findings as usize].select(Some(hung));
    let blocker = app.state.blockers.keys().next().unwrap().clone();
    let cases = [
        (
            Tab::Agents,
            'R',
            "implementer --lead coordinator",
            "role lead implementer --lead coordinator".to_string(),
        ),
        (Tab::Agents, 'H', "codex", "handoff lead --to codex".into()),
        (
            Tab::Tasks,
            'n',
            "task:p/2 --title 'two words'",
            "task add task:p/2 --title two words".into(),
        ),
        (
            Tab::Tasks,
            'a',
            "lead",
            "task add task:p/0 --to lead".into(),
        ),
        (
            Tab::Tasks,
            'b',
            "'waits on CI'",
            "block task:p/0 waits on CI".into(),
        ),
        (Tab::Findings, 'K', "", "kill 30 31".into()),
        (
            Tab::Resources,
            'L',
            "sims sim --max 2",
            "resource limit sims sim --max 2".into(),
        ),
        (
            Tab::Resources,
            'U',
            "",
            "resource unlimit native --host h".into(),
        ),
        (Tab::Asks, ':', "self-update", "self-update".into()),
        (Tab::Agents, 'S', "o/r#5", "spawn o/r#5".into()),
        (
            Tab::Agents,
            'c',
            "hello",
            "tell coordinator NOTE tui hello".into(),
        ),
    ];
    for (tab, key, rest, want) in cases {
        app.tab = tab;
        action(&mut app, key, &fleet).await;
        let args = line(&app, rest);
        assert_eq!(args.join(" "), want, "{key}");
        let argv = std::iter::once("agent-fleet".to_string()).chain(args);
        assert!(crate::Cli::try_parse_from(argv).is_ok(), "{want}");
        app.mode = Mode::Normal;
    }
    // The second task waits for the first and has the blocker.
    app.tab = Tab::Tasks;
    app.tables[Tab::Tasks as usize].select(Some(1));
    for (key, rest, want) in [
        ('B', "fixed", format!("unblock {blocker} --note fixed")),
        ('p', "task:p/9", "dep add task:p/1 task:p/9".into()),
        ('P', "", "dep rm task:p/1 task:p/0".into()),
    ] {
        action(&mut app, key, &fleet).await;
        let args = line(&app, rest);
        assert_eq!(args.join(" "), want);
        let argv = std::iter::once("agent-fleet".to_string()).chain(args);
        assert!(crate::Cli::try_parse_from(argv).is_ok(), "{want}");
        app.mode = Mode::Normal;
    }
    // tell: typed, then the CLI's own `tell` waits for `y`.
    app.tab = Tab::Agents;
    action(&mut app, 't', &fleet).await;
    let Mode::Input(what, _) = std::mem::replace(&mut app.mode, Mode::Normal) else {
        panic!("no input")
    };
    entered(&mut app, &fleet, what, "look at #3".into());
    assert_eq!(
        line(&app, "").join(" "),
        "tell agent:h/s/lead NOTE tui look at #3"
    );
    // An ask: approved through the board's endpoint after `y`.
    app.tab = Tab::Asks;
    action(&mut app, 'A', &fleet).await;
    let Mode::Input(what, _) = std::mem::replace(&mut app.mode, Mode::Normal) else {
        panic!("no input")
    };
    entered(&mut app, &fleet, what, "yes".into());
    let Mode::Confirm(_, pending) = std::mem::replace(&mut app.mode, Mode::Normal) else {
        panic!("no confirm")
    };
    assert!(act(&fleet, pending).await.starts_with("answered "));
    let ask = app.state.asks.keys().next().unwrap().clone();
    assert_eq!(fleet.0.lock().unwrap()[0], (ask, "yes true".to_string()));
}

#[test]
fn the_command_line_reads_at_once_asks_before_a_write_and_dry_runs_a_spawn() {
    let w = |s: &str| words(s).unwrap();
    assert_eq!(w(r#"block t "a b" 'c d'"#), ["block", "t", "a b", "c d"]);
    assert!(words("block t \"open").is_err());
    assert_eq!(plan(w("doctor")), Ok(Plan::Read(w("doctor"))));
    assert_eq!(
        plan(w("doctor --apply")),
        Ok(Plan::Write(w("doctor --apply")))
    );
    assert_eq!(plan(w("role lead")), Ok(Plan::Read(w("role lead"))));
    assert_eq!(
        plan(w("role lead --clear")),
        Ok(Plan::Write(w("role lead --clear")))
    );
    assert_eq!(
        plan(w("spawn o/r#5")),
        Ok(Plan::DryRun(w("spawn o/r#5 --dry-run"), w("spawn o/r#5")))
    );
    assert_eq!(plan(w("dev clean")), Ok(Plan::Write(w("dev clean"))));
    for read in [
        "help",
        "api schema",
        "task add --help",
        "block -h",
        "dev ls",
        "ask ls",
    ] {
        assert_eq!(plan(w(read)), Ok(Plan::Read(w(read))));
    }
    assert!(plan(w("hub")).is_err() && plan(vec![]).is_err());
}

#[test]
fn a_command_runs_in_the_background_and_its_last_line_is_the_outcome() {
    let fleet = Told(Default::default());
    let mut app = App::new();
    start(&mut app, &fleet, w2("task ls"), None);
    assert_eq!(app.jobs, ["task ls"]);
    let done = app.rx.recv_timeout(Duration::from_secs(10)).unwrap();
    finished(&mut app, done);
    assert!(app.jobs.is_empty() && matches!(app.mode, Mode::Normal));
    assert_eq!(app.note.as_ref().unwrap().0, "task ls: task ls");
    // A dry run opens its output with the spawn behind `y`; a failure opens its output.
    start(
        &mut app,
        &fleet,
        w2("spawn o/r#5 --dry-run"),
        Some(w2("spawn o/r#5")),
    );
    let done = app.rx.recv_timeout(Duration::from_secs(10)).unwrap();
    finished(&mut app, done);
    assert!(matches!(&app.mode, Mode::Output(o, 0) if o.then == Some(w2("spawn o/r#5"))));
    app.mode = Mode::Normal;
    finished(
        &mut app,
        Done {
            args: w2("kill 30"),
            ok: false,
            out: "agent-fleet kill: REFUSED not yours\nError: killed nothing\n".into(),
            then: None,
            on: None,
            at: 0,
        },
    );
    assert!(matches!(&app.mode, Mode::Output(o, _) if o.text.contains("REFUSED")));
}

fn w2(s: &str) -> Vec<String> {
    words(s).unwrap()
}

/// One instance of `tui --all`: its state (none: its hub down with no replica), a warning
/// when it is read off a replica, and the task writes it receives.
struct Inst {
    name: &'static str,
    state: Option<State>,
    warn: Option<&'static str>,
    did: std::sync::Mutex<Vec<String>>,
    /// The attempt each task write carried.
    attempts: std::sync::Mutex<Vec<Option<String>>>,
}

impl Inst {
    fn new(name: &'static str, state: Option<State>, warn: Option<&'static str>) -> Inst {
        Inst {
            name,
            state,
            warn,
            did: Default::default(),
            attempts: Default::default(),
        }
    }
}

impl Fleet for Inst {
    async fn snapshot(&self) -> Result<(State, Option<String>)> {
        match &self.state {
            Some(s) => Ok((s.clone(), self.warn.map(str::to_string))),
            None => Err(anyhow::anyhow!("{}: connection refused", self.name)),
        }
    }
    async fn task(&self, task: &str, _: Known, attempt: Option<String>) -> Result<String> {
        self.did.lock().unwrap().push(task.to_string());
        self.attempts.lock().unwrap().push(attempt);
        Ok("e1".into())
    }
    async fn tell(&self, _: &str, _: &str) -> Result<String> {
        unreachable!()
    }
    async fn answer(&self, _: &str, _: &str, _: bool) -> Result<String> {
        unreachable!()
    }
    fn cli(&self) -> Vec<String> {
        // Prints the command line it was given: the instance flag, then the command.
        [
            "sh",
            "-c",
            "echo \"$@\"",
            "agent-fleet",
            "--instance",
            self.name,
        ]
        .map(str::to_string)
        .to_vec()
    }
    fn instance(&self) -> &str {
        self.name
    }
    fn hub(&self) -> String {
        format!("http://{}", self.name)
    }
    fn host(&self) -> String {
        "h".into()
    }
}

fn one_agent() -> State {
    let mut s = State::default();
    s.agents.insert(
        "agent:h/s/builder".into(),
        Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: AgentState::Working,
            since: Utc::now(),
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        },
    );
    s
}

#[test]
fn the_usage_tab_lists_sampled_agents_heaviest_first() {
    let mut state = one_agent();
    let base = state.agents["agent:h/s/builder"].clone();
    for (id, kb) in [("small", 1024u64), ("big", 6 * 1024 * 1024)] {
        let mut a = base.clone();
        a.usage = Some(crate::state::Usage {
            rss_kb: Some(kb),
            cpu_pct: Some(7),
            procs: Some(3),
            cwd: None,
            ts: Utc::now(),
            behind: None,
        });
        state.agents.insert(format!("agent:h/s/{id}"), a);
    }
    let order: Vec<_> = usage_agents(&state)
        .iter()
        .map(|(i, _)| i.as_str())
        .collect();
    assert_eq!(
        order,
        ["agent:h/s/big", "agent:h/s/small"],
        "builder has no sample"
    );
    let app = App {
        tab: Tab::Usage,
        state,
        ..App::new()
    };
    assert_eq!(app.rows(), 2);
    let out = screen(&app, &[Inst::new("a", Some(app.state.clone()), None)]);
    assert!(out.contains("9 Usage") && out.contains("6.0G"), "{out}");
}

fn screen<F: Fleet>(app: &App, fleets: &[F]) -> String {
    let mut term = Terminal::new(TestBackend::new(160, 30)).unwrap();
    term.draw(|f| draw(f, app, fleets, Utc::now())).unwrap();
    let w = term.backend().buffer().area.width as usize;
    let cells: Vec<&str> = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    cells.chunks(w).map(|l| l.concat() + "\n").collect()
}

#[test]
fn the_agents_tab_lists_sessions_outside_the_fleet_under_it_and_counts_them_as_none() {
    let fleets = [Told(Default::default())];
    let mut app = App::new();
    assert!(!screen(&app, &fleets).contains(crate::ui::OUTSIDE_TITLE));
    for pid in 0..40u32 {
        app.state.unmanaged.insert(
            format!("h:{pid}"),
            crate::state::Unmanaged {
                host: "h".into(),
                pid,
                program: "claude".into(),
                cwd: Some(format!("/w/x{pid}")),
                since: Utc::now() - chrono::Duration::minutes(i64::from(100 - pid)),
                started: None,
                ts: None,
            },
        );
    }
    let out = screen(&app, &fleets);
    assert!(out.contains(crate::ui::OUTSIDE_TITLE), "{out}");
    assert!(out.contains(crate::ui::OUTSIDE_NOTE), "{out}");
    assert!(
        out.contains("/w/x0") && out.contains("more: agent-fleet ps"),
        "{out}"
    );
    assert!(out.contains("0 agents, 0 working"), "{out}");
    assert_eq!(app.rows(), 0, "no row of theirs can be selected");
    app.tab = Tab::Tasks;
    assert!(!screen(&app, &fleets).contains(crate::ui::OUTSIDE_TITLE));
}

#[tokio::test]
async fn all_instances_each_show_their_own_state_and_a_down_hub_breaks_none() {
    let fleets = [
        Inst::new("alpha", Some(one_agent()), None),
        Inst::new("beta", None, None),
        Inst::new(
            "gamma",
            Some(fleet_state()),
            Some("hub unreachable; local replica"),
        ),
    ];
    let mut app = App::new();
    refresh(&mut app, &fleets).await;
    // The one on screen is live; every instance has its line, the down one says so.
    assert!(app.state.agents.contains_key("agent:h/s/builder") && app.warn.is_none());
    let text: Vec<(&str, &str)> = (app.instances.iter())
        .map(|s| (s.name.as_str(), s.text.as_str()))
        .collect();
    assert_eq!(text[0], ("alpha", "1 agents, 1 working, 0 findings"));
    assert_eq!(text[1], ("beta", "no state"));
    assert!(text[2].1.starts_with("replica: "), "{text:?}");
    let shown = screen(&app, &fleets);
    assert!(
        shown.contains("agent-fleet alpha · http://alpha"),
        "{shown}"
    );
    assert!(shown.contains(" beta  no state"), "{shown}");
    assert!(shown.contains("[ ] Instance"), "{shown}");

    // To the down one: its error, and none of alpha's rows under its name.
    assert!(press(&mut app, &fleets, KeyCode::Char(']')).await);
    refresh(&mut app, &fleets).await;
    assert_eq!(app.on, 1);
    assert!(app.state.agents.is_empty());
    assert_eq!(app.warn.as_deref(), Some("beta: connection refused"));
    let shown = screen(&app, &fleets);
    assert!(
        shown.contains("agent-fleet beta") && !shown.contains("builder"),
        "{shown}"
    );
    assert!(shown.contains("beta: connection refused"), "{shown}");

    // On to the replica one, and `[` back; alpha is still live meanwhile.
    press(&mut app, &fleets, KeyCode::Char(']')).await;
    refresh(&mut app, &fleets).await;
    assert_eq!(app.warn.as_deref(), Some("hub unreachable; local replica"));
    assert!(app.state.tasks.contains_key("task:p/1"));
    assert!(!app.found.is_empty());
    // Back to the down one: none of gamma's rows or findings (and so none of its pids to kill).
    press(&mut app, &fleets, KeyCode::Char('[')).await;
    refresh(&mut app, &fleets).await;
    assert!(app.found.is_empty() && app.state.tasks.is_empty());
    press(&mut app, &fleets, KeyCode::Char('[')).await;
    refresh(&mut app, &fleets).await;
    assert_eq!(app.on, 0);
    assert!(app.state.agents.contains_key("agent:h/s/builder"));

    // One instance: no strip, and `[`/`]` do nothing, as before `--all`.
    let one = [Inst::new("alpha", Some(one_agent()), None)];
    let mut app = App::new();
    refresh(&mut app, &one).await;
    press(&mut app, &one, KeyCode::Char(']')).await;
    assert_eq!(app.on, 0);
    let shown = screen(&app, &one);
    assert!(
        !shown.contains("[ ]") && !shown.contains("no state"),
        "{shown}"
    );
}

#[tokio::test]
async fn a_confirmed_task_action_carries_the_attempt_the_screen_showed() {
    use crate::event::{Actor, ActorKind, Envelope, TaskAssigned, TaskCreated};
    let ev = |body, re: Option<&str>| {
        let by = Actor {
            kind: ActorKind::Agent,
            id: match re {
                Some(_) => "agent:h/s/x",
                None => "agent:h/s/lead",
            }
            .into(),
        };
        let e = Envelope::new(by, "p", body).task("task:p/0");
        match re {
            Some(re) => e.re(re),
            None => e,
        }
        .into_event()
    };
    let claim = |agent: &str| {
        Known::TaskAssigned(TaskAssigned {
            agent: agent.into(),
            lead: None,
            expect: None,
        })
    };
    let created = ev(
        Known::TaskCreated(TaskCreated {
            title: "t".into(),
            url: None,
        }),
        None,
    );
    let first = ev(claim("agent:h/s/x"), None);
    let seen = State::fold(&[created.clone(), first.clone()]);
    let a1 = seen.tasks["task:p/0"].attempt().unwrap().to_string();
    let fleets = [Inst::new("alpha", Some(seen.clone()), None)];
    let mut app = App::new();
    refresh(&mut app, &fleets).await;
    app.tab = Tab::Tasks;
    press(&mut app, &fleets, KeyCode::Char('x')).await;

    // X releases and Y claims while the operator reads the prompt; the screen refreshes.
    // (Here only X's release names an attempt, so `re` picks X as the actor.)
    let released = ev(
        Known::TaskUnassigned(TaskUnassigned { reason: None }),
        Some(&a1),
    );
    let second = ev(claim("agent:h/s/y"), None);
    app.state = State::fold(&[created, first, released, second]);
    assert_ne!(app.state.tasks["task:p/0"].attempt(), Some(a1.as_str()));
    press(&mut app, &fleets, KeyCode::Char('y')).await;

    assert_eq!(*fleets[0].attempts.lock().unwrap(), [Some(a1)]);
}

#[tokio::test]
async fn an_action_goes_to_the_instance_on_screen() {
    let fleets = [
        Inst::new("alpha", Some(fleet_state()), None),
        Inst::new("beta", Some(fleet_state()), None),
    ];
    let mut app = App::new();
    refresh(&mut app, &fleets).await;
    press(&mut app, &fleets, KeyCode::Char(']')).await;
    refresh(&mut app, &fleets).await;

    // A key action: `d` on the first task, `y`. The prompt names the instance.
    app.tab = Tab::Tasks;
    press(&mut app, &fleets, KeyCode::Char('d')).await;
    assert!(screen(&app, &fleets).contains("beta: mark done task:p/0?"));
    press(&mut app, &fleets, KeyCode::Char('y')).await;
    assert!(fleets[0].did.lock().unwrap().is_empty());
    assert_eq!(*fleets[1].did.lock().unwrap(), ["task:p/0"]);
    assert!(
        app.note
            .as_ref()
            .unwrap()
            .0
            .starts_with("beta: mark done: ")
    );

    // A typed command runs the CLI with beta's own flags.
    press(&mut app, &fleets, KeyCode::Char(':')).await;
    for c in "task done 1".chars() {
        press(&mut app, &fleets, KeyCode::Char(c)).await;
    }
    press(&mut app, &fleets, KeyCode::Enter).await;
    assert!(screen(&app, &fleets).contains("beta: run agent-fleet task done 1?"));
    press(&mut app, &fleets, KeyCode::Char('y')).await;
    assert_eq!(app.jobs, ["beta: task done 1"]);
    let done = app.rx.recv_timeout(Duration::from_secs(10)).unwrap();
    finished(&mut app, done);
    assert!(app.jobs.is_empty());
    let title = &app.last.as_ref().unwrap().title;
    assert_eq!(title, "agent-fleet --instance beta task done 1");
    assert_eq!(
        app.note.as_ref().unwrap().0,
        "beta: task done: --instance beta task done 1"
    );

    // A spawn's dry run on beta that ends after a switch to alpha: its spawn is not behind `y`
    // there, neither when it ends nor through `o`.
    press(&mut app, &fleets, KeyCode::Char(':')).await;
    for c in "spawn o/r#5".chars() {
        press(&mut app, &fleets, KeyCode::Char(c)).await;
    }
    press(&mut app, &fleets, KeyCode::Enter).await;
    assert_eq!(app.jobs, ["beta: spawn o/r#5 --dry-run"]);
    press(&mut app, &fleets, KeyCode::Char('[')).await;
    let done = app.rx.recv_timeout(Duration::from_secs(10)).unwrap();
    finished(&mut app, done);
    assert!(app.last.as_ref().unwrap().then.is_none());
    press(&mut app, &fleets, KeyCode::Char('o')).await;
    press(&mut app, &fleets, KeyCode::Char('y')).await;
    assert!(app.jobs.is_empty());
    // One that ran before the switch loses its spawn on the switch.
    app.last = Some(Output {
        title: String::new(),
        text: String::new(),
        then: Some(w2("spawn o/r#5")),
    });
    press(&mut app, &fleets, KeyCode::Char(']')).await;
    assert!(app.last.as_ref().unwrap().then.is_none());
}

#[tokio::test]
async fn no_instance_removes_a_worktree_another_instances_agent_works_in() {
    let wt: crate::state::Worktree = serde_json::from_value(serde_json::json!({
        "state": {
            "host": "h", "path": "/w/x", "repo": "/w/repo", "head": "abc",
            "unpushed": 0, "dirty": 0, "files": [], "last_commit": Utc::now(),
        },
        "since": Utc::now(),
    }))
    .unwrap();
    let mut alpha = State::default();
    alpha
        .worktrees
        .insert(worktree_key("h", "/w/x"), wt.clone());
    let mut beta = one_agent();
    beta.worktrees.insert(worktree_key("h", "/w/x"), wt);
    beta.agents.values_mut().for_each(|a| {
        a.usage = Some(crate::state::Usage {
            rss_kb: None,
            cpu_pct: None,
            procs: None,
            cwd: Some("/w/x/src".into()),
            ts: Utc::now(),
            behind: None,
        })
    });
    let fleets = [
        Inst::new("alpha", Some(alpha), None),
        Inst::new("beta", Some(beta), None),
    ];
    let mut app = App {
        tab: Tab::Worktrees,
        ..App::new()
    };
    refresh(&mut app, &fleets).await;
    press(&mut app, &fleets, KeyCode::Char('x')).await;
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(app.note.as_ref().unwrap().0, "an agent works there");
}

#[tokio::test]
async fn the_strip_wraps_so_every_instance_is_named() {
    let names = [
        "instance-one",
        "instance-two",
        "instance-three",
        "instance-four",
        "five",
    ];
    let fleets = names.map(|n| Inst::new(n, Some(one_agent()), None));
    let mut app = App::new();
    refresh(&mut app, &fleets).await;
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| draw(f, &app, &fleets, Utc::now())).unwrap();
    let shown: String = (term.backend().buffer().content().iter())
        .map(|c| c.symbol())
        .collect();
    for n in names {
        assert!(shown.contains(&format!(" {n}  1 agents")), "{n}: {shown}");
    }
    assert!(strip(&app, 120).len() > 1);
}

#[test]
fn the_asks_tab_shows_the_inbox_and_a_finding_its_processes() {
    let mut app = App {
        tab: Tab::Asks,
        state: fleet_state(),
        ..App::new()
    };
    app.found = findings(&app.state, Utc::now());
    let mut term = Terminal::new(TestBackend::new(140, 30)).unwrap();
    let screen = |term: &Terminal<TestBackend>| -> String {
        term.backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    };
    term.draw(|f| draw(f, &app, std::slice::from_ref(&Stub), Utc::now()))
        .unwrap();
    for want in [
        "6 Asks",
        "open",
        "ship it?",
        // #1239: the recommended option is marked on it, not repeated below.
        "1. yes  ← recommended",
        "A Approve",
    ] {
        assert!(screen(&term).contains(want), "missing {want:?}");
    }
    app.tab = Tab::Findings;
    let hung = app.found.iter().position(|f| f.subject == "h:30").unwrap();
    app.tables[Tab::Findings as usize].select(Some(hung));
    term.draw(|f| draw(f, &app, std::slice::from_ref(&Stub), Utc::now()))
        .unwrap();
    assert!(screen(&term).contains("proc 31: hung: no output"));
}
