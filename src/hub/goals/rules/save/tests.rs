use std::cell::{Cell, RefCell};

use super::super::{Forge, read_waiting};
use super::*;
use crate::event::{AgentRole, AgentState, AgentUp};
use crate::hub::Hub;
use crate::store::Store;

const SLUG: &str = "o/shop";

fn git(dir: &Path, args: &[&str]) -> String {
    let mut git = Command::new("git");
    git.current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
    let out = git.args(args).output().unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// A bare origin with `theirs` as its fleet.toml, the hub's checkout of it, and the machine's
/// settings.
struct Fleet {
    dir: tempfile::TempDir,
}

impl Fleet {
    fn new(theirs: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (origin, seed) = (dir.path().join("origin"), dir.path().join("seed"));
        std::fs::create_dir_all(seed.join(".agent-fleet")).unwrap();
        git(
            dir.path(),
            &["init", "-q", "--bare", "-b", "main", "origin"],
        );
        git(&seed, &["init", "-q", "-b", "main"]);
        match theirs {
            Some(said) => std::fs::write(seed.join(FILE), said).unwrap(),
            None => std::fs::write(seed.join("readme"), "shop").unwrap(),
        }
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "-q", "-m", "rules"]);
        git(&seed, &["push", "-q", origin.to_str().unwrap(), "main"]);
        git(dir.path(), &["clone", "-q", "origin", "co"]);
        let co = dir.path().join("co");
        git(&co, &["config", "user.name", "t"]);
        git(&co, &["config", "user.email", "t@example.com"]);
        std::fs::write(
            dir.path().join("fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\nprefix = \"p-\"\n\
             [[rules]]\nprofile = [\"p\"]\n",
        )
        .unwrap();
        crate::fleet_config::load_in(&dir.path().join("co"), Some(dir.path())).unwrap();
        Fleet { dir }
    }

    fn checkout(&self) -> PathBuf {
        self.dir.path().join("co")
    }

    fn origin(&self, args: &[&str]) -> String {
        git(&self.dir.path().join("origin"), args)
    }

    fn press(&self, server: &Fake, mode: &str, unopened: &mut Unopened) -> Result<(Pull, String)> {
        let d = Deadline(Instant::now() + LIMIT);
        let (m, co) = (self.dir.path(), self.checkout());
        let change = Change::Mode(mode);
        pull_request(&d, server, m, &co, SLUG, change, "9.9.9", unopened)
    }
}

#[derive(Default)]
struct Fake {
    pulls: RefCell<Vec<(String, Pull)>>,
    down: Cell<bool>,
    bodies: RefCell<Vec<String>>,
}

impl Server for Fake {
    fn pulls(&self, branch: &str, _: Duration) -> Result<Vec<Pull>> {
        let all = self.pulls.borrow();
        let of = all.iter().filter(|(b, _)| b == branch);
        Ok(of.map(|(_, p)| p.clone()).collect())
    }

    fn lists_closed(&self) -> bool {
        true
    }

    fn open(
        &self,
        branch: &str,
        head: &str,
        base: &str,
        (_, body): (&str, &str),
        _: Duration,
    ) -> Result<Pull> {
        if self.down.get() {
            bail!("the server is down");
        }
        assert_eq!(base, "main");
        assert!(body.starts_with("Everybody who runs agent-fleet"), "{body}");
        self.bodies.borrow_mut().push(body.to_string());
        let number = self.pulls.borrow().len() as u64 + 7;
        let pull = Pull {
            number,
            url: format!("https://example.com/o/shop/pull/{number}"),
            head: Some(head.to_string()),
            open: true,
        };
        let mut all = self.pulls.borrow_mut();
        all.push((branch.to_string(), pull.clone()));
        Ok(pull)
    }
}

const THEIRS: &str = "# ours\n[merge]\nmode = \"ask\" # careful\ngate = \"make\"\n\n[idle]\n";

#[test]
fn a_press_pushes_one_line_and_a_second_one_names_the_same_pull_request() {
    let f = Fleet::new(Some(THEIRS));
    let (server, mut unopened) = (Fake::default(), Unopened::new());
    let was = git(&f.checkout(), &["status", "--porcelain", "--branch"]);
    let (pull, head) = f.press(&server, "visible", &mut unopened).unwrap();
    assert_eq!(f.origin(&["rev-parse", BRANCH]).trim(), head);
    assert_eq!(
        f.origin(&["show", &format!("{BRANCH}:{FILE}")]),
        THEIRS.replace("\"ask\"", "\"visible\"")
    );
    assert_eq!(
        git(&f.checkout(), &["status", "--porcelain", "--branch"]),
        was
    );
    let again = f.press(&server, "visible", &mut unopened).unwrap();
    assert_eq!(again, (pull.clone(), head));
    let other = f.press(&server, "never", &mut unopened).unwrap_err();
    let other = other.to_string();
    assert!(other.contains(&pull.url), "{other}");
    assert!(
        other.ends_with("close it there, then press Save again"),
        "{other}"
    );
    assert_eq!(server.pulls.borrow().len(), 1);
    // Every version that reads the mode follows it.
    let body = server.bodies.borrow()[0].clone();
    assert!(!body.contains("does not follow"), "{body}");
}

#[test]
fn a_change_of_the_files_mode_is_more_than_the_one_line() {
    let f = Fleet::new(Some(THEIRS));
    let (server, mut unopened) = (Fake::default(), Unopened::new());
    let (_, head) = f.press(&server, "visible", &mut unopened).unwrap();
    let co = f.checkout();
    let d = Deadline(Instant::now() + LIMIT);
    let base = base(&d, &co).unwrap();
    let change = Change::Mode("visible");
    assert!(is_the_change(&d, &co, &base, &head, change).unwrap());
    git(&co, &["checkout", "-q", "-b", "run", &head]);
    git(&co, &["update-index", "--chmod=+x", FILE]);
    git(&co, &["commit", "-q", "-m", "run"]);
    let run = git(&co, &["rev-parse", "HEAD"]);
    assert!(!is_the_change(&d, &co, &base, run.trim(), change).unwrap());
}

#[test]
fn a_branch_left_without_a_pull_request_is_taken_up_and_a_closed_ones_is_not() {
    let f = Fleet::new(Some(THEIRS));
    let (server, mut unopened) = (Fake::default(), Unopened::new());
    server.down.set(true);
    let e = f.press(&server, "leads", &mut unopened).unwrap_err();
    assert!(format!("{e:#}").contains("is pushed"), "{e:#}");
    server.down.set(false);
    let (first, head) = f.press(&server, "leads", &mut unopened).unwrap();
    assert_eq!(f.origin(&["rev-parse", BRANCH]).trim(), head);
    server.pulls.borrow_mut()[0].1.open = false;
    let (second, _) = f.press(&server, "leads", &mut unopened).unwrap();
    assert_ne!(second.number, first.number);
    f.origin(&["rev-parse", &format!("{BRANCH}-2")]);
}

#[test]
fn the_repositorys_hook_runs_at_the_push_and_its_words_are_the_reason() {
    let f = Fleet::new(Some(THEIRS));
    let hook = f.checkout().join(".git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    crate::write_script(
        &hook,
        "#!/bin/sh\necho 'no pushes on a friday' >&2\nexit 1\n",
    );
    let e = f.press(&Fake::default(), "never", &mut Unopened::new());
    let e = e.unwrap_err();
    assert!(e.to_string().contains("no pushes on a friday"), "{e}");
    assert_eq!(f.origin(&["branch", "--list", BRANCH]), "");
}

#[test]
fn a_file_is_made_only_where_the_agents_start_as_before() {
    for (theirs, after) in [
        (None, "[merge]\nmode = \"never\"\n"),
        (
            Some("ready = \"make\"\n"),
            "ready = \"make\"\n[merge]\nmode = \"never\"\n",
        ),
    ] {
        let f = Fleet::new(theirs);
        f.press(&Fake::default(), "never", &mut Unopened::new())
            .unwrap();
        assert_eq!(f.origin(&["show", &format!("{BRANCH}:{FILE}")]), after);
    }
    // Where that cannot be told, nothing is pushed.
    let f = Fleet::new(None);
    std::fs::write(f.dir.path().join("fleet.toml"), "[repos]\n").unwrap();
    let e = f.press(&Fake::default(), "never", &mut Unopened::new());
    assert_eq!(
        format!("{:#}", e.unwrap_err()),
        "Not saved: o/shop has no settings file of its own (.agent-fleet/fleet.toml), and this one \
         line would become all of it. Add the whole file first, with its brief and profiles, then \
         press Save again."
    );
    assert_eq!(f.origin(&["branch", "--list", BRANCH]), "");
    // With a file there, the reason stays as it was.
    let f = Fleet::new(Some("ready = \"make\"\n"));
    std::fs::write(f.dir.path().join("fleet.toml"), "[repos]\n").unwrap();
    let e = f.press(&Fake::default(), "never", &mut Unopened::new());
    assert!(format!("{:#}", e.unwrap_err()).contains("which brief, profiles or rules"));
    assert_eq!(f.origin(&["branch", "--list", BRANCH]), "");
}

#[test]
fn the_mode_line_is_the_one_thing_that_changes() {
    for (before, after) in [
        ("", "[merge]\nmode = \"never\"\n"),
        ("base = \"x\"", "base = \"x\"\n[merge]\nmode = \"never\"\n"),
        (
            "[merge]\r\ngate = \"g\"\r\n",
            "[merge]\r\nmode = \"never\"\r\ngate = \"g\"\r\n",
        ),
        (
            "[merge]\n  mode = 'ask'  # why\n[x]\n",
            "[merge]\n  mode = \"never\"  # why\n[x]\n",
        ),
    ] {
        let got = with_key(before, "merge", "mode", "never").unwrap();
        assert_eq!(got, after);
        assert!(only_the_key(before, &got, "merge", "mode"), "{before:?}");
    }
    assert!(with_key("merge = { gate = \"g\" }", "merge", "mode", "never").is_err());
    let (a, b) = ("[merge]\ngate = \"a\"\n", "[merge]\ngate = \"b\"\n");
    assert!(!only_the_key(a, b, "merge", "mode"));
}

#[test]
fn the_press_is_recorded_once_as_the_persons_yes_at_the_head() {
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    let head = "a".repeat(40);
    let pull = Pull {
        number: 7,
        url: "https://example.com/o/shop/pull/7".into(),
        head: Some(head.clone()),
        open: true,
    };
    assert!(
        record(
            &mut h,
            "shop",
            SLUG,
            Change::Mode("never"),
            &pull,
            &head,
            false,
            "p1"
        )
        .unwrap()
    );
    assert!(
        !record(
            &mut h,
            "shop",
            SLUG,
            Change::Mode("never"),
            &pull,
            &head,
            false,
            "p2"
        )
        .unwrap()
    );
    let asks: Vec<_> = h.state.asks.values().collect();
    let [AskState::Answered(a)] = asks.as_slice() else {
        panic!("{asks:?}");
    };
    assert!(a.approve && a.by.is_none());
    assert_eq!(a.ask.rule.as_deref(), Some(RULE));
    assert!(a.approves.as_deref().unwrap().contains(&head));
    assert!(
        h.state
            .refers_to_pr(a.ask.reference.as_deref().unwrap(), SLUG, 7)
    );
    let tells: Vec<_> = h.state.mail.values().collect();
    assert_eq!(tells.len(), 1);
    assert_eq!(tells[0].msg.to, COORDINATOR);
}

#[test]
fn a_computer_on_another_build_or_none_is_named() {
    let host = |name: &str, repo: &str, commit: Option<&str>| {
        let commit = commit.map(String::from);
        (name.to_string(), vec![repo.to_string()], commit)
    };
    let hosts = [
        host("same", "O/Shop", Some("c1")),
        host("old", SLUG, Some("c0")),
        host("mute", SLUG, None),
        host("elsewhere", "o/other", None),
    ];
    assert_eq!(older(&hosts, SLUG, Some("c1")), ["old", "mute"]);
}

#[test]
fn a_stricter_mode_is_written_here_at_the_press_and_a_looser_one_is_not() {
    for (mode, written) in [("never", true), ("leads", false), ("ask", false)] {
        let f = Fleet::new(Some(THEIRS));
        let seen = Seen {
            machine: f.dir.path().to_path_buf(),
            local: Default::default(),
            hosts: Vec::new(),
            unopened: Unopened::new(),
        };
        stricter_here(&seen, SLUG, &f.checkout(), mode).unwrap();
        let said = std::fs::read_to_string(f.dir.path().join("fleet.toml")).unwrap();
        let section = format!("[merge.repos.\"o/shop\"]\nmode = \"{mode}\"");
        assert_eq!(said.contains(&section), written, "{mode}: {said}");
    }
}

#[test]
fn a_forks_pull_request_of_the_same_branch_name_is_not_ours() {
    let dir = tempfile::tempdir().unwrap();
    let gh = dir.path().join("gh");
    let listed = r#"[{"number":9,"url":"u9","headRefOid":"b","state":"OPEN","isCrossRepository":true},
        {"number":7,"url":"u7","headRefOid":"a","state":"CLOSED","isCrossRepository":false}]"#;
    crate::write_script(&gh, &format!("#!/bin/sh\ncat <<'END'\n{listed}\nEND\n"));
    let server = GitHub {
        gh: gh.to_str().unwrap().to_string(),
        slug: SLUG.to_string(),
    };
    let found = server.pulls(BRANCH, Duration::from_secs(30)).unwrap();
    let numbers: Vec<_> = found.iter().map(|p| (p.number, p.open)).collect();
    assert_eq!(numbers, [(7, false)]);
}

#[test]
fn the_newest_press_on_the_rules_page_is_what_the_log_says() {
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    let head = "a".repeat(40);
    let pull = Pull {
        number: 7,
        url: "https://example.com/o/shop/pull/7".into(),
        head: Some(head.clone()),
        open: true,
    };
    let yes = |h: &Hub, slug: &str, mode: &str| {
        let types = ["ask.raised", "ask.answered"];
        let asks = h.store.of_types(&types, 0, "", usize::MAX).unwrap();
        let asks: Vec<_> = asks.into_iter().map(|(_, e)| e).collect();
        last_is_yes(&asks, slug, mode)
    };
    assert!(!yes(&h, SLUG, "leads"));
    assert!(
        record(
            &mut h,
            "shop",
            SLUG,
            Change::Mode("leads"),
            &pull,
            &head,
            false,
            "p1"
        )
        .unwrap()
    );
    assert!(yes(&h, SLUG, "leads"));
    assert!(!yes(&h, SLUG, "visible") && !yes(&h, "o/other", "leads"));
    keep(&mut h, "shop", SLUG, "ask").unwrap();
    assert!(!yes(&h, SLUG, "leads") && !yes(&h, SLUG, "ask"));
    let next = "b".repeat(40);
    assert!(
        record(
            &mut h,
            "shop",
            SLUG,
            Change::Mode("visible"),
            &pull,
            &next,
            false,
            "p2"
        )
        .unwrap()
    );
    assert!(yes(&h, SLUG, "visible") && !yes(&h, SLUG, "leads"));
}

fn row(key: &str) -> &'static Row {
    let rows = crate::decide::rows();
    rows.iter().find(|r| r.key == Some(key)).unwrap()
}

#[test]
fn a_rows_save_pushes_its_one_key_and_the_press_is_its_yes() {
    let theirs = "# ours\n[decide]\ncode = \"you\" # careful\n";
    let f = Fleet::new(Some(&format!(
        "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n\
                                      [[rules]]\nprofile = \"p\"\n{theirs}"
    )));
    let (server, mut unopened) = (Fake::default(), Unopened::new());
    let sees = row("user_sees");
    let change = Change::Decide(sees, Who::GoalLead);
    let press = |change, unopened: &mut Unopened| {
        let d = Deadline(Instant::now() + LIMIT);
        let (m, co) = (f.dir.path(), f.checkout());
        pull_request(&d, &server, m, &co, SLUG, change, "9.9.9", unopened)
    };
    let (pull, head) = press(change, &mut unopened).unwrap();
    let branch = "agent-fleet/decide-user_sees";
    assert_eq!(f.origin(&["rev-parse", branch]).trim(), head);
    let not_followed = "A version that is not newer than 0.1.17 reads the line and does not \
                        follow it";
    let body = server.bodies.borrow()[0].clone();
    assert!(body.contains(not_followed), "{body}");
    let was = f.origin(&["show", &format!("main:{FILE}")]);
    assert_eq!(
        f.origin(&["show", &format!("{branch}:{FILE}")]),
        was.replace("[decide]\n", "[decide]\nuser_sees = \"lead\"\n")
    );
    // The word the file has already is no pull request.
    let kept = press(Change::Decide(row("code"), Who::Person), &mut unopened);
    assert!(kept.unwrap_err().to_string().contains("says that already"));

    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    assert!(record(&mut h, "shop", SLUG, change, &pull, &head, false, "p1").unwrap());
    let types = ["ask.raised", "ask.answered"];
    let log = h.store.of_types(&types, 0, "", usize::MAX).unwrap();
    let log: Vec<_> = log.into_iter().map(|(_, e)| e).collect();
    assert!(crate::decide::saved_lead(&log, SLUG, sees));
    assert!(!crate::decide::saved_lead(&log, SLUG, row("deploy")));
    // It is no press on the merge mode.
    assert!(!last_is_yes(&log, SLUG, "leads"));
}

#[test]
fn a_save_is_of_the_mode_or_of_one_row_and_never_over_your_own_you() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("fleet.toml"),
        "[decide]\ndeploy = \"you\"\n",
    )
    .unwrap();
    let said = |mode: Option<&str>, key: Option<&str>, who: Option<&str>| {
        let saved = Saved {
            project: "shop".into(),
            mode: mode.map(String::from),
            key: key.map(String::from),
            who: who.map(String::from),
            unkeep: false,
        };
        change_of(&saved, dir.path())
            .map(|c| format!("{} {} {}", c.table(), c.key(), c.value()))
            .map_err(|e| e.to_string())
    };
    assert_eq!(said(Some("ask"), None, None).unwrap(), "merge mode ask");
    let ok = |key, who| said(None, Some(key), Some(who)).unwrap();
    assert_eq!(ok("user_sees", "lead"), "decide user_sees lead");
    assert_eq!(ok("deploy", "you"), "decide deploy you");
    for (got, why) in [
        (
            said(None, Some("deploy"), Some("lead")),
            "keep this one yours",
        ),
        (said(None, Some("money"), Some("lead")), "no row"),
        (said(None, Some("code"), Some("Goal lead")), "neither"),
        (said(Some("ask"), Some("code"), Some("you")), "one Save"),
        (said(None, Some("code"), None), "one Save"),
    ] {
        let got = got.unwrap_err();
        assert!(got.contains(why), "{got}");
    }
}

#[test]
fn a_press_from_a_checkout_below_the_root_keeps_the_roots_file() {
    let f = Fleet::new(Some(THEIRS));
    let below = f.checkout().join("sub");
    std::fs::create_dir_all(&below).unwrap();
    let d = Deadline(Instant::now() + LIMIT);
    let (server, mut unopened) = (Fake::default(), Unopened::new());
    let change = Change::Mode("never");
    pull_request(
        &d,
        &server,
        f.dir.path(),
        &below,
        SLUG,
        change,
        "9.9.9",
        &mut unopened,
    )
    .unwrap();
    assert_eq!(
        f.origin(&["show", &format!("{BRANCH}:{FILE}")]),
        THEIRS.replace("\"ask\"", "\"never\"")
    );
}

#[test]
fn a_row_taken_back_is_told_to_every_standing_lead_of_the_repository() {
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let toml = "[repos]\n\"o/shop\" = \"/w/shop\"\n\"o/other\" = \"/w/other\"\n";
    std::fs::write(dir.path().join("fleet.toml"), toml).unwrap();
    h.machine_dir = Some(dir.path().into());
    for (name, level, tree) in [
        ("root", Level::RootCoordinator, "/elsewhere"),
        ("lead", Level::DomainLead, "/w/shop/a"),
        ("worker", Level::Implementer, "/w/shop/b"),
        ("theirs", Level::DomainLead, "/w/other/c"),
    ] {
        let agent = format!("agent:h/s/{name}");
        let up = Known::AgentUp(AgentUp {
            agent: agent.clone(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        let role = Known::AgentRole(AgentRole {
            agent: agent.clone(),
            level: Some(level),
            lead: None,
            domain: None,
        });
        for body in [up, role] {
            let host = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let e = Envelope::new(host, "shop", body);
            h.append_all(vec![checked(e).unwrap()]).unwrap();
        }
        h.state.first_cwd.insert(agent, tree.into());
    }
    let pull = Pull {
        number: 7,
        url: "https://example.com/o/shop/pull/7".into(),
        head: None,
        open: true,
    };
    let change = Change::Decide(row("code"), Who::Person);
    assert!(
        record(
            &mut h,
            "shop",
            SLUG,
            change,
            &pull,
            &"a".repeat(40),
            false,
            "p1"
        )
        .unwrap()
    );
    let mut heard: Vec<_> = (h.state.mail.values()).map(|m| m.msg.to.clone()).collect();
    heard.sort();
    // No project lead: the coordinator's tell is the press's own.
    assert_eq!(heard, ["agent:h/s/lead", COORDINATOR]);
    // The press tells both the way that is open until the merge.
    let open = "until https://example.com/o/shop/pull/7 is merged, with --rule \"my lead cannot \
                decide this\"";
    for mail in h.state.mail.values() {
        let text = &mail.msg.text;
        assert!(
            text.contains(open) && text.contains("to be decided by \"You\""),
            "{text}"
        );
    }
    // A deploy goes under a name no chat may close.
    let pull = Pull {
        number: 8,
        url: "https://example.com/o/shop/pull/8".into(),
        ..pull
    };
    let change = Change::Decide(row("deploy"), Who::Person);
    let head = "b".repeat(40);
    assert!(record(&mut h, "shop", SLUG, change, &pull, &head, false, "p2").unwrap());
    let open = "until https://example.com/o/shop/pull/8 is merged, with --rule \"other\"";
    let told = (h.state.mail.values()).filter(|m| m.msg.text.contains(open));
    assert_eq!(told.count(), 2);
}

#[test]
fn a_yes_to_what_the_file_says_already_needs_no_pull_request() {
    let theirs = "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n\
                  [decide]\nuser_sees = \"lead\"\ncode = \"lead\"\n";
    let f = Fleet::new(Some(theirs));
    let d = Deadline(Instant::now() + LIMIT);
    let co = f.checkout();
    let lead = |key| Change::Decide(row(key), Who::GoalLead);
    // Another key, a row that is a lead's anyway and "You" are no such yes.
    for change in [
        lead("deploy"),
        lead("code"),
        Change::Decide(row("user_sees"), Who::Person),
        Change::Mode("leads"),
    ] {
        assert_eq!(
            said_already(&d, &co, change, false).unwrap(),
            None,
            "{change:?}"
        );
    }
    let (branch, commit) = said_already(&d, &co, lead("user_sees"), false)
        .unwrap()
        .unwrap();
    assert_eq!(branch, "main");
    assert_eq!(f.origin(&["rev-parse", "main"]).trim(), commit);

    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    let who = |h: &Hub| {
        let types = ["ask.raised", "ask.answered"];
        let log = h.store.of_types(&types, 0, "", usize::MAX).unwrap();
        let log: Vec<_> = log.into_iter().map(|(_, e)| e).collect();
        let said = crate::decide::said(Some(f.dir.path()), Some(&co), true);
        let answers = crate::decide::answers(&said, &|r| crate::decide::saved_lead(&log, SLUG, r));
        answers.leads_row("product choice").is_some()
    };
    assert!(!who(&h));
    let at = (branch.as_str(), commit.as_str());
    record_said(&mut h, "shop", SLUG, lead("user_sees"), at, false, "p1").unwrap();
    assert!(who(&h));
    let asks: Vec<_> = h.state.asks.values().collect();
    let [AskState::Answered(a)] = asks.as_slice() else {
        panic!("{asks:?}");
    };
    assert!(a.approve && a.ask.reference.is_none());
    assert!(a.ask.question.contains(&commit), "{}", a.ask.question);
    assert_eq!(f.origin(&["branch", "--list", "agent-fleet/*"]), "");
}

#[test]
fn only_the_line_that_keeps_the_row_leaves_your_file() {
    let src = "# mine\r\n[decide]\r\nuser_sees = \"you\" # why\r\ndeploy = \"you\"\r\n\r\n[merge]\r\nmode = \"ask\"";
    assert_eq!(
        without_key(src, "user_sees").unwrap(),
        "# mine\r\n[decide]\r\ndeploy = \"you\"\r\n\r\n[merge]\r\nmode = \"ask\""
    );
    // A line that cannot be taken out alone is left, and said.
    for src in [
        "decide = { deploy = \"you\", code = \"you\" }\n",
        "decide.deploy = \"you\"\n",
    ] {
        let why = without_key(src, "deploy").unwrap_err().to_string();
        assert!(why.contains("remove it by hand"), "{why}");
    }
}

/// What holds once the line is gone: the person's yes is still what hands their rows over.
#[test]
fn with_your_line_gone_your_rows_stay_yours_until_your_yes_and_the_leads_go_to_the_lead() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fleet.toml");
    let yours =
        "[decide]\nuser_sees = \"you\"\ndeploy = \"you\"\ntest_server = \"you\"\ncode = \"you\"\n";
    std::fs::write(&file, yours).unwrap();
    for key in ["user_sees", "deploy", "test_server", "code"] {
        take_line(dir.path(), key).unwrap();
    }
    // A repository that says "lead" with no recorded yes, and one that says nothing.
    let lead = Fleet::new(Some("[decide]\nuser_sees = \"lead\"\ndeploy = \"lead\"\n"));
    let silent = Fleet::new(None);
    for co in [lead.checkout(), silent.checkout()] {
        let said = crate::decide::said(Some(dir.path()), Some(&co), true);
        for (row, who, _) in crate::decide::answers(&said, &|_| false).rows() {
            match row.key {
                Some("user_sees" | "deploy") => assert_eq!(who, Who::Person, "{}", row.decision),
                Some(_) => assert_eq!(who, Who::GoalLead, "{}", row.decision),
                None => {}
            }
        }
    }
}

#[test]
fn with_the_tick_a_row_your_settings_keep_can_be_saved_and_an_unread_file_is_not_quoted() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fleet.toml");
    let change = |unkeep| {
        let saved = Saved {
            project: "shop".into(),
            mode: None,
            key: Some("deploy".into()),
            who: Some("lead".into()),
            unkeep,
        };
        change_of(&saved, dir.path())
            .map(|c| c.value().to_string())
            .map_err(|e| e.to_string())
    };
    std::fs::write(&file, "[decide]\ndeploy = \"you\"\n").unwrap();
    assert!(change(false).unwrap_err().contains("keep this one yours"));
    assert_eq!(change(true).unwrap(), "lead");
    std::fs::write(&file, "[a]\ntoken = \"sk-secret\n").unwrap();
    let why = change(true).unwrap_err();
    assert!(why.starts_with("fleet.toml cannot be read: "), "{why}");
    assert!(why.contains("line 2, column"), "{why}");
    assert!(
        !why.contains("sk-secret") && !why.contains("token"),
        "{why}"
    );
}

/// The log as the Rules screen reads it.
fn presses(h: &Hub) -> Vec<Event> {
    let types = ["ask.raised", "ask.answered"];
    let log = h.store.of_types(&types, 0, "", usize::MAX).unwrap();
    log.into_iter().map(|(_, e)| e).collect()
}

/// `h` with the fleet's last look at `SLUG#number`.
fn seen(h: &mut Hub, number: u64, phase: &str, at: chrono::DateTime<chrono::Utc>) {
    seen_at(h, number, phase, at, None);
}

/// [`seen`] at `head`.
fn seen_at(
    h: &mut Hub,
    number: u64,
    phase: &str,
    at: chrono::DateTime<chrono::Utc>,
    head: Option<&str>,
) {
    let said = serde_json::json!({"repo": SLUG, "pr": number, "state": phase, "head": head});
    let state = crate::state::PrObserved {
        state: serde_json::from_value(said).unwrap(),
        by: "host:h".into(),
        at,
    };
    let key = crate::state::State::verdict_key(SLUG, number);
    h.state.pr_states.insert(key, state);
}

#[test]
fn a_saves_pull_request_waits_by_what_the_log_knows_and_only_the_newest_of_a_row() {
    let f = Fleet::new(Some("[decide]\ncode = \"you\"\n"));
    let (co, machine) = (f.checkout(), f.dir.path());
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    let pull = |number| Pull {
        number,
        url: format!("https://example.com/o/shop/pull/{number}"),
        head: None,
        open: true,
    };
    let sees = Change::Decide(row("user_sees"), Who::GoalLead);
    let press = |h: &mut Hub, change, number, head: &str| {
        let head = head.repeat(40);
        record(h, "shop", SLUG, change, &pull(number), &head, false, "p").unwrap();
    };
    press(&mut h, sees, 7, "a");
    press(&mut h, Change::Mode("never"), 8, "b");
    press(&mut h, sees, 9, "c");
    let read = |h: &Hub| {
        let merged = |pr: &str| {
            matches!(
                super::super::has_pull(&h.state, pr),
                Forge::Merged(_) | Forge::Closed(_)
            )
        };
        read_waiting(&presses(h), &merged, machine, SLUG, &co)
    };
    let shown = |h: &Hub, later: i64| {
        let now = chrono::Utc::now() + chrono::TimeDelta::minutes(later);
        let all = read(h).into_iter();
        all.filter_map(|w| Some((w.key, w.waits.number, w.waits.says(&h.state, now)?)))
            .collect::<Vec<_>>()
    };
    // The row's older pull request has no line.
    let both = vec![(None, 8, "open"), (Some("user_sees"), 9, "open")];
    assert_eq!(shown(&h, 0), both);
    // The log does not know them yet: ten minutes, then nothing.
    assert_eq!(shown(&h, 9), both);
    assert!(shown(&h, 11).is_empty());
    let now = chrono::Utc::now();
    seen(&mut h, 8, "open", now);
    seen(&mut h, 9, "open", now);
    assert_eq!(shown(&h, 60 * 24), both);
    // A head other than the one of the yes waits for the yes again.
    seen_at(&mut h, 9, "open", now, Some(&"d".repeat(40)));
    assert_eq!(shown(&h, 0)[1], (Some("user_sees"), 9, "moved"));
    seen_at(&mut h, 9, "open", now, Some(&"c".repeat(40)));
    assert_eq!(shown(&h, 0), both);

    // Closed: said for an hour.
    seen(&mut h, 8, "closed", now);
    assert_eq!(shown(&h, 0)[0], (None, 8, "closed"));
    assert_eq!(shown(&h, 61), [(Some("user_sees"), 9, "open")]);

    // Merged on the server, which the checkout has not fetched: the fetch that finds nothing
    // new leaves the line.
    seen(&mut h, 9, "merged", now);
    assert_eq!(shown(&h, 0)[1], (Some("user_sees"), 9, "merged"));
    // Both lines go at the latest an hour after.
    assert!(shown(&h, 61).is_empty());
    let seed = f.dir.path().join("seed");
    std::fs::write(seed.join(FILE), "[decide]\nuser_sees = \"lead\"\n").unwrap();
    git(&seed, &["commit", "-q", "-a", "-m", "merged"]);
    let origin = f.dir.path().join("origin");
    git(&seed, &["push", "-q", origin.to_str().unwrap(), "main"]);
    // The reading fetches, sees the value, and the line goes with the old word.
    assert_eq!(shown(&h, 0), [(None, 8, "closed")]);
    // A closed one whose value the branch says, come in another way: nothing is said.
    seen(&mut h, 9, "closed", now);
    assert_eq!(shown(&h, 0), [(None, 8, "closed")]);
    let at = git(&co, &["show", &format!("origin/main:{FILE}")]);
    assert!(at.contains("user_sees"), "{at}");
}

#[test]
fn a_yes_to_what_the_file_says_leaves_no_line_of_an_older_pull_request() {
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    let pull = Pull {
        number: 7,
        url: "https://example.com/o/shop/pull/7".into(),
        head: None,
        open: true,
    };
    let change = Change::Decide(row("user_sees"), Who::GoalLead);
    let head = "a".repeat(40);
    record(&mut h, "shop", SLUG, change, &pull, &head, false, "p1").unwrap();
    assert_eq!(super::super::waiting(&presses(&h), SLUG).len(), 1);
    record_said(&mut h, "shop", SLUG, change, ("main", &head), false, "p2").unwrap();
    assert!(super::super::waiting(&presses(&h), SLUG).is_empty());
}

#[test]
fn a_second_save_of_a_moved_pull_request_is_the_yes_at_its_new_head() {
    let f = Fleet::new(Some(THEIRS));
    let (server, mut unopened) = (Fake::default(), Unopened::new());
    let (pull, head) = f.press(&server, "visible", &mut unopened).unwrap();
    let mut h = Hub::new(Store::memory().unwrap()).unwrap();
    let change = Change::Mode("visible");
    record(&mut h, "shop", SLUG, change, &pull, &head, false, "p1").unwrap();
    // The branch gets a commit that changes no file: the pull request still holds this one change.
    let co = f.checkout();
    let tree = git(&co, &["rev-parse", &format!("{head}^{{tree}}")]);
    let args = ["commit-tree", tree.trim(), "-p", &head, "-m", "again"];
    let next = git(&co, &args).trim().to_string();
    git(
        &co,
        &[
            "push",
            "-q",
            "origin",
            &format!("{next}:refs/heads/{BRANCH}"),
        ],
    );
    server.pulls.borrow_mut()[0].1.head = Some(next.clone());
    seen_at(&mut h, pull.number, "open", chrono::Utc::now(), Some(&next));
    let says = |h: &Hub| {
        let all = super::super::waiting(&presses(h), SLUG).into_iter();
        all.map(|w| w.waits.says(&h.state, chrono::Utc::now()))
            .collect::<Vec<_>>()
    };
    assert_eq!(says(&h), [Some("moved")]);
    let (same, at) = f.press(&server, "visible", &mut unopened).unwrap();
    assert_eq!((same.number, &at), (pull.number, &next));
    assert!(record(&mut h, "shop", SLUG, change, &same, &at, false, "p2").unwrap());
    assert_eq!(says(&h), [Some("open")]);
}
