//! What the files of `/proc` say, and the XDG data folder. Pure.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use super::{Glance, Memory};

/// `/proc/<pid>/stat` → (ppid, utime + stime + cutime + cstime ticks, rss pages,
/// starttime ticks since boot, pgrp).
pub fn parse_stat(s: &str) -> Option<(u32, u64, u64, u64, u32, u32)> {
    // The command name may hold spaces and parens; the fields after the last `)` do not.
    let f: Vec<&str> = s[s.rfind(')')? + 1..].split_whitespace().collect();
    let n = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some((
        n(1)? as u32,
        n(11)? + n(12)? + n(13)? + n(14)?,
        n(21)?,
        n(19)?,
        n(2)? as u32,
        n(3)? as u32,
    ))
}

/// `/proc/<pid>/stat` → the foreground process group of the process's terminal (`tpgid`, -1
/// without one).
pub fn parse_tpgid(s: &str) -> Option<u32> {
    let f = s[s.rfind(')')? + 1..].split_whitespace().nth(5)?;
    f.parse::<u32>().ok().filter(|&g| g > 0)
}

/// Whether `/proc/<pid>/stat` says STAT Z (the state is the first field after the command).
pub fn stat_zombie(s: &str) -> bool {
    s.rfind(')')
        .is_some_and(|i| s[i + 1..].split_whitespace().next() == Some("Z"))
}

/// `/proc/stat`'s `btime` line: the epoch second the machine booted.
pub fn parse_btime(s: &str) -> Option<i64> {
    s.lines()
        .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
}

/// The systemd unit a `/proc/<pid>/cgroup` file proves owns the process: the leaf of its
/// systemd hierarchy path when it is a `*.service` unit (a `*.scope` leaf — a login
/// session, a tmux or herdr pane — a slice, or the root, is no service). cgroup v2's
/// `0::` line and v1's `name=systemd` line carry the unit; other v1 controllers don't.
pub fn service_unit(cgroup: &str) -> Option<String> {
    cgroup.lines().find_map(|l| {
        let mut f = l.splitn(3, ':');
        let (ctrls, path) = (f.nth(1)?, f.next()?);
        if !ctrls.is_empty() && !ctrls.split(',').any(|c| c == "name=systemd") {
            return None;
        }
        let leaf = path.rsplit('/').next()?;
        leaf.ends_with(".service").then(|| leaf.to_string())
    })
}

/// `unit`, unless it is the scanning process's own (`own`): whatever unit `agent-fleet`
/// itself runs in — the host's service, a hub or tick job — never exempts a process
/// from the proofs; a leftover reparented into it stays provable.
pub fn unless_own(unit: Option<String>, own: Option<&str>) -> Option<String> {
    unit.filter(|u| own != Some(u.as_str()))
}

/// `/proc/<pid>/stat` → name, state and parent: `pid (comm) state ppid …`; a comm may hold spaces
/// and parentheses.
pub(super) fn parse_glance(stat: &str) -> Option<Glance> {
    let (head, tail) = stat.rsplit_once(')')?;
    let mut f = tail.split_whitespace();
    Some(Glance {
        name: head.split_once('(')?.1.to_string(),
        zombie: f.next()? == "Z",
        ppid: f.next()?.parse().ok()?,
    })
}

/// `/proc/pressure/memory`: the percent of the last minute in which some task waited.
pub fn parse_waiting(s: &str) -> Option<f64> {
    let some = s.lines().find_map(|l| l.strip_prefix("some "))?;
    let avg = some.split(' ').find_map(|f| f.strip_prefix("avg60="))?;
    avg.parse().ok()
}

/// `/proc/<pid>/status`: the bytes that are this process' own, in memory and swapped. What it
/// shares with others is left out, or a program of many processes would count it many times. A
/// kernel thread has none.
pub fn parse_held(s: &str) -> u64 {
    s.lines()
        .filter_map(|l| l.strip_prefix("RssAnon:").or(l.strip_prefix("VmSwap:")))
        .filter_map(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .sum()
}

/// `/proc/meminfo` in bytes.
/// `MemAvailable` is the free measure that matters; without it fall back to the older
/// free+buffers+cached approximation.
pub fn parse_meminfo(s: &str) -> Option<Memory> {
    let (mut total, mut available) = (None, None);
    let (mut free, mut buffers, mut cached) = (0, 0, 0);
    let (mut swap_total, mut swap_free) = (None, None);
    for line in s.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next().map(|k| k.trim_end_matches(':')) else {
            continue;
        };
        let Some(kb) = parts.next().and_then(|n| n.parse::<u64>().ok()) else {
            continue;
        };
        let bytes = kb * 1024;
        match key {
            "MemTotal" => total = Some(bytes),
            "MemAvailable" => available = Some(bytes),
            "MemFree" => free = bytes,
            "Buffers" => buffers = bytes,
            "Cached" => cached = bytes,
            "SwapTotal" => swap_total = Some(bytes),
            "SwapFree" => swap_free = Some(bytes),
            _ => {}
        }
    }
    let total = total?;
    let avail = available.unwrap_or(free + buffers + cached);
    let swap_total = swap_total.unwrap_or(0);
    let swap_used = swap_total.saturating_sub(swap_free.unwrap_or(0));
    Some(Memory {
        used: total.saturating_sub(avail),
        total,
        swap_used,
        swap_total,
    })
}

/// The mount points in a `/proc/self/mounts` table; `\040`-style octal escapes decoded.
pub fn parse_mounts(table: &str) -> HashSet<PathBuf> {
    table
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter(|p| *p != "/")
        .map(|p| {
            let b = p.as_bytes();
            let mut out = Vec::with_capacity(b.len());
            let mut i = 0;
            while i < b.len() {
                let oct = b
                    .get(i + 1..i + 4)
                    .filter(|o| o.iter().all(|c| (b'0'..=b'7').contains(c)));
                match oct {
                    Some(o) if b[i] == b'\\' => {
                        out.push(
                            o.iter()
                                .fold(0u8, |a, c| a.wrapping_mul(8).wrapping_add(c - b'0')),
                        );
                        i += 4;
                    }
                    _ => {
                        out.push(b[i]);
                        i += 1;
                    }
                }
            }
            PathBuf::from(String::from_utf8_lossy(&out).into_owned())
        })
        .collect()
}

/// The data folder of the XDG layout: `$XDG_DATA_HOME`, else `~/.local/share`.
pub(super) fn xdg_data_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(x) = env("XDG_DATA_HOME").filter(|x| Path::new(x).is_absolute()) {
        return Some(Path::new(&x).join("agent-fleet"));
    }
    let home = env("HOME").filter(|h| Path::new(h).is_absolute())?;
    Some(Path::new(&home).join(".local/share/agent-fleet"))
}

/// Whether `/proc/net/route` or `/proc/net/ipv6_route` holds an up non-loopback default route
/// (#2351). `None` when neither table was readable.
pub(super) fn has_default_route(ipv4: Option<&str>, ipv6: Option<&str>) -> Option<bool> {
    if ipv4.is_none() && ipv6.is_none() {
        return None;
    }
    let v4 = ipv4.is_some_and(|s| {
        s.lines().skip(1).any(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            cols.len() >= 8
                && cols[0] != "lo"
                && cols[1] == "00000000"
                && cols[7] == "00000000"
                && u32::from_str_radix(cols[3], 16).is_ok_and(|f| f & 1 != 0)
        })
    });
    let v6 = ipv6.is_some_and(|s| {
        s.lines().any(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            cols.len() >= 10
                && cols[9] != "lo"
                && cols[0] == "00000000000000000000000000000000"
                && cols[1] == "00"
                && u32::from_str_radix(cols[8], 16).is_ok_and(|f| f & 1 != 0)
        })
    });
    Some(v4 || v6)
}

/// The user of the socket in `/proc/net/tcp` or `tcp6` whose own end is `from` and other `to`.
pub(crate) fn socket_user(table: &str, from: SocketAddr, to: SocketAddr) -> Option<u32> {
    let is = |hex: &str, a: SocketAddr| {
        socket_end(hex).is_some_and(|end| end == (a.ip().to_canonical(), a.port()))
    };
    table.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        // An ended socket has inode 0 and reads as user 0: it is nobody's.
        let found = f.len() > 9 && f[9] != "0" && is(f[1], from) && is(f[2], to);
        found.then(|| f[7].parse().ok())?
    })
}

/// `0100007F:1F90`: the address in words of the machine's own byte order, then the port.
fn socket_end(hex: &str) -> Option<(IpAddr, u16)> {
    let (ip, port) = hex.split_once(':')?;
    let words = ip.as_bytes().chunks(8).map(|w| {
        let w = u32::from_str_radix(std::str::from_utf8(w).ok()?, 16).ok()?;
        Some(w.to_ne_bytes())
    });
    let bytes = words.collect::<Option<Vec<_>>>()?.concat();
    let ip = match <[u8; 4]>::try_from(bytes.as_slice()) {
        Ok(v4) => IpAddr::from(v4),
        Err(_) => IpAddr::from(<[u8; 16]>::try_from(bytes.as_slice()).ok()?),
    };
    Some((ip.to_canonical(), u16::from_str_radix(port, 16).ok()?))
}

#[cfg(test)]
mod socket_tests {
    use super::socket_user;

    #[test]
    fn a_sockets_user_is_found_by_both_its_ends() {
        // As a little-endian machine writes them: 127.0.0.1, then the same in IPv6 form.
        let row = |a: &str, b: &str, user: u32, inode: u32| {
            format!("   0: {a} {b} 01 00000000:00000000 00:00000000 00000000 {user} 0 {inode} 1\n")
        };
        let v4 = "header\n".to_string()
            + &row("0100007F:9000", "0100007F:1E1E", 1001, 7)
            + &row("0100007F:9001", "0100007F:1E1E", 0, 0);
        let v6 = "header\n".to_string()
            + &row(
                "0000000000000000FFFF00000100007F:9002",
                "0000000000000000FFFF00000100007F:1E1E",
                1002,
                8,
            );
        let end = |port: u16| std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let hub = end(0x1E1E);
        if cfg!(target_endian = "little") {
            assert_eq!(socket_user(&v4, end(0x9000), hub), Some(1001));
            assert_eq!(socket_user(&v6, end(0x9002), hub), Some(1002));
        }
        // The other way round is the hub's own socket, and inode 0 is an ended one.
        assert_eq!(socket_user(&v4, hub, end(0x9000)), None);
        assert_eq!(socket_user(&v4, end(0x9001), hub), None);
    }
}
