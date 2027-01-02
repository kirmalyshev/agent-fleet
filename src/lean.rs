//! The lean start of an agent program: the settings, hooks, MCP servers and flags the fleet starts
//! it with in place of the operator's own, and which folders claude trusts.

pub(crate) mod guard;
pub(crate) mod reminder;

use crate::program::claude_renderer;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::cmdline::sh_quote;
use crate::fleet_config::{FleetConfig, Profile, load_in, profile_env_value};
use crate::program::start::{Setup, claude_setup, setup_of};

/// The lean-start flags for the root coordinator's claude (#1162), through the same
/// `browser_off_args` every spawned claude uses: the fleet's hooks and status line in
/// `<scratch>/fleet-settings.json`, no user plugins, skills, MCP servers, CLAUDE.md or browser server.
pub(crate) fn root_args(scratch: &std::path::Path, keep: &Keep<'_>) -> anyhow::Result<Vec<String>> {
    lean_claude_args(&root_config()?, scratch, keep)
}

/// Whether the root coordinator's claude would ask "Is this a project you trust?" in `dir`
/// (#1828). `false` when its config cannot be read: nothing is known then.
pub(crate) fn root_would_ask_trust(dir: &Path) -> bool {
    root_config().is_ok_and(|config| claude_trusts_tree(&config, dir, dir) == Some(false))
}

fn root_home() -> Result<PathBuf> {
    // A test never reads the operator's own configs.
    if cfg!(test) {
        crate::tmpdir::base()
    } else {
        crate::tmpdir::home()
    }
    .ok_or_else(|| anyhow::anyhow!("lean start: no home directory"))
}

/// `root_would_ask_trust`, and also where claude has not written its config yet: a claude
/// that never ran here asks.
pub(crate) fn root_has_not_trusted(dir: &Path) -> bool {
    root_config().is_ok_and(|c| !c.exists()) || root_would_ask_trust(dir)
}

/// Whether the root coordinator's claude still has the questions of its first start open (the
/// text style, the notices): a pane it is started in would ask them (#2227). `false` when its
/// config cannot be read: nothing is known then.
pub(crate) fn root_first_start_open() -> bool {
    root_config().is_ok_and(|config| first_start_open(&config))
}

fn first_start_open(config: &Path) -> bool {
    let text = match std::fs::read_to_string(config) {
        Ok(text) => text,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let read = serde_json::from_str::<Value>(&text);
    read.is_ok_and(|v| v["hasCompletedOnboarding"] != true)
}

/// The config file the root coordinator's claude reads, started from here.
fn root_config() -> Result<PathBuf> {
    let home = root_home()?;
    agent_config("claude", &[], &Default::default(), &home, |v| {
        std::env::var_os(v).filter(|_| !cfg!(test))
    })
    .ok_or_else(|| anyhow::anyhow!("lean start: no claude config"))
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
/// The hooks every claude of the fleet runs, calling the program as `program` (a shell word):
/// an agent's, and the coordinator's also in its chat (`crate::chat_folder`).
pub(crate) fn hooks(program: &str) -> serde_json::Map<String, Value> {
    let cmd = |c: String| json!([{ "hooks": [{ "type": "command", "command": c }] }]);
    let guard = |c: &str| format!("command -v {program} >/dev/null 2>&1 || exit 0; {program} {c}");
    let mut hooks = serde_json::Map::new();
    for ev in [
        "UserPromptSubmit",
        "Stop",
        "StopFailure",
        "Notification",
        "PreCompact",
    ] {
        hooks.insert(ev.into(), cmd(format!("{program} hook signal || true")));
    }
    // It says which tool is asked for and answers nothing, so the prompt does not wait for it.
    hooks.insert(
        "PermissionRequest".into(),
        json!([{ "hooks": [{ "type": "command", "async": true,
            "command": format!("{program} hook signal || true") }] }]),
    );
    // A tool call that failed runs only the second (2.1.358).
    for ev in ["PostToolUse", "PostToolUseFailure"] {
        hooks.insert(ev.into(), cmd(guard("hook unread || true")));
    }
    hooks.insert(
        "PreToolUse".into(),
        json!([{ "matcher": "Bash|exec", "hooks": [{ "type": "command", "command": guard("hook bash") }] }]),
    );
    hooks
}

/// [`hooks`] for a claude the fleet marks and widens to no questions (#2894): its guard also
/// sees `Monitor`, and every failure of the command is a refusal, a missing program too.
/// Nothing writes it yet: the widening does (P5).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn wide_hooks(program: &str) -> serde_json::Map<String, Value> {
    let mut hooks = hooks(program);
    hooks.insert(
        "PreToolUse".into(),
        json!([{ "matcher": "Bash|exec|Monitor", "hooks": [{ "type": "command",
            "command": format!("{program} hook bash || exit 2") }] }]),
    );
    hooks
}

fn fleet_hooks(config_root: &Path) -> Result<Value> {
    let mut hooks = hooks("agent-fleet");
    let guard = guard::entry(&guard::program()?);
    hooks.insert("PreToolUse".into(), json!([guard]));
    Ok(json!({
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
    }))
}

/// The folder of an agent's scratch that holds its brief.
pub(crate) const BRIEF_DIR: &str = "brief";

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
    let wrapped = own.map(|c| format!(" -- /bin/sh -c {}", sh_quote(c)));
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

/// Writes the guard's entry and the operator's status line as they are now into the fleet's
/// settings `file`, for a restart (#1502): claude reads the file only as it starts. The config
/// root is the one the file's `claudeMdExcludes` was built from. An error: the guard's entry was
/// not written. A status line that stays the old one is only said.
pub(crate) fn refresh_settings(file: &Path) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    let mut v: Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", file.display()))?;
    let program = guard::program()?;
    guard::renew(&mut v, &program);
    reminder::renew(&mut v, &program);
    let line = v["claudeMdExcludes"][1]
        .as_str()
        .and_then(|p| Path::new(p).parent())
        .with_context(|| format!("{} names no config root", file.display()))
        .and_then(user_settings)
        .map(|theirs| v["statusLine"] = status_line(&theirs["statusLine"]));
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, v.to_string()).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, file).with_context(|| format!("write {}", file.display()))?;
    if let Err(e) = line {
        eprintln!("agent-fleet host: {}: status line: {e:#}", file.display());
    }
    Ok(())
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
pub(crate) const BROWSER_OFF_NOTE: &str = "browser tools: off (profile)";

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

/// The command that has Claude Code ask about `checkout`, where `prof` is a claude profile whose
/// agent would be refused there (#3344): the spawn's own question, of that profile's own config,
/// and also where claude has not written that config yet.
pub(crate) fn trust_asked(prof: &Profile, checkout: &Path) -> Option<String> {
    if !claude_setup(&prof.kind) {
        return None;
    }
    // A test never reads the operator's own configs.
    let home = if cfg!(test) {
        crate::tmpdir::base()
    } else {
        crate::tmpdir::home()
    }?;
    let config = pane_config(prof, &home)?;
    let asks = !config.exists() || claude_trusts_tree(&config, checkout, checkout) == Some(false);
    asks.then(|| trust_command(checkout, &config, &home, &prof.unset_env))
}

/// The command to type where every claude profile of the fleet would ask about `checkout`; `None`
/// where one would not, or there is none.
pub(crate) fn every_claude_asks(cfg: &FleetConfig, checkout: &Path) -> Option<String> {
    let claude = cfg.profiles.values().filter(|p| claude_setup(&p.kind));
    let asked: Option<Vec<String>> = claude.map(|p| trust_asked(p, checkout)).collect();
    asked?.into_iter().next()
}

/// The sentence that says which trust is missing, for which folder, and the command.
pub(crate) fn trust_sentence(repo: &str, checkout: &Path, command: &str) -> String {
    format!(
        "Claude Code does not trust {} yet, so no Claude agent can start in {repo}. Only you can allow it: in a terminal, run `{command}`, accept its question about the folder, then /exit.",
        checkout.display()
    )
}

/// The config file `kind` reads its MCP servers from, as the pane will see it: claude's
/// `$CLAUDE_CONFIG_DIR/.claude.json` and codex's `$CODEX_HOME/config.toml`, each variable
/// counted only when the profile does not unset it, else `~/.claude.json` and
/// `~/.codex/config.toml`. `None` for a program the host cannot filter.
pub(crate) fn agent_config(
    kind: &str,
    unset_env: &[String],
    profile_env: &BTreeMap<String, String>,
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let dir =
        |var: &str| profile_env_value(profile_env, unset_env, home, var, &env).map(PathBuf::from);
    match setup_of(kind) {
        Setup::Claude => Some(
            dir("CLAUDE_CONFIG_DIR")
                .unwrap_or_else(|| home.to_path_buf())
                .join(".claude.json"),
        ),
        Setup::Codex => Some(
            dir("CODEX_HOME")
                .unwrap_or_else(|| home.join(".codex"))
                .join("config.toml"),
        ),
        Setup::Untouched => None,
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
/// "Is this a project you trust?" (#489). Claude keeps trust per repository (seen with 2.1.346
/// and 2.1.358, #2151): the checkout's own key counts, and `wt` or a folder above it, but no
/// folder above the root of `wt`'s repository. Above a plain folder, any trusted folder counts.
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
    let above = wt.ancestors().any(trusted);
    let Some(repo) = repo_root(checkout) else {
        return Some(trusted(checkout) || above);
    };
    // A tree not made yet has no root to walk up to.
    let root = wt.is_dir().then(|| repo_root(wt)).flatten();
    let inside = match root {
        Some(root) => wt
            .ancestors()
            .take_while(|d| d.starts_with(root))
            .any(trusted),
        None => trusted(wt),
    };
    // A linked worktree goes by its main checkout. Asked only where a folder above was enough
    // before, so that nothing untrusted until now becomes trusted here.
    let main = || main_of(root.unwrap_or(repo)).is_some_and(|m| trusted(&m));
    Some(trusted(checkout) || inside || above && main())
}

/// The nearest folder at or above `dir` that holds a `.git`.
fn repo_root(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|d| d.join(".git").exists())
}

/// The repository a linked worktree at `root` belongs to: the main checkout, or the bare
/// repository itself. `None` for any other root, a submodule's too.
fn main_of(root: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(root.join(".git")).ok()?;
    let gitdir = root.join(link.trim().strip_prefix("gitdir:")?.trim());
    let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common = std::fs::canonicalize(gitdir.join(common.trim())).ok()?;
    match common.file_name()? == ".git" {
        true => common.parent().map(Path::to_path_buf),
        false => Some(common),
    }
}

/// The command a person runs once to answer Claude's question about `dir`'s repository, so
/// that the answer lands in `config`, the `.claude.json` that was read: a config outside `home`
/// is named, and a profile that unsets `CLAUDE_CONFIG_DIR` does not take the shell's.
pub(crate) fn trust_command(
    dir: &Path,
    config: &Path,
    home: &Path,
    unset_env: &[String],
) -> String {
    let env = match config.parent() {
        Some(own) if own != home => {
            format!("CLAUDE_CONFIG_DIR={} ", sh_quote(&own.to_string_lossy()))
        }
        _ if unset_env.iter().any(|v| v == "CLAUDE_CONFIG_DIR") => {
            "env -u CLAUDE_CONFIG_DIR ".to_string()
        }
        _ => String::new(),
    };
    format!("cd {} && {env}claude", sh_quote(&dir.to_string_lossy()))
}

/// `trust_command` for the config a root's claude reads (`root_would_ask_trust`).
pub(crate) fn root_trust_command(dir: &Path) -> String {
    match (root_config(), root_home()) {
        (Ok(config), Ok(home)) => trust_command(dir, &config, &home, &[]),
        _ => format!("cd {} && claude", sh_quote(&dir.to_string_lossy())),
    }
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
                .filter(|(name, p)| claude_setup(&p.kind) && reviewers.contains(name.as_str()))
                .any(|(_, p)| {
                    agent_config(&p.kind, &p.unset_env, &p.env, home, &env)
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
pub(crate) fn browser_launch(
    prof: &mut Profile,
    config: &Path,
    wt: &str,
    scratch: &Path,
    keep: &Keep<'_>,
) -> Result<Option<String>> {
    let args = browser_off_args_for(&prof.kind, config, wt, scratch, prof.browser, keep)?;
    prof.args.extend(args);
    let dropped = if claude_setup(&prof.kind) {
        dropped_servers(config, wt, keep)?
    } else {
        Vec::new()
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
pub(crate) fn lean_claude_args(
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
    /// The folder the root coordinator starts in, whose settings claude reads (#3253).
    pub folder: Option<&'a Path>,
    /// What `claude --version` says for this start; `None` when it says nothing, and then no
    /// `tui` is written.
    pub version: Option<&'a str>,
    /// The profile's environment names a renderer, which claude takes over any setting.
    pub renderer_by_env: bool,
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
    match setup_of(kind) {
        Setup::Claude => {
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
            let mut settings = fleet_hooks(root)?;
            let (policy, herdr) = user_policy(root)?;
            settings.as_object_mut().unwrap().extend(policy);
            if let Some(dir) = keep.received {
                allow_read(&mut settings, dir);
            }
            // The brief's file, also for a restart and after a compaction (#3290).
            allow_read(&mut settings, &scratch.join(BRIEF_DIR));
            if !herdr.is_empty() {
                settings["hooks"]["SessionStart"] = herdr.into();
            }
            // Says nothing where the agent has no brief file, as the root's has none.
            let brief = reminder::brief_path(scratch);
            reminder::add(&mut settings, &guard::program()?, &brief);
            let folders = [
                (!wt.is_empty()).then(|| Path::new(wt)),
                keep.checkout,
                keep.folder,
            ];
            let folders = folders.into_iter().flatten();
            let theirs = user_settings(root)?;
            if let Some(tui) = claude_renderer(&theirs, keep.version, keep.renderer_by_env, folders)
            {
                settings["tui"] = tui.into();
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
        Setup::Codex => {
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
        Setup::Untouched => bail!("no browser filter for {kind}"),
    }
}

/// The config file `prof`'s program reads in its pane; a test never sees the operator's env.
pub(crate) fn pane_config(prof: &Profile, home: &Path) -> Option<PathBuf> {
    agent_config(&prof.kind, &prof.unset_env, &prof.env, home, |v| {
        std::env::var_os(v).filter(|_| !cfg!(test))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::tests::{CFG, cfg};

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
            ..Keep::default()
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
            ..Keep::default()
        };
        let e = lean_claude_args(&claude_cfg(&home), &scratch, &keep).unwrap_err();
        assert!(format!("{e:#}").contains("`pdf`"), "{e:#}");
        // Connectors: the strict flag is the only difference.
        let on = Keep {
            mcp: &[],
            connectors: true,
            checkout: None,
            received: None,
            ..Keep::default()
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
                ..Keep::default()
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
        let theirs = std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap();
        browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).unwrap();
        let file = scratch.join("fleet-settings.json");
        let read =
            || -> Value { serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap() };
        let got = read();
        let start = got["hooks"]["SessionStart"].clone();
        assert_eq!(start.as_array().unwrap().len(), 2);
        assert_eq!(start[0], json!({ "matcher": "*", "hooks": [herdr] }));
        // The fleet's own, for the brief's file in this scratch.
        assert_eq!(start[1]["matcher"], "compact");
        let line = start[1]["hooks"][0]["command"].as_str().unwrap();
        let brief = reminder::brief_path(&scratch);
        assert!(
            line.contains(&format!("hook brief {}", brief.display())),
            "{line}"
        );
        // The person's own settings are only read.
        let after = std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap();
        assert_eq!(after, theirs);
        // A restart, or a return after a crash, reads the same file and names the same brief.
        refresh_settings(&file).unwrap();
        assert_eq!(read()["hooks"]["SessionStart"], start);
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
                ..Keep::default()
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
        for ev in ["PostToolUse", "PostToolUseFailure"] {
            assert!(
                fleet["hooks"][ev].to_string().contains("hook unread"),
                "{ev}"
            );
        }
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
        // No settings file: nothing carried, and only the brief's folder is allowed (#3290).
        browser_off_args("claude", &claude_cfg(&home), "/wt", &scratch, true).unwrap();
        let brief = format!("Read(/{}/**)", scratch.join(BRIEF_DIR).display());
        assert_eq!(read()["permissions"], json!({ "allow": [brief] }));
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

    /// #2151: the trust is written where the check read: a profile's own config is named.
    #[test]
    fn the_trust_command_reaches_the_config_that_was_read() {
        let (home, dir) = (Path::new("/h"), Path::new("/co"));
        let said = |unset: &[&str], env: &[(&str, &str)]| {
            let unset: Vec<String> = unset.iter().map(|v| v.to_string()).collect();
            let env = env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            // The operator's shell points elsewhere.
            let shell = |v: &str| (v == "CLAUDE_CONFIG_DIR").then(|| "/shell".into());
            let config = agent_config("claude", &unset, &env, home, shell).unwrap();
            trust_command(dir, &config, home, &unset)
        };
        assert_eq!(
            said(&[], &[("CLAUDE_CONFIG_DIR", "/own")]),
            "cd /co && CLAUDE_CONFIG_DIR=/own claude"
        );
        assert_eq!(
            said(&["CLAUDE_CONFIG_DIR"], &[]),
            "cd /co && env -u CLAUDE_CONFIG_DIR claude"
        );
        assert_eq!(said(&[], &[]), "cd /co && CLAUDE_CONFIG_DIR=/shell claude");
    }

    /// #2151: in a repository no folder above its root counts. The rows are what Claude Code
    /// 2.1.346 and 2.1.358 did in a clean container.
    #[test]
    fn a_folder_above_the_repository_does_not_make_it_trusted() {
        let t = tempfile::tempdir().unwrap();
        // A Mac's temporary folder is reached through a symlink; a linked worktree names real paths.
        let base = std::fs::canonicalize(t.path()).unwrap();
        let at = |p: &str| base.join(p);
        let dir = |p: &str| std::fs::create_dir_all(at(p)).unwrap();
        let file = |p: &str, text: &str| std::fs::write(at(p), text).unwrap();
        let link = |tree: &str, gitdir: &str, common: &str| {
            dir(tree);
            dir(gitdir);
            file(
                &format!("{tree}/.git"),
                &format!("gitdir: {}\n", at(gitdir).display()),
            );
            file(&format!("{gitdir}/commondir"), common);
        };
        dir("work/repo/.git");
        dir("work/repo/sub/deeper");
        dir("work/repo/nested/.git");
        dir("work/plain/sub");
        link("trees/a", "work/repo/.git/worktrees/a", "../..\n");
        link(
            "work/repo/inside",
            "work/repo/.git/worktrees/inside",
            "../..\n",
        );
        link("trees/bare", "work/bare.git/worktrees/bare", "../..\n");
        dir("work/repo/sm");
        dir("work/repo/.git/modules/sm");
        file("work/repo/sm/.git", "gitdir: ../.git/modules/sm\n");
        dir("trees/a/sub");
        let cfg = at(".claude.json");
        // (folder Claude starts in, checkout, trusted folders, starts without the question)
        let rows: &[(&str, &str, &[&str], bool)] = &[
            ("work/repo", "work/repo", &[], false),
            ("work/repo", "work/repo", &["work/repo"], true),
            ("work/repo", "work/repo", &["work"], false),
            ("work/repo", "work/repo", &["work/repo/sub"], false),
            ("work/repo/sub", "work/repo/sub", &["work/repo"], true),
            ("work/repo/sub", "work/repo/sub", &["work"], false),
            (
                "work/repo/sub/deeper",
                "work/repo/sub/deeper",
                &["work/repo/sub"],
                true,
            ),
            ("trees/a", "work/repo", &["work/repo"], true),
            ("trees/a", "work/repo", &["work"], false),
            ("trees/a", "work/repo", &["trees"], false),
            ("trees/a", "work/repo", &["trees/a"], true),
            ("trees/a/sub", "work/repo", &["trees/a"], true),
            ("trees/unmade", "work/repo", &["trees"], false),
            ("work/repo/inside", "work/repo", &["work/repo"], true),
            (
                "work/repo/nested",
                "work/repo/nested",
                &["work/repo"],
                false,
            ),
            ("work/repo/sm", "work/repo/sm", &["work/repo"], false),
            ("work/repo/sm", "work/repo/sm", &["work/repo/sm"], true),
            ("trees/bare", "trees/bare", &["work"], false),
            (
                "trees/bare",
                "trees/bare",
                &["work/bare.git", "trees"],
                true,
            ),
            ("work/plain/sub", "work/plain/sub", &["work"], true),
            // A linked worktree as the checkout, its main one and a folder above trusted: as before.
            ("trees/a", "trees/a", &["work/repo", "trees"], true),
        ];
        for (wt, co, trusted, starts) in rows {
            let projects: serde_json::Map<String, Value> = trusted
                .iter()
                .map(|d| {
                    (
                        at(d).to_string_lossy().into_owned(),
                        json!({ "hasTrustDialogAccepted": true }),
                    )
                })
                .collect();
            std::fs::write(&cfg, json!({ "projects": projects }).to_string()).unwrap();
            assert_eq!(
                claude_trusts_tree(&cfg, &at(co), &at(wt)),
                Some(*starts),
                "{wt} of {co}, trusted: {trusted:?}"
            );
        }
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

    /// #3253: what the fleet's settings say of the renderer for a person's own choice.
    fn tui_for(theirs: &str, folder: Option<&str>, keep: Keep<'_>) -> (Value, Value) {
        let home = browser_home();
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::write(home.path().join(".claude/settings.json"), theirs).unwrap();
        let wt = home.path().join("wt");
        std::fs::create_dir_all(wt.join(".claude")).unwrap();
        if let Some(text) = folder {
            std::fs::write(wt.join(".claude/settings.local.json"), text).unwrap();
        }
        let scratch = home.path().join("s");
        let keep = Keep {
            folder: Some(&wt),
            ..keep
        };
        lean_claude_args(&claude_cfg(&home), &scratch, &keep).unwrap();
        let text = std::fs::read_to_string(scratch.join("fleet-settings.json")).unwrap();
        let settings: Value = serde_json::from_str(&text).unwrap();
        (
            settings["tui"].clone(),
            settings["hooks"]["PreToolUse"].clone(),
        )
    }

    fn new_claude() -> Keep<'static> {
        Keep {
            version: Some("2.1.110 (Claude Code)"),
            ..Keep::default()
        }
    }

    #[test]
    fn a_claude_starts_classic_and_keeps_the_guards_hooks() {
        let (tui, hooks) = tui_for("{}", None, new_claude());
        assert_eq!(tui, "default");
        assert!(hooks.to_string().contains("hook bash"), "{hooks}");
    }

    #[test]
    fn the_persons_renderer_holds_and_only_the_fleets_two_words_are_written() {
        for (theirs, want) in [
            (r#"{"tui":"fullscreen"}"#, json!("fullscreen")),
            (r#"{"tui":"default"}"#, json!("default")),
            (r#"{"tui":"classic"}"#, Value::Null),
            (r#"{"tui":7}"#, Value::Null),
            (
                r#"{"env":{"CLAUDE_CODE_NO_FLICKER":"1"}}"#,
                json!("fullscreen"),
            ),
            (
                r#"{"env":{"CLAUDE_CODE_NO_FLICKER":"0"},"tui":"fullscreen"}"#,
                json!("default"),
            ),
            (
                r#"{"env":{"CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN":"true"},"tui":"fullscreen"}"#,
                json!("default"),
            ),
        ] {
            assert_eq!(tui_for(theirs, None, new_claude()).0, want, "{theirs}");
        }
    }

    #[test]
    fn a_renderer_named_by_the_folder_or_the_profile_gets_no_word_from_the_fleet() {
        let folder = Some(r#"{"tui":"fullscreen"}"#);
        assert_eq!(tui_for("{}", folder, new_claude()).0, Value::Null);
        let keep = Keep {
            renderer_by_env: true,
            ..new_claude()
        };
        assert_eq!(tui_for("{}", None, keep).0, Value::Null);
    }

    #[test]
    fn a_claude_that_does_not_know_tui_gets_none() {
        for version in [Some("2.1.109 (Claude Code)"), Some("?"), None] {
            let keep = Keep {
                version,
                ..Keep::default()
            };
            assert_eq!(tui_for("{}", None, keep).0, Value::Null, "{version:?}");
        }
    }
}
