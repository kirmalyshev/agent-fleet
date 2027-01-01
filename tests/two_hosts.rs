//! One task from the board with its agents on two hosts (#1643): a hub and two hosts of the
//! built binary, each host with its own name, data dir and tmux server, and a real spawn onto
//! each. Skipped without tmux, unless `AGENT_FLEET_REQUIRE_TMUX` is set (the Linux CI job), and
//! under `AGENT_FLEET_SKIP_TWO_HOSTS`, which CI sets on pull requests.

mod common;

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{HubSocket, Watch, write_script};
use serde_json::Value;

/// What a host takes for Claude Code: its input box, and a moment of work after each prompt.
const CLAUDE: &str = r#"#!/bin/bash
box() { printf '%s\n' '────────────────────' '❯ ' '────────────────────'; }
# A first message may name the brief's file (#3290): as the real one, it reads that file and
# keeps the line in its session file.
briefed() {
  case $1 in 'The file '*' is the brief the fleet gives you'*) ;; *) return 1 ;; esac
  brief=${1#The file }; brief=${brief%% is the brief the fleet gives you*}
  [ -r "$brief" ] || return 1
  sessions=${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(pwd -P | tr -c 'A-Za-z0-9\n' '-')
  mkdir -p "$sessions" && printf '{"type":"user","timestamp":"%s","message":{"role":"user","content":"%s"}}\n' \
    "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >>"$sessions/stand-in.jsonl"
}
for message; do :; done
turn() {
  clear; printf '%s\n' "$1" '✻ Working… (esc to interrupt)'; box; sleep 1; clear; printf '%s\n' "$1"; box
}
stty -echo; clear; box
briefed "$message" && turn "$message"
# A prompt of many lines is one turn: what follows the first line at once is part of it.
while IFS= read -r line; do
  # The bash of a Mac (3.2) refuses a fraction: it would take a long prompt line by line.
  pause=0.2; [ "${BASH_VERSINFO[0]}" -ge 4 ] || pause=1
  while IFS= read -r -t "$pause" more; do line=$more; done
  turn "$line"
done
"#;
/// The machine file of both hosts. The limits are off: the load and free space of the machine
/// running the tests are not what is under test.
const FLEET: &str = r#"mux = "tmux"
session = "s"
brief = "brief.md"
max_load_per_core = 100000.0
min_disk_free_gb = 0
min_memory_free_gb = 0
[profiles.sonnet]
kind = "claude"
prefix = "s-"
[[rules]]
profile = "sonnet"
[repos]
"#;
const BIN: &str = env!("CARGO_BIN_EXE_agent-fleet");
const ROOT: &str = "agent:alpha/s/coordinator";

struct Fleet {
    /// Ends the hub, the hosts and their tmux servers, and removes the folder: before `dir`.
    watch: Watch,
    dir: tempfile::TempDir,
    url: String,
    hosts: Vec<(&'static str, Child)>,
}

impl Fleet {
    fn start() -> Fleet {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["bin", "sh", "t", "hub"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        // A host knows an agent by its process's name. Linux takes a script's from its file, macOS
        // from the interpreter as the `#!` line spells it (#1940), so that is named `claude` too.
        let shell = dir.path().join("sh/claude");
        std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
        let script = CLAUDE.replacen("/bin/bash", &shell.to_string_lossy(), 1);
        write_script(&dir.path().join("bin/claude"), &script);
        let socket = HubSocket::new();
        let url = format!("http://{}", socket.addr);
        let watch = Watch::new();
        watch.folder(dir.path());
        let mut fleet = Fleet {
            watch,
            dir,
            url,
            hosts: Vec::new(),
        };
        let mut hub = fleet.command("hub");
        hub.args(["hub", "--listen", &socket.addr]);
        let log = fleet.log("hub");
        hub.stdout(Stdio::null()).stderr(log);
        let hub = socket.spawn(&mut hub, &fleet.watch);
        fleet.watch.keep(hub);
        // SAFETY: getuid only reads.
        let uid = unsafe { libc::getuid() };
        for host in ["alpha", "beta"] {
            let socket = format!("t/tmux-{uid}/agent-fleet-{}", fleet.instance(host));
            fleet.watch.tmux(&fleet.path(&socket));
            fleet.host(host);
        }
        // A spawn onto a host the hub has not heard from is refused as another instance's.
        fleet.until("both hosts report", |f| {
            let hosts = f.http("GET", "/state", "")["hosts"].clone();
            (!hosts["alpha"].is_null() && !hosts["beta"].is_null()).then_some(())
        });
        fleet
    }

    fn path(&self, at: &str) -> PathBuf {
        self.dir.path().join(at)
    }

    fn log(&self, name: &str) -> std::fs::File {
        std::fs::File::create(self.path(&format!("{name}.log"))).unwrap()
    }

    /// Unique to this run, so no tmux server or instance is another's. Short, as the folder `t`:
    /// a unix socket's path has at most 107 characters, and an agent's temp dir takes over half.
    fn instance(&self, host: &str) -> String {
        let run = self.dir.path().file_name().unwrap().to_string_lossy();
        format!("{}{}", &host[..1], run.trim_start_matches(".tmp"))
    }

    /// `agent-fleet` as `host` runs it: nothing of the caller's environment or folder reaches it.
    fn command(&self, host: &str) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .envs(self.env(host))
            .current_dir(self.dir.path())
            .args(["--instance", &self.instance(host)]);
        cmd
    }

    fn env(&self, host: &str) -> Vec<(&'static str, String)> {
        let at = |p: &str| self.path(p).display().to_string();
        // tmux may be outside these folders: Homebrew's on Apple Silicon is. Its folder is last,
        // so that it adds tmux and hides nothing.
        let tmux = std::env::var_os("PATH")
            .and_then(|p| std::env::split_paths(&p).find(|d| d.join("tmux").is_file()))
            .map_or_else(String::new, |d| format!(":{}", d.display()));
        let mut env = vec![
            (
                "PATH",
                format!("{}:/usr/local/bin:/usr/bin:/bin{tmux}", at("bin")),
            ),
            ("SHELL", "/bin/bash".into()),
            ("TERM", "xterm".into()),
            ("LANG", "C.UTF-8".into()),
            ("HOME", at(host)),
            ("AGENT_FLEET_CONFIG_DIR", at(&format!("{host}/cfg"))),
            ("TMUX_TMPDIR", at("t")),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ];
        // The hub's token is read by the test: named here, for each system keeps data elsewhere.
        if host == "hub" {
            env.push(("AGENT_FLEET_HOME", at("hub/data")));
        }
        env
    }

    /// Its panes start in the temp dir: a host takes the folder of an agent's pane for its tree.
    fn tmux(&self, host: &str, args: &[&str]) -> std::io::Result<String> {
        let out = Command::new("tmux")
            .env_clear()
            .envs(self.env(host))
            .current_dir(self.dir.path())
            .args(["-L", &format!("agent-fleet-{}", self.instance(host))])
            .args(["-f", "/dev/null"])
            .args(args)
            .output()?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Its config, a checkout of `o/r`, and the running host.
    fn host(&mut self, host: &'static str) {
        let shop = self.path(&format!("{host}/shop"));
        std::fs::create_dir_all(&shop).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=a@b",
                "-c",
                "user.name=a",
                "commit",
                "-qm",
                "i",
                "--allow-empty",
            ],
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        ] {
            let ok = Command::new("git").current_dir(&shop).args(args).status();
            assert!(ok.unwrap().success(), "git {args:?}");
        }
        self.run(host, &["init"]);
        std::fs::write(self.path(&format!("{host}/cfg/fleet.toml")), FLEET).unwrap();
        std::fs::write(
            self.path(&format!("{host}/cfg/brief.md")),
            "You are @@NAME@@.\n",
        )
        .unwrap();
        self.run(host, &["repo", "add", "o/r", shop.to_str().unwrap()]);
        let token = self.token_file();
        let mut cmd = self.command(host);
        cmd.args(["host", "--session", "s", "--host-name", host])
            .args(["--hub", &self.url, "--token-file"])
            .arg(token)
            .stdout(Stdio::null())
            .stderr(self.log(host));
        let child = cmd.spawn().unwrap();
        self.watch.process(child.id());
        self.hosts.push((host, child));
    }

    fn token_file(&self) -> PathBuf {
        self.path("hub/data/token")
    }

    fn token(&self) -> String {
        std::fs::read_to_string(self.token_file())
            .unwrap()
            .trim()
            .to_string()
    }

    /// A command that must work, within 90 s.
    fn run(&self, host: &str, args: &[&str]) -> String {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let out = self.path(&format!("out-{}", RUNS.fetch_add(1, Ordering::Relaxed)));
        let file = std::fs::File::create(&out).unwrap();
        let mut child = self
            .command(host)
            .args(args)
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(90);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > until {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{args:?} did not end:\n{}", self.logs());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let said = std::fs::read_to_string(&out).unwrap_or_default();
        assert!(status.success(), "{args:?}: {said}\n{}", self.logs());
        said
    }

    /// What the hub and hosts logged, for a failure.
    fn logs(&self) -> String {
        let mut said = String::new();
        for name in ["alpha", "beta", "hub"] {
            said += &format!("\n--- {name}\n");
            said += &std::fs::read_to_string(self.path(&format!("{name}.log"))).unwrap_or_default();
        }
        said
    }

    /// A command against the hub, as `who`.
    fn fleet(&self, who: &str, args: &[&str]) -> String {
        let token = self.token_file().display().to_string();
        let host = who.strip_prefix("agent:").and_then(|w| w.split('/').next());
        let host = host.unwrap();
        // Before a `tell`'s text, which takes every word after it.
        let flags = ["--as", who, "--hub", &self.url, "--token-file", &token];
        let at = 1 + usize::from(args[0] == "task");
        let mut all = args[..at].to_vec();
        all.extend(flags);
        all.extend(["--host-name", host]);
        all.extend(&args[at..]);
        self.run(host, &all)
    }

    /// The token and the request are this test's own: a small HTTP client is enough.
    fn http(&self, method: &str, path: &str, body: &str) -> Value {
        use std::io::{Read, Write};
        let addr = self.url.trim_start_matches("http://");
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        write!(
            c,
            "{method} {path} HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            self.token(),
            body.len()
        )
        .unwrap();
        let mut res = String::new();
        c.read_to_string(&mut res).unwrap();
        let (_, body) = res.split_once("\r\n\r\n").unwrap();
        serde_json::from_str(body).unwrap_or_else(|e| panic!("{path}: {e}: {res}"))
    }

    fn until<T>(&self, what: &str, mut seen: impl FnMut(&Fleet) -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(t) = seen(self) {
                return t;
            }
            assert!(
                Instant::now() < until,
                "never: {what}\n{}\n{}",
                self.http("GET", "/board", ""),
                self.logs()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The task as the Inbox lists it.
    fn given(&self, id: &str) -> Value {
        let board = self.http("GET", "/board", "");
        let sent = board["given"]["sent"].as_array().unwrap();
        sent.iter()
            .find(|t| t["id"] == id)
            .cloned()
            .unwrap_or_default()
    }

    /// A task sent from the board, by its press.
    fn send_task(&self, press: &str) -> String {
        let body =
            serde_json::json!({"press": press, "text": format!("split {press} over two machines")});
        let sent = self.http("POST", "/board/task", &body.to_string());
        sent["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{sent}"))
            .to_string()
    }

    /// `by` starts `name` on `host`; the agent's id.
    fn spawn(&self, by: &str, host: &str, name: &str, level: &str) -> String {
        self.fleet(
            by,
            &[
                "spawn",
                "o/r",
                "--title",
                name,
                "--name",
                name,
                "--host",
                host,
                "--profile",
                "sonnet",
                "--in-place",
                "--level",
                level,
            ],
        );
        let id = format!("agent:{host}/s/{name}");
        // `spawn` answers before the host's `agent.up` may be in: a `tell` needs the latter.
        self.until("the agent is up", |f| f.is_up(&id).then_some(()));
        id
    }

    fn is_up(&self, id: &str) -> bool {
        !self.http("GET", "/state", "")["agents"][id].is_null()
    }

    /// The root starts one agent on each host, both at once.
    fn spawn_on_both(&self, alpha: &str, beta: &str) -> (String, String) {
        std::thread::scope(|s| {
            let a = s.spawn(|| self.spawn(ROOT, "alpha", alpha, "implementer"));
            let b = self.spawn(ROOT, "beta", beta, "implementer");
            (a.join().unwrap(), b)
        })
    }

    fn finish(&self, agent: &str, name: &str) {
        self.fleet(agent, &["task", "done", &format!("task:r/{name}")]);
    }

    /// The task's outcome, and each linked agent as `(id, host)`.
    fn seen(&self, id: &str) -> (String, Vec<(String, String)>) {
        let task = self.given(id);
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let agents = task["agents"].as_array().cloned().unwrap_or_default();
        let mut agents: Vec<_> = agents
            .iter()
            .map(|a| (text(&a["id"]), text(&a["host"])))
            .collect();
        agents.sort();
        (text(&task["outcome"]), agents)
    }

    fn outcome_becomes(&self, id: &str, outcome: &str) {
        self.until(outcome, |f| (f.seen(id).0 == outcome).then_some(()));
    }

    /// The state of the task of `name`, to know its end was taken before the outcome is read.
    fn task_is_done(&self, name: &str) {
        self.until("the task's end", |f| {
            let board = f.http("GET", "/board", "");
            let task = &board["state"]["tasks"][format!("task:r/{name}")];
            (task["phase"]["kind"] == "finished").then_some(())
        });
    }
}

fn on(host: &str, name: &str) -> (String, String) {
    (format!("agent:{host}/s/{name}"), host.to_string())
}

/// The git lock on the worktree this test runs in; none in a main checkout or outside git.
fn lock_here() -> Option<String> {
    let out = Command::new("git")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "--path-format=absolute", "--git-path"])
        .arg("locked")
        .output()
        .ok()?;
    std::fs::read_to_string(String::from_utf8_lossy(&out.stdout).trim()).ok()
}

#[test]
fn a_board_task_is_followed_across_two_hosts() {
    let lock = lock_here();
    // CI sets it on pull requests: the test is slow, and runs on main.
    if std::env::var("AGENT_FLEET_SKIP_TWO_HOSTS").is_ok_and(|v| !v.is_empty()) {
        eprintln!("AGENT_FLEET_SKIP_TWO_HOSTS: skipped");
        return;
    }
    if Command::new("tmux").arg("-V").output().is_err() {
        assert!(
            std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
        );
        eprintln!("tmux unavailable: skipped");
        return;
    }
    let mut fleet = Fleet::start();

    // The coordinator: a window of alpha's own that the host takes for the fleet's.
    fleet
        .tmux(
            "alpha",
            &[
                "new-session",
                "-d",
                "-s",
                "s",
                "-x",
                "120",
                "-y",
                "40",
                "sleep 600",
            ],
        )
        .unwrap();
    let claude = fleet.path("bin/claude").display().to_string();
    let pane = fleet
        .tmux(
            "alpha",
            &[
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                "=s:",
                &claude,
            ],
        )
        .unwrap();
    fleet
        .tmux("alpha", &["set-option", "-w", "-t", &pane, "@fleet", "1"])
        .unwrap();
    fleet
        .tmux(
            "alpha",
            &[
                "set-option",
                "-p",
                "-t",
                &pane,
                "@fleet_name",
                "coordinator",
            ],
        )
        .unwrap();
    fleet.until("the coordinator is up", |f| f.is_up(ROOT).then_some(()));
    fleet.fleet(ROOT, &["role", ROOT, "root-coordinator"]);

    // One agent on each host, each sent its GO.
    let task = fleet.send_task("p1");
    let (a, b) = fleet.spawn_on_both("cart", "stock");
    for agent in [&a, &b] {
        fleet.fleet(ROOT, &["tell", agent, "GO", &task, "go"]);
    }
    fleet.until("both under the task, with their host", |f| {
        (f.seen(&task).1 == [on("alpha", "cart"), on("beta", "stock")]).then_some(())
    });
    fleet.finish(&a, "cart");
    fleet.task_is_done("cart");
    assert_eq!(fleet.seen(&task).0, "working", "one of two");
    fleet.finish(&b, "stock");
    fleet.outcome_becomes(&task, "done");

    // A lead on one host whose agent runs on the other: linked without a tell.
    let task = fleet.send_task("p2");
    let lead = fleet.spawn(ROOT, "alpha", "shop-lead", "domain-lead");
    fleet.fleet(ROOT, &["tell", &lead, "GO", &task, "go"]);
    let far = fleet.spawn(&lead, "beta", "payments", "implementer");
    fleet.until("the lead and its agent", |f| {
        (f.seen(&task).1 == [on("alpha", "shop-lead"), on("beta", "payments")]).then_some(())
    });
    fleet.finish(&far, "payments");
    fleet.task_is_done("payments");
    assert_eq!(
        fleet.seen(&task).0,
        "working",
        "the lead's own task is open"
    );
    fleet.finish(&lead, "shop-lead");
    fleet.outcome_becomes(&task, "done");

    // A host that is away: the task is not done for it.
    let task = fleet.send_task("p3");
    let (near, gone) = fleet.spawn_on_both("search", "export");
    for agent in [&near, &gone] {
        fleet.fleet(ROOT, &["tell", agent, "GO", &task, "go"]);
    }
    fleet.until("both under the third task", |f| {
        (f.seen(&task).1 == [on("alpha", "search"), on("beta", "export")]).then_some(())
    });
    let at = fleet.hosts.iter().position(|(n, _)| *n == "beta").unwrap();
    let (_, mut beta) = fleet.hosts.remove(at);
    beta.kill().unwrap();
    beta.wait().unwrap();
    fleet.tmux("beta", &["kill-server"]).unwrap();
    fleet.finish(&near, "search");
    fleet.task_is_done("search");
    assert_eq!(
        fleet.seen(&task).0,
        "working",
        "beta said nothing of export"
    );

    let after = lock_here();
    let ours = after.as_deref().is_some_and(|l| l.contains(":alpha/"));
    assert!(!ours || after == lock, "left on this worktree: {after:?}");
}
