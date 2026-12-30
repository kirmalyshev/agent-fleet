use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{DateTime, TimeDelta, Utc};

use super::*;

const AGENT: &str = "agent:h/s/t-1";

/// A server (10) of a retired agent with a login shell (11) and a stand-in script (12).
struct Fx {
    _dir: tempfile::TempDir,
    base: PathBuf,
    scratch: String,
    state: State,
    procs: Procs,
    argv: HashMap<u32, Vec<String>>,
    env: HashMap<u32, Option<Vec<u8>>>,
    exe: HashMap<u32, String>,
    owner: HashMap<u32, u32>,
    listening: Option<Vec<Listening>>,
    /// The mount namespace of a process that is not in this host's.
    mounts: HashMap<u32, Option<String>>,
}

fn words(all: &[&str]) -> Vec<String> {
    all.iter().map(|w| w.to_string()).collect()
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = PathBuf::from(crate::scan::real(&dir.path().to_string_lossy()));
        std::fs::create_dir_all(base.join("s/t-1/bin")).unwrap();
        let scratch = base.join("s/t-1").to_string_lossy().into_owned();
        let mut state = State::default();
        let ended = serde_json::json!({
            "request": { "agent": AGENT, "host": "h" }, "by": "human:p", "project": "p",
            "since": hours(1),
            "result": { "agent": AGENT, "ok": true, "outcome": "retired", "text": "t" } });
        state
            .retires
            .insert("r1".into(), serde_json::from_value(ended).unwrap());
        let mut fx = Self {
            _dir: dir,
            base,
            scratch: scratch.clone(),
            state,
            procs: Procs::default(),
            argv: HashMap::new(),
            env: HashMap::new(),
            exe: HashMap::new(),
            owner: HashMap::new(),
            listening: None,
            mounts: HashMap::new(),
        };
        let socket = format!("{scratch}/t/s.sock");
        fx.add(
            10,
            1,
            "tmux: server",
            &["tmux", "-S", &socket, "new-session"],
        );
        fx.listening = Some(vec![Listening {
            path: socket.clone(),
            connected: 0,
        }]);
        fx.add(11, 10, "bash", &["-bash"]);
        let script = format!("{scratch}/bin/claude");
        fx.add(12, 10, "claude", &["/bin/bash", &script]);
        fx
    }

    fn add(&mut self, pid: u32, ppid: u32, name: &str, argv: &[&str]) {
        let p = Proc {
            ppid,
            name: name.into(),
            cwd: Some(self.scratch.clone()),
            args: Some(argv.join(" ")),
            started: Some(Utc::now()),
            ..Proc::default()
        };
        self.procs.0.insert(pid, p);
        self.argv.insert(pid, words(argv));
        self.env.insert(pid, Some(b"HOME=/u".to_vec()));
        self.exe.insert(pid, "/usr/bin/bash".into());
        self.owner.insert(pid, 1000);
    }

    fn judged(&self) -> Vec<(u32, String, Verdict)> {
        let argv = |pid| self.argv.get(&pid).cloned().unwrap_or_default();
        let environ = |pid| self.env.get(&pid).cloned().flatten();
        let exe = |pid| {
            let x: &String = self.exe.get(&pid)?;
            Some(match x.strip_suffix(" (deleted)") {
                Some(x) => (x.to_string(), true),
                None => (x.clone(), false),
            })
        };
        let owner = |pid| self.owner.get(&pid).copied();
        let listening = |_| self.listening.clone();
        let mounts = |pid| {
            let other = self.mounts.get(&pid).cloned();
            other.unwrap_or_else(|| Some("mnt:[1]".into()))
        };
        let look = Look {
            mounts: &mounts,
            argv: &argv,
            environ: &environ,
            exe: &exe,
            owner: &owner,
            listening: &listening,
            uid: 1000,
        };
        judge(&self.state, "h", "s", &self.base, &self.procs, &look)
    }

    fn ended(&self) -> Vec<u32> {
        match self.judged().pop() {
            Some((_, _, Verdict::Ended(them))) => {
                let mut pids: Vec<u32> = them.iter().map(|l| l.pid).collect();
                pids.sort_unstable();
                pids
            }
            other => panic!("not ended: {other:?}"),
        }
    }
}

#[test]
fn a_retired_agents_server_goes_with_its_waiting_shell_and_stand_in() {
    let fx = Fx::new();
    assert_eq!(fx.ended(), [10, 11, 12]);
    // The folder, and the socket with it, removed under the running server.
    std::fs::remove_dir_all(fx.base.join("s/t-1")).unwrap();
    assert_eq!(fx.ended(), [10, 11, 12]);
}

/// The shape seen: the stand-in is a link to the shell, named for the program it stands for.
#[test]
fn a_stand_in_under_another_name_is_known_by_the_kernels_file() {
    let mut fx = Fx::new();
    let link = format!("{}/sh/claude", fx.scratch);
    let script = fx.argv[&12][1].clone();
    fx.argv.insert(12, words(&[&link, &script]));
    fx.procs.0.get_mut(&12).unwrap().args = Some(format!("{link} {script}"));
    assert_eq!(fx.ended(), [10, 11, 12]);
}

#[test]
fn a_program_of_the_scratch_is_nobodys() {
    let mut fx = Fx::new();
    let own = format!("{}/bin/tool", fx.scratch);
    fx.add(13, 10, "tool", &["tool", "--serve"]);
    fx.exe.insert(13, own);
    assert_eq!(fx.ended(), [10, 11, 12, 13]);
}

#[test]
fn any_doubt_keeps_the_whole_server_and_names_it() {
    type Change = fn(&mut Fx);
    let cases: [(&str, Change, &str); 19] = [
        (
            // `TMUX_TMPDIR` named a folder that was not there, so tmux went to /tmp.
            "its arguments say the scratch and the kernel says /tmp",
            |f| f.listening.as_mut().unwrap()[0].path = "/tmp/tmux-1000/default".into(),
            "outside the scratch",
        ),
        (
            "a system that does not tell sockets",
            |f| f.listening = None,
            "does not tell",
        ),
        (
            "no socket seen",
            |f| f.listening = Some(Vec::new()),
            "no socket",
        ),
        (
            "a connection the table of processes does not show",
            |f| f.listening.as_mut().unwrap()[0].connected = 1,
            "connected",
        ),
        (
            "a live agent's pane mark beside the retired agent's job mark",
            |f| {
                let mut up = crate::spawn::tests::live_agent();
                up.pane = Some("p1".into());
                f.state.agents.insert("agent:h/s/other".into(), up);
                let env = format!("AGENT_FLEET_JOB={AGENT}\0HERDR_SESSION=s\0HERDR_PANE_ID=p1");
                f.env.insert(11, Some(env.into_bytes()));
            },
            "live agent",
        ),
        (
            "a live agent's detached job",
            |f| {
                let up = crate::spawn::tests::live_agent();
                f.state.agents.insert("agent:h/s/other".into(), up);
                let job = serde_json::json!({
                    "agent": "agent:h/s/other", "host": "h", "pid": 900, "started": Utc::now(),
                    "since": Utc::now() });
                f.state
                    .detached
                    .insert("d1".into(), serde_json::from_value(job).unwrap());
                f.procs.0.get_mut(&11).unwrap().pgid = Some(900);
            },
            "live agent",
        ),
        (
            "arguments that say bash where the kernel says python",
            |f| {
                f.exe.insert(12, "/usr/bin/python3".into());
            },
            "neither a waiting shell",
        ),
        (
            "a shell whose program file is deleted",
            |f| {
                f.exe.insert(12, "/usr/bin/bash (deleted)".into());
            },
            "neither a waiting shell",
        ),
        (
            "a client is attached",
            |f| {
                let socket = f.argv[&10][2].clone();
                f.add(20, 1, "tmux: client", &["tmux", "-S", &socket, "attach"]);
            },
            "on its socket",
        ),
        (
            "a tmux whose environment cannot be read",
            |f| {
                f.add(20, 1, "tmux: client", &["tmux", "attach"]);
                f.env.insert(20, None);
            },
            "cannot be told",
        ),
        (
            "an editor with a file of the scratch open",
            |f| {
                let file = format!("{}/notes", f.scratch);
                f.add(13, 11, "vim", &["vim", &file]);
                f.exe.insert(13, "/usr/bin/vim".into());
            },
            "neither a waiting shell",
        ),
        (
            "a shell with a command line",
            |f| {
                let script = f.argv[&12][1].clone();
                f.argv.insert(12, words(&["/bin/bash", "-c", &script]));
                f.procs.0.get_mut(&12).unwrap().args = Some(format!("/bin/bash -c {script}"));
            },
            "neither a waiting shell",
        ),
        (
            "a shell running a script from outside",
            |f| {
                f.argv.insert(12, words(&["/bin/bash", "/opt/x.sh"]));
                f.procs.0.get_mut(&12).unwrap().args = Some("/bin/bash /opt/x.sh".into());
            },
            "neither a waiting shell",
        ),
        (
            "another interpreter with a script of the scratch",
            |f| {
                let script = f.argv[&12][1].clone();
                f.argv.insert(12, words(&["python3", &script]));
                f.procs.0.get_mut(&12).unwrap().args = Some(format!("python3 {script}"));
                f.exe.insert(12, "/usr/bin/python3".into());
            },
            "neither a waiting shell",
        ),
        (
            "a pane's environment cannot be read",
            |f| {
                f.env.insert(11, None);
            },
            "cannot be read",
        ),
        (
            "another user's process",
            |f| {
                f.owner.insert(11, 1001);
            },
            "not proved this user's",
        ),
        (
            "a process with no start time",
            |f| {
                f.procs.0.get_mut(&11).unwrap().started = None;
            },
            "no start time",
        ),
        (
            "a process a service manager runs",
            |f| {
                f.procs.0.get_mut(&11).unwrap().service = Some("x.service".into());
            },
            "is kept",
        ),
        (
            "a live agent's mark",
            |f| {
                let mut up = crate::spawn::tests::live_agent();
                up.pane = Some("p1".into());
                f.state.agents.insert("agent:h/s/other".into(), up);
                f.env
                    .insert(12, Some(b"AGENT_FLEET_JOB=agent:h/s/other".to_vec()));
            },
            "live agent",
        ),
    ];
    for (name, change, why) in cases {
        let mut fx = Fx::new();
        change(&mut fx);
        match fx.judged().as_slice() {
            [(10, _, Verdict::Kept(said))] => assert!(said.contains(why), "{name}: {said}"),
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn only_a_retired_agents_reparented_server_is_looked_at() {
    type Change = fn(&mut Fx);
    // The hub drops the entry `SPAWN_KEPT` after the retire's request: named, never ended.
    let mut gone = Fx::new();
    gone.state.retires.clear();
    match gone.judged().as_slice() {
        [(10, _, Verdict::Kept(said))] => assert!(said.contains("no retire"), "{said}"),
        other => panic!("{other:?}"),
    }
    let cases: [(&str, Change); 3] = [
        ("one of its name is up again", |f| {
            let up = crate::spawn::tests::live_agent();
            f.state.agents.insert("agent:h/other/t-1".into(), up);
        }),
        ("it has a parent", |f| {
            f.add(2, 1, "bash", &["-bash"]);
            f.procs.0.get_mut(&10).unwrap().ppid = 2;
        }),
        ("it stands outside the scratch", |f| {
            f.procs.0.get_mut(&10).unwrap().cwd = Some("/u".into());
        }),
    ];
    for (name, change) in cases {
        let mut fx = Fx::new();
        change(&mut fx);
        assert!(fx.judged().is_empty(), "{name}");
    }
}

/// #2851: the record of an earlier life of the name, and an agent that is due back.
#[test]
fn a_server_younger_than_the_retire_or_of_an_agent_due_back_stays() {
    let kept = |fx: &Fx| match fx.judged().as_slice() {
        [(10, _, Verdict::Kept(said))] => assert!(said.contains("no retire"), "{said}"),
        other => panic!("{other:?}"),
    };
    let mut younger = Fx::new();
    younger.procs.0.get_mut(&10).unwrap().started = Some(hours(2));
    kept(&younger);
    let mut due = Fx::new();
    let actor = crate::event::Actor {
        kind: crate::event::ActorKind::Host,
        id: "host:h".into(),
    };
    let up = crate::spawn::tests::live_agent();
    due.state.agents.insert(AGENT.into(), up);
    let down = crate::event::Known::AgentDown(crate::event::AgentDown {
        agent: AGENT.into(),
        reason: Some("agent left the pane".into()),
        session: None,
    });
    due.state
        .apply(&crate::event::Envelope::new(actor, "p", down).into_event());
    assert!(due.state.agents.returning(AGENT));
    kept(&due);
}

/// A removal of `agent`, asked at `gone` of the life that began at `up`.
fn removal(
    agent: &str,
    up: Option<DateTime<Utc>>,
    gone: DateTime<Utc>,
) -> crate::retire_state::Retire {
    let request = serde_json::from_value(serde_json::json!({ "agent": agent, "host": "h" }));
    let life = up.map(|t| ulid::Ulid::from_datetime(t.into()).to_string());
    crate::retire_state::Retire::requested(
        request.unwrap(),
        "human:p".into(),
        "p".into(),
        gone,
        life,
    )
    .answered(crate::event::RetireOutcome::Retired)
}

fn hours(n: i64) -> DateTime<Utc> {
    Utc::now() + TimeDelta::hours(n)
}

impl Fx {
    /// The same server standing at `/`, its agent's life known and its scratch removed.
    fn at_root() -> Self {
        let mut fx = Self::new();
        std::fs::remove_dir_all(fx.base.join("s/t-1")).unwrap();
        fx.procs.0.get_mut(&10).unwrap().cwd = Some("/".into());
        fx.state
            .retires
            .insert("r1".into(), removal(AGENT, Some(hours(-1)), hours(1)));
        fx
    }
}

#[test]
fn a_server_at_the_root_is_its_agents_by_its_socket_once_the_scratch_is_gone() {
    let fx = Fx::at_root();
    assert_eq!(fx.ended(), [10, 11, 12]);
    // Another agent's held copy, of a name that begins the same, says nothing of this one.
    std::fs::create_dir_all(fx.base.join(".held/s/t-10@1")).unwrap();
    assert_eq!(fx.ended(), [10, 11, 12]);
}

#[test]
fn a_server_at_the_root_stays_on_any_doubt() {
    type Change = fn(&mut Fx);
    let cases: [(&str, Change, &str); 9] = [
        (
            "it started before that life",
            |f| f.procs.0.get_mut(&10).unwrap().started = Some(hours(-2)),
            "within that agent's life",
        ),
        (
            "it started after the retire",
            |f| f.procs.0.get_mut(&10).unwrap().started = Some(hours(2)),
            "since the server started",
        ),
        (
            "the agent was not up when the retire was asked",
            |f| {
                f.state
                    .retires
                    .insert("r1".into(), removal(AGENT, None, hours(1)));
            },
            "within that agent's life",
        ),
        (
            "it is in another mount namespace",
            |f| {
                f.mounts.insert(10, Some("mnt:[2]".into()));
            },
            "file system",
        ),
        (
            "its mount namespace cannot be read",
            |f| {
                f.mounts.insert(10, None);
            },
            "file system",
        ),
        (
            "the scratch folder stands",
            |f| std::fs::create_dir_all(f.base.join("s/t-1")).unwrap(),
            "still stands",
        ),
        (
            "a held copy stands",
            |f| std::fs::create_dir_all(f.base.join(".held/s/t-1@5")).unwrap(),
            "held copy",
        ),
        (
            "only a held copy's note stands",
            |f| {
                std::fs::create_dir_all(f.base.join(".held/s")).unwrap();
                std::fs::write(f.base.join(".held/s/t-1@5.from"), "x").unwrap();
            },
            "held copy",
        ),
        (
            "the held copies cannot be listed",
            |f| std::fs::write(f.base.join(".held"), "x").unwrap(),
            "cannot be listed",
        ),
    ];
    for (name, change, why) in cases {
        let mut fx = Fx::at_root();
        change(&mut fx);
        match fx.judged().as_slice() {
            [(10, _, Verdict::Kept(said))] => assert!(said.contains(why), "{name}: {said}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    // Not looked at at all: a socket elsewhere, and a server standing anywhere else.
    let cases: [(&str, Change); 3] = [
        ("its socket is elsewhere", |f| {
            f.listening.as_mut().unwrap()[0].path = "/tmp/tmux-1000/default".into();
        }),
        ("it stands in /tmp", |f| {
            f.procs.0.get_mut(&10).unwrap().cwd = Some("/tmp".into());
        }),
        ("where it stands cannot be read", |f| {
            f.procs.0.get_mut(&10).unwrap().cwd = None;
        }),
    ];
    for (name, change) in cases {
        let mut fx = Fx::at_root();
        change(&mut fx);
        assert!(fx.judged().is_empty(), "{name}");
    }
}

#[test]
fn a_scratch_folder_that_cannot_be_read_is_not_gone() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("s"),
        "a file where the session's folder would be",
    )
    .unwrap();
    let at = dir.path().join("s/t-1");
    let why = gone(&at.to_string_lossy()).unwrap_err();
    assert!(why.contains("cannot be read"), "{why}");
}

/// Real tmux servers on sockets of their own, ended with the test.
struct Servers(Vec<PathBuf>);

impl Servers {
    fn tmux(socket: &std::path::Path) -> std::process::Command {
        let mut c = std::process::Command::new("tmux");
        c.env_remove("TMUX").env_remove("TMUX_PANE");
        c.args(["-f", "/dev/null", "-S"]).arg(socket);
        c
    }

    fn run(socket: &std::path::Path, args: &[&str]) -> String {
        Self::run_in(socket.parent().unwrap(), socket, args)
    }

    fn run_in(folder: &std::path::Path, socket: &std::path::Path, args: &[&str]) -> String {
        let out = Self::tmux(socket)
            .current_dir(folder)
            .env("SHELL", "/bin/sh")
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A server in the scratch of `name` under `base`: a login shell, and a stand-in whose
    /// script lies there.
    fn start(&mut self, base: &std::path::Path, name: &str) -> (PathBuf, u32) {
        self.start_in(base, name, &base.join("s").join(name))
    }

    /// `start`, the server standing in `folder`.
    fn start_in(
        &mut self,
        base: &std::path::Path,
        name: &str,
        folder: &std::path::Path,
    ) -> (PathBuf, u32) {
        let dir = base.join("s").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("claude");
        crate::write_script(&script, "#!/bin/bash\nread x\n");
        // The shape seen: a link to the shell, named for the program.
        std::fs::create_dir_all(dir.join("sh")).unwrap();
        let link = dir.join("sh/claude");
        std::os::unix::fs::symlink("/bin/bash", &link).unwrap();
        let socket = dir.join("s");
        self.0.push(socket.clone());
        Self::run_in(folder, &socket, &["new-session", "-d"]);
        // Two words, so that tmux runs them as they are, under no `sh -c`.
        let script = script.to_str().unwrap();
        let link = link.to_str().unwrap();
        Self::run(&socket, &["new-window", "-d", link, script]);
        let pid = Self::run(&socket, &["display-message", "-p", "#{pid}"]);
        (socket, pid.parse().unwrap())
    }
}

impl Drop for Servers {
    fn drop(&mut self) {
        for socket in &self.0 {
            let _ = Self::tmux(socket).arg("kill-server").output();
        }
    }
}

#[tokio::test]
async fn a_real_left_over_server_is_ended_and_one_with_a_client_attached_stays() {
    if crate::platform::listening(std::process::id()).is_none() {
        return; // Where the system does not tell sockets, every server stays.
    }
    if std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_err()
    {
        assert!(
            std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
        );
        return;
    }
    let dir = crate::test_watch::short_dir();
    let base = PathBuf::from(crate::scan::real(&dir.path().to_string_lossy()));
    let mut servers = Servers(Vec::new());
    let (_, left) = servers.start(&base, "t-1");
    let (watched, stays) = servers.start(&base, "t-2");
    // A control-mode client, which needs no terminal; it leaves when its input closes.
    let mut client = Servers::tmux(&watched)
        .args(["-C", "attach"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut view = crate::host::View::default();
    for (i, name) in ["t-1", "t-2"].into_iter().enumerate() {
        let agent = format!("agent:h/s/{name}");
        let ended = serde_json::json!({
            "request": { "agent": agent, "host": "h" }, "by": "human:p", "project": "p",
            "since": hours(1),
            "result": { "agent": agent, "ok": true, "outcome": "retired", "text": "t" } });
        view.state
            .retires
            .insert(format!("r{i}"), serde_json::from_value(ended).unwrap());
    }
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let procs = Procs::read();
    let mut under = procs.tree(left);
    under.sort_by_key(|&pid| pid != left);
    assert_eq!(under.len(), 3, "the server, its shell and its stand-in");

    // As the host does, pass after pass: any `tmux` process of the machine that cannot be read
    // in one of them, another test's short-lived one say, keeps the server for that pass.
    let view = Arc::new(view);
    for _ in 0..20 {
        stop(view.clone(), "h", "s", &base, &Procs::read()).await;
        if !crate::scan::alive(under[0]) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }

    for pid in under {
        assert!(
            !crate::scan::alive(pid),
            "pid {pid} of the left-over server"
        );
    }
    assert!(
        crate::scan::alive(stays),
        "somebody is attached to this one"
    );
    drop(client.stdin.take());
    client.wait().unwrap();
}

/// A server that stands at `/` goes by its socket, once nothing is left of its scratch.
#[tokio::test]
async fn a_real_server_at_the_root_is_ended_and_one_with_a_held_copy_stays() {
    if crate::platform::listening(std::process::id()).is_none() {
        return; // Where the system does not tell sockets, every server stays.
    }
    if std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_err()
    {
        assert!(
            std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
        );
        return;
    }
    let dir = crate::test_watch::short_dir();
    let base = PathBuf::from(crate::scan::real(&dir.path().to_string_lossy()));
    let mut servers = Servers(Vec::new());
    let root = std::path::Path::new("/");
    let mut view = crate::host::View::default();
    for name in ["t-1", "t-2"] {
        let agent = format!("agent:h/s/{name}");
        let removed = removal(&agent, Some(hours(-1)), hours(1));
        view.state.retires.insert(name.into(), removed);
    }
    let (_, left) = servers.start_in(&base, "t-1", root);
    let _ends = Ends(left);
    let (_, stays) = servers.start_in(&base, "t-2", root);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let procs = Procs::read();
    assert_eq!(procs.0[&left].cwd.as_deref(), Some("/"));
    let under = procs.tree(left);
    // As a retire leaves them: one scratch removed, the other moved aside, socket and all.
    std::fs::remove_dir_all(base.join("s/t-1")).unwrap();
    let held = base.join(".held/s/t-2@1");
    std::fs::create_dir_all(held.parent().unwrap()).unwrap();
    std::fs::rename(base.join("s/t-2"), &held).unwrap();
    servers.0.push(held.join("s"));

    let view = Arc::new(view);
    for _ in 0..20 {
        stop(view.clone(), "h", "s", &base, &Procs::read()).await;
        if !crate::scan::alive(left) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }

    for pid in under {
        assert!(!crate::scan::alive(pid), "pid {pid} of the server at /");
    }
    assert!(
        crate::scan::alive(stays),
        "a held copy of its scratch stands"
    );
}

/// Ends a server this test started whose socket is removed, should the rule not have.
struct Ends(u32);

impl Drop for Ends {
    fn drop(&mut self) {
        if crate::scan::alive(self.0) {
            // SAFETY: a signal to a server this test started.
            unsafe { libc::kill(self.0 as i32, libc::SIGKILL) };
        }
    }
}
