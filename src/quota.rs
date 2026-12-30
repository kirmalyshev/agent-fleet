//! The files a program's quota is read from: the newest one the program writes itself
//! (`from_file`), and those `agent-fleet hook statusline` keeps current for claude. What stands in
//! a program's own file is read in `src/program/<kind>.rs`, a key's balance in `provider.rs`.

use std::fmt::Display;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};

use crate::client::Paths;
use crate::event::{AgentQuota, QuotaWindow};
use crate::program::account::{QuotaFile, ts};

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
    claude_file_for_env(
        std::env::var_os("CLAUDE_CONFIG_DIR"),
        &crate::tmpdir::home()?,
    )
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

/// A program's quota is published when two reads differ in anything but `read_at`.
pub fn changed(a: &AgentQuota, b: &AgentQuota) -> bool {
    a.host != b.host
        || a.kind != b.kind
        || a.windows != b.windows
        || a.plan != b.plan
        || a.exhausted != b.exhausted
}

/// The quota the program's own newest file under `dir` reports.
pub(crate) fn from_file(host: &str, dir: &Path, file: &QuotaFile) -> Option<AgentQuota> {
    let (prefix, ext) = file.name;
    let path = newest(dir, prefix, ext)?;
    let text = match file.last {
        Some(max) => tail(&path, max)?,
        None => std::fs::read_to_string(path).ok()?,
    };
    (file.read)(host, &text)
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
        if let Ok(Some((agent, _))) =
            tokio::time::timeout(Duration::from_secs(1), crate::signal::who(host)).await
        {
            crate::rotate::store_context(&paths.dir, &agent, &v);
            crate::context_snapshot::store_session(&paths.dir, &agent, &v, program_above);
        }
    }
}

/// The nearest agent program above this process: the one whose status line this is.
fn program_above() -> Option<u32> {
    nearest_program(&crate::scan::Procs::read(), std::process::id())
}

fn nearest_program(procs: &crate::scan::Procs, mut pid: u32) -> Option<u32> {
    for _ in 0..16 {
        pid = procs.0.get(&pid)?.ppid;
        if crate::program::Program::of_process(&procs.0.get(&pid)?.name).is_some() {
            return Some(pid);
        }
    }
    None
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
    use crate::program::{Program, account::Quota};

    #[test]
    fn the_status_line_s_program_is_the_nearest_agent_above_it() {
        let proc = |ppid, name: &str| crate::platform::Proc {
            ppid,
            name: name.into(),
            cpu_ms: 0,
            rss_kb: 0,
            cwd: None,
            deleted: false,
            args: None,
            started: None,
            start: None,
            pgid: None,
            sid: None,
            zombie: false,
            service: None,
        };
        let claude = crate::program::all()[0].process;
        // The pane's program (2), a shell of its own, a second one it started (4), its hook.
        let procs = crate::scan::Procs(
            [
                (2, proc(1, claude)),
                (3, proc(2, "sh")),
                (4, proc(3, claude)),
                (5, proc(4, "sh")),
                (6, proc(5, "agent-fleet")),
                (7, proc(2, "agent-fleet")),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(nearest_program(&procs, 6), Some(4));
        assert_eq!(nearest_program(&procs, 7), Some(2));
        assert_eq!(nearest_program(&procs, 2), None);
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
        let Quota::File(file) = &Program::of("codex").unwrap().account.quota else {
            panic!("codex writes its quota to a file");
        };
        let q = from_file("h", &sessions, file).unwrap();
        assert_eq!(q.plan.as_deref(), Some("free"));
        assert_eq!(q.windows[0].used_pct, 3.0);
    }

    /// The report in tests/fixtures/quota (#2876): a status line that sent its week alone.
    #[test]
    fn claude_reads_the_windows_of_the_kept_report() {
        let file =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/quota/claude-week.json");
        let q = claude("h", &file).unwrap();
        let names: Vec<_> = q.windows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["week"]);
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
