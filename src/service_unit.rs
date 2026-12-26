//! The systemd user units `setup --service` makes (#1901): their names, where they are, and
//! what tmux's says while the fleet's server does not answer. Below both setup, which writes
//! them, and the tmux adapter, which leaves the server to its unit.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::client::DEFAULT_INSTANCE;

/// The first line of a unit `setup` wrote.
pub(crate) const MARK: &str = "# Made by `agent-fleet setup --service`.";

pub(crate) fn role_name(instance: &str, role: &str) -> String {
    match instance {
        DEFAULT_INSTANCE => role.into(),
        name => format!("{name}-{role}"),
    }
}

pub(crate) fn name(instance: &str, role: &str) -> String {
    format!("agent-fleet-{}.service", role_name(instance, role))
}

pub(crate) fn dir() -> Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let config = match config {
        Some(c) => c,
        None => PathBuf::from(std::env::var_os("HOME").context("no HOME")?).join(".config"),
    };
    Ok(config.join("systemd/user"))
}

/// Whether `file` is a unit `setup` wrote. Where it is, only that unit starts the server.
pub(crate) fn made(file: &Path) -> bool {
    std::fs::read_to_string(file).is_ok_and(|t| t.starts_with(MARK))
}

/// What a tmux unit whose server does not answer says of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Away {
    /// It is starting the server, or between two tries: wait.
    OnItsWay,
    /// Nothing will come by itself: it gave up after its tries, or somebody stopped it.
    Down,
}

/// `systemctl show`'s `ActiveState`. `deactivating` is the first state after a crash: systemd
/// ends what is left of the unit, up to 90 s, and then starts it again; a stopped unit says
/// `inactive` a moment later. `active` with no answer is a server just come or just gone. An
/// answer that cannot be read proves nothing and waits too, so a caller with no expiry of its
/// own bounds its wait.
fn away(active: &str) -> Away {
    match active {
        "failed" | "inactive" => Away::Down,
        _ => Away::OnItsWay,
    }
}

/// One value of the unit `name`, as `systemctl show` gives it; empty when it gives none.
pub(crate) async fn property(name: &str, key: &str) -> String {
    let mut c = tokio::process::Command::new("systemctl");
    c.args(["--user", "show", name, "-p", key, "--value"])
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(10), c.output()).await {
        Ok(Ok(o)) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => String::new(),
    }
}

pub(crate) async fn ask(name: &str) -> Away {
    away(&property(name, "ActiveState").await)
}

/// Why no agent can be started while the unit `name` has no server, and what to do.
pub(crate) fn words(name: &str, away: Away) -> String {
    if away == Away::OnItsWay {
        return format!("tmux's service {name} is starting its server: try again in a moment");
    }
    format!(
        "tmux's service {name} is not running, so no agent can be started: `journalctl --user -u \
         {name}` says why; then run `systemctl --user reset-failed {name}` and `systemctl --user \
         start {name}`"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A restart or a stop of tmux's unit ends every agent. Setup alone changes units: it
    /// starts them, and takes away with `disable` only what `--remove` found without windows.
    #[test]
    fn nothing_of_ours_restarts_or_stops_a_unit() {
        fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let path = e.path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    out.push((path.to_string_lossy().into_owned(), text));
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut all = Vec::new();
        sources(&root, &mut all);
        // The word, not the call: a caller may hand it to a helper.
        let word = concat!("\"system", "ctl\"");
        let mut callers: Vec<&str> = all
            .iter()
            .filter(|(_, text)| text.contains(word))
            .filter_map(|(path, _)| path.split("/src/").last())
            .collect();
        callers.sort();
        // chores reads a unit's state only; this file too. platform/linux.rs sets the limits
        // of the agents' slices and drops the empty ones (#2216): no service's unit.
        let known = [
            "chores.rs",
            "cli/onboard/units.rs",
            "platform/linux.rs",
            "service_unit.rs",
        ];
        assert_eq!(
            callers, known,
            "a new caller of systemctl: does it change a unit?"
        );
        let units = include_str!("cli/onboard/units.rs");
        let code = units.split("#[cfg(test)]").next().unwrap();
        for verb in [
            "restart",
            "try-restart",
            "reload-or-restart",
            "stop",
            "kill",
        ] {
            assert!(!code.contains(&format!("\"{verb}\"")), "{verb}");
        }
        assert_eq!(code.matches("\"disable\"").count(), 1);
        // The one stop there is of a slice with nothing in it.
        let slices = include_str!("platform/linux.rs");
        for verb in ["restart", "try-restart", "reload-or-restart", "kill"] {
            assert!(!slices.contains(&format!("\"{verb}\"")), "{verb}");
        }
        assert_eq!(slices.matches("\"stop\"").count(), 1);
        // Over the bus it only makes scopes.
        for call in ["StopUnit", "RestartUnit", "KillUnit"] {
            assert!(!slices.contains(call), "{call}");
        }
    }

    #[test]
    fn a_unit_on_its_way_and_one_that_gave_up_are_two_values() {
        for coming in ["activating", "deactivating", "active", "reloading", ""] {
            assert_eq!(away(coming), Away::OnItsWay, "{coming:?}");
        }
        for down in ["failed", "inactive"] {
            assert_eq!(away(down), Away::Down, "{down:?}");
        }
    }
}
