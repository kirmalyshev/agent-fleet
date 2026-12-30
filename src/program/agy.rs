//! Google's Antigravity CLI. In code, not a file: it writes agy's settings to trust a tree and
//! the fleet's guard hook into it, and reads its box layout and JSON quota.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::account::{Account, Floor, Floors, Gate, Quota, QuotaProbe, Run, Sessions, ts, ts_str};
use super::screen::{ProgramScreen, StateReader, USUAL, last_said, plain};
use super::start::{At, BeforeBrief, Coordinator, Setup, Start};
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
    compaction: Compaction::Before,
    cache_dir: None,
    ends_turn_with: Some(StuckCause::Quota),
    turn_prompt: None,
    stop_check: false,
    typed: None,
    newline: Some("\n"),
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Plain(agy_screen),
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
        args: Some(args),
        log_flag: Some("--log-file"),
        resume: None,
        resume_word: "--resume",
        command_env: None,
        coordinator: Coordinator::No,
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
            windows: &[
                Floor {
                    window: "gemini 5h",
                    label: "Gemini 5-hour",
                    min_left: 50.0,
                    near_reset: Some(chrono::Duration::minutes(30)),
                    // An account may report its week alone (#2874).
                    may_be_absent: Some("gemini "),
                },
                Floor {
                    window: "gemini week",
                    label: "Gemini weekly",
                    min_left: 15.0,
                    near_reset: None,
                    may_be_absent: None,
                },
            ],
        }),
        shared_rate_limit: false,
        account_per_home: false,
        endpoint: None,
        sessions: Sessions::Unknown,
    },
    version_of: None,
    detaching: None,
    commands: Commands {
        admin: &[],
        one_shot: OneShot::Option(&["-p", "--print", "--prompt"]),
        package: None,
    },
    sign_in: None,
};

/// Its box is a bare `>` row that stays drawn while it works, so the `esc to cancel` footer
/// refuses it; a `> text` line reads as its own submitted echo.
fn input_box(screen: &str) -> bool {
    !screen.contains("esc to cancel") && last_said(screen).iter().any(|l| l.trim() == ">")
}

/// What an agy screen says: its input box (`>` between two rules) with `esc to cancel` in the
/// footer under it is `Working`; an empty box is `Idle`. `None`: no box, or text typed in it.
/// agy's blocked screens are not read (none observed).
pub(crate) fn agy_screen(screen: &str) -> Option<AgentState> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let top = (1..lines.len().saturating_sub(1)).rev().find(|&i| {
        lines[i].trim_start().starts_with('>') && rule(lines[i - 1]) && rule(lines[i + 1])
    })?;
    if lines[top + 2..].iter().any(|l| l.contains("esc to cancel")) {
        Some(AgentState::Working)
    } else if lines[top].trim() == ">" {
        Some(AgentState::Idle)
    } else {
        None
    }
}

/// agy's box: `>` between two rules, empty or holding what was typed.
fn typed(ansi: &str) -> Option<String> {
    let plain = plain(ansi);
    let lines: Vec<&str> = plain.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let at = (1..lines.len().saturating_sub(1)).rev().find(|&i| {
        lines[i].trim_start().starts_with('>') && rule(lines[i - 1]) && rule(lines[i + 1])
    })?;
    let text = lines[at].trim().trim_start_matches('>');
    Some(text.split_whitespace().collect())
}

fn args(at: &At<'_>) -> Result<Vec<String>> {
    let home = at.home.context("agy trust: no home directory")?;
    let settings = home.join(".gemini/antigravity-cli/settings.json");
    trust(&settings, [at.tree, &at.real]).context("trusting the worktree for agy")?;
    guard(Path::new(at.tree)).context("the fleet's guard for agy")?;
    Ok(Vec::new())
}

/// The hooks agy reads in a workspace, kept out of git by the repository's `info/exclude`.
const HOOK_FILE: &str = ".agents/hooks.json";
const HOOK_NAME: &str = "agent-fleet-guard";
/// What the hook's command line answers itself when the guard did not run or did not end well:
/// agy lets a call pass when its hook fails.
const NOT_RUN: &str =
    r#"{"decision":"deny","reason":"agent-fleet guard: the guard did not run, so nothing passes"}"#;

fn hook_body(program: &Path) -> String {
    let program = crate::cmdline::sh_quote(&program.to_string_lossy());
    let deny = crate::cmdline::sh_quote(NOT_RUN);
    let command = format!("{program} hook bash --agy || printf '%s\\n' {deny}");
    // Every tool: the one that sends keys to a running command is not `run_command`.
    let body = json!({HOOK_NAME: {"PreToolUse": [{"matcher": "*", "hooks": [
        {"type": "command", "command": command, "timeout": 30}]}]}});
    format!("{body:#}\n")
}

/// Writes the fleet's guard hook into the agent's `tree`. An `Err` keeps agy from starting: it
/// has no other guard. A person's own checkout (an agent in place) gets no file of the fleet's,
/// so it runs unguarded there, as before.
fn guard(tree: &Path) -> Result<()> {
    let git = tree.join(".git");
    if git.is_dir() {
        eprintln!(
            "agent-fleet host: agy works in {}, a checkout of its own: no guard hook is written",
            tree.display()
        );
        return Ok(());
    }
    let mut path = tree.to_path_buf();
    for part in Path::new(HOOK_FILE) {
        path.push(part);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!(
                "{} is a symlink: the fleet writes nothing through it",
                path.display()
            );
        }
    }
    let owns = |why: &str| {
        anyhow::anyhow!(
            "{} {why}: the fleet's guard for agy goes in that file, which it never overwrites, \
             so agy is not started here",
            path.display()
        )
    };
    // A linked worktree's `.git` is a file.
    let linked = git.is_file();
    let ask = |args: &[&str]| crate::git::command(tree, args).output().context("run git");
    if linked
        && ask(&["ls-files", "--error-unmatch", HOOK_FILE])?
            .status
            .success()
    {
        return Err(owns("is the repository's own"));
    }
    let ours = |old: &str| {
        serde_json::from_str::<Value>(old)
            .ok()
            .and_then(|v| {
                v.as_object()
                    .map(|o| o.len() == 1 && o.contains_key(HOOK_NAME))
            })
            .unwrap_or(false)
    };
    match std::fs::read_to_string(&path) {
        Ok(old) if !ours(&old) => return Err(owns("is there already and is not the fleet's")),
        _ => {}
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
        crate::tree_hook::exclude_hook(&exclude, HOOK_FILE)
            .with_context(|| format!("add {HOOK_FILE} to {}", exclude.display()))?;
    }
    crate::tree_hook::place(&path, &hook_body(&program), ours)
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
        let none = "agy quota report has no Gemini weekly bucket";
        refused(of(vec![bucket("5h", 1.0)]), none);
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

    #[test]
    fn a_spawns_tree_gets_the_guard_hook_and_stays_clean() {
        let (_d, tree) = worktree();
        guard(&tree).unwrap();
        // A second agent in the same tree.
        guard(&tree).unwrap();
        let said = std::fs::read_to_string(tree.join(HOOK_FILE)).unwrap();
        let v: Value = serde_json::from_str(&said).unwrap();
        let entry = &v[HOOK_NAME]["PreToolUse"][0];
        assert_eq!(entry["matcher"], "*");
        let command = entry["hooks"][0]["command"].as_str().unwrap();
        assert!(command.contains(" hook bash --agy || "), "{command}");
        assert_eq!(git(&tree, &["status", "--porcelain"]), "");
    }

    #[cfg(unix)]
    #[test]
    fn a_guard_that_cannot_run_is_answered_with_a_deny() {
        for program in ["/nonexistent/agent-fleet", "false"] {
            let v: Value = serde_json::from_str(&hook_body(Path::new(program))).unwrap();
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
    fn a_hooks_file_of_someone_else_is_never_overwritten() {
        let (_d, tree) = worktree();
        let file = tree.join(HOOK_FILE);
        std::fs::create_dir(tree.join(".agents")).unwrap();
        std::fs::write(&file, r#"{"lint":{}}"#).unwrap();
        for tracked in [false, true] {
            if tracked {
                git(&tree, &["add", "-f", HOOK_FILE]);
            }
            let e = format!("{:#}", guard(&tree).unwrap_err());
            assert!(e.contains("never overwrites"), "{e}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), r#"{"lint":{}}"#);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_that_cannot_be_written_keeps_agy_from_starting() {
        let (d, tree) = worktree();
        std::fs::write(tree.join(".agents"), "a file").unwrap();
        assert!(guard(&tree).is_err());
        std::fs::remove_file(tree.join(".agents")).unwrap();
        std::os::unix::fs::symlink(d.path(), tree.join(".agents")).unwrap();
        let e = guard(&tree).unwrap_err().to_string();
        assert!(e.contains("symlink"), "{e}");
    }

    #[test]
    fn a_persons_own_checkout_gets_no_hook() {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q"]);
        guard(d.path()).unwrap();
        assert!(!d.path().join(".agents").exists());
    }
}
