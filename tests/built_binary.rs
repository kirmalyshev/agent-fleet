//! The built `agent-fleet` binary, run as the hub's follow check runs it.

mod common;
use common::ClosedHome as _;

use common::{HubSocket, Watch, write_script};
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(args)
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env_remove("AGENT_FLEET_INSTANCE")
        .output()
        .unwrap()
}

fn git_head() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A hub log with `rows` events: (id, type, json).
fn log(path: &Path, rows: &[(&str, &str, &str)]) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
         type TEXT NOT NULL, json TEXT NOT NULL, at INTEGER);
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
    .unwrap();
    for (id, ty, json) in rows {
        conn.execute(
            "INSERT INTO events (id, type, json) VALUES (?1, ?2, ?3)",
            [id, ty, json],
        )
        .unwrap();
    }
}

#[test]
fn version_names_the_commit_the_binary_was_built_from() {
    let home = tempfile::tempdir().unwrap();
    let out = run(home.path(), &["--version"]);
    assert!(out.status.success());
    let says = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let words: Vec<&str> = says.split_whitespace().collect();
    assert_eq!(words[0], "agent-fleet", "{says}");
    // What `build.rs` named: at a tagged commit the tag, not `Cargo.toml`. A tag added later
    // does not run it again, so both still say the same.
    assert_eq!(words[1], env!("AGENT_FLEET_VERSION_NAME"), "{says}");
    match git_head() {
        // Built in a checkout: the last word is the commit the hub's follow check reads.
        Some(_) => {
            assert_eq!(words.len(), 3, "{says}");
            assert_eq!(words[2].len(), 40, "{says}");
            assert!(words[2].chars().all(|c| c.is_ascii_hexdigit()), "{says}");
        }
        None => assert_eq!(words.len(), 2, "no git: no commit: {says}"),
    }
}

#[test]
fn hub_check_passes_a_log_it_can_fold_and_fails_one_it_cannot_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("hub.db");
    log(&db, &[]);
    let before = std::fs::read(&db).unwrap();
    let out = run(
        dir.path(),
        &["hub", "--check", "--db", db.to_str().unwrap()],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok: 0 events");
    assert_eq!(
        std::fs::read(&db).unwrap(),
        before,
        "read-only: the log is untouched"
    );

    // An event of a type this binary does not know: the hub would refuse to start.
    let future = r#"{"id":"01J0000000000000000000000A","v":1,"type":"future.thing","ts":"2026-11-16T12:00:00Z","actor":{"kind":"agent","id":"agent:h/s/a"},"project":"p","data":{}}"#;
    let bad = dir.path().join("bad.db");
    log(
        &bad,
        &[("01J0000000000000000000000A", "future.thing", future)],
    );
    let out = run(
        dir.path(),
        &["hub", "--check", "--db", bad.to_str().unwrap()],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot read"), "{err}");

    // No log: not created.
    let none = dir.path().join("none.db");
    let out = run(
        dir.path(),
        &["hub", "--check", "--db", none.to_str().unwrap()],
    );
    assert!(!out.status.success());
    assert!(!none.exists(), "a check never creates the log");
}

const TASK: &str = r#"{"id":"01J0000000000000000000000B","v":1,"type":"task.created","ts":"2026-11-16T12:00:00Z","actor":{"kind":"agent","id":"agent:h/s/a"},"project":"p","task":"task:p/1","data":{"title":"t"}}"#;

#[test]
fn hub_check_reads_a_log_a_live_hub_holds_open_in_wal_mode() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("hub.db");
    // As the hub keeps it: WAL, a connection open, the event still in the -wal file.
    let live = rusqlite::Connection::open(&db).unwrap();
    live.pragma_update(None, "journal_mode", "WAL").unwrap();
    live.execute_batch(
        "CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
         type TEXT NOT NULL, json TEXT NOT NULL, at INTEGER);
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
    .unwrap();
    live.execute(
        "INSERT INTO events (id, type, json) VALUES (?1, 'task.created', ?2)",
        ["01J0000000000000000000000B", TASK],
    )
    .unwrap();
    let out = run(
        dir.path(),
        &["hub", "--check", "--db", db.to_str().unwrap()],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok: 1 events");
    drop(live);
}

#[test]
fn hub_check_reads_a_log_from_a_build_before_the_at_column_and_refuses_garbage() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.db");
    let conn = rusqlite::Connection::open(&old).unwrap();
    conn.execute_batch(
        "CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
         type TEXT NOT NULL, json TEXT NOT NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (id, type, json) VALUES (?1, 'task.created', ?2)",
        ["01J0000000000000000000000B", TASK],
    )
    .unwrap();
    drop(conn);
    let out = run(
        dir.path(),
        &["hub", "--check", "--db", old.to_str().unwrap()],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok: 1 events");

    let junk = dir.path().join("junk.db");
    std::fs::write(
        &junk,
        "this is not a database, but it is long enough to be read as one ".repeat(40),
    )
    .unwrap();
    let out = run(
        dir.path(),
        &["hub", "--check", "--db", junk.to_str().unwrap()],
    );
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).trim().is_empty());
}

#[test]
fn coordinator_claude_execs_claude_with_the_prompt_and_refuses_unknown_programs() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let fake = bin.join("claude");
    let dump = home.path().join("argv");
    write_script(
        &fake,
        &format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n", dump.display()),
    );
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let go = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .args(args)
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("PATH", &path)
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_CONFIG_DIR")
            .output()
            .unwrap()
    };
    assert!(go(&["init"]).status.success());
    assert!(go(&["coordinator", "claude"]).status.success());
    let argv = std::fs::read_to_string(&dump).unwrap();
    let mut lines = argv.lines();
    // The session is named `coordinator` (#466).
    assert_eq!(lines.next(), Some("--name"), "{argv}");
    assert_eq!(lines.next(), Some("coordinator"), "{argv}");
    assert_eq!(lines.next(), Some("--append-system-prompt-file"), "{argv}");
    let prompt = std::fs::read_to_string(lines.next().unwrap()).unwrap();
    assert!(prompt.contains("name: coordinator") && prompt.contains("root-coordinator"));
    // Lean (#1162): the fleet's settings file, no user config, no MCP servers; opening last.
    let rest: Vec<&str> = lines.collect();
    for flag in [
        "--setting-sources",
        "--settings",
        "--no-chrome",
        "--strict-mcp-config",
        "--mcp-config",
    ] {
        assert!(rest.contains(&flag), "{flag}: {argv}");
    }
    assert!(
        rest.len() > 1 && !rest.last().unwrap().starts_with("--"),
        "{argv}"
    );
    let out = go(&["coordinator", "codex"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not supported"));
    assert!(!go(&["coordinator", "--pane", "p1"]).status.success());
}

/// #1419: `init` ends at the web board; #1692: with how to reach one on a server.
#[test]
fn init_brings_the_person_to_the_web_board() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data");
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .arg("init")
        .closed_home(home.path())
        .env("AGENT_FLEET_CONFIG_DIR", home.path().join("config"))
        .env("AGENT_FLEET_HOME", &data)
        .env_remove("AGENT_FLEET_TOKEN_FILE")
        .env_remove("AGENT_FLEET_INSTANCE")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    for want in ["agent-fleet ui", "agent-fleet ui --url", "Inbox", "Panes"] {
        assert!(text.contains(want), "{want}: {text}");
    }
    for want in ["The hub on your own server", "Remote SSH", "`ssh -N`"] {
        assert!(text.contains(want), "{want}: {text}");
    }
    assert!(!data.exists(), "init made a data dir");
}

/// A hub that answers every request with `status` and `body`.
fn hub_answering(status: &'static str, body: &'static str) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

/// #1692: over ssh `ui` runs `$BROWSER` (an editor's helper), and without one, or when it fails,
/// prints the tunnel. A pipe never gets the token.
#[test]
fn ui_over_ssh_runs_browser_or_prints_the_tunnel() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let opened = dir.join("opened");
    let opener = dir.join("opener");
    write_script(
        &opener,
        &format!("#!/bin/sh\nprintf %s \"$1\" > '{}'\n", opened.display()),
    );
    let token = dir.join("token");
    std::fs::write(&token, "s3cret\n").unwrap();
    let code = hub_answering("200 OK", r#"{"code":"0123456789abcdef"}"#);
    let older = hub_answering("404 Not Found", "");
    let command = |hub: &str, browser: Option<&std::path::Path>, instance: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        cmd.arg("ui")
            .closed_home(dir)
            .env("AGENT_FLEET_HOME", dir.join("data"))
            .env("AGENT_FLEET_TOKEN_FILE", &token)
            .env("AGENT_FLEET_HUB", hub)
            .env("SSH_CONNECTION", "198.51.100.4 5000 203.0.113.7 2222")
            .env("USER", "me")
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("TMUX")
            .env_remove("BROWSER")
            // Whoever runs the tests may be an agent: `--link` looks.
            .env_remove("HERDR_ENV")
            .env_remove("AGENT_FLEET_AGENT")
            .env_remove("T3CODE_THREAD_ID");
        if let Some(b) = browser {
            cmd.env("BROWSER", b);
        }
        if let Some(name) = instance {
            cmd.args(["--instance", name]);
        }
        cmd
    };
    let ui = |hub: &str, browser: Option<&std::path::Path>| {
        let out = command(hub, browser, None).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };

    // The opener's arguments, which every local user can read, hold a one-time code (#2170).
    // A hub older than the codes gets the token there, as before.
    for (hub, fragment) in [(&code, "code=0123456789abcdef"), (&older, "token=s3cret")] {
        let text = ui(hub, Some(&opener));
        assert_eq!(
            std::fs::read_to_string(&opened).unwrap(),
            format!("{hub}/#{fragment}")
        );
        assert!(
            !text.contains("s3cret") && !text.contains("ssh -N"),
            "{text}"
        );
    }

    // Any other failure to get a code ends `ui`: what is wrong, the next step, and no token.
    let refused = hub_answering("401 Unauthorized", r#"{"error":"no"}"#);
    let scoped = hub_answering("403 Forbidden", r#"{"error":"no"}"#);
    // Bound and closed: nothing listens there. A listener that stays open takes the connection and
    // never answers, and `ui` waits its 30 s for each such call.
    let gone = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    for (hub, instance, want) in [
        (&gone, None, "does not answer: run `agent-fleet setup`"),
        (
            &gone,
            Some("work"),
            "run `agent-fleet --instance work setup`",
        ),
        (&refused, None, "this token file is not this hub's"),
        (&scoped, None, "only the operator's token"),
    ] {
        std::fs::remove_file(&opened).ok();
        let out = command(hub, Some(&opener), instance).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        let said = String::from_utf8_lossy(&out.stderr) + String::from_utf8_lossy(&out.stdout);
        assert!(said.contains(want), "{want}: {said}");
        assert!(!said.contains("s3cret"), "{said}");
        assert!(!opened.exists(), "{want}: the browser was run");
    }

    // `--link` prints a code and no token; a hub older than the codes gets no address at all.
    let link = |hub: &str| {
        let mut cmd = command(hub, None, None);
        cmd.arg("--link");
        cmd
    };
    let out = link(&code).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        said.contains(&format!("{code}/#code=0123456789abcdef\n")),
        "{said}"
    );
    assert!(!said.contains("s3cret"), "{said}");
    let out = link(&older).output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stderr) + String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("older than sign-in links"), "{said}");
    assert!(!said.contains("s3cret"), "{said}");

    // In T3 Code an agent has no identity in its environment: its thread in the fleet's ledger
    // refuses it.
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::write(
        dir.join("data/t3code-ledger.json"),
        r#"{"entries":[{"key":"k","name":"worker","life":{"state":"open","thread":"th-1"}}]}"#,
    )
    .unwrap();
    for (thread, refused) in [("th-1", true), ("th-of-a-person", false)] {
        let out = link(&code)
            .env("T3CODE_THREAD_ID", thread)
            .output()
            .unwrap();
        assert_eq!(!out.status.success(), refused, "{thread}: {out:?}");
    }
    // Through `run` its job is still the agent's thread's: no sign-in address either (#2227).
    let through = link(&code);
    let args: Vec<_> = through.get_args().map(ToOwned::to_owned).collect();
    let mut run = Command::new(through.get_program());
    run.args(["run", "--heavy", "--", env!("CARGO_BIN_EXE_agent-fleet")])
        .args(args);
    for (key, value) in through.get_envs() {
        match value {
            Some(v) => run.env(key, v),
            None => run.env_remove(key),
        };
    }
    let out = run.env("T3CODE_THREAD_ID", "th-1").output().unwrap();
    assert!(!out.status.success(), "{out:?}");

    for browser in [None, Some(std::path::Path::new("false"))] {
        let text = ui(&code, browser);
        assert!(text.contains("-p 2222 me@203.0.113.7"), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
    }
}

/// #1692: a server with no screen and no `SSH_CONNECTION` (herdr run as a service).
#[cfg(target_os = "linux")]
#[test]
fn ui_on_a_server_with_no_screen_prints_the_tunnel() {
    let home = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
    cmd.arg("ui")
        .closed_home(home.path())
        .env("AGENT_FLEET_HOME", home.path().join("data"))
        .env("AGENT_FLEET_HUB", "http://127.0.0.1:7799")
        .env("USER", "me");
    for name in [
        "AGENT_FLEET_INSTANCE",
        "AGENT_FLEET_TOKEN_FILE",
        "SSH_CONNECTION",
        "TMUX",
        "BROWSER",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "WSL_DISTRO_NAME",
    ] {
        cmd.env_remove(name);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("me@<the address you ssh to>"), "{text}");
}

#[test]
fn coordinator_omp_execs_with_the_layered_prompt_as_one_argument_and_no_claude_flags() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    write_script(&dir.join("omp"), "#!/bin/sh\nprintf '%s\\000' \"$@\"\n");
    let go = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        for (k, _) in std::env::vars()
            .filter(|(k, _)| k.starts_with("AGENT_FLEET_") || k.starts_with("HERDR_"))
        {
            cmd.env_remove(k);
        }
        cmd.args(args)
            .closed_home(dir)
            .env("AGENT_FLEET_CONFIG_DIR", dir)
            .env("PATH", dir)
            .output()
            .unwrap()
    };
    let init = go(&["init"]);
    assert!(init.status.success(), "{init:?}");
    let config = dir.join("fleet.toml");
    let src = std::fs::read_to_string(&config).unwrap();
    let fleet: toml::Table = toml::from_str(&src).unwrap();
    assert_eq!(fleet["profiles"]["omp"]["kind"].as_str(), Some("omp"));
    assert_eq!(fleet["profiles"].as_table().unwrap().len(), 1);
    std::fs::write(&config, format!("{src}\n[coordinator]\nmodel = \"opus\"\n")).unwrap();
    std::fs::write(dir.join("coordinator.md"), "First line\n`quoted` '$HOME'").unwrap();
    let printed = go(&["coordinator"]);
    assert!(printed.status.success(), "{printed:?}");
    let prompt = String::from_utf8(printed.stdout).unwrap();
    assert!(prompt.contains("Connected repositories"));
    let out = go(&["coordinator", "omp"]);
    assert!(out.status.success(), "{out:?}");
    let argv = String::from_utf8(out.stdout).unwrap();
    let mut args = argv.split_terminator('\0');
    assert_eq!(args.next(), Some("--append-system-prompt"));
    assert_eq!(args.next(), Some(prompt.as_str()));
    let opening = args.next().unwrap();
    assert!(opening.contains("agent-fleet role me root-coordinator"));
    assert!(opening.contains("agent-fleet repo ls"));
    assert_eq!(args.next(), None);
    assert!(!dir.join("coordinator-prompt.md").exists());

    let refused = go(&["coordinator", "omp", "--pane", "p1"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--pane is not supported"));
    assert!(!dir.join("coordinator-prompt.md").exists());
}

/// One HTTP exchange with the hub: (status line, body).
fn http(addr: &str, method: &str, token: &str, body: &str) -> (String, String) {
    let path = if method == "GET" { "state" } else { "events" };
    exchange(addr, method, path, token, body)
}

fn post(addr: &str, path: &str, token: &str, body: &str) -> (String, String) {
    exchange(addr, "POST", path, token, body)
}

fn exchange(addr: &str, method: &str, path: &str, token: &str, body: &str) -> (String, String) {
    use std::io::{Read, Write};
    let mut c = std::net::TcpStream::connect(addr).unwrap();
    write!(
        c,
        "{method} /{path} HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut res = String::new();
    c.read_to_string(&mut res).unwrap();
    let (head, body) = res.split_once("\r\n\r\n").unwrap();
    (head.lines().next().unwrap().into(), body.into())
}

/// A retire on the agent's own host, by a CLI holding an agent-scoped token: the log gets the
/// request from the agent and the result from the host, which alone may write it (#546).
#[test]
fn a_local_retire_with_an_agent_token_is_asked_and_answered_through_the_hub() {
    local_retire(Case::Local);
}

/// #1390: a retire of another host's agent is queued and the command returns, before any
/// answer; `--result` reads it later.
#[test]
fn a_retire_for_another_host_returns_at_once_and_its_result_is_read_later() {
    local_retire(Case::OtherHost);
}

/// #1390: `--result` of a retire the host refused fails and says why.
#[test]
fn the_result_of_a_refused_retire_fails() {
    local_retire(Case::OtherHostRefused);
}

/// The host is down: nothing is asked and the CLI says how to restart it, at once.
#[test]
fn a_retire_on_a_host_not_heard_from_fails_at_once() {
    local_retire(Case::Unheard);
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Local,
    Unheard,
    OtherHost,
    OtherHostRefused,
    /// The card goes the whole way through the hub, not into its db.
    Card,
}

fn local_retire(case: Case) {
    let host_heard = case != Case::Unheard;
    let far = matches!(case, Case::OtherHost | Case::OtherHostRefused);
    use std::time::{Duration, Instant};
    let home = tempfile::tempdir().unwrap();
    let watch = Watch::new();
    watch.folder(home.path());
    let h = home.path();
    let agent = "agent:h/s/t-1";
    // Dated now: a fresh host.health ages a month-old spawn record out of the fold.
    let now = chrono::Utc::now().to_rfc3339();
    let row = |id: &str, ty: &str, actor: &str, data: &str, re: &str| {
        format!(
            r#"{{"id":"{id}","v":1,"type":"{ty}","ts":"{now}","actor":{{"kind":"{}","id":"{actor}"}},"project":"p",{re}"data":{data}}}"#,
            actor.split(':').next().unwrap()
        )
    };
    let (req, res) = ("01J0000000000000000000000C", "01J0000000000000000000000D");
    let spawn = row(
        req,
        "spawn.requested",
        "agent:h/s/me",
        &format!(
            r#"{{"name":"t-1","agent":"{agent}","host":"h","session":"s","repo":"o/r","branch":"b","profile":"p","brief":"x","why":"t"}}"#
        ),
        "",
    );
    let spawned = row(
        res,
        "spawn.result",
        "host:h",
        &format!(r#"{{"agent":"{agent}","ok":true}}"#),
        &format!(r#""re":"{req}","#),
    );
    // The person's yes an agent needs (#2674): the card `ask retire` raises, pressed.
    let card = "01J0000000000000000000000Q";
    let asked = row(
        card,
        "ask.raised",
        "agent:h/s/me",
        &format!(
            r#"{{"question":"Retire {agent}?","options":["yes","no"],"cause":"retire:{agent}"}}"#
        ),
        "",
    );
    let pressed = "01J0000000000000000000000J";
    let yes = row(
        pressed,
        "ask.answered",
        "human:board",
        r#"{"answer":"yes","approve":false,"msg":"01J0000000000000000000000K"}"#,
        &format!(r#""re":"{card}","#),
    );
    let db = h.join("hub.db");
    // The board shows a card of an agent with a role only.
    let role = "01J0000000000000000000000M";
    let declared = row(
        role,
        "agent.role",
        "agent:h/s/me",
        r#"{"agent":"agent:h/s/me","level":"domain-lead"}"#,
        "",
    );
    let rows: [(&str, &str, &str); 5] = [
        (req, "spawn.requested", &spawn),
        (res, "spawn.result", &spawned),
        (role, "agent.role", &declared),
        (card, "ask.raised", &asked),
        (pressed, "ask.answered", &yes),
    ];
    // The card of the whole way is raised through the hub instead.
    log(&db, &rows[..if case == Case::Card { 3 } else { 5 }]);
    if host_heard {
        let health = row(
            "01J0000000000000000000000F",
            "host.health",
            "host:h",
            r#"{"host":"h","disk_free":1,"disk_total":1,"agents":1}"#,
            "",
        );
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO events (id, type, json) VALUES (?1, 'host.health', ?2)",
            ["01J0000000000000000000000F", &health],
        )
        .unwrap();
    }
    let token = h.join("agent-token");
    let minted = run(
        h,
        &["mint-token", "agent:h", "--out", token.to_str().unwrap()],
    );
    assert!(minted.status.success(), "{minted:?}");
    let sock = HubSocket::new();
    let addr = sock.addr.clone();
    let command = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.args(args)
            .env("HOME", h)
            .env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        c
    };
    let spawn_bin = |args: &[&str]| command(args).spawn().unwrap();
    let host_token = h.join("host-token");
    watch.keep(sock.spawn(
        &mut command(&[
            "--token-file",
            host_token.to_str().unwrap(),
            "hub",
            "--listen",
            &addr,
            "--db",
            db.to_str().unwrap(),
        ]),
        &watch,
    ));
    let until = Instant::now() + Duration::from_secs(30);
    while std::net::TcpStream::connect(&addr).is_err() {
        assert!(Instant::now() < until, "the hub did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let shared = std::fs::read_to_string(&host_token).unwrap();
    let url = format!("http://{addr}");
    let caller = if far { "far" } else { "h" };
    let cli_of = |args: &[&str]| {
        let mut all = vec!["--hub", &url, "--token-file", token.to_str().unwrap()];
        all.extend(["--host-name", caller, "--as", "agent:h/s/me", "retire"]);
        all.extend(args);
        spawn_bin(&all)
    };
    let name = if far { agent } else { "t-1" };
    let mut raised = None;
    if case == Case::Card {
        let ask = |_| {
            let mut all = vec!["--hub", &url, "--token-file", token.to_str().unwrap()];
            all.extend(["--host-name", caller, "--as", "agent:h/s/me"]);
            all.extend(["ask", "retire", agent, "its seat is needed"]);
            let out = spawn_bin(&all).wait_with_output().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let first = ask(1);
        // `ask` prints the event it wrote, then its own line.
        let id = first.split("asked: ").nth(1).unwrap();
        let id = id.split(';').next().unwrap().to_string();
        let again = ask(2);
        assert!(
            again.starts_with(&format!("already asked: {id};")),
            "{again}"
        );
        let press = format!(r#"{{"ask":"{id}","answer":"yes","approve":false}}"#);
        let pressed = post(&addr, "board/answer", shared.trim(), &press);
        assert!(pressed.0.contains("200"), "{pressed:?}");
        raised = Some(id);
    }
    let card = raised.as_deref().unwrap_or(card);
    if matches!(case, Case::Local | Case::Card) {
        let out = cli_of(&[name]).wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{err}");
        assert!(err.contains("only with the person's yes"), "{err}");
        let state = http(&addr, "GET", shared.trim(), "").1;
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        let none = state["retires"].as_object().is_none_or(|r| r.is_empty());
        assert!(none, "a refusal writes nothing: {state}");
    }
    let mut cli = cli_of(&[name, "--card", card]);
    if !host_heard {
        let out = cli.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{err}");
        assert!(err.contains("agent-fleet host"), "{err}");
        assert!(Instant::now() < until, "it waited");
        let state = http(&addr, "GET", shared.trim(), "").1;
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        let none = state["retires"].as_object().is_none_or(|r| r.is_empty());
        assert!(none, "{state}");
        return;
    }
    if far {
        // Nobody answers, and the command still ends.
        let out = cli.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        let printed = String::from_utf8_lossy(&out.stdout);
        let id = printed.split_whitespace().last().unwrap().to_string();
        assert!(err.contains(&format!("--result {id}")), "{err}");
        let pending = cli_of(&["--result", &id]).wait_with_output().unwrap();
        assert!(!pending.status.success(), "{pending:?}");
        let post = |event: String| {
            let posted = http(&addr, "POST", shared.trim(), &event);
            assert!(posted.0.contains("200"), "{posted:?}");
        };
        // The retiring host asks another for the trees the agent left there.
        let trees = "01J0000000000000000000000G";
        post(row(
            trees,
            "trees.requested",
            "host:h",
            &format!(r#"{{"agent":"{agent}","host":"x","repo":"o/r"}}"#),
            &format!(r#""re":"{id}","#),
        ));
        post(row(
            "01J0000000000000000000000H",
            "trees.result",
            "host:x",
            &format!(r#"{{"agent":"{agent}","ok":true,"text":"took one tree"}}"#),
            &format!(r#""re":"{trees}","#),
        ));
        let (ok, outcome, text) = match case {
            Case::OtherHostRefused => (false, "refused", "not retired: dirty"),
            _ => (true, "retired", "retired by h"),
        };
        let answer = row(
            "01J0000000000000000000000E",
            "retire.result",
            "host:h",
            &format!(r#"{{"agent":"{agent}","ok":{ok},"outcome":"{outcome}","text":"{text}"}}"#),
            &format!(r#""re":"{id}","#),
        );
        post(answer);
        let read = cli_of(&["--result", &id]).wait_with_output().unwrap();
        let (out, err) = (
            String::from_utf8_lossy(&read.stdout),
            String::from_utf8_lossy(&read.stderr),
        );
        assert_eq!(read.status.success(), ok, "{out}{err}");
        if ok {
            assert!(out.contains(text), "{out}");
            assert!(out.contains("on x: took one tree"), "{out}");
        } else {
            assert!(err.contains(text), "{err}");
        }
        return;
    }
    let id = loop {
        if Instant::now() >= until || cli.try_wait().unwrap().is_some() {
            let _ = cli.kill();
            let out = cli.wait_with_output().unwrap();
            panic!(
                "no retire.requested: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let state = http(&addr, "GET", shared.trim(), "").1;
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        let found = state["retires"].as_object().and_then(|r| r.keys().next());
        if let Some(id) = found {
            break id.clone();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let answer = row(
        "01J0000000000000000000000E",
        "retire.result",
        "host:h",
        &format!(r#"{{"agent":"{agent}","ok":true,"outcome":"retired","text":"retired by h"}}"#),
        &format!(r#""re":"{id}","#),
    );
    let posted = http(&addr, "POST", shared.trim(), &answer);
    assert!(posted.0.contains("200"), "{posted:?}");
    let out = cli.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("retired by h"));
}

/// A lead writes no code: `spawn --level domain-lead` (and `root-coordinator`) asks for the
/// host's own checkout with `in_place`, `--branch` is the opt-out, and an implementer's spawn
/// is unchanged (#702).
#[test]
fn a_spawn_places_a_lead_in_the_checkout_by_default() {
    use std::time::{Duration, Instant};
    let home = tempfile::tempdir().unwrap();
    let watch = Watch::new();
    watch.folder(home.path());
    let h = home.path();
    // A checkout whose fleet.toml routes any issue to a devin profile.
    let repo = h.join("repo");
    std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
    std::fs::write(
        repo.join(".agent-fleet/fleet.toml"),
        "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nprefix = \"dv-\"\n[profiles.opus]\nkind = \"devin\"\nprefix = \"o-\"\n[[rules]]\nprofile = \"devin\"\n",
    )
    .unwrap();
    std::fs::write(repo.join(".agent-fleet/b.md"), "do @@ISSUE@@").unwrap();
    let ok = Command::new("git")
        .args(["init"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git init");
    let bin = h.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    write_script(
        &gh,
        "#!/bin/sh\nprintf '%s' '{\"title\":\"t\",\"labels\":[]}'\n",
    );
    let db = h.join("hub.db");
    log(&db, &[]);
    let token = h.join("agent-token");
    let minted = run(
        h,
        &["mint-token", "agent:h", "--out", token.to_str().unwrap()],
    );
    assert!(minted.status.success(), "{minted:?}");
    let sock = HubSocket::new();
    let addr = sock.addr.clone();
    let host_token = h.join("host-token");
    watch.keep(
        sock.spawn(
            Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
                .args([
                    "--token-file",
                    host_token.to_str().unwrap(),
                    "hub",
                    "--listen",
                    &addr,
                    "--db",
                    db.to_str().unwrap(),
                ])
                .env("HOME", h)
                .env("XDG_DATA_HOME", h.join("data"))
                .env("XDG_CONFIG_HOME", h.join("config"))
                .env_remove("AGENT_FLEET_INSTANCE")
                .env_remove("AGENT_FLEET_HOME"),
            &watch,
        ),
    );
    let until = Instant::now() + Duration::from_secs(30);
    while std::net::TcpStream::connect(&addr).is_err() {
        assert!(Instant::now() < until, "the hub did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let shared = std::fs::read_to_string(&host_token).unwrap();
    let hub_url = format!("http://{addr}");
    let spawn = |args: &[&str]| {
        let mut a = vec![
            "--hub",
            &hub_url,
            "--token-file",
            token.to_str().unwrap(),
            "--host-name",
            "h",
            "--as",
            "agent:h/s/me",
            "spawn",
            "o/r#7",
            "--expect",
            "1h",
        ];
        a.extend_from_slice(args);
        Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .args(&a)
            .env("HOME", h)
            .env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env("AGENT_FLEET_CONFIG_DIR", h.join("cfg"))
            .env("AGENT_FLEET_GH", &gh)
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .current_dir(&repo)
            .output()
            .unwrap()
    };
    // The latest spawn.requested's in_place and branch.
    let place = |agent: &str| -> Option<(bool, String)> {
        let state = http(&addr, "GET", shared.trim(), "").1;
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        state["spawns"]
            .as_object()?
            .values()
            .filter(|s| s["request"]["agent"].as_str() == Some(agent))
            .map(|s| {
                (
                    s["request"]["in_place"].as_bool().unwrap_or(false),
                    s["request"]["branch"].as_str().unwrap_or("").to_string(),
                )
            })
            .next()
    };
    // A domain lead with no flag lands in the host's own checkout.
    let out = spawn(&["--level", "domain-lead", "--name", "ld-1", "--no-wait"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut found = None;
    while Instant::now() < until {
        if let Some(p) = place("agent:h/s/ld-1") {
            found = Some(p);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        found.expect("no spawn for ld-1").0,
        "a domain-lead spawn defaults to in_place"
    );
    // --branch asks for a worktree anyway.
    let out = spawn(&[
        "--level",
        "domain-lead",
        "--name",
        "wt-1",
        "--branch",
        "x",
        "--no-wait",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let until = Instant::now() + Duration::from_secs(30);
    let mut found = None;
    while Instant::now() < until {
        if let Some(p) = place("agent:h/s/wt-1") {
            found = Some(p);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (in_place, branch) = found.expect("no spawn for wt-1");
    assert!(!in_place, "--branch asks for a worktree");
    assert_eq!(branch, "x");
    // An implementer is unchanged.
    let out = spawn(&["--name", "im-1", "--no-wait"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let until = Instant::now() + Duration::from_secs(30);
    let mut found = None;
    while Instant::now() < until {
        if let Some(p) = place("agent:h/s/im-1") {
            found = Some(p);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !found.expect("no spawn for im-1").0,
        "an implementer still gets a worktree"
    );
    // A root coordinator lands in the checkout the same way (dry run: a scoped token may not
    // spawn one, #574, and the hub says so).
    let out = spawn(&["--level", "root-coordinator", "--name", "rc-1", "--dry-run"]);
    let says = String::from_utf8_lossy(&out.stdout);
    assert!(
        says.contains("host's own checkout") && says.contains("root-coordinator"),
        "{says}"
    );
    let out = spawn(&["--level", "root-coordinator", "--name", "rc-1", "--no-wait"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("may not spawn a root coordinator"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // And --dry-run says which applies.
    let out = spawn(&["--level", "domain-lead", "--name", "ld-2", "--dry-run"]);
    let says = String::from_utf8_lossy(&out.stdout);
    assert!(
        says.contains("host's own checkout") && says.contains("domain-lead"),
        "{says}"
    );
    let out = spawn(&["--name", "im-2", "--dry-run"]);
    let says = String::from_utf8_lossy(&out.stdout);
    assert!(says.contains("worktree"), "{says}");

    // #704: a hand-spawned reviewer is told at dry-run time, and warned when it is really
    // spawned, that no lifecycle reviewer binding makes its verdict count.
    let out = spawn(&["--name", "rv-2", "--profile", "opus", "--dry-run"]);
    let says = String::from_utf8_lossy(&out.stdout);
    assert!(says.contains("verdict will not count"), "{says}");
    assert!(says.contains("review = \"opus\""), "{says}");
    let out = spawn(&["--name", "rv-3", "--profile", "opus", "--no-wait"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("warning:"), "{err}");
    assert!(err.contains("verdict will not count"), "{err}");
    assert!(err.contains("review = \"opus\""), "{err}");
}

/// A hub over a log where `agent:h/s/lead` is a domain lead, and a checkout with the profile `opus`.
struct ReviewHub {
    /// Ends the hub and removes the folder: before `home`.
    _watch: Watch,
    home: tempfile::TempDir,
    addr: String,
}

impl ReviewHub {
    /// `more`: a (type, `data`) the host `h` wrote after the lead's role.
    fn start(more: &[(&str, &str)]) -> Self {
        let by_host: Vec<_> = more
            .iter()
            .map(|(ty, data)| ("host:h", *ty, *data))
            .collect();
        Self::start_by(&by_host)
    }

    /// `more`: (actor, type, `data`), written to the log before the hub starts.
    fn start_by(more: &[(&str, &str, &str)]) -> Self {
        use std::time::{Duration, Instant};
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let repo = h.join("repo");
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        std::fs::write(
            repo.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.opus]\nkind = \"devin\"\nprefix = \"o-\"\n[[rules]]\nprofile = \"opus\"\n",
        )
        .unwrap();
        std::fs::write(repo.join(".agent-fleet/b.md"), "do @@TITLE@@").unwrap();
        let ok = Command::new("git")
            .args(["init"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git init");
        let role = r#"{"agent":"agent:h/s/lead","level":"domain-lead"}"#;
        let now = chrono::Utc::now().to_rfc3339();
        let rows: Vec<(String, &str, String)> = [("host:h", "agent.role", role)]
            .iter()
            .chain(more)
            .enumerate()
            .map(|(i, (actor, ty, data))| {
                let kind = actor.split(':').next().unwrap();
                let id = format!("01J000000000000000000000{i:02}");
                let json = format!(
                    r#"{{"id":"{id}","v":1,"type":"{ty}","ts":"{now}","actor":{{"kind":"{kind}","id":"{actor}"}},"project":"s","data":{data}}}"#
                );
                (id, *ty, json)
            })
            .collect();
        let rows: Vec<(&str, &str, &str)> = rows
            .iter()
            .map(|(id, ty, json)| (id.as_str(), *ty, json.as_str()))
            .collect();
        let db = h.join("hub.db");
        log(&db, &rows);
        let sock = HubSocket::new();
        let addr = sock.addr.clone();
        let watch = Watch::new();
        watch.folder(h);
        watch.keep(
            sock.spawn(
                Self::bin(h, &addr)
                    .args(["hub", "--listen", &addr, "--db", db.to_str().unwrap()])
                    // The hub reads a verdict's PR head itself: a test that gives one puts it here.
                    .env("AGENT_FLEET_GH", h.join("gh"))
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null()),
                &watch,
            ),
        );
        let fleet = Self {
            _watch: watch,
            home,
            addr,
        };
        let until = Instant::now() + Duration::from_secs(30);
        while std::net::TcpStream::connect(&fleet.addr).is_err() || !fleet.token().exists() {
            assert!(Instant::now() < until, "the hub did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        fleet
    }

    /// The hub is named by the environment, so a queued spawn keeps only its own arguments.
    fn bin(h: &Path, addr: &str) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.env("HOME", h)
            .env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env("AGENT_FLEET_CONFIG_DIR", h.join("cfg"))
            .env("AGENT_FLEET_TOKEN_FILE", h.join("token"))
            .env("AGENT_FLEET_HUB", format!("http://{addr}"))
            .env("AGENT_FLEET_HOST", "h")
            .env_remove("AGENT_FLEET_AGENT")
            .env_remove("AGENT_FLEET_PROJECT")
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .env_remove("HERDR_ENV")
            .current_dir(h.join("repo"));
        c
    }

    fn token(&self) -> std::path::PathBuf {
        self.home.path().join("token")
    }

    fn cli(&self) -> Command {
        Self::bin(self.home.path(), &self.addr)
    }

    fn spawn(&self, me: &str, args: &[&str]) -> std::process::Output {
        self.cli()
            .args(["--as", me, "spawn", "o/r", "--expect", "1h", "--no-wait"])
            .args(args)
            .output()
            .unwrap()
    }

    fn state(&self) -> serde_json::Value {
        let token = std::fs::read_to_string(self.token()).unwrap();
        serde_json::from_str(&http(&self.addr, "GET", token.trim(), "").1).unwrap()
    }

    /// Posts one event as `actor` (`host:..` or `agent:..`); `n` makes its id.
    fn post(&self, n: u32, actor: &str, ty: &str, data: serde_json::Value, re: Option<&str>) {
        let mut e = serde_json::json!({
            "id": format!("01J000000000000000000001{n:02}"), "v": 1, "type": ty,
            "ts": chrono::Utc::now().to_rfc3339(), "project": "p", "data": data,
            "actor": { "kind": actor.split(':').next().unwrap(), "id": actor },
        });
        if let Some(re) = re {
            e["re"] = re.into();
        }
        let token = std::fs::read_to_string(self.token()).unwrap();
        let posted = http(&self.addr, "POST", token.trim(), &e.to_string());
        assert!(posted.0.contains("200"), "{posted:?}");
    }

    /// The reviewer named for `o/r#7`, or "".
    fn named(&self) -> String {
        fn find(v: &serde_json::Value) -> Option<&str> {
            let o = v.as_object()?;
            o.get("named_reviewer")
                .and_then(|n| n["reviewer"].as_str())
                .or_else(|| o.values().find_map(find))
        }
        find(&self.state()["prs"]["o/r#7"])
            .unwrap_or_default()
            .to_string()
    }
}

/// The spawns a review never counts for, each with what its refusal says.
const UNCOUNTED: [(&str, &[&str], &str); 3] = [
    (
        "agent:h/s/me",
        &["--reviews", "o/r#7", "--profile", "opus"],
        "is no lead or root",
    ),
    (
        "agent:h/s/lead",
        &["--reviews", "o/r#7"],
        "name one with --profile",
    ),
    (
        "agent:h/s/lead",
        &["--title", "review #7", "--profile", "opus"],
        "spawn o/r --reviews o/r#7 --profile opus",
    ),
];

/// #1268: `spawn --reviews` starts the PR's reviewer and names it, for a lead only; a refused one, and
/// a `review #7` title that would not count, exit non-zero with the fix and write no spawn.
#[test]
fn a_spawn_with_reviews_names_the_reviewer_or_writes_nothing() {
    let fleet = ReviewHub::start(&[]);
    for (me, args, fix) in UNCOUNTED {
        let out = fleet.spawn(me, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}: {err}");
        assert!(err.contains(fix), "{args:?}: {err}");
        let state = fleet.state().to_string();
        assert!(!state.contains("agent:h/s/o-"), "{args:?} wrote: {state}");
    }
    let out = fleet.spawn(
        "agent:h/s/lead",
        &["--reviews", "o/r#7", "--profile", "opus"],
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(!err.contains("warning:"), "{err}");
    let state = fleet.state();
    assert!(
        state["spawns"]
            .as_object()
            .unwrap()
            .values()
            .any(|s| s["request"]["agent"] == "agent:h/s/o-rv7"),
        "{state}"
    );
    let pr = state["prs"]["o/r#7"].to_string();
    assert!(
        pr.contains("named_reviewer") && pr.contains("agent:h/s/o-rv7"),
        "{pr}"
    );
}

/// #3035: a release whose switch over a goal's stages is off holds nobody, also on a log that has
/// them: a lead whose only goal waits for the person's yes is not refused for it.
#[test]
fn with_the_stages_off_a_goal_in_its_interview_holds_no_spawn() {
    let board = "human:board";
    let fleet = ReviewHub::start_by(&[
        (
            board,
            "goal.created",
            r#"{"goal":"goal:a","project":"s","text":"A"}"#,
        ),
        (
            board,
            "goal.given",
            r#"{"goal":"goal:a","lead":"agent:h/s/lead"}"#,
        ),
        (
            board,
            "goal.workflow",
            r#"{"goal":"goal:a","mode":"interview"}"#,
        ),
    ]);
    for args in [&["--no-goal", "--dry-run"][..], &["--dry-run"]] {
        let out = fleet.spawn("agent:h/s/lead", &[&["--title", "a thing"], args].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        // It gets past the goal, as far as the checkout this test's machine does not have.
        assert!(err.contains("no checkout of o/r"), "{args:?}: {err}");
    }
}

/// #2830, #1268: without `--no-wait` the reviewer is named as soon as its spawn is asked for where
/// nobody is named, else once the host answers that it is up; a spawn that failed exits non-zero
/// and leaves the earlier naming.
#[test]
fn a_waited_reviews_spawn_names_its_reviewer_over_nobody_at_once_and_over_another_once_up() {
    use std::time::{Duration, Instant};
    let fleet = ReviewHub::start(&[]);
    // Runs the spawn of `agent`, answers it as the host, and returns how it ended.
    let spawn = |n: u32, name: &str, ok: bool, over_another: bool| {
        let agent = format!("agent:h/s/{name}");
        let mut cli = fleet
            .cli()
            .args(["--as", "agent:h/s/lead", "spawn", "o/r", "--expect", "1h"])
            .args(["--reviews", "o/r#7", "--profile", "opus", "--name", name])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        let id = loop {
            let state = fleet.state();
            let found = state["spawns"].as_object().and_then(|spawns| {
                let (id, _) = spawns
                    .iter()
                    .find(|(_, s)| s["request"]["agent"] == agent.as_str())?;
                Some(id.clone())
            });
            if let Some(id) = found {
                break id;
            }
            if Instant::now() >= until || cli.try_wait().unwrap().is_some() {
                let _ = cli.kill();
                panic!("no spawn.requested: {:?}", cli.wait_with_output().unwrap());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // The naming follows the request at once; over an earlier one it must not come.
        let soon = Instant::now() + Duration::from_secs(10);
        while fleet.named().is_empty() && Instant::now() < soon {
            std::thread::sleep(Duration::from_millis(50));
        }
        if over_another {
            std::thread::sleep(Duration::from_millis(500));
        }
        let before = fleet.named();
        let answer = if ok {
            serde_json::json!({ "agent": agent, "ok": true, "pane": "w:1", "worktree": "/w" })
        } else {
            serde_json::json!({ "agent": agent, "ok": false, "error": "no pane" })
        };
        fleet.post(n, "host:h", "spawn.result", answer, Some(&id));
        (before, cli.wait_with_output().unwrap())
    };
    // The first fails while it is the only one named; the next that comes up takes its place.
    let (before, out) = spawn(1, "o-none", false, false);
    assert_eq!(before, "agent:h/s/o-none", "named while it starts");
    assert!(!out.status.success());

    let (before, out) = spawn(2, "o-one", true, true);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        before, "agent:h/s/o-none",
        "one is named: not before it is up"
    );
    assert!(out.status.success(), "{err}");
    assert!(!err.contains("is not named"), "{err}");
    assert_eq!(fleet.named(), "agent:h/s/o-one");

    let (_, out) = spawn(3, "o-two", false, true);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("spawn failed: no pane"), "{err}");
    assert_eq!(fleet.named(), "agent:h/s/o-one", "the earlier naming stays");
}

/// #2830: after the merge `review-posted` and `verdict CHANGES` are recorded and say so with exit
/// code 0, the CHANGES also on the PR; no other answer asks for a retry that cannot land.
#[test]
fn a_review_after_the_merge_is_recorded_and_says_who_hears_it() {
    const SHA: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
    let fleet = ReviewHub::start(&[]);
    let said = fleet.home.path().join("gh.log");
    let gh = fleet.home.path().join("gh");
    write_script(
        &gh,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*headRefOid*) echo {SHA} ;;\n*) echo \"$@\" >> '{}' ;;\nesac\n",
            said.display()
        ),
    );
    let run = |me: &str, args: &[&str]| {
        let out = fleet
            .cli()
            .env("AGENT_FLEET_GH", &gh)
            .args(["--as", me])
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), err)
    };
    let ready = serde_json::json!({ "to": "agent:h/s/lead", "kind": "READY", "ref": "o/r#7",
        "text": format!("done {SHA}") });
    fleet.post(1, "agent:h/s/dv", "msg.sent", ready, None);
    let (ok, err) = run("agent:h/s/dv", &["verdict", "o/r#7", "READY", SHA]);
    assert!(
        !ok && !err.contains("again") && !err.contains("retry"),
        "{err}"
    );
    let done = serde_json::json!({ "repo": "o/r", "pr": 7, "sha": SHA, "commit": "m" });
    fleet.post(2, "agent:h/s/lead", "merge.done", done, None);

    let rv = "agent:h/s/rv";
    let (ok, err) = run(rv, &["review-posted", "o/r#7", SHA, "2"]);
    assert!(ok, "{err}");
    assert!(err.contains("o/r#7 was merged at"), "{err}");
    assert!(err.contains("tells agent:h/s/lead"), "{err}");
    assert!(!said.exists(), "a post writes no comment itself");
    let (ok, err) = run(rv, &["verdict", "o/r#7", "CHANGES", SHA]);
    assert!(ok, "{err}");
    assert!(err.contains("recorded; o/r#7 was merged at"), "{err}");
    let comment = std::fs::read_to_string(&said).unwrap();
    assert!(comment.contains("CHANGES"), "{comment}");
    let (ok, err) = run("agent:h/s/lead", &["verdict", "o/r#7", "READY", SHA]);
    assert!(!ok, "{err}");
    assert!(
        err.contains("was merged at") && !err.contains("again"),
        "{err}"
    );
    let late = &fleet.state()["prs"]["o/r#7"];
    assert!(late.to_string().contains("\"late\":[{"), "{late}");
}

/// #1268, #565: with `[review] max_waiting` PRs waiting for a review an ordinary spawn is queued,
/// and the `--reviews` spawn that drains them is not.
#[test]
fn the_review_backlog_queues_an_ordinary_spawn_and_not_a_reviews_one() {
    let healthy = r#"{"host":"h","disk_free":900000000000,"disk_total":1000000000000,"agents":0}"#;
    let fleet = ReviewHub::start(&[("host.health", healthy)]);
    let toml = fleet.home.path().join("repo/.agent-fleet/fleet.toml");
    let src = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(&toml, format!("{src}[review]\nmax_waiting = 1\n")).unwrap();
    let ready = serde_json::json!({
        "to": "agent:h/s/lead", "kind": "READY", "ref": "o/r#7",
        "text": "0123456789abcdef0123456789abcdef01234567",
    });
    fleet.post(1, "agent:h/s/dv-1", "msg.sent", ready, None);
    let lead = "agent:h/s/lead";
    let out = fleet.spawn(lead, &["--title", "fix it", "--profile", "opus"]);
    let says = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && says.contains("review backlog 1/1"),
        "{says}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state = fleet.state();
    assert_eq!(state["queued"].as_object().unwrap().len(), 1, "{state}");
    assert!(state["spawns"].as_object().is_none_or(|s| s.is_empty()));

    let out = fleet.spawn(lead, &["--reviews", "o/r#7", "--profile", "opus"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let state = fleet.state();
    assert_eq!(state["queued"].as_object().unwrap().len(), 1, "{state}");
    assert_eq!(state["spawns"].as_object().unwrap().len(), 1, "{state}");
    assert_eq!(fleet.named(), "agent:h/s/o-rv7");
}

/// #3033: the retry of a queued spawn reads the rules anew, so a second host listed after it was
/// queued takes it, once.
#[test]
fn a_queued_spawn_goes_to_the_second_host_its_rule_lists() {
    let machine = serde_json::json!({ "load1": 0.1, "load5": 0.1, "load15": 0.1, "cores": 8,
        "memory_used": 1_000_000_000u64, "memory_total": 32_000_000_000u64 });
    let report = |host: &str, free: u64| {
        serde_json::json!({ "host": host, "disk_free": free, "disk_total": 1_000_000_000_000u64,
            "agents": 0, "machine": machine, "repos": ["o/r"] })
    };
    let lead = "agent:h/s/lead";
    for listed_first in [true, false] {
        let fleet = ReviewHub::start(&[]);
        let toml = fleet.home.path().join("repo/.agent-fleet/fleet.toml");
        // `post` writes under the project `p`: the session the hosts then say they run.
        let src = std::fs::read_to_string(&toml).unwrap();
        let src = src.replace("session = \"s\"", "session = \"p\"");
        std::fs::write(&toml, &src).unwrap();
        let list = || std::fs::write(&toml, format!("{src}host = [\"h\", \"far\"]\n")).unwrap();
        fleet.post(1, "host:h", "host.health", report("h", 6_000_000_000), None);
        let far = |n, free| fleet.post(n, "host:far", "host.health", report("far", free), None);
        far(2, 6_000_000_000);
        if listed_first {
            list();
        }
        let out = fleet.spawn(lead, &["--title", "fix it"]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        let state = fleet.state();
        let (id, entry) = state["queued"].as_object().unwrap().iter().next().unwrap();
        let kept: Vec<&str> = (entry["request"]["args"].as_array().unwrap().iter())
            .map(|a| a.as_str().unwrap())
            .collect();
        let end = ["--no-queue", "--no-wait", "--queued", id.as_str()];
        // What the host's queue runs (`queued::retry_args`).
        let retry = || {
            let args = [&["--as", lead][..], &kept, &end].concat();
            fleet.cli().args(args).output().unwrap()
        };
        assert_eq!(retry().status.code(), Some(75), "no host has room yet");
        far(3, 900_000_000_000);
        if !listed_first {
            let out = retry();
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(75), "nothing names far: {err}");
            assert!(err.contains("--host far"), "{err}");
            list();
        }
        let out = retry();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        // A second retry of the entry starts nothing more.
        retry();
        let state = fleet.state();
        let spawns = state["spawns"].as_object().unwrap();
        assert_eq!(spawns.len(), 1, "{state}");
        let asked = spawns.values().next().unwrap();
        assert_eq!(asked["request"]["host"], "far", "{state}");
        let phase = &state["queued"][id]["phase"];
        assert_eq!(
            (&phase["phase"], &phase["outcome"]),
            (&"left".into(), &"started".into())
        );
    }
}

/// #3022: a queued spawn's task hangs on the goal it was queued with, or that its requester's own
/// task hangs on, and a goal that ended while it waited starts nobody.
#[test]
fn a_queued_spawn_hangs_its_task_on_the_goal() {
    let lead = "agent:h/s/lead";
    let full = r#"{"host":"h","disk_free":2000000000,"disk_total":1000000000000,"agents":0}"#;
    let free = r#"{"host":"h","disk_free":900000000000,"disk_total":1000000000000,"agents":0}"#;
    let goal = r#"{"goal":"goal:a","project":"s","text":"A"}"#;
    for (named, ended) in [(true, false), (false, false), (true, true)] {
        let fleet = ReviewHub::start_by(&[
            (lead, "goal.created", goal),
            ("host:h", "host.health", full),
        ]);
        // `post` writes under the project `p`: the session the host then says it runs.
        let toml = fleet.home.path().join("repo/.agent-fleet/fleet.toml");
        let src = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, src.replace("session = \"s\"", "session = \"p\"")).unwrap();
        let run = |args: &[&str]| {
            fleet
                .cli()
                .args(["--as", lead])
                .args(args)
                .output()
                .unwrap()
        };
        let ok = |args: &[&str]| {
            let out = run(args);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{args:?}: {err}");
        };
        if !named {
            ok(&["task", "add", "task:s/mine", "--goal", "a"]);
        }
        let mut args = vec!["--title", "fix it", "--name", "w"];
        if named {
            args.extend(["--goal", "a"]);
        }
        // Without the queue the pair is refused as before.
        if named {
            let out = fleet.spawn(lead, &args);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success() && err.contains("--no-wait"), "{err}");
        }
        args.insert(0, "o/r");
        args.insert(0, "spawn");
        args.extend(["--expect", "1h"]);
        let out = run(&args);
        let err = String::from_utf8_lossy(&out.stderr);
        // Queued: the waiting command ends well and writes no request.
        assert!(out.status.success(), "{err}");
        let state = fleet.state();
        let (id, entry) = state["queued"].as_object().unwrap().iter().next().unwrap();
        let kept: Vec<&str> = (entry["request"]["args"].as_array().unwrap().iter())
            .map(|a| a.as_str().unwrap())
            .collect();
        if ended {
            // The person's button on the board.
            let token = std::fs::read_to_string(fleet.token()).unwrap();
            let drop = r#"{"press":"p1","do":"close","goal":"goal:a","outcome":"dropped"}"#;
            let said = post(&fleet.addr, "board/goals", token.trim(), drop);
            assert!(said.0.contains("200"), "{said:?}");
        }
        fleet.post(
            9,
            "host:h",
            "host.health",
            serde_json::from_str(free).unwrap(),
            None,
        );
        // What the host's queue runs (`queued::retry_args`).
        let end = ["--no-queue", "--no-wait", "--queued", id.as_str()];
        let out = run(&[&kept[..], &end].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        let state = fleet.state();
        if ended {
            assert!(!out.status.success(), "{err}");
            assert!(
                state["spawns"].as_object().is_none_or(|o| o.is_empty()),
                "{state}"
            );
            continue;
        }
        assert!(out.status.success(), "{named}: {err}");
        assert_eq!(
            state["tasks"]["task:r/w"]["goal"]["goal"], "goal:a",
            "{named}: {state}"
        );
    }
}

/// #3035, #3022: a queued spawn that names its goal waits while the goal is paused, and starts
/// with its task on the goal after the resume.
#[test]
fn a_queued_spawn_waits_out_a_pause_of_its_goal() {
    let lead = "agent:h/s/lead";
    let full = r#"{"host":"h","disk_free":2000000000,"disk_total":1000000000000,"agents":0}"#;
    let free = r#"{"host":"h","disk_free":900000000000,"disk_total":1000000000000,"agents":0}"#;
    let goal = r#"{"goal":"goal:a","project":"s","text":"A"}"#;
    let fleet = ReviewHub::start_by(&[
        (lead, "goal.created", goal),
        ("host:h", "host.health", full),
    ]);
    // `post` writes under the project `p`: the session the host then says it runs.
    let toml = fleet.home.path().join("repo/.agent-fleet/fleet.toml");
    let src = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(&toml, src.replace("session = \"s\"", "session = \"p\"")).unwrap();
    let token = std::fs::read_to_string(fleet.token()).unwrap();
    let press = |body: &str| {
        let said = post(&fleet.addr, "board/goals", token.trim(), body);
        assert!(said.0.contains("200"), "{said:?}");
    };
    let out = (fleet
        .cli()
        .args(["--as", lead, "spawn", "o/r", "--title", "fix it"]))
    .args(["--name", "w", "--goal", "a", "--expect", "1h"])
    .output()
    .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let state = fleet.state();
    let (id, entry) = state["queued"].as_object().unwrap().iter().next().unwrap();
    let kept: Vec<&str> = (entry["request"]["args"].as_array().unwrap().iter())
        .map(|a| a.as_str().unwrap())
        .collect();
    let end = ["--no-queue", "--no-wait", "--queued", id.as_str()];
    let retry = || {
        let args = [&["--as", lead][..], &kept, &end].concat();
        fleet.cli().args(args).output().unwrap()
    };
    // Only a goal with stages can be paused: ask first, then start without questions.
    press(r#"{"press":"p3","do":"stages","goal":"goal:a","act":"interview"}"#);
    press(r#"{"press":"p4","do":"stages","goal":"goal:a","act":"skip"}"#);
    press(r#"{"press":"p1","do":"stages","goal":"goal:a","act":"pause","why":"w","ends":"e"}"#);
    let value = serde_json::from_str(free).unwrap();
    fleet.post(9, "host:h", "host.health", value, None);
    let out = retry();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(69), "it waits: {err}");
    assert!(err.contains("is paused"), "{err}");
    assert!(
        fleet.state()["spawns"]
            .as_object()
            .is_none_or(|o| o.is_empty())
    );
    press(r#"{"press":"p2","do":"stages","goal":"goal:a","act":"resume"}"#);
    let out = retry();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let state = fleet.state();
    assert_eq!(
        state["tasks"]["task:r/w"]["goal"]["goal"], "goal:a",
        "{state}"
    );
}

/// #2830: the retry of a queued `--reviews` spawn starts nobody where somebody reads the READY or
/// has answered it, with room or without; one that a lead types still goes on.
#[test]
fn a_queued_reviews_spawn_is_not_needed_once_somebody_has_the_review() {
    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    let (lead, rv) = ("agent:h/s/lead", "agent:h/s/rv");
    let full = r#"{"host":"h","disk_free":2000000000,"disk_total":1000000000000,"agents":0}"#;
    let fleet = ReviewHub::start(&[("host.health", full)]);
    let ready = serde_json::json!({ "to": lead, "kind": "READY", "ref": "o/r#7",
        "text": format!("done {SHA}") });
    fleet.post(1, "agent:h/s/dv", "msg.sent", ready, None);
    let typed = ["--reviews", "o/r#7", "--profile", "opus"];
    let out = fleet.spawn(lead, &typed);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let state = fleet.state();
    let (id, entry) = state["queued"].as_object().unwrap().iter().next().unwrap();
    let kept: Vec<&str> = (entry["request"]["args"].as_array().unwrap().iter())
        .map(|a| a.as_str().unwrap())
        .collect();
    let end = ["--no-queue", "--no-wait", "--queued", id.as_str()];
    // What the host's queue runs (`queued::retry_args`).
    let retry = || {
        let args = [&["--as", lead][..], &kept, &end].concat();
        let out = fleet.cli().args(args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let last = err.lines().last().unwrap_or_default().to_string();
        (out.status.code(), last)
    };
    let (code, err) = retry();
    assert_eq!(code, Some(75), "nobody was asked: it waits for room: {err}");

    let named = serde_json::json!({ "repo": "o/r", "pr": 7, "reviewer": rv });
    fleet.post(2, lead, "review.named", named, None);
    let up = serde_json::json!({ "agent": rv, "host": "h", "state": "working" });
    fleet.post(3, "host:h", "agent.up", up, None);
    let reads = format!("not started: {rv} already reviews o/r#7 at 01234567");
    assert_eq!(retry(), (Some(80), reads));
    let out = fleet.spawn(lead, &[&typed[..], &["--no-queue"]].concat());
    assert_eq!(out.status.code(), Some(75), "a lead's own second reviewer");

    let posted = serde_json::json!({ "repo": "o/r", "pr": 7, "sha": SHA, "findings": 0 });
    fleet.post(4, rv, "review.posted", posted, None);
    let read = format!("not started: o/r#7 is already reviewed at 01234567 by {rv}");
    assert_eq!(retry(), (Some(80), read));
    let state = fleet.state();
    assert!(
        state["spawns"].as_object().is_none_or(|s| s.is_empty()),
        "{state}"
    );
}

/// #2882: a reviewer asked for in another repository than the PR's is refused where the host serves
/// the PR's, with the command that works; the retry of one queued before too, once nobody has the
/// review. Where the PR's repository can start none, it goes on and one line says why.
#[test]
fn a_reviewer_gets_no_tree_of_another_repository_where_the_host_serves_the_prs() {
    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    let (lead, rv) = ("agent:h/s/lead", "agent:h/s/rv");
    let health = |free: u64, repos: &[&str]| {
        serde_json::json!({ "host": "h", "disk_free": free, "disk_total": 1000000000000_u64,
            "agents": 0, "repos": repos, "claude_untrusted": [] })
    };
    let full = health(2000000000, &["o/r"]).to_string();
    let fleet = ReviewHub::start(&[("host.health", &full)]);
    let typed = ["--reviews", "other/repo#7", "--profile", "opus"];
    // Queued while the host does not serve the PR's repository.
    let out = fleet.spawn(lead, &typed);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let state = fleet.state();
    let (id, entry) = state["queued"].as_object().unwrap().iter().next().unwrap();
    let kept: Vec<&str> = (entry["request"]["args"].as_array().unwrap().iter())
        .map(|a| a.as_str().unwrap())
        .collect();
    let retry = || {
        let end = ["--no-queue", "--no-wait", "--queued", id.as_str()];
        let args = [&["--as", lead][..], &kept, &end].concat();
        let out = fleet.cli().args(args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        (out.status.code(), err)
    };
    assert_eq!(retry().0, Some(75), "it waits for room");

    let both = ["o/r", "other/repo"];
    fleet.post(1, "host:h", "host.health", health(2000000000, &both), None);
    let run = "h serves other/repo, and a reviewer's tree belongs to the repository it reviews; \
               run `agent-fleet spawn other/repo --reviews other/repo#7` and add your other flags";
    // No checkout of the PR's repository here: nobody knows that the other command would work.
    let (code, err) = retry();
    assert!(
        code == Some(75) && !err.contains("no checkout of other/repo"),
        "said once: {err}"
    );
    let other = fleet.home.path().join("other");
    std::fs::create_dir_all(other.join(".agent-fleet")).unwrap();
    let has = |profile: &str| {
        let toml = format!(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.{profile}]\nkind = \"devin\"\nprefix = \"f-\"\n[[rules]]\nprofile = \"{profile}\"\n"
        );
        std::fs::write(other.join(".agent-fleet/fleet.toml"), toml).unwrap();
    };
    has("opus");
    let cfg = fleet.home.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let repos = format!("[repos]\n\"other/repo\" = {:?}\n", other.to_str().unwrap());
    std::fs::write(cfg.join("fleet.toml"), repos).unwrap();
    let (code, err) = retry();
    assert!(code == Some(1) && err.contains(run), "{code:?} {err}");
    // Somebody has the review: nobody is sent to start a second one elsewhere.
    let ready = serde_json::json!({ "to": lead, "kind": "READY", "ref": "other/repo#7",
        "text": format!("done {SHA}") });
    fleet.post(2, "agent:h/s/dv", "msg.sent", ready, None);
    let named = serde_json::json!({ "repo": "other/repo", "pr": 7, "reviewer": rv });
    fleet.post(3, lead, "review.named", named, None);
    let up = serde_json::json!({ "agent": rv, "host": "h", "state": "working" });
    fleet.post(4, "host:h", "agent.up", up, None);
    let (code, err) = retry();
    assert!(
        code == Some(80) && !err.contains("refused"),
        "{code:?} {err}"
    );
    assert!(err.contains("not started:"), "{err}");

    // Typed, with room and without; `--host` is named only when it was given.
    let host = [&typed[..], &["--host", "h"]].concat();
    for (n, free) in [(5, 2000000000), (6, 900000000000)] {
        fleet.post(n, "host:h", "host.health", health(free, &both), None);
        for (args, end) in [(&typed[..], "#7` and"), (&host, "#7 --host h` and")] {
            let out = fleet.spawn(lead, args);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success() && err.contains(end), "{err}");
        }
    }
    let state = fleet.state();
    let none = |v: &serde_json::Value| v.as_object().is_none_or(|s| s.is_empty());
    assert!(none(&state["spawns"]), "{state}");
    assert_eq!(state["queued"].as_object().unwrap().len(), 1, "{state}");

    // `post` writes as session `p`, and a spawn that goes on asks for the host's.
    let ours = fleet.home.path().join("repo/.agent-fleet/fleet.toml");
    let toml = std::fs::read_to_string(&ours).unwrap();
    std::fs::write(&ours, toml.replace("session = \"s\"", "session = \"p\"")).unwrap();
    // It goes on, and one line says why, where the PR's repository has no such profile and where
    // it is not on this machine.
    for (name, why) in [
        (
            "o-none",
            "the fleet.toml of other/repo has no review profile `opus`",
        ),
        (
            "o-unknown",
            "this machine has no checkout of other/repo, so it is not known",
        ),
    ] {
        if name == "o-none" {
            has("fast");
        } else {
            std::fs::remove_file(cfg.join("fleet.toml")).unwrap();
        }
        let out = fleet.spawn(lead, &[&typed[..], &["--name", name]].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        let line = format!("gets a tree of o/r, though h serves other/repo: {why}");
        assert_eq!(err.matches(&line).count(), 1, "{err}");
        let state = fleet.state().to_string();
        assert!(state.contains(&format!("agent:h/p/{name}")), "{state}");
    }
}

/// #1830: `--give-up --host` asks as the pane's own agent whatever `--as` says, since who asks is
/// what lets the other host remove a tree; a host that has not reported is not asked at all.
#[test]
fn a_give_up_asked_of_another_host_is_from_the_panes_agent() {
    use std::io::{BufRead, Write};
    use std::time::{Duration, Instant};
    let fleet = ReviewHub::start(&[]);
    let healthy = serde_json::json!(
        {"host": "far", "disk_free": 900000000000_u64, "disk_total": 1000000000000_u64, "agents": 0}
    );
    fleet.post(1, "host:far", "host.health", healthy, None);
    // A herdr whose every pane holds `me`.
    let sock = fleet.home.path().join("herdr.sock");
    let herdr = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for s in herdr.incoming() {
            let mut s = s.unwrap();
            let mut line = String::new();
            let _ = std::io::BufReader::new(s.try_clone().unwrap()).read_line(&mut line);
            let _ = s.write_all(b"{\"id\":\"fleet\",\"result\":{\"agent\":{\"name\":\"me\"}}}\n");
        }
    });
    let ask = |host: &str| {
        let mut c = fleet.cli();
        c.args(["--as", "agent:h/s/root", "retire", "--worktree", "/w/a"])
            .args(["--give-up", "--host", host])
            .env("HERDR_ENV", "1")
            .env("HERDR_PANE_ID", "w:1")
            .env("HERDR_SESSION", "s")
            .env("HERDR_SOCKET_PATH", &sock)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        c
    };
    let out = ask("gone").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("host gone has not reported"), "{err}");
    let state = fleet.state();
    assert!(
        state["giveups"].as_object().is_none_or(|g| g.is_empty()),
        "{state}"
    );

    let child = ask("far").spawn().unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    let (id, asked) = loop {
        let state = fleet.state();
        if let Some((id, g)) = state["giveups"].as_object().and_then(|g| g.iter().next()) {
            break (id.clone(), g.clone());
        }
        assert!(Instant::now() < until, "nothing was asked: {state}");
        std::thread::sleep(Duration::from_millis(100));
    };
    // The answer ends the command, before any assert can leave it waiting.
    let answer = serde_json::json!({"ok": true, "text": "retired"});
    fleet.post(2, "host:far", "giveup.result", answer, Some(&id));
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).ends_with("retired\n"));
    assert_eq!(asked["by"], "agent:h/s/me", "{asked}");
}

/// #1268: on a host over its limits the same spawns are refused, not queued. In a herdr pane
/// `--reviews` is written as the pane's own agent: another `--as` is refused, and only the exact
/// retry of a queued one runs as its requester.
#[test]
fn a_reviews_spawn_over_the_limits_is_checked_before_it_is_queued() {
    use std::io::{BufRead, Write};
    let full = r#"{"host":"h","disk_free":1,"disk_total":1000000000000,"agents":0}"#;
    let fleet = ReviewHub::start(&[("host.health", full)]);
    let none_queued = |what: &str| {
        let state = fleet.state();
        let queued = state["queued"].as_object();
        assert!(queued.is_none_or(|q| q.is_empty()), "{what}: {state}");
    };
    for (me, args, fix) in UNCOUNTED {
        let out = fleet.spawn(me, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}: {err}");
        assert!(err.contains(fix), "{args:?}: {err}");
        none_queued(&format!("{args:?}"));
    }
    // A herdr whose every pane holds `me`, an implementer.
    let sock = fleet.home.path().join("herdr.sock");
    let herdr = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for s in herdr.incoming() {
            let mut s = s.unwrap();
            let mut line = String::new();
            let _ = std::io::BufReader::new(s.try_clone().unwrap()).read_line(&mut line);
            let _ = s.write_all(b"{\"id\":\"fleet\",\"result\":{\"agent\":{\"name\":\"me\"}}}\n");
        }
    });
    let in_pane = |args: &[&str]| {
        fleet
            .cli()
            .args(args)
            .env("HERDR_ENV", "1")
            .env("HERDR_PANE_ID", "w:1")
            .env("HERDR_SESSION", "s")
            .env("HERDR_SOCKET_PATH", &sock)
            .output()
            .unwrap()
    };
    let lead = "agent:h/s/lead";
    let work = ["spawn", "o/r", "--reviews", "o/r#7", "--profile", "opus"];
    let as_lead = [&["--as", lead][..], &work].concat();
    let out = in_pane(&as_lead);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("disagrees with this pane's agent"), "{err}");
    none_queued("another agent's --as");

    // The lead's own is queued.
    let out = fleet.cli().args(&as_lead).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let state = fleet.state();
    let (id, entry) = state["queued"].as_object().unwrap().iter().next().unwrap();
    assert_eq!(entry["by"], lead, "{state}");
    let kept: Vec<&str> = entry["request"]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let end = ["--no-queue", "--no-wait", "--queued", id.as_str()];
    // The host's retry, from a pane of another agent: still over the limits, not refused.
    let out = in_pane(&[&["--as", lead][..], &kept, &end].concat());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(75), "{err}");
    // The same entry named by any other command is no retry.
    let out = in_pane(&[&["--as", lead][..], &kept, &["--name", "mine"], &end].concat());
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("is not the retry of a queued"), "{err}");
}

/// #1270 through the real commands: `hook unread` prints a tell and leaves it unread; once the
/// session's transcript shows it, each of `hook signal`, `agent-fleet read`, a READY and the next
/// `hook unread` marks it read, and none shows it again.
#[test]
fn a_tell_is_read_only_once_the_transcript_shows_it_whatever_command_looks() {
    use std::io::{BufRead, Write};
    use std::time::Duration;
    let fleet = ReviewHub::start(&[]);
    let h = fleet.home.path();
    // A herdr whose every pane holds `me`, a claude.
    let sock = h.join("herdr.sock");
    let herdr = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for s in herdr.incoming() {
            let mut s = s.unwrap();
            let mut line = String::new();
            let _ = std::io::BufReader::new(s.try_clone().unwrap()).read_line(&mut line);
            let _ = s.write_all(
                b"{\"id\":\"fleet\",\"result\":{\"agent\":{\"name\":\"me\",\"agent\":\"claude\"}}}\n",
            );
        }
    });
    let head = "0123456789abcdef0123456789abcdef01234567";
    let gh = h.join("gh");
    write_script(
        &gh,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*headRefOid*) echo {head} ;;\n*) echo '{{\"state\":\"OPEN\"}}' ;;\nesac\n"
        ),
    );
    // One command in the pane, `input` on its stdin.
    let run = |args: &[&str], input: &str| {
        let mut c = fleet
            .cli()
            .args(args)
            .env("HERDR_ENV", "1")
            .env("HERDR_PANE_ID", "w:1")
            .env("HERDR_SESSION", "s")
            .env("HERDR_SOCKET_PATH", &sock)
            .env("CLAUDECODE", "1")
            .env("AGENT_FLEET_GH", &gh)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // A command that reads no stdin may be gone already.
        let _ = c.stdin.take().unwrap().write_all(input.as_bytes());
        let out = c.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), text, err)
    };
    // A hook gives up after a second, which a loaded machine can take: it is run again, past the
    // 2 s in which `hook unread` does not repeat an empty check.
    let eventually = |what: &str, done: &dyn Fn() -> bool| {
        for _ in 0..10 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2100));
        }
        panic!("never: {what}");
    };
    for (n, name) in [(1, "me"), (2, "lead")] {
        let up = serde_json::json!({
            "agent": format!("agent:h/s/{name}"), "host": "h", "kind": "claude", "state": "working",
        });
        fleet.post(n, "host:h", "agent.up", up, None);
    }
    let transcript = h.join("session.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let call =
        serde_json::json!({ "hook_event_name": "PostToolUse", "transcript_path": &transcript })
            .to_string();
    let stop = serde_json::json!({ "hook_event_name": "Stop" }).to_string();
    let ready = format!("done at {head}");
    let ready = ["tell", "lead", "READY", "o/r#7", ready.as_str()];
    for (n, by) in [
        (11, "hook signal"),
        (12, "read"),
        (13, "tell READY"),
        (14, "hook unread"),
    ] {
        let text = format!("tell number {n}");
        let id = format!("01J000000000000000000001{n}");
        let sent = serde_json::json!({
            "to": "agent:h/s/me", "kind": "GO", "ref": "o/r#1", "text": &text,
        });
        fleet.post(n, "agent:h/s/lead", "msg.sent", sent, None);
        let is_read = || fleet.state()["mail"][&id]["mail"]["state"] == "read";
        let printed = std::cell::RefCell::new(String::new());
        eventually("hook unread prints the tell", &|| {
            *printed.borrow_mut() = run(&["hook", "unread"], &call).1;
            printed.borrow().contains(&text)
        });
        assert!(!is_read(), "{by}: printed is not read");
        if by == "tell READY" {
            let (ok, _, err) = run(&ready, "");
            assert!(!ok && err.contains(&text), "refused while unread: {err}");
        }
        // The harness puts the text in the session.
        let out: serde_json::Value = serde_json::from_str(&printed.borrow()).unwrap();
        let entry = serde_json::json!({ "type": "attachment", "attachment": {
            "type": "hook_additional_context", "hookEvent": "PostToolUse",
            "content": [out["hookSpecificOutput"]["additionalContext"]] } });
        let mut f = std::fs::File::options()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(f, "{entry}").unwrap();
        match by {
            "hook signal" => eventually("hook signal acks it", &|| {
                run(&["hook", "signal"], &stop);
                is_read()
            }),
            "read" => {
                let (ok, out, err) = run(&["read"], "");
                assert!(ok && !out.contains(&text), "shown twice: {out}{err}");
            }
            "tell READY" => {
                let (ok, _, err) = run(&ready, "");
                assert!(ok, "a tell just shown blocks no READY: {err}");
            }
            _ => eventually("the next hook unread acks it", &|| {
                let out = run(&["hook", "unread"], &call).1;
                assert!(!out.contains(&text), "shown twice: {out}");
                is_read()
            }),
        }
        assert!(is_read(), "{by} marks it read");
    }
}

/// #2247: the last line of `read`, stderr in the same stream, names every tell it marked, and
/// `read --again` shows their texts again and writes nothing.
#[test]
fn a_cut_read_still_names_its_tells_and_shows_them_again() {
    use std::io::Read as _;
    let fleet = ReviewHub::start(&[]);
    let me = "agent:h/s/me";
    for (n, name) in [(1, "me"), (2, "lead")] {
        let up = serde_json::json!({
            "agent": format!("agent:h/s/{name}"), "host": "h", "kind": "claude", "state": "working",
        });
        fleet.post(n, "host:h", "agent.up", up, None);
    }
    for (n, kind) in [(11, "GO"), (12, "INFO")] {
        let sent = serde_json::json!({
            "to": me, "kind": kind, "ref": "o/r#1", "text": format!("tell number {n}"),
        });
        fleet.post(n, "agent:h/s/lead", "msg.sent", sent, None);
    }
    // Both streams in one pipe, as `2>&1` gives an agent.
    let run = |args: &[&str]| {
        let (mut rx, tx) = std::io::pipe().unwrap();
        let mut c = fleet.cli();
        c.args(["--as", me])
            .args(args)
            .stdout(tx.try_clone().unwrap())
            .stderr(tx);
        let mut child = c.spawn().unwrap();
        drop(c);
        let mut out = String::new();
        rx.read_to_string(&mut out).unwrap();
        assert!(child.wait().unwrap().success(), "{out}");
        out
    };
    let first = run(&["read"]);
    assert_eq!(
        first.lines().last().unwrap(),
        "marked read: 2 tells: lead GO o/r#1, lead INFO o/r#1. See them again: \
         agent-fleet read --again",
        "{first}"
    );
    let before = fleet.state()["mail"].clone();
    let again = run(&["read", "--again"]);
    assert!(
        again.contains("tell number 11") && again.contains("tell number 12"),
        "{again}"
    );
    assert!(!again.contains("msg.read"), "{again}");
    assert_eq!(fleet.state()["mail"], before);
}

/// #2012: a repository this machine's host serves by its `--repo` flag alone has its CI read by
/// the coordinator's tick, a red main rings and a green head is timed, and its open PRs are no
/// part of what wakes the coordinator. One that `[repos]` names keeps its PRs there.
#[test]
fn the_tick_reads_ci_but_no_prs_of_a_repository_known_by_the_hosts_flag() {
    let fleet = ReviewHub::start(&[]);
    let h = fleet.home.path();
    let root = "agent:h/s/root";
    let up =
        serde_json::json!({ "agent": root, "host": "h", "kind": "claude", "state": "working" });
    fleet.post(1, "host:h", "agent.up", up, None);
    let role = serde_json::json!({ "agent": root, "level": "root-coordinator" });
    fleet.post(2, "host:h", "agent.role", role, None);
    let gh = h.join("gh");
    write_script(
        &gh,
        r#"#!/bin/sh
case "$*" in
  "pr list -R o/r "*) echo '[{"number":5,"title":"t","headRefName":"a","headRefOid":"1111","isCrossRepository":false,"isDraft":false,"url":"u","mergeable":"CONFLICTING","baseRefName":"main","statusCheckRollup":[]},{"number":6,"title":"t","headRefName":"b","headRefOid":"2222","isCrossRepository":false,"isDraft":false,"url":"u","mergeable":"MERGEABLE","baseRefName":"main","statusCheckRollup":[{"name":"test","status":"COMPLETED","conclusion":"SUCCESS","startedAt":"2026-01-01T00:00:00Z","completedAt":"2026-01-01T00:02:00Z"}]}]' ;;
  "api repos/o/r --jq .default_branch") echo main ;;
  "run list "*"--event push"*) echo '[{"workflowName":"ci","conclusion":"failure","status":"completed","attempt":1,"headSha":"cccccccccc","databaseId":3,"createdAt":"2026-01-01T00:00:00Z"}]' ;;
  "run list "*"--event pull_request"*) echo '[{"workflowName":"ci"}]' ;;
  "api repos/o/r/branches/main") echo '{"protection":{"required_status_checks":{"enforcement_level":"everyone","contexts":["test"]}}}' ;;
  "api repos/o/r/rules/branches/main") echo '[]' ;;
  *runs/3/jobs*) exit 1 ;;
  *contents*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  *) echo '[]' ;;
esac
"#,
    );
    let config = "[merge.repos.\"o/r\"]\ngate = \"gate.sh\"\n";
    std::fs::create_dir_all(h.join("cfg")).unwrap();
    std::fs::write(h.join("cfg/fleet.toml"), config).unwrap();
    // Both places the data folder can be, XDG's and a Mac's; only the platform's own is read.
    let flags = serde_json::json!({ "o/r": h.join("repo") });
    for data in [
        h.join("data/agent-fleet"),
        h.join("Library/Application Support/agent-fleet"),
    ] {
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("served-repos.json"), flags.to_string()).unwrap();
    }
    let tick = |args: &[&str]| {
        let out = fleet
            .cli()
            .args(["--as", root, "coordinator", "tick"])
            .args(args)
            .env("AGENT_FLEET_GH", &gh)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{err}");
        err
    };
    // What a tick sees of the fleet, as `--baseline` records it.
    let seen = || {
        tick(&["--baseline"]);
        std::fs::read_to_string(h.join("cfg/coordinator-tick.json")).unwrap()
    };
    let err = tick(&[]);
    let state = fleet.state();
    let mail = state["mail"].to_string();
    assert!(mail.contains("o/r@main"), "a red main rings: {mail}\n{err}");
    assert!(!mail.contains("o/r#"), "{mail}");
    let snapshot = seen();
    assert!(!snapshot.contains("o/r#"), "{snapshot}");
    assert_eq!(
        state["ci"]["o/r"].to_string().matches("2222").count(),
        2,
        "the green head is timed: {}\n{err}",
        state["ci"]
    );
    assert!(state["pr_states"]["o/r#5"].is_null(), "{state}");

    let listed = format!("{config}[repos]\n\"o/r\" = {:?}\n", h.join("repo"));
    std::fs::write(h.join("cfg/fleet.toml"), listed).unwrap();
    let snapshot = seen();
    assert!(snapshot.contains("o/r#5"), "{snapshot}");
}

/// #1415: `ask` refuses a long question before anything is raised, and says where the rest goes.
#[test]
fn ask_refuses_a_question_over_300_characters() {
    let home = tempfile::tempdir().unwrap();
    let ask = |question: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("AGENT_FLEET_")) {
            cmd.env_remove(k);
        }
        let out = cmd
            .args(["--hub", "http://127.0.0.1:9", "--as", "agent:laptop/s/lead"])
            .args(["ask", "task:p/1", question, "--image", "no-such-file"])
            .args(["--rule", "money", "--why", "It costs money."])
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("AGENT_FLEET_HOME", home.path().join("fleet"))
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = ask(&"я".repeat(301));
    assert!(err.contains("301 characters, at most 300"), "{err}");
    assert!(
        err.contains("--context") && err.contains("--option"),
        "{err}"
    );
    // 300 passes on, to the picture that is not there.
    let err = ask(&"я".repeat(300));
    assert!(err.contains("read no-such-file"), "{err}");
}

/// #1498: `ask` refuses a wall of text in `--context` before it reads or writes anything, and
/// says how to write it.
#[test]
fn ask_refuses_a_wall_of_text_in_context() {
    let home = tempfile::tempdir().unwrap();
    let ask = |context: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("AGENT_FLEET_")) {
            cmd.env_remove(k);
        }
        let out = cmd
            .args(["--hub", "http://127.0.0.1:9", "--as", "agent:laptop/s/lead"])
            .args(["ask", "task:p/1", "Ship it?", "--context", context])
            .args(["--rule", "money", "--why", "It costs money."])
            .args(["--image", "no-such-file"])
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("AGENT_FLEET_HOME", home.path().join("fleet"))
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = ask(&"word ".repeat(60));
    assert!(err.contains("at most 280; nothing was raised"), "{err}");
    assert!(err.contains("- owner/repo#101 "), "{err}");
    let err = ask("https://example.com/1 https://example.com/2");
    assert!(err.contains("has 2 links"), "{err}");
    // A list passes on, to the picture that is not there.
    let err = ask("- https://example.com/1 one\n- https://example.com/2 two");
    assert!(err.contains("read no-such-file"), "{err}");
}

/// #1741: without `--rule` and `--why` nothing is raised or spooled, and the answer is the
/// command to run again with both.
#[test]
fn ask_without_a_rule_or_a_reason_raises_nothing_and_says_how_to_ask_again() {
    let home = tempfile::tempdir().unwrap();
    for given in [
        &[][..],
        &["--rule", "money"],
        &["--why", "w", "--rule", " "],
        // A name that is not on the list (#2725): the printed command holds one that is.
        &["--rule", "weakening a guard", "--why", "w"],
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("AGENT_FLEET_")) {
            cmd.env_remove(k);
        }
        let out = cmd
            .args(["--hub", "http://127.0.0.1:9", "--as", "agent:laptop/s/lead"])
            .args(["ask", "task:p/1", "Ship it now?"])
            .args(given)
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("AGENT_FLEET_HOME", home.path().join("fleet"))
            .output()
            .unwrap();
        assert!(!out.status.success(), "{given:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("nothing was raised"), "{err}");
        assert!(err.contains("ask task:p/1 'Ship it now?'"), "{err}");
        assert!(
            err.contains("--why '<one sentence>'") || given.contains(&"w"),
            "{err}"
        );
        assert!(err.contains("\n  merge approval: "), "{err}");
        assert_eq!(
            err.contains("--rule other --why w\n"),
            given.contains(&"weakening a guard"),
            "{err}"
        );
    }
}

/// #761: `ask --image` reads and checks every picture before it raises anything, so a wrong file
/// is refused with no hub in reach and nothing written.
#[test]
fn ask_refuses_a_file_that_is_not_a_picture_before_raising() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("notes.txt");
    std::fs::write(&file, "<svg onload=alert(1)>").unwrap();
    // Hermetic: this test's own data dir, and nothing from the caller's fleet environment.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("AGENT_FLEET_")) {
        cmd.env_remove(k);
    }
    let out = cmd
        .args([
            "--hub",
            "http://127.0.0.1:9",
            "--as",
            "agent:laptop/s/lead",
            "ask",
            "task:p/1",
            "which one?",
            "--rule",
            "money",
            "--why",
            "It costs money.",
            "--image",
            file.to_str().unwrap(),
        ])
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("AGENT_FLEET_HOME", home.path().join("fleet"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("not a PNG, JPEG, GIF or WebP picture"),
        "{err}"
    );
    // Nowhere under this test's own home (data dir included, wherever the platform puts it) is
    // there a spool: nothing was queued for a later replay.
    fn spools(d: &Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|e| {
                let p = e.path();
                if p.is_dir() {
                    spools(&p)
                } else if p.file_name().is_some_and(|n| n == "spool.jsonl") {
                    vec![p]
                } else {
                    Vec::new()
                }
            })
            .collect()
    }
    assert_eq!(spools(home.path()), Vec::<std::path::PathBuf>::new());
}

/// `agent-fleet` whose ticket has stood in the queue under `root` for years, so that it goes
/// while no heavy job runs, however short of memory this machine is: a waiter keeps the ticket it
/// finds, and `exec` keeps the pid the ticket names.
fn waited(root: &Path) -> Command {
    let mut c = Command::new("sh");
    c.args([
        "-c",
        r#"mkdir -p "$1" && echo $$ >"$1/1.$$" && shift && exec "$@""#,
        "sh",
    ])
    .arg(root.join("heavy.waiting"))
    .arg(env!("CARGO_BIN_EXE_agent-fleet"));
    c
}

/// #2823: the ticket of an agent known by its pane alone names it, so the queue can rank it; no
/// hub is asked.
#[cfg(unix)]
#[test]
fn a_heavy_ticket_from_a_pane_names_the_panes_agent() {
    use std::io::{BufRead, Write};
    use std::time::{Duration, Instant};
    let home = tempfile::tempdir().unwrap();
    let (root, config) = (home.path().join("data"), home.path().join("config"));
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("fleet.toml"), "[heavy]\n").unwrap();
    // A herdr whose every pane holds `me`.
    let sock = home.path().join("herdr.sock");
    let herdr = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for s in herdr.incoming() {
            let mut s = s.unwrap();
            let mut line = String::new();
            let _ = std::io::BufReader::new(s.try_clone().unwrap()).read_line(&mut line);
            let _ = s.write_all(b"{\"id\":\"fleet\",\"result\":{\"agent\":{\"name\":\"me\"}}}\n");
        }
    });
    let run = |mut c: Command| {
        c.args(["run", "--heavy", "--", "sleep", "60"])
            .env("AGENT_FLEET_HOME", &root)
            .env("AGENT_FLEET_CONFIG_DIR", &config)
            .env("AGENT_FLEET_HOST", "h")
            .env_remove("AGENT_FLEET_AGENT")
            .env_remove("AGENT_FLEET_HEAVY")
            .env_remove("HERDR_ENV")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        c
    };
    let until = Instant::now() + Duration::from_secs(60);
    let wait = |what: &str, found: &dyn Fn() -> bool| {
        while !found() {
            assert!(Instant::now() < until, "{what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let mut first = run(waited(&root)).spawn().unwrap();
    wait("the first job never ran", &|| {
        root.join("heavy/running")
            .join(first.id().to_string())
            .exists()
    });
    let mut second = run(Command::new(env!("CARGO_BIN_EXE_agent-fleet")))
        .env("HERDR_ENV", "1")
        .env("HERDR_PANE_ID", "w:1")
        .env("HERDR_SESSION", "s")
        .env("HERDR_SOCKET_PATH", &sock)
        .spawn()
        .unwrap();
    let who = || {
        let waiting = std::fs::read_dir(root.join("heavy.waiting")).ok()?;
        let ticket = waiting.flatten().find(|f| {
            let name = f.file_name().into_string().unwrap_or_default();
            name.ends_with(&format!(".{}", second.id()))
        })?;
        let text = std::fs::read_to_string(ticket.path()).ok()?;
        text.lines().nth(7).map(str::to_string)
    };
    wait("the second job filed no ticket", &|| who().is_some());
    let named = who();
    // The waiter first: the seat the first job frees must not start it.
    for c in [&mut second, &mut first] {
        c.kill().unwrap();
        c.wait().unwrap();
    }
    assert_eq!(named.as_deref(), Some("agent:h/s/me"));
}

/// `run --heavy` with no `[heavy]` section in the machine's fleet.toml runs at once, in the
/// foreground: the command's stdout and exit code pass straight through. `AGENT_FLEET_HOME`
/// and `AGENT_FLEET_CONFIG_DIR` name the data and config dirs on every platform (XDG paths
/// differ on macOS).
#[test]
fn run_heavy_without_a_section_runs_at_once() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["run", "--heavy", "--", "sh", "-c", "echo hi; exit 41"])
        .closed_home(home.path())
        .env("AGENT_FLEET_HOME", home.path().join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", home.path().join("config"))
        .env_remove("AGENT_FLEET_INSTANCE")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(41),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("hi"));
    // No queue dir, no ticket: nothing was waited on.
    assert!(!home.path().join("data/heavy").exists());
    assert!(!home.path().join("data/heavy.waiting").exists());
}

/// #2481: what the pane's shell asks on macOS. A process that is not there is never `low`.
#[test]
fn lower_check_says_when_it_cannot_read() {
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["lower-check", "4294967295"])
        .closed_home("/nonexistent")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"cannot read\n");
}

/// `run --heavy -- sh` of a scratch home whose fleet.toml says `lower`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn heavy_sh(home: &std::path::Path, lower: bool) -> Command {
    let config = home.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let file = format!("brief = \"brief.md\"\n[priority]\nlower = {lower}\n");
    std::fs::write(config.join("fleet.toml"), file).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
    c.args(["run", "--heavy", "--", "sh"])
        .closed_home(home)
        .env("AGENT_FLEET_HOME", home.join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", &config)
        .env_remove("AGENT_FLEET_INSTANCE");
    c
}

/// #2367: a heavy job and what it starts run below the person's own programs, unless the
/// machine's fleet.toml switches that off.
#[cfg(target_os = "linux")]
#[test]
fn run_heavy_runs_below_unless_switched_off() {
    let script = "sh -c 'nice; true'; true";
    let home = tempfile::tempdir().unwrap();
    let said = |mut c: Command| -> i32 {
        let out = c.args(["-c", script]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
    };
    let lowered = said(heavy_sh(home.path(), true));
    assert!(lowered >= 10, "niceness {lowered}");
    // As the test itself runs, which may be lowered already.
    assert_eq!(said(heavy_sh(home.path(), false)), said(Command::new("sh")));
}

/// The base priority of `pid`: unlike `ps -o pri`, the processor time it used does not move it
/// (#2481).
#[cfg(target_os = "macos")]
fn base_priority(pid: i32) -> i32 {
    /// `PROC_PIDLISTTHREADS`, which `libc` does not name.
    const THREADS: i32 = 6;
    let mut ids = [0u64; 64];
    let room = std::mem::size_of_val(&ids) as i32;
    // SAFETY: the kernel writes at most `room` bytes into `ids`, plain integers.
    let got = unsafe { libc::proc_pidinfo(pid, THREADS, 0, ids.as_mut_ptr().cast(), room) };
    ids[..got.max(0) as usize / 8]
        .iter()
        .filter_map(|&id| {
            // SAFETY: plain integers and bytes; the kernel writes at most `want` bytes.
            unsafe {
                let mut info: libc::proc_threadinfo = std::mem::zeroed();
                let want = std::mem::size_of_val(&info) as i32;
                let at = std::ptr::from_mut(&mut info).cast();
                let got = libc::proc_pidinfo(pid, libc::PROC_PIDTHREADINFO, id, at, want);
                (got == want).then_some(info.pth_priority)
            }
        })
        .max()
        .expect("a thread of the process")
}

/// The same on a Mac. CI's runner is itself lowered: the test process stands at base 20 and
/// maximum 20, and so do a plain `sh`, a lowered job and one switched off, in 11 rounds, idle
/// and loaded (run 52003287988, #2481). No priority shows the clamp there, so there only the job
/// itself is checked; how it is started is checked in `src/platform/macos.rs`.
#[cfg(target_os = "macos")]
#[test]
fn run_heavy_runs_below_unless_switched_off() {
    use std::io::BufRead as _;
    let home = tempfile::tempdir().unwrap();
    // The base priority of the job's shell, which waits on its input meanwhile.
    let base_of = |mut c: Command| {
        let mut child = c
            .args(["-c", "echo $$; read -r _; exit 41"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut said)
            .unwrap();
        let base = base_priority(said.trim().parse().unwrap());
        drop(child.stdin.take());
        assert_eq!(child.wait().unwrap().code(), Some(41));
        base
    };
    let lowered = base_of(heavy_sh(home.path(), true));
    let off = base_of(heavy_sh(home.path(), false));
    if base_priority(std::process::id() as i32) > 20 {
        assert!(lowered <= 20, "base priority {lowered}");
        assert_eq!(off, base_of(Command::new("sh")));
    }
}

/// `run --heavy` with `[heavy]` in the machine's fleet.toml queues on the machine-wide dir:
/// the empty queue admits at once, the running mark names the job's pid, and its seat is
/// taken in the lock the host reports.
#[test]
fn run_heavy_queues_on_the_machine_dir() {
    let home = tempfile::tempdir().unwrap();
    let cfg = home.path().join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("fleet.toml"), "brief = \"brief.md\"\n[heavy]\n").unwrap();
    let out = waited(&home.path().join("data"))
        .args(["run", "--heavy", "--", "sh", "-c", "echo hi; exit 41"])
        .closed_home(home.path())
        .env("AGENT_FLEET_HOME", home.path().join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", &cfg)
        .env_remove("AGENT_FLEET_INSTANCE")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(41),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("hi"));
    let heavy = home.path().join("data/heavy");
    assert!(
        heavy.join("last").is_file(),
        "the admission stamp was written"
    );
    let owner = std::fs::read_to_string(heavy.join("owner")).unwrap();
    assert!(owner.trim().parse::<u32>().is_ok(), "{owner}");
    assert!(
        heavy.join("running").join(owner.trim()).is_file(),
        "the running mark names the job's pid"
    );
    // The admitted waiter's ticket went.
    let waiting = std::fs::read_dir(home.path().join("data/heavy.waiting"))
        .map(|r| r.count())
        .unwrap_or(0);
    assert_eq!(waiting, 0);
}

/// A `run --heavy` inside an admitted heavy job (a gate script running `cargo test` through
/// it) runs at once. With the default ceiling no second job is ever admitted, so a nested
/// one that queued would wait for its own parent for good.
#[test]
fn a_nested_run_heavy_runs_inside_its_parents_admission() {
    let home = tempfile::tempdir().unwrap();
    let cfg = home.path().join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("fleet.toml"), "brief = \"brief.md\"\n[heavy]\n").unwrap();
    let mut child = waited(&home.path().join("data"))
        .args(["run", "--heavy", "--", "sh", "-c"])
        .arg(r#""$BIN" run --heavy -- sh -c 'exit 7'"#)
        .env("BIN", env!("CARGO_BIN_EXE_agent-fleet"))
        .closed_home(home.path())
        .env("AGENT_FLEET_HOME", home.path().join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", &cfg)
        .env_remove("AGENT_FLEET_INSTANCE")
        .env_remove("AGENT_FLEET_HEAVY")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the nested run --heavy queued behind its own parent");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(7));
}

/// A detached `run --heavy` inside an admitted job is refused: it would skip the queue and
/// outlive its parent's seat, a second heavy job nothing shows.
#[test]
fn a_nested_run_heavy_detach_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let cfg = home.path().join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("fleet.toml"), "brief = \"brief.md\"\n[heavy]\n").unwrap();
    let errf = home.path().join("stderr");
    let mut child = waited(&home.path().join("data"))
        .args(["run", "--heavy", "--", "sh", "-c"])
        .arg(r#""$BIN" run --heavy --detach -- sleep 30"#)
        .env("BIN", env!("CARGO_BIN_EXE_agent-fleet"))
        .closed_home(home.path())
        .env("AGENT_FLEET_HOME", home.path().join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", &cfg)
        .env_remove("AGENT_FLEET_INSTANCE")
        .env_remove("AGENT_FLEET_HEAVY")
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&errf).unwrap())
        .spawn()
        .unwrap();
    // A regression that queued the nested run would hang on its own parent: fail instead.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the nested run --heavy --detach did not return");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let err = std::fs::read_to_string(&errf).unwrap();
    assert_ne!(status.code(), Some(0), "{err}");
    assert!(err.contains("inside a heavy job"), "{err}");
}

/// The queue dir is machine-wide, so the `[heavy]` switch is too: a named instance whose own
/// config dir holds no fleet.toml still queues when the machine's root config sets it.
#[test]
fn run_heavy_reads_the_machines_root_config_for_a_named_instance() {
    let home = tempfile::tempdir().unwrap();
    // Write the root config to both places `directories` puts it — XDG on Linux,
    // `~/Library/Application Support` on macOS; only the platform's own is read.
    for cfgroot in [
        home.path().join(".config/agent-fleet"),
        home.path().join("Library/Application Support/agent-fleet"),
    ] {
        std::fs::create_dir_all(&cfgroot).unwrap();
        std::fs::write(
            cfgroot.join("fleet.toml"),
            "brief = \"brief.md\"\n[heavy]\n",
        )
        .unwrap();
    }
    let out = waited(&home.path().join("data"))
        .args(["run", "--heavy", "--", "sh", "-c", "echo hi; exit 41"])
        .closed_home(home.path())
        .env("AGENT_FLEET_HOME", home.path().join("data/instances/inst"))
        .env("AGENT_FLEET_INSTANCE", "inst")
        .env_remove("AGENT_FLEET_CONFIG_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(41),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The queue sits at the machine data root — `data/` above `instances/inst`.
    assert!(
        home.path().join("data/heavy/last").is_file(),
        "queued on the machine dir"
    );
}

/// #840: an isolated test hub — an instance `agent-fleet instances` does not list and a data
/// dir none of the listed owns, rooted somewhere provably disposable — takes
/// `agent-fleet kill`; the caller's own real hub, a real named instance's and a squat on a
/// registered dir all stay refused. A test worker's stray hub no longer needs a person.
#[test]
fn kill_takes_a_test_hub_but_still_refuses_the_instances_own() {
    use std::time::{Duration, Instant};
    let home = tempfile::Builder::new()
        .prefix("af-kill-")
        .tempdir_in("/tmp")
        .unwrap();
    let h = home.path();
    let watch = Watch::new();
    watch.folder(h);
    let wt = h.join("wt");
    std::fs::create_dir(&wt).unwrap();
    // The caller's fleet home is the platform data dir its env spells (`h/data` on Linux,
    // `h/Library/…` on macOS — XDG_DATA_HOME is a Linux spell only, so the test hub gets its
    // own HOME too). A daemon's data dir under this tempdir is provably disposable.
    let hub = |home: &Path, xdg: &Path, instance: Option<&str>, db: &Path| {
        let sock = HubSocket::new();
        let addr = sock.addr.clone();
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.args(["hub", "--listen", &addr, "--db", db.to_str().unwrap()])
            .current_dir(&wt)
            .env("HOME", home)
            .env("XDG_DATA_HOME", xdg)
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME");
        if let Some(i) = instance {
            c.env("AGENT_FLEET_INSTANCE", i);
        }
        let mut daemon = sock.spawn(&mut c, &watch);
        let until = Instant::now() + Duration::from_secs(30);
        while std::net::TcpStream::connect(&addr).is_err() {
            assert!(Instant::now() < until, "the hub did not start");
            assert!(
                daemon.try_wait().unwrap().is_none(),
                "the hub exited at startup"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        daemon
    };
    // The caller's own hub: instance `default`, the data dir `agent-fleet instances` lists.
    let real = hub(h, &h.join("data"), None, &h.join("real.db"));
    // A real named instance's hub, under the caller's data root: registered by name and dir.
    let named = hub(h, &h.join("data"), Some("web"), &h.join("web.db"));
    // The stray test hub: `bench` is no registered instance and its data dir (its own
    // HOME/XDG under this tempdir) is no registered dir.
    let mut test = hub(
        &h.join("h-bench"),
        &h.join("d-bench"),
        Some("bench"),
        &h.join("bench.db"),
    );

    let pid = test.id();
    let out = run(h, &["kill", &pid.to_string()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains(&format!("killed {pid}")), "{said}");
    // A loaded machine can take long to let the killed hub end (#2432).
    let until = Instant::now() + Duration::from_secs(60);
    while test.try_wait().unwrap().is_none() {
        assert!(Instant::now() < until, "the test hub {pid} was not stopped");
        std::thread::sleep(Duration::from_millis(50));
    }

    for hub in [&real, &named] {
        let pid = hub.id();
        let out = run(h, &["kill", &pid.to_string()]);
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("REFUSED") && err.contains("agent-fleet daemon"),
            "{err}"
        );
    }
    for hub in [real, named, test] {
        watch.keep(hub);
    }
}

/// #456 point 8: `tell` and `broadcast` with a kind that is not an agent's exit non-zero, print
/// the agent kinds and write no `msg.sent`; a listed kind is sent in its wire spelling.
#[test]
fn a_tell_or_broadcast_of_a_refused_kind_writes_nothing() {
    use std::time::{Duration, Instant};
    let home = tempfile::tempdir().unwrap();
    let watch = Watch::new();
    watch.folder(home.path());
    let h = home.path();
    let now = chrono::Utc::now().to_rfc3339();
    let up = format!(
        r#"{{"id":"01J0000000000000000000000A","v":1,"type":"agent.up","ts":"{now}","actor":{{"kind":"host","id":"host:h"}},"project":"p","data":{{"agent":"agent:h/s/t-1","host":"h","state":"idle"}}}}"#
    );
    let db = h.join("hub.db");
    // A root coordinator t-1 and an implementer t-2 under it: t-1's broadcast reaches t-2.
    let up2 = up.replace("t-1", "t-2").replace("000A", "000C");
    let role2 = format!(
        r#"{{"id":"01J0000000000000000000000D","v":1,"type":"agent.role","ts":"{now}","actor":{{"kind":"host","id":"host:h"}},"project":"p","data":{{"agent":"agent:h/s/t-2","level":"implementer","lead":"agent:h/s/t-1"}}}}"#
    );
    let role = format!(
        r#"{{"id":"01J0000000000000000000000B","v":1,"type":"agent.role","ts":"{now}","actor":{{"kind":"host","id":"host:h"}},"project":"p","data":{{"agent":"agent:h/s/t-1","level":"root-coordinator"}}}}"#
    );
    log(
        &db,
        &[
            ("01J0000000000000000000000A", "agent.up", &up),
            ("01J0000000000000000000000B", "agent.role", &role),
            ("01J0000000000000000000000C", "agent.up", &up2),
            ("01J0000000000000000000000D", "agent.role", &role2),
        ],
    );
    let sock = HubSocket::new();
    let addr = sock.addr.clone();
    let token = h.join("token");
    let bin = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.args(["--token-file", token.to_str().unwrap()])
            .args(args)
            .env("HOME", h)
            .env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .env_remove("HERDR_ENV");
        c
    };
    watch.keep(
        sock.spawn(
            bin(&["hub", "--listen", &addr, "--db", db.to_str().unwrap()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
            &watch,
        ),
    );
    let until = Instant::now() + Duration::from_secs(30);
    while std::net::TcpStream::connect(&addr).is_err() || !token.exists() {
        assert!(Instant::now() < until, "the hub did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let hub = format!("http://{addr}");
    let cli = |args: &[&str]| {
        let mut all = vec!["--hub", &hub, "--host-name", "h", "--as", "agent:h/s/me"];
        all.extend(args);
        bin(&all).output().unwrap()
    };
    for args in [
        &["tell", "t-1", "ping", "r", "hi"][..],
        &["tell", "t-1", "TELL-DIGEST", "r", "hi"],
        &["broadcast", "--all", "PING", "r", "hi"],
    ] {
        let out = cli(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}: {err}");
        assert!(
            err.contains("use one of:") && err.contains(" GO "),
            "{args:?}: {err}"
        );
    }
    let state = http(
        &addr,
        "GET",
        std::fs::read_to_string(&token).unwrap().trim(),
        "",
    )
    .1;
    assert!(
        !state.contains("\"ping\"") && !state.contains("PING"),
        "{state}"
    );
    assert!(!state.contains("TELL-DIGEST"), "{state}");
    let out = cli(&["tell", "t-1", "note", "r", "hi"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state = http(
        &addr,
        "GET",
        std::fs::read_to_string(&token).unwrap().trim(),
        "",
    )
    .1;
    assert!(state.contains(r#""kind":"NOTE""#), "sent as NOTE: {state}");
    // A broadcast of an accepted kind reaches the agent that is up, upper-cased.
    let out = bin(&[
        "--hub",
        &hub,
        "--host-name",
        "h",
        "--as",
        "agent:h/s/t-1",
        "broadcast",
        "--all",
        "gO",
        "r",
        "hi",
    ])
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state = http(
        &addr,
        "GET",
        std::fs::read_to_string(&token).unwrap().trim(),
        "",
    )
    .1;
    assert!(state.contains(r#""kind":"GO""#), "broadcast as GO: {state}");
}

/// #1268, #1313, #1316: a READY that would start no review, or one at a commit that is not the PR's
/// head, exits non-zero with the right form and writes no `msg.sent`, `--force` or not. One that
/// names the head is sent, and ends with it when it names another commit after it.
#[test]
fn a_ready_that_starts_no_review_is_refused_and_writes_nothing() {
    use std::time::{Duration, Instant};
    let home = tempfile::tempdir().unwrap();
    let watch = Watch::new();
    watch.folder(home.path());
    let h = home.path();
    let now = chrono::Utc::now().to_rfc3339();
    let up = format!(
        r#"{{"id":"01J0000000000000000000000A","v":1,"type":"agent.up","ts":"{now}","actor":{{"kind":"host","id":"host:h"}},"project":"p","data":{{"agent":"agent:h/s/t-1","host":"h","state":"idle"}}}}"#
    );
    let db = h.join("hub.db");
    log(&db, &[("01J0000000000000000000000A", "agent.up", &up)]);
    let head = "0123456789abcdef0123456789abcdef01234567";
    let gh = h.join("gh");
    write_script(
        &gh,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*headRefOid*) echo {head} ;;\n*) echo '{{\"state\":\"OPEN\"}}' ;;\nesac\n"
        ),
    );
    let sock = HubSocket::new();
    let addr = sock.addr.clone();
    let token = h.join("token");
    let bin = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.args(["--token-file", token.to_str().unwrap()])
            .args(args)
            .env("HOME", h)
            .env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env("AGENT_FLEET_GH", &gh)
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .env_remove("HERDR_ENV");
        c
    };
    watch.keep(
        sock.spawn(
            bin(&["hub", "--listen", &addr, "--db", db.to_str().unwrap()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
            &watch,
        ),
    );
    let until = Instant::now() + Duration::from_secs(30);
    while std::net::TcpStream::connect(&addr).is_err() || !token.exists() {
        assert!(Instant::now() < until, "the hub did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let hub = format!("http://{addr}");
    let cli = |args: &[&str]| {
        let mut all = vec!["--hub", &hub, "--host-name", "h", "--as", "agent:h/s/me"];
        all.extend(args);
        bin(&all).output().unwrap()
    };
    let state = || {
        let token = std::fs::read_to_string(&token).unwrap();
        http(&addr, "GET", token.trim(), "").1
    };
    let with_head = format!("READY o/r#7 <what is done> {head}");
    let foreign = "fedcba9876543210fedcba9876543210fedcba98";
    let other = format!("done at {foreign}");
    let full = format!("done at {head}");
    for (reference, text, form) in [
        ("o/r#7", "done", with_head.as_str()),
        ("o/r#7", &other, &with_head),
        ("r#7", &full, "<owner/repo>#7"),
    ] {
        for force in [&[][..], &["--force"]] {
            let mut args = vec!["tell"];
            args.extend(force);
            args.extend(["t-1", "READY", reference, text]);
            let out = cli(&args);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{args:?}: {err}");
            assert!(
                err.contains("READY refused") && err.contains(form),
                "{args:?}: {err}"
            );
            let state = state();
            assert!(!state.contains("READY"), "{args:?} wrote: {state}");
        }
    }
    let both = format!("{full}, after {foreign} of x/y");
    let out = cli(&["tell", "t-1", "READY", "o/r#7", &both]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let state = state();
    assert!(state.contains(r#""kind":"READY""#), "{state}");
    assert!(state.contains(r#""o/r#7""#), "its PR is open: {state}");
    assert!(state.contains(&format!("{both} (head: {head})")), "{state}");
    // #1586: another worker's READY goes out too, and it hears why the PR does not move. The
    // implementer hears nothing.
    for (who, noted) in [("agent:h/s/me", false), ("agent:h/s/other", true)] {
        let text = format!("again {full}");
        let args = ["--hub", &hub, "--host-name", "h", "--as", who];
        let tell = ["tell", "t-1", "READY", "o/r#7", &text];
        let out = bin(&[&args[..], &tell[..]].concat()).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{who}: {err}");
        assert_eq!(err.contains("does not move o/r#7"), noted, "{who}: {err}");
        assert_eq!(err.contains("you own no task"), noted, "{who}: {err}");
    }
}

/// #608: offline, `dep add` on a task the replica and the spool both lack is refused up front
/// (the hub would reject it on replay). A task the spool creates counts: see `spool_creates`.
#[test]
fn an_offline_dep_add_is_refused_for_a_task_neither_replica_nor_spool_has() {
    let home = tempfile::tempdir().unwrap();
    let fleet = home.path().join("fleet");
    std::fs::create_dir_all(&fleet).unwrap();
    log(&fleet.join("replica.db"), &[]);
    std::fs::write(fleet.join("token"), "t\n").unwrap();
    let fleet_cli = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("AGENT_FLEET_")) {
            cmd.env_remove(k);
        }
        cmd.args(["--hub", "http://127.0.0.1:9", "--as", "agent:laptop/s/lead"])
            .args(args)
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("AGENT_FLEET_HOME", &fleet)
            .output()
            .unwrap()
    };
    let out = fleet_cli(&["dep", "add", "task:p/new", "task:p/other"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no task task:p/new"), "{err}");
    assert!(err.contains("retry when the hub is back"), "{err}");
    assert!(!fleet.join("spool.jsonl").exists());
}

/// #1538 through the real command: `hook signal` refuses a lead's `Stop` on a question with no
/// card and writes no `turn_end`; the retry of that turn passes and writes it.
#[test]
fn hook_signal_refuses_a_leads_turn_on_a_question_with_no_card() {
    use std::io::{BufRead, Write};
    let fleet = ReviewHub::start(&[]);
    let h = fleet.home.path();
    // A herdr whose every pane holds `lead`, a claude.
    let sock = h.join("herdr.sock");
    let herdr = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for s in herdr.incoming() {
            let mut s = s.unwrap();
            let mut line = String::new();
            let _ = std::io::BufReader::new(s.try_clone().unwrap()).read_line(&mut line);
            let _ = s.write_all(
                b"{\"id\":\"fleet\",\"result\":{\"agent\":{\"name\":\"lead\",\"agent\":\"claude\"}}}\n",
            );
        }
    });
    let text = include_str!("../src/signal/card/fixtures/missed-limit.jsonl");
    let transcript = h.join("session.jsonl");
    std::fs::write(&transcript, text).unwrap();
    let last: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    let mut input = serde_json::json!({
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "transcript_path": &transcript,
        "last_assistant_message": last["message"]["content"][0]["text"],
    });
    let stop = |input: &serde_json::Value| {
        let mut c = fleet
            .cli()
            .args(["hook", "signal"])
            .env("HERDR_ENV", "1")
            .env("HERDR_PANE_ID", "w:1")
            .env("HERDR_SESSION", "s")
            .env("HERDR_SOCKET_PATH", &sock)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let turn_ends = || -> i64 {
        rusqlite::Connection::open(h.join("hub.db"))
            .unwrap()
            .query_row(
                "SELECT count(*) FROM events WHERE type = 'agent.signal' AND json LIKE '%turn_end%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };

    // A check that runs out of time on a loaded machine lets the turn end: run it again.
    let mut tries = 0;
    loop {
        let before = turn_ends();
        let out = stop(&input);
        if !out.is_empty() {
            let out: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(out["decision"], "block", "{out}");
            assert_eq!(turn_ends(), before, "a refused end is no turn_end");
            break;
        }
        tries += 1;
        assert!(tries < 10, "never refused");
    }

    input["stop_hook_active"] = true.into();
    let before = turn_ends();
    let mut tries = 0;
    while turn_ends() == before {
        assert_eq!(stop(&input), "", "once a turn");
        tries += 1;
        assert!(tries < 10, "no turn_end");
    }
}

/// #1559: a host whose data dir is disposable does not take a multiplexer it was not given.
/// Every start here is refused or ended at once, and its paths are all inside the temp dir.
#[test]
fn a_scratch_host_takes_no_multiplexer_it_was_not_given() {
    use std::io::{BufRead as _, BufReader};
    let t = tempfile::tempdir().unwrap();
    let watch = Watch::new();
    watch.folder(t.path());
    let config = t.path().join("config");
    std::fs::create_dir(&config).unwrap();
    let sock = t.path().join("no-herdr.sock");
    let host = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.args(["host", "--session", "s"])
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", t.path())
            .env("AGENT_FLEET_HOME", t.path().join("data"))
            .env("AGENT_FLEET_CONFIG_DIR", &config)
            .env("HERDR_SOCKET_PATH", &sock);
        c
    };
    let refused = |mux: &str, names: &[&str]| {
        std::fs::write(config.join("fleet.toml"), format!("mux = \"{mux}\"\n")).unwrap();
        let out = host(&[]).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{err}");
        assert!(err.contains("a scratch host"), "{err}");
        for n in names {
            assert!(err.contains(n), "{n}: {err}");
        }
    };
    refused("herdr", &["HERDR_SOCKET_PATH", "--herdr-socket"]);
    refused("tmux", &["TMUX_TMPDIR"]);
    refused("orca", &["Orca"]);

    std::fs::write(config.join("fleet.toml"), "mux = \"herdr\"\n").unwrap();
    let mut child = host(&["--herdr-socket", sock.to_str().unwrap()])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    watch.process(child.id());
    // Among its first lines, before it connects to anything.
    let said = BufReader::new(child.stderr.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .take(3)
        .any(|l| l.contains("SCRATCH host"));
    drop(watch);
    let _ = child.wait();
    assert!(said);
}

/// The test's own pipes are no person's terminal: no code is asked for, so none is printed.
#[test]
fn pair_prints_no_code_without_a_persons_terminal() {
    let home = tempfile::tempdir().unwrap();
    let out = run(home.path(), &["pair"]);
    assert!(!out.status.success());
    assert_eq!(out.stdout, b"");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("in a terminal of your own"), "{said}");
}

/// `merge --batch` takes the checkout a host serves by `--repo`, and without one refuses before
/// it looks at any PR, in a dry run too.
#[test]
fn a_batch_finds_a_checkout_known_only_by_the_hosts_flag() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let dry = || {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .args([
                "--as",
                "agent:h/s/a",
                "merge",
                "--batch",
                "o/r",
                "--dry-run",
            ])
            .closed_home(home.path())
            .env("AGENT_FLEET_CONFIG_DIR", home.path().join("config"))
            .env("AGENT_FLEET_HOME", &data)
            .env("AGENT_FLEET_HUB", "http://127.0.0.1:1")
            .env_remove("AGENT_FLEET_TOKEN_FILE")
            .env_remove("AGENT_FLEET_INSTANCE")
            .output()
            .unwrap();
        assert!(!out.status.success(), "there is no hub: {out:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let refused = "not in a checkout of o/r, and o/r is not connected";
    let err = dry();
    assert!(err.contains(refused), "{err}");
    let served = format!("{{\"o/r\":\"{}\"}}", home.path().display());
    std::fs::write(data.join("served-repos.json"), served).unwrap();
    let err = dry();
    assert!(!err.contains(refused), "{err}");
}

/// #2252: a lead's READY of a head that stood in its worker's tree is refused with the worker's
/// name and writes nothing.
#[test]
fn a_leads_ready_of_its_workers_head_is_refused_and_writes_nothing() {
    use std::time::{Duration, Instant};
    let home = tempfile::tempdir().unwrap();
    let watch = Watch::new();
    watch.folder(home.path());
    let h = home.path();
    let now = chrono::Utc::now().to_rfc3339();
    let head = "0123456789abcdef0123456789abcdef01234567";
    let (lead, dv) = ("agent:h/s/lead", "agent:h/s/dv");
    let row = |n: u32, ty: &str, re: &str, data: serde_json::Value| {
        let id = format!("01J000000000000000000000{n:02}");
        let json = serde_json::json!({"id": id, "v": 1, "type": ty, "ts": now,
            "actor": {"kind": "host", "id": "host:h"}, "project": "p", "data": data});
        let mut json = json;
        if !re.is_empty() {
            json["re"] = re.into();
        }
        (id, ty.to_string(), json.to_string())
    };
    let up = |n, id: &str| {
        row(
            n,
            "agent.up",
            "",
            serde_json::json!({"agent": id, "host": "h", "state": "idle"}),
        )
    };
    let rows = [
        up(1, lead),
        up(2, dv),
        row(
            3,
            "agent.role",
            "",
            serde_json::json!({"agent": lead, "level": "domain-lead"}),
        ),
        row(
            4,
            "agent.role",
            "",
            serde_json::json!({"agent": dv, "level": "implementer", "lead": lead}),
        ),
        row(
            5,
            "spawn.requested",
            "",
            serde_json::json!({"name": "dv", "agent": dv, "host": "h",
            "session": "s", "repo": "o/r", "branch": "dv", "profile": "claude", "brief": "x",
            "why": "work"}),
        ),
        row(
            6,
            "spawn.result",
            "01J00000000000000000000005",
            serde_json::json!({"agent": dv, "ok": true, "worktree": "/t/dv"}),
        ),
        row(
            7,
            "worktree.state",
            "",
            serde_json::json!({"host": "h", "path": "/t/dv", "repo": "/r",
            "head": head, "unpushed": 0, "dirty": 0, "files": [], "last_commit": now}),
        ),
    ];
    let db = h.join("hub.db");
    let rows: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|(i, t, j)| (i.as_str(), t.as_str(), j.as_str()))
        .collect();
    log(&db, &rows);
    let gh = h.join("gh");
    write_script(
        &gh,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*headRefOid*) echo {head} ;;\n*) echo '{{\"state\":\"OPEN\"}}' ;;\nesac\n"
        ),
    );
    let sock = HubSocket::new();
    let addr = sock.addr.clone();
    let token = h.join("token");
    let bin = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.args(["--token-file", token.to_str().unwrap()])
            .args(args)
            .env("HOME", h)
            .env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env("AGENT_FLEET_GH", &gh)
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .env_remove("HERDR_ENV");
        c
    };
    watch.keep(
        sock.spawn(
            bin(&["hub", "--listen", &addr, "--db", db.to_str().unwrap()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
            &watch,
        ),
    );
    let until = Instant::now() + Duration::from_secs(30);
    while std::net::TcpStream::connect(&addr).is_err() || !token.exists() {
        assert!(Instant::now() < until, "the hub did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let hub = format!("http://{addr}");
    let tell = |who: &str, to: &str| {
        let text = format!("done at {head}");
        bin(&["--hub", &hub, "--host-name", "h", "--as", who])
            .args(["tell", to, "READY", "o/r#7", &text])
            .output()
            .unwrap()
    };
    let state = || {
        let token = std::fs::read_to_string(&token).unwrap();
        http(&addr, "GET", token.trim(), "").1
    };
    let out = tell(lead, "dv");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(
        err.contains("dv's tree") && err.contains("pass it on as INFO"),
        "{err}"
    );
    assert!(!state().contains("\"kind\":\"READY\""));
    let out = tell(dv, "lead");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The worker's READY reached the lead: a report waits until that is read.
    let read = bin(&["--hub", &hub, "--host-name", "h", "--as", lead])
        .arg("read")
        .output()
        .unwrap();
    assert!(read.status.success());
    let out = tell(lead, "dv");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// #2227: the coordinator in its chat writes as the coordinator, and a pane opened by a
/// terminal server that was started from the chat does not. Nothing the fleet starts is handed
/// the chat's id.
#[test]
fn a_seated_chat_writes_as_the_coordinator_and_hands_its_id_to_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let watch = Watch::new();
    watch.folder(dir.path());
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("coordinator-seat.json"),
        r#"{"version":1,"attempt":"a","state":"seated","session":"fleet","program":"claude",
            "url":"http://127.0.0.1:1","token_file":"/none","thread":"mcp:chat"}"#,
    )
    .unwrap();
    let sock = HubSocket::new();
    let addr = sock.addr.clone();
    let command = |args: &[&str], pane: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        cmd.args(args)
            .closed_home(dir.path())
            .env("AGENT_FLEET_HOME", &data)
            .env("AGENT_FLEET_HOST", "h")
            .env("AGENT_FLEET_HUB", format!("http://{addr}"))
            .env("T3CODE_THREAD_ID", "mcp:chat");
        for var in [
            "AGENT_FLEET_AGENT",
            "AGENT_FLEET_INSTANCE",
            "AGENT_FLEET_TOKEN_FILE",
            "HERDR_ENV",
            "HERDR_PANE_ID",
            "HERDR_SESSION",
            "HERDR_SOCKET_PATH",
            "TMUX",
            "TMUX_PANE",
            "ORCA_PANE_KEY",
        ] {
            cmd.env_remove(var);
        }
        if let Some(pane) = pane {
            cmd.env("TMUX_PANE", pane);
        }
        cmd
    };
    let db = data.join("hub.db");
    let hub = ["hub", "--listen", &addr, "--db", db.to_str().unwrap()];
    watch.keep(sock.spawn(&mut command(&hub, None), &watch));
    // Who the hub was told each question is from.
    let senders = || -> Vec<String> {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let mut rows = conn
            .prepare("SELECT json FROM events WHERE type = 'ask.raised'")
            .unwrap();
        rows.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|json| {
                let e: serde_json::Value = serde_json::from_str(&json.unwrap()).unwrap();
                e["actor"]["id"].as_str().unwrap().to_string()
            })
            .collect()
    };
    let ask = [
        "ask",
        "task:p/1",
        "Ship it now?",
        "--rule",
        "money",
        "--why",
        "A test.",
    ];

    let out = command(&ask, Some("%1")).output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("who is writing"), "{said}");
    assert_eq!(senders(), [""; 0]);

    let out = command(&ask, None).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(senders(), ["agent:h/fleet/coordinator"]);

    // Its hook reads the chat's id as `main` kept it, not from the environment.
    let program = env!("CARGO_BIN_EXE_agent-fleet");
    let look = |pane: Option<&str>| {
        use std::io::Write as _;
        let mut child = command(&["hook", "look"], pane)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let input = serde_json::json!({"tool_name": "Bash",
            "tool_input": {"command": format!("{program} ps")}});
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(look(None).contains(r#""permissionDecision":"allow""#));
    assert_eq!(look(Some("%1")), "");

    // A job the chat starts is the chat's own, in the foreground and detached.
    let mut run = vec!["run", "--heavy", "--", program];
    run.extend(ask);
    run[5] = "task:p/2";
    let out = command(&run, None).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(senders(), ["agent:h/fleet/coordinator"; 2]);
    run[1] = "--detach";
    run[5] = "task:p/3";
    let out = command(&run, None).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while senders().len() < 3 {
        assert!(
            std::time::Instant::now() < until,
            "the detached job asked nothing"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(senders(), ["agent:h/fleet/coordinator"; 3]);
}

/// #2272: std's `eprintln!` panics when the write fails, which ended a hub at its first line on a
/// full disk or once its pane was gone. The line is lost and the hub serves.
#[test]
fn a_hub_whose_stderr_cannot_be_written_serves_all_the_same() {
    let gone_pane = || {
        let (read, write) = std::io::pipe().unwrap();
        drop(read);
        std::process::Stdio::from(write)
    };
    // /dev/full is Linux's: a full disk.
    let full = std::fs::File::options().write(true).open("/dev/full");
    let full = full.ok().map(|f| ("a full disk", f.into()));
    assert_eq!(full.is_some(), std::path::Path::new("/dev/full").exists());
    for (what, stderr) in [Some(("a gone pane", gone_pane())), full]
        .into_iter()
        .flatten()
    {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let sock = HubSocket::new();
        let addr = sock.addr.clone();
        let db = h.join("hub.db");
        let mut hub = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        hub.args(["--token-file", h.join("token").to_str().unwrap()])
            .args(["hub", "--listen", &addr, "--db", db.to_str().unwrap()])
            .env("HOME", h)
            .env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env("AGENT_FLEET_GH", "false")
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .env_remove("HERDR_ENV")
            .stdout(std::process::Stdio::null())
            .stderr(stderr);
        // `spawn` returns once the hub answers, and fails when it ends first.
        let watch = Watch::new();
        watch.folder(h);
        let mut child = sock.spawn(&mut hub, &watch);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let ended = child.try_wait().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert!(ended.is_none(), "{what}: the hub ended: {ended:?}");
    }
}

/// A hub of `exe` in `home` with `[log] file = true`, its old output `stderr`.
fn logging_hub(
    watch: &Watch,
    exe: &Path,
    home: &Path,
    stderr: std::process::Stdio,
) -> std::process::Child {
    std::fs::write(home.join("fleet.toml"), "[log]\nfile = true\n").unwrap();
    let sock = HubSocket::new();
    let addr = sock.addr.clone();
    let mut hub = Command::new(exe);
    hub.args(["--token-file", home.join("token").to_str().unwrap()])
        .args(["hub", "--listen", &addr, "--db"])
        .arg(home.join("hub.db"))
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("AGENT_FLEET_HOME", home.join("fleet"))
        .env("AGENT_FLEET_CONFIG_DIR", home)
        // No real `gh`: one that outlives the hub writes into its HOME after it is removed.
        .env("AGENT_FLEET_GH", "false")
        .env_remove("AGENT_FLEET_INSTANCE")
        .env_remove("HERDR_ENV")
        .stdout(std::process::Stdio::null())
        .stderr(stderr);
    sock.spawn(&mut hub, watch)
}

/// Waits until `path` holds `what` `times` over, and gives its text.
fn said(path: &Path, what: &str, times: usize) -> String {
    said_within(path, what, times, std::time::Duration::from_secs(60))
}

/// `said`, for a wait given in full.
fn said_within(path: &Path, what: &str, times: usize, wait: std::time::Duration) -> String {
    let until = std::time::Instant::now() + wait;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.matches(what).count() >= times {
            return text;
        }
        assert!(
            std::time::Instant::now() < until,
            "{what:?} {times} times in {text:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// #2272: the lines are in the file with their time, and on the old output without it. What was
/// written is there after a SIGKILL.
#[test]
fn a_hubs_lines_reach_its_file_and_its_old_output_and_outlive_a_kill() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let old = h.join("old-output");
    let stderr = std::fs::File::create(&old).unwrap();
    let exe = Path::new(env!("CARGO_BIN_EXE_agent-fleet"));
    let watch = Watch::new();
    let mut hub = logging_hub(&watch, exe, h, stderr.into());
    let shown = said(&old, "agent-fleet hub: ", 1);
    let _ = hub.kill();
    let _ = hub.wait();
    let file = std::fs::read_to_string(h.join("fleet/log/hub.log")).unwrap();
    let first = file.lines().next().unwrap();
    assert!(first[..21].ends_with("Z "), "{first}");
    assert_eq!(shown.lines().next().unwrap(), &first[21..]);
}

/// #2272: an old output that takes nothing costs the file and the hub nothing.
#[test]
fn a_hub_with_a_dead_old_output_writes_its_file_and_serves() {
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    let mut outputs = vec![("a gone pane", std::process::Stdio::from(write))];
    // /dev/full is Linux's: a full disk under the old output.
    if let Ok(full) = std::fs::File::options().write(true).open("/dev/full") {
        outputs.push(("a full disk", full.into()));
    }
    for (what, stderr) in outputs {
        let home = tempfile::tempdir().unwrap();
        let exe = Path::new(env!("CARGO_BIN_EXE_agent-fleet"));
        let watch = Watch::new();
        let mut hub = logging_hub(&watch, exe, home.path(), stderr);
        said(
            &home.path().join("fleet/log/hub.log"),
            "agent-fleet hub: ",
            1,
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        let ended = hub.try_wait().unwrap();
        let _ = hub.kill();
        let _ = hub.wait();
        assert!(ended.is_none(), "{what}: the hub ended: {ended:?}");
    }
}

/// #2272: a hub that execs its new binary goes on in the same file and on the same old output,
/// no line twice.
#[test]
fn a_hubs_exec_goes_on_in_its_file_and_on_its_old_output() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let exe = h.join("agent-fleet");
    let built = env!("CARGO_BIN_EXE_agent-fleet");
    let copy = |to: &Path| {
        let st = Command::new("cp").arg(built).arg(to).status().unwrap();
        assert!(st.success());
    };
    copy(&exe);
    let old = h.join("old-output");
    let stderr = std::fs::File::create(&old).unwrap();
    let watch = Watch::new();
    let mut hub = logging_hub(&watch, &exe, h, stderr.into());
    let log = h.join("fleet/log/hub.log");
    let listening = "listening on";
    said(&old, listening, 1);
    let new = h.join("agent-fleet.new");
    copy(&new);
    std::fs::rename(&new, &exe).unwrap();
    // A new binary whose first `--version` is slow is asked again after `RETRY` (60 s): the poll,
    // the check, that retry and a second check take about 80 s; 150 s leaves room for a slow Mac.
    let shown = said_within(&old, listening, 2, std::time::Duration::from_secs(150));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let ended = hub.try_wait().unwrap();
    let _ = hub.kill();
    let _ = hub.wait();
    assert!(ended.is_none(), "{ended:?}");
    let file = std::fs::read_to_string(&log).unwrap();
    for (name, text) in [("the old output", &shown), ("the file", &file)] {
        let replaced = text.matches("binary replaced").count();
        assert_eq!(replaced, 1, "{name}: {text}");
    }
    // Every line of the file, once each, in order: none lost over the exec and none twice.
    let shown = std::fs::read_to_string(&old).unwrap();
    let lines: Vec<&str> = file.lines().map(|l| &l[21..]).collect();
    assert_eq!(shown.lines().collect::<Vec<_>>(), lines);
}

/// #2193: a shell with a chat's thread id and a pane's mark speaks for neither, through every
/// way a writer is found.
#[test]
fn a_chats_shell_with_a_panes_mark_writes_as_nobody() {
    let home = tempfile::tempdir().unwrap();
    let chat = serde_json::json!({"version": 1, "chats": [{"name": "w", "session": "s",
        "program": "claude", "url": "u", "token_file": "/t", "thread": "c"}]});
    std::fs::write(home.path().join("taken-chats.json"), chat.to_string()).unwrap();
    std::fs::write(home.path().join("token"), "t\n").unwrap();
    let ask = |thread: &str, named: bool, args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        cmd.args(args)
            .env_clear()
            .env("HOME", home.path())
            .env("AGENT_FLEET_HOME", home.path())
            .env("AGENT_FLEET_HUB", "http://127.0.0.1:1")
            .env("T3CODE_THREAD_ID", thread)
            .env("CLAUDECODE", "1")
            .env("HERDR_ENV", "1")
            .env("HERDR_PANE_ID", "w:1")
            .env("HERDR_SOCKET_PATH", home.path().join("no.sock"))
            .stdin(std::process::Stdio::null());
        if named {
            cmd.env("AGENT_FLEET_AGENT", "agent:h/s/the-panes");
        }
        let out = cmd.output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    // Neither the pane nor the name the pane's shell was given.
    for named in [false, true] {
        let (_, err) = ask("c", named, &["read"]);
        assert!(err.contains("so it is nobody here"), "{err}");
    }
    let (out, _) = ask("c", true, &["hook", "unread"]);
    assert_eq!(out, "");
    let (_, err) = ask("c", false, &["--as", "agent:h/s/y", "read"]);
    assert!(!err.contains("nobody here"), "{err}");
    // A thread no file names: the pane's shell is who it was.
    let (_, err) = ask("another", false, &["read"]);
    assert!(err.contains("which agent this pane holds"), "{err}");
}

/// What a shell of the taken chat "c" gets for `args`, under tmux when `marked`. The hub
/// answers every request with an empty state and a code.
fn in_taken_chat(home: &Path, marked: bool, args: &[&str], stdin: &str) -> Output {
    use std::io::Write;
    let chat = serde_json::json!({"version": 1, "chats": [{"name": "w", "session": "s",
        "program": "claude", "url": "u", "token_file": "/t", "thread": "c"}]});
    std::fs::write(home.join("taken-chats.json"), chat.to_string()).unwrap();
    std::fs::write(home.join("token"), "t\n").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
    cmd.args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("AGENT_FLEET_HOME", home)
        .env(
            "AGENT_FLEET_HUB",
            // An empty state, and for `ui --link` a code.
            hub_answering(
                "200 OK",
                r#"{"last":null,"hosts":{},"tasks":{},"blockers":{},"mail":{},"worktrees":{},"worktree_procs":{},"unknown":0,"agents":{},"asks":{},"code":"0123456789abcdef"}"#,
            ),
        )
        .env("T3CODE_THREAD_ID", "c")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if marked {
        cmd.env("TMUX_PANE", "%1");
    }
    let mut child = cmd.spawn().unwrap();
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

#[test]
fn a_marked_chat_does_not_ask_for_a_restart_as_the_host() {
    let home = tempfile::tempdir().unwrap();
    let out = in_taken_chat(home.path(), true, &["restart", "--all"], "");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("so it is nobody here"), "{err}");
}

#[test]
fn no_taken_chat_gets_the_operators_sign_in_address() {
    let home = tempfile::tempdir().unwrap();
    for marked in [false, true] {
        let out = in_taken_chat(home.path(), marked, &["ui", "--link"], "");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("signs in as the operator"),
            "{marked}: {out:?}"
        );
    }
}

#[test]
fn the_kill_guard_holds_in_a_marked_chat() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".git")).unwrap();
    let call = serde_json::json!({"tool_name": "Bash", "cwd": home.path(),
        "tool_input": {"command": "git checkout x"}});
    let out = in_taken_chat(home.path(), true, &["hook", "bash"], &call.to_string());
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

/// #2501: work that belongs to no goal is not hung on one, and a task hung wrongly is taken off
/// by whoever may hang it there.
#[test]
fn a_task_is_kept_off_a_goal_and_taken_off_one() {
    const LEAD: &str = "agent:h/s/lead";
    // A goal from before the interview: a new one would hold the lead to one task (#3035).
    let created = r#"{"goal":"goal:ship","project":"s","text":"ship"}"#;
    let fleet = ReviewHub::start_by(&[("agent:h/s/lead", "goal.created", created)]);
    let run = |me: &str, args: &[&str]| {
        let out = fleet.cli().args(["--as", me]).args(args).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), format!("{said}{err}"))
    };
    let ok = |args: &[&str]| {
        let (ok, said) = run(LEAD, args);
        assert!(ok, "{args:?}: {said}");
        said
    };
    let goal_of = |task: &str| fleet.state()["tasks"][task]["goal"]["goal"].clone();
    ok(&["task", "add", "task:s/1", "--goal", "ship"]);
    assert_eq!(goal_of("task:s/1"), "goal:ship");
    // The writer's own open work hangs on a goal: the next task would inherit it.
    ok(&["task", "add", "task:s/2", "--no-goal"]);
    assert!(goal_of("task:s/2").is_null());
    ok(&["task", "add", "task:s/3"]);
    assert_eq!(goal_of("task:s/3"), "goal:ship");

    let (done, said) = run("agent:h/s/other", &["task", "off-goal", "task:s/1"]);
    assert!(!done && said.contains("takes it off"), "{said}");
    assert_eq!(goal_of("task:s/1"), "goal:ship");
    let said = ok(&["task", "off-goal", "task:s/1"]);
    assert!(said.contains("is off goal:ship"), "{said}");
    assert!(goal_of("task:s/1").is_null());
    assert!(ok(&["task", "off-goal", "task:s/1"]).contains("on no goal"));
    // `task add --no-goal` of a task that hangs takes it off too.
    ok(&["task", "add", "task:s/3", "--no-goal"]);
    assert!(goal_of("task:s/3").is_null());

    let (done, said) = run(
        LEAD,
        &["task", "add", "task:s/4", "--no-goal", "--goal", "ship"],
    );
    assert!(!done && said.contains("cannot be used with"), "{said}");
}

/// A server that answers as OneDev does of one project, whose open pull request 2 has `head`
/// on its branch.
fn onedev_of_one_pull(head: &'static str) -> String {
    use std::io::{BufRead as _, BufReader, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let mut lines = BufReader::new(c.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            while lines
                .next()
                .and_then(Result::ok)
                .is_some_and(|l| !l.is_empty())
            {}
            let at = first.split(' ').nth(1).unwrap_or_default();
            let body = if at == "/~api/users/me" {
                r#"{"id":1,"name":"robot"}"#.to_string()
            } else if at.ends_with("/comments") {
                "[]".to_string()
            } else if at == "/~api/pull-request-comments" {
                "5".to_string()
            } else if at.starts_with("/~api/pulls?") && at.contains("%222%22") {
                r#"[{"id":7,"number":2,"status":"OPEN","sourceProjectId":2,"sourceBranch":"feat"}]"#
                    .to_string()
            } else if at.starts_with("/~api/pulls?") {
                "[]".to_string()
            } else if at.starts_with("/~api/projects?") {
                r#"[{"id":2,"path":"team/app"}]"#.to_string()
            } else {
                format!(r#"{{"commitHash":"{head}"}}"#)
            };
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

/// OneDev's updates of a pull request keep a head a force push threw away, so a `READY` and a
/// verdict are taken at the head of now and at no other (#2141).
#[test]
fn a_ready_and_a_verdict_on_onedev_are_taken_only_at_the_head_of_now() {
    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const GONE: &str = "89abcdef0123456789abcdef0123456789abcdef";
    let fleet = ReviewHub::start(&[]);
    let h = fleet.home.path();
    let url = onedev_of_one_pull(HEAD);
    std::fs::create_dir_all(h.join("cfg")).unwrap();
    std::fs::write(h.join("onedev-token"), "test").unwrap();
    std::fs::write(
        h.join("cfg/fleet.toml"),
        format!(
            "[forge.\"team/app\"]\nkind = \"onedev\"\nurl = \"{url}/team/app\"\ntoken_file = \"{}\"\n",
            h.join("onedev-token").display()
        ),
    )
    .unwrap();
    for (n, name) in [(1, "me"), (2, "lead")] {
        let up = serde_json::json!({
            "agent": format!("agent:h/s/{name}"), "host": "h", "kind": "claude", "state": "working",
        });
        fleet.post(n, "host:h", "agent.up", up, None);
    }
    // Any `gh` call fails the command that makes it.
    let gh = h.join("gh");
    write_script(&gh, "#!/bin/sh\necho 'gh was asked' >&2\nexit 1\n");
    let run = |who: &str, args: &[&str]| {
        let who = format!("agent:h/s/{who}");
        let out = fleet
            .cli()
            .args(["--as", &who])
            .args(args)
            .env("AGENT_FLEET_GH", &gh)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), format!("{text}{err}"))
    };
    let ready = |reference: &str, sha: &str| {
        let text = format!("done at {sha}");
        run("me", &["tell", "lead", "READY", reference, &text])
    };
    let (ok, said) = ready("team/app#pr2", GONE);
    assert!(
        !ok && said.contains("does not name the PR's head"),
        "{said}"
    );
    assert!(said.contains("READY team/app#pr2 "), "{said}");
    let (ok, said) = ready("team/app#pr9", HEAD);
    assert!(
        !ok && said.contains("may not read that project's code"),
        "{said}"
    );
    let (ok, said) = ready("team/app#pr2", HEAD);
    assert!(ok, "{said}");

    let (ok, said) = run("lead", &["verdict", "team/app#pr2", "READY", GONE]);
    assert!(
        !ok && said.contains("is not the head of team/app#pr2 now"),
        "{said}"
    );
    let (ok, said) = run("lead", &["verdict", "team/app#pr2", "READY", HEAD]);
    assert!(ok && said.contains("a person merges it at"), "{said}");
    assert!(said.contains("/team/app/~pulls/2"), "{said}");

    for target in ["team/app#pr2", "team/app#2"] {
        let (ok, said) = run("lead", &["merge", target, HEAD]);
        assert!(!ok && said.contains("write `required_jobs = "), "{said}");
    }
    let (ok, said) = run("lead", &["merge", "team/app", "--batch"]);
    assert!(!ok && said.contains("/team/app/~pulls"), "{said}");
}

/// #2674 end to end: an agent asks, the person presses `yes` on the board, and the card lets
/// one retire through. Every write goes through the hub, which refuses what it would.
#[test]
fn an_agent_retires_with_a_card_it_raised_and_the_person_answered() {
    local_retire(Case::Card);
}

/// #2674: the tree nobody is up in, with unsaved work: an agent does not delete it.
#[test]
fn an_agent_does_not_delete_the_unsaved_work_of_a_tree_nobody_is_in() {
    let home = tempfile::tempdir().unwrap();
    let (repo, tree) = (home.path().join("repo"), home.path().join("tree"));
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status()
            .unwrap();
        assert!(done.success(), "{args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "work",
        tree.to_str().unwrap(),
    ]);
    let unsaved = tree.join("unsaved");
    std::fs::write(&unsaved, "work").unwrap();
    let out = run(
        home.path(),
        &[
            "retire",
            "--worktree",
            tree.to_str().unwrap(),
            "--decide=delete",
        ],
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("a person's own command"), "{err}");
    assert!(unsaved.exists(), "{err}");
}

/// #2894: Antigravity reads a refusal off stdout and passes a call whose hook exits with anything
/// but 0; a pass says nothing, as `{}` and `allow` approve what agy itself would ask about.
#[test]
fn the_guard_answers_antigravity_in_its_own_form() {
    let home = tempfile::tempdir().unwrap();
    let hook = |call: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .args(["hook", "bash", "--agy"])
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .env_remove("AGENT_FLEET_CONFIG_DIR")
            .env_remove("HERDR_ENV")
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // It may not read what it is fed: a closed pipe is no failure here.
        let _ = child.stdin.take().unwrap().write_all(call.as_bytes());
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{call}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let run_command = |line: &str| {
        format!(r#"{{"toolCall":{{"name":"run_command","args":{{"CommandLine":"{line}"}}}}}}"#)
    };
    assert_eq!(hook(&run_command("echo ok")), "");
    assert_eq!(hook(r#"{"toolCall":{"name":"view_file","args":{}}}"#), "");
    for call in [run_command("pkill -0 -f no-such-probe"), "not json".into()] {
        let said: serde_json::Value = serde_json::from_str(&hook(&call)).unwrap();
        assert_eq!(said["decision"], "deny", "{call}");
    }
}

/// #2725: the hub takes a `merge.done` and refuses the title written beside it: the PR is merged,
/// the title is tried once and one line says so. A hub that takes both has the title.
#[test]
fn a_merge_whose_title_the_hub_refuses_is_still_a_merge() {
    use std::io::Read as _;
    use std::sync::{Arc, Mutex};
    let sha = "0123456789abcdef0123456789abcdef01234567";
    for refuses in [false, true] {
        let fleet = ReviewHub::start(&[]);
        let h = fleet.home.path();
        let gh = h.join("gh");
        write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in *contents*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;; esac\necho '{{\"state\":\"MERGED\",\"headRefOid\":\"{sha}\",\"baseRefName\":\"main\",\"mergeable\":\"UNKNOWN\",\"mergeCommit\":{{\"oid\":\"m1\"}},\"title\":\"A title\"}}'\n"
            ),
        );
        // The hub behind a door that sees every request, one a connection.
        let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = door.local_addr().unwrap().to_string();
        let tried = Arc::new(Mutex::new(0));
        let (hub, count) = (fleet.addr.clone(), tried.clone());
        std::thread::spawn(move || {
            for mut c in door.incoming().flatten() {
                let (mut asked, mut buf) = (Vec::new(), [0; 4096]);
                let (head, body) = loop {
                    let n = c.read(&mut buf).unwrap_or(0);
                    asked.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&asked).into_owned();
                    if n == 0 {
                        break (text, String::new());
                    }
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().unwrap())
                    });
                    if body.len() >= length.unwrap_or(0) {
                        break (head.to_string(), body.to_string());
                    }
                };
                if body.contains("\"pr.state\"") {
                    *count.lock().unwrap() += 1;
                    if refuses {
                        let _ = write!(
                            c,
                            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 19\r\nconnection: close\r\n\r\n{{\"error\":\"refused\"}}"
                        );
                        continue;
                    }
                }
                let lines: Vec<_> = (head.lines())
                    .filter(|l| !l.to_ascii_lowercase().starts_with("connection:"))
                    .collect();
                let Ok(mut on) = std::net::TcpStream::connect(&hub) else {
                    continue;
                };
                let _ = write!(
                    on,
                    "{}\r\nconnection: close\r\n\r\n{body}",
                    lines.join("\r\n")
                );
                let _ = std::io::copy(&mut on, &mut c);
            }
        });
        let out = ReviewHub::bin(h, &at)
            .env("AGENT_FLEET_GH", &gh)
            .args(["--as", "agent:h/s/lead", "merge", "o/r#7", sha])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        assert_eq!(*tried.lock().unwrap(), 1, "one try: {err}");
        let lines = err.lines().filter(|l| l.contains("title was not logged"));
        assert_eq!(lines.count(), usize::from(refuses), "{err}");
        let state = fleet.state();
        let title = &state["pr_states"]["o/r#7"]["state"]["title"];
        assert_eq!(title.as_str(), (!refuses).then_some("A title"), "{state}");
        let spool = h.join("data/agent-fleet/spool.jsonl");
        let left = std::fs::read_to_string(spool).unwrap_or_default();
        assert!(!left.contains("pr.state"), "sent again later: {left}");
    }
}

/// #2894: agy's own payload, with what the fleet's hook line sets for one that asks nothing.
#[test]
fn the_guard_of_an_antigravity_that_asks_nothing_refuses_more() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let (tree, scratch) = (root.join("a tree"), root.join("it's"));
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let hook = |line: &str, wide: bool| {
        let call = serde_json::json!({ "cwd": tree, "toolCall": {
            "name": "run_command", "args": { "CommandLine": line } } });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        cmd.args(["hook", "bash", "--agy"])
            .env("HOME", &root)
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("TMPDIR", &scratch)
            .current_dir(&tree)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        for name in ["INSTANCE", "HOME", "CONFIG_DIR", "WIDE", "TREE", "SCRATCH"] {
            cmd.env_remove(format!("AGENT_FLEET_{name}"));
        }
        cmd.env_remove("HERDR_ENV").env_remove("CLAUDE_PROJECT_DIR");
        if wide {
            cmd.env("AGENT_FLEET_WIDE", "1")
                .env("AGENT_FLEET_TREE", &tree)
                .env("AGENT_FLEET_SCRATCH", &scratch);
        }
        let mut child = cmd.spawn().unwrap();
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(call.to_string().as_bytes());
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{line}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    for line in ["rm -rf ~", "git push --force origin main", "gh pr merge"] {
        assert_eq!(hook(line, false), "", "{line}");
        assert!(hook(line, true).contains("deny"), "{line}");
    }
    assert!(hook("tmux kill-server", true).contains("deny"));
    for line in ["rm -rf sub", "rm -rf \"$TMPDIR/x\"", "git status"] {
        assert_eq!(hook(line, true), "", "{line}");
    }
}

/// #3035: rolled back to a release with the stages off, the lead who paused a goal still resumes
/// it by the command; no other command of the stages writes.
#[test]
fn with_the_stages_off_goal_resume_is_written() {
    let (board, lead) = ("human:board", "agent:h/s/lead");
    let fleet = ReviewHub::start_by(&[
        (
            board,
            "goal.created",
            r#"{"goal":"goal:a","project":"s","text":"A"}"#,
        ),
        (
            board,
            "goal.given",
            r#"{"goal":"goal:a","lead":"agent:h/s/lead"}"#,
        ),
        (
            board,
            "goal.workflow",
            r#"{"goal":"goal:a","mode":"interview"}"#,
        ),
        (
            lead,
            "goal.paused",
            r#"{"goal":"goal:a","why":"w","ends":"e"}"#,
        ),
    ]);
    let run = |args: &[&str]| {
        let out = fleet
            .cli()
            .args(["--as", lead])
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), err)
    };
    let paused = |fleet: &ReviewHub| {
        fleet.state()["goals"]["goal:a"]
            .to_string()
            .contains("paused")
    };
    assert!(paused(&fleet));
    let (ok, err) = run(&["goal", "resume", "a"]);
    assert!(ok, "{err}");
    assert!(!paused(&fleet), "{}", fleet.state()["goals"]["goal:a"]);
    let (ok, err) = run(&["goal", "pause", "a", "--why", "w", "--ends", "e"]);
    assert!(!ok && err.contains("does not write"), "{err}");
    let round = fleet.home.path().join("round.json");
    let asked = r#"{"round":1,"questions":[]}"#;
    std::fs::write(&round, asked).unwrap();
    for args in [
        &["goal", "stage", "a", "design"][..],
        &["goal", "ask", "a", "--file", round.to_str().unwrap()],
    ] {
        let (ok, err) = run(args);
        assert!(!ok && err.contains("does not write"), "{args:?}: {err}");
    }
}
