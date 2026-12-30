//! Two steps of a spawn that a program may ask for: the wait for its input box, and a log file
//! of its own. What each program needs is in `src/program/`, the lean start in `lean.rs`.

use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::screen_text;
use crate::fleet_config::Profile;
use crate::host::Host;
use crate::mux::Mux;
use crate::program::Program;
use crate::program::screen::{blocking_screen, input_box_shows};
use crate::program::start::chosen_log;

/// A program that writes the quota failure the host acts on only to its log (`Start::log_flag`)
/// gets a stable host-owned log path per agent; the file is truncated so a previous run's line
/// cannot be mistaken for this agent's.
pub(super) fn log_arg(host: &Host, name: &str, prof: &mut Profile) -> Result<()> {
    let Some(flag) = Program::of(&prof.kind).and_then(|p| p.start.log_flag) else {
        return Ok(());
    };
    if chosen_log(&prof.kind, &prof.args).is_some() {
        bail!("{} profile already chooses {flag}", prof.kind);
    }
    let path = crate::host::log_path(&host.cfg.data_dir, &prof.kind, name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    std::fs::write(&path, "").with_context(|| format!("truncate {}", path.display()))?;
    prof.args.push(flag.into());
    prof.args.push(path.to_string_lossy().into_owned());
    Ok(())
}

/// How long a program may take to show its input box once herdr calls it idle or done, and how
/// often the pane is read meanwhile.
const INPUT_BOX_WAIT: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 30_000 });
const INPUT_BOX_POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1000 });

/// Wait for the program's own input box (`BeforeBrief::InputBox`). Anything else, a dialog or
/// not, is not ready: it fails the spawn with a cause, a known dialog's when one shows
/// (`blocking_screen`, a label only), and the caller adds the screen.
pub(super) async fn input_box_wait(sock: &Mux, pane: &str, kind: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + INPUT_BOX_WAIT;
    loop {
        let screen = screen_text(sock, pane)
            .await
            .context("cannot read the screen before the brief")?;
        if input_box_shows(kind, &screen) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            match blocking_screen(Some(kind), &screen) {
                Some(cause) => bail!("{cause}"),
                None => bail!(
                    "{kind} never showed its input prompt: the operator decides what holds it"
                ),
            }
        }
        tokio::time::sleep(INPUT_BOX_POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_config::quota_kind;
    use crate::spawn::tests::{CFG, cfg, host_at};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// #1694: a profile that pays with a key is not counted with the subscription.
    #[test]
    fn an_env_file_profile_is_counted_by_its_key() {
        let of = |toml: &str| quota_kind(&toml::from_str::<Profile>(toml).unwrap());
        let claude = of(
            "kind = \"claude\"\nenv_file = { ANTHROPIC_AUTH_TOKEN = \"~/k\" }\nenv = { CLAUDE_CONFIG_DIR = \"~/c\" }",
        );
        let codex = of("kind = \"codex\"\nenv_file = { OPENROUTER_API_KEY = \"~/k\" }");
        assert_eq!(claude, "key@~/k");
        assert_eq!(codex, claude, "one key is one account");
        assert_eq!(of("kind = \"codex\""), "codex");
    }

    #[test]
    fn agy_gets_a_host_owned_per_agent_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let host = host_at(dir.path(), dir.path().join("sock"), false);
        let mut prof = Profile {
            kind: "agy".into(),
            args: Vec::new(),
            unset_env: Vec::new(),
            env: BTreeMap::new(),
            env_file: BTreeMap::new(),
            prefix: String::new(),
            cap: None,
            fallback: None,
            on_quota: None,
            handoff_min: None,
            host: None,
            browser: false,
            review: Vec::new(),
            review_ready: false,
            mcp: Vec::new(),
            widen: Default::default(),
        };
        log_arg(&host, "ag-7", &mut prof).unwrap();
        assert_eq!(prof.args[0], "--log-file");
        let path = PathBuf::from(&prof.args[1]);
        assert!(path.starts_with(dir.path().join("agy")));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        std::fs::write(&path, "old").unwrap();
        let mut next = Profile {
            kind: "agy".into(),
            args: Vec::new(),
            unset_env: Vec::new(),
            env: BTreeMap::new(),
            env_file: BTreeMap::new(),
            prefix: String::new(),
            cap: None,
            fallback: None,
            on_quota: None,
            handoff_min: None,
            host: None,
            browser: false,
            review: Vec::new(),
            review_ready: false,
            mcp: Vec::new(),
            widen: Default::default(),
        };
        log_arg(&host, "ag-7", &mut next).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "",
            "each spawn truncates the run's log"
        );
        let mut custom = Profile {
            args: vec!["--log-file".into(), "/chosen.log".into()],
            ..prof
        };
        assert!(log_arg(&host, "ag-8", &mut custom).is_err());
        let src = CFG.replace(
            "[profiles.devin]",
            "[profiles.devin]\nargs = [\"--log-file\", \"x\"]",
        );
        assert!(
            cfg(&src).is_ok(),
            "another kind may use an unrelated args list"
        );
        let agy_src = r#"
session = "s"
brief = "b.md"
[profiles.agy]
kind = "agy"
args = ["--log-file", "x"]
prefix = "ag-"
[[rules]]
profile = "agy"
"#;
        let e = cfg(agy_src).unwrap_err().to_string();
        assert!(e.contains("may not choose agy's --log-file"), "{e}");
    }

    #[test]
    fn a_claude_profile_env_names_its_own_quota_account() {
        let src = CFG.replacen(
            "unset_env = [\"X\"]",
            "env = { CLAUDE_CONFIG_DIR = \"~/.claude-work\" }",
            1,
        );
        let c = cfg(&src).unwrap();
        assert_eq!(quota_kind(&c.profiles["sonnet"]), "claude@~/.claude-work");
        assert_eq!(quota_kind(&c.profiles["devin"]), "devin");

        for stock in ["~/.claude", "~/.claude/"] {
            let c = cfg(&src.replacen("~/.claude-work", stock, 1)).unwrap();
            assert_eq!(quota_kind(&c.profiles["sonnet"]), "claude", "{stock}");
        }
    }
}
