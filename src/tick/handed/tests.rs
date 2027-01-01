use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::*;
use crate::event::{ActorKind, AgentRole, Level, PrState};

const STAND_IN: &str = "tick::handed::tests::a_tick_stand_in";
/// What the stand-in does: `tick <hub>`, or `hold` with its end of the way.
const DOES: &str = "AGENT_FLEET_TEST_TICK_DOES";

fn me() -> Actor {
    Actor {
        kind: ActorKind::Host,
        id: "host:h".into(),
    }
}

fn tell(kind: &str, to: &str) -> MsgSent {
    MsgSent {
        to: to.into(),
        kind: kind.into(),
        reference: "o/r#1".into(),
        text: "t".into(),
        closes: Vec::new(),
        group: None,
        answer_by: None,
    }
}

fn pr_state() -> Known {
    let pr = serde_json::json!({"number": 1, "title": "t", "headRefName": "b",
        "headRefOid": "a", "isDraft": false, "url": "u"});
    let pr = serde_json::from_value(pr).unwrap();
    let state: PrState = super::super::observe("o/r", &pr, None);
    Known::PrState(state)
}

fn refused(by: Actor, body: Known) -> Option<String> {
    let knows = |m: &MsgSent| m.to == "agent:h/s/a";
    refusal(&Envelope::new(by, "p", body), &me(), knows)
}

#[test]
fn the_host_takes_what_a_tick_writes() {
    assert_eq!(refused(me(), pr_state()), None);
    assert_eq!(
        refused(me(), Known::MsgSent(tell("TICK", COORDINATOR))),
        None
    );
    for kind in TO_AGENTS {
        let m = tell(kind.wire(), "agent:h/s/a");
        assert_eq!(refused(me(), Known::MsgSent(m)), None, "{kind:?}");
    }
}

#[test]
fn the_host_refuses_another_writer() {
    for (kind, id) in [
        (ActorKind::Host, "host:other"),
        (ActorKind::Agent, "agent:h/s/a"),
        (ActorKind::Agent, "host:h"),
    ] {
        let by = Actor {
            kind,
            id: id.into(),
        };
        let why = refused(by, pr_state()).unwrap();
        assert!(why.contains("may not write as"), "{why}");
    }
}

#[test]
fn the_host_refuses_another_type() {
    let role = AgentRole {
        agent: "agent:h/s/a".into(),
        level: Some(Level::RootCoordinator),
        lead: None,
        domain: None,
    };
    let why = refused(me(), Known::AgentRole(role)).unwrap();
    assert_eq!(why, "a tick writes no agent.role");
}

#[test]
fn the_host_refuses_another_kind_of_tell() {
    let listed = |k: &TellKind| *k == TellKind::Tick || TO_AGENTS.contains(k);
    for (kind, word) in TellKind::NAMED.iter().filter(|(k, _)| !listed(k)) {
        let why = refused(me(), Known::MsgSent(tell(word, "agent:h/s/a")));
        assert_eq!(why, Some(format!("a tick sends no {word}")), "{kind:?}");
    }
    assert!(refused(me(), Known::MsgSent(tell("no-kind", "agent:h/s/a"))).is_some());
}

#[test]
fn the_host_refuses_another_receiver_and_what_no_tick_asks() {
    for (kind, to) in [
        ("TICK", "agent:h/s/a"),
        ("CHECKS", COORDINATOR),
        ("CHECKS", "agent:h/s/unknown"),
        ("INFO", "human:x"),
    ] {
        let why = refused(me(), Known::MsgSent(tell(kind, to))).unwrap();
        assert_eq!(why, format!("a tick sends no {kind} to {to}"));
    }
    let mut closes = tell("INFO", "agent:h/s/a");
    closes.closes = vec!["x".into()];
    assert!(refused(me(), Known::MsgSent(closes)).is_some());
}

/// The part of a source file before its tests.
fn code(file: &Path) -> String {
    let text = std::fs::read_to_string(file).unwrap();
    text.split("#[cfg(test)]\nmod tests").next().unwrap().into()
}

/// The words after each `mark` in `code`.
fn named<'a>(code: &'a str, mark: &'a str) -> Vec<&'a str> {
    let word = |s: &'a str| s.split(|c: char| !c.is_alphanumeric()).next().unwrap();
    code.split(mark).skip(1).map(word).collect()
}

/// A tick that writes something new is refused by a sealed host until it is on the list: this is
/// red first. It reads the code that builds a tick's tells and the one that writes its events.
#[test]
fn all_a_tick_writes_is_on_the_list() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![src.join("tick.rs"), src.join("red_main.rs")];
    files.push(src.join("ci_time.rs"));
    let more = std::fs::read_dir(src.join("red_main")).unwrap();
    files.extend(more.map(|f| f.unwrap().path()).filter(|p| p.is_file()));
    let listed: Vec<String> = TO_AGENTS.iter().map(|k| format!("{k:?}")).collect();
    let mut seen = std::collections::BTreeSet::new();
    for file in files {
        let code = code(&file);
        assert!(!code.contains("kind: \""), "{}", file.display());
        for kind in named(&code, "TellKind::") {
            assert!(
                listed.iter().any(|l| l == kind),
                "{}: {kind} is not in TO_AGENTS",
                file.display()
            );
            seen.insert(kind.to_string());
        }
    }
    assert_eq!(
        seen.len(),
        TO_AGENTS.len(),
        "a kind no tick writes: {seen:?}"
    );
    let writes = code(&src.join("cli/coordinator.rs"));
    let (_, writes) = writes.split_once("struct TickOut").unwrap();
    let (writes, _) = writes.split_once("async fn rotate(").unwrap();
    for event in named(writes, "Known::") {
        assert!(["MsgSent", "PrState"].contains(&event), "{event}");
    }
}

/// Not a test of its own: the program a host starts, as `main` begins it.
#[test]
fn a_tick_stand_in() {
    let Ok(does) = std::env::var(DOES) else {
        return;
    };
    // SAFETY: the one other thread of this process waits for this test.
    unsafe { take() };
    let Some(hub) = does.strip_prefix("tick ") else {
        assert!(host().is_some(), "no way to the host");
        println!("READY");
        std::thread::sleep(Duration::from_secs(20));
        return;
    };
    let args = ["agent-fleet", "--hub", hub, "--host-name", "h"];
    let args = args
        .into_iter()
        .chain(["--project", "p", "coordinator", "tick"]);
    let cli = <crate::cli::Cli as clap::Parser>::try_parse_from(args).unwrap();
    let paths = crate::client::Paths::resolve(&cli.instance).unwrap();
    let ctx = crate::cli::ctx::Ctx { cli, paths };
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(crate::cli::coordinator::tick(&ctx)).unwrap();
}

const GH: &str = r#"#!/bin/sh
ls -l /proc/self/fd >>"$HOME/fds" 2>/dev/null
case "$*" in
  "pr list "*) echo '[
    {"number":2,"title":"red","headRefName":"b","headRefOid":"0123456789012345678901234567890123456789",
     "isDraft":false,"url":"u","isCrossRepository":false,"mergeable":"MERGEABLE",
     "statusCheckRollup":[{"status":"COMPLETED","conclusion":"FAILURE","name":"t"}]}]' ;;
  "api repos/o/r --jq .default_branch") echo main ;;
  *) echo '[]' ;;
esac
"#;

/// A hub that lets only the token `t` write as `host:h`, a host that holds it, and the data and
/// config folders of its ticks with the token of `agents` in their file.
struct Rig {
    dir: tempfile::TempDir,
    host: Arc<Host>,
    args: Vec<String>,
}

impl Rig {
    async fn new(file: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path();
        for sub in ["data", "cfg"] {
            std::fs::create_dir(t.join(sub)).unwrap();
        }
        std::fs::write(t.join("data/token"), file).unwrap();
        std::fs::write(t.join("hub-tokens"), "host:h t\n").unwrap();
        let store = crate::store::Store::open(&t.join("hub.db")).unwrap();
        let hub = crate::hub::Hub::new(store).unwrap();
        let tokens = crate::hub::Tokens::load("shared".into(), &t.join("hub-tokens")).unwrap();
        let app = crate::hub::scoped_router(hub, tokens);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let (host, _, _) = crate::host::tests::fake_host_at(
            (t, &url),
            "idle",
            "claude",
            ("> ", true),
            None,
            crate::sweep::roomy_fs,
        )
        .await;
        let role = AgentRole {
            agent: "agent:h/s/a".into(),
            level: Some(Level::RootCoordinator),
            lead: None,
            domain: None,
        };
        // With the shared token: a host's own may not name a root.
        let shared = crate::client::Client::new(&url, "shared".into(), t.join("spool"));
        let root = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/a".into(),
        };
        let role = Envelope::new(root, "p", Known::AgentRole(role));
        shared.write(&role).await.unwrap();
        crate::write_script(&t.join("gh"), GH);
        let fleet = format!(
            "brief = \"b\"\n[repos]\n\"o/r\" = \"{}\"\n[coordinator_tick.probes]\np = '''{}'''\n",
            t.display(),
            "ls -l /proc/self/fd >>$HOME/fds; \
             cat /proc/$PPID/environ >/dev/null 2>&1 && echo open >$HOME/tick || echo hidden >$HOME/tick"
        );
        std::fs::write(t.join("cfg/fleet.toml"), fleet).unwrap();
        // The red PR has been red for long: the coordinator is woken for it.
        std::fs::write(t.join("cfg/coordinator-tick.json"), r#"{"entries":{}}"#).unwrap();
        let red = r#"{"entries":{"pr.o/r#2":{"since":0,"baseline":null}}}"#;
        std::fs::write(t.join("cfg/coordinator-tick-observed.json"), red).unwrap();
        let line = format!(
            "RUST_MIN_STACK=16777216 {DOES}='tick {url}' HOME='{t}' AGENT_FLEET_HOME='{t}/data' AGENT_FLEET_CONFIG_DIR='{t}/cfg' \
             AGENT_FLEET_GH='{t}/gh' exec '{}' {STAND_IN} --exact --nocapture",
            std::env::current_exe().unwrap().display(),
            t = t.display(),
        );
        let args = vec!["-c".into(), line];
        Self { dir, host, args }
    }

    /// One tick as the host starts it.
    async fn tick(&self, sealed: bool) -> Result<()> {
        let t = self.dir.path();
        let (data, cfg) = (t.join("data"), t.join("cfg"));
        let sealed = sealed.then_some(&*self.host);
        let sh = Path::new("/bin/sh");
        super::super::scheduled::one(sh, &data, &cfg, &self.args, &mut None, sealed).await
    }

    /// The `pr.state` and the `TICK` in the hub's log, and who wrote them.
    async fn written(&self) -> Vec<(String, String)> {
        let events = self.host.client.all_events().await.unwrap();
        let of_tick = |e: &crate::event::Event| match &e.body {
            crate::event::Body::Known(Known::PrState(_)) => Some("pr.state"),
            crate::event::Body::Known(Known::MsgSent(m)) if m.kind == "TICK" => Some("TICK"),
            _ => None,
        };
        let all = events.iter().filter_map(|e| {
            let what = of_tick(e)?;
            Some((what.to_string(), e.actor.id.clone()))
        });
        let mut all: Vec<_> = all.collect();
        all.sort();
        all
    }

    fn completed(&self) -> Option<DateTime<Utc>> {
        let at = super::super::completed_path(&self.dir.path().join("cfg"));
        super::super::read_completed(&at).unwrap()
    }
}

fn both() -> Vec<(String, String)> {
    ["TICK", "pr.state"]
        .map(|w| (w.to_string(), "host:h".to_string()))
        .into()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_hosts_tick_writes_as_the_host_and_nothing_it_starts_has_the_way() {
    let rig = Rig::new("shared").await;
    rig.tick(true).await.unwrap();
    assert_eq!(rig.written().await, both());
    assert!(rig.completed().is_some());
    if cfg!(target_os = "linux") {
        let read = |f: &str| std::fs::read_to_string(rig.dir.path().join(f)).unwrap();
        let fds = read("fds");
        assert!(
            fds.contains("/dev/null") && !fds.contains("socket:"),
            "{fds}"
        );
        // SAFETY: geteuid only reads. Root reads every process.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(read("tick").trim(), "hidden");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_way_a_refused_tick_names_it_and_did_not_complete() {
    let rig = Rig::new("shared").await;
    let why = rig.tick(false).await.unwrap_err().to_string();
    assert!(why.contains("may not post as host:h"), "{why}");
    assert_eq!(rig.written().await, []);
    assert_eq!(rig.completed(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tick_of_a_host_with_a_token_file_writes_with_that_file() {
    let rig = Rig::new("t").await;
    rig.tick(false).await.unwrap();
    assert_eq!(rig.written().await, both());
    assert!(rig.completed().is_some());
}

/// Linux: whether this process, one of the same user, gets a copy of descriptor `fd` of `pid`.
#[cfg(target_os = "linux")]
fn steals(pid: u32, fd: i32) -> std::io::Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    let owned = |n: libc::c_long| match n {
        -1 => Err(std::io::Error::last_os_error()),
        // SAFETY: the call just made this descriptor.
        n => Ok(unsafe { OwnedFd::from_raw_fd(n as i32) }),
    };
    // SAFETY: both calls take numbers alone.
    let at = owned(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) })?;
    use std::os::fd::AsRawFd;
    owned(unsafe { libc::syscall(libc::SYS_pidfd_getfd, at.as_raw_fd(), fd, 0) })
}

/// This process is the child's parent, which the strictest of the usual kernel settings lets
/// read a child: what it may not, no other process of the user may.
#[cfg(target_os = "linux")]
#[test]
fn another_process_of_the_user_cannot_take_the_ticks_end() {
    use std::io::BufRead;
    use std::process::Stdio;
    // SAFETY: geteuid only reads. Root may take every descriptor.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let (_ours, theirs) = StdStream::pair().unwrap();
    let mut shown = std::process::Command::new("sleep")
        .arg("20")
        .stdin(Stdio::from(OwnedFd::from(theirs.try_clone().unwrap())))
        .spawn()
        .unwrap();
    let from_shown = steals(shown.id(), 0);
    let _ = shown.kill();
    let _ = shown.wait();
    assert!(from_shown.is_ok(), "the test takes nothing: {from_shown:?}");

    let mut tick = std::process::Command::new(std::env::current_exe().unwrap())
        .args([STAND_IN, "--exact", "--nocapture"])
        .env(DOES, "hold")
        .env(VAR, "1")
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let said = std::io::BufReader::new(tick.stdout.take().unwrap());
    let ready = said
        .lines()
        .map_while(Result::ok)
        .any(|l| l.ends_with("READY"));
    let taken: Vec<i32> = (0..64)
        .filter(|fd| steals(tick.id(), *fd).is_ok())
        .collect();
    let listed = std::fs::read_dir(format!("/proc/{}/fd", tick.id())).is_ok();
    let _ = tick.kill();
    let _ = tick.wait();
    assert!(ready);
    assert_eq!(taken, [0; 0]);
    assert!(!listed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_knows_no_way_ends_as_before() {
    let rig = Rig::new("shared").await;
    let mut old = tokio::process::Command::new("sh");
    old.args(["-c", "echo done; exit 3"]);
    let out = run(&rig.host, old, Duration::from_secs(20)).await.unwrap();
    assert_eq!((out.status.code(), &*out.stdout), (Some(3), &b"done\n"[..]));
}

/// What `serve` answers to `lines`, until it ends the way.
async fn answers(host: &Arc<Host>, lines: Vec<u8>) -> Vec<Answer> {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let host = host.clone();
    let served = tokio::spawn(async move { serve(&host, ours).await });
    let (read, mut write) = theirs.into_split();
    tokio::spawn(async move {
        let _ = write.write_all(&lines).await;
    });
    let mut out = Vec::new();
    let mut read = BufReader::new(read).lines();
    while let Ok(Some(line)) = read.next_line().await {
        out.push(serde_json::from_str(&line).unwrap());
    }
    served.await.unwrap();
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn the_host_ends_the_way_at_its_limits_and_says_so() {
    let rig = Rig::new("shared").await;
    let many = answers(&rig.host, b"{}\n".repeat(MAX_EVENTS + 5)).await;
    assert_eq!(many.len(), MAX_EVENTS + 1);
    let last = Answer::Refused(format!("a tick writes at most {MAX_EVENTS} events"));
    assert_eq!(many.last(), Some(&last));
    let long = answers(&rig.host, vec![b'x'; MAX_LINE as usize]).await;
    let why = Answer::Refused(format!("an event of a tick has at most {MAX_LINE} bytes"));
    assert_eq!(long, [why]);
}

#[tokio::test]
async fn a_host_that_goes_away_is_an_error_and_no_wait() {
    let (ours, theirs) = StdStream::pair().unwrap();
    theirs.set_nonblocking(true).unwrap();
    let way = ToHost(Mutex::new(Some(theirs)));
    drop(ours);
    let e = Envelope::new(me(), "p", pr_state());
    assert!(way.write(&e).await.is_err());
    let again = way.write(&e).await.unwrap_err().to_string();
    assert!(again.contains("takes no more"), "{again}");
}
