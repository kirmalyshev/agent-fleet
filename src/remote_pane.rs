//! The pane of an agent on another machine than the hub's (#2500): what the hub and that
//! machine's host share. The host dials, the hub relays, and nothing on this road types.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::OnceCell;

use crate::mux::Panes;
use crate::mux::view::{View, orca_panes};

/// The longest one message of a view may be: a frame or a whole screen.
pub(crate) const MAX_MESSAGE: usize = 4 << 20;
/// The views one host shows at once.
pub(crate) const MAX_VIEWS: usize = 4;
/// Beside the hub's token table: the `panes:<host> <token>` lines. No older hub reads it.
pub(crate) const TOKENS: &str = "pane-tokens";
/// In the host's config folder. No older host reads either.
pub(crate) const TOKEN: &str = "pane-token";
pub(crate) const SETTING: &str = "panes.toml";
/// In the host's data dir: how its connection to the hub stands, for `doctor`.
pub(crate) const LINK: &str = "panes-link";
pub(crate) const CONNECTED: &str = "connected";
/// Who can read once reading is on, said wherever it is turned on. The guide and the protocol
/// hold the same words, and a test compares them.
pub(crate) const WHO_READS: &str = "Once reading of a machine is on, whoever holds the hub's \
    shared token or a paired phone sees the screens of its coordinator and leads, with whatever \
    stands on them, secrets included. Every agent on the hub's machine could too.";

/// What the hub asks of a host: never a pane id, never a command.
#[derive(Serialize, Deserialize)]
pub(crate) struct Open {
    pub(crate) view: String,
    pub(crate) agent: String,
    pub(crate) life: String,
}

#[derive(Deserialize)]
struct Setting {
    remote: Option<String>,
    /// `"on"`: the owner lets one type. A key of its own, which older releases pass over and
    /// keep reading; any other value, of any kind, types nothing.
    typing: Option<toml::Value>,
}

/// The words `panes typing on` asks a `yes` to, as the operator approved them.
pub(crate) const TYPING_PRICE: &str = "
From the board one can then type into this machine's coordinator and leads.
What is typed there can run any command on this machine, as you.

Who can type then:
- you, on the board
- a paired phone, or whoever else holds the hub's shared token
- every agent on the hub's machine, as it can read that token
- whoever controls the hub's machine

Whoever holds this machine's pane token can pose as it and read what is typed.
If the hub's address is plain http, what is typed crosses the network readable.

Off again: agent-fleet panes typing off
";

/// Whether the machine's owner lets the board type here, too. Only the key of its own says so,
/// beside reading turned on by name: `remote = "type"` never types.
pub(crate) fn typing(config_dir: &Path) -> bool {
    matches!(reading(config_dir), Ok(true))
        && setting(config_dir).is_some_and(|s| {
            s.remote.as_deref() == Some("read")
                && s.typing.as_ref().and_then(|v| v.as_str()) == Some("on")
        })
}

fn setting(config_dir: &Path) -> Option<Setting> {
    let text = std::fs::read_to_string(config_dir.join(SETTING)).ok()?;
    toml::from_str(&text).ok()
}

/// `agent-fleet panes typing on|off`. Off leaves reading as it is.
pub(crate) fn turn_typing(config_dir: &Path, on: bool) -> Result<()> {
    let reads = matches!(reading(config_dir), Ok(true));
    let text = if on {
        anyhow::ensure!(
            reads && token(config_dir).is_some(),
            "reading comes first: `agent-fleet panes on <token file>`"
        );
        "remote = \"read\"\ntyping = \"on\"\n"
    } else if reads {
        "remote = \"read\"\n"
    } else {
        // Nothing types here; a file that cannot be read is left for its owner.
        return Ok(());
    };
    crate::files::write_private(config_dir, SETTING, text.as_bytes())?;
    Ok(())
}

/// Whether the machine's owner lets its panes be read. No file says no.
pub(crate) fn reading(config_dir: &Path) -> Result<bool> {
    let file = config_dir.join(SETTING);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let said: Setting = toml::from_str(&text).with_context(|| file.display().to_string())?;
    match said.remote.as_deref() {
        None | Some("off") => Ok(false),
        // "type" reads and no more: typing has a key and a command of its own.
        Some("read" | "type") => Ok(true),
        Some(other) => anyhow::bail!(
            "{}: remote = {other:?}; it is \"off\", \"read\" or \"type\"",
            file.display()
        ),
    }
}

pub(crate) fn token(config_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(config_dir.join(TOKEN)).ok()?;
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

/// `agent-fleet panes on <token file>`, or `off` without one.
pub(crate) fn turn(config_dir: &Path, token_file: Option<&Path>) -> Result<()> {
    let say = match token_file {
        Some(from) => {
            let token = std::fs::read_to_string(from)
                .with_context(|| format!("read {}", from.display()))?;
            anyhow::ensure!(!token.trim().is_empty(), "{} is empty", from.display());
            crate::files::write_private(config_dir, TOKEN, token.trim().as_bytes())?;
            "read"
        }
        None => "off",
    };
    let text = format!("remote = \"{say}\"\n");
    crate::files::write_private(config_dir, SETTING, text.as_bytes())?;
    Ok(())
}

/// What is missing for this machine's panes to be read on the board; nothing when nobody began.
pub(crate) fn missing(config_dir: &Path, data_dir: &Path) -> Vec<String> {
    let reads = reading(config_dir);
    let has_token = token(config_dir).is_some();
    let on = "`agent-fleet panes on <token file>`";
    match reads {
        Err(e) => vec![format!("{e:#}")],
        Ok(false) if !has_token || config_dir.join(SETTING).exists() => Vec::new(),
        Ok(false) => vec![format!(
            "a pane token is there and reading is not turned on: {on}"
        )],
        Ok(true) if !has_token => vec![format!(
            "reading is on and there is no pane token: on the hub's machine `agent-fleet \
             mint-token panes:<this host> --out <file>`, then {on} here"
        )],
        Ok(true) => match std::fs::read_to_string(data_dir.join(LINK)) {
            Ok(l) if l.trim() == CONNECTED => typing_word(config_dir),
            Ok(l) => vec![format!(
                "reading is on and the hub sees no socket: {}",
                l.trim()
            )],
            Err(_) => vec![
                "reading is on and this machine's host has not connected: \
                            restart it on this release"
                    .into(),
            ],
        },
    }
}

/// What `doctor` says of typing: that it is on, or that an owner who wrote "type" only reads.
fn typing_word(config_dir: &Path) -> Vec<String> {
    if typing(config_dir) {
        return vec![
            "typing from the board is on here: `agent-fleet panes typing off` ends it".into(),
        ];
    }
    let asked = setting(config_dir).is_some_and(|s| s.remote.as_deref() == Some("type"));
    let word = "remote = \"type\" only reads: `agent-fleet panes typing on` turns typing on";
    (asked.then(|| word.into())).into_iter().collect()
}

/// Orca's terminals, read once however many panes are in them, and only when one is.
pub(crate) type OrcaPanes = OnceCell<Result<Panes, String>>;

/// The programs that show panes here, and the fleet whose tmux server may be shown.
pub(crate) struct Muxes<'a> {
    pub(crate) herdr: &'a str,
    pub(crate) orca: &'a str,
    pub(crate) fleet: Option<&'a str>,
    /// Herdr App's Core socket, where this machine names one.
    pub(crate) app: Option<&'a Path>,
}

/// The terminal of the agent `name` in `session`, proved by its pane. A tmux pane id is `%N`, an
/// Orca terminal handle `term_…` and a Herdr App address `t<N>`, which no herdr pane id is.
pub(crate) async fn find(
    muxes: &Muxes<'_>,
    session: &str,
    name: &str,
    pane: &str,
    sessions: &Result<BTreeMap<String, PathBuf>, String>,
    orca: &OrcaPanes,
) -> Result<View, String> {
    if pane.starts_with('%') {
        let fleet = muxes
            .fleet
            .ok_or("this hub has no instance, so no tmux server")?;
        return View::tmux(fleet, session, pane, name).await;
    }
    if pane.starts_with("term_") {
        let panes = orca.get_or_init(|| orca_panes(muxes.orca)).await;
        let panes = panes.as_ref().map_err(Clone::clone)?;
        return View::orca(muxes.orca, panes, pane, name);
    }
    if crate::mux::core_terminal_address(pane) {
        let socket = muxes
            .app
            .ok_or("this machine's fleet.toml names no core_socket")?;
        let fleet = muxes.fleet.ok_or("this hub has no instance")?;
        return View::herdr_app(socket, fleet, pane, name).await;
    }
    let sock = sessions.as_ref().map_err(Clone::clone)?.get(session);
    let sock = sock.ok_or_else(|| format!("no herdr session {session} runs here"))?;
    Ok(View::herdr(muxes.herdr, sock, session, pane))
}

/// Read off the tty itself: herdr's layout rectangles include borders and a scrollbar that its
/// config turns on and off, and its API names no column count.
pub(crate) fn tty_size(shell_pid: u32) -> Option<(u16, u16)> {
    use std::os::unix::fs::OpenOptionsExt;
    let out = std::process::Command::new("ps")
        .args(["-o", "tty=", "-p", &shell_pid.to_string()])
        .output()
        .ok()?;
    let tty = String::from_utf8(out.stdout).ok()?;
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(format!("/dev/{}", tty.trim()))
        .ok()?;
    let size = rustix::termios::tcgetwinsize(&tty).ok()?;
    (size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col, size.ws_row))
}

/// The view's end. `is_final`: the page does not try again by itself.
pub(crate) fn gone(why: &str, is_final: bool) -> String {
    let mut said = json!({ "type": "gone", "reason": why });
    if is_final {
        said["final"] = true.into();
    }
    said.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `t<N>` is Herdr App's, asked of its Core; a herdr pane id is not.
    #[tokio::test]
    async fn a_herdr_app_address_is_asked_of_its_core() {
        let d = tempfile::tempdir().unwrap();
        let mut muxes = Muxes {
            herdr: "herdr",
            orca: "orca",
            fleet: Some("inst"),
            app: None,
        };
        let sessions = Ok(BTreeMap::new());
        let orca = OrcaPanes::new();
        let said = async |muxes: &Muxes<'_>, pane| {
            let found = find(muxes, "s", "w-1", pane, &sessions, &orca).await;
            found.err().unwrap()
        };
        assert!(said(&muxes, "t7").await.contains("core_socket"));
        // Core goes on past the digits: `t1b`.
        assert!(said(&muxes, "t1b").await.contains("core_socket"));
        let socket = d.path().join("core.sock");
        muxes.app = Some(&socket);
        assert!(said(&muxes, "t7").await.contains("did not list"));
        for herdr in ["w1:t2", "t", "tab"] {
            assert!(said(&muxes, herdr).await.contains("no herdr session"));
        }
    }

    #[test]
    fn who_can_read_is_said_in_the_same_words_in_the_docs() {
        // A quoted block's `>` and the line breaks are the page's own.
        let flat = |t: &str| {
            let words = t.split_whitespace().filter(|w| *w != ">");
            words.collect::<Vec<_>>().join(" ")
        };
        assert!(WHO_READS.ends_with("Every agent on the hub's machine could too."));
        for doc in [
            include_str!("../docs/GUIDE.md"),
            include_str!("../docs/PROTOCOL.md"),
        ] {
            assert!(flat(doc).contains(&flat(WHO_READS)));
        }
    }
}
