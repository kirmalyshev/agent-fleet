//! What `ps`, `lsof`, `launchctl`, `vm_stat` and `sysctl` print.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};

use super::Proc;

/// What `program` prints when it succeeds.
pub(super) fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `ps -axo pid=,ppid=,pgid=,rss=,time=,lstart=,stat=,args=` → pid → Proc (macOS; `ps` reports no
/// cwd). `lstart` is five words (`Sat Nov 15 21:31:45 2025`), `args` the rest, and the
/// name is argv[0]'s basename — which also covers a path with a space in it.
pub fn parse_ps(s: &str) -> HashMap<u32, Proc> {
    s.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let (pid, ppid, pgid, rss_kb) = (
                f.first()?.parse().ok()?,
                f.get(1)?.parse().ok()?,
                f.get(2)?.parse().ok()?,
                f.get(3)?.parse().ok()?,
            );
            let cpu_ms = parse_ps_time(f.get(4)?)?;
            let started = parse_lstart(&f.get(5..10)?.join(" "));
            let zombie = f.get(10)?.starts_with('Z');
            let argv0 = f.get(11)?;
            // macOS gives a path, and a login shell is `-zsh`.
            let name = argv0
                .rsplit('/')
                .next()?
                .trim_start_matches('-')
                .to_string();
            let args = f.get(11..).map(|a| a.join(" ")).filter(|a| !a.is_empty());
            Some((
                pid,
                Proc {
                    start: None,
                    ppid,
                    cpu_ms,
                    rss_kb,
                    name,
                    cwd: None,
                    deleted: false,
                    args,
                    started,
                    pgid: Some(pgid),
                    sid: None,
                    zombie,
                    service: None,
                },
            ))
        })
        .collect()
}

/// The program a file's path names: the outermost app, else the file. `None` for a file called
/// by a version, as Claude Code's is.
pub fn name_of_path(path: &str) -> Option<String> {
    let app = path.split('/').find_map(|part| part.strip_suffix(".app"));
    let name = app.or_else(|| path.rsplit('/').next())?;
    let version = name.starts_with(|c: char| c.is_ascii_digit());
    (!name.is_empty() && !version).then(|| name.to_string())
}

/// `ps` lstart, `Sat Nov 15 21:31:45 2025` in the local zone, → Utc.
pub fn parse_lstart(s: &str) -> Option<DateTime<Utc>> {
    chrono::NaiveDateTime::parse_from_str(s, "%a %b %d %H:%M:%S %Y")
        .ok()?
        .and_local_timezone(chrono::Local)
        .single()
        .map(|t| t.to_utc())
}

/// `ps` TIME, `[[dd-]hh:]mm:ss[.ss]` → milliseconds.
pub fn parse_ps_time(s: &str) -> Option<u64> {
    let (days, s) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let mut f = s.rsplitn(3, ':');
    let sec = f.next()?;
    let min: u64 = f.next()?.parse().ok()?;
    let hour: u64 = f.next().map_or(Ok(0), |h| h.parse()).ok()?;
    let (sec, frac) = sec.split_once('.').unwrap_or((sec, "0"));
    let ms = frac.parse::<u64>().ok()? * 1000 / 10u64.pow(frac.len().min(19) as u32);
    Some(((days * 24 + hour) * 3600 + min * 60 + sec.parse::<u64>().ok()?) * 1000 + ms)
}

/// `launchctl list`'s PID/Status/Label rows → pid → job label; the header and a job not
/// running (pid `-`) have no pid and drop out. `application.*` rows — every GUI app the
/// person runs — and the fleet's own `agent-fleet.*` jobs are no service ownership:
/// the first would exempt every agent, the second must stay provable itself.
pub fn launchd_units(s: &str) -> HashMap<u32, String> {
    s.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let pid: u32 = f.next()?.trim().parse().ok()?;
            f.next()?;
            let label = f.next()?.trim();
            (!label.is_empty()
                && !label.starts_with("application.")
                && !label.starts_with("agent-fleet."))
            .then_some((pid, label.to_string()))
        })
        .collect()
}

/// Every pid `launchctl list` has, whatever its label.
pub fn launchd_pids(s: &str) -> HashSet<u32> {
    s.lines()
        .filter_map(|l| l.split('\t').next()?.trim().parse().ok())
        .filter(|&p| p != 0)
        .collect()
}

/// The pids of the jobs `launchctl print <domain>` names: its `services` block has pid, status
/// and label in a line, and 0 for one that does not run. `None`: there is no such block.
pub fn launchd_domain_pids(s: &str) -> Option<HashSet<u32>> {
    let mut lines = s.lines().map(str::trim);
    lines.find(|l| *l == "services = {")?;
    let mut pids = HashSet::new();
    for l in lines {
        if l == "}" {
            return Some(pids);
        }
        let pid = l.split_whitespace().next();
        let pid = pid.and_then(|p| p.parse::<u32>().ok());
        pids.extend(pid.filter(|&p| p != 0));
    }
    None
}

pub(super) fn ps_argv(pid: u32) -> Vec<String> {
    std::process::Command::new("ps")
        .args(["-ww", "-p", &pid.to_string(), "-o", "args="])
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// One `ps` for all of `pids`, as one per pid would age the table a caller then signals from.
/// Each column has its own `-o`, the portable spelling: POSIX reads what follows a `=` as that
/// column's header. Linux runs it too in the test, so both systems' `ps` answers it.
pub fn ps_argvs(pids: &[u32]) -> Vec<(u32, Vec<String>)> {
    if pids.is_empty() {
        return Vec::new();
    }
    let list: Vec<String> = pids.iter().map(u32::to_string).collect();
    std::process::Command::new("ps")
        .args(["-ww", "-o", "pid=", "-o", "args=", "-p", &list.join(",")])
        .output()
        .map(|o| parse_argvs(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

pub fn parse_argvs(s: &str) -> Vec<(u32, Vec<String>)> {
    s.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            Some((pid, words.map(str::to_string).collect()))
        })
        .collect()
}

/// `lsof` by absolute path: a supervisor's PATH (launchd's default) lacks `/usr/sbin`, where
/// macOS keeps it.
pub fn lsof_path() -> &'static str {
    pick_lsof(|p| Path::new(p).exists())
}

pub fn pick_lsof(exists: impl Fn(&str) -> bool) -> &'static str {
    ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .into_iter()
        .find(|p| exists(p))
        .unwrap_or("lsof")
}

pub(super) fn lsof_cwd(pid: u32) -> Option<String> {
    lsof_name(pid, "cwd")
}

/// What `pid` has as its stdin.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn lsof_stdin(pid: u32) -> Option<String> {
    lsof_name(pid, "0")
}

fn lsof_name(pid: u32, fd: &str) -> Option<String> {
    let out = std::process::Command::new(lsof_path())
        .args(["-a", "-p", &pid.to_string(), "-d", fd, "-Fn"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix('n').map(str::to_string))
}

/// `vm_stat` as bytes in use: active + wired + compressed pages. Free, inactive and speculative
/// pages are cheaply reclaimable and do not count as used here.
pub fn parse_vm_stat(s: &str) -> Option<u64> {
    let page = s.lines().next().and_then(|l| {
        let start = l.find("page size of ")? + "page size of ".len();
        l[start..].split_whitespace().next()?.parse::<u64>().ok()
    })?;
    let mut pages = std::collections::BTreeMap::new();
    for line in s.lines().skip(1) {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if let Ok(n) = value.trim().trim_end_matches('.').parse::<u64>() {
            pages.insert(key.trim().to_string(), n);
        }
    }
    let get = |k: &str| pages.get(k).copied().unwrap_or(0);
    Some(
        (get("Pages active") + get("Pages wired down") + get("Pages occupied by compressor"))
            * page,
    )
}

/// What `program` prints, when it ends well within `within`; a hung one is ended.
pub fn output_within(program: &str, args: &[&str], within: std::time::Duration) -> Option<String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let until = std::time::Instant::now() + within;
    while child.try_wait().ok()?.is_none() {
        if std::time::Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // A few lines: what `program` wrote waits in the pipe.
    let out = child.wait_with_output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `pmset -g batt`: `Now drawing from 'Battery Power'`, then the internal battery's line with
/// its charge. A machine without one has no such line.
pub fn parse_pmset(s: &str) -> Option<super::Power> {
    let on_battery = s.lines().next()?.contains("'Battery Power'");
    let line = s.lines().find(|l| l.contains("InternalBattery"))?;
    let percent = line
        .split(';')
        .next()?
        .strip_suffix('%')?
        .rsplit(char::is_whitespace)
        .next()?
        .parse()
        .ok()?;
    Some(super::Power {
        on_battery,
        percent,
    })
}

/// Whether `kern.memorystatus_vm_pressure_level` says warn (2) or critical (4), not normal (1).
/// A level that could not be read says nothing.
pub fn pressure_is_high(level: Option<u64>) -> bool {
    level.is_some_and(|l| l >= 2)
}

/// `sysctl -n vm.swapusage` as (used, total) bytes: `total = 2048.00M  used = 512.25M  free =
/// 1535.75M  (encrypted)`. A line without the two numbers proves nothing.
pub fn parse_swapusage(s: &str) -> Option<(u64, u64)> {
    let get = |name: &str| -> Option<u64> {
        let v = s.split(&format!("{name} = ")).nth(1)?;
        let token = v.split_whitespace().next()?;
        let (n, unit) = token.split_at(token.len().checked_sub(1)?);
        let n: f64 = n.parse().ok()?;
        let mult: f64 = match unit {
            "K" => 1e3,
            "M" => 1e6,
            "G" => 1e9,
            "T" => 1e12,
            _ => return None,
        };
        Some((n * mult) as u64)
    };
    Some((get("used")?, get("total")?))
}

/// Whether `netstat -rn` (BSD/macOS) holds an up non-loopback default route (#2351).
pub(super) fn has_default_route(netstat: &str) -> bool {
    netstat.lines().any(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        cols.len() >= 4
            && cols[0] == "default"
            && cols[2].contains('U')
            && !cols[3].starts_with("lo")
    })
}
