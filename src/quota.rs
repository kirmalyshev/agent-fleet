//! Where the host reads each agent program's usage quota: codex's newest session log, the file
//! `agent-fleet hook statusline` keeps current for claude, the devin CLI's cached
//! `devin auth status`, and the JSON agy's `/usage` probe prints. The I/O is thin; the parsing is
//! pure and tested on fixtures.

use std::fmt::Display;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};

use crate::client::Paths;
use crate::event::{AgentQuota, QuotaWindow};

/// `$CODEX_HOME/sessions`, default `~/.codex/sessions`.
pub fn codex_sessions() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".codex")))
        .map(|d| d.join("sessions"))
}

/// Devin's `cli` cache dir (`~/.cache/devin/cli`, on macOS too).
pub fn devin_cache() -> Option<PathBuf> {
    crate::devin::cache_dir()
}

/// The `logs` of Devin's `cli` data dir: one `devin_<start>_<pid>.log` per process.
pub fn devin_logs() -> Option<PathBuf> {
    crate::devin::cli_dir().map(|d| d.join("logs"))
}

/// The machine-wide file `hook statusline` writes for the stock account, in the platform data
/// dir root.
pub fn claude_file() -> Option<PathBuf> {
    Paths::base()
        .ok()
        .map(|d| d.join("claude-rate-limits.json"))
}

/// A small stable digest for one config dir's quota file name. The path itself stays out of
/// the file name; the host and the hook use the same resolved string, so equality is exact.
fn config_digest(dir: &Path) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for b in dir.as_os_str().to_string_lossy().as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// The quota file for the claude account reading `config` as its config dir. The stock account
/// keeps the original file name; every other config dir gets its own, so concurrent accounts do
/// not overwrite each other's rate limits.
pub fn claude_file_for(config: &Path, home: &Path) -> Option<PathBuf> {
    if config == home.join(".claude") {
        return claude_file();
    }
    Paths::base().ok().map(|d| {
        d.join(format!(
            "claude-rate-limits-{:016x}.json",
            config_digest(config)
        ))
    })
}

/// The file this hook process writes: account-specific when it inherited `CLAUDE_CONFIG_DIR`,
/// otherwise the stock account's file.
pub fn claude_file_from_env() -> Option<PathBuf> {
    claude_file_for_env(std::env::var_os("CLAUDE_CONFIG_DIR"), &home()?)
}

fn claude_file_for_env(config: Option<std::ffi::OsString>, home: &Path) -> Option<PathBuf> {
    match config.filter(|v| !v.is_empty()) {
        Some(dir) => claude_file_for(Path::new(&dir), home),
        None => claude_file(),
    }
}

/// The file the stock `claude` key reads: the newest one in the data dir `dir` that no profile's
/// account owns. A `CLAUDE_CONFIG_DIR` a pane merely inherits gets its own file from the hook,
/// and still counts for `claude`. The stock file is never claimed. `claimed` is `None` when the
/// profiles could not all be read: then only the stock file is safe to read.
pub fn newest_unclaimed_claude(dir: &Path, claimed: Option<&[PathBuf]>) -> Option<PathBuf> {
    let stock = dir.join("claude-rate-limits.json");
    let Some(claimed) = claimed else {
        return Some(stock);
    };
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("claude-rate-limits") && name.ends_with(".json")
        })
        .map(|e| e.path())
        .filter(|p| *p == stock || !claimed.contains(p))
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

fn home() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
}

/// A program's quota is published when two reads differ in anything but `read_at`.
pub fn changed(a: &AgentQuota, b: &AgentQuota) -> bool {
    a.host != b.host
        || a.kind != b.kind
        || a.windows != b.windows
        || a.plan != b.plan
        || a.exhausted != b.exhausted
}

/// The newest file named `<prefix>*.<ext>` under `dir`, by mtime, searching recursively.
fn newest(dir: &Path, prefix: &str, ext: &str) -> Option<PathBuf> {
    let mut best: Option<(PathBuf, std::time::SystemTime)> = None;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(p);
            } else if name.starts_with(prefix) && name.ends_with(&format!(".{ext}")) {
                let m = e.metadata().ok()?.modified().ok()?;
                if best.as_ref().is_none_or(|(_, t)| m > *t) {
                    best = Some((p, m));
                }
            }
        }
    }
    best.map(|(p, _)| p)
}

/// The last `max` bytes of `file` as text, starting at a line boundary.
fn tail(file: &Path, max: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(file).ok()?;
    let skip = f.metadata().ok()?.len().saturating_sub(max);
    f.seek(SeekFrom::Start(skip)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if skip > 0 {
        text = text.split_once('\n').map(|(_, r)| r.to_string())?;
    }
    Some(text)
}

/// A timestamp: unix seconds (or millis, over 1e12), or an RFC 3339 string.
fn ts(v: &Value) -> Option<DateTime<Utc>> {
    if let Some(n) = v.as_i64() {
        let (s, n) = if n > 1_000_000_000_000 {
            (n / 1000, (n % 1000) * 1_000_000)
        } else {
            (n, 0)
        };
        DateTime::from_timestamp(s, n as u32)
    } else {
        ts_str(v.as_str()?)
    }
}

fn ts_str(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

// ---------- codex ----------

/// The quota codex's newest session log under `sessions` reports.
pub fn codex(host: &str, sessions: &Path) -> Option<AgentQuota> {
    let file = newest(sessions, "", "jsonl")?;
    codex_tail(host, &tail(&file, 256 * 1024)?)
}

fn window_name(minutes: u64) -> String {
    match minutes {
        300 => "5h".into(),
        1440 => "day".into(),
        10080 => "week".into(),
        n => format!("{n}m"),
    }
}

fn codex_tail(host: &str, tail: &str) -> Option<AgentQuota> {
    for line in tail.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let rl = &v["payload"]["rate_limits"];
        if v["type"] != "event_msg" || v["payload"]["type"] != "token_count" || !rl.is_object() {
            continue;
        }
        let read_at = ts(&v["timestamp"])?;
        let windows: Vec<QuotaWindow> = ["primary", "secondary"]
            .iter()
            .filter_map(|k| {
                let w = &rl[k];
                Some(QuotaWindow {
                    name: window_name(w["window_minutes"].as_u64()?),
                    used_pct: w["used_percent"].as_f64()?,
                    resets_at: ts(&w["resets_at"]),
                })
            })
            .collect();
        if !windows.is_empty() {
            return Some(AgentQuota {
                host: host.into(),
                kind: "codex".into(),
                windows,
                plan: rl["plan_type"].as_str().map(str::to_string),
                exhausted: !rl["rate_limit_reached_type"].is_null(),
                read_at,
            });
        }
    }
    None
}

// ---------- claude ----------

/// claude's quota, from the file `agent-fleet hook statusline` keeps current.
pub fn claude(host: &str, file: &Path) -> Option<AgentQuota> {
    claude_account(host, "claude", file)
}

/// One claude account's quota under the key spawn routing uses for it. A profile with its own
/// `CLAUDE_CONFIG_DIR` is a separate account even though the program is the same.
pub fn claude_account(host: &str, kind: &str, file: &Path) -> Option<AgentQuota> {
    claude_account_quota(host, kind, &std::fs::read_to_string(file).ok()?)
}

fn claude_account_quota(host: &str, kind: &str, stored: &str) -> Option<AgentQuota> {
    let v: Value = serde_json::from_str(stored).ok()?;
    let read_at = ts(&v["read_at"])?;
    let windows = claude_windows(&v["rate_limits"]);
    if windows.is_empty() {
        return None;
    }
    let exhausted = windows.iter().any(|w| w.used_pct >= 100.0);
    Some(AgentQuota {
        host: host.into(),
        kind: kind.into(),
        windows,
        plan: None,
        exhausted,
        read_at,
    })
}

/// The windows claude's `rate_limits` holds; one it did not send is not there.
fn claude_windows(limits: &Value) -> Vec<QuotaWindow> {
    [("five_hour", "5h"), ("seven_day", "week")]
        .iter()
        .filter_map(|(k, name)| {
            let w = &limits[k];
            Some(QuotaWindow {
                name: name.to_string(),
                used_pct: w["used_percentage"].as_f64()?,
                resets_at: ts(&w["resets_at"]),
            })
        })
        .collect()
}

// ---------- OpenRouter (#1694) ----------

/// Where a key's balance is read: a fixed address, never one taken from a config, so a key is
/// sent nowhere else.
pub const OPENROUTER: &str = "https://openrouter.ai";

/// The `env_file` variable holding `profile`'s OpenRouter key; `None` when its program is not
/// pointed at OpenRouter, so no other provider's key is ever sent there.
pub fn openrouter_var(profile: &crate::fleet_config::Profile) -> Option<String> {
    let there = |url: &str| url.starts_with("https://openrouter.ai/");
    let var = match profile.kind.as_str() {
        "claude" if there(profile.env.get("ANTHROPIC_BASE_URL")?) => "ANTHROPIC_AUTH_TOKEN".into(),
        "codex" => {
            let set = |key: &str| {
                profile.args.iter().rev().find_map(|a| {
                    let (k, v) = a.split_once('=')?;
                    (k == key).then(|| v.trim_matches(['"', '\'']).to_string())
                })
            };
            let provider = set("model_provider")?;
            if !there(&set(&format!("model_providers.{provider}.base_url"))?) {
                return None;
            }
            set(&format!("model_providers.{provider}.env_key"))?
        }
        _ => return None,
    };
    profile.env_file.contains_key(&var).then_some(var)
}

/// What `GET /api/v1/key` says the key may still spend, as the quota row of account `kind`.
/// A key with a cap has one window, `credit`; one without says `no limit set`. 402 is an account
/// with no credit. Anything else is no reading. Only the two numbers are taken from the answer:
/// its `label` shows part of the key.
fn openrouter_quota(
    host: &str,
    kind: &str,
    status: u16,
    body: &str,
    read_at: DateTime<Utc>,
) -> Option<AgentQuota> {
    let row = |windows, plan: String, exhausted| AgentQuota {
        host: host.into(),
        kind: kind.into(),
        windows,
        plan: Some(plan),
        exhausted,
        read_at,
    };
    if status == 402 {
        return Some(row(Vec::new(), "no credit".into(), true));
    }
    if status != 200 {
        return None;
    }
    let v: Value = serde_json::from_str(body).ok()?;
    let limit = v["data"].get("limit")?;
    if limit.is_null() {
        return Some(row(Vec::new(), "no limit set".into(), false));
    }
    let limit = limit.as_f64()?;
    let left = v["data"]["limit_remaining"].as_f64()?.max(0.0);
    let used_pct = if limit > 0.0 {
        (100.0 * (limit - left) / limit).clamp(0.0, 100.0)
    } else {
        100.0
    };
    let window = QuotaWindow {
        name: "credit".into(),
        used_pct,
        resets_at: None,
    };
    Some(row(vec![window], format!("${left:.2} left"), left <= 0.0))
}

/// One read of `key`'s balance at `base` (`OPENROUTER`). The error never holds the key.
pub async fn openrouter_balance(
    base: &str,
    host: &str,
    kind: &str,
    key: &str,
) -> Result<AgentQuota, String> {
    let why = |e: reqwest::Error| format!("{:#}", anyhow::Error::new(e));
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(why)?;
    let got = http
        .get(format!("{base}/api/v1/key"))
        .bearer_auth(key)
        .send()
        .await
        .map_err(why)?;
    let status = got.status().as_u16();
    let body = got.text().await.map_err(why)?;
    openrouter_quota(host, kind, status, &body, Utc::now())
        .ok_or_else(|| format!("GET /api/v1/key answered {status} with no balance"))
}

// ---------- agy (Antigravity) ----------

/// agy's bucket name in a QUOTA row: the model group and its window. The names are part of the
/// spawn policy's vocabulary, so keep them stable.
fn agy_window_name(group: &str, window: &str) -> String {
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

fn agy_logged_out(host: &str, read_at: DateTime<Utc>) -> AgentQuota {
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
pub fn agy_output(host: &str, output: &str, read_at: DateTime<Utc>) -> Option<AgentQuota> {
    if output.contains("Authentication required") {
        return Some(agy_logged_out(host, read_at));
    }
    let v: Value = serde_json::from_str(output).ok()?;
    if v["error"].as_str().is_some_and(|e| {
        let e = e.to_lowercase();
        e.contains("authentication") || e.contains("unauthenticated") || e.contains("not logged in")
    }) {
        return Some(agy_logged_out(host, read_at));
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
                    name: agy_window_name(group, b["window"].as_str()?),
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
            let window = if bucket.contains("Weekly") {
                "week"
            } else if bucket.contains("Five Hour") {
                "5h"
            } else {
                continue;
            };
            windows.push(QuotaWindow {
                name: agy_window_name(group, window),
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

// ---------- devin ----------

/// devin's quota, from the newest `user_status.<identity>.bin` the CLI cached in `dir`.
pub fn devin(host: &str, dir: &Path) -> Option<AgentQuota> {
    let file = newest(dir, "user_status.", "bin")?;
    devin_quota(host, &std::fs::read_to_string(file).ok()?)
}

fn devin_quota(host: &str, file: &str) -> Option<AgentQuota> {
    let v: Value = serde_json::from_str(file).ok()?;
    let read_at = DateTime::from_timestamp(v["fetched_at_secs"].as_i64()?, 0)?;
    let raw = b64(v["payload"].as_str()?)?;
    let plan = bytes_at(&raw, 13)?;
    // The plan name ("Pro") is a string under field 1's sub-message, field 2.
    let plan_name = bytes_at(plan, 1)
        .and_then(|b| bytes_at(b, 2))
        .and_then(|b| std::str::from_utf8(b).ok())
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == ' '))
        .map(str::to_string);
    let remaining = |n| varint_at(plan, n).unwrap_or(0); // proto3 omits zeros
    let (day, week) = (remaining(14), remaining(15));
    let used = |r: u64| (100.0 - r as f64).clamp(0.0, 100.0);
    let resets = |n| varint_at(plan, n).and_then(|s| DateTime::from_timestamp(s as i64, 0));
    Some(AgentQuota {
        host: host.into(),
        kind: "devin".into(),
        windows: vec![
            QuotaWindow {
                name: "day".into(),
                used_pct: used(day),
                resets_at: resets(17),
            },
            QuotaWindow {
                name: "week".into(),
                used_pct: used(week),
                resets_at: resets(18),
            },
        ],
        plan: plan_name,
        exhausted: day == 0 || week == 0,
        read_at,
    })
}

/// A decoded protobuf field value.
enum Pb<'a> {
    V(u64),
    B(&'a [u8]),
}

fn varint_at(b: &[u8], want: u64) -> Option<u64> {
    match find(b, want)? {
        Pb::V(v) => Some(v),
        _ => None,
    }
}

fn bytes_at(b: &[u8], want: u64) -> Option<&[u8]> {
    match find(b, want)? {
        Pb::B(v) => Some(v),
        _ => None,
    }
}

/// Field `want`'s value in the protobuf message `b`.
fn find<'a>(b: &'a [u8], want: u64) -> Option<Pb<'a>> {
    let mut at = 0;
    while at < b.len() {
        let tag = varint(b, &mut at)?;
        let (num, wire) = (tag >> 3, tag & 7);
        match wire {
            0 => {
                let v = varint(b, &mut at)?;
                if num == want {
                    return Some(Pb::V(v));
                }
            }
            2 => {
                let n = varint(b, &mut at)? as usize;
                let end = at.checked_add(n)?;
                let s = b.get(at..end)?;
                if num == want {
                    return Some(Pb::B(s));
                }
                at = end;
            }
            1 | 5 => {
                at = at.checked_add(if wire == 1 { 8 } else { 4 })?;
                if at > b.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0;
    for i in 0..10 {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= ((byte & 0x7f) as u64) << (7 * i);
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// Standard base64, padding optional; no crate for a few lines.
fn b64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() == 1 {
            return None;
        }
        let n = chunk
            .iter()
            .try_fold(0u32, |n, &c| Some((n << 6) | val(c)? as u32))?
            << (6 * (4 - chunk.len()));
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

// ---------- the statusline hook ----------

/// Set on the command `hook statusline --line` wraps: a `hook statusline` it runs in turn
/// stores nothing and prints no line of its own, so the input is stored once.
const WRAPPED: &str = "AGENT_FLEET_STATUSLINE_WRAPPED";

/// How long the command `hook statusline --line` wraps may take.
const WRAPPED_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 5 });

/// `agent-fleet hook statusline [--line] [-- <cmd>…]`: Claude Code's status line, wrapped. The
/// rate limits it is fed are stored for the host to publish; a wrapped command gets the same
/// stdin and its stdout passes through. With `--line` (a lean claude, #1502) the fleet's own
/// short line shows when there is no command, or it fails or outlasts `WRAPPED_LIMIT`. A status
/// line must never break: every error is swallowed.
/// When `context_window.used_percentage` is at the context-full mark and the process sits in
/// a herdr pane, it also writes an `agent.signal` `context_full`, once per session.
/// `paths` absent (the instance directory could not be made) only mutes the signal write —
/// the limits file and the wrapped command still run.
pub async fn statusline(
    cmd: &[String],
    line: bool,
    paths: Option<&Paths>,
    hub: Option<&str>,
    token_file: Option<&Path>,
    project: &str,
    host: &str,
) {
    let mut input = Vec::new();
    let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut input);
    if std::env::var_os(WRAPPED).is_some() {
        pass_through(&input, cmd);
        return;
    }
    store(&input, paths, hub, token_file, project, host).await;
    if !line {
        pass_through(&input, cmd);
        return;
    }
    let out = shown(&input, cmd, chrono::Local::now()).await;
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(&out);
    // The caller ends with `process::exit`, which flushes nothing.
    let _ = stdout.flush();
}

/// What `--line` prints: the wrapped command's output when it exits 0 in time (nothing too),
/// else the fleet's own line.
async fn shown<Z: TimeZone>(input: &[u8], cmd: &[String], now: DateTime<Z>) -> Vec<u8>
where
    Z::Offset: Display,
{
    if let Some((prog, args)) = cmd.split_first() {
        let mut c = tokio::process::Command::new(prog);
        c.args(args).env(WRAPPED, "1");
        if let Some(out) = crate::kill::limited_filed(c, input, WRAPPED_LIMIT).await {
            return out;
        }
    }
    plain_line(input, now).into_bytes()
}

/// `ctx 42% · 5h 12% (resets 14:00) · week 63% (resets Mon 09:00)`, in `now`'s zone. What
/// claude did not send is left out, never shown as 0%.
fn plain_line<Z: TimeZone>(input: &[u8], now: DateTime<Z>) -> String
where
    Z::Offset: Display,
{
    let v: Value = serde_json::from_slice(input).unwrap_or_default();
    let context = v["context_window"]["used_percentage"]
        .as_f64()
        .map(|p| format!("ctx {p:.0}%"));
    let windows = claude_windows(&v["rate_limits"]).into_iter().map(|w| {
        let reset = w.resets_at.map(|t| {
            let t = t.with_timezone(&now.timezone());
            let today = t.date_naive() == now.date_naive();
            let at = t.format(if today { "%H:%M" } else { "%a %H:%M" });
            format!(" (resets {at})")
        });
        format!("{} {:.0}%{}", w.name, w.used_pct, reset.unwrap_or_default())
    });
    context
        .into_iter()
        .chain(windows)
        .collect::<Vec<_>>()
        .join(" · ")
}

async fn store(
    input: &[u8],
    paths: Option<&Paths>,
    hub: Option<&str>,
    token_file: Option<&Path>,
    project: &str,
    host: &str,
) {
    if let Some(file) = claude_file_from_env() {
        store_limits(input, &file);
    }
    if let (Ok(v), Some(paths)) = (serde_json::from_slice::<Value>(input), paths) {
        crate::signal::context_full(paths, hub, token_file, project, host, &v).await;
        // The host's rotation trigger reads the context size off this file rather than asking
        // claude, so every run drops it — one local socket lookup, capped like every hook write.
        if crate::rotate::context_tokens(&v).is_some()
            && let Ok(Some((agent, _))) =
                tokio::time::timeout(Duration::from_secs(1), crate::signal::who(host)).await
        {
            crate::rotate::store_context(&paths.dir, &agent, &v);
        }
    }
}

/// The wrapped command, its stdout this process's own.
fn pass_through(input: &[u8], cmd: &[String]) {
    let Some((prog, args)) = cmd.split_first() else {
        return;
    };
    let Ok(mut child) = std::process::Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::inherit())
        .spawn()
    else {
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let _ = child.wait();
}

/// What a status line fed `input` stores in `file`: its `rate_limits` with `read_at` stamped.
fn store_limits(input: &[u8], file: &Path) {
    let Ok(v) = serde_json::from_slice::<Value>(input) else {
        return;
    };
    let Some(limits) = v.get("rate_limits").filter(|l| l.is_object()) else {
        return;
    };
    let body = json!({ "read_at": Utc::now(), "rate_limits": limits }).to_string();
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = file.with_extension("tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(toml: &str) -> crate::fleet_config::Profile {
        toml::from_str(toml).unwrap()
    }

    #[test]
    fn a_key_is_asked_about_only_for_a_program_pointed_at_openrouter() {
        let claude = |url: &str| {
            profile(&format!(
                "kind = \"claude\"\nenv = {{ ANTHROPIC_BASE_URL = \"{url}\" }}\nenv_file = {{ ANTHROPIC_AUTH_TOKEN = \"~/k\" }}"
            ))
        };
        let codex = |url: &str| {
            profile(&format!(
                "kind = \"codex\"\nargs = [\"-c\", \"model_provider=or\", \"-c\", 'model_providers.or.base_url=\"{url}\"', \"-c\", \"model_providers.or.env_key=K\"]\nenv_file = {{ K = \"~/k\" }}"
            ))
        };
        let there = "https://openrouter.ai/api";
        assert_eq!(
            openrouter_var(&claude(there)).as_deref(),
            Some("ANTHROPIC_AUTH_TOKEN")
        );
        assert_eq!(openrouter_var(&codex(there)).as_deref(), Some("K"));
        for elsewhere in [
            "https://api.example.test/anthropic",
            "http://openrouter.ai/api",
            "https://openrouter.ai.example.test/api",
        ] {
            assert_eq!(openrouter_var(&claude(elsewhere)), None, "{elsewhere}");
            assert_eq!(openrouter_var(&codex(elsewhere)), None, "{elsewhere}");
        }
    }

    #[test]
    fn a_key_answer_reads_as_money_left_no_limit_or_no_credit() {
        let at = Utc::now();
        let read = |status, body: &str| openrouter_quota("h", "key@~/k", status, body, at);
        let capped = |limit: f64, left: f64| {
            let body = json!({ "data": { "label": "sk-or-v1-inv...ted", "limit": limit,
                "limit_remaining": left } });
            read(200, &body.to_string()).unwrap()
        };
        let q = capped(20.0, 5.0);
        assert_eq!(
            (q.plan.as_deref(), q.exhausted),
            (Some("$5.00 left"), false)
        );
        assert_eq!(
            (q.windows[0].name.as_str(), q.windows[0].used_pct),
            ("credit", 75.0)
        );
        for q in [capped(20.0, 0.0), capped(20.0, -1.0), capped(0.0, 0.0)] {
            assert_eq!(q.windows[0].used_pct, 100.0);
            assert!(q.exhausted);
        }
        let q = read(200, r#"{"data":{"limit":null,"limit_remaining":null}}"#).unwrap();
        assert_eq!(
            (q.plan.as_deref(), q.exhausted),
            (Some("no limit set"), false)
        );
        assert!(q.windows.is_empty());
        assert!(read(402, "").unwrap().exhausted);
        for (status, body) in [(401, "{}"), (500, ""), (200, "{}"), (200, "<html>")] {
            assert_eq!(read(status, body), None, "{status} {body}");
        }
    }

    /// A local stand-in for the provider: the request is what a balance read sends, and a
    /// redirect takes the key nowhere.
    #[tokio::test]
    async fn a_balance_read_sends_the_key_to_the_one_address() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let ok = r#"{"data":{"limit":null}}"#;
            let answers = [
                format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{ok}", ok.len()),
                "HTTP/1.1 302 Found\r\nlocation: /elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
            ];
            let mut seen = Vec::new();
            for answer in answers {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut got = vec![0; 4096];
                let n = s.read(&mut got).await.unwrap();
                seen.push(String::from_utf8_lossy(&got[..n]).to_lowercase());
                s.write_all(answer.as_bytes()).await.unwrap();
            }
            seen
        });
        let q = openrouter_balance(&base, "h", "key@~/k", "invented-key").await;
        assert_eq!(q.unwrap().plan.as_deref(), Some("no limit set"));
        let e = openrouter_balance(&base, "h", "key@~/k", "invented-key")
            .await
            .unwrap_err();
        assert!(e.contains("302") && !e.contains("invented"), "{e}");
        let seen = server.await.unwrap();
        for request in &seen {
            assert!(request.starts_with("get /api/v1/key http/1.1"), "{request}");
            assert!(
                request.contains("authorization: bearer invented-key"),
                "{request}"
            );
        }
    }

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }

    fn b64e(bytes: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in bytes.chunks(3) {
            let n = c.iter().fold(0u32, |n, &b| (n << 8) | b as u32) << (8 * (3 - c.len()));
            for i in 0..=c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
            s.extend(std::iter::repeat_n('=', 3 - c.len()));
        }
        s
    }

    #[test]
    fn codex_reads_the_last_token_count() {
        let line = |payload: Value| {
            json!({ "timestamp": "2026-10-17T10:00:00Z", "type": "event_msg", "payload": payload })
                .to_string()
        };
        let limits = json!({
            "primary": { "used_percent": 45.0, "window_minutes": 300, "resets_at": 1_800_000_000 },
            "secondary": { "used_percent": 8.0, "window_minutes": 10080, "resets_at": 1_800_500_000 },
            "plan_type": "Pro",
            "rate_limit_reached_type": null,
        });
        let tail = [
            line(json!({ "type": "other" })),
            line(json!({ "type": "token_count", "rate_limits": limits })),
            line(json!({ "type": "turn_context" })),
            "not json".into(),
        ]
        .join("\n");
        let q = codex_tail("h", &tail).unwrap();
        assert_eq!(q.kind, "codex");
        assert_eq!(q.plan.as_deref(), Some("Pro"));
        assert!(!q.exhausted);
        assert_eq!(q.read_at.to_rfc3339(), "2026-10-17T10:00:00+00:00");
        assert_eq!(
            q.windows
                .iter()
                .map(|w| (w.name.as_str(), w.used_pct as u32, w.resets_at.is_some()))
                .collect::<Vec<_>>(),
            [("5h", 45, true), ("week", 8, true)]
        );
    }

    #[test]
    fn codex_exhausted_and_window_names() {
        let line = |mins: u64, reached: Value| {
            json!({ "timestamp": "2026-10-17T10:00:00Z", "type": "event_msg", "payload": {
                "type": "token_count", "rate_limits": {
                    "primary": { "used_percent": 100, "window_minutes": mins },
                    "plan_type": "plus", "rate_limit_reached_type": reached } } })
            .to_string()
        };
        let q = codex_tail("h", &line(1440, json!("primary"))).unwrap();
        assert_eq!(q.windows[0].name, "day");
        assert!(q.exhausted);
        let q = codex_tail("h", &line(90, Value::Null)).unwrap();
        assert_eq!(q.windows[0].name, "90m");
        assert!(!q.exhausted);
        assert!(codex_tail("h", "{\"type\":\"x\"}\n").is_none());
    }

    #[test]
    fn codex_skips_a_big_file_to_its_tail() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        let f = sessions.join("2026").join("10").join("s.jsonl");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        let mut big = "x".repeat(300 * 1024) + "\n";
        big += &json!({ "timestamp": "2026-10-17T10:00:00Z", "type": "event_msg", "payload": {
            "type": "token_count", "rate_limits": {
                "primary": { "used_percent": 3, "window_minutes": 300 },
                "plan_type": "free", "rate_limit_reached_type": null } } })
        .to_string();
        std::fs::write(&f, big).unwrap();
        let q = codex("h", &sessions).unwrap();
        assert_eq!(q.plan.as_deref(), Some("free"));
        assert_eq!(q.windows[0].used_pct, 3.0);
    }

    #[test]
    fn claude_reads_the_statusline_file() {
        let stored = json!({ "read_at": "2026-10-17T10:00:00Z", "rate_limits": {
            "five_hour": { "used_percentage": 45.0, "resets_at": "2026-10-17T22:10:00Z" },
            "seven_day": { "used_percentage": 8, "resets_at": 1_800_500_000 } } })
        .to_string();
        let q = claude_account_quota("h", "claude", &stored).unwrap();
        assert_eq!(q.kind, "claude");
        assert!(!q.exhausted);
        assert_eq!(
            q.windows
                .iter()
                .map(|w| (w.name.as_str(), w.used_pct as u32))
                .collect::<Vec<_>>(),
            [("5h", 45), ("week", 8)]
        );
        assert_eq!(
            q.windows[0].resets_at.unwrap().to_rfc3339(),
            "2026-10-17T22:10:00+00:00"
        );
        let full = stored.replace("45.0", "100");
        assert!(
            claude_account_quota("h", "claude", &full)
                .unwrap()
                .exhausted
        );
        // No rate_limits key: an API-key user has no quota to report.
        assert!(claude_account_quota("h", "claude", "{\"read_at\":1}").is_none());
    }

    #[test]
    fn a_separate_claude_accounts_quota_event_names_that_account() {
        let stored = r#"{"read_at":"2026-10-17T10:00:00Z","rate_limits":{"five_hour":{"used_percentage":45.0}}}"#;
        let q = claude_account_quota("h", "claude@~/.claude-work", stored).unwrap();
        assert_eq!(q.kind, "claude@~/.claude-work");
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
        let q = agy_output("h", &out, read_at).unwrap();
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
        let q = agy_output(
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
        let q = agy_output("h", &err, read_at).unwrap();
        assert!(
            q.exhausted && q.windows.is_empty(),
            "the JSON login failure is a logged-out report"
        );
        assert!(agy_output("h", "{}", read_at).is_none());

        // Older builds carry only the TSV rendering, not the structured command object.
        let old = json!({
            "status": "SUCCESS",
            "response": "Gemini Models\tWeekly Limit Remaining\t43%\t2027-01-03T09:28:03Z\nGemini Models\tFive Hour Limit Remaining\t100%\t1970-01-01T00:00:00Z\nClaude and GPT models\tFive Hour Limit Remaining\t0%\t2027-01-01T12:00:00Z\n"
        })
        .to_string();
        let q = agy_output("h", &old, read_at).unwrap();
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

    #[test]
    fn devin_walks_the_protobuf() {
        let mut inner = Vec::new();
        // field 1: {2: "Pro"} — the plan name
        let mut sub = Vec::new();
        varint(2 << 3 | 2, &mut sub);
        varint(3, &mut sub);
        sub.extend(b"Pro");
        varint(1 << 3 | 2, &mut inner);
        varint(sub.len() as u64, &mut inner);
        inner.extend(&sub);
        for (n, v) in [
            (14, 30),             // daily remaining %
            (15, 80),             // weekly remaining %
            (16, (-5i64) as u64), // overage micros: a negative int64, 10-byte varint
            (17, 1_800_000_000),
            (18, 1_800_500_000),
        ] {
            varint(n << 3, &mut inner);
            varint(v, &mut inner);
        }
        let mut msg = Vec::new();
        varint(13 << 3 | 2, &mut msg);
        varint(inner.len() as u64, &mut msg);
        msg.extend(&inner);
        let file = json!({ "version": 1, "identity_digest": "x",
            "fetched_at_secs": 1_799_000_000, "payload": b64e(&msg) })
        .to_string();
        let q = devin_quota("h", &file).unwrap();
        assert_eq!(q.kind, "devin");
        assert!(!q.exhausted);
        assert_eq!(q.plan.as_deref(), Some("Pro"));
        assert_eq!(
            q.read_at,
            DateTime::from_timestamp(1_799_000_000, 0).unwrap()
        );
        assert_eq!(
            q.windows
                .iter()
                .map(|w| (w.name.as_str(), w.used_pct as u32, w.resets_at.is_some()))
                .collect::<Vec<_>>(),
            [("day", 70, true), ("week", 20, true)]
        );
    }

    #[test]
    fn devin_an_absent_remaining_percent_is_exhausted() {
        let mut inner = Vec::new();
        varint(15 << 3, &mut inner);
        varint(50, &mut inner); // only the weekly field is present
        let mut msg = Vec::new();
        varint(13 << 3 | 2, &mut msg);
        varint(inner.len() as u64, &mut msg);
        msg.extend(&inner);
        let file = json!({ "fetched_at_secs": 1, "payload": b64e(&msg) }).to_string();
        let q = devin_quota("h", &file).unwrap();
        assert!(q.exhausted, "no daily field = 0 remaining");
        assert_eq!(q.windows[0].used_pct, 100.0);
        assert_eq!(q.windows[1].used_pct, 50.0);
        assert_eq!(q.plan, None);
    }

    #[tokio::test]
    async fn the_wrapped_statusline_runs_without_instance_paths() {
        // The instance directory failing to exist must not mute the status line itself:
        // the wrapped command still gets the stdin and runs.
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let cmd = vec!["sh".into(), "-c".into(), format!("cat > {}", out.display())];
        let input = br#"{"session_id":"s1","context_window":{"used_percentage":10}}"#;
        store(input, None, None, None, "p", "h").await;
        pass_through(input, &cmd);
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            r#"{"session_id":"s1","context_window":{"used_percentage":10}}"#
        );
    }

    fn noon() -> DateTime<Utc> {
        // A Monday.
        DateTime::parse_from_rfc3339("2026-10-19T12:00:00Z")
            .unwrap()
            .into()
    }

    #[test]
    fn the_plain_line_names_only_what_claude_sent() {
        let at = |s: &str| {
            DateTime::parse_from_rfc3339(s)
                .unwrap()
                .timestamp()
                .to_string()
        };
        let line = |v: Value| plain_line(v.to_string().as_bytes(), noon());
        let five = json!({ "used_percentage": 12.4, "resets_at": at("2026-10-19T14:00:00Z").parse::<i64>().unwrap() });
        let week = json!({ "used_percentage": 63, "resets_at": "2026-10-23T09:00:00Z" });
        assert_eq!(
            line(json!({ "context_window": { "used_percentage": 42 },
                "rate_limits": { "five_hour": five, "seven_day": week } })),
            "ctx 42% · 5h 12% (resets 14:00) · week 63% (resets Fri 09:00)"
        );
        assert_eq!(
            line(json!({ "context_window": { "used_percentage": null },
                "rate_limits": { "seven_day": week } })),
            "week 63% (resets Fri 09:00)"
        );
        assert_eq!(
            line(json!({ "context_window": { "used_percentage": 3 },
                "rate_limits": { "five_hour": { "used_percentage": 0 } } })),
            "ctx 3% · 5h 0%"
        );
        assert_eq!(line(json!({})), "");
        assert_eq!(plain_line(b"not json", noon()), "");
    }

    #[tokio::test]
    async fn the_line_is_the_commands_own_unless_it_fails_or_hangs() {
        let input = br#"{"context_window":{"used_percentage":42}}"#;
        let sh = |c: &str| vec!["/bin/sh".to_string(), "-c".into(), c.into()];
        let run =
            async |cmd: Vec<String>| String::from_utf8(shown(input, &cmd, noon()).await).unwrap();
        assert_eq!(run(Vec::new()).await, "ctx 42%");
        assert_eq!(run(sh("cat")).await.as_bytes(), input);
        assert_eq!(run(sh("echo own")).await, "own\n");
        assert_eq!(run(sh("true")).await, "", "a silent command stays silent");
        assert_eq!(run(sh(&format!("printf %s \"${WRAPPED}\""))).await, "1");
        assert_eq!(run(sh("echo half; exit 3")).await, "ctx 42%");
        assert_eq!(run(sh("/no/such/statusline")).await, "ctx 42%");
        assert_eq!(run(vec!["/no/such/shell".into()]).await, "ctx 42%");

        // A child left holding stdout does not hold the line.
        let t = std::time::Instant::now();
        assert_eq!(run(sh("sleep 3 & echo own")).await, "own\n");
        assert!(t.elapsed() < WRAPPED_LIMIT, "{:?}", t.elapsed());

        // A hang is cut off, its children with it.
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("late");
        let hang = format!("(sleep 3; touch {}) & sleep 30", mark.display());
        let t = std::time::Instant::now();
        assert_eq!(run(sh(&hang)).await, "ctx 42%");
        assert!(t.elapsed() < std::time::Duration::from_secs(20));
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        assert!(!mark.exists(), "the group was killed");
    }

    #[test]
    fn b64_decodes_what_it_encoded() {
        let bytes: Vec<u8> = (0..=255u8).collect();
        assert_eq!(b64(&b64e(&bytes)).unwrap(), bytes);
        assert_eq!(b64("aGk").unwrap(), b"hi");
        assert_eq!(b64("aGk=").unwrap(), b"hi");
        assert!(b64("!bad").is_none());
        assert!(b64("a").is_none());
    }

    #[test]
    fn changed_ignores_read_at() {
        let now = Utc::now();
        let q = AgentQuota {
            host: "h".into(),
            kind: "claude".into(),
            windows: vec![],
            plan: None,
            exhausted: false,
            read_at: now,
        };
        let mut later = q.clone();
        later.read_at = now + chrono::Duration::minutes(1);
        assert!(!changed(&q, &later));
        later.exhausted = true;
        assert!(changed(&q, &later));
    }

    #[test]
    fn the_stock_claude_read_takes_unclaimed_account_files_and_never_a_claimed_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, age: u64| {
            let p = dir.path().join(name);
            let f = std::fs::File::create(&p).unwrap();
            f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age))
                .unwrap();
            p
        };
        let stock = file("claude-rate-limits.json", 30);
        let claimed = file("claude-rate-limits-00000000000000aa.json", 0);
        file("claude-rate-limits.json.tmp", 0);
        assert_eq!(
            newest_unclaimed_claude(dir.path(), Some(&[claimed.clone(), stock.clone()])),
            Some(stock.clone()),
            "a profile naming the stock dir does not take the stock file away"
        );
        let inherited = file("claude-rate-limits-00000000000000bb.json", 10);
        assert_eq!(
            newest_unclaimed_claude(dir.path(), Some(&[claimed])),
            Some(inherited),
            "a dir no profile names still counts for the stock key"
        );
        assert_eq!(
            newest_unclaimed_claude(dir.path(), None),
            Some(stock),
            "unreadable profiles: no account file may pass for stock"
        );
    }

    #[test]
    fn the_hooks_file_follows_the_config_dir_it_inherited() {
        let home = Path::new("/home/x");
        let stock = claude_file();
        for unset in [None, Some("".into()), Some("/home/x/.claude".into())] {
            assert_eq!(claude_file_for_env(unset, home), stock);
        }
        assert_eq!(
            claude_file_for_env(Some("/home/x/.claude-work".into()), home),
            claude_file_for(Path::new("/home/x/.claude-work"), home)
        );
    }

    #[test]
    fn each_claude_config_dir_gets_its_own_statusline_store() {
        let home = Path::new("/home/x");
        let stock = claude_file().unwrap();
        let work = claude_file_for(Path::new("/home/x/.claude-work"), home).unwrap();
        assert_ne!(stock, work);
        assert_eq!(
            claude_file_for(Path::new("/home/x/.claude"), home).unwrap(),
            stock,
            "the stock config dir keeps the original file"
        );
        assert_eq!(
            work,
            claude_file_for(Path::new("/home/x/.claude-work"), home).unwrap(),
            "one account one file"
        );
        assert_ne!(
            work,
            claude_file_for(Path::new("/home/x/.claude-other"), home).unwrap(),
            "another account another file"
        );
    }

    #[test]
    fn the_statusline_store_is_silent_when_there_is_nothing_to_store() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("claude-rate-limits.json");
        store_limits(b"not json", &file);
        store_limits(br#"{"model":"x"}"#, &file);
        assert!(!file.exists());
        store_limits(
            br#"{"rate_limits":{"five_hour":{"used_percentage":7}}}"#,
            &file,
        );
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(stored["rate_limits"]["five_hour"]["used_percentage"], 7);
        assert!(stored["read_at"].is_string());
    }
}
