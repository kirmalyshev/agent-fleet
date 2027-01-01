//! `agent-fleet dev` against throwaway repositories: a dummy service, real process groups, ports
//! above 20000, a temporary data dir and claims directory.

#[allow(dead_code)]
mod common;
use common::ClosedHome as _;

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::{Watch, write_script};

struct Repo {
    /// Ends what `dev` started, also when the test is stopped hard: before `_tmp`.
    watch: Watch,
    _tmp: tempfile::TempDir,
    home: PathBuf,
    main: PathBuf,
    base: u16,
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        // Without the system's settings `tests/no-upkeep.gitconfig` is not read either.
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A base port whose three slot ports are all free, below the kernels' ephemeral ranges
/// (Linux 32768+, macOS 49152+): a port `bind(:0)` picked could have its neighbours taken by
/// any outgoing connection on a busy runner before the test listens on them (#770). Each call
/// takes the next three ports, so this binary's tests never share one.
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(u32::MAX);
    let start = std::process::id() % 4000 * 3;
    let _ = NEXT.compare_exchange(u32::MAX, start, Ordering::SeqCst, Ordering::SeqCst);
    loop {
        let p = 20000 + (NEXT.fetch_add(3, Ordering::SeqCst) % 12000) as u16;
        if (p..p + 3).all(|q| TcpListener::bind(("127.0.0.1", q)).is_ok()) {
            return p;
        }
    }
}

fn config(base: u16, health: &str, timeout: u32) -> String {
    format!(
        r#"[slots]
max = 3
step = 1
ports = {{ app = {base} }}

[env]
WHO = "w_{{id}}_{{slot}}"

[services.app]
run = "echo port $PORT; echo started > {{root}}/.started; exec sleep 60"
health = "{health}"
timeout = {timeout}
env = {{ PORT = "{{port.app}}" }}
url = "http://localhost:{{port.app}}"
"#
    )
}

fn repo(health: &str, timeout: u32) -> Repo {
    repo_with(health, timeout, "")
}

/// A repo whose dev.toml has `extra` after the usual service.
fn repo_with(health: &str, timeout: u32, extra: &str) -> Repo {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let main = tmp.path().join("main");
    fs::create_dir_all(main.join(".agent-fleet")).unwrap();
    let base = free_port();
    fs::write(
        main.join(".agent-fleet/dev.toml"),
        config(base, health, timeout) + extra,
    )
    .unwrap();
    fs::write(main.join(".gitignore"), ".started\n").unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["add", "."]);
    git(&main, &["commit", "-qm", "init"]);
    let watch = Watch::new();
    watch.folder(tmp.path());
    Repo {
        watch,
        _tmp: tmp,
        home,
        main,
        base,
    }
}

impl Repo {
    fn dev_cmd(&self, dir: &Path, args: &[&str]) -> Command {
        if matches!(args.first(), Some(&("up" | "restart"))) {
            let exe = Path::new(env!("CARGO_BIN_EXE_agent-fleet"));
            self.watch.dev(exe, dir, &self.home);
        }
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.arg("dev")
            .args(args)
            .current_dir(dir)
            .closed_home(&self.home)
            .env("AGENT_FLEET_HOME", self.home.join("data"))
            .env("AGENT_FLEET_DEV_SHARED", self.home.join("shared"))
            .env_remove("AGENT_FLEET_INSTANCE");
        c
    }

    fn dev(&self, dir: &Path, args: &[&str]) -> Output {
        self.output(&mut self.dev_cmd(dir, args))
    }

    /// As `Command::output`, the command named to the watcher: an `up` still under way when the
    /// test is stopped would go on starting services.
    fn output(&self, cmd: &mut Command) -> Output {
        let child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        self.watch.process(child.id());
        child.wait_with_output().unwrap()
    }

    fn ok(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.dev(dir, args);
        assert!(
            out.status.success(),
            "dev {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn info(&self, dir: &Path) -> serde_json::Value {
        serde_json::from_str(&self.ok(dir, &["info"])).unwrap()
    }

    fn worktree(&self, name: &str) -> PathBuf {
        let path = self.main.parent().unwrap().join(name);
        git(
            &self.main,
            &["worktree", "add", "-q", path.to_str().unwrap()],
        );
        path
    }
}

fn alive(pid: i64) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[test]
fn up_status_restart_down_of_a_dummy_service() {
    let r = repo("test -f {root}/.started", 20);
    let out = r.ok(&r.main, &["up", "--app"]);
    assert!(out.contains("app: healthy"), "{out}");
    assert!(
        out.contains(&format!("http://localhost:{}", r.base)),
        "{out}"
    );

    let info = r.info(&r.main);
    assert_eq!(info["slot"], 0);
    assert_eq!(info["env"]["WHO"], "w_main_0");
    let pid = info["services"]["app"]["pid"].as_i64().unwrap();
    assert!(alive(pid));
    let log = fs::read_to_string(info["services"]["app"]["log"].as_str().unwrap()).unwrap();
    assert!(log.contains(&format!("port {}", r.base)), "{log}");

    let status = r.ok(&r.main, &["status"]);
    assert!(
        status.contains("running") && status.contains("healthy"),
        "{status}"
    );
    assert!(!status.contains("env changed"), "{status}");

    // A changed [env] shows until the service restarts with it.
    let toml = r.main.join(".agent-fleet/dev.toml");
    let text = fs::read_to_string(&toml)
        .unwrap()
        .replace("w_{id}", "x_{id}");
    fs::write(&toml, text).unwrap();
    assert!(
        r.ok(&r.main, &["status"])
            .contains("env changed since start")
    );
    r.ok(&r.main, &["restart"]);
    let status = r.ok(&r.main, &["status"]);
    assert!(
        status.contains("running") && !status.contains("env changed"),
        "{status}"
    );
    let pid2 = r.info(&r.main)["services"]["app"]["pid"].as_i64().unwrap();
    assert_ne!(pid, pid2);
    assert!(!alive(pid));

    r.ok(&r.main, &["down"]);
    assert!(!alive(pid2));
    assert!(r.ok(&r.main, &["status"]).contains("stopped"));
    // The recorded set survives `down`: a bare restart brings the service back.
    r.ok(&r.main, &["restart"]);
    assert!(r.ok(&r.main, &["status"]).contains("running"));
    r.ok(&r.main, &["down"]);
}

#[test]
fn a_port_something_else_listens_on_is_refused() {
    let r = repo("true", 20);
    let _held = TcpListener::bind(("127.0.0.1", r.base)).unwrap();
    let out = r.dev(&r.main, &["up", "--app"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(&format!("port {} is in use", r.base)), "{err}");
    assert_eq!(r.info(&r.main)["services"]["app"]["running"], false);
}

#[test]
fn a_failed_health_check_prints_the_log_and_stops_the_service() {
    let r = repo("false", 1);
    let out = r.dev(&r.main, &["up", "--app"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not healthy after 1s"), "{err}");
    assert!(err.contains(&format!("port {}", r.base)), "{err}");
    assert_eq!(r.info(&r.main)["services"]["app"]["running"], false);
}

#[test]
fn a_failed_up_is_remembered_until_the_next_attempt_or_down() {
    let r = repo("false", 1);
    assert!(!r.dev(&r.main, &["up", "--app"]).status.success());
    let status = r.ok(&r.main, &["status"]);
    assert!(status.contains("failed"), "{status}");
    assert_eq!(r.info(&r.main)["services"]["app"]["running"], false);
    // `down` clears the record: the failed service is stopped, not running.
    r.ok(&r.main, &["down"]);
    assert!(r.ok(&r.main, &["status"]).contains("stopped"));
    // A fixed service starts again over the failed record: it is a new attempt,
    // not a refused `up` on a running one.
    let toml = r.main.join(".agent-fleet/dev.toml");
    let text = fs::read_to_string(&toml).unwrap().replace("false", "true");
    fs::write(&toml, text).unwrap();
    r.ok(&r.main, &["up", "--app"]);
    let status = r.ok(&r.main, &["status"]);
    assert!(
        status.contains("running") && status.contains("healthy"),
        "{status}"
    );
    r.ok(&r.main, &["down"]);
}

#[test]
fn a_killed_group_is_forgotten_and_up_starts_a_new_one() {
    let r = repo("test -f {root}/.started", 20);
    r.ok(&r.main, &["up", "--app"]);
    let pid = r.info(&r.main)["services"]["app"]["pid"].as_i64().unwrap();
    // The group dies by a stranger's hand: the next read drops the record.
    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
    let t = Instant::now();
    while alive(pid) && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(r.ok(&r.main, &["status"]).contains("stopped"));
    r.ok(&r.main, &["up", "--app"]);
    let pid2 = r.info(&r.main)["services"]["app"]["pid"].as_i64().unwrap();
    assert_ne!(pid, pid2);
    r.ok(&r.main, &["down"]);
}

#[test]
fn an_up_killed_mid_wait_leaves_a_starting_run_down_stops() {
    let r = repo("false", 60);
    let mut up = r.dev_cmd(&r.main, &["up", "--app"]).spawn().unwrap();
    r.watch.process(up.id());
    // The CLI dies in the health wait — after it recorded the run; the
    // service's own group survives it.
    let t = Instant::now();
    while r.info(&r.main)["services"]["app"]["phase"] != "starting"
        && t.elapsed() < Duration::from_secs(10)
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    up.kill().unwrap();
    up.wait().unwrap();
    let info = r.info(&r.main);
    assert_eq!(info["services"]["app"]["phase"], "starting");
    let pid = info["services"]["app"]["pid"].as_i64().unwrap();
    assert!(alive(pid));
    assert!(r.ok(&r.main, &["status"]).contains("starting"));
    r.ok(&r.main, &["down"]);
    assert!(!alive(pid));
}

#[test]
fn a_crash_interrupted_publish_is_healed_on_the_next_read() {
    let r = repo("true", 20);
    let a = r.worktree("wt-a");
    r.ok(&a, &["info"]);
    let uid = unsafe { libc::getuid() };
    let mine = r.home.join("shared").join(format!("{uid}.json"));
    // A claim written to slots.json whose publish never ran (a crash between
    // the two): the next read rewrites the shared view.
    fs::write(&mine, "[]").unwrap();
    r.ok(&a, &["info"]);
    let healed: Vec<u32> = serde_json::from_str(&fs::read_to_string(&mine).unwrap()).unwrap();
    assert_eq!(healed, [1], "the held slot is published again");
}

#[test]
fn worktrees_get_their_own_slots_and_ports() {
    let r = repo("true", 20);
    let a = r.worktree("wt-a");
    let b = r.worktree("wt-b");
    let (ia, ib) = (r.info(&a), r.info(&b));
    assert_eq!(
        (ia["slot"].as_u64(), ib["slot"].as_u64()),
        (Some(1), Some(2))
    );
    assert_eq!(ia["ports"]["app"].as_u64(), Some(u64::from(r.base) + 1));
    assert_eq!(ib["ports"]["app"].as_u64(), Some(u64::from(r.base) + 2));
    assert_eq!(ia["env"]["WHO"], "w_wt_a_1");
    // A slot is kept, and freed by --release for the next worktree.
    assert_eq!(r.info(&a)["slot"], 1);
    r.ok(&a, &["down", "--release"]);
    let c = r.worktree("wt-c");
    assert_eq!(r.info(&c)["slot"], 1);
    assert_eq!(r.info(&r.main)["slot"], 0);
    // Both run at once on their own ports.
    r.ok(&b, &["up", "--all"]);
    r.ok(&c, &["up", "app"]);
    assert_eq!(r.info(&b)["services"]["app"]["running"], true);
    assert_eq!(r.info(&c)["services"]["app"]["running"], true);
    r.ok(&b, &["down"]);
    assert_eq!(r.info(&c)["services"]["app"]["running"], true);
    r.ok(&c, &["down"]);
}

#[test]
fn test_runs_with_the_worktree_env_args_and_exit_code() {
    let r = repo_with(
        "true",
        20,
        r#"
[test.unit]
run = "echo T=$T W=$WHO"
env = { T = "{slot}" }

[test.fail]
run = "exit 3"
"#,
    );
    let a = r.worktree("wt-a");
    let out = r.ok(&a, &["test", "unit", "--x", "two words"]);
    assert_eq!(out.trim(), "T=1 W=w_wt_a_1 --x two words");
    assert_eq!(r.dev(&a, &["test", "fail"]).status.code(), Some(3));
    let err = r.dev(&a, &["test", "nope"]);
    assert!(String::from_utf8_lossy(&err.stderr).contains("it has: fail, unit"));
}

#[test]
fn db_reset_and_drop_refuse_a_name_someone_else_uses() {
    let r = repo_with(
        "true",
        20,
        r#"
[db]
name = "same"
setup = "touch {root}/.db"
reset = "echo reset {id}"
drop = "rm {root}/.db"
"#,
    );
    let a = r.worktree("wt-a");
    r.ok(&a, &["db", "setup"]);
    assert!(a.join(".db").exists());
    // Alone, the name is free.
    assert!(r.ok(&a, &["db", "reset"]).contains("reset wt_a"));
    // A second worktree with the same name: both refuse.
    let b = r.worktree("wt-b");
    r.ok(&b, &["info"]);
    let err = r.dev(&a, &["db", "reset"]);
    assert!(!err.status.success());
    let msg = String::from_utf8_lossy(&err.stderr);
    assert!(
        msg.contains("refusing to reset database same") && msg.contains("wt-b"),
        "{msg}"
    );
    assert!(!r.dev(&b, &["db", "drop"]).status.success());
    // Released, wt-b no longer counts; another user's published name does.
    r.ok(&b, &["down", "--release"]);
    r.ok(&a, &["db", "reset"]);
    let other = r.home.join("shared/4000000000.dbs.json");
    fs::write(&other, r#"["same"]"#).unwrap();
    let msg = String::from_utf8_lossy(&r.dev(&a, &["db", "drop"]).stderr).into_owned();
    assert!(msg.contains("uid 4000000000"), "{msg}");
    fs::remove_file(&other).unwrap();
    // drop runs the command, then frees the slot like `down --release`.
    r.ok(&a, &["up", "app"]);
    let pid = r.info(&a)["services"]["app"]["pid"].as_i64().unwrap();
    let out = r.ok(&a, &["db", "drop"]);
    assert!(out.contains("released slot 1"), "{out}");
    assert!(!a.join(".db").exists());
    assert!(!alive(pid));
    let mine: Vec<String> = fs::read_dir(r.home.join("shared"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".dbs.json"))
        .flat_map(|e| serde_json::from_slice::<Vec<String>>(&fs::read(e.path()).unwrap()).unwrap())
        .collect();
    assert!(mine.is_empty(), "{mine:?}");
}

/// #2395: the watcher's `dev down` gets the test's folders outright, and runs nothing once one
/// is gone.
#[test]
fn the_watcher_runs_no_dev_down_once_a_folder_of_its_own_is_gone() {
    let t = tempfile::tempdir().unwrap();
    let (exe, ran) = (t.path().join("exe"), t.path().join("ran"));
    let script = format!(
        "#!/bin/sh\necho \"$HOME $AGENT_FLEET_HOME $AGENT_FLEET_DEV_SHARED $(pwd) $*\" >>'{}'\n",
        ran.display()
    );
    write_script(&exe, &script);
    let (repo, home) = (t.path().join("repo"), t.path().join("home"));
    for gone in [Some(&repo), Some(&home), Some(&home.join("data")), None] {
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(home.join("data")).unwrap();
        if let Some(gone) = gone {
            fs::remove_dir_all(gone).unwrap();
        }
        let watch = Watch::new();
        watch.dev(&exe, &repo, &home);
        drop(watch);
    }
    let (home, repo) = (home.display(), repo.display());
    let want = format!("{home} {home}/data {home}/shared {repo} dev down --release\n");
    assert_eq!(
        fs::read_to_string(ran).unwrap(),
        want,
        "once, with all there"
    );
}

/// #1440: this repository's own dev.toml, with the binary under test for the built one. The host
/// is a scratch host on a tmux server of its own, and `down --release` leaves none of it.
#[test]
fn this_repositorys_hub_and_host_come_up_and_leave_nothing() {
    up_and_down_leave_nothing(false);
}

/// A host that does not answer TERM must not use up the grace: the folder and the tmux server go.
#[test]
fn a_hung_host_of_this_repository_leaves_nothing_either() {
    up_and_down_leave_nothing(true);
}

fn up_and_down_leave_nothing(hung: bool) {
    if Command::new("tmux").arg("-V").output().is_err() {
        assert!(
            std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
        );
        eprintln!("tmux unavailable: skipped");
        return;
    }
    let r = repo("true", 20);
    let own = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/.agent-fleet/dev.toml"
    ))
    .unwrap();
    let toml = own
        .replace("cargo build -q", "true")
        .replace(
            "{root}/target/debug/agent-fleet",
            env!("CARGO_BIN_EXE_agent-fleet"),
        )
        .replace("hub = 17710", &format!("hub = {}", r.base));
    fs::write(r.main.join(".agent-fleet/dev.toml"), toml).unwrap();
    // What a pane of the live fleet carries must not reach it.
    let up = r.output(
        r.dev_cmd(&r.main, &["up", "hub", "host"])
            .env("HERDR_SOCKET_PATH", "/nonexistent/live.sock")
            .env("HERDR_SESSION", "live"),
    );
    let said = String::from_utf8_lossy(&up.stderr).into_owned();
    let info = r.info(&r.main);
    let log =
        fs::read_to_string(info["services"]["host"]["log"].as_str().unwrap()).unwrap_or_default();
    // The host names its folder in the line that says it is a scratch one.
    let dir = log
        .split_once("its data dir ")
        .and_then(|(_, l)| l.split_once(" is inside "))
        .map(|(d, _)| PathBuf::from(d));
    let pids: Vec<i64> = ["hub", "host"]
        .iter()
        .filter_map(|s| info["services"][s]["pid"].as_i64())
        .collect();
    // A session on the host's server, as a spawned agent's pane.
    let server = format!("agent-fleet-dev-{}", info["id"].as_str().unwrap());
    let pane = dir.as_ref().map(|d| {
        // SAFETY: getuid only reads.
        let uid = unsafe { libc::getuid() };
        r.watch.tmux(&d.join(format!("tmux-{uid}/{server}")));
        let out = Command::new("tmux")
            .args(["-L", &server, "-f", "/dev/null", "new-session", "-d", "-P"])
            .args(["-F", "#{pid} #{pane_pid}", "sleep 60"])
            .env("TMUX_TMPDIR", d)
            .env_remove("TMUX")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    });
    // The host is the one child of the service's shell. Stopped, it takes no TERM.
    let host = pids.last().and_then(|sh| {
        let out = Command::new("pgrep")
            .args(["-P", &sh.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    });
    if let (true, Some(host)) = (hung, host) {
        // SAFETY: kill only sends a signal, to the host this test started.
        unsafe { libc::kill(host, libc::SIGSTOP) };
    }
    let down = r.ok(&r.main, &["down", "--release"]);

    assert!(host.is_some());
    assert!(up.status.success(), "{said}\n{log}");
    let dir = dir.unwrap();
    assert!(!dir.exists(), "{down}\n{log}");
    assert_eq!(pids.len(), 2);
    let panes: Vec<i64> = pane
        .unwrap()
        .split(' ')
        .map(|p| p.parse().unwrap())
        .collect();
    assert_eq!(panes.len(), 2);
    let until = Instant::now() + Duration::from_secs(10);
    for pid in pids.into_iter().chain(panes).chain(host.map(i64::from)) {
        while alive(pid) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(pid), "{pid} still runs: {down}");
    }
    assert!(!r.home.join("data/dev/0-main").exists());
}
