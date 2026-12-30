//! #3016: a fleet that is known here and has no hub yet. A command meant for it never lands in the
//! default fleet: it stops, and writes nothing anywhere.

#![cfg(unix)]

#[allow(dead_code)]
mod common;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

struct Machine {
    watch: common::Watch,
    dir: tempfile::TempDir,
}

impl Machine {
    /// The default fleet with its token, and the fleet `web` with a `fleet.toml` alone.
    fn new() -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let watch = common::Watch::new();
        watch.folder(dir.path());
        let m = Machine { watch, dir };
        std::fs::create_dir_all(m.data()).unwrap();
        std::fs::write(m.data().join("token"), "tok").unwrap();
        std::fs::create_dir_all(m.config().join("instances/web")).unwrap();
        std::fs::write(m.config().join("instances/web/fleet.toml"), "").unwrap();
        m
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join(match cfg!(target_vendor = "apple") {
            true => "Library/Application Support/agent-fleet",
            false => ".local/share/agent-fleet",
        })
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join(match cfg!(target_vendor = "apple") {
            true => "Library/Application Support/agent-fleet",
            false => ".config/agent-fleet",
        })
    }

    /// Nothing of the caller's reaches it.
    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin")
            .env("HOME", self.dir.path())
            .env("AGENT_FLEET_AGENT", "agent:here/web/a")
            .env("AGENT_FLEET_HOST", "here")
            .stdin(Stdio::null())
            .current_dir(self.dir.path());
        c
    }

    /// The default fleet's hub, which writes its address into the default data folder.
    fn default_hub(&self) {
        let socket = common::HubSocket::new();
        let addr = socket.addr.clone();
        let mut hub = self.command();
        hub.args(["hub", "--listen", &addr])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let hub = socket.spawn(&mut hub, &self.watch);
        self.watch.keep(hub);
    }
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Case 2: the fleet comes from the herdr session's name.
#[test]
fn a_write_from_a_session_of_a_fleet_with_no_hub_yet_does_not_reach_the_default_hub() {
    let m = Machine::new();
    m.default_hub();
    let state = || {
        let out = m.command().args(["state", "--json"]).output().unwrap();
        assert!(out.status.success(), "{}", said(&out));
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(!state().contains("meant for web"));
    let out = m
        .command()
        .env("HERDR_SESSION", "web")
        .args(["task", "add", "task:p/1", "--title", "meant for web"])
        .output()
        .unwrap();
    assert!(
        !state().contains("meant for web"),
        "the default hub got it; the command said {:?} {}",
        out.status,
        said(&out)
    );
    assert!(!out.status.success());
}

/// The default fleet runs in a session that has the name of a fleet whose setup was never
/// finished: it stays where it is until that fleet has a hub file.
#[test]
fn the_default_fleets_own_session_stays_with_it_until_the_other_fleet_has_a_hub() {
    let m = Machine::new();
    std::fs::write(m.config().join("fleet.toml"), "session = \"web\"\n").unwrap();
    m.default_hub();
    let run = |args: &[&str]| {
        let mut c = m.command();
        c.env("HERDR_SESSION", "web").args(args).output().unwrap()
    };
    let out = run(&["task", "add", "task:p/1", "--title", "the default fleet's"]);
    assert!(out.status.success(), "{}", said(&out));
    let state = run(&["state", "--json"]);
    let state = String::from_utf8(state.stdout).unwrap();
    assert!(state.contains("the default fleet's"));
    // The fleet that names another session is not asked: case 2 holds.
    std::fs::write(m.config().join("fleet.toml"), "session = \"main\"\n").unwrap();
    let out = run(&["state", "--json"]);
    assert!(said(&out).contains(NO_HUB), "{}", said(&out));
    // With a hub file the session is that fleet's, whoever names it.
    std::fs::write(m.config().join("fleet.toml"), "session = \"web\"\n").unwrap();
    let web = m.data().join("instances/web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("hub"), "http://127.0.0.1:1\n").unwrap();
    std::fs::write(web.join("token"), "web's").unwrap();
    let out = run(&["state", "--json"]);
    assert!(!out.status.success(), "it still went to the default hub");
}

/// What a run of the program left behind: every spool under the home, and that is all of them.
fn spools(m: &Machine) -> Vec<PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            match e.path().is_dir() {
                true => walk(&e.path(), out),
                false if e.file_name().to_string_lossy().starts_with("spool") => out.push(e.path()),
                false => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(m.dir.path(), &mut out);
    out
}

/// Listens as the default fleet's hub would and counts who connects.
struct Listener(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Listener {
    fn new(m: &Machine) -> Self {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        std::fs::write(m.data().join("hub"), format!("http://{addr}\n")).unwrap();
        let seen = Self(Default::default());
        let count = seen.0.clone();
        std::thread::spawn(move || {
            for _ in socket.incoming() {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        seen
    }

    fn asked(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

const NO_HUB: &str = "no hub of the fleet `web` has started yet: `agent-fleet --instance web setup` \
                      starts it, or give the address of one on another machine with --hub";

/// Ordinary writes, which a hub that is down would spool, and reads; the fleet named by the flag,
/// the variable and the session.
#[test]
fn a_command_of_a_fleet_with_no_hub_yet_says_so_and_leaves_nothing() {
    let m = Machine::new();
    let default = Listener::new(&m);
    // A token too, as `setup` can leave one: the line is about the hub all the same.
    let web = m.data().join("instances/web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("token"), "web's").unwrap();
    let by: [fn(&mut Command); 3] = [
        |c| {
            c.args(["--instance", "web"]);
        },
        |c| {
            c.env("AGENT_FLEET_INSTANCE", "web");
        },
        |c| {
            c.env("HERDR_SESSION", "web");
        },
    ];
    for (n, name) in by.iter().enumerate() {
        for args in [
            vec!["tell", "agent:here/web/b", "INFO", "x", "words"],
            vec!["task", "add", "task:p/1", "--title", "t"],
            vec!["state", "--json"],
            vec!["tui"],
            vec!["run", "--detach", "--", "touch", "ran"],
            vec!["host", "--session", "s"],
        ] {
            let mut c = m.command();
            name(&mut c);
            let out = c.args(&args).output().unwrap();
            assert!(!out.status.success(), "{n} {args:?}");
            assert!(said(&out).contains(NO_HUB), "{n} {args:?}: {}", said(&out));
        }
    }
    assert_eq!(default.asked(), 0);
    assert_eq!(spools(&m), [] as [PathBuf; 0]);
    assert!(!m.dir.path().join("ran").exists());
}

#[test]
fn a_mistyped_name_is_told_the_names_that_are_and_not_that_setup_starts_it() {
    let m = Machine::new();
    let default = Listener::new(&m);
    // Twice: the first command makes the data folder of that name.
    for _ in 0..2 {
        let out = m
            .command()
            .args(["--instance", "wbe", "state", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let line = "no fleet `wbe` is known on this computer; known: `default`, `web`. To make a \
                    new one of that name: `agent-fleet --instance wbe setup`; if its hub is on another \
 machine, give the address with --hub";
        assert!(said(&out).contains(line), "{}", said(&out));
    }
    assert_eq!(default.asked(), 0);
    // A session whose name is no fleet's stays on the default one.
    let mut c = m.command();
    let c = c.env("HERDR_SESSION", "wbe").args(["state", "--json"]);
    let mut run = c
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while default.asked() == 0 && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = run.kill();
    let _ = run.wait();
    assert!(default.asked() > 0);
}

/// An address that is given stands, and so does the one in a folder `AGENT_FLEET_HOME` names.
#[test]
fn a_named_fleet_with_an_address_goes_there_under_any_folder() {
    let m = Machine::new();
    m.default_hub();
    let hub = std::fs::read_to_string(m.data().join("hub")).unwrap();
    let home = m.dir.path().join("elsewhere");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("token"), "tok").unwrap();
    let run = |given: &[(&str, &str)]| {
        let mut c = m.command();
        c.env("AGENT_FLEET_HOME", &home).envs(given.iter().copied());
        c.args(["state", "--json"]).output().unwrap()
    };
    let web = ("AGENT_FLEET_INSTANCE", "web");
    let none = run(&[web]);
    assert!(said(&none).contains(NO_HUB), "{}", said(&none));
    let given = run(&[web, ("AGENT_FLEET_HUB", hub.trim())]);
    assert!(given.status.success(), "{}", said(&given));
    std::fs::write(home.join("hub"), &hub).unwrap();
    let filed = run(&[web]);
    assert!(filed.status.success(), "{}", said(&filed));
}

/// What starts or needs no hub goes on, and a list leaves the fleet out.
#[test]
fn what_needs_no_hub_goes_on() {
    let m = Machine::new();
    let default = Listener::new(&m);
    let run = |args: &[&str]| {
        let mut c = m.command();
        c.args(["--instance", "web"]).args(args).output().unwrap()
    };
    std::fs::create_dir_all(m.data().join("instances/web")).unwrap();
    let list = run(&["instances"]);
    assert!(list.status.success(), "{}", said(&list));
    let list = String::from_utf8(list.stdout).unwrap();
    assert!(list.contains("default") && !list.contains("web"), "{list}");
    assert!(run(&["api", "schema"]).status.success());
    let doctor = run(&["doctor"]);
    assert!(said(&doctor).contains(NO_HUB), "{}", said(&doctor));
    assert!(!doctor.stdout.is_empty(), "what it finds with no hub");
    assert!(!said(&run(&["setup", "--check"])).contains(NO_HUB));
    let socket = common::HubSocket::new();
    let addr = socket.addr.clone();
    let mut hub = m.command();
    hub.args(["--instance", "web", "hub", "--listen", &addr])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    m.watch.keep(socket.spawn(&mut hub, &m.watch));
    let state = run(&["state", "--json"]);
    assert!(state.status.success(), "{}", said(&state));
    assert_eq!(default.asked(), 0);
}

/// The hooks of a pane: nothing sent, spooled or said, and a raw kill is refused as ever.
#[test]
fn the_hooks_of_a_pane_stay_silent_and_still_judge_a_command() {
    let m = Machine::new();
    let default = Listener::new(&m);
    let web = m.data().join("instances/web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("token"), "web's").unwrap();
    // A herdr that says who the pane holds: without it a hook has nobody to write as.
    let sock = m.dir.path().join("herdr.sock");
    let herdr = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    std::thread::spawn(move || {
        use std::io::{BufRead, Write};
        for mut c in herdr.incoming().flatten() {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut line = String::new();
            let _ = std::io::BufReader::new(&c).read_line(&mut line);
            let id = line
                .split("\"id\":")
                .nth(1)
                .and_then(|s| s.split([',', '}']).next());
            let agent = r#"{"agent":{"name":"a","agent":"claude"}}"#;
            let _ = writeln!(c, "{{\"id\":{},\"result\":{agent}}}", id.unwrap_or("1"));
        }
    });
    let hook = |which: &str, input: &str| {
        let sock = &sock;
        use std::io::Write;
        let mut c = m.command();
        c.envs([("HERDR_ENV", "1"), ("HERDR_SESSION", "web")])
            .envs([("HERDR_PANE_ID", "w:1"), ("CLAUDECODE", "1")])
            .env("AGENT_FLEET_PROJECT", "p")
            .env("HERDR_SOCKET_PATH", sock)
            .args(["hook", which])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut c = c.spawn().unwrap();
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        c.wait_with_output().unwrap()
    };
    let bash = |command: &str| {
        format!(
            r#"{{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{{"command":"{command}"}},"cwd":"/tmp"}}"#
        )
    };
    let refused = hook("bash", &bash("kill 1"));
    assert_eq!(refused.status.code(), Some(2), "{}", said(&refused));
    assert_eq!(hook("bash", &bash("true")).status.code(), Some(0));
    for (which, input) in [
        (
            "signal",
            r#"{"hook_event_name":"Stop","last_assistant_message":"done"}"#,
        ),
        (
            "signal",
            r#"{"hook_event_name":"UserPromptSubmit","prompt":"hi"}"#,
        ),
        ("unread", r#"{"hook_event_name":"PostToolUse"}"#),
        ("mail", r#"{"hook_event_name":"PostToolUse"}"#),
    ] {
        let out = hook(which, input);
        assert_eq!(out.status.code(), Some(0), "{which}");
        assert_eq!((out.stdout, out.stderr), (vec![], vec![]), "{which}");
    }
    assert!(calls.load(std::sync::atomic::Ordering::SeqCst) > 0);
    assert_eq!(default.asked(), 0);
    assert_eq!(spools(&m), [] as [PathBuf; 0]);
    // In the default fleet's own session they speak, though that fleet's setup was begun.
    std::fs::write(m.config().join("fleet.toml"), "session = \"web\"\n").unwrap();
    hook(
        "signal",
        r#"{"hook_event_name":"Stop","last_assistant_message":"done"}"#,
    );
    assert!(m.data().join("spool.jsonl").exists() || default.asked() > 0);
}
