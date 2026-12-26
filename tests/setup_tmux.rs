//! `agent-fleet setup` on a tmux machine, to a coordinator that is up: a real tmux, a HOME and a
//! server of its own, stand-ins for the agent program and `gh`.

#![cfg(unix)]

#[allow(dead_code)]
mod common;

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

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
  clear; printf '%s\n' "$line" '✻ Working… (esc to interrupt)'; box; sleep 1; clear; printf '%s\n' "$line"; box
done
"#;

/// Ends what a test started once this program is gone, however it ended: also by `SIGKILL`,
/// where no `drop` runs (#1901). It reads a pipe that only this program holds, so the pipe ends
/// when the program does. Each line is the `setup` running now, `0` for none.
const WATCH: &str = r#"
running=0
while read -r line; do running=$line; done
if [ "$running" != 0 ]; then kill -KILL "$running"; sleep 1; fi
# By the socket's whole path: with `-L`, tmux goes to `/tmp` when the folder is gone, and would
# end the server of a person's own fleet.
tmux -S "$1/t/tmux-$(id -u)/agent-fleet-default" kill-server
cd / && rm -rf -- "$1"
"#;

struct Home {
    dir: tempfile::TempDir,
    port: u16,
    watch: Option<Child>,
}

impl Drop for Home {
    /// The same end a stopped run gets: the pipe closes, and the watcher cleans up.
    fn drop(&mut self) {
        if let Some(mut watch) = self.watch.take() {
            drop(watch.stdin.take());
            let _ = watch.wait();
        }
    }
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
            .current_dir(self.at("repo"));
        if program == "tmux" {
            c.args(["-L", "agent-fleet-default"]);
        }
        c
    }

    /// A group of its own: what stops the test's whole group leaves the watcher to work.
    fn watch(&self) -> Child {
        self.command("sh")
            .args(["-c", WATCH, "watch"])
            .arg(self.dir.path())
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn running(&self, pid: u32) {
        let mut pipe = self.watch.as_ref().and_then(|w| w.stdin.as_ref()).unwrap();
        writeln!(pipe, "{pid}").unwrap();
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
        self.running(setup.id());
        let out = setup.wait_with_output().unwrap();
        self.running(0);
        out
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
    let mut home = Home {
        dir,
        port,
        watch: None,
    };
    for sub in ["bin", "sh", "h", "t", "cfg", "repo"] {
        std::fs::create_dir(home.at(sub)).unwrap();
    }
    home.watch = Some(home.watch());
    let shell = home.at("sh/claude");
    std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
    let claude = CLAUDE.replacen("SHELL", &shell.to_string_lossy(), 1);
    common::write_script(&home.at("bin/claude"), &claude);
    common::write_script(&home.at("bin/gh"), "#!/bin/sh\necho '[]'\n");
    let repo = home.at("repo");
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
fn setup_on_tmux_ends_with_a_coordinator_up() {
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

/// claude's trust question has no window to show in on tmux, so `setup` says what to do.
#[test]
fn an_untrusted_folder_stops_setup_on_tmux_before_the_coordinator() {
    let Some(home) = tmux_machine() else { return };
    // A claude that has run here and was never told to trust the checkout.
    std::fs::write(home.at("h/.claude.json"), "{}").unwrap();

    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{said}");
    let folder = home.at("repo").canonicalize().unwrap();
    for part in [
        "has not been told to trust",
        &folder.display().to_string(),
        "run `claude` there once",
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
}
