//! What spawn knows about each agent program: the wait for claude's input box, codex's start
//! arguments, agy's log and folder trust, and the quota account a profile uses. What a screen says
//! is in `screens.rs`, the lean start in `lean.rs`. Which step runs for which kind is still chosen
//! in `spawn.rs`, `spawn/pane.rs`, `spawn/routing.rs` and `stuck.rs`.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::screen_text;
use crate::event::*;
use crate::fleet_config::Profile;
use crate::host::Host;
use crate::mux::Mux;
use crate::screens::{blocking_screen, claude_ready};

/// `raw` as a reversible-ish quota-account label: printable path characters stay readable,
/// everything else percent-encodes so whitespace or separators cannot corrupt views.
fn quota_account_label(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || "._-~/".contains(c) {
            out.push(c);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// The start of the quota key of a profile that pays with its own key (`env_file`, #1694).
pub(crate) const KEY_ACCOUNT: &str = "key@";

/// The quota key a profile uses. A profile with an `env_file` pays with that key, not with its
/// program's account: it is keyed by the files, so profiles of two programs on one key share it.
/// Most other profiles share their program's one account; a claude
/// profile that explicitly exports `CLAUDE_CONFIG_DIR` names a separate account by that raw
/// configured value, so the key needs no knowledge of the target host's home directory.
pub(crate) fn quota_kind(profile: &Profile) -> String {
    if !profile.env_file.is_empty() {
        let files: BTreeSet<&String> = profile.env_file.values().collect();
        let labels: Vec<String> = files.iter().map(|f| quota_account_label(f)).collect();
        return format!("{KEY_ACCOUNT}{}", labels.join("+"));
    }
    if profile.kind == "claude"
        && let Some(dir) = profile.env.get("CLAUDE_CONFIG_DIR")
        && !dir.is_empty()
        // `Path` equality ignores a trailing slash. Only the tilde spelling: every machine
        // must compute the same key, and an absolute home path means something on one of them.
        && Path::new(dir) != Path::new("~/.claude")
    {
        return format!("claude@{}", quota_account_label(dir));
    }
    profile.kind.clone()
}

/// agy writes the quota failure the host acts on only to its log. Give every agy a stable
/// host-owned log path; the file is truncated so a previous run's line cannot be mistaken for
/// this agent's.
pub(super) fn agy_log_arg(host: &Host, name: &str, prof: &mut Profile) -> Result<()> {
    if prof
        .args
        .iter()
        .any(|a| a == "--log-file" || a.starts_with("--log-file="))
    {
        bail!("agy profile already chooses --log-file");
    }
    let path = crate::host::agy_log_path(&host.cfg.data_dir, name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    std::fs::write(&path, "").with_context(|| format!("truncate {}", path.display()))?;
    prof.args.push("--log-file".into());
    prof.args.push(path.to_string_lossy().into_owned());
    Ok(())
}

/// (#466) Every coordinator session is named `coordinator`, a spawned root's too. A
/// claude spawn at `root-coordinator` gets claude's `--name coordinator`, unless its profile
/// already names the session.
pub(super) fn coordinator_name_args(
    kind: &str,
    level: Option<Level>,
    args: &[String],
) -> Vec<String> {
    let named = args
        .iter()
        .any(|a| a == "-n" || a == "--name" || a.starts_with("--name="));
    if kind == "claude" && level == Some(Level::RootCoordinator) && !named {
        vec!["--name".into(), "coordinator".into()]
    } else {
        Vec::new()
    }
}

/// The composer line of `kind`'s input box on `screen`: the only place a brief can land.
/// codex opens it with `›`, devin with `❭`, agy with `>` (claude is answered by
/// `claude_ready`, never this) — it may hold our text, or none of it. A screen without
/// one — a dialog, a spinner, the agent mid-work — is no place to re-send: agy's box is
/// a bare `>` row — a `> text` line reads as its own submitted echo — that stays drawn
/// while it works, so the `esc to cancel` footer refuses it; devin's `❭` stays drawn
/// too, then holding "Guide Devin while it works" under an `(esc` spinner. An unknown
/// kind answers to the usual `›`/`❯` pair.
pub(super) fn input_box_shows(kind: &str, screen: &str) -> bool {
    let tail: Vec<&str> = screen
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(5)
        .collect();
    match kind {
        "agy" => !screen.contains("esc to cancel") && tail.iter().any(|l| l.trim() == ">"),
        "devin" => {
            !tail.iter().any(|l| l.contains("(esc"))
                && tail.iter().any(|l| {
                    l.trim_start()
                        .strip_prefix('❭')
                        .is_some_and(|r| !r.trim_start().starts_with("Guide Devin"))
                })
        }
        _ => tail.iter().any(|l| l.trim_start().starts_with(['›', '❯'])),
    }
}

/// How long claude may take to show its input box once herdr calls it idle or done, and how
/// often the pane is read meanwhile.
const CLAUDE_READY_WAIT: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 30_000 });
const CLAUDE_READY_POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1000 });

/// Wait for claude's own input box (`claude_ready`). Anything else, a dialog or not, is not
/// ready: it fails the spawn with a cause, the trust dialog's when it shows
/// (`blocking_screen`, a label only), and the caller adds the screen.
pub(super) async fn claude_ready_wait(sock: &Mux, pane: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + CLAUDE_READY_WAIT;
    loop {
        let screen = screen_text(sock, pane)
            .await
            .context("cannot read the screen before the brief")?;
        if claude_ready(&screen) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "{}",
                blocking_screen(Some("claude"), &screen).unwrap_or(
                    "claude never showed its input prompt: the operator decides what holds it"
                )
            );
        }
        tokio::time::sleep(CLAUDE_READY_POLL).await;
    }
}

/// codex asks "Trust this folder?" in every directory its config does not list, and a fresh
/// worktree never is: the brief would land on the dialog. Trust the worktree for this run only;
/// an inline table keys the path whole, where a dotted `-c` key splits it at its dots. The table
/// replaces codex's own `projects` for the run, so the path is keyed as given and as resolved:
/// codex looks up its cwd, which is the real path when the given one runs through a symlink.
/// An outdated codex also asks to update before its prompt, and the brief would wait on that
/// dialog until the spawn times out: the check is off for the run.
pub(super) fn codex_start_args(worktree: &str) -> [String; 4] {
    let keys: BTreeSet<String> = [worktree.to_string(), crate::scan::real(worktree)].into();
    let table: Vec<String> = keys
        .into_iter()
        .map(|k| format!("{}={{trust_level=\"trusted\"}}", toml::Value::String(k)))
        .collect();
    [
        "-c".into(),
        format!("projects={{{}}}", table.join(",")),
        "-c".into(),
        "check_for_update_on_startup=false".into(),
    ]
}

/// agy asks "Do you trust this folder?" in every folder its settings do not list (#628), and the
/// brief would wait on that dialog until the spawn times out. Add the worktree, as given and as
/// resolved, to `trustedWorkspaces` in `settings` (agy's `settings.json`) before it starts. Other
/// keys stay; entries are never removed (the list only grows); a settings file that is not a JSON object is left alone and fails the spawn.
pub(super) fn agy_trust_worktree(settings: &Path, worktree: &str) -> Result<()> {
    // Spawns run concurrently in one host process: an unlocked read-modify-write loses an entry.
    // ponytail: other processes writing agy's settings are not covered.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut v: Value = match std::fs::read_to_string(settings) {
        Ok(s) => serde_json::from_str(&s)
            .ok()
            .filter(Value::is_object)
            .with_context(|| format!("{} is not a JSON object", settings.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e).with_context(|| format!("read {}", settings.display())),
    };
    let list = v["trustedWorkspaces"].take();
    let mut list = match list {
        Value::Null => Vec::new(),
        Value::Array(a) => a,
        _ => bail!("{}: trustedWorkspaces is not a list", settings.display()),
    };
    let mut changed = false;
    for key in [worktree.to_string(), crate::scan::real(worktree)] {
        if !list.iter().any(|x| x.as_str() == Some(&key)) {
            list.push(Value::String(key));
            changed = true;
        }
    }
    v["trustedWorkspaces"] = Value::Array(list);
    if changed {
        if let Some(dir) = settings.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = settings.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&v)?)?;
        std::fs::rename(&tmp, settings).with_context(|| format!("write {}", settings.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::tests::{CFG, cfg, host_at};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    fn agy_trusts_its_worktree_and_keeps_the_rest_of_its_settings() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("g/settings.json");
        agy_trust_worktree(&f, "/w/a").unwrap();
        std::fs::write(&f, r#"{"theme":"x","trustedWorkspaces":["/old","/w/a"]}"#).unwrap();
        agy_trust_worktree(&f, "/w/a").unwrap();
        agy_trust_worktree(&f, "/w/b").unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["theme"], "x");
        assert_eq!(v["trustedWorkspaces"], json!(["/old", "/w/a", "/w/b"]));
        std::fs::write(&f, "not json").unwrap();
        assert!(agy_trust_worktree(&f, "/w/c").is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "not json");
    }

    #[test]
    fn concurrent_agy_trusts_lose_no_entry() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("settings.json");
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let f = f.clone();
                std::thread::spawn(move || agy_trust_worktree(&f, &format!("/w/{i}")).unwrap())
            })
            .collect();
        hs.into_iter().for_each(|h| h.join().unwrap());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["trustedWorkspaces"].as_array().unwrap().len(), 8);
    }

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
        };
        agy_log_arg(&host, "ag-7", &mut prof).unwrap();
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
        };
        agy_log_arg(&host, "ag-7", &mut next).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "",
            "each spawn truncates the run's log"
        );
        let mut custom = Profile {
            args: vec!["--log-file".into(), "/chosen.log".into()],
            ..prof
        };
        assert!(agy_log_arg(&host, "ag-8", &mut custom).is_err());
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
