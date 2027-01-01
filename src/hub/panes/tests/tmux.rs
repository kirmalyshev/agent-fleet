//! The pane view against a real tmux server of the test's own (`-L`, never the default one).

use super::*;

/// The fake agent: a `bash` named `claude`, so the process tree shows an agent program. It
/// writes what is typed to `got` and to the screen.
const AGENT: &str = "stty raw -echo\nprintf 'ready\\r\\n'\ntee -a \"$1\"\n:\n";

struct Server {
    socket: String,
    /// Ends the server also when no `drop` runs.
    watch: crate::test_watch::Watch,
}

impl Server {
    fn run(&self, args: &[&str]) -> String {
        let out = std::process::Command::new("tmux")
            .args(["-L", &self.socket, "-f", "/dev/null"])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn show(&self, pane: &str, format: &str) -> String {
        self.run(&["display-message", "-p", "-t", pane, format])
    }

    fn size(&self, pane: &str) -> String {
        self.show(pane, "#{window_width}x#{window_height}")
    }

    /// The clients attached to the server, by pid.
    fn clients(&self) -> Vec<String> {
        let out = self.run(&["list-clients", "-F", "#{client_pid}"]);
        out.lines().map(str::to_string).collect()
    }
}

/// On a panic too, so no run leaves a server behind.
impl Drop for Server {
    fn drop(&mut self) {
        self.run(&["kill-server"]);
        let dir = std::env::var("TMUX_TMPDIR").unwrap_or_else(|_| "/tmp".into());
        // SAFETY: getuid only reads the process's uid.
        let uid = unsafe { libc::getuid() };
        let _ = std::fs::remove_file(format!("{dir}/tmux-{uid}/{}", self.socket));
    }
}

struct Fleet {
    rig: Rig,
    tmux: Server,
    /// The coordinator's and the lead's panes.
    coord: String,
    lead: String,
}

impl Fleet {
    /// A hub over a tmux server holding the coordinator and one lead, each in a fleet window.
    async fn start() -> Option<Fleet> {
        if std::process::Command::new("tmux")
            .arg("-V")
            .output()
            .is_err()
        {
            assert!(
                std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
                "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
            );
            eprintln!("tmux unavailable: skipped");
            return None;
        }
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let instance = format!("view{}-{n}", std::process::id());
        let socket = format!("agent-fleet-{instance}");
        let watch = crate::test_watch::Watch::new();
        watch.tmux_named(&socket);
        let tmux = Server { socket, watch };
        let dir = tempfile::tempdir().unwrap();
        tmux.watch.folder(dir.path());
        let bash = std::process::Command::new("sh")
            .args(["-c", "command -v bash"])
            .output()
            .unwrap();
        let bash = String::from_utf8(bash.stdout).unwrap();
        std::fs::copy(bash.trim(), dir.path().join("claude")).unwrap();
        std::fs::write(dir.path().join("agent.sh"), AGENT).unwrap();
        tmux.run(&[
            "new-session",
            "-d",
            "-s",
            "s",
            "-x",
            "100",
            "-y",
            "30",
            "sleep 600",
        ]);

        let mut hub = Hub::new(Store::memory().unwrap()).unwrap();
        hub.local = Local {
            host: "h".into(),
            herdr: "/nonexistent/herdr".into(),
            ping: Duration::from_secs(600),
            ..Local::default()
        };
        hub.instance = Some(instance);
        let tokens = Tokens::load("shared".into(), &dir.path().join("tokens")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hub = Arc::new(Mutex::new(hub));
        let app = crate::hub::router_shared(hub.clone(), tokens);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let rig = Rig {
            dir,
            mux: Arc::default(),
            hub,
            addr,
        };
        let mut fleet = Fleet {
            rig,
            tmux,
            coord: String::new(),
            lead: String::new(),
        };
        fleet.coord = fleet.window("coord");
        fleet.lead = fleet.window("pay");
        up(&fleet.rig.hub, COORD, "h", &fleet.coord);
        up(&fleet.rig.hub, LEAD, "h", &fleet.lead);
        role(&fleet.rig.hub, COORD, Level::RootCoordinator, None);
        role(&fleet.rig.hub, LEAD, Level::DomainLead, Some("payments"));
        Some(fleet)
    }

    /// The command of an agent's pane: a shell, the agent under it, and a shell left after it.
    fn command(&self, name: &str) -> String {
        let dir = self.rig.dir.path().display();
        format!("{dir}/claude {dir}/agent.sh {dir}/{name}.got; exec sleep 600")
    }

    /// A fleet window of the agent `name`, as a spawn leaves one; its pane id.
    fn window(&self, name: &str) -> String {
        let command = self.command(name);
        let pane = self.tmux.run(&[
            "new-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            "=s:",
            &command,
        ]);
        self.tmux
            .run(&["set-option", "-w", "-t", &pane, "@fleet", "1"]);
        self.tmux
            .run(&["set-option", "-p", "-t", &pane, "@fleet_name", name]);
        pane
    }

    /// A socket on the lead's pane, once its screen shows the agent.
    async fn lead(&self) -> (Socket, String) {
        until("the agent is up", || {
            self.tmux
                .run(&["capture-pane", "-p", "-t", &self.lead])
                .contains("ready")
        })
        .await;
        let mut socket = self.rig.open(LEAD, Some("shared"), None).await.unwrap();
        hello(&mut socket).await;
        let first = screen(&mut socket, "ready").await;
        (socket, first)
    }
}

fn decoded(base64: &str) -> String {
    const ABC: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let (mut bits, mut held, mut out) = (0u32, 0, Vec::new());
    for c in base64.chars().filter(|c| *c != '=') {
        bits = bits << 6 | ABC.find(c).unwrap() as u32;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What the frames wrote, up to the one that shows `want`.
async fn screen(socket: &mut Socket, want: &str) -> String {
    let mut seen = String::new();
    while !seen.contains(want) {
        let frame = next(socket).await;
        assert_eq!(frame["type"], "terminal.frame", "{frame} after {seen:?}");
        seen.push_str(&decoded(frame["bytes"].as_str().unwrap()));
    }
    seen
}

/// The next message that is no frame.
async fn word(socket: &mut Socket) -> Value {
    loop {
        let message = next(socket).await;
        if message["type"] != "terminal.frame" {
            return message;
        }
    }
}

#[tokio::test]
async fn a_tmux_pane_is_shown_typed_into_and_read_back() {
    let Some(fleet) = Fleet::start().await else {
        return;
    };
    let size = fleet.tmux.size(&fleet.lead);
    let (mut socket, first) = fleet.lead().await;
    assert!(
        first.starts_with("\x1b[?1049l\x1b[r\x1b[0m\x1b[H\x1b[2J"),
        "{first:?}"
    );
    for input in [
        json!({"type": "text", "text": "ab;"}),
        json!({"type": "text", "text": "é\r"}),
        json!({"type": "text", "text": "\u{3}\u{1b}\t\u{7f}\u{0}\n"}),
        json!({"type": "paste", "text": "x\r\u{3}\u{1b}\u{7f}y"}),
        json!({"type": "key", "key": "up"}),
    ] {
        say(&mut socket, input).await;
    }
    let want = "ab;é\r\u{3}\u{1b}\t\u{7f}\u{0}\nx\r\u{3}\u{1b}\u{7f}y\u{1b}[A";
    until("every byte arrived", || fleet.rig.read("pay.got") == want).await;
    say(&mut socket, json!({"type": "text", "text": "live!"})).await;
    screen(&mut socket, "live!").await;
    say(&mut socket, json!({"type": "history"})).await;
    let history = word(&mut socket).await;
    assert_eq!(history["type"], "history");
    assert!(history["text"].as_str().unwrap().contains("ready"));
    assert_eq!(
        fleet.tmux.size(&fleet.lead),
        size,
        "watching resizes nothing"
    );
    assert_eq!(
        fleet.tmux.run(&["list-buffers"]),
        "",
        "no text stays behind"
    );
}

/// #3253: on the alternate screen tmux keeps nothing of the program above it. The lines from
/// before it took the screen are not its history.
#[tokio::test]
async fn a_history_of_the_alternate_screen_is_the_screen_and_says_so() {
    let Some(fleet) = Fleet::start().await else {
        return;
    };
    let (mut socket, _) = fleet.lead().await;
    let before = "before\r\n".repeat(60);
    let typed = format!("{before}\u{1b}[?1049h\u{1b}[2J\u{1b}[Hfullscreen");
    say(&mut socket, json!({"type": "text", "text": typed})).await;
    screen(&mut socket, "fullscreen").await;
    say(&mut socket, json!({"type": "history"})).await;
    let history = word(&mut socket).await;
    assert_eq!(history["none_above"], true, "{history}");
    let text = history["text"].as_str().unwrap();
    assert!(text.contains("fullscreen"), "{text:?}");
    assert!(!text.contains("before"), "{text:?}");
}

#[tokio::test]
async fn fast_typing_with_pastes_and_control_keys_arrives_in_order() {
    let Some(fleet) = Fleet::start().await else {
        return;
    };
    let (mut socket, _) = fleet.lead().await;
    let mut want = String::new();
    // Sent without waiting, as keys held down are. Few rounds: each key is two `tmux` processes,
    // and a CI runner busy with the whole suite types only some 30 keys a second.
    for i in 0..20 {
        for (input, bytes) in [
            (
                json!({"type": "text", "text": format!("{i};")}),
                format!("{i};"),
            ),
            (json!({"type": "text", "text": "k"}), "k".into()),
            (json!({"type": "text", "text": "\u{3}"}), "\u{3}".into()),
            (json!({"type": "paste", "text": "p;"}), "p;".into()),
            (json!({"type": "key", "key": "left"}), "\u{1b}[D".into()),
            (json!({"type": "text", "text": "\r"}), "\r".into()),
        ] {
            say(&mut socket, input).await;
            want.push_str(&bytes);
        }
    }
    arrives_in_order(&fleet, "pay.got", &want).await;
    assert_eq!(
        fleet.tmux.run(&["list-buffers"]),
        "",
        "no text stays behind"
    );
}

/// #2879: a call whose answer was lost is made again and typed once, beside a second view of the
/// same pane, and a view that closed leaves nothing on the pane.
#[tokio::test]
async fn a_call_made_again_is_typed_once() {
    use crate::mux::view::View;
    let Some(fleet) = Fleet::start().await else {
        return;
    };
    let _ready = fleet.lead().await;
    let instance = fleet.rig.hub.lock().unwrap().instance.clone().unwrap();
    let view = async || {
        View::tmux(&instance, "s", &fleet.lead, "pay")
            .await
            .unwrap()
    };
    let (one, other) = (view().await, view().await);
    if !one.new_call() {
        eprintln!("this tmux is older than 3.0: skipped");
        return;
    }
    one.text("a;").await.unwrap();
    other.new_call();
    other.text("B").await.unwrap();
    one.text("a;").await.unwrap();
    one.new_call();
    one.key("left").await.unwrap();
    one.key("left").await.unwrap();
    other.text("B").await.unwrap();
    one.new_call();
    one.paste("p").await.unwrap();
    one.paste("p").await.unwrap();
    // The last to be typed: whatever came twice would stand before it.
    other.new_call();
    other.text("C").await.unwrap();
    arrives_in_order(&fleet, "pay.got", "a;B\u{1b}[DpC").await;
    assert_eq!(
        fleet.tmux.run(&["list-buffers"]),
        "",
        "no text stays behind"
    );
    let marks = || {
        let options = fleet.tmux.run(&["show-options", "-p", "-t", &fleet.lead]);
        options.matches("@fleet_typed_").count()
    };
    assert_eq!(marks(), 2);
    drop((one, other));
    until("the marks are gone", || marks() == 0).await;
}

/// Waits for `want` in `file`. At each look what is there is a start of it, so a byte lost or
/// out of order fails at once and names the place; else a failure says how much had arrived.
async fn arrives_in_order(fleet: &Fleet, file: &str, want: &str) {
    let started = std::time::Instant::now();
    loop {
        let got = fleet.rig.read(file);
        let same = got
            .bytes()
            .zip(want.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let at = |s: &str| {
            String::from_utf8_lossy(&s.as_bytes()[same..s.len().min(same + 20)]).into_owned()
        };
        assert!(
            same == got.len(),
            "lost or out of order at byte {same} of {}: sent {:?}, arrived {:?}",
            want.len(),
            at(want),
            at(&got),
        );
        if got.len() == want.len() {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "in order but too slow: {same} of {} bytes in 20 s, next {:?}",
            want.len(),
            at(want),
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn only_the_fleets_own_pane_with_its_agent_is_opened_or_typed_into() {
    let Some(fleet) = Fleet::start().await else {
        return;
    };
    let (mut socket, _) = fleet.lead().await;
    let refused = async |socket: &mut Socket| {
        say(socket, json!({"type": "text", "text": "no"})).await;
        let answer = word(socket).await;
        assert_eq!(answer["type"], "refused", "{answer}");
        answer["reason"].as_str().unwrap().to_string()
    };
    fleet.tmux.run(&["copy-mode", "-t", &fleet.lead]);
    assert!(refused(&mut socket).await.contains("copy mode"));
    fleet
        .tmux
        .run(&["send-keys", "-X", "-t", &fleet.lead, "cancel"]);
    let sync = ["set-option", "-w", "-t", &fleet.lead, "synchronize-panes"];
    fleet.tmux.run(&[&sync[..], &["on"]].concat());
    assert!(refused(&mut socket).await.contains("synchronize-panes"));
    fleet.tmux.run(&[&sync[..], &["off"]].concat());

    // The agent exits and leaves its shell: nothing is typed at what runs next.
    say(&mut socket, json!({"type": "text", "text": "\u{3}"})).await;
    let pid = fleet.tmux.show(&fleet.lead, "#{pane_pid}");
    until("the agent exited", || !fleet.rig.read("pay.got").is_empty()).await;
    let tee = std::process::Command::new("pgrep")
        .args([
            "-f",
            "--",
            &format!("tee -a {}", fleet.rig.dir.path().display()),
        ])
        .output()
        .unwrap();
    for tee in String::from_utf8_lossy(&tee.stdout).split_whitespace() {
        // SAFETY: the fake agent's own child, found by the test's own directory.
        // lint-allow(proof): only that child, in a test
        unsafe { libc::kill(tee.parse().unwrap(), libc::SIGTERM) };
    }
    until("the shell is left", || {
        fleet.tmux.show(&fleet.lead, "#{pane_current_command}") == "sleep"
    })
    .await;
    assert_eq!(fleet.tmux.show(&fleet.lead, "#{pane_pid}"), pid);
    assert_eq!(refused(&mut socket).await, "the agent left the pane");
    assert!(!fleet.rig.read("pay.got").contains("no"));

    // Another program takes the pane id.
    let command = fleet.command("other");
    fleet
        .tmux
        .run(&["respawn-pane", "-k", "-t", &fleet.lead, &command]);
    assert_eq!(
        word(&mut socket).await,
        json!({"type": "gone", "reason": "the pane was replaced"})
    );

    let status = async |agent| fleet.rig.open(agent, Some("shared"), None).await.err();
    fleet
        .tmux
        .run(&["set-option", "-p", "-t", &fleet.lead, "@fleet_name", "x"]);
    assert_eq!(status(LEAD).await, Some(409), "another agent's name");
    fleet
        .tmux
        .run(&["set-option", "-wu", "-t", &fleet.coord, "@fleet"]);
    assert_eq!(status(COORD).await, Some(409), "no fleet mark");
}

#[tokio::test]
async fn a_closed_tmux_socket_leaves_no_client_even_while_output_pours() {
    let Some(fleet) = Fleet::start().await else {
        return;
    };
    let (mut socket, _) = fleet.lead().await;
    let clients = fleet.tmux.clients();
    assert_eq!(clients.len(), 1, "{}", fleet.tmux.run(&["list-clients"]));
    // The terminal echoes this far faster than the socket, never read again, takes it.
    let flood = "a".repeat(1 << 19);
    say(&mut socket, json!({"type": "paste", "text": flood})).await;
    drop(socket);
    until("the client ended", || !alive(&clients[0])).await;
    assert!(fleet.tmux.clients().is_empty());
}

#[tokio::test]
async fn a_tmux_window_is_resized_only_on_a_press_and_gets_its_size_back() {
    let Some(fleet) = Fleet::start().await else {
        return;
    };
    let was = fleet.tmux.size(&fleet.lead);
    let (mut socket, _) = fleet.lead().await;
    let press = json!({"type": "fit", "cols": 90, "rows": 40});
    let mark = || {
        fleet
            .tmux
            .run(&["show-options", "-wqv", "-t", &fleet.lead, "@fleet_fit"])
    };
    say(&mut socket, press.clone()).await;
    assert_eq!(word(&mut socket).await, json!({"type": "fit", "on": true}));
    until("fitted", || fleet.tmux.size(&fleet.lead) == "90x40").await;

    let mut second = fleet.rig.open(LEAD, Some("shared"), None).await.unwrap();
    hello(&mut second).await;
    say(&mut second, press.clone()).await;
    let got = word(&mut second).await;
    assert_eq!(got["on"], true, "{got}");
    assert_eq!(word(&mut second).await["on"], false);
    assert_eq!(
        word(&mut second).await["reason"],
        "another page holds the pane at its size"
    );

    say(&mut socket, json!({"type": "release"})).await;
    assert_eq!(word(&mut socket).await, json!({"type": "fit", "on": false}));
    until("given back", || fleet.tmux.size(&fleet.lead) == was).await;
    until("unmarked", || mark().is_empty()).await;

    say(&mut socket, press).await;
    until("fitted again", || fleet.tmux.size(&fleet.lead) == "90x40").await;
    socket.close(None).await.unwrap();
    until("given back by the close", || {
        fleet.tmux.size(&fleet.lead) == was
    })
    .await;
    until("unmarked", || mark().is_empty()).await;
}
