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
    show(name, &["-p", key, "--value"]).await
}

async fn show(name: &str, what: &[&str]) -> String {
    let mut c = tokio::process::Command::new("systemctl");
    c.args(["--user", "show", name])
        .args(what)
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(10), c.output()).await {
        Ok(Ok(o)) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => String::new(),
    }
}

/// What `systemctl show` says of a unit whose server does not answer.
#[derive(Clone, Debug, Default)]
pub(crate) struct Says {
    pub active: String,
    pub result: String,
    pub enabled: String,
}

/// Starts in a row that brought no server, after which a skipped unit counts as down.
pub(crate) const SKIPPED_STARTS: u32 = 3;

/// Whether a start would bring the server: the unit's start condition refused the last one, as a
/// server beside it answered then, and the unit is still to start with the computer. One that
/// somebody stopped says `success` and stays stopped.
pub(crate) fn due(says: &Says, starts: u32) -> bool {
    says.active == "inactive"
        && says.result == "exec-condition"
        && says.enabled == "enabled"
        && starts < SKIPPED_STARTS
}

/// What the unit says after the host started it `starts` times in a row.
pub(crate) fn answer(says: &Says, starts: u32) -> Away {
    match due(says, starts) {
        true => Away::OnItsWay,
        false => away(&says.active),
    }
}

/// One call, so the three are of one moment; all empty when there is no answer.
pub(crate) async fn ask(name: &str) -> Says {
    read(&show(name, &["-p", "ActiveState,Result,UnitFileState"]).await)
}

/// `Key=value` lines, by name: `systemctl` does not keep the order it was asked in.
fn read(shown: &str) -> Says {
    let of = |key: &str| {
        let line = shown
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='));
        line.unwrap_or_default().to_string()
    };
    Says {
        active: of("ActiveState"),
        result: of("Result"),
        enabled: of("UnitFileState"),
    }
}

/// Starts the unit `name`; one that runs is left as it is.
pub(crate) async fn start(name: &str) -> Result<()> {
    let mut c = tokio::process::Command::new("systemctl");
    c.args(["--user", "start", name]).kill_on_drop(true);
    // Longer than the unit's own wait for its server, and no more: a host pass waits here.
    let out = tokio::time::timeout(Duration::from_secs(15), c.output())
        .await
        .context("no answer")??;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Why no agent can be started while the unit `name` has no server, and what to do.
pub(crate) fn words(name: &str, away: Away) -> String {
    if away == Away::OnItsWay {
        return format!("tmux's service {name} is starting its server: try again in a moment");
    }
    format!(
        "tmux's service {name} is not running (stopped, given up after faults, or refused by its \
         start check), so no agent can be started: `journalctl --user -u {name}` says why; then run `systemctl --user reset-failed {name}` and `systemctl --user \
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
        // kill/mux_stop.rs runs nothing: it reads the word in an agent's line and refuses it.
        let known = [
            "chores.rs",
            "cli/onboard/units.rs",
            "kill/mux_stop.rs",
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
        // `--remove`, and the way back into panes.
        assert_eq!(code.matches("\"disable\"").count(), 2);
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
        let here = include_str!("service_unit.rs");
        let here = here.split("#[cfg(test)]\nmod tests").next().unwrap();
        for verb in [
            "restart",
            "try-restart",
            "reload-or-restart",
            "stop",
            "kill",
        ] {
            assert!(!here.contains(&format!("\"{verb}\"")), "{verb}");
        }
    }

    fn says(active: &str, result: &str, enabled: &str) -> Says {
        Says {
            active: active.into(),
            result: result.into(),
            enabled: enabled.into(),
        }
    }

    /// Only a skipped start is taken up again, and not for ever.
    #[test]
    fn a_skipped_unit_is_started_a_few_times_and_then_is_down() {
        let skipped = says("inactive", "exec-condition", "enabled");
        for starts in 0..SKIPPED_STARTS {
            assert!(due(&skipped, starts));
            assert_eq!(answer(&skipped, starts), Away::OnItsWay);
        }
        assert!(!due(&skipped, SKIPPED_STARTS));
        assert_eq!(answer(&skipped, SKIPPED_STARTS), Away::Down);
    }

    #[test]
    fn a_unit_stopped_by_hand_or_switched_off_is_never_started() {
        for left in [
            says("inactive", "success", "enabled"),
            says("inactive", "exec-condition", "disabled"),
            says("inactive", "exec-condition", "masked"),
            says("failed", "signal", "enabled"),
        ] {
            assert!(!due(&left, 0), "{left:?}");
            assert_eq!(answer(&left, 0), Away::Down, "{left:?}");
        }
    }

    #[test]
    fn what_a_unit_says_is_read_by_name_whatever_the_order() {
        let got = read("ActiveState=inactive\nUnitFileState=enabled\nResult=exec-condition\n");
        assert_eq!(got.active, "inactive");
        assert_eq!(got.result, "exec-condition");
        assert_eq!(got.enabled, "enabled");
        assert_eq!(read("").active, "");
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
