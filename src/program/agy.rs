//! Google's Antigravity CLI. In code, not a file: it writes agy's settings to trust a tree, and
//! reads its box layout and JSON quota.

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
/// footer under it is `Working`; an empty box is `Idle`; one of its permission questions is
/// `Blocked`. `None`: no box, or text typed in it.
pub(crate) fn agy_screen(screen: &str) -> Option<AgentState> {
    if asks_permission(screen) {
        return Some(AgentState::Blocked);
    }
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
        && !below.iter().any(|l| l.starts_with(&"─".repeat(10)))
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
    Ok(Vec::new())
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
}
