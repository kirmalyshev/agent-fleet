//! What spawn knows about each agent program: claude's readiness and folder trust, codex's
//! start arguments, agy's log, the browser MCP filter, the startup screens that block an agent,
//! and the quota account a profile uses. Which step runs for which kind is still chosen in
//! `spawn.rs`, `spawn/pane.rs`, `spawn/routing.rs` and `stuck.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Profile, load_in, profile_env_value, screen_text};
use crate::event::*;
use crate::host::Host;
use crate::mux::Mux;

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

/// Claude Code's own input box, ready for a brief: its top edge (a rule of `─`, which may carry
/// the session's `--name` near its end, as `──── coordinator ─`), a line starting with the
/// prompt glyph right below it, and a plain rule further down (the box's bottom edge).
pub(crate) fn claude_ready(screen: &str) -> bool {
    let rule = |l: &str| {
        let t = l.trim();
        t.chars().count() >= 10 && t.chars().all(|c| c == '─')
    };
    let top = |l: &str| {
        let t = l.trim();
        t.starts_with(&"─".repeat(10)) && t.ends_with('─')
    };
    let lines: Vec<&str> = screen.lines().collect();
    (1..lines.len()).any(|i| {
        top(lines[i - 1])
            && lines[i].trim_start().starts_with(['❯', '>'])
            && lines[i + 1..].iter().any(|l| rule(l))
    })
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

/// An MCP server whose name, command, args or url holds one of these (any case) is a browser.
const BROWSER_MCP: &[&str] = &[
    "chrome-devtools",
    "claude-in-chrome",
    "playwright",
    "puppeteer",
    "browser",
    // Codex's computer-use REPL: its stated use is driving the operator's Chrome.
    "node_repl",
    "cua_node",
];

/// The settings every claude agent needs from the fleet (#1162), as user settings are not read:
/// its hooks (a repo's own entries may repeat them), the status line that feeds quota and
/// rotation, no bypass-mode confirmation, and the long Bash timeout.
fn fleet_hooks(config_root: &Path) -> Value {
    let cmd = |c: &str| json!([{ "hooks": [{ "type": "command", "command": c }] }]);
    let guard = |c: &str| format!("command -v agent-fleet >/dev/null 2>&1 || exit 0; {c}");
    let mut hooks = serde_json::Map::new();
    for ev in [
        "UserPromptSubmit",
        "Stop",
        "StopFailure",
        "Notification",
        "PreCompact",
    ] {
        hooks.insert(ev.into(), cmd("agent-fleet hook signal || true"));
    }
    hooks.insert(
        "PostToolUse".into(),
        cmd(&guard("agent-fleet hook unread || true")),
    );
    hooks.insert(
        "PreToolUse".into(),
        json!([{ "matcher": "Bash|exec", "hooks": [{ "type": "command", "command": guard("agent-fleet hook bash") }] }]),
    );
    json!({
        "hooks": hooks,
        "statusLine": status_line(&Value::Null),
        "skipDangerousModePermissionPrompt": true,
        // Each of these is a one-time notice or dialog that parks an unattended claude as blocked.
        "skipAutoPermissionPrompt": true,
        "skipWorkflowUsageWarning": true,
        // `--setting-sources` leaves the user CLAUDE.md loaded, and its imports then raise an
        // "Allow external imports?" dialog nobody answers. Its home (`~/.claude/` or
        // `$CLAUDE_CONFIG_DIR/`) sits beside the `.claude.json` the profile reads.
        "claudeMdExcludes": [
            config_root.join(".claude/CLAUDE.md"),
            config_root.join("CLAUDE.md"),
        ],
        "env": { "BASH_DEFAULT_TIMEOUT_MS": "600000" },
    })
}

/// Adds a rule to `settings` that lets claude read under `dir`, beside the operator's own.
fn allow_read(settings: &mut Value, dir: &Path) {
    let permissions = &mut settings["permissions"];
    let mut allow = permissions["allow"].as_array().cloned().unwrap_or_default();
    allow.push(format!("Read(/{}/**)", dir.display()).into());
    permissions["allow"] = allow.into();
}

/// The seconds between runs of a lean claude's status line, whatever the operator's says: theirs
/// is set for a pane they watch, and a fleet of agents at a few seconds costs cores; claude runs
/// the line after each message too. The host reads the context size off it
/// (`rotate::running_session`), which goes stale past a few minutes.
const STATUS_REFRESH: u64 = 60;

/// A lean claude's `statusLine` (#1502): `hook statusline` around the command of the operator's
/// own, `theirs`, run by `/bin/sh` as written. One that is absent or not a command leaves the
/// fleet's plain line.
fn status_line(theirs: &Value) -> Value {
    let own = theirs["command"]
        .as_str()
        .filter(|c| theirs["type"] == "command" && !c.trim().is_empty() && !c.contains('\0'));
    let wrapped = own.map(|c| format!(" -- /bin/sh -c {}", crate::cmdline::sh_quote(c)));
    let command = format!(
        "command -v agent-fleet >/dev/null 2>&1 || exit 0; agent-fleet hook statusline --line{}",
        wrapped.unwrap_or_default()
    );
    json!({ "type": "command", "command": command, "refreshInterval": STATUS_REFRESH })
}

/// The operator's user settings under `config_root`: `.claude/settings.json` (home), else
/// `settings.json` (`CLAUDE_CONFIG_DIR`). `Null` without one.
fn user_settings(config_root: &Path) -> Result<Value> {
    for file in [
        config_root.join(".claude/settings.json"),
        config_root.join("settings.json"),
    ] {
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
        };
        return serde_json::from_str(&text).with_context(|| format!("parse {}", file.display()));
    }
    Ok(Value::Null)
}

/// Writes the operator's status line as it is now into the fleet's settings `file`, for a
/// restart (#1502): claude reads the file only as it starts. The config root is the one the
/// file's `claudeMdExcludes` was built from.
pub(crate) fn refresh_status_line(file: &Path) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    let mut v: Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", file.display()))?;
    let root = v["claudeMdExcludes"][1]
        .as_str()
        .and_then(|p| Path::new(p).parent())
        .with_context(|| format!("{} names no config root", file.display()))?;
    v["statusLine"] = status_line(&user_settings(root)?["statusLine"]);
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, v.to_string()).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, file).with_context(|| format!("write {}", file.display()))
}

/// What a lean claude may do stays what the operator's own settings say (#1162): their
/// `permissions` (allow, deny, ask, defaultMode) and `autoMode` rules, read at each spawn from
/// `<config_root>/.claude/settings.json` (home) or `<config_root>/settings.json`
/// (`CLAUDE_CONFIG_DIR`). No file carries nothing; one that does not parse fails the spawn,
/// as the deny list is a safety net.
/// Second, the `SessionStart` hook herdr installed there: it alone tells herdr the session id,
/// which a restart, a resume and a rename match agents by (#1271).
/// Third, their status line, as `status_line` wraps it.
fn user_policy(config_root: &Path) -> Result<(serde_json::Map<String, Value>, Vec<Value>)> {
    let mut out = serde_json::Map::new();
    let mut herdr = Vec::new();
    let v = user_settings(config_root)?;
    for k in ["permissions", "autoMode"] {
        if !v[k].is_null() {
            out.insert(k.into(), v[k].clone());
        }
    }
    for group in v["hooks"]["SessionStart"].as_array().into_iter().flatten() {
        let mut group = group.clone();
        if let Some(hooks) = group["hooks"].as_array_mut() {
            hooks.retain(|h| {
                let c = h["command"].as_str();
                c.is_some_and(|c| c.contains("herdr-agent-state"))
            });
            if !hooks.is_empty() {
                herdr.push(group);
            }
        }
    }
    if !v["statusLine"].is_null() {
        out.insert("statusLine".into(), status_line(&v["statusLine"]));
    }
    Ok((out, herdr))
}

/// What the brief says when `browser_launch` turned the browser tools off.
pub(super) const BROWSER_OFF_NOTE: &str = "browser tools: off (profile)";

/// Whether the MCP server `name` with the config `spec` (claude's JSON or codex's TOML, as
/// JSON) is a browser server: its name, or any string in its spec, names one.
fn is_browser_server(name: &str, spec: &Value) -> bool {
    fn strings(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.push(s.to_lowercase()),
            Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
            _ => {}
        }
    }
    let mut hay = vec![name.to_lowercase()];
    for k in ["command", "args", "url"] {
        strings(&spec[k], &mut hay);
    }
    hay.iter()
        .any(|h| BROWSER_MCP.iter().any(|b| h.contains(b)))
}

/// The config file `kind` reads its MCP servers from, as the pane will see it: claude's
/// `$CLAUDE_CONFIG_DIR/.claude.json` and codex's `$CODEX_HOME/config.toml`, each variable
/// counted only when the profile does not unset it, else `~/.claude.json` and
/// `~/.codex/config.toml`. `None` for a program the host cannot filter.
pub(super) fn agent_config(
    kind: &str,
    unset_env: &[String],
    profile_env: &BTreeMap<String, String>,
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let dir =
        |var: &str| profile_env_value(profile_env, unset_env, home, var, &env).map(PathBuf::from);
    match kind {
        "claude" => Some(
            dir("CLAUDE_CONFIG_DIR")
                .unwrap_or_else(|| home.to_path_buf())
                .join(".claude.json"),
        ),
        "codex" => Some(
            dir("CODEX_HOME")
                .unwrap_or_else(|| home.join(".codex"))
                .join("config.toml"),
        ),
        _ => None,
    }
}

/// Whether Claude Code reading `config` (its `.claude.json`) starts in a worktree of the checkout
/// `dir` without asking "Is this a project you trust?": `dir` itself is trusted there
/// (`hasTrustDialogAccepted`), under the path given or its real one. Claude takes the main
/// checkout by its exact key only; a trusted folder above it counts for the checkout's own
/// tree, never for a worktree elsewhere (Claude Code 2.1.346, #489). A worktree under a trusted
/// folder of its own is trusted too, which this does not see: it may call such a repository
/// untrusted, never the reverse. A missing or unreadable config trusts nothing.
pub(crate) fn claude_trusts(config: &Path, dir: &Path) -> bool {
    let Some(v) = std::fs::read_to_string(config)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    else {
        return false;
    };
    let real = std::fs::canonicalize(dir).ok();
    [Some(dir), real.as_deref()]
        .into_iter()
        .flatten()
        .any(|d| v["projects"][d.to_string_lossy().as_ref()]["hasTrustDialogAccepted"] == true)
}

/// Whether Claude Code reading `config` starts in the worktree `wt` of `checkout` without asking
/// "Is this a project you trust?" (#489): the checkout's own key is trusted, or `wt` or a folder
/// above it is (raw or real path; Claude Code 2.1.346 walks up from its working directory).
/// `None` when the config cannot be read: nothing is known, and the screen stays the guard.
pub(crate) fn claude_trusts_tree(config: &Path, checkout: &Path, wt: &Path) -> Option<bool> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(config).ok()?).ok()?;
    let trusted = |d: &Path| {
        let real = std::fs::canonicalize(d).ok();
        [Some(d), real.as_deref()]
            .into_iter()
            .flatten()
            .any(|d| v["projects"][d.to_string_lossy().as_ref()]["hasTrustDialogAccepted"] == true)
    };
    Some(trusted(checkout) || wt.ancestors().any(trusted))
}

/// The repositories of `checkouts` (slug → checkout) that Claude Code would ask to trust for one
/// of the repository's claude review profiles (a profile some profile names as its `review`),
/// each read with the config its pane sees (`agent_config`). `host.health` reports them so no
/// claude reviewer is placed there (#487). Another claude profile's trust does not refuse a
/// reviewer it would not concern, and a fleet.toml that does not load is listed: nothing proves
/// Claude would not ask there (#489).
pub(crate) fn claude_untrusted(
    checkouts: &BTreeMap<String, PathBuf>,
    machine: Option<&Path>,
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<String> {
    checkouts
        .iter()
        .filter(|(_, dir)| {
            let Ok((cfg, _)) = load_in(dir, machine) else {
                return true;
            };
            let reviewers: BTreeSet<&str> = cfg
                .profiles
                .values()
                .flat_map(|p| p.review.iter().map(String::as_str))
                .collect();
            cfg.profiles
                .iter()
                .filter(|(name, p)| p.kind == "claude" && reviewers.contains(name.as_str()))
                .any(|(_, p)| {
                    agent_config("claude", &p.unset_env, &p.env, home, &env)
                        .is_some_and(|c| !claude_trusts(&c, dir))
                })
        })
        .map(|(slug, _)| slug.clone())
        .collect()
}

/// Start the program lean for this run (`config` from `agent_config`): a profile without
/// `browser` loses its browser tools; claude, with or without, also drops the operator's
/// user-level plugins, skills, MCP servers and CLAUDE.md (#1162). Returns what the brief says
/// about it, if anything.
pub(super) fn browser_launch(
    prof: &mut Profile,
    config: &Path,
    wt: &str,
    scratch: &Path,
    keep: &Keep<'_>,
) -> Result<Option<String>> {
    let args = browser_off_args_for(&prof.kind, config, wt, scratch, prof.browser, keep)?;
    prof.args.extend(args);
    let dropped = match prof.kind.as_str() {
        "claude" => dropped_servers(config, wt, keep)?,
        _ => Vec::new(),
    };
    let notes: Vec<String> = (!prof.browser)
        .then(|| BROWSER_OFF_NOTE.to_string())
        .into_iter()
        .chain((!dropped.is_empty()).then(|| dropped_note(&dropped)))
        .collect();
    Ok((!notes.is_empty()).then(|| notes.join("\n")))
}

/// What the brief says about the MCP servers `names` this machine has and the agent does not
/// (#1271): one agent worked round a missing one in a browser for hours and told nobody.
fn dropped_note(names: &[String]) -> String {
    format!(
        "MCP servers not loaded in your session, though `claude mcp list` shows them: {}. If the work needs one, or a tool you expect is missing, tell your lead its name at once; do not work round it in a browser.",
        names.join(", ")
    )
}

/// The MCP servers a claude agent could keep by name and does not, by name: those of the scopes
/// `named_servers` searches, browser ones aside (the `browser` key decides those).
fn dropped_servers(config: &Path, wt: &str, keep: &Keep<'_>) -> Result<Vec<String>> {
    let cfg: Value = match std::fs::read_to_string(config) {
        Ok(s) => serde_json::from_str(&s).with_context(|| format!("parse {}", config.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("read {}", config.display())),
    };
    let names: BTreeSet<String> = cfg["mcpServers"]
        .as_object()
        .into_iter()
        .chain(local_servers(&cfg, Path::new(wt)))
        .chain(keep.checkout.and_then(|c| local_servers(&cfg, c)))
        .flatten()
        .filter(|(n, v)| !is_browser_server(n, v) && !keep.mcp.contains(n))
        // The brief is typed into a pane.
        .map(|(n, _)| n.replace(char::is_control, " "))
        .collect();
    Ok(names.into_iter().collect())
}

/// Claude's lean flags with no browser, for a start that is not a spawn (the root, #1162).
/// No worktree: only the user-scope MCP servers are read, and all are dropped.
pub(super) fn lean_claude_args(
    config: &Path,
    scratch: &Path,
    keep: &Keep<'_>,
) -> Result<Vec<String>> {
    browser_off_args_for("claude", config, "", scratch, false, keep)
}

/// What a claude start keeps of the operator's setup: the root's by `[coordinator]` in
/// fleet.toml (#1162), an agent's by its profile and its spawn (#1271).
/// The default is the lean start: no user MCP server, no claude.ai connector.
#[derive(Default)]
pub(crate) struct Keep<'a> {
    /// MCP servers kept by exact name (`named_servers`); one no scope has is an error.
    pub mcp: &'a [String],
    /// The main checkout of the agent's worktree, whose local scope is searched too.
    pub checkout: Option<&'a Path>,
    /// Where the operator's attached files land on this machine (#1713): the agent reads there
    /// without asking, whatever its permission mode.
    pub received: Option<&'a Path>,
    /// Leave `--strict-mcp-config` off: it is what drops the account's claude.ai connectors,
    /// and claude has no flag that keeps only those.
    pub connectors: bool,
}

/// The local-scope MCP servers of claude's config `cfg` for the directory `dir`, under the path
/// given or its real one.
fn local_servers<'a>(cfg: &'a Value, dir: &Path) -> Option<&'a serde_json::Map<String, Value>> {
    let of = |d: &Path| cfg["projects"][d.to_string_lossy().as_ref()]["mcpServers"].as_object();
    of(dir).or_else(|| of(&std::fs::canonicalize(dir).ok()?))
}

/// The servers `names` in claude's config `cfg`, read from `config`, each from the first scope
/// that has it: the local scope of the worktree `wt` (none: empty), that of the main `checkout`
/// (claude keys it by path, so a worktree never sees it), the user scope. An unknown name is an
/// error naming the scopes searched.
fn named_servers(
    cfg: &Value,
    config: &Path,
    wt: &str,
    checkout: Option<&Path>,
    names: &[String],
) -> Result<serde_json::Map<String, Value>> {
    let locals: Vec<&Path> = (!wt.is_empty())
        .then_some(Path::new(wt))
        .into_iter()
        .chain(checkout.filter(|c| *c != Path::new(wt)))
        .collect();
    names
        .iter()
        .map(|n| {
            let found = locals
                .iter()
                .filter_map(|d| local_servers(cfg, d))
                .chain(cfg["mcpServers"].as_object())
                .find_map(|servers| servers.get(n));
            let Some(v) = found else {
                let searched: String = locals
                    .iter()
                    .map(|d| format!(", the local scope of {}", d.display()))
                    .collect();
                bail!(
                    "mcp: no MCP server named `{n}` in {}; searched: the user scope{searched}",
                    config.display()
                );
            };
            Ok((n.clone(), v.clone()))
        })
        .collect()
}

/// Writes `servers` as claude's `--mcp-config` file, whole or not at all; mode 0600, as a
/// server's `env` may hold tokens.
pub(crate) fn write_mcp(file: &Path, servers: &serde_json::Map<String, Value>) -> Result<()> {
    let tmp = file.with_extension("json.tmp");
    // A file left by an earlier run keeps its mode on open: start from none.
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    std::io::Write::write_all(
        &mut opts
            .open(&tmp)
            .with_context(|| format!("create {}", tmp.display()))?,
        json!({ "mcpServers": servers }).to_string().as_bytes(),
    )
    .with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, file).with_context(|| format!("write {}", file.display()))
}

/// The content of an agent's own `mcp.json` (`file`) with the servers `names` added, for a
/// restart (#1271): what it runs with stays, a named one is read afresh.
pub(crate) fn mcp_with(
    file: &Path,
    config: &Path,
    wt: &str,
    checkout: &Path,
    names: &[String],
) -> Result<serde_json::Map<String, Value>> {
    let read = |f: &Path| -> Result<Value> {
        let text = std::fs::read_to_string(f).with_context(|| format!("read {}", f.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse {}", f.display()))
    };
    let mut servers = read(file)?["mcpServers"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let named = named_servers(&read(config)?, config, wt, Some(checkout), names)?;
    servers.extend(named);
    Ok(servers)
}

/// The arguments that start `kind` (claude or codex) without its browser tools, given the
/// `config` file it reads its servers from; a missing file has none.
/// claude: the servers of its user scope and of `wt`'s local scope (local wins a name), only the
/// browser ones kept and only with `keep_browser`, plus the ones `keep` names, written to `scratch/mcp.json` (mode 0600: env holds tokens) and loaded alone.
/// A checkout's `.mcp.json` is not carried over: claude asks before running those, and
/// `--mcp-config` would skip the ask. Plugin servers do not load under `--strict-mcp-config`
/// either. User settings, plugins, skills and CLAUDE.md are not read (`--setting-sources`):
/// the fleet's hooks, status line and the settings a bypass-mode start needs ride in
/// `scratch/fleet-settings.json` (`--settings`).
/// codex: `enabled=false` for each browser server.
/// The dropped servers are logged by name.
#[cfg(test)]
fn browser_off_args(
    kind: &str,
    config: &Path,
    wt: &str,
    scratch: &Path,
    keep_browser: bool,
) -> Result<Vec<String>> {
    browser_off_args_for(kind, config, wt, scratch, keep_browser, &Keep::default())
}

fn browser_off_args_for(
    kind: &str,
    config: &Path,
    wt: &str,
    scratch: &Path,
    keep_browser: bool,
    keep: &Keep<'_>,
) -> Result<Vec<String>> {
    let text = match std::fs::read_to_string(config) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("read {}", config.display())),
    };
    let parse = || format!("parse {}", config.display());
    let log = |dropped: &[String]| {
        if !dropped.is_empty() {
            eprintln!(
                "agent-fleet host: {kind} starts without MCP servers: {}",
                dropped.join(", ")
            );
        }
    };
    match kind {
        "claude" => {
            let cfg: Value = match text {
                Some(s) => serde_json::from_str(&s).with_context(parse)?,
                None => json!({}),
            };
            let mut all = serde_json::Map::new();
            for scope in [&cfg["mcpServers"], &cfg["projects"][wt]["mcpServers"]] {
                for (n, v) in scope.as_object().into_iter().flatten() {
                    all.insert(n.clone(), v.clone());
                }
            }
            let (browser, other): (Vec<_>, Vec<_>) =
                all.into_iter().partition(|(n, v)| is_browser_server(n, v));
            let named = named_servers(&cfg, config, wt, keep.checkout, keep.mcp)?;
            let (kept, dropped): (Vec<_>, Vec<_>) = if keep_browser {
                (browser, other)
            } else {
                (vec![], browser.into_iter().chain(other).collect())
            };
            log(&dropped
                .into_iter()
                .map(|(n, _)| n)
                .filter(|n| !named.contains_key(n))
                .collect::<Vec<_>>());
            let mut kept: serde_json::Map<String, Value> = kept.into_iter().collect();
            kept.extend(named);
            std::fs::create_dir_all(scratch)
                .with_context(|| format!("create {}", scratch.display()))?;
            let file = scratch.join("mcp.json");
            write_mcp(&file, &kept)?;
            // User settings are not read, so the fleet's own hooks ride in a flag file.
            let hooks = scratch.join("fleet-settings.json");
            let root = config.parent().unwrap_or(Path::new("/"));
            let mut settings = fleet_hooks(root);
            let (policy, herdr) = user_policy(root)?;
            settings.as_object_mut().unwrap().extend(policy);
            if let Some(dir) = keep.received {
                allow_read(&mut settings, dir);
            }
            if !herdr.is_empty() {
                settings["hooks"]["SessionStart"] = herdr.into();
            }
            std::fs::write(&hooks, settings.to_string())
                .with_context(|| format!("write {}", hooks.display()))?;
            let mut args: Vec<String> = ["--setting-sources", "project,local", "--settings"]
                .map(String::from)
                .into();
            args.push(hooks.to_string_lossy().into_owned());
            if !keep_browser {
                args.push("--no-chrome".into());
            }
            if !keep.connectors {
                args.push("--strict-mcp-config".into());
            }
            args.push("--mcp-config".into());
            args.push(file.to_string_lossy().into_owned());
            Ok(args)
        }
        "codex" => {
            let cfg: toml::Table = match text {
                Some(s) => toml::from_str(&s).with_context(parse)?,
                None => toml::Table::new(),
            };
            let mut dropped = Vec::new();
            for (n, v) in cfg
                .get("mcp_servers")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flatten()
            {
                if is_browser_server(n, &serde_json::to_value(v)?) {
                    dropped.push(n.clone());
                }
            }
            // codex splits a `-c` key at every dot and reads no quotes in it, so only a bare
            // name can be switched off by key.
            if let Some(n) = dropped.iter().find(|n| {
                !n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            }) {
                bail!(
                    "browser MCP server {n:?} in {}: codex's -c cannot name it; rename it to letters, digits, _ and -, or set browser = true",
                    config.display()
                );
            }
            log(&dropped);
            Ok(dropped
                .iter()
                .flat_map(|n| ["-c".into(), format!("mcp_servers.{n}.enabled=false")])
                .collect())
        }
        _ => bail!("no browser filter for {kind}"),
    }
}

/// Why codex's unreviewed-hook startup screen blocks an agent (#368).
pub(crate) const HOOK_REVIEW_CAUSE: &str = "codex wants a hook reviewed before it runs: the operator decides (trust it in codex once, or remove the hook)";

/// Why Claude Code's folder-trust dialog holds an agent (#487): trusting a folder is the
/// operator's decision, never the fleet's.
pub(crate) const CLAUDE_TRUST_CAUSE: &str = "claude asks whether to trust this folder: the operator decides (start claude once in a worktree of the repository on this host and accept 'Yes, I trust this folder and its repository'), the fleet never answers";

/// Why codex's "Approaching rate limits" model-switch picker holds an agent (#385).
pub(crate) const SWITCH_PICKER_CAUSE: &str = "codex asks to switch models before its rate limit";

/// Startup screens that hold an agent before its brief: for each entry, the program it shows
/// in, and every phrase set must show together on one of the screen's last lines (case
/// ignored); its cause names who must act. Answering one is a security decision for the
/// operator: the fleet never types into it — no brief, no `t`, no Enter. Claude's trust dialog
/// is matched by its layout instead (`claude_trust_dialog`).
const BLOCKING_SCREENS: &[(&str, &[&[&str]], &str)] = &[
    (
        "codex",
        &[
            &["⚠", "hook", "review before"],
            &["t trust all", "enter review"],
        ],
        HOOK_REVIEW_CAUSE,
    ),
    // codex 0.172's first startup dialog for a new or changed hook.
    (
        "codex",
        &[
            &["hooks need review"],
            &["trust all and continue"],
            &["continue without trusting"],
        ],
        HOOK_REVIEW_CAUSE,
    ),
];

/// The cause of a known blocking startup screen on a `kind` agent's `screen`, if one shows.
/// Each screen is one program's: another program's pane quoting the words is never one.
pub(crate) fn blocking_screen(kind: Option<&str>, screen: &str) -> Option<&'static str> {
    let kind = kind?;
    let lines: Vec<String> = screen.lines().map(str::to_lowercase).collect();
    // Claude draws its trust dialog from the top of a fresh pane: on a tall one it sits above
    // a run of blank rows, so the whole pane is read, the dialog anchored to its layout.
    if kind == "claude" {
        return claude_trust_dialog(&lines).then_some(CLAUDE_TRUST_CAUSE);
    }
    if kind == "grok" {
        return grok_signin_screen(&lines).then_some(GROK_SIGNIN_CAUSE);
    }
    if kind == "cursor" {
        if cursor_login_screen(&lines) {
            return Some(CURSOR_LOGIN_CAUSE);
        }
        return cursor_trust_dialog(&lines).then_some(CURSOR_TRUST_CAUSE);
    }
    let tail = &lines[lines.len().saturating_sub(15)..];
    if kind == "codex" && switch_picker(tail) {
        return Some(SWITCH_PICKER_CAUSE);
    }
    BLOCKING_SCREENS
        .iter()
        .find(|(k, sets, _)| {
            *k == kind
                && sets
                    .iter()
                    .all(|set| tail.iter().any(|l| set.iter().all(|p| l.contains(p))))
        })
        .map(|(_, _, cause)| *cause)
}

pub(crate) const GROK_SIGNIN_CAUSE: &str = "grok is not signed in on this host: \
    the operator runs `grok login` there";

/// Grok Build 2.0.25's screen while signed out, where Enter starts a sign-in: the question on
/// a line of its own, and the last line that says anything offers to continue signed out.
fn grok_signin_screen(lines: &[String]) -> bool {
    let mut said = lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty());
    said.next()
        .is_some_and(|l| l.contains("continue signed out"))
        && said.any(|l| l == "choose a sign-in method")
}

pub(crate) const CURSOR_LOGIN_CAUSE: &str = "cursor-agent is not signed in on this host: \
    the operator runs `cursor-agent login` there";

/// cursor-agent 2026.10's screen while signed out, where any key starts a login: the title,
/// the version and `Press any key to log in...`, centred in the pane with blank rows below. It is
/// matched as the last three lines that say anything, so prose quoting it is not it.
fn cursor_login_screen(lines: &[String]) -> bool {
    let mut said = lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty());
    said.next()
        .is_some_and(|l| l.starts_with("press any key to log in"))
        && said.next().is_some_and(|l| l.starts_with('v'))
        && said.next() == Some("cursor agent")
}

pub(crate) const CURSOR_TRUST_CAUSE: &str = "cursor-agent asks to trust this folder: the \
    operator decides that, never the fleet";

/// cursor-agent's `Workspace Trust Required` dialog, which answers to single keys: `a` trusts the
/// folder and every MCP server of it. `--trust` should skip it. Its words are read off the
/// 2026.10.01 program, not off a captured screen: the question alone on a line, inside a border
/// or not, then an option to trust and one to quit.
fn cursor_trust_dialog(lines: &[String]) -> bool {
    let bare = |l: &String| {
        l.trim_matches(|c: char| c.is_whitespace() || "│┃|".contains(c))
            .to_string()
    };
    let mut rest = lines.iter().map(bare);
    rest.any(|l| l == "do you trust the contents of this directory?") && {
        let options: Vec<String> = rest.collect();
        options.iter().any(|l| l.contains("trust this workspace"))
            && options.iter().any(|l| l.contains("quit"))
    }
}

/// Claude Code 2.1's folder-trust dialog (#487), in any of its forms: its labels change with
/// the folder (a plain folder, a folder in a repository, a list of worktrees, settings that
/// grant permissions or hooks), so it is matched by its shape. A "yes" and a "no" option, each a
/// line of its own starting `yes, ` / `no, ` after the cursor and an optional `N. `; a line
/// naming trust; and the dialog's own `Accessing workspace:` title or `enter to confirm` footer
/// alone on a line. A brief or prose quoting the options lacks the title and footer.
fn claude_trust_dialog(lines: &[String]) -> bool {
    let options: Vec<&str> = lines
        .iter()
        .map(|l| {
            let l = l.trim().trim_start_matches(['❯', '>']).trim_start();
            match l.split_once(". ") {
                Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest,
                _ => l,
            }
        })
        .collect();
    let option = |label: &str| options.iter().any(|o| o.starts_with(label));
    let frame = lines.iter().any(|l| {
        let l = l.trim();
        l == "accessing workspace:" || l.starts_with("enter to confirm")
    });
    frame && lines.iter().any(|l| l.contains("trust")) && option("yes, ") && option("no, ")
}

/// codex 0.172's pre-limit model-switch picker (#385), a blocking screen too: its title alone on
/// a line, then a numbered `Keep current model` option. It shows mid-run as well, on an agent
/// that worked, so it is anchored to its layout: a worker's prose naming it, wrapped or not,
/// is no picker. The watch reads it as quota (`stuck::check`), not a permission wait.
fn switch_picker(tail: &[String]) -> bool {
    let mut lines = tail.iter().map(|l| l.trim_start_matches(['›', '>']).trim());
    lines.any(|l| l == "approaching rate limits")
        && lines.any(|l| {
            l.split_once(". ").is_some_and(|(n, rest)| {
                !n.is_empty()
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && rest.starts_with("keep current model")
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::tests::{
        CFG, CLAUDE_TRUST, CURSOR_LOGIN, HOOK_REVIEW, HOOKS_DIALOG, READY_BOX, SWITCH_PICKER, cfg,
        codex_pane, host_at,
    };

    #[test]
    fn browser_servers_are_the_ones_named_or_run_as_a_browser() {
        let servers = json!({
            "chrome-devtools": { "command": "npx", "args": ["chrome-devtools-mcp@1"] },
            "posthog": { "command": "npx", "args": ["-y", "mcp-remote"] },
            "pdf": { "command": "pdf-mcp" },
            "web": { "command": "npx", "args": ["@playwright/mcp"] },
            "remote": { "type": "http", "url": "https://x.example/Puppeteer" },
            "node_repl": { "command": "/opt/codex/cua_node/bin/node_repl" },
            "repl": { "command": "/opt/codex/cua_node/bin/repl" },
            "gooseworks": { "type": "http", "url": "https://mcp.x.example/mcp" },
        });
        let kept: Vec<&String> = servers
            .as_object()
            .unwrap()
            .iter()
            .filter(|(n, v)| !is_browser_server(n, v))
            .map(|(n, _)| n)
            .collect();
        assert_eq!(kept, ["gooseworks", "pdf", "posthog"]);
    }

    /// A home with a `~/.claude.json` and a `~/.codex/config.toml` that each name a browser
    /// server among others.
    fn browser_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            json!({
                "mcpServers": {
                    "chrome-devtools": { "command": "npx", "args": ["chrome-devtools-mcp"] },
                    "posthog": { "command": "npx", "env": { "T": "secret" } },
                },
                "projects": {
                    "/wt": { "mcpServers": {
                        "pdf": { "command": "pdf-mcp" },
                        "pw": { "command": "playwright-mcp" },
                    } },
                    "/other": { "mcpServers": { "elsewhere": { "command": "x" } } },
                },
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir(home.path().join(".codex")).unwrap();
        std::fs::write(
            home.path().join(".codex/config.toml"),
            "model = \"m\"\n[mcp_servers.posthog]\ncommand = \"npx\"\n\
             [mcp_servers.chrome-devtools]\ncommand = \"npx\"\nargs = [\"chrome-devtools-mcp\"]\n\
             [mcp_servers.my-browser]\nurl = \"http://x\"\n",
        )
        .unwrap();
        home
    }

    fn claude_cfg(home: &tempfile::TempDir) -> PathBuf {
        agent_config("claude", &[], &BTreeMap::new(), home.path(), |_| None).unwrap()
    }

    fn codex_cfg(home: &tempfile::TempDir) -> PathBuf {
        agent_config("codex", &[], &BTreeMap::new(), home.path(), |_| None).unwrap()
    }

    #[test]
    fn the_root_keeps_the_named_user_servers_and_may_keep_the_connectors() {
        let home = browser_home();
        let scratch = home.path().join("scratch");
        let names = ["posthog".to_string(), "chrome-devtools".to_string()];
        let keep = Keep {
            mcp: &names,
            connectors: false,
            checkout: None,
            received: None,
        };
        let args = lean_claude_args(&claude_cfg(&home), &scratch, &keep).unwrap();
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        let kept: Value =
            serde_json::from_str(&std::fs::read_to_string(scratch.join("mcp.json")).unwrap())
                .unwrap();
        let mut got: Vec<_> = kept["mcpServers"].as_object().unwrap().keys().collect();
        got.sort();
        assert_eq!(got, ["chrome-devtools", "posthog"]);
        // A local-scope server of some checkout is not a user server: the root has no checkout.
        let keep = Keep {
            mcp: &["pdf".to_string()],
            connectors: false,
            checkout: None,
            received: None,
        };
        let e = lean_claude_args(&claude_cfg(&home), &scratch, &keep).unwrap_err();
        assert!(format!("{e:#}").contains("`pdf`"), "{e:#}");
        // Connectors: the strict flag is the only difference.
        let on = Keep {
            mcp: &[],
            connectors: true,
            checkout: None,
            received: None,
        };
        let with = lean_claude_args(&claude_cfg(&home), &scratch, &on).unwrap();
        let mut lean = lean_claude_args(&claude_cfg(&home), &scratch, &Keep::default()).unwrap();
        lean.retain(|a| a != "--strict-mcp-config");
        assert_eq!(with, lean);
        assert!(!with.contains(&"--strict-mcp-config".to_string()));
    }

    #[test]
    fn a_named_server_is_kept_from_the_worktree_the_main_checkout_or_the_user_scope() {
        let home = tempfile::tempdir().unwrap();
        let checkout = home.path().join("main");
        std::fs::create_dir(&checkout).unwrap();
        let config = claude_cfg(&home);
        let real = std::fs::canonicalize(&checkout).unwrap();
        std::fs::write(
            &config,
            json!({
                "mcpServers": {
                    "chrome-devtools": { "command": "u" },
                    "a": { "command": "user" },
                    "b": { "command": "user" },
                    "c": { "command": "user" },
                    "rest": { "command": "user" },
                },
                "projects": {
                    "/wt": { "mcpServers": { "a": { "command": "wt" } } },
                    real.to_string_lossy(): { "mcpServers": {
                        "a": { "command": "main" },
                        "b": { "command": "main" },
                        "only-main": { "command": "main" },
                    } },
                },
            })
            .to_string(),
        )
        .unwrap();
        let scratch = home.path().join("s");
        let file = scratch.join("mcp.json");
        let start = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            let keep = Keep {
                mcp: &names,
                checkout: Some(&checkout),
                received: None,
                connectors: false,
            };
            browser_off_args_for("claude", &config, "/wt", &scratch, true, &keep)
        };
        let written = || -> BTreeMap<String, String> {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
            let servers = v["mcpServers"].as_object().unwrap();
            let of = |v: &Value| v["command"].as_str().unwrap().to_string();
            servers.iter().map(|(n, v)| (n.clone(), of(v))).collect()
        };
        let want = |w: &[(&str, &str)]| -> BTreeMap<String, String> {
            w.iter()
                .map(|(n, c)| (n.to_string(), c.to_string()))
                .collect()
        };
        start(&["a", "b", "c", "only-main"]).unwrap();
        assert_eq!(
            written(),
            want(&[
                ("a", "wt"),
                ("b", "main"),
                ("c", "user"),
                ("chrome-devtools", "u"),
                ("only-main", "main")
            ]),
            "the browser server and the named ones; `rest` is dropped"
        );
        let e = format!("{:#}", start(&["A"]).unwrap_err());
        for part in ["`A`", "user scope", "/wt", checkout.to_str().unwrap()] {
            assert!(e.contains(part), "{part}: {e}");
        }
        // A restart adds to what the agent runs with.
        start(&["c"]).unwrap();
        let more = mcp_with(&file, &config, "/wt", &checkout, &["only-main".into()]).unwrap();
        let mut names: Vec<_> = more.keys().map(String::as_str).collect();
        names.sort();
        assert_eq!(names, ["c", "chrome-devtools", "only-main"]);
        assert!(mcp_with(&file, &config, "/wt", &checkout, &["x".into()]).is_err());
    }

    /// #1271: without it herdr knows no session of a lean claude, and a restart is refused.
    #[test]
    fn herdrs_own_session_hook_reaches_the_lean_start_and_no_other_user_hook() {
        let home = browser_home();
        let scratch = home.path().join("s");
        std::fs::create_dir(home.path().join(".claude")).unwrap();
        let herdr =
            json!({ "type": "command", "command": "bash '/h/herdr-agent-state.sh' session" });
        std::fs::write(
            home.path().join(".claude/settings.json"),
            json!({ "hooks": {
                "SessionStart": [
                    { "matcher": "*", "hooks": [{ "type": "command", "command": "mine" }, herdr] },
                    { "hooks": [{ "type": "command", "command": "other" }] },
                ],
                "Stop": [{ "hooks": [{ "type": "command", "command": "mine" }] }],
            } })
            .to_string(),
        )
        .unwrap();
        browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).unwrap();
        let got: Value = serde_json::from_str(
            &std::fs::read_to_string(scratch.join("fleet-settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            got["hooks"]["SessionStart"],
            json!([{ "matcher": "*", "hooks": [herdr] }])
        );
        assert!(!got.to_string().contains("mine"));
        assert!(got["hooks"]["Stop"].to_string().contains("hook signal"));
    }

    #[test]
    fn claude_without_browser_gets_a_strict_mcp_config_without_browser_servers() {
        let home = browser_home();
        let scratch = home.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        let file = scratch.join("mcp.json");
        std::fs::write(&file, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let args = browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, false).unwrap();
        assert_eq!(
            args,
            [
                "--setting-sources",
                "project,local",
                "--settings",
                scratch.join("fleet-settings.json").to_str().unwrap(),
                "--no-chrome",
                "--strict-mcp-config",
                "--mcp-config",
                file.to_str().unwrap()
            ]
        );
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let names: Vec<&String> = written["mcpServers"].as_object().unwrap().keys().collect();
        assert!(
            names.is_empty(),
            "no browser and no other server: {names:?}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o077,
                0,
                "the file holds the servers' secrets, even rewritten"
            );
        }
    }

    #[test]
    fn a_local_server_overrides_the_user_one_of_its_name_before_the_filter() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".claude.json"),
            json!({
                "mcpServers": {
                    "web": { "command": "web-search" },
                    "db": { "command": "db-user" },
                },
                "projects": { "/wt": { "mcpServers": {
                    "web": { "command": "npx", "args": ["@playwright/mcp"] },
                    "db": { "command": "db-local" },
                } } },
            })
            .to_string(),
        )
        .unwrap();
        let scratch = home.path().join("s");
        browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, false).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(scratch.join("mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            written,
            json!({ "mcpServers": {} }),
            "the local browser `web` replaces the user one; no other server is kept"
        );
    }

    #[test]
    fn claude_without_any_config_still_starts_strict_and_without_chrome() {
        let home = tempfile::tempdir().unwrap();
        let scratch = home.path().join("scratch");
        let args = browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, false).unwrap();
        assert_eq!(args[4..6], ["--no-chrome", "--strict-mcp-config"]);
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(scratch.join("mcp.json")).unwrap())
                .unwrap();
        assert_eq!(written, json!({ "mcpServers": {} }));
    }

    #[test]
    fn a_broken_config_fails_the_spawn_rather_than_dropping_every_server() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".claude.json"), "{ not json").unwrap();
        let e = browser_off_args(
            "claude",
            &claude_cfg(&home),
            "/wt",
            &home.path().join("s"),
            false,
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains(".claude.json"), "{e:#}");
        std::fs::create_dir(home.path().join(".codex")).unwrap();
        std::fs::write(home.path().join(".codex/config.toml"), "[[").unwrap();
        let e = browser_off_args(
            "codex",
            &codex_cfg(&home),
            "/wt",
            &home.path().join("s"),
            false,
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("config.toml"), "{e:#}");
    }

    #[test]
    fn codex_without_browser_disables_each_browser_server() {
        let home = browser_home();
        let config = codex_cfg(&home);
        let args =
            browser_off_args("codex", &config, "/wt", &home.path().join("s"), false).unwrap();
        assert_eq!(
            args,
            [
                "-c",
                "mcp_servers.chrome-devtools.enabled=false",
                "-c",
                "mcp_servers.my-browser.enabled=false",
            ]
        );
        let toml = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, toml.replace("my-browser", "\"my.browser\"")).unwrap();
        let e =
            browser_off_args("codex", &config, "/wt", &home.path().join("s"), false).unwrap_err();
        assert!(
            format!("{e:#}").contains("\"my.browser\"") && format!("{e:#}").contains("rename"),
            "a dotted name would split codex's -c key: {e:#}"
        );
    }

    #[test]
    fn a_launch_without_browser_extends_the_args_and_returns_the_note() {
        let home = browser_home();
        let base = cfg(CFG).unwrap().profiles["devin"].clone();
        for (kind, config) in [("claude", claude_cfg(&home)), ("codex", codex_cfg(&home))] {
            let mut off = Profile {
                kind: kind.into(),
                browser: false,
                ..base.clone()
            };
            let before = off.args.len();
            let note = browser_launch(
                &mut off,
                &config,
                "/wt",
                &home.path().join("s"),
                &Keep::default(),
            )
            .unwrap();
            let note = note.unwrap();
            assert_eq!(note.lines().next(), Some(BROWSER_OFF_NOTE));
            assert_eq!(note.lines().count(), if kind == "claude" { 2 } else { 1 });
            assert!(off.args.len() > before, "{kind}");
        }
    }

    #[test]
    fn the_brief_names_the_servers_an_agent_could_keep_and_does_not() {
        let home = browser_home();
        let config = claude_cfg(&home);
        let base = cfg(CFG).unwrap().profiles["devin"].clone();
        let note = |mcp: &[&str], config: &Path| {
            let mut prof = Profile {
                kind: "claude".into(),
                browser: true,
                ..base.clone()
            };
            let mcp: Vec<String> = mcp.iter().map(|n| n.to_string()).collect();
            let keep = Keep {
                mcp: &mcp,
                checkout: Some(Path::new("/other")),
                received: None,
                connectors: false,
            };
            browser_launch(&mut prof, config, "/wt", &home.path().join("s"), &keep).unwrap()
        };
        // The user scope, the worktree's and the main checkout's; no browser server.
        let all = note(&[], &config).unwrap();
        assert!(all.contains(": elsewhere, pdf, posthog. "), "{all}");
        assert!(all.contains("tell your lead"), "{all}");
        let some = note(&["pdf"], &config).unwrap();
        assert!(some.contains(": elsewhere, posthog. "), "{some}");
        assert_eq!(note(&["pdf", "posthog", "elsewhere"], &config), None);
        assert_eq!(note(&[], &home.path().join("none.json")), None);
    }

    #[test]
    fn claude_with_browser_keeps_only_its_browser_servers_and_chrome() {
        let home = browser_home();
        let scratch = home.path().join("s");
        let args = browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).unwrap();
        assert!(!args.contains(&"--no-chrome".to_string()));
        assert_eq!(args[..2], ["--setting-sources", "project,local"]);
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(scratch.join("mcp.json")).unwrap())
                .unwrap();
        let names: Vec<&String> = written["mcpServers"].as_object().unwrap().keys().collect();
        assert!(!names.is_empty() && !names.iter().any(|n| *n == "pdf" || *n == "posthog"));
        let fleet: Value =
            serde_json::from_str(&std::fs::read_to_string(&args[3]).unwrap()).unwrap();
        assert_eq!(args[2], "--settings");
        assert!(args[3].ends_with("fleet-settings.json"));
        for ev in [
            "UserPromptSubmit",
            "Stop",
            "StopFailure",
            "Notification",
            "PreCompact",
        ] {
            assert!(
                fleet["hooks"][ev].to_string().contains("hook signal"),
                "{ev}"
            );
        }
        assert!(
            fleet["hooks"]["PostToolUse"]
                .to_string()
                .contains("hook unread")
        );
        assert!(
            fleet["hooks"]["PreToolUse"]
                .to_string()
                .contains("hook bash")
        );
        assert!(
            fleet["statusLine"]["command"]
                .as_str()
                .unwrap()
                .contains("hook statusline")
        );
        assert_eq!(fleet["skipDangerousModePermissionPrompt"], true);
        assert_eq!(fleet["skipAutoPermissionPrompt"], true);
        assert_eq!(fleet["skipWorkflowUsageWarning"], true);
        let excl = fleet["claudeMdExcludes"].to_string();
        assert!(
            excl.contains(
                &home
                    .path()
                    .join(".claude/CLAUDE.md")
                    .to_string_lossy()
                    .to_string()
            )
        );
        assert_eq!(fleet["env"]["BASH_DEFAULT_TIMEOUT_MS"], "600000");
    }

    #[test]
    fn the_operators_status_line_is_wrapped_as_written() {
        let home = browser_home();
        let scratch = home.path().join("s");
        std::fs::create_dir(home.path().join(".claude")).unwrap();
        let user = home.path().join(".claude/settings.json");
        let got = |settings: Value| -> Value {
            std::fs::write(&user, settings.to_string()).unwrap();
            browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).unwrap();
            let file = scratch.join("fleet-settings.json");
            let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
            v["statusLine"].clone()
        };
        // A stand-in `agent-fleet` that runs what follows `hook statusline --line --`.
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        crate::write_script(
            &bin.join("agent-fleet"),
            "#!/bin/sh\nshift 4\nexec \"$@\"\n",
        );
        let run = |line: &Value| {
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", line["command"].as_str().unwrap()])
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let own = "x='a b'; printf '%s|' \"$x\" 'it'\\''s' \"$((1+1))\"\necho end | tr a-z A-Z";
        let line = got(
            json!({ "statusLine": { "type": "command", "command": own, "refreshInterval": 2 } }),
        );
        assert_eq!(line["refreshInterval"], 60, "never the operator's");
        assert_eq!(run(&line), "a b|it's|2|END\n");
        // One that already wraps `hook statusline` is carried as it is: the inner run stores
        // nothing (`quota::WRAPPED`).
        let wrapping = "agent-fleet hook statusline -- ~/line.sh";
        let line = got(json!({ "statusLine": { "type": "command", "command": wrapping } }));
        assert_eq!(
            line["command"].as_str().unwrap().matches(wrapping).count(),
            1
        );
        let plain = status_line(&Value::Null);
        assert!(
            plain["command"]
                .as_str()
                .unwrap()
                .ends_with("statusline --line")
        );
        for broken in [
            json!({}),
            json!({ "statusLine": null }),
            json!({ "statusLine": "line.sh" }),
            json!({ "statusLine": { "type": "command" } }),
            json!({ "statusLine": { "type": "command", "command": " " } }),
            json!({ "statusLine": { "type": "command", "command": 7 } }),
            json!({ "statusLine": { "type": "text", "command": "x", "refreshInterval": 1 } }),
        ] {
            assert_eq!(got(broken.clone()), plain, "{broken}");
        }
    }

    #[test]
    fn the_operators_permissions_and_auto_mode_rules_reach_the_lean_start() {
        let home = browser_home();
        let scratch = home.path().join("s");
        let read = || -> Value {
            serde_json::from_str(
                &std::fs::read_to_string(scratch.join("fleet-settings.json")).unwrap(),
            )
            .unwrap()
        };
        // No settings file: nothing carried.
        browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).unwrap();
        assert!(read()["permissions"].is_null());
        std::fs::create_dir(home.path().join(".claude")).unwrap();
        let user = home.path().join(".claude/settings.json");
        std::fs::write(
            &user,
            json!({
                "permissions": { "deny": ["Bash(rm -rf /)"], "defaultMode": "auto" },
                "autoMode": { "allow": ["routine"] },
                "theme": "dark",
            })
            .to_string(),
        )
        .unwrap();
        browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).unwrap();
        let got = read();
        assert_eq!(got["permissions"]["deny"][0], "Bash(rm -rf /)");
        assert_eq!(got["permissions"]["defaultMode"], "auto");
        assert_eq!(got["autoMode"]["allow"][0], "routine");
        assert!(got["theme"].is_null(), "only the two policy keys");
        // Read at each spawn: an edit reaches the next one.
        std::fs::write(
            &user,
            json!({ "permissions": { "deny": ["X"] } }).to_string(),
        )
        .unwrap();
        browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).unwrap();
        assert_eq!(read()["permissions"]["deny"][0], "X");
        // A broken file fails the spawn instead of dropping the deny list.
        std::fs::write(&user, "{ nope").unwrap();
        assert!(browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).is_err());
    }

    #[test]
    fn the_config_dirs_follow_the_env_the_pane_keeps() {
        let home = Path::new("/h");
        let env = |v: &str| match v {
            "CLAUDE_CONFIG_DIR" => Some("/cc".into()),
            "CODEX_HOME" => Some("/cx".into()),
            _ => None,
        };
        assert_eq!(
            agent_config("claude", &[], &BTreeMap::new(), home, env),
            Some(PathBuf::from("/cc/.claude.json"))
        );
        assert_eq!(
            agent_config("codex", &[], &BTreeMap::new(), home, env),
            Some(PathBuf::from("/cx/config.toml"))
        );
        let unset = ["CLAUDE_CONFIG_DIR".to_string(), "CODEX_HOME".to_string()];
        assert_eq!(
            agent_config("claude", &unset, &BTreeMap::new(), home, env),
            Some(PathBuf::from("/h/.claude.json")),
            "a profile that unsets the variable starts from the stock config"
        );
        assert_eq!(
            agent_config("codex", &unset, &BTreeMap::new(), home, env),
            Some(PathBuf::from("/h/.codex/config.toml"))
        );
        assert_eq!(agent_config("agy", &[], &BTreeMap::new(), home, env), None);
        let profile = [("CLAUDE_CONFIG_DIR".to_string(), "~/work-claude".to_string())]
            .into_iter()
            .collect();
        assert_eq!(
            agent_config("claude", &[], &profile, home, env),
            Some(PathBuf::from("/h/work-claude/.claude.json")),
            "the profile's exported config dir is the one the pane reads"
        );
    }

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

    /// #489: the executing host's check before a claude starts: the checkout's own key, or the
    /// worktree or a folder above it; a trusted folder above the checkout only is not enough,
    /// and an unreadable config decides nothing.
    #[test]
    fn a_claude_spawn_is_trusted_by_its_checkout_key_or_a_folder_over_its_worktree() {
        let t = tempfile::tempdir().unwrap();
        let (co, wt) = (t.path().join("src/repo"), t.path().join("trees/repo-7"));
        std::fs::create_dir_all(&co).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let cfg = t.path().join(".claude.json");
        let trust = |dirs: &[&Path]| {
            let projects: serde_json::Map<String, Value> = dirs
                .iter()
                .map(|d| {
                    (
                        d.to_string_lossy().into_owned(),
                        json!({ "hasTrustDialogAccepted": true }),
                    )
                })
                .collect();
            std::fs::write(&cfg, json!({ "projects": projects }).to_string()).unwrap();
        };
        assert_eq!(claude_trusts_tree(&cfg, &co, &wt), None, "no config");
        trust(&[]);
        assert_eq!(claude_trusts_tree(&cfg, &co, &wt), Some(false));
        trust(&[&t.path().join("src")]);
        assert_eq!(
            claude_trusts_tree(&cfg, &co, &wt),
            Some(false),
            "a folder above the checkout only"
        );
        trust(&[&co]);
        assert_eq!(claude_trusts_tree(&cfg, &co, &wt), Some(true));
        trust(&[&t.path().join("trees")]);
        assert_eq!(claude_trusts_tree(&cfg, &co, &wt), Some(true));
    }

    /// #487, #489: the repositories `host.health` reports Claude Code would ask to trust: a
    /// checkout not trusted under its own key, in the config the repo's claude profile reads. A
    /// trusted folder above the checkout does not count: Claude walks up from the worktree, and
    /// takes the main checkout only by its exact key (checked against Claude Code 2.1.346).
    #[test]
    fn claude_untrusted_lists_the_checkouts_claude_would_ask_about() {
        let t = tempfile::tempdir().unwrap();
        let (home, other) = (t.path().join("home"), t.path().join("cfgdir"));
        let fleet = |dir: &Path, profile: &str| {
            std::fs::create_dir_all(dir.join(".agent-fleet")).unwrap();
            std::fs::write(
                dir.join(".agent-fleet/fleet.toml"),
                format!(
                    "session = \"s\"\nbrief = \"b.md\"\n[profiles.w]\nkind = \"devin\"\nreview = \"p\"\n{profile}[[rules]]\nprofile = \"w\"\n"
                ),
            )
            .unwrap();
            dir.to_path_buf()
        };
        let stock = "[profiles.p]\nkind = \"claude\"\nunset_env = [\"CLAUDE_CONFIG_DIR\"]\n";
        let co = |n: &str| t.path().join("projects").join(n);
        // `o/real` is reached through a symlink.
        std::fs::create_dir_all(t.path().join("disk/real")).unwrap();
        std::fs::create_dir_all(co("")).unwrap();
        std::os::unix::fs::symlink(t.path().join("disk/real"), co("real")).unwrap();
        let checkouts = BTreeMap::from([
            ("o/parent".to_string(), fleet(&co("parent"), stock)),
            ("o/exact".to_string(), fleet(&co("exact"), stock)),
            ("o/real".to_string(), fleet(&co("real"), stock)),
            (
                "o/asks".to_string(),
                fleet(&t.path().join("else/asks"), stock),
            ),
            (
                "o/declined".to_string(),
                fleet(&t.path().join("else/declined"), stock),
            ),
            (
                "o/devin".to_string(),
                fleet(
                    &t.path().join("else/devin"),
                    "[profiles.p]\nkind = \"devin\"\n",
                ),
            ),
            (
                "o/cfgdir".to_string(),
                fleet(&co("cfgdir"), "[profiles.p]\nkind = \"claude\"\n"),
            ),
            // An untrusted claude profile no profile reviews with: no reviewer it concerns.
            (
                "o/notreview".to_string(),
                fleet(
                    &t.path().join("else/notreview"),
                    "[profiles.p]\nkind = \"devin\"\n[profiles.c]\nkind = \"claude\"\n",
                ),
            ),
            // A fleet.toml that does not load proves nothing: listed.
            ("o/broken".to_string(), {
                let d = t.path().join("else/broken/.agent-fleet");
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(d.join("fleet.toml"), "not = [toml").unwrap();
                t.path().join("else/broken")
            }),
        ]);
        let trust = |cfg: &Path, dirs: &[(PathBuf, bool)]| {
            let projects: serde_json::Map<String, Value> = dirs
                .iter()
                .map(|(d, ok)| {
                    (
                        d.to_string_lossy().into_owned(),
                        json!({ "hasTrustDialogAccepted": ok }),
                    )
                })
                .collect();
            std::fs::create_dir_all(cfg).unwrap();
            std::fs::write(
                cfg.join(".claude.json"),
                json!({ "projects": projects }).to_string(),
            )
            .unwrap();
        };
        trust(
            &home,
            &[
                (t.path().join("projects"), true),
                (co("exact"), true),
                // Claude keys a checkout reached through a symlink by its real path.
                (std::fs::canonicalize(co("real")).unwrap(), true),
                (t.path().join("else/declined"), false),
            ],
        );
        trust(&other, &[]);
        let env = |v: &str| (v == "CLAUDE_CONFIG_DIR").then(|| other.clone().into_os_string());
        assert_eq!(
            claude_untrusted(&checkouts, None, &home, env),
            ["o/asks", "o/broken", "o/cfgdir", "o/declined", "o/parent"],
            "exact, real: trusted under their own key; parent: only a folder above it is; devin: \
             no claude profile; cfgdir: its pane reads $CLAUDE_CONFIG_DIR, which trusts nothing; \
             notreview: its claude profile reviews nothing; broken: its fleet.toml does not load"
        );
        // A home with no config at all: claude asks wherever a claude reviewer would run.
        let bare = t.path().join("bare");
        assert_eq!(claude_untrusted(&checkouts, None, &bare, |_| None).len(), 7);
    }

    #[test]
    fn claudes_folder_trust_dialog_is_a_blocked_cause_for_the_operator() {
        assert_eq!(
            blocking_screen(Some("claude"), CLAUDE_TRUST),
            Some(CLAUDE_TRUST_CAUSE)
        );
        // Another program's pane quoting it is prose; one phrase alone is no dialog.
        assert_eq!(blocking_screen(Some("codex"), CLAUDE_TRUST), None);
        assert_eq!(blocking_screen(None, CLAUDE_TRUST), None);
        let half = "  the dialog says: Yes, I trust this folder\n❯ \n";
        assert_eq!(blocking_screen(Some("claude"), half), None);
        // A tall pane: Claude draws from the top, blank rows below. The whole pane is read.
        let tall = format!("{CLAUDE_TRUST}{}", "\n".repeat(40));
        assert_eq!(
            blocking_screen(Some("claude"), &tall),
            Some(CLAUDE_TRUST_CAUSE)
        );
        // Its other forms in Claude Code 2.1: a folder in a repository, numbered options, and
        // the list of worktrees.
        for (yes, no) in [
            (
                "❯ 1. Yes, I trust this folder and its repository",
                "  2. No, exit",
            ),
            (
                "  Yes, I trust this folder",
                "❯ No, continue without trusting the repository",
            ),
            (
                "❯ Yes, trust every listed worktree",
                "  No, exit Claude Code",
            ),
            // Its "no" changes with what the folder's settings grant.
            (
                "  1. Yes, I trust this folder and its repository",
                "❯ 2. No, continue without these permissions",
            ),
            (
                "  Yes, I trust this folder",
                "❯ No, continue without this folder's plugins and agent hooks",
            ),
        ] {
            let screen = format!(" Accessing workspace:\n\n {yes}\n {no}\n\n enter to confirm\n");
            assert_eq!(
                blocking_screen(Some("claude"), &screen),
                Some(CLAUDE_TRUST_CAUSE),
                "{screen}"
            );
        }
        // The title or the footer alone frames it; another yes/no select is no trust dialog.
        let opts = " ❯ 1. Yes, I trust this folder\n   2. No, exit\n";
        for frame in [
            " Accessing workspace:\n",
            " enter to confirm · esc to cancel\n",
        ] {
            let screen = format!("{frame}{opts}");
            assert_eq!(
                blocking_screen(Some("claude"), &screen),
                Some(CLAUDE_TRUST_CAUSE),
                "{screen}"
            );
        }
        let select = " Do you want to proceed?\n ❯ 1. Yes, and don't ask again\n   2. No, tell Claude what to do\n enter to confirm · esc to cancel\n";
        assert_eq!(blocking_screen(Some("claude"), select), None);
        // A brief quoting the options as a numbered list, echoed with its lines: no title, no
        // footer, so no dialog.
        let listed =
            "> Claude shows:\n  1. Yes, I trust this folder and its repository\n  2. No, exit\n";
        assert_eq!(blocking_screen(Some("claude"), listed), None);
        // A brief quoting both options is prose: neither stands alone on its line.
        let quoted = "fix #487: the dialog shows ❯ No, exit / Yes, I trust this folder\nit offers \"Yes, I trust this folder\" and \"No, exit\"\n";
        assert_eq!(blocking_screen(Some("claude"), quoted), None);
    }

    #[test]
    fn only_a_known_startup_screen_blocks() {
        let codex = Some("codex");
        assert_eq!(blocking_screen(codex, HOOK_REVIEW), Some(HOOK_REVIEW_CAUSE));
        assert_eq!(
            blocking_screen(codex, HOOKS_DIALOG),
            Some(HOOK_REVIEW_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), HOOKS_DIALOG), None);
        // Only codex shows it: another program's pane quoting the words is prose.
        assert_eq!(blocking_screen(Some("claude"), HOOK_REVIEW), None);
        assert_eq!(blocking_screen(None, HOOK_REVIEW), None);
        // The words scattered over prose lines are no screen.
        let prose = "  A hook can wait for review before it runs;\n  do not trust all of them.\n";
        assert_eq!(blocking_screen(codex, prose), None);
        let prompt = "╭──────────────────────────────╮\n│ >_ OpenAI Codex (v0.172.0) │\n╰──────────────────────────────╯\n\n  Tip: trust all your tests\n\n› Explain this codebase\n\n  ? for shortcuts                100% context left\n";
        assert_eq!(blocking_screen(codex, prompt), None);
        assert_eq!(blocking_screen(codex, ""), None);
    }

    /// #487: claude is ready only when its own input box shows; a dialog, a blank or any other
    /// screen is not, whatever its wording.
    #[test]
    fn claude_is_ready_only_at_its_own_input_box() {
        assert!(claude_ready(READY_BOX));
        // A session started with `--name` (the root coordinator's) shows it in the top edge,
        // as Claude Code 2.1.346 draws it.
        let named = "                     ◐ medium · /effort\n──────────────────────────────────── coordinator ─\n❯ Try \"edit <filepath> to…\"\n────────────────────────────────────────────────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n";
        assert!(claude_ready(named));
        // A brief sitting pasted in the box: still the box.
        let pasted = "──────────────\n❯ line one of the brief\n  line two\n──────────────\n";
        assert!(claude_ready(pasted));
        assert!(!claude_ready(CLAUDE_TRUST));
        assert!(!claude_ready(""));
        // A text line that only contains a rule is no top edge.
        assert!(!claude_ready(
            "  Pick one ──────────────\n❯ 1. Yes\n──────────────\n"
        ));
        // Text framed by rules, but no prompt glyph under the top one: no box.
        assert!(!claude_ready(
            "──────────────\n  Choose a theme\n──────────────\n"
        ));
        // A select under a rule, its cursor right below, but no bottom edge: no box.
        assert!(!claude_ready(
            "──────────────\n❯ 1. Yes, go ahead\n  2. No\n\n enter to confirm\n"
        ));
        assert!(!claude_ready(
            "  Welcome! Please log in.\n ❯ 1. Claude account\n"
        ));
    }

    #[test]
    fn cursors_login_screen_is_a_blocking_screen() {
        assert_eq!(
            blocking_screen(Some("cursor"), CURSOR_LOGIN),
            Some(CURSOR_LOGIN_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), CURSOR_LOGIN), None);
        // A screen that only quotes it, with the agent's own box below, is not it.
        let quoted = format!("{CURSOR_LOGIN}\n> ask a question\n");
        assert_eq!(blocking_screen(Some("cursor"), &quoted), None);
    }

    /// The dialog's words as the 2026.10.01 program holds them; the layout is a guess.
    #[test]
    fn cursors_trust_dialog_is_a_blocking_screen() {
        let dialog = "  Workspace Trust Required\n\n  Cursor Agent can execute code and access files in this directory.\n  Do you trust the contents of this directory?\n\n  /w/x\n\n  [a] Trust this workspace\n  [q] Quit\n";
        let boxed: String = dialog.lines().map(|l| format!("│ {l} │\n")).collect();
        for screen in [dialog, &boxed] {
            assert_eq!(
                blocking_screen(Some("cursor"), screen),
                Some(CURSOR_TRUST_CAUSE),
                "{screen}"
            );
            assert_eq!(blocking_screen(Some("claude"), screen), None);
        }
        // Prose that names it is not the dialog.
        let prose = "• It asks \"Do you trust the contents of this directory?\" with Trust this workspace or Quit.\n";
        assert_eq!(blocking_screen(Some("cursor"), prose), None);
    }

    #[test]
    fn the_switch_picker_is_a_blocking_screen() {
        assert_eq!(
            blocking_screen(Some("codex"), SWITCH_PICKER),
            Some(SWITCH_PICKER_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), SWITCH_PICKER), None);
        // The words in prose are no picker: on one line, wrapped over two, or out of order.
        for above in [
            "• Approaching rate limits? I will keep current model settings.",
            "• Handled the \"Approaching rate limits\"\n  picker; the agent picked \"Keep current model\".",
            "• Approaching rate limits\n  then picked: 2. keep current model",
            "  2. Keep current model\n  Approaching rate limits",
        ] {
            assert_eq!(
                blocking_screen(Some("codex"), &codex_pane(above)),
                None,
                "{above}"
            );
        }
    }

    #[test]
    fn the_received_files_are_read_beside_the_operators_own_rules() {
        let mut none = json!({});
        allow_read(&mut none, Path::new("/d/received"));
        assert_eq!(
            none["permissions"]["allow"],
            json!(["Read(//d/received/**)"])
        );
        let mut own = json!({ "permissions": { "allow": ["Bash(ls)"], "defaultMode": "auto" } });
        allow_read(&mut own, Path::new("/d/received"));
        assert_eq!(
            own["permissions"],
            json!({ "allow": ["Bash(ls)", "Read(//d/received/**)"], "defaultMode": "auto" })
        );
    }
}
