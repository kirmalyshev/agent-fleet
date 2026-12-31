//! Lines are judged only: no test names a server to a real tmux or herdr.

use super::*;

/// A hook in an agent's herdr pane, and the folder that is its scratch.
struct Pane {
    scratch: tempfile::TempDir,
    tmux: Option<String>,
}

impl Pane {
    fn new(tmux: bool) -> Self {
        let scratch = tempfile::tempdir().unwrap();
        std::fs::create_dir(scratch.path().join("h")).unwrap();
        // SAFETY: getuid has no precondition and cannot fail.
        let uid = unsafe { libc::getuid() };
        let tmux = tmux.then(|| format!("/tmp/tmux-{uid}/agent-fleet-default,1,0"));
        Self { scratch, tmux }
    }

    fn says(&self, line: &str) -> Option<String> {
        let scratch = self.scratch.path().to_str().unwrap();
        // SAFETY: getuid has no precondition and cannot fail.
        let uid = unsafe { libc::getuid() }.to_string();
        let line = line.replace("{S}", scratch).replace("{U}", &uid);
        refusal(&line, &|key| match key {
            "TMPDIR" => Some(scratch.to_string()),
            "HOME" => Some("/home/someone".to_string()),
            "TMUX" => self.tmux.clone(),
            _ => None,
        })
    }
}

#[test]
fn ending_a_server_that_may_hold_agents_is_refused() {
    for line in [
        "tmux kill-server",
        "tmux -L agent-fleet-x kill-server",
        "tmux -Lagent-fleet-x kill-server",
        "tmux -L agent-fleet-$AGENT_FLEET_INSTANCE kill-server",
        "tmux -L agent-fleet-x kill-session -t fleet",
        "tmux -L agent-fleet-x kill-window -a",
        "tmux -L agent-fleet-x kill-pane -a -t %1",
        "tmux -L default kill-server",
        "tmux kill-ser",
        "tmux kill-session",
        "tmux kill-session -a",
        "tmux kill-session -at mine",
        "tmux kill-window",
        "tmux -S /tmp/tmux-{U}/default kill-server",
        "tmux -S /tmp/tmux-{U}/agent-fleet-x kill-session -t fleet",
        "tmux -S rel/s kill-server",
        "tmux -S \"$d/s\" kill-server",
        "tmux -S /home/someone/s kill-server",
        "tmux -L \"$name\" kill-server",
        "TMUX_TMPDIR=/no/such tmux -L agent-fleet-x kill-server",
        "TMUX_TMPDIR=/tmp tmux -L agent-fleet-x kill-server",
        "env -i tmux kill-server",
        "sh -c 'tmux kill-server'",
        "env -S 'tmux kill-server'",
        "env --split-string='tmux' kill-server",
        "env -i HOME=/home/someone -S 'herdr server stop'",
        "bash -lc \"sleep 1; tmux -L agent-fleet-x kill-server\"",
        "X=1 env Y=2 timeout 5 /usr/bin/tmux kill-server",
        "tmux ls \\; kill-server",
        "tmux ls ';' kill-server",
        "herdr server stop",
        "herdr --session s server stop",
        "herdr server stop --session=s",
        "herdr --remote-keybindings local server stop",
        "herdr --remote-keybindings=local server stop",
        "herdr session stop s",
        "herdr session delete s",
        "HOME={S}/h herdr server stop",
        "env -i HOME=/home/someone herdr server stop",
        "env -i HOME={S}/h HERDR_SOCKET_PATH=/x herdr server stop",
        "env -i HOME={S}/h XDG_CONFIG_HOME=/home/someone/.config herdr server stop",
        "systemctl --user stop agent-fleet-tmux",
        "systemctl --user restart 'agent-fleet-*'",
        "loginctl terminate-user someone",
        "loginctl terminate-session 1",
        "loginctl kill-session 1",
        "loginctl terminate-seat seat0",
        "systemctl --user stop af.slice",
        "systemctl --user stop af-s_1.slice",
        "systemctl stop user@1001.service",
        "systemctl stop user@$(id -u).service",
        "systemctl kill session-2.scope",
        "systemctl stop user-1001.slice",
        "systemctl --user stop 'af*'",
        "TMUX_TMPDIR={S} env -i tmux -L agent-fleet-x kill-server",
        "TMUX_TMPDIR={S} env -u TMUX_TMPDIR tmux -L agent-fleet-x kill-server",
        "TMUX_TMPDIR={S} env -uTMUX_TMPDIR tmux -L agent-fleet-x kill-server",
        "TMUX_TMPDIR={S} env --unset=TMUX_TMPDIR tmux -L agent-fleet-x kill-server",
        "TMUX_TMPDIR={S} env --unset TMUX_TMPDIR tmux -L agent-fleet-x kill-server",
        "env --unset TMUX tmux kill-server",
        "HOME={S}/h env -i herdr server stop",
        "env -i HOME={S}/h env -u HOME herdr server stop",
    ] {
        assert!(Pane::new(false).says(line).is_some(), "passed: {line}");
    }
}

#[test]
fn in_a_tmux_pane_its_server_is_the_fleets() {
    let pane = Pane::new(true);
    for line in [
        "tmux kill-server",
        "tmux kill-session -t mine",
        "tmux -S /tmp/tmux-{U}/agent-fleet-default kill-server",
    ] {
        assert!(pane.says(line).is_some(), "passed: {line}");
    }
    for line in [
        "tmux kill-window -t x",
        "tmux kill-pane -t x",
        "TMUX_TMPDIR={S} tmux -L agent-fleet-x kill-server",
        "tmux -L mytest kill-server",
    ] {
        assert_eq!(pane.says(line), None, "{line}");
    }
}

#[test]
fn an_own_server_and_asking_pass() {
    for line in [
        "tmux -S {S}/s kill-server",
        "tmux -S \"$TMPDIR/s\" kill-server",
        "tmux -S ${TMPDIR}/s kill-session -a",
        "TMUX_TMPDIR={S} tmux -L agent-fleet-x kill-server",
        "TMUX_TMPDIR=$TMPDIR tmux kill-server",
        "tmux -L mytest kill-server",
        "tmux kill-session -t mine",
        "tmux kill-window -t x",
        "tmux kill-pane -a",
        "tmux -L agent-fleet-x list-panes -a",
        "tmux -L agent-fleet-x has-session -t fleet",
        "tmux -L agent-fleet-x attach",
        "tmux kill-server --help",
        "herdr server stop --help",
        "herdr session stop -h",
        "herdr session list",
        "herdr server reload-config",
        "herdr status",
        "herdr --machine box server stop",
        "herdr --machine=box server stop",
        "herdr --remote box server stop",
        "herdr --remote=box server stop",
        "ssh box tmux kill-server",
        "env -i HOME={S}/h PATH=\"$PATH\" herdr server stop",
        "env -i HOME={S}/h herdr --session s server stop",
        "env -i AGENT_FLEET_JOB=agent:h/s/me HOME={S}/h PATH=\"$PATH\" herdr server stop",
        "env -i HOME={S}/h -S 'herdr server stop'",
        "env -S 'tmux -L mytest' kill-server",
        "systemctl --user status agent-fleet-tmux",
        "systemctl --user status af.slice",
        "systemctl show user@1001.service",
        "systemctl --user stop afc-12-34.scope",
        "loginctl session-status 1",
        "env -u HERDR_ENV TMUX_TMPDIR={S} tmux -L agent-fleet-x kill-server",
        "env -i TMUX_TMPDIR={S} tmux -L agent-fleet-x kill-server",
        "systemctl --user restart agent-fleet-hub",
        "./dev down --release",
        "echo tmux kill-server",
        "grep -n 'herdr server stop' docs/GUIDE.md",
    ] {
        assert_eq!(Pane::new(false).says(line), None, "{line}");
    }
}

/// Every command a refusal names passes, as it is written there.
#[test]
fn the_form_in_each_refusal_passes() {
    let pane = Pane::new(false);
    for (line, form) in [
        ("tmux kill-server", "tmux -S \"$TMPDIR/s\" kill-server"),
        (
            "herdr server stop",
            "env -i HOME=\"$TMPDIR/h\" PATH=\"$PATH\" herdr server stop",
        ),
    ] {
        let why = pane.says(line).unwrap();
        assert!(why.contains(form), "{why}");
        assert!(why.ends_with(&format!("Blocked: {line}")), "{why}");
        assert_eq!(pane.says(form), None, "{form}");
    }
}

#[test]
fn an_update_of_herdr_has_its_own_words() {
    let why = Pane::new(false).says("herdr update --handoff").unwrap();
    assert!(why.contains("changes the program") && !why.contains("stops herdr"));
}

/// The hook asks it: the call stands in `hook()`.
#[test]
fn the_hook_refuses_it() {
    let call = serde_json::json!({
        "tool_name": "Bash",
        "tool_input": { "command": "herdr server stop" },
    });
    let why = super::super::hook(&call.to_string()).unwrap();
    assert!(why.starts_with(HERDR_REFUSAL), "{why}");
}
