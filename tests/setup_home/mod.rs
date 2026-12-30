//! What the two files of `setup` on tmux share: a real tmux, a HOME and a server of its own,
//! stand-ins for the agent program and `gh`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::common::{self, Watch};

/// Shows a prompt box, and what is typed as work taken. Its shell is named `claude`: a host
/// knows an agent by its process's name.
const CLAUDE: &str = r#"#!SHELL
case "$*" in
  "auth status") echo '{"loggedIn": true}'; exit 0 ;;
  --version) echo "1.0.0 (stand-in)"; exit 0 ;;
esac
box() { printf '%s\n' '──────────────────────────────' '❯ ' '──────────────────────────────'; }
# A test holds the start: no prompt box while that file is there.
while [ -f "$HOME/start-held" ]; do sleep 0.2; done
box
while IFS= read -r line; do
  # The bash of a Mac (3.2) refuses a fraction: it would take a long prompt line by line.
  pause=0.2; [ "${BASH_VERSINFO[0]}" -ge 4 ] || pause=1
  while IFS= read -r -t "$pause" more; do line=$more; done
  [ "$line" = /exit ] && exit 0
  clear; printf '%s\n' "$line" '✻ Working… (esc to interrupt)'; box; sleep 1; clear; printf '%s\n' "$line"; box
done
"#;

pub struct Home {
    /// Before `dir`: it ends the server and removes the folder.
    pub watch: Watch,
    pub dir: tempfile::TempDir,
    pub port: u16,
    /// What a test sets for every program it starts, as a shorter wait.
    pub env: Vec<(&'static str, &'static str)>,
}

impl Home {
    pub fn at(&self, at: &str) -> PathBuf {
        self.dir.path().join(at)
    }

    /// Nothing of the caller's: not its fleet, not its tmux.
    pub fn command(&self, program: &str) -> Command {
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
            // `setup` opens the board: never in the browser of whoever runs the tests (#3059),
            // and the same with a screen as without one.
            .env("BROWSER", bin.join("browser"))
            .envs(self.env.iter().copied())
            .current_dir(self.at("repo"));
        if program == "tmux" {
            c.args(["-L", "agent-fleet-default"]);
        }
        c
    }

    /// The addresses this home's programs gave the browser, in order.
    pub fn opened(&self) -> Vec<String> {
        let all = std::fs::read_to_string(self.at("opened")).unwrap_or_default();
        all.lines().map(Into::into).collect()
    }

    pub fn tmux_of_a_person(&self, args: &[&str]) -> String {
        // The last `-L` is the one tmux takes.
        let out = self
            .command("tmux")
            .args(["-L", "person"])
            .args(args)
            .output();
        String::from_utf8_lossy(&out.unwrap().stdout).into_owned()
    }

    pub fn agent_fleet(&self, args: &[&str]) -> (bool, String) {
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
    pub fn limit_load(&self, to: &str) {
        let file = self.at("cfg/fleet.toml");
        let machine = std::fs::read_to_string(&file).unwrap();
        let line = |l: &str| match l.starts_with("max_load_per_core") {
            true => format!("max_load_per_core = {to}"),
            false => l.to_string(),
        };
        let lines: Vec<String> = machine.lines().map(line).collect();
        // Renamed into place: a host that reads it meanwhile finds the old or the new one.
        let new = file.with_extension("new");
        std::fs::write(&new, lines.join("\n") + "\n").unwrap();
        std::fs::rename(&new, &file).unwrap();
    }

    pub fn setup(&self, more: &[&str]) -> Output {
        let setup = self
            .command(env!("CARGO_BIN_EXE_agent-fleet"))
            .args([
                "setup",
                "--program",
                "claude",
                "--port",
                &self.port.to_string(),
                "--agreed",
                "work-without-asking",
            ])
            .args(more)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        self.watch.process(setup.id());
        let out = setup.wait_with_output().unwrap();
        // #2773: what the hub itself said is in its pane, gone with this home once the test fails.
        if String::from_utf8_lossy(&out.stdout).contains("the hub does not answer") {
            eprintln!("{}", self.hub_evidence());
        }
        out
    }

    /// The text of every pane of the fleet's server, and what holds the hub's port.
    fn hub_evidence(&self) -> String {
        let run = |mut c: Command| match c.output() {
            Ok(o) => String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned(),
            Err(e) => format!("not run: {e}\n"),
        };
        let tmux = |args: &[&str]| {
            let mut c = self.command("tmux");
            c.args(args);
            run(c)
        };
        let format = "#{pane_id} #{window_name} #{pane_current_command}";
        let mut all = String::new();
        for pane in tmux(&["list-panes", "-a", "-F", format]).lines() {
            let id = pane.split(' ').next().unwrap_or_default();
            let text = tmux(&["capture-pane", "-p", "-J", "-S", "-", "-t", id]);
            all.push_str(&format!("--- pane {pane}\n{}\n", text.trim_end()));
        }
        let mut ss = Command::new("ss");
        ss.args(["-tanp", &format!("( sport = :{} )", self.port)]);
        format!("{all}--- sockets on port {}\n{}", self.port, run(ss))
    }
}

pub fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git").current_dir(dir).args(args).status();
    assert!(ok.unwrap().success(), "git {args:?}");
}

/// A port for the hub that the system gives to nobody by itself (it hands out 32768 and up): one
/// it gave and took back could be another test's, or an outgoing connection's, before the hub
/// listens there. Random, so two tests rarely try the same.
pub fn free_port() -> u16 {
    std::iter::repeat_with(|| {
        let mut b = [0; 2];
        getrandom::fill(&mut b).unwrap();
        20000 + u16::from_le_bytes(b) % 12000
    })
    .take(100)
    .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
    .expect("no free port from 20000 to 32000")
}

/// A HOME with the stand-ins, a repository and the machine file of a tmux machine; `None` with
/// no tmux here.
pub fn tmux_machine() -> Option<Home> {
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
    let port = free_port();
    let watch = Watch::new();
    watch.folder(dir.path());
    // What goes well may take as long as a slow machine needs: no test hangs on such a limit.
    let env = vec![("AGENT_FLEET_TEST_PATIENCE_S", "300")];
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
    let opened = home.at("opened");
    let browser = format!("#!/bin/sh\necho \"$1\" >>'{}'\n", opened.display());
    common::write_script(&home.at("bin/browser"), &browser);
    let repo = home.at("repo");
    // Its claude was told to trust the checkout, or `setup` would stop for the person.
    let trusted = serde_json::json!({ "projects": {
        repo.canonicalize().unwrap().to_string_lossy(): { "hasTrustDialogAccepted": true }
    }, "hasCompletedOnboarding": true});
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

/// Waits until `look` gives something.
pub fn soon<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(300);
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
    pub fn ends_when_empty(&self) -> String {
        let out = self
            .command("tmux")
            .args(["show-options", "-s", "-v", "exit-empty"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The pid of the host that this home's `setup` started.
    fn host_pid(&self) -> libc::pid_t {
        let record = std::fs::read(self.at("data/setup.json")).unwrap();
        let made: serde_json::Value = serde_json::from_slice(&record).unwrap();
        let host = made["panes"].as_array().unwrap().iter();
        host.filter(|p| p["role"] == "host")
            .find_map(|p| p["program"]["pid"].as_i64())
            .unwrap_or_else(|| panic!("{made}")) as libc::pid_t
    }

    /// Holds that host still: it keeps its lock and reports nothing. A test that fails before it
    /// ends the host leaves that to the watcher.
    pub fn stop_the_host(&self) {
        let pid = self.host_pid();
        self.watch.process(pid as u32);
        // SAFETY: the pid of the host that this test's own `setup` started.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    }

    /// Lets a host that was held still go on.
    pub fn let_the_host_go_on(&self) {
        // SAFETY: the pid of the host that this test's own `setup` started.
        assert_eq!(unsafe { libc::kill(self.host_pid(), libc::SIGCONT) }, 0);
    }

    /// Ends that host, and waits until it is gone.
    pub fn kill_the_host(&self) {
        let pid = self.host_pid();
        // SAFETY: the pid of the host that this test's own `setup` started.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        soon("the host ended", || {
            // SAFETY: signal 0 only asks whether the process is there.
            (unsafe { libc::kill(pid, 0) } != 0).then_some(())
        });
    }

    /// `setup --remove` typed in a terminal and answered with yes; what it said.
    pub fn remove_in_a_terminal(&self) -> String {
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

    /// The file that says since when this home has a fleet.
    pub fn since_file(&self) -> PathBuf {
        let data = match Path::new("/System/Library").exists() {
            true => "h/Library/Application Support/agent-fleet",
            false => "h/.local/share/agent-fleet",
        };
        self.at(data).join("fleet-since.json")
    }

    pub fn since(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.since_file()).unwrap()).unwrap()
    }

    /// The sessions of the fleet's tmux server, or `None` with no server.
    pub fn sessions(&self) -> Option<String> {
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
