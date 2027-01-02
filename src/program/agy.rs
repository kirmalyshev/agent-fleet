//! Google's Antigravity CLI. In code, not a file: it writes agy's settings to trust a tree and
//! the fleet's guard hook into it, and reads its box layout and JSON quota.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::account::{Account, Floor, Floors, Gate, Quota, QuotaProbe, Run, Sessions, ts, ts_str};
use super::screen::{ProgramScreen, StateReader, USUAL, plain};
use super::start::{At, BeforeBrief, Coordinator, Guard, SCRATCH, Setup, Start, TREE, WIDE};
use super::{Commands, Compaction, Offer, OneShot, Program, TokenLog};
use crate::event::{AgentQuota, AgentState, QuotaWindow, StuckCause};

pub(super) const AGY: Program = Program {
    kind: "agy",
    title: "Antigravity",
    process: "agy",
    offered: Offer::Rules,
    queues_input: false,
    takes_in: false,
    token_log: TokenLog::No,
    conversations: &[],
    compaction: Compaction::Before,
    cache_dir: None,
    ends_turn_with: Some(StuckCause::Quota),
    turn_prompt: None,
    stop_check: false,
    typed: None,
    newline: Some("\n"),
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Prompt(agy_screen),
        input_box,
        typed: Some(typed),
        box_closed: true,
        box_hints: true,
        lines: &USUAL,
    },
    start: Start {
        setup: Setup::Untouched,
        home: None,
        before_brief: BeforeBrief::Nothing,
        first_message: None,
        session_file: None,
        args: Some(args),
        proof: None,
        log_flag: Some("--log-file"),
        resume: None,
        resume_word: "--resume",
        says_late: false,
        command_env: None,
        coordinator: Coordinator::USUAL,
        guard: Guard::InTree,
        strongest: &[],
        t3code: None,
    },
    skills: None,
    account: Account {
        quota: Quota::Probe(QuotaProbe {
            run: Run {
                args: &[
                    "-p",
                    "/usage",
                    "--output-format",
                    "json",
                    "--log-file",
                    NULL_DEVICE,
                ],
                // It starts a CLI process; five minutes is fresh enough for the ten-minute spawn
                // gate without multiplying its process churn. Its own log goes to the null
                // device, so it does not write one `cli-*.log` per read.
                every: Duration::from_secs(5 * 60),
                limit: Duration::from_secs(20),
            },
            read: quota,
        }),
        // The figures are the issue's measured operating floor: two heavy agents can drain half a
        // 5-hour bucket in under an hour. The Claude and GPT buckets share the report but not the
        // model the agents run.
        gate: Gate::Floors(Floors {
            stale: chrono::Duration::minutes(10),
            // Plans differ: an account may report its week alone (#2874), or its 5 hours.
            group: "gemini ",
            windows: &[
                Floor {
                    window: "gemini 5h",
                    label: "Gemini 5-hour",
                    min_left: 50.0,
                    near_reset: Some(chrono::Duration::minutes(30)),
                },
                Floor {
                    window: "gemini week",
                    label: "Gemini weekly",
                    min_left: 15.0,
                    near_reset: None,
                },
            ],
        }),
        shared_rate_limit: false,
        account_per_home: false,
        endpoint: None,
        sessions: Sessions::Unknown,
    },
    version_of: None,
    model_words: None,
    asking: super::Asking {
        levels: &[
            &["--mode", "accept-edits"],
            &["--mode", "auto"],
            &["--dangerously-skip-permissions"],
        ],
        signalled: false,
        questions: &[],
    },
    detaching: None,
    commands: Commands {
        admin: &[],
        one_shot: OneShot::Option(&["-p", "--print", "--prompt"]),
        package: None,
    },
    sign_in: None,
};

/// What agy itself writes in its empty box, as version 1.6.6 shows it when started with
/// `--mode accept-edits` (#3055). Matched whole: with a word more it is typed text.
const HINT: &str = "Accept-edits mode: file edits auto-approved (shift+tab to cycle)";

fn is_rule(line: &str) -> bool {
    line.starts_with(&"─".repeat(10))
}

/// The row of agy's box in `lines`: the lowest `>` row with a rule right above and right below
/// it. A draft of more lines has none.
fn box_row(lines: &[&str]) -> Option<usize> {
    (1..lines.len().saturating_sub(1)).rev().find(|&i| {
        lines[i].trim_start().starts_with('>') && is_rule(lines[i - 1]) && is_rule(lines[i + 1])
    })
}

/// What was typed in the box at `row`, empty where only agy's own hint stands in it. `None`: it
/// looks empty with one more rule further down, so it may be a line of a longer draft.
fn box_text<'a>(lines: &[&'a str], row: usize) -> Option<&'a str> {
    let text = lines[row].trim().strip_prefix('>')?.trim();
    if !text.is_empty() && text != HINT {
        return Some(text);
    }
    let lowest = !lines[row + 2..].iter().any(|l| is_rule(l));
    lowest.then_some("")
}

/// Its box stays drawn while it works, so the `esc to cancel` footer refuses it. Only an empty
/// one is meant: a box with text in it takes no brief.
fn input_box(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    let empty = |row| box_text(&lines, row) == Some("");
    !screen.contains("esc to cancel") && box_row(&lines).is_some_and(empty)
}

/// What an agy screen says: its input box (`>` between two rules) with `esc to cancel` in the
/// footer under it is `Working`; an empty box is `Idle`; one of its permission questions is
/// `Blocked`. `None`: no box, or text typed in it.
pub(crate) fn agy_screen(screen: &str) -> Option<AgentState> {
    if asks_permission(screen) {
        return Some(AgentState::Blocked);
    }
    let lines: Vec<&str> = screen.lines().collect();
    let row = box_row(&lines)?;
    if lines[row + 2..].iter().any(|l| l.contains("esc to cancel")) {
        Some(AgentState::Working)
    } else if box_text(&lines, row) == Some("") {
        Some(AgentState::Idle)
    } else {
        None
    }
}

/// Its permission questions. herdr calls the pane `done` under some of them (#2891).
const QUESTIONS: [&str; 2] = ["Run this command?", "Allow access to this file?"];

/// Whether a permission question stands at the bottom of `screen`: the question, the cursor on
/// a numbered option below it, its footer, and no rule of the input box after it. The words in
/// ordinary output have the box below them.
fn asks_permission(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    let Some(at) = lines.iter().rposition(|l| QUESTIONS.contains(&l.trim())) else {
        return false;
    };
    let below = &lines[at + 1..];
    let cursor = |l: &&str| {
        l.strip_prefix("> ")
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    };
    below.iter().any(cursor)
        && below
            .iter()
            .any(|l| l.contains("esc to cancel") || l.contains("↑/↓ Navigate"))
        && !below.iter().any(|l| is_rule(l))
}

/// What agy's box holds typed, white space dropped.
fn typed(ansi: &str) -> Option<String> {
    let plain = plain(ansi);
    let lines: Vec<&str> = plain.lines().collect();
    let text = box_text(&lines, box_row(&lines)?)?;
    Some(text.split_whitespace().collect())
}

fn args(at: &At<'_>) -> Result<Vec<String>> {
    let home = at.home.context("agy trust: no home directory")?;
    let settings = home.join(".gemini/antigravity-cli/settings.json");
    trust(&settings, [at.tree, &at.real]).context("trusting the worktree for agy")?;
    // A test's spawn asks its own stand-in, never the machine's program.
    let path = if cfg!(test) {
        crate::tmpdir::base().map(|b| b.join("bin").into_os_string())
    } else {
        std::env::var_os("PATH")
    };
    let config = home.join(".gemini/config/config.json");
    let wide = AGY.asking.widest(at.args).then_some(Wide {
        scratch: at.scratch,
    });
    guard(Path::new(at.tree), &config, &path.unwrap_or_default(), wide)
        .context("the fleet's guard for agy")?;
    Ok(Vec::new())
}

/// The fleet's own plugin in a workspace, which agy loads hooks from. Only this folder is kept
/// out of git, so no name a person uses is hidden.
const PLUGIN: &str = "agent-fleet";
const PLUGIN_DIR: &str = ".agents/plugins/agent-fleet";
const MANIFEST: &str = "plugin.json";
const HOOKS: &str = "hooks.json";
const HOOK_NAME: &str = "agent-fleet-guard";
/// The oldest agy seen to load the plugin's hook and to refuse by it. One that reads no plugins
/// would run with no guard, and nothing would say so.
const SEEN: &str = "1.6.5";
/// What the hook's command line answers itself when the guard did not run or did not end well:
/// agy lets a call pass when its hook fails.
const NOT_RUN: &str =
    r#"{"decision":"deny","reason":"agent-fleet guard: the guard did not run, so nothing passes"}"#;

/// An agy that asks nothing: its hook judges as for a widened claude (`kill::wide`).
#[derive(Clone, Copy)]
struct Wide<'a> {
    /// The agent's own scratch folder.
    scratch: Option<&'a Path>,
}

fn hook_body(program: &Path, tree: &Path, wide: Option<Wide<'_>>) -> String {
    let program = crate::cmdline::sh_quote(&program.to_string_lossy());
    let deny = crate::cmdline::sh_quote(NOT_RUN);
    // In the hook's own line, not in the pane: agy may run its hooks from a server it shares
    // with other agents, and nothing else the pane starts has the mark.
    let mut marks = String::new();
    if let Some(wide) = wide {
        let quoted = |p: &Path| crate::cmdline::sh_quote(&p.to_string_lossy());
        marks = format!("{WIDE}=1 {TREE}={} ", quoted(tree));
        if let Some(scratch) = wide.scratch {
            marks.push_str(&format!("{SCRATCH}={} ", quoted(scratch)));
        }
    }
    let command = format!("{marks}{program} hook bash --agy || printf '%s\\n' {deny}");
    // Every tool: the one that sends keys to a running command is not `run_command`.
    let body = json!({HOOK_NAME: {"PreToolUse": [{"matcher": "*", "hooks": [
        {"type": "command", "command": command, "timeout": 30}]}]}});
    format!("{body:#}\n")
}

/// Refuses an `agy` on `path` that is older than [`SEEN`], or that does not tell its version.
fn new_enough(path: &std::ffi::OsStr) -> Result<()> {
    let Some(program) = std::env::split_paths(path)
        .map(|d| d.join(AGY.process))
        .find(|p| p.is_file())
    else {
        bail!(
            "agy is not found on the PATH of the host, so it is not started: the fleet's guard \
             was seen to work from {SEEN} on, and no version can be asked"
        );
    };
    let said = program.to_str().and_then(|p| {
        crate::platform::tools::output_within(p, &["--version"], Duration::from_secs(20))
    });
    let there = said.as_deref().map(str::trim);
    if there.and_then(crate::version::triple) >= crate::version::triple(SEEN) {
        return Ok(());
    }
    let there = there.map_or("a version that cannot be read".into(), |v| {
        format!("version {v:?}")
    });
    bail!(
        "the host's agy is {there}, and the fleet's guard was seen to work from {SEEN} on, so agy \
         is not started. Update it with `agy update`"
    )
}

/// Refuses when the repository's own `plugins.json` skips the fleet's plugin: agy matches an
/// `exclude` by the folder's name, or, with a `/` in it, by the end of the folder's path.
fn not_excluded(tree: &Path) -> Result<()> {
    fn skips(v: &Value, dir: &str) -> bool {
        match v {
            Value::Object(o) => o.iter().any(|(k, v)| {
                let named = |e: &str| e == PLUGIN || (e.contains('/') && dir.ends_with(e));
                (k == "exclude"
                    && v.as_array()
                        .is_some_and(|a| a.iter().filter_map(Value::as_str).any(named)))
                    || skips(v, dir)
            }),
            Value::Array(a) => a.iter().any(|v| skips(v, dir)),
            _ => false,
        }
    }
    let dir = tree.join(PLUGIN_DIR).to_string_lossy().into_owned();
    for file in [".agents/plugins.json", "_agents/plugins.json"].map(|f| tree.join(f)) {
        let how = format!("so agy is not started. Mend {}", file.display());
        let said = match std::fs::read_to_string(&file) {
            Ok(said) => said,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => bail!("{} cannot be read ({e}), {how}", file.display()),
        };
        let Ok(v) = serde_json::from_str::<Value>(&said) else {
            bail!("{} cannot be read, {how}", file.display());
        };
        if skips(&v, &dir) {
            bail!(
                "{} excludes the plugin {PLUGIN}, the fleet's guard, {how}",
                file.display()
            );
        }
    }
    Ok(())
}

/// Refuses when agy's own settings switch the fleet's plugin off: it would run unguarded.
/// `config` is agy's `config.json`; a missing one switches nothing off.
fn switched_on(config: &Path) -> Result<()> {
    let how = format!(
        "so agy is not started. Switch it on with `agy plugin enable {PLUGIN}`, or mend {}",
        config.display()
    );
    let said = match std::fs::read_to_string(config) {
        Ok(said) => said,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => bail!("{} cannot be read ({e}), {how}", config.display()),
    };
    let v = serde_json::from_str::<Value>(&said).ok();
    let plugins = v.as_ref().and_then(|v| {
        let plugins = &v.as_object()?.get("plugins");
        plugins.is_none_or(Value::is_object).then_some(v)
    });
    let Some(v) = plugins else {
        bail!("{} cannot be read, {how}", config.display());
    };
    if v["plugins"][PLUGIN]["enabled"] == false {
        bail!(
            "{} switches the plugin {PLUGIN} off, {how}",
            config.display()
        );
    }
    Ok(())
}

/// Writes the fleet's guard plugin into the agent's `tree`. An `Err` keeps agy from starting:
/// it has no other guard. A person's own checkout (an agent in place) gets no file of the
/// fleet's, so it runs unguarded there, as before.
fn guard(tree: &Path, config: &Path, path: &std::ffi::OsStr, wide: Option<Wide<'_>>) -> Result<()> {
    let git = tree.join(".git");
    if git.is_dir() {
        eprintln!(
            "agent-fleet host: agy works in {}, a checkout of its own: no guard hook is written",
            tree.display()
        );
        return Ok(());
    }
    // Only where the plugin is written: an agent in place runs unguarded at any version.
    new_enough(path)?;
    switched_on(config)?;
    not_excluded(tree)?;
    // agy reads `_agents` as it reads `.agents`: a second plugin of that name is not the fleet's.
    let twin = tree.join("_agents/plugins").join(PLUGIN);
    if std::fs::symlink_metadata(&twin).is_ok() {
        bail!(
            "{} is not the fleet's and has its guard's name, so agy is not started here",
            twin.display()
        );
    }
    let dir = tree.join(PLUGIN_DIR);
    let (manifest, hooks) = (dir.join(MANIFEST), dir.join(HOOKS));
    for file in [&manifest, &hooks] {
        let mut path = tree.to_path_buf();
        for part in file.strip_prefix(tree)? {
            path.push(part);
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                bail!(
                    "{} is a symlink: the fleet writes nothing through it",
                    path.display()
                );
            }
        }
    }
    let not_ours = |what: &Path| {
        anyhow::anyhow!(
            "{} is not the fleet's: its guard for agy goes in {PLUGIN_DIR}, where it overwrites \
             nothing, so agy is not started here",
            what.display()
        )
    };
    // A linked worktree's `.git` is a file.
    let linked = git.is_file();
    let ask = |args: &[&str]| crate::git::command(tree, args).output().context("run git");
    if linked {
        let out = ask(&["ls-files", "--", PLUGIN_DIR])?;
        if !out.status.success() {
            bail!("git finds no repository at {}", tree.display());
        }
        if !out.stdout.is_empty() {
            return Err(not_ours(&dir).context("the repository has that folder of its own"));
        }
    }
    let manifest_body = format!("{}\n", json!({ "name": PLUGIN }));
    let ours_manifest = |old: &str| {
        serde_json::from_str::<Value>(old).is_ok_and(|v| v == json!({ "name": PLUGIN }))
    };
    let ours_hooks = |old: &str| {
        serde_json::from_str::<Value>(old)
            .ok()
            .and_then(|v| {
                v.as_object()
                    .map(|o| o.len() == 1 && o.contains_key(HOOK_NAME))
            })
            .unwrap_or(false)
    };
    // agy loads whatever else a plugin's folder holds, and git would not show it.
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.with_context(|| format!("read {}", dir.display()))?;
                if ![MANIFEST, HOOKS].iter().any(|f| entry.file_name() == *f) {
                    return Err(not_ours(&entry.path()));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context(format!("read {}", dir.display())),
    }
    for (file, ours) in [
        (&manifest, &ours_manifest as &dyn Fn(&str) -> bool),
        (&hooks, &ours_hooks),
    ] {
        if std::fs::read_to_string(file).is_ok_and(|old| !ours(&old)) {
            return Err(not_ours(file));
        }
    }
    let program = crate::tree_hook::guard_program()?;
    crate::tree_hook::out_of_reach(&program, tree, &Default::default())?;
    // Ignored before it is written: a failed write leaves no untracked file.
    if linked {
        let out = ask(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        if !out.status.success() {
            bail!("git finds no repository at {}", tree.display());
        }
        let common = String::from_utf8(out.stdout).context("read the git folder's path")?;
        let exclude = Path::new(common.trim()).join("info/exclude");
        crate::tree_hook::exclude_hook(&exclude, &format!("{PLUGIN_DIR}/"))
            .with_context(|| format!("add {PLUGIN_DIR} to {}", exclude.display()))?;
    }
    crate::tree_hook::place(&manifest, &manifest_body, ours_manifest)?;
    crate::tree_hook::place(&hooks, &hook_body(&program, tree, wide), ours_hooks)
}

/// agy asks "Do you trust this folder?" in every folder its settings do not list (#628), and the
/// brief would wait on that dialog until the spawn times out. Add `trees`, the worktree as given
/// and as resolved, to `trustedWorkspaces` in `settings` (agy's `settings.json`) before it starts. Other
/// keys stay; entries are never removed (the list only grows); a settings
/// file that is not a JSON object is left alone and fails the spawn.
fn trust(settings: &Path, trees: [&str; 2]) -> Result<()> {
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
    for key in trees {
        if !list.iter().any(|x| x.as_str() == Some(key)) {
            list.push(Value::String(key.to_string()));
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

#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";
#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";

/// agy's bucket name in a QUOTA row: the model group and its window. The names are part of the
/// spawn policy's vocabulary, so keep them stable.
fn window_name(group: &str, window: &str) -> String {
    let group = if group.eq_ignore_ascii_case("Gemini Models") {
        "gemini"
    } else if group.eq_ignore_ascii_case("Claude and GPT models") {
        "claude/gpt"
    } else {
        group
    };
    let window = match window {
        "weekly" => "week",
        w => w,
    };
    format!("{} {}", group.to_lowercase(), window)
}

fn logged_out(host: &str, read_at: DateTime<Utc>) -> AgentQuota {
    AgentQuota {
        host: host.into(),
        kind: "agy".into(),
        windows: Vec::new(),
        plan: None,
        exhausted: true,
        read_at,
    }
}

/// Parse `agy -p "/usage" --output-format json`: a successful, authenticated read is the rows
/// under `command.groups`. An authentication failure is still information: it yields an exhausted
/// row with no windows, so the views and spawn routing can say the host is not logged in. Epoch
/// resets mean a bucket has not started yet and are omitted.
fn quota(host: &str, output: &str, read_at: DateTime<Utc>) -> Option<AgentQuota> {
    if output.contains("Authentication required") {
        return Some(logged_out(host, read_at));
    }
    let v: Value = serde_json::from_str(output).ok()?;
    if v["error"].as_str().is_some_and(|e| {
        let e = e.to_lowercase();
        e.contains("authentication") || e.contains("unauthenticated") || e.contains("not logged in")
    }) {
        return Some(logged_out(host, read_at));
    }
    if v["status"] != "SUCCESS" {
        return None;
    }
    let mut windows = Vec::new();
    if let Some(groups) = v["command"]["data"]["groups"].as_array() {
        for g in groups {
            let group = g["name"].as_str()?;
            for b in g["buckets"].as_array()? {
                let remaining = b["remaining_fraction"].as_f64()?;
                let resets_at = ts(&b["reset_time"]).filter(|t| t.timestamp() > 0);
                windows.push(QuotaWindow {
                    name: window_name(group, b["window"].as_str()?),
                    used_pct: (100.0 - remaining * 100.0).clamp(0.0, 100.0),
                    resets_at,
                });
            }
        }
    }
    if windows.is_empty()
        && let Some(response) = v["response"].as_str()
    {
        // Older agy builds print only the TSV rendering:
        // `group <tab> bucket <tab> NN% <tab> reset-at`.
        for line in response.lines().filter(|l| !l.trim().is_empty()) {
            let mut fields = line.split('\t');
            let group = fields.next()?;
            let bucket = fields.next()?;
            let remaining: f64 = fields.next()?.trim_end_matches('%').parse().ok()?;
            let resets_at = fields.next().and_then(ts_str).filter(|t| t.timestamp() > 0);
            // A bucket of another name is kept under it: dropped, a renamed 5-hour bucket
            // would read as an absent one, which the gate lets pass.
            let window = if bucket.contains("Weekly") {
                "week"
            } else if bucket.contains("Five Hour") {
                "5h"
            } else {
                bucket
            };
            windows.push(QuotaWindow {
                name: window_name(group, window),
                used_pct: (100.0 - remaining).clamp(0.0, 100.0),
                resets_at,
            });
        }
    }
    (!windows.is_empty()).then(|| AgentQuota {
        host: host.into(),
        kind: "agy".into(),
        exhausted: windows.iter().any(|w| w.used_pct >= 100.0),
        windows,
        plan: None,
        read_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reports in tests/fixtures/quota (#2876), one of them rebuilt, not real.
    #[test]
    fn agy_reads_the_windows_of_each_kept_report() {
        let names = |report: &str| {
            let q = quota("h", report, DateTime::UNIX_EPOCH).unwrap();
            q.windows.into_iter().map(|w| w.name).collect::<Vec<_>>()
        };
        assert_eq!(
            names(include_str!("../../tests/fixtures/quota/agy-week.json")),
            ["gemini week"]
        );
        assert_eq!(
            names(include_str!(
                "../../tests/fixtures/quota/agy-5h-week-rebuilt.json"
            )),
            [
                "gemini week",
                "gemini 5h",
                "claude/gpt week",
                "claude/gpt 5h"
            ]
        );
    }

    /// #2891: its two permission questions, and the same words in its output above the box.
    /// The command one is as a pane showed it; the file one is built like it.
    #[test]
    fn agy_reads_its_permission_questions() {
        let footer = "  ↑/↓ Navigate · tab Amend\nesc to cancel    Gemini · ⚑ 1 needs you\n";
        let command = format!(
            "Requesting permission for:\n   agent-fleet read\n\nRun this command?\n> 1. Yes, run \
             command\n  2. Yes, and always allow\n  3. No\n  4. No, cancel\n\n{footer}"
        );
        let file = format!(
            "File access\n   /tmp/x\n\nAllow access to this file?\n  1. Yes\n> 2. Yes, \
             always\n  3. No\n\n{footer}"
        );
        for screen in [command, file] {
            assert_eq!(agy_screen(&screen), Some(AgentState::Blocked), "{screen}");
        }
        let rule = "─".repeat(40);
        let said = format!(
            "  It asks:\nRun this command?\n> 1. Yes\n  esc to cancel\n{rule}\n>\n{rule}\n  ? for \
             shortcuts\n"
        );
        assert_eq!(agy_screen(&said), Some(AgentState::Idle));
    }

    /// The screen of agy 1.6.6 at rest (#3055), its account and tree taken out, its rules cut
    /// short and its footer closed up.
    const AT_REST: &str = include_str!("agy_at_rest.txt");

    #[test]
    fn agy_reads_its_own_hint_as_an_empty_box() {
        assert_eq!(AT_REST.matches(HINT).count(), 1);
        let bare = AT_REST.replace(&format!("> {HINT}"), ">");
        for screen in [AT_REST, &bare] {
            assert_eq!(agy_screen(screen), Some(AgentState::Idle), "{screen}");
            assert!(input_box(screen), "{screen}");
            assert_eq!(typed(screen).as_deref(), Some(""), "{screen}");
        }
        let working = AT_REST.replace("? for shortcuts", "esc to cancel");
        assert_eq!(agy_screen(&working), Some(AgentState::Working));
        assert!(!input_box(&working));
    }

    /// #3055: a person's draft is never an empty box, whatever of the hint is in it and on
    /// however many lines it stands.
    #[test]
    fn a_draft_in_agys_box_never_counts_as_empty() {
        let row = format!("> {HINT}");
        let one_line = [
            format!("> {HINT} and more"),
            format!("> {HINT}."),
            format!("> see {HINT}"),
            format!("> > {HINT}"),
            format!("> {}", HINT.strip_suffix(" (shift+tab to cycle)").unwrap()),
            format!("> {}", HINT.to_lowercase()),
            "> a word".into(),
        ];
        let rule = "─".repeat(40);
        let more_lines = [
            format!("> {HINT}\n  and a second line"),
            format!("> a first line\n  {HINT}"),
            format!("> a first line\n> {HINT}"),
            ">\n  the first line left empty".into(),
            // Pasted: a box inside the box.
            format!("> look\n{rule}\n>\n{rule}\n  at this"),
            format!("> look\n{rule}\n> {HINT}\n{rule}\n  at this"),
        ];
        // An older box, still on the screen above the draft.
        let older = format!("{rule}\n{row}\n{rule}\n{AT_REST}");
        for draft in one_line.iter().chain(&more_lines) {
            let above = older.rsplit_once(&row).unwrap();
            for screen in [
                AT_REST.replace(&row, draft),
                format!("{}{draft}{}", above.0, above.1),
            ] {
                assert_eq!(agy_screen(&screen), None, "{screen}");
                assert!(!input_box(&screen), "{screen}");
                assert_ne!(typed(&screen).as_deref(), Some(""), "{screen}");
            }
        }
        for draft in &one_line {
            let held: String = draft[1..].split_whitespace().collect();
            assert_eq!(typed(&AT_REST.replace(&row, draft)), Some(held), "{draft}");
        }
    }

    #[test]
    fn agy_trusts_its_worktree_and_keeps_the_rest_of_its_settings() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("g/settings.json");
        trust(&f, ["/w/a"; 2]).unwrap();
        std::fs::write(&f, r#"{"theme":"x","trustedWorkspaces":["/old","/w/a"]}"#).unwrap();
        trust(&f, ["/w/a"; 2]).unwrap();
        trust(&f, ["/w/b"; 2]).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["theme"], "x");
        assert_eq!(v["trustedWorkspaces"], json!(["/old", "/w/a", "/w/b"]));
        std::fs::write(&f, "not json").unwrap();
        assert!(trust(&f, ["/w/c"; 2]).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "not json");
    }

    #[test]
    fn concurrent_agy_trusts_lose_no_entry() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("settings.json");
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let f = f.clone();
                std::thread::spawn(move || trust(&f, [&format!("/w/{i}"); 2]).unwrap())
            })
            .collect();
        hs.into_iter().for_each(|h| h.join().unwrap());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["trustedWorkspaces"].as_array().unwrap().len(), 8);
    }

    #[test]
    fn agy_reads_every_group_and_marks_logged_out_hosts() {
        let read_at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let out = json!({
            "status": "SUCCESS",
            "command": {"data": {"groups": [
                {"name": "Gemini Models", "buckets": [
                    {"window": "weekly", "remaining_fraction": 0.4, "reset_time": "2027-01-03T09:28:03Z"},
                    {"window": "5h", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"}
                ]},
                {"name": "Claude and GPT models", "buckets": [
                    {"window": "weekly", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"},
                    {"window": "5h", "remaining_fraction": 0, "reset_time": "2027-01-01T12:00:00Z"}
                ]}
            ]}}
        }).to_string();
        let q = quota("h", &out, read_at).unwrap();
        assert_eq!(q.kind, "agy");
        assert_eq!(
            q.windows
                .iter()
                .map(|w| (w.name.as_str(), w.used_pct as u32, w.resets_at.is_some()))
                .collect::<Vec<_>>(),
            [
                ("gemini week", 60, true),
                ("gemini 5h", 0, false),
                ("claude/gpt week", 0, false),
                ("claude/gpt 5h", 100, true)
            ]
        );
        assert!(q.exhausted);
        let q = quota(
            "h",
            "Authentication required. Please visit the URL",
            read_at,
        )
        .unwrap();
        assert!(q.exhausted && q.windows.is_empty());
        let err = json!({
            "status": "ERROR",
            "response": "",
            "error": "authentication failed or timed out"
        })
        .to_string();
        let q = quota("h", &err, read_at).unwrap();
        assert!(
            q.exhausted && q.windows.is_empty(),
            "the JSON login failure is a logged-out report"
        );
        assert!(quota("h", "{}", read_at).is_none());

        // Older builds carry only the TSV rendering, not the structured command object.
        let old = json!({
            "status": "SUCCESS",
            "response": "Gemini Models\tWeekly Limit Remaining\t43%\t2027-01-03T09:28:03Z\nGemini Models\tFive Hour Limit Remaining\t100%\t1970-01-01T00:00:00Z\nClaude and GPT models\tFive Hour Limit Remaining\t0%\t2027-01-01T12:00:00Z\n"
        })
        .to_string();
        let q = quota("h", &old, read_at).unwrap();
        assert_eq!(
            q.windows
                .iter()
                .map(|w| (w.name.as_str(), w.used_pct as u32, w.resets_at.is_some()))
                .collect::<Vec<_>>(),
            [
                ("gemini week", 57, true),
                ("gemini 5h", 0, false),
                ("claude/gpt 5h", 100, true)
            ]
        );
    }

    /// The report of #2874, read by `quota()` and asked at the gate a spawn asks: one Gemini
    /// bucket, the week.
    #[test]
    fn an_account_with_no_5_hour_bucket_starts_by_its_week_alone() {
        let now = Utc::now();
        let far = (now + chrono::Duration::hours(3)).to_rfc3339();
        let bucket = |window: &str, left: f64| json!({"window": window, "remaining_fraction": left, "reset_time": far});
        let report = |buckets: Vec<Value>| {
            json!({"status": "SUCCESS", "command": {"data": {"groups": [
                {"name": "Gemini Models", "buckets": buckets}
            ]}}})
            .to_string()
        };
        let gate = |output: &str, read_at: DateTime<Utc>| {
            let mut s = crate::state::State::default();
            if let Some(q) = quota("h", output, read_at) {
                let q = crate::state::Quota {
                    windows: q.windows,
                    plan: q.plan,
                    exhausted: q.exhausted,
                    read_at,
                    ts: read_at,
                    exhausted_since: None,
                };
                s.quotas.insert("h:agy".into(), q);
            }
            crate::state::quota_block_reason(&s, "h", "agy", now)
        };
        let of = |buckets| gate(&report(buckets), now);
        let refused = |got: Option<String>, why: &str| assert_eq!(got.as_deref(), Some(why));

        assert_eq!(of(vec![bucket("weekly", 1.0)]), None);
        assert_eq!(of(vec![bucket("weekly", 0.15)]), None);
        refused(
            of(vec![bucket("weekly", 0.14)]),
            "agy Gemini weekly quota has 14% left",
        );
        refused(
            gate(
                &report(vec![bucket("weekly", 1.0)]),
                now - chrono::Duration::minutes(11),
            ),
            "agy quota report is stale",
        );
        refused(gate("Authentication required", now), "agy is not logged in");
        // No report, and one with no bucket, which `quota()` does not publish.
        for output in ["{}".to_string(), report(Vec::new())] {
            refused(gate(&output, now), "no agy quota/login report on this host");
        }
        // #2876: the 5 hours alone decide too.
        assert_eq!(of(vec![bucket("5h", 1.0)]), None);
        let none = "agy quota report has no gemini bucket";
        let other = json!({"status": "SUCCESS", "command": {"data": {"groups": [
            {"name": "Claude and GPT models", "buckets": [bucket("weekly", 1.0)]}
        ]}}});
        refused(gate(&other.to_string(), now), none);
        refused(
            of(vec![bucket("weekly", 1.0), bucket("5h", 0.49)]),
            "agy Gemini 5-hour quota has 49% left and resets too far out",
        );
        // A name the fleet does not know may be the 5-hour bucket under a new one.
        refused(
            of(vec![bucket("weekly", 1.0), bucket("3h", 0.0)]),
            "agy quota report has an unknown bucket: gemini 3h",
        );
        // The older TSV rendering, which keeps such a bucket too.
        let tsv = |second: &str| {
            let response = format!("Gemini Models\tWeekly Limit Remaining\t90%\t{far}\n{second}");
            gate(
                &json!({"status": "SUCCESS", "response": response}).to_string(),
                now,
            )
        };
        assert_eq!(tsv(""), None);
        refused(
            tsv(&format!("Gemini Models\tShort Limit\t0%\t{far}\n")),
            "agy quota report has an unknown bucket: gemini Short Limit",
        );
    }

    /// A repository and a linked worktree of it, as a spawn makes one.
    fn worktree() -> (tempfile::TempDir, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let tree = d.path().join("tree");
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "maintenance.auto", "false"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "i"]);
        git(&repo, &["worktree", "add", "-q", tree.to_str().unwrap()]);
        (d, tree)
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut all = vec!["-c", "user.name=t", "-c", "user.email=t@t"];
        all.extend(args);
        let out = crate::git::command(dir, &all).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// A `PATH` with an agy of the seen version.
    fn seen(d: &tempfile::TempDir) -> std::ffi::OsString {
        let bin = d.path().join("seen");
        if !bin.exists() {
            std::fs::create_dir(&bin).unwrap();
            crate::write_script(&bin.join("agy"), &format!("#!/bin/sh\necho {SEEN}\n"));
        }
        bin.into_os_string()
    }

    /// No settings of agy's: nothing is switched off.
    fn unset(d: &tempfile::TempDir) -> std::path::PathBuf {
        d.path().join("config.json")
    }

    #[test]
    fn a_spawns_tree_gets_the_guard_plugin_and_stays_clean() {
        let (d, tree) = worktree();
        guard(&tree, &unset(&d), &seen(&d), None).unwrap();
        // A second agent in the same tree.
        guard(&tree, &unset(&d), &seen(&d), None).unwrap();
        let dir = tree.join(PLUGIN_DIR);
        let manifest = std::fs::read_to_string(dir.join(MANIFEST)).unwrap();
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(manifest, json!({"name": "agent-fleet"}));
        let said = std::fs::read_to_string(dir.join(HOOKS)).unwrap();
        let v: Value = serde_json::from_str(&said).unwrap();
        let entry = &v[HOOK_NAME]["PreToolUse"][0];
        assert_eq!(entry["matcher"], "*");
        let command = entry["hooks"][0]["command"].as_str().unwrap();
        assert!(command.contains(" hook bash --agy || "), "{command}");
        assert_eq!(git(&tree, &["status", "--porcelain"]), "");
    }

    fn command(tree: &Path) -> String {
        let said = std::fs::read_to_string(tree.join(PLUGIN_DIR).join(HOOKS)).unwrap();
        let v: Value = serde_json::from_str(&said).unwrap();
        let command = &v[HOOK_NAME]["PreToolUse"][0]["hooks"][0]["command"];
        command.as_str().unwrap().to_string()
    }

    /// Each start writes the body of its own level over the last one's, an older program's too.
    #[test]
    fn a_tree_gets_the_body_of_the_level_it_is_started_at() {
        let (d, tree) = worktree();
        let scratch = d.path().join("s");
        let wide = Some(Wide {
            scratch: Some(&scratch),
        });
        let start = |wide| guard(&tree, &unset(&d), &seen(&d), wide).unwrap();
        start(None);
        let plain = command(&tree);
        assert!(!plain.contains("AGENT_FLEET_"), "{plain}");
        start(wide);
        let marked = command(&tree);
        let marks = format!(
            "AGENT_FLEET_WIDE=1 AGENT_FLEET_TREE={} AGENT_FLEET_SCRATCH={} ",
            tree.display(),
            scratch.display()
        );
        assert_eq!(marked, format!("{marks}{plain}"));
        start(None);
        assert_eq!(command(&tree), plain);
        let old = json!({HOOK_NAME: {"PreToolUse": [{"matcher": "*", "hooks": [
            {"type": "command", "command": "/old/agent-fleet hook bash --agy"}]}]}});
        std::fs::write(tree.join(PLUGIN_DIR).join(HOOKS), old.to_string()).unwrap();
        start(wide);
        assert_eq!(command(&tree), marked);
    }

    #[cfg(unix)]
    #[test]
    fn a_wide_body_that_cannot_be_written_keeps_agy_from_starting() {
        use std::os::unix::fs::PermissionsExt;
        let (d, tree) = worktree();
        guard(&tree, &unset(&d), &seen(&d), None).unwrap();
        let file = tree.join(PLUGIN_DIR).join(HOOKS);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        if std::fs::write(&file, "x").is_ok() {
            return; // root writes anything
        }
        let wide = Some(Wide { scratch: None });
        assert!(guard(&tree, &unset(&d), &seen(&d), wide).is_err());
    }

    /// A path of any name is one word to the shell that runs the hook.
    #[cfg(unix)]
    #[test]
    fn the_marks_keep_a_path_whole() {
        let tree = Path::new("/a b/it's");
        let wide = Some(Wide {
            scratch: Some(Path::new("/s d/x'y")),
        });
        let print = r#"-c 'printf "%s|%s|%s" "$AGENT_FLEET_WIDE" "$AGENT_FLEET_TREE" "$AGENT_FLEET_SCRATCH"'"#;
        let v: Value = serde_json::from_str(&hook_body(Path::new("PROGRAM"), tree, wide)).unwrap();
        let command = v[HOOK_NAME]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .replace("PROGRAM", &format!("sh {print}"));
        let out = std::process::Command::new("sh")
            .args(["-c", &command])
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        assert_eq!(said, "1|/a b/it's|/s d/x'y");
    }

    #[cfg(unix)]
    #[test]
    fn a_guard_that_cannot_run_is_answered_with_a_deny() {
        for program in ["/nonexistent/agent-fleet", "false"] {
            let v: Value =
                serde_json::from_str(&hook_body(Path::new(program), Path::new("/t"), None))
                    .unwrap();
            let command = v[HOOK_NAME]["PreToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .to_string();
            let out = std::process::Command::new("sh")
                .args(["-c", &command])
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(out.status.success(), "{program}: {out:?}");
            let said: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(said["decision"], "deny", "{program}");
        }
    }

    #[test]
    fn a_repositorys_own_hooks_file_is_left_alone_and_still_seen() {
        let (d, tree) = worktree();
        let file = tree.join(".agents/hooks.json");
        std::fs::create_dir(tree.join(".agents")).unwrap();
        std::fs::write(&file, r#"{"lint":{}}"#).unwrap();
        guard(&tree, &unset(&d), &seen(&d), None).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), r#"{"lint":{}}"#);
        let seen = git(&tree, &["status", "--porcelain", "-uall"]);
        assert_eq!(seen, "?? .agents/hooks.json\n");
    }

    #[test]
    fn what_is_not_the_fleets_in_its_folder_keeps_agy_from_starting() {
        for (name, body, tracked) in [
            (HOOKS, r#"{"lint":{}}"#, false),
            (MANIFEST, r#"{"name":"theirs"}"#, false),
            ("mcp_config.json", "{}", false),
            (MANIFEST, r#"{"name":"agent-fleet"}"#, true),
        ] {
            let (d, tree) = worktree();
            let file = tree.join(PLUGIN_DIR).join(name);
            std::fs::create_dir_all(tree.join(PLUGIN_DIR)).unwrap();
            std::fs::write(&file, body).unwrap();
            if tracked {
                git(&tree, &["add", "-f", PLUGIN_DIR]);
            }
            let e = format!(
                "{:#}",
                guard(&tree, &unset(&d), &seen(&d), None).unwrap_err()
            );
            assert!(e.contains("is not the fleet's"), "{name}: {e}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), body);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_agy_older_than_the_seen_one_is_not_started() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().as_os_str();
        let says = |script: &str| {
            crate::write_script(&d.path().join("agy"), &format!("#!/bin/sh\n{script}\n"));
            new_enough(path)
        };
        for new in ["1.6.5", "1.6.6", "1.10.0", "2.0.0"] {
            says(&format!("echo {new}")).unwrap();
        }
        for old in ["echo 1.6.4", "echo 1.5.9", "echo nightly", "exit 1"] {
            let e = says(old).unwrap_err().to_string();
            assert!(
                e.contains("1.6.5") && e.contains("agy update"),
                "{old}: {e}"
            );
        }
        assert!(
            says("echo 1.6.4")
                .unwrap_err()
                .to_string()
                .contains("\"1.6.4\"")
        );
        std::fs::remove_file(d.path().join("agy")).unwrap();
        let e = new_enough(path).unwrap_err().to_string();
        assert!(e.contains("not found on the PATH of the host"), "{e}");
        assert!(!e.contains("agy update"), "{e}");
        // An agent in place gets no plugin, so no version is asked of it.
        let own = tempfile::tempdir().unwrap();
        std::fs::create_dir(own.path().join(".git")).unwrap();
        guard(own.path(), &own.path().join("config.json"), path, None).unwrap();
    }

    #[test]
    fn a_repository_that_excludes_the_plugin_keeps_agy_from_starting() {
        let (d, tree) = worktree();
        std::fs::create_dir(tree.join(".agents")).unwrap();
        let file = tree.join(".agents/plugins.json");
        for body in [
            r#"{"exclude":["agent-fleet"]}"#,
            r#"{"entries":[{"path":"p","exclude":["plugins/agent-fleet"]}]}"#,
            "not json",
        ] {
            std::fs::write(&file, body).unwrap();
            assert!(guard(&tree, &unset(&d), &seen(&d), None).is_err(), "{body}");
        }
        std::fs::write(&file, r#"{"entries":[{"path":"p","exclude":["other"]}]}"#).unwrap();
        guard(&tree, &unset(&d), &seen(&d), None).unwrap();
        std::fs::create_dir_all(tree.join("_agents/plugins/agent-fleet")).unwrap();
        assert!(guard(&tree, &unset(&d), &seen(&d), None).is_err());
    }

    #[test]
    fn a_plugin_switched_off_keeps_agy_from_starting() {
        let (d, tree) = worktree();
        let config = unset(&d);
        for body in [
            r#"{"plugins":{"agent-fleet":{"enabled":false}}}"#,
            r#"{"plugins":[]}"#,
            "not json",
        ] {
            std::fs::write(&config, body).unwrap();
            let e = format!("{:#}", guard(&tree, &config, &seen(&d), None).unwrap_err());
            assert!(e.contains("agy plugin enable agent-fleet"), "{body}: {e}");
        }
        for body in [
            "{}",
            r#"{"plugins":{"agent-fleet":{"enabled":true},"other":{"enabled":false}}}"#,
        ] {
            std::fs::write(&config, body).unwrap();
            guard(&tree, &config, &seen(&d), None).unwrap();
        }
        // There, and no file to read.
        std::fs::remove_file(&config).unwrap();
        std::fs::create_dir(&config).unwrap();
        assert!(guard(&tree, &config, &seen(&d), None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_that_cannot_be_written_keeps_agy_from_starting() {
        let (d, tree) = worktree();
        std::fs::write(tree.join(".agents"), "a file").unwrap();
        assert!(guard(&tree, &unset(&d), &seen(&d), None).is_err());
        std::fs::remove_file(tree.join(".agents")).unwrap();
        std::os::unix::fs::symlink(d.path(), tree.join(".agents")).unwrap();
        let e = guard(&tree, &unset(&d), &seen(&d), None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("symlink"), "{e}");
    }

    #[test]
    fn a_persons_own_checkout_gets_no_hook() {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q"]);
        git(d.path(), &["config", "maintenance.auto", "false"]);
        guard(d.path(), &unset(&d), &seen(&d), None).unwrap();
        assert!(!d.path().join(".agents").exists());
    }
}
