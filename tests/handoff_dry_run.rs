//! `agent-fleet handoff --dry-run`, run as built against a real hub: it says what the real
//! command would ask for, or refuses as that one does, and leaves nothing behind (#2791).

mod common;

use common::{HubSocket, Watch};
use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FLEET: &str = r#"session = "s"
brief = "brief.md"
[profiles.big]
kind = "claude"
args = ["--model", "opus"]
prefix = "b-"
host = "far"
[profiles.small]
kind = "claude"
args = ["--model", "sonnet"]
prefix = "s-"
[profiles.away]
kind = "claude"
prefix = "a-"
host = "far"
[[rules]]
profile = "small"
"#;

struct Fleet {
    _tmp: tempfile::TempDir,
    _watch: Watch,
    /// The machine of whoever asks: its home, config and checkout. The hub's files are not in it.
    machine: PathBuf,
    hub_db: PathBuf,
    /// The hub's process, whose environment is the one `program` gives.
    hub_pid: u32,
    token: PathBuf,
    addr: String,
}

fn program(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
    c.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("AGENT_FLEET_HOME", home.join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", home.join("cfg"));
    c
}

impl Fleet {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let watch = Watch::new();
        watch.folder(&root);
        let (machine, hub) = (root.join("machine"), root.join("hub"));
        let checkout = machine.join("co");
        for dir in [
            &hub,
            &machine.join("cfg"),
            &checkout.join(".agent-fleet"),
            &machine.join("tree"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let git = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&checkout)
            .env("HOME", &machine)
            .status();
        assert!(git.unwrap().success());
        std::fs::write(checkout.join(".agent-fleet/fleet.toml"), FLEET).unwrap();
        std::fs::write(
            checkout.join(".agent-fleet/brief.md"),
            "You are @@NAME@@. @@EXTRA@@\n@@HANDOFF@@\n",
        )
        .unwrap();
        std::fs::write(
            machine.join("cfg/fleet.toml"),
            format!("[repos]\n\"o/r\" = {:?}\n", checkout.to_str().unwrap()),
        )
        .unwrap();
        let (hub_db, token) = (hub.join("hub.db"), hub.join("token"));
        let socket = HubSocket::new();
        let addr = socket.addr.clone();
        let mut serve = program(&hub);
        serve
            .arg("--token-file")
            .arg(&token)
            .args(["hub", "--listen", &addr, "--db"])
            .arg(&hub_db);
        let served = socket.spawn(&mut serve, &watch);
        let hub_pid = served.id();
        watch.keep(served);
        Self {
            _tmp: tmp,
            _watch: watch,
            machine,
            hub_db,
            hub_pid,
            token,
            addr,
        }
    }

    /// Writes one event `n`, about the request `re`.
    fn event(&self, n: u8, kind: &str, by: &str, re: Option<u8>, data: serde_json::Value) {
        let id = |n: u8| format!("01J000000000000000000000{n:02}");
        let mut event = serde_json::json!({
            "id": id(n), "v": 1, "type": kind, "ts": chrono::Utc::now().to_rfc3339(),
            "actor": { "kind": by.split(':').next().unwrap(), "id": by },
            "project": "p", "data": data,
        });
        if let Some(re) = re {
            event["re"] = id(re).into();
        }
        let event = event.to_string();
        let token = std::fs::read_to_string(&self.token).unwrap();
        let mut c = std::net::TcpStream::connect(&self.addr).unwrap();
        write!(
            c,
            "POST /events HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{event}",
            self.addr,
            token.trim(),
            event.len()
        )
        .unwrap();
        let answer: Vec<String> = BufReader::new(c).lines().map_while(Result::ok).collect();
        assert!(answer[0].contains("200"), "{kind}: {answer:?}");
    }

    /// Agent `name` of `profile` on host `h`, spawned into `tree`; takes the events `n`, `n` + 1.
    fn spawned(&self, n: u8, name: &str, profile: &str, tree: &Path) {
        let agent = format!("agent:h/s/{name}");
        self.event(
            n,
            "spawn.requested",
            "agent:h/s/boss",
            None,
            serde_json::json!({
                "name": name, "agent": agent, "host": "h", "session": "s", "repo": "o/r",
                "branch": format!("{name}-work"), "profile": profile, "brief": "b", "why": "t",
            }),
        );
        self.event(
            n + 1,
            "spawn.result",
            "host:h",
            Some(n),
            serde_json::json!({ "agent": agent, "ok": true, "pane": "w:1", "worktree": tree }),
        );
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = program(&self.machine);
        c.args(["--hub", &format!("http://{}", self.addr), "--token-file"])
            .arg(&self.token)
            .args(["--host-name", "h"])
            .args(args)
            .current_dir(self.machine.join("co"));
        c
    }

    fn events(&self) -> Vec<String> {
        let db = rusqlite::Connection::open(&self.hub_db).unwrap();
        let mut all = db.prepare("SELECT id FROM events ORDER BY id").unwrap();
        let ids = all.query_map([], |r| r.get(0)).unwrap();
        ids.map(Result::unwrap).collect()
    }

    /// Runs the dry run and asserts that the log and the machine's files are as they were.
    fn dry(&self, args: &[&str]) -> Output {
        let before = (self.events(), files(&self.machine));
        let out = self.command(args).arg("--dry-run").output().unwrap();
        assert_eq!(self.events(), before.0, "{args:?} wrote an event");
        let after = files(&self.machine);
        let paths = before.1.keys().chain(after.keys());
        let changed: Vec<_> = paths
            .filter(|p| before.1.get(*p) != after.get(*p))
            .collect();
        assert!(changed.is_empty(), "{args:?} changed {changed:?}");
        out
    }
}

/// Every path under `dir` with its time of change and its content.
fn files(dir: &Path) -> BTreeMap<PathBuf, (std::time::SystemTime, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let content = match meta.is_file() {
                true => std::fs::read(&path).unwrap(),
                false => Vec::new(),
            };
            if meta.is_dir() {
                open.push(path.clone());
            }
            found.insert(path, (meta.modified().unwrap(), content));
        }
    }
    found
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

const ME: [&str; 2] = ["--as", "agent:h/s/boss"];

#[test]
fn a_dry_run_shows_the_successor_and_leaves_nothing_behind() {
    let fleet = Fleet::new();
    let tree = fleet.machine.join("tree");
    // A host that lets a lead's successor take its name.
    let health = serde_json::json!({ "host": "h", "disk_free": 1, "disk_total": 2, "agents": 1,
        "renames": true, "succeeds": true });
    fleet.event(1, "host.health", "host:h", None, health);
    // The case of the issue: a lead whose own profile starts its agents on another host.
    fleet.spawned(10, "lead", "big", &tree);
    let role = serde_json::json!({ "agent": "agent:h/s/lead", "level": "domain-lead",
        "lead": "agent:h/s/boss", "domain": "o/r" });
    fleet.event(12, "agent.role", "agent:h/s/boss", None, role);
    fleet.spawned(20, "worker", "small", &tree);
    let role = serde_json::json!({ "agent": "agent:h/s/worker", "level": "implementer",
        "lead": "agent:h/s/lead" });
    fleet.event(22, "agent.role", "agent:h/s/boss", None, role);
    let up = serde_json::json!({ "agent": "agent:h/s/worker", "host": "h", "state": "idle" });
    fleet.event(23, "agent.up", "host:h", None, up);

    let args = [
        &ME[..],
        &[
            "handoff",
            "lead",
            "--set",
            "EXTRA=mind the gap",
            "--note",
            "half done",
        ],
    ]
    .concat();
    let out = fleet.dry(&args);
    let (said, warned) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{warned}");
    assert!(
        !fleet.machine.join("data").exists(),
        "it made a data folder"
    );
    assert!(
        said.starts_with("dry run: nothing was asked for, nothing was written\n"),
        "{said}"
    );
    for line in [
        "profile   big (kind claude)",
        "model     opus",
        "host      h",
        "name      lead-next, then lead once it is up",
        &format!("place     {} on lead-work", tree.display()),
        "level     domain-lead",
        "lead      agent:h/s/boss",
    ] {
        assert!(said.lines().any(|l| l == line), "{line:?} in {said}");
    }
    assert!(
        said.contains("\nnot known: the host's limits. The host checks them, "),
        "{said}"
    );
    assert!(
        said.contains("mind the gap") && said.contains("half done"),
        "{said}"
    );
    assert!(
        warned.contains("warning: lead leads agent:h/s/worker:"),
        "{warned}"
    );
    assert!(warned.contains("background shells are unknown"), "{warned}");

    // A profile whose args name no model: it may stand elsewhere, so none is claimed.
    fleet.spawned(30, "roamer", "away", &tree);
    let out = fleet.dry(
        &[
            &ME[..],
            &["handoff", "roamer", "--to", "away", "--set", "EXTRA=x"],
        ]
        .concat(),
    );
    assert!(
        text(&out.stdout).contains("\nmodel     not known: the profile's args have no --model\n"),
        "{out:?}"
    );

    // The real one says the same warnings and asks for what the dry run showed.
    let before = fleet.events();
    let log = fleet.machine.with_file_name("real.err");
    let mut real = fleet
        .command(&args)
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while fleet.events() == before && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // It waits for a host, and there is none.
    real.kill().unwrap();
    real.wait().unwrap();
    assert_eq!(fleet.events().len(), before.len() + 1);
    assert_eq!(std::fs::read_to_string(&log).unwrap(), warned);
    let db = rusqlite::Connection::open(&fleet.hub_db).unwrap();
    let event: String = db
        .query_row(
            "SELECT json FROM events ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let event: serde_json::Value = serde_json::from_str(&event).unwrap();
    let asked = &event["data"];
    assert_eq!(asked["name"], "lead-next");
    assert_eq!(asked["profile"], "big");
    let brief = asked["brief"].as_str().unwrap().trim_end();
    assert!(said.trim_end().ends_with(brief), "{said}\n---\n{brief}");
}

#[test]
fn a_dry_run_refuses_as_the_real_command_does() {
    let fleet = Fleet::new();
    let tree = fleet.machine.join("tree");
    fleet.spawned(10, "w", "small", &tree);
    fleet.spawned(20, "lost", "small", &fleet.machine.join("gone"));
    fleet.spawned(30, "moving", "small", &tree);
    let open = serde_json::json!({ "name": "s-moving", "agent": "agent:h/s/s-moving", "host": "h",
        "session": "s", "repo": "o/r", "branch": "moving-work", "profile": "small", "brief": "b",
        "why": "t", "replaces": "agent:h/s/moving", "worktree": tree });
    fleet.event(32, "spawn.requested", "agent:h/s/boss", None, open);

    let gone = fleet.machine.join("gone");
    let gone = gone.to_str().unwrap();
    let set = ["--set", "EXTRA=x"];
    let as_me = |args: &[&'static str]| [&ME[..], &["handoff"], args, &set].concat();
    let refusals: Vec<(Vec<&str>, &str)> = vec![
        (as_me(&["nobody", "--to", "small"]), "has no spawn record"),
        (
            as_me(&["moving", "--to", "small"]),
            "cannot be handed off now",
        ),
        (as_me(&["w"]), "has no fallback; pass --to"),
        (as_me(&["w", "--to", "none"]), "no profile \"none\""),
        (as_me(&["w", "--to", "away"]), "is pinned to host far"),
        (
            as_me(&["lost", "--to", "small"]),
            "is gone, so nothing was requested",
        ),
        (
            as_me(&["w", "--to", "small", "--fresh"]),
            "is live: hand it over without",
        ),
        (
            [
                &as_me(&["lost", "--to", "small"])[..],
                &["--worktree", gone],
            ]
            .concat(),
            "is no live worktree on h",
        ),
        (
            [&ME[..], &["handoff", "w", "--to", "small"]].concat(),
            "pass each with `--set KEY=VALUE`",
        ),
        (
            vec!["handoff", "w", "--to", "small", "--set", "EXTRA=x"],
            "who is writing?",
        ),
    ];
    for (args, why) in refusals {
        let dry = fleet.dry(&args);
        let before = fleet.events();
        let real = fleet.command(&args).output().unwrap();
        assert_eq!(
            fleet.events(),
            before,
            "{args:?}: the real one was not refused"
        );
        assert!(text(&real.stderr).contains(why), "{args:?}: {real:?}");
        assert_eq!(text(&dry.stderr), text(&real.stderr), "{args:?}");
        assert_eq!(dry.status.code(), real.status.code(), "{args:?}");
        assert!(!dry.status.success() && dry.stdout.is_empty(), "{dry:?}");
    }

    // A gone tree and `--fresh`: what the refusal above names as the way through.
    let out = fleet.dry(&as_me(&["lost", "--to", "small", "--fresh"]));
    let said = text(&out.stdout);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        said.contains("\nplace     a new worktree on lost-work\n"),
        "{said}"
    );
}

/// The pane whose program the stand-in herdr does not show.
const MUTE: &str = "w:60";

/// A herdr that answers `pane.process_info` with a claude started with `args`, on a socket that
/// `HERDR_SOCKET_PATH` names.
fn herdr(sock: &Path, pid: u32, args: &[&str]) {
    let argv: Vec<&str> = std::iter::once("claude")
        .chain(args.iter().copied())
        .collect();
    let info = |processes: serde_json::Value| {
        serde_json::json!({ "id": "fleet", "result": { "process_info": {
            "foreground_process_group_id": pid, "foreground_processes": processes } } })
    };
    let runs = info(serde_json::json!([{ "pid": pid, "argv": argv }]));
    let none = info(serde_json::json!([]));
    let listener = std::os::unix::net::UnixListener::bind(sock).unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming().map_while(Result::ok) {
            let mut asked = String::new();
            BufReader::new(&conn).read_line(&mut asked).unwrap();
            assert!(asked.contains("pane.process_info"), "{asked}");
            let info = if asked.contains(MUTE) { &none } else { &runs };
            writeln!(&conn, "{info}").unwrap();
        }
    });
}

/// #3075: a lead started by hand cannot be handed over; its own lead takes it in, and then it can.
#[test]
fn a_lead_started_by_hand_is_taken_in_by_its_lead_and_can_then_be_handed_over() {
    let fleet = Fleet::new();
    let co = fleet.machine.join("co").canonicalize().unwrap();
    let toml = format!(
        "{FLEET}[profiles.free]\nkind = \"claude\"\nargs = [\"--dangerously-skip-permissions\"]\nprefix = \"f-\"\n[profiles.codex]\nkind = \"codex\"\nprefix = \"c-\"\n"
    );
    std::fs::write(co.join(".agent-fleet/fleet.toml"), toml).unwrap();
    let health = serde_json::json!({ "host": "h", "disk_free": 1, "disk_total": 2, "agents": 2,
        "renames": true, "succeeds": true });
    fleet.event(1, "host.health", "host:h", None, health);
    for (n, name, lead) in [(10, "boss", None), (20, "hand", Some("agent:h/s/boss"))] {
        let agent = format!("agent:h/s/{name}");
        let up = serde_json::json!({ "agent": agent, "host": "h", "state": "idle",
            "kind": "claude", "pane": format!("w:{n}") });
        fleet.event(n, "agent.up", "host:h", None, up);
        let mut role = serde_json::json!({ "agent": agent, "level": "domain-lead" });
        if let Some(lead) = lead {
            role["lead"] = lead.into();
        }
        fleet.event(n + 1, "agent.role", "agent:h/s/boss", None, role);
    }
    let usage = serde_json::json!({ "agent": "agent:h/s/hand", "cwd": co });
    fleet.event(30, "agent.usage", "host:h", None, usage);
    // Three that are not taken in: where they run, where they started, and what they run with.
    let tree = fleet.machine.join("tree");
    for (n, name, host, cwd, pane) in [
        (40, "abroad", "h2", &co, "w:40"),
        (50, "lost", "h", &tree, "w:50"),
        (60, "mute", "h", &co, MUTE),
    ] {
        let (agent, by) = (format!("agent:{host}/s/{name}"), format!("host:{host}"));
        let up = serde_json::json!({ "agent": agent, "host": host, "state": "idle",
            "kind": "claude", "pane": pane });
        fleet.event(n, "agent.up", &by, None, up);
        let role = serde_json::json!({ "agent": agent, "level": "domain-lead",
            "lead": "agent:h/s/boss" });
        fleet.event(n + 1, "agent.role", "agent:h/s/boss", None, role);
        let usage = serde_json::json!({ "agent": agent, "cwd": cwd });
        fleet.event(n + 2, "agent.usage", &by, None, usage);
    }
    let sock = fleet.machine.with_file_name("herdr.sock");
    herdr(
        &sock,
        fleet.hub_pid,
        &["--model", "opus", "--", "my own words"],
    );
    let run = |args: &[&str]| {
        let mut c = fleet.command(args);
        c.env("HERDR_SOCKET_PATH", &sock).env("HERDR_SESSION", "s");
        c.stdin(std::process::Stdio::null()).output().unwrap()
    };
    let handoff = [
        &ME[..],
        &["handoff", "hand", "--set", "EXTRA=x", "--dry-run"],
    ]
    .concat();
    let out = run(&handoff);
    assert!(text(&out.stderr).contains("has no spawn record"), "{out:?}");

    let before = fleet.events();
    let itself = ["--as", "agent:h/s/hand"];
    for (who, name, profile, why) in [
        (itself, "hand", "small", "cannot take itself in"),
        (ME, "hand", "none", "no profile \"none\""),
        (ME, "hand", "codex", "profile \"codex\" runs codex"),
        (
            ME,
            "hand",
            "free",
            "only a person takes hand in with this profile",
        ),
        (ME, "abroad", "small", "abroad runs on h2: run this there"),
        (ME, "lost", "small", "neither the connected checkout"),
        // How it was started cannot be read: nothing says that the successor asks as much.
        (
            ME,
            "mute",
            "small",
            "only a person takes mute in with this profile",
        ),
    ] {
        let out = run(&[&who[..], &["take-in", name, "--profile", profile]].concat());
        assert!(!out.status.success(), "{name} {profile}: {out:?}");
        assert!(text(&out.stderr).contains(why), "{name} {profile}: {out:?}");
    }
    assert_eq!(fleet.events(), before, "a refusal wrote an event");

    let out = run(&[&ME[..], &["take-in", "hand", "--profile", "small"]].concat());
    let said = text(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    for line in [
        "hand: o/r, in the main checkout.",
        "A later handover closes this pane and starts its successor in a new one.",
        "  as started:  claude --model opus",
        "  successor:   claude --model sonnet (profile small)",
        "hand is taken in.",
    ] {
        assert!(said.lines().any(|l| l == line), "{line:?} in {said}");
    }
    assert!(!said.contains("my own words"), "{said}");

    let out = run(&handoff);
    let said = text(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(said.contains("\nprofile   small (kind claude)\n"), "{said}");
    assert!(
        said.contains("\nname      hand-next, then hand once it is up\n"),
        "{said}"
    );
    assert!(
        said.contains("\nplace     the main checkout of o/r\n"),
        "{said}"
    );
    assert!(said.contains("in the repository's main checkout"), "{said}");
    let free = [&handoff[..], &["--to", "free"]].concat();
    let out = run(&free);
    assert!(
        text(&out.stderr).contains("only a person hands it over"),
        "{out:?}"
    );
}
