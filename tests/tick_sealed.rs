//! #3239: a tick started by hand with the agents' token, on a hub where only the host's own token
//! writes as the host: refused as before, and now it says so and did not complete, so `doctor`
//! speaks. What a sealed host starts is tested in `src/tick/handed/tests.rs`.

mod common;

use std::process::{Command, Stdio};

use common::{ClosedHome, HubSocket, Watch, write_script};

const BIN: &str = env!("CARGO_BIN_EXE_agent-fleet");
const GH: &str = r#"#!/bin/sh
case "$*" in
  "pr list "*) echo '[
    {"number":2,"title":"red","headRefName":"b","headRefOid":"0123456789012345678901234567890123456789",
     "isDraft":false,"url":"u","isCrossRepository":false,"mergeable":"MERGEABLE",
     "statusCheckRollup":[{"status":"COMPLETED","conclusion":"FAILURE","name":"t"}]}]' ;;
  "api repos/o/r --jq .default_branch") echo main ;;
  *) echo '[]' ;;
esac
"#;

#[test]
fn a_refused_tick_by_hand_fails_by_name_and_did_not_complete() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path();
    for sub in ["hub", "data", "cfg"] {
        std::fs::create_dir(t.join(sub)).unwrap();
    }
    let command = |data: &str| {
        let mut c = Command::new(BIN);
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .closed_home(t)
            .env("AGENT_FLEET_HOME", t.join(data))
            .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
            .env("AGENT_FLEET_GH", t.join("gh"))
            .current_dir(t);
        c
    };
    write_script(&t.join("gh"), GH);
    let repos = format!("brief = \"b\"\n[repos]\n\"o/r\" = \"{}\"\n", t.display());
    std::fs::write(t.join("cfg/fleet.toml"), repos).unwrap();
    std::fs::write(t.join("hub/token"), "shared").unwrap();
    std::fs::write(t.join("data/token"), "shared").unwrap();
    let minted = command("hub")
        .args(["mint-token", "host:h", "--out"])
        .arg(t.join("host.token"))
        .status();
    assert!(minted.unwrap().success());
    let socket = HubSocket::new();
    let url = format!("http://{}", socket.addr);
    let watch = Watch::new();
    watch.folder(t);
    let mut hub = command("hub");
    hub.args(["hub", "--listen", &socket.addr])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let hub = socket.spawn(&mut hub, &watch);
    watch.keep(hub);

    let out = command("data")
        .args(["--hub", &url, "--host-name", "h", "coordinator", "tick"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{said}");
    let refused = "Error: pr.state of o/r#2 not written: hub refused (403 Forbidden)";
    assert!(said.contains(refused), "{said}");
    assert!(!t.join("cfg/coordinator-tick-completed").exists());
}
