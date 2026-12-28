use std::cell::{Cell, RefCell};

use super::*;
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
        pull_request(&d, server, m, &co, SLUG, mode, "9.9.9", unopened)
    }
}

#[derive(Default)]
struct Fake {
    pulls: RefCell<Vec<(String, Pull)>>,
    down: Cell<bool>,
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
    assert!(other.to_string().ends_with(&pull.url), "{other}");
    assert_eq!(server.pulls.borrow().len(), 1);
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
    use std::os::unix::fs::PermissionsExt;
    let f = Fleet::new(Some(THEIRS));
    let hook = f.checkout().join(".git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'no pushes on a friday' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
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
        let got = with_top_mode(before, "never").unwrap();
        assert_eq!(got, after);
        assert!(only_the_mode(before, &got), "{before:?}");
    }
    assert!(with_top_mode("merge = { gate = \"g\" }", "never").is_err());
    assert!(!only_the_mode(
        "[merge]\ngate = \"a\"\n",
        "[merge]\ngate = \"b\"\n"
    ));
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
    assert!(record(&mut h, "shop", SLUG, "never", &pull, &head, "p1").unwrap());
    assert!(!record(&mut h, "shop", SLUG, "never", &pull, &head, "p2").unwrap());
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
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let gh = dir.path().join("gh");
    let listed = r#"[{"number":9,"url":"u9","headRefOid":"b","state":"OPEN","isCrossRepository":true},
        {"number":7,"url":"u7","headRefOid":"a","state":"CLOSED","isCrossRepository":false}]"#;
    std::fs::write(&gh, format!("#!/bin/sh\ncat <<'END'\n{listed}\nEND\n")).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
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
    assert!(record(&mut h, "shop", SLUG, "leads", &pull, &head, "p1").unwrap());
    assert!(yes(&h, SLUG, "leads"));
    assert!(!yes(&h, SLUG, "visible") && !yes(&h, "o/other", "leads"));
    keep(&mut h, "shop", SLUG, "ask").unwrap();
    assert!(!yes(&h, SLUG, "leads") && !yes(&h, SLUG, "ask"));
    let next = "b".repeat(40);
    assert!(record(&mut h, "shop", SLUG, "visible", &pull, &next, "p2").unwrap());
    assert!(yes(&h, SLUG, "visible") && !yes(&h, SLUG, "leads"));
}
