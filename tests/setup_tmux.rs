//! `agent-fleet setup` on a tmux machine, to a coordinator that is up: a real tmux, a HOME and a
//! server of its own, stand-ins for the agent program and `gh`.

#![cfg(unix)]

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::Watch;

/// Shows a prompt box, and what is typed as work taken. Its shell is named `claude`: a host
/// knows an agent by its process's name.
const CLAUDE: &str = r#"#!SHELL
case "$*" in
  "auth status") echo '{"loggedIn": true}'; exit 0 ;;
  --version) echo "1.0.0 (stand-in)"; exit 0 ;;
esac
box() { printf '%s\n' '──────────────────────────────' '❯ ' '──────────────────────────────'; }
box
while IFS= read -r line; do
  while IFS= read -r -t 0.2 more; do line=$more; done
  [ "$line" = /exit ] && exit 0
  clear; printf '%s\n' "$line" '✻ Working… (esc to interrupt)'; box; sleep 1; clear; printf '%s\n' "$line"; box
done
"#;

struct Home {
    /// Before `dir`: it ends the server and removes the folder.
    watch: Watch,
    dir: tempfile::TempDir,
    port: u16,
    /// What a test sets for every program it starts, as a shorter wait.
    env: Vec<(&'static str, &'static str)>,
}

impl Home {
    fn at(&self, at: &str) -> PathBuf {
        self.dir.path().join(at)
    }

    /// Nothing of the caller's: not its fleet, not its tmux.
    fn command(&self, program: &str) -> Command {
        let tmux = std::env::var_os("PATH")
            .and_then(|p| std::env::split_paths(&p).find(|d| d.join("tmux").is_file()))
            .map_or_else(String::new, |d| format!(":{}", d.display()));
        let bin = self.at("bin");
        let mut c = Command::new(program);
        c.env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin:/usr/sbin{tmux}", bin.display()),
            )
            .env("HOME", self.at("h"))
            .env("AGENT_FLEET_CONFIG_DIR", self.at("cfg"))
            .env("AGENT_FLEET_HOME", self.at("data"))
            .env("TMUX_TMPDIR", self.at("t"))
            .env("SHELL", "/bin/bash")
            .env("TERM", "xterm")
            // Empty, as a service or a bare shell may have it: tmux then writes `_` for a tab
            // and for every character past ASCII unless it is told otherwise (#1901).
            .env("LANG", "")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(self.env.iter().copied())
            .current_dir(self.at("repo"));
        if program == "tmux" {
            c.args(["-L", "agent-fleet-default"]);
        }
        c
    }

    fn tmux_of_a_person(&self, args: &[&str]) -> String {
        // The last `-L` is the one tmux takes.
        let out = self
            .command("tmux")
            .args(["-L", "person"])
            .args(args)
            .output();
        String::from_utf8_lossy(&out.unwrap().stdout).into_owned()
    }

    fn agent_fleet(&self, args: &[&str]) -> (bool, String) {
        let out = self
            .command(env!("CARGO_BIN_EXE_agent-fleet"))
            .args(args)
            .output()
            .unwrap();
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }

    /// The machine's spawn limit, from the roomy one a test starts with to `to` and back.
    fn limit_load(&self, to: &str) {
        let file = self.at("cfg/fleet.toml");
        let machine = std::fs::read_to_string(&file).unwrap();
        let line = |l: &str| match l.starts_with("max_load_per_core") {
            true => format!("max_load_per_core = {to}"),
            false => l.to_string(),
        };
        let lines: Vec<String> = machine.lines().map(line).collect();
        std::fs::write(&file, lines.join("\n") + "\n").unwrap();
    }

    fn setup(&self, more: &[&str]) -> Output {
        let setup = self
            .command(env!("CARGO_BIN_EXE_agent-fleet"))
            .args([
                "setup",
                "--program",
                "claude",
                "--port",
                &self.port.to_string(),
            ])
            .args(more)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        self.watch.process(setup.id());
        setup.wait_with_output().unwrap()
    }
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git").current_dir(dir).args(args).status();
    assert!(ok.unwrap().success(), "git {args:?}");
}

/// A HOME with the stand-ins, a repository and the machine file of a tmux machine; `None` with
/// no tmux here.
fn tmux_machine() -> Option<Home> {
    if Command::new("tmux").arg("-V").output().is_err() {
        assert!(
            std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
        );
        eprintln!("tmux unavailable: skipped");
        return None;
    }
    // A short folder: tmux's socket path has a limit.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap()
        .port();
    let watch = Watch::new();
    watch.folder(dir.path());
    let env = Vec::new();
    let home = Home {
        watch,
        dir,
        port,
        env,
    };
    for sub in ["bin", "sh", "h", "t", "cfg", "repo"] {
        std::fs::create_dir(home.at(sub)).unwrap();
    }
    // SAFETY: getuid only reads.
    let uid = unsafe { libc::getuid() };
    home.watch
        .tmux(&home.at(&format!("t/tmux-{uid}/agent-fleet-default")));
    home.watch.tmux(&home.at(&format!("t/tmux-{uid}/person")));
    let shell = home.at("sh/claude");
    std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
    let claude = CLAUDE.replacen("SHELL", &shell.to_string_lossy(), 1);
    common::write_script(&home.at("bin/claude"), &claude);
    common::write_script(&home.at("bin/gh"), "#!/bin/sh\necho '[]'\n");
    let repo = home.at("repo");
    // Its claude was told to trust the checkout, or `setup` would stop for the person.
    let trusted = serde_json::json!({ "projects": {
        repo.canonicalize().unwrap().to_string_lossy(): { "hasTrustDialogAccepted": true }
    }});
    std::fs::write(home.at("h/.claude.json"), trusted.to_string()).unwrap();
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    // The machine file of a tmux machine, as `init` writes it: it names no session.
    let init = home
        .command(env!("CARGO_BIN_EXE_agent-fleet"))
        .arg("init")
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let file = home.at("cfg/fleet.toml");
    let written = std::fs::read_to_string(&file).unwrap();
    let roomy = "mux = \"tmux\"\nmax_load_per_core = 100000.0\nmin_disk_free_gb = 0\n\
                 min_memory_free_gb = 0\n";
    std::fs::write(&file, format!("{roomy}{written}")).unwrap();

    Some(home)
}

#[test]
fn another_session_than_fleet_toml_names_is_refused_before_anything_starts() {
    let Some(home) = tmux_machine() else { return };
    let file = home.at("cfg/fleet.toml");
    let written = std::fs::read_to_string(&file).unwrap();
    let named = format!("session = \"y\"\n{written}");
    std::fs::write(&file, &named).unwrap();

    let out = home.setup(&["--session", "x"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{said}");
    for part in ["`--session x`", "names the session `y`", "session = \"x\""] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), named);
    assert!(!said.contains("started"), "{said}");
}

/// claude's trust question is the person's to answer, so `setup` stops before it starts anything.
#[test]
fn an_untrusted_folder_stops_setup_before_anything_starts() {
    let Some(home) = tmux_machine() else { return };
    // A claude that never ran here: it has no config, and asks.
    std::fs::remove_file(home.at("h/.claude.json")).unwrap();

    let out = home.setup(&["--session", "kept"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{said}");
    let folder = home.at("repo").canonicalize().unwrap();
    for part in [
        "setup has started nothing yet",
        &folder.display().to_string(),
        "&& claude\n",
    ] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    let windows = home
        .command("tmux")
        .args(["list-windows", "-a", "-F", "#{window_name}"])
        .output()
        .unwrap();
    let windows = String::from_utf8_lossy(&windows.stdout);
    assert!(!windows.lines().any(|w| w == "coordinator"), "{windows}");

    // The person answers, and the printed command is run as it stands, from elsewhere.
    let (_, again) = said
        .split_once("Then run the same command again:\n")
        .unwrap_or_else(|| panic!("{said}"));
    let trusted = serde_json::json!({ "projects": {
        folder.to_string_lossy(): { "hasTrustDialogAccepted": true }
    }});
    std::fs::write(home.at("h/.claude.json"), trusted.to_string()).unwrap();
    let run = home
        .command("sh")
        .args(["-c", again.trim()])
        .current_dir(home.at("h"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    home.watch.process(run.id());
    let out = run.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let written = std::fs::read_to_string(home.at("cfg/fleet.toml")).unwrap();
    assert!(written.starts_with("session = \"kept\"\n"), "{written}");
    home.remove_in_a_terminal();
}

/// Waits until `look` gives something.
fn soon<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(90);
    loop {
        if let Some(t) = look() {
            return t;
        }
        assert!(std::time::Instant::now() < end, "never {what}");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

impl Home {
    /// The server's `exit-empty`: whether it ends with its last window.
    fn ends_when_empty(&self) -> String {
        let out = self
            .command("tmux")
            .args(["show-options", "-s", "-v", "exit-empty"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// `setup --remove` typed in a terminal and answered with yes; what it said.
    fn remove_in_a_terminal(&self) -> String {
        let new = [
            "new-session",
            "-d",
            "-s",
            "person",
            "-x",
            "200",
            "-y",
            "2000",
        ];
        self.tmux_of_a_person(&[&new[..], &["/bin/bash", "--norc"]].concat());
        let screen = || self.tmux_of_a_person(&["capture-pane", "-p", "-J", "-t", "person"]);
        let type_ = |line: &str| {
            self.tmux_of_a_person(&["send-keys", "-t", "person", "-l", line]);
            self.tmux_of_a_person(&["send-keys", "-t", "person", "Enter"]);
        };
        let bin = env!("CARGO_BIN_EXE_agent-fleet");
        type_(&format!("'{bin}' setup --remove; echo ended-$?"));
        soon("asked", || {
            screen().contains("Close it (yes/no)").then_some(())
        });
        type_("yes");
        let said = soon("ended", || {
            Some(screen()).filter(|s| s.contains("\nended-"))
        });
        assert!(said.contains("\nended-0"), "{said}");
        assert!(said.contains("Kept: the settings"), "{said}");
        said
    }

    /// The sessions of the fleet's tmux server, or `None` with no server.
    fn sessions(&self) -> Option<String> {
        let out = self
            .command("tmux")
            .args(["list-sessions", "-F", "#{session_name}"])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

/// #2379: `--remove` takes the coordinator that setup started, and tmux ends its server.
#[test]
fn setup_on_tmux_ends_with_a_coordinator_up_and_remove_takes_it() {
    let Some(home) = tmux_machine() else { return };
    let file = home.at("cfg/fleet.toml");
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        said.contains("the coordinator runs on the model `opus`"),
        "{said}"
    );
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.starts_with("session = \"fleet\"\n"), "{written}");

    let (ok, checked) = home.agent_fleet(&["setup", "--check"]);
    assert!(ok && !checked.contains("its lead"), "{checked}");

    let id = said
        .split("the coordinator is up (")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("{said}"))
        .to_string();
    // #2151: with no yes there is no test; with it, a coordinator that does nothing is said.
    let (ok, said) = home.agent_fleet(&["setup", "--program", "claude", "--test"]);
    assert!(ok && said.contains("not tested:"), "{said}");
    let test = [
        "setup",
        "--program",
        "claude",
        "--test",
        "--agreed",
        "test-task",
    ];
    let out = home
        .command(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(test)
        .env("AGENT_FLEET_TEST_PROOF_WAIT_S", "3")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    assert!(!out.status.success(), "{said}");
    assert!(
        said.contains("Now the test.") && said.contains("the test did not pass: the coordinator"),
        "{said}"
    );
    // The test comes last: what `setup` has to say otherwise was said before it.
    let before = said.split("Now the test.").next().unwrap_or_default();
    for line in ["The board", "Workers run without asking", "After a restart"] {
        assert!(
            before.contains(line),
            "no {line:?} before the test in:\n{said}"
        );
    }

    // With no terminal `--remove` says which coordinator it would close, and closes nothing.
    let which = || {
        let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
        assert!(!ok && said.contains("nothing"), "{said}");
        said
    };
    let own = which();
    for part in [
        &format!("The coordinator: {id}"),
        "in window `coordinator` (`tmux -L agent-fleet-default attach -t fleet`)",
        "running since 2",
        "setup started it",
    ] {
        assert!(own.contains(part), "no {part:?} in:\n{own}");
    }

    // One that a person started by hand as `/me`, which a later `setup` writes down.
    let closed = home
        .command("tmux")
        .args(["kill-window", "-t", "fleet:coordinator"])
        .output()
        .unwrap();
    assert!(closed.status.success(), "{closed:?}");
    soon("it is gone", || {
        (!home.agent_fleet(&["ps"]).1.contains(&id)).then_some(())
    });
    let me = id.replace("/coordinator", "/me");
    let (ok, said) = home.agent_fleet(&[
        "spawn",
        "o/r",
        "--title",
        "coordinator",
        "--name",
        "coordinator",
        "--level",
        "root-coordinator",
        "--as",
        &me,
    ]);
    assert!(ok, "{said}");
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let other = which();
    assert!(
        other.contains("by setup or by hand: which of the two is not recorded"),
        "{other}"
    );
    assert!(
        other.contains(" UTC, ") && other.contains(" ago\n"),
        "{other}"
    );
    assert!(!other.contains("setup started it"), "{other}");

    let said = home.remove_in_a_terminal();
    assert!(!said.contains("left "), "{said}");
    soon("the server's end", || {
        home.sessions().is_none().then_some(())
    });
}

#[test]
fn a_persons_window_outlives_remove_and_a_host_gone_before_is_not_noted() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let record = std::fs::read(home.at("data/setup.json")).unwrap();
    let made: serde_json::Value = serde_json::from_slice(&record).unwrap();
    let host = made["panes"].as_array().unwrap().iter();
    let pid = host
        .filter(|p| p["role"] == "host")
        .find_map(|p| p["program"]["pid"].as_i64())
        .unwrap_or_else(|| panic!("{made}")) as libc::pid_t;
    // SAFETY: the pid of the host that this test's own `setup` started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    soon("the host ended", || {
        // SAFETY: signal 0 only asks whether the process is there.
        (unsafe { libc::kill(pid, 0) } != 0).then_some(())
    });

    let own = home
        .command("tmux")
        .args(["new-session", "-d", "-s", "theirs", "sleep 600"])
        .output()
        .unwrap();
    assert!(own.status.success(), "{own:?}");

    let said = home.remove_in_a_terminal();
    // A host that was gone before is not noted as ended by this run: the note would cover a host
    // of 0.1.2 that somebody started by hand, and the next `setup` would start a second.
    assert!(!home.at("data/host-ended").exists());
    assert!(!said.contains("left "), "{said}");
    assert_eq!(home.sessions().as_deref(), Some("theirs"));

    // Its last report is a moment old, of this very build, and its lock is free: it is gone,
    // and `setup` starts one with no wait.
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("started the host"),
        "{said}"
    );
    assert!(!said.contains("for its next report"), "{said}");
}

/// The host that `--remove` ended reported a moment ago: `setup` starts one all the same. A
/// `--remove` broken off after it closed the windows leaves an empty server: the next ends it.
#[test]
fn setup_at_once_after_remove_starts_a_host_and_a_left_empty_server_ends() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    home.remove_in_a_terminal();
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("started the host"),
        "{said}"
    );
    assert!(said.contains("the coordinator is up"), "{said}");
    assert!(!said.contains("for its next report"), "{said}");

    let listed = home
        .command("tmux")
        .args(["list-windows", "-a", "-F", "#{window_id}"])
        .output()
        .unwrap();
    for window in String::from_utf8_lossy(&listed.stdout).lines() {
        let closed = home
            .command("tmux")
            .args(["kill-window", "-t", window])
            .output()
            .unwrap();
        assert!(closed.status.success(), "{closed:?}");
    }
    assert_eq!(home.sessions().as_deref(), Some(""), "the server stays");

    soon("removed", || {
        let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
        (ok && said.contains("Kept: the settings")).then_some(())
    });
    soon("the server's end", || {
        home.sessions().is_none().then_some(())
    });
}

/// The record is made also by a later run that finds the coordinator up.
#[test]
fn a_coordinator_with_no_record_is_left_until_a_later_setup_writes_it_down() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let file = home.at("data/setup.json");
    let mut made: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let panes = made["panes"].as_array_mut().unwrap();
    panes.retain(|p| p["role"] != "coordinator");
    std::fs::write(&file, made.to_string()).unwrap();

    let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
    assert!(!ok, "{said}");
    for part in [
        "nothing was taken away",
        "tmux -L agent-fleet-default attach -t fleet",
        "`/exit`",
    ] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    assert!(!said.contains("retire"), "{said}");
    assert_eq!(home.ends_when_empty(), "off", "a refusal changes nothing");

    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let said = home.remove_in_a_terminal();
    assert!(said.contains("closed the coordinator's pane"), "{said}");
}

/// A coordinator that another agent than this fleet's `/me` asked for is not setup's, as one of
/// a fleet set up by 0.1.3 is in no record: the refusal says a way that gets through, and never
/// `retire`, which refuses a coordinator.
#[test]
fn a_coordinator_somebody_else_asked_for_is_not_taken() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    let id = said
        .split("the coordinator is up (")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("{said}"))
        .to_string();
    let tmux = |args: &[&str]| {
        let out = home.command("tmux").args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    tmux(&["kill-window", "-t", "fleet:coordinator"]);
    let gone = (0..60).any(|_| {
        std::thread::sleep(std::time::Duration::from_secs(1));
        !home.agent_fleet(&["ps"]).1.contains(&id)
    });
    assert!(gone, "{}", home.agent_fleet(&["ps"]).1);
    // The host is held still: `setup` runs between the other's request and the coordinator's first
    // report, when it must neither ask for a second one nor take that one for its own.
    tmux(&["send-keys", "-t", "fleet:host", "C-z"]);
    let other = id.replace("/coordinator", "/somebody");
    let (ok, said) = home.agent_fleet(&[
        "spawn",
        "o/r",
        "--title",
        "coordinator",
        "--name",
        "coordinator",
        "--level",
        "root-coordinator",
        "--as",
        &other,
        "--no-wait",
    ]);
    assert!(ok, "{said}");
    let record = || std::fs::read_to_string(home.at("data/setup.json")).unwrap();
    let before = record();

    let out = std::thread::scope(|scope| {
        let again = scope.spawn(|| home.setup(&[]));
        std::thread::sleep(std::time::Duration::from_secs(8));
        tmux(&["send-keys", "-t", "fleet:host", "fg", "Enter"]);
        again.join().unwrap()
    });
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}"
    );
    assert_eq!(record(), before, "its window was written down");
    let state: serde_json::Value =
        serde_json::from_str(&home.agent_fleet(&["state", "--json"]).1).unwrap();
    let asked = state["spawns"].as_object().unwrap().values();
    let asked = asked.filter(|s| s["request"]["agent"] == id.as_str());
    assert_eq!(asked.count(), 2, "setup asked for one beside the other's");
    let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
    assert!(!ok, "{said}");
    assert!(said.contains(&id), "{said}");
    for part in [
        "nothing was taken away",
        "tmux -L agent-fleet-default attach -t fleet",
        "`/exit`",
    ] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    let windows = tmux(&["list-windows", "-a", "-F", "#{window_name}"]);
    assert_eq!(windows.matches("coordinator").count(), 1, "{windows}");
    assert!(!said.contains("retire"), "{said}");
    assert_eq!(home.ends_when_empty(), "off", "a refusal changes nothing");

    for keys in [&["-l", "/exit"][..], &["Enter"]] {
        let sent = home
            .command("tmux")
            .args(["send-keys", "-t", "fleet:coordinator"])
            .args(keys)
            .output()
            .unwrap();
        assert!(sent.status.success(), "{sent:?}");
    }
    soon("gone from ps", || {
        let (ok, ps) = home.agent_fleet(&["ps"]);
        (ok && !ps.contains("/fleet/coordinator")).then_some(())
    });
    let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
    assert!(ok && said.contains("Kept: the settings"), "{said}");
    // The window it ran in is not in the record, so it stays, and the command for it is said.
    let command = said
        .split('`')
        .find(|c| c.starts_with("tmux -S ") && c.contains("kill-window"))
        .unwrap_or_else(|| panic!("no command in:\n{said}"));
    let ran = home.command("sh").args(["-c", command]).output().unwrap();
    assert!(ran.status.success(), "{command}: {ran:?}");
    soon("the server's end", || {
        home.sessions().is_none().then_some(())
    });
}

/// A `spawn` that `setup` gave up on stays with the hub: the next `setup` waits for that one.
#[test]
fn setup_waits_for_a_coordinator_already_asked_for_and_asks_no_second() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    let id = said
        .split("the coordinator is up (")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("{said}"))
        .to_string();
    let tmux = |args: &[&str]| {
        let out = home.command("tmux").args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    tmux(&["kill-window", "-t", "fleet:coordinator"]);
    let gone = (0..60).any(|_| {
        std::thread::sleep(std::time::Duration::from_secs(1));
        !home.agent_fleet(&["ps"]).1.contains(&id)
    });
    assert!(gone, "{}", home.agent_fleet(&["ps"]).1);
    // The host is suspended in its pane: it runs, and answers nothing yet.
    tmux(&["send-keys", "-t", "fleet:host", "C-z"]);
    let me = id.replace("/coordinator", "/me");
    let (ok, said) = home.agent_fleet(&[
        "spawn",
        "o/r",
        "--title",
        "coordinator",
        "--name",
        "coordinator",
        "--level",
        "root-coordinator",
        "--as",
        &me,
        "--no-wait",
    ]);
    assert!(ok, "{said}");

    let out = std::thread::scope(|scope| {
        let again = scope.spawn(|| home.setup(&[]));
        std::thread::sleep(std::time::Duration::from_secs(8));
        tmux(&["send-keys", "-t", "fleet:host", "fg", "Enter"]);
        again.join().unwrap()
    });
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}"
    );
    let windows = tmux(&["list-windows", "-a", "-F", "#{window_name}"]);
    assert_eq!(windows.matches("coordinator").count(), 1, "{windows}");
    let state: serde_json::Value =
        serde_json::from_str(&home.agent_fleet(&["state", "--json"]).1).unwrap();
    let asked = state["spawns"].as_object().unwrap().values();
    let asked = asked
        .filter(|s| s["request"]["agent"] == id.as_str())
        .count();
    assert_eq!(asked, 2, "the first start's and the pending one");
    // The pending one was asked for by hand as `/me`: it is closed only after the question.
    let said = home.remove_in_a_terminal();
    assert!(
        said.contains("The coordinator is running. Close it (yes/no)"),
        "{said}"
    );
    assert!(said.contains("closed the coordinator's pane"), "{said}");
}

/// A host that `setup` has no record of, as one started by hand, is seen: none beside it.
#[test]
fn a_host_that_setup_did_not_start_is_not_doubled() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    home.env.push(("AGENT_FLEET_TEST_HEALTH_S", "4"));
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let file = home.at("data/setup.json");
    let mut made: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let panes = made["panes"].as_array_mut().unwrap();
    panes.retain(|p| p["role"] != "host");
    std::fs::write(&file, made.to_string()).unwrap();
    let windows = || {
        let out = home
            .command("tmux")
            .args(["list-windows", "-a", "-F", "#{window_name}"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let before = windows();

    // The second time as for a host that holds no lock, as one of 0.1.2: it waits for the
    // host's next report.
    for waits in [false, true] {
        let out = home.setup(&[]);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !said.contains("started the host"),
            "{said}"
        );
        assert_eq!(said.contains("for its next report"), waits, "{said}");
        assert_eq!(windows(), before);
        let _ = std::fs::remove_file(home.at("data/served-repos.lock"));
    }
}

/// A host over its spawn limit queues the coordinator: `setup` says so with the host's reason,
/// names no window to look at, and a second run asks for no second one.
#[test]
fn a_coordinator_queued_for_the_hosts_limit_is_said_with_its_reason() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    home.env.push(("AGENT_FLEET_TEST_ROLE_WAIT_S", "5"));
    home.limit_load("0.000001");
    for _ in 0..2 {
        let out = home.setup(&[]);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(!out.status.success(), "{said}");
        assert!(
            said.contains("the coordinator is not started yet: ") && said.contains("load"),
            "{said}"
        );
        assert!(!said.contains("look at its pane"), "{said}");
    }
    let state: serde_json::Value =
        serde_json::from_str(&home.agent_fleet(&["state", "--json"]).1).unwrap();
    assert_eq!(state["queued"].as_object().unwrap().len(), 1, "{state}");
    assert!(state["spawns"].as_object().unwrap().is_empty(), "{state}");
}

/// #2379 on a busy computer: a coordinator that comes out of the queue while `setup` waits is
/// written down all the same.
#[test]
fn remove_takes_a_coordinator_that_came_out_of_the_queue() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    home.env.push(("AGENT_FLEET_TEST_QUEUE_S", "3"));
    home.limit_load("0.000001");
    let out = std::thread::scope(|scope| {
        let setup = scope.spawn(|| home.setup(&[]));
        let queued = (0..60).any(|_| {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let state = home.agent_fleet(&["state", "--json"]).1;
            serde_json::from_str::<serde_json::Value>(&state)
                .is_ok_and(|s| s["queued"].as_object().is_some_and(|q| !q.is_empty()))
        });
        home.limit_load("100000.0");
        let out = setup.join().unwrap();
        assert!(queued, "never queued");
        out
    });
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}"
    );
    let said = home.remove_in_a_terminal();
    assert!(said.contains("closed the coordinator's pane"), "{said}");
}
