//! `agent-fleet top`: what each agent's process tree holds on this host, by kind (#245).
//! Read from the live process table; nothing goes on the wire.

use crate::scan::{Attrib, Procs};
use crate::state::State;
use std::collections::BTreeMap;
use std::fmt::Write;

/// What a process is for. The order of the checks in `kind` decides a tie: `cargo test` is a
/// test run, not a build.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Agent,
    /// An MCP server, by the name its command line gives.
    Mcp(String),
    Browser,
    DevServer,
    Test,
    Build,
    Other,
}

impl Kind {
    fn label(&self) -> String {
        match self {
            Kind::Agent => "agent cli".into(),
            Kind::Mcp(n) => format!("mcp {n}"),
            Kind::Browser => "browser".into(),
            Kind::DevServer => "dev server".into(),
            Kind::Test => "tests".into(),
            Kind::Build => "build".into(),
            Kind::Other => "other".into(),
        }
    }
}

/// The kind of a process, from its name and argv.
pub fn kind(name: &str, args: Option<&str>) -> Kind {
    let line = args.unwrap_or(name).to_lowercase();
    let has = |ws: &[&str]| ws.iter().any(|w| line.contains(w));
    if matches!(name, "claude" | "codex" | "devin") {
        return Kind::Agent;
    }
    // A flag such as `--mcp-config` names no server.
    if let Some(tok) = line
        .split_whitespace()
        .find(|t| t.contains("mcp") && !t.starts_with('-'))
    {
        // `/x/node_modules/@scope/server-mcp/dist/index.js` and `npx -y pkg@1.2` → `server-mcp`, `pkg`.
        let tok = tok.rsplit('/').find(|s| s.contains("mcp")).unwrap_or(tok);
        let tok = tok.split('@').find(|s| !s.is_empty()).unwrap_or(tok);
        return Kind::Mcp(tok.to_string());
    }
    if has(&["chrome", "chromium", "playwright", "firefox"]) {
        Kind::Browser
    } else if has(&[
        "vitest",
        "jest",
        "pytest",
        "nextest",
        "bun test",
        "cargo test",
    ]) {
        Kind::Test
    } else if has(&["vite", "next dev", "uvicorn", "run dev", "webpack-dev"]) {
        Kind::DevServer
    } else if has(&[
        "cargo",
        "rustc",
        "xcodebuild",
        "tsc",
        "gradle",
        "ninja",
        "make ",
    ]) {
        Kind::Build
    } else {
        Kind::Other
    }
}

/// Per owner (`None`: unowned), per kind: processes and resident KiB.
pub fn breakdown(
    procs: &Procs,
    owner: impl Fn(u32) -> Option<String>,
) -> BTreeMap<Option<String>, BTreeMap<Kind, (u32, u64)>> {
    let mut out: BTreeMap<Option<String>, BTreeMap<Kind, (u32, u64)>> = BTreeMap::new();
    for (&pid, p) in &procs.0 {
        if p.zombie {
            continue;
        }
        let e = out
            .entry(owner(pid))
            .or_default()
            .entry(kind(&p.name, p.args.as_deref()))
            .or_default();
        *e = (e.0 + 1, e.1 + p.rss_kb);
    }
    out
}

pub fn render(b: &BTreeMap<Option<String>, BTreeMap<Kind, (u32, u64)>>) -> String {
    let mb = |kb: u64| kb / 1024;
    let total = |k: &BTreeMap<Kind, (u32, u64)>| k.values().map(|v| v.1).sum::<u64>();
    let mut owners: Vec<_> = b.iter().collect();
    owners.sort_by_key(|(_, k)| std::cmp::Reverse(total(k)));
    let mut s = String::new();
    for (owner, kinds) in owners {
        let n: u32 = kinds.values().map(|v| v.0).sum();
        let who = owner.as_deref().unwrap_or("unowned");
        let _ = writeln!(s, "{who:<44} {:>7} MB {n:>4} procs", mb(total(kinds)));
        let mut rows: Vec<_> = kinds.iter().collect();
        rows.sort_by_key(|(_, v)| std::cmp::Reverse(v.1));
        // Unowned is every process on the machine: only its top rows say anything.
        for (k, (c, kb)) in rows.into_iter().take(if owner.is_none() { 8 } else { 40 }) {
            let _ = writeln!(s, "  {:<42} {:>7} MB {c:>4} procs", k.label(), mb(*kb));
        }
    }
    s
}

/// The host's own totals, shown above the owners (#245).
fn host_line(m: &crate::event::MachineStats) -> String {
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    format!(
        "host: load {:.2} {:.2} {:.2}, memory {:.1}/{:.1} GB, swap {:.1}/{:.1} GB\n",
        m.load1,
        m.load5,
        m.load15,
        gb(m.memory_used),
        gb(m.memory_total),
        gb(m.swap_used),
        gb(m.swap_total)
    )
}

/// The whole command, for this host.
pub fn run(s: &State, host: &str) -> String {
    let procs = Procs::read();
    let trees = s
        .assigned_worktree_details(host)
        .into_iter()
        .filter(|a| !a.in_place)
        .filter_map(|a| a.worktree.map(|w| (crate::scan::real(&w), a.agent)))
        .collect();
    let attrib = Attrib::of(s, host, &procs, trees, crate::scan::env_mark);
    host_line(&crate::stats::machine_usage())
        + &render(&breakdown(&procs, |pid| attrib.owner(&procs, pid)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        let k = |n, a| kind(n, Some(a));
        assert_eq!(
            k(
                "node",
                "node /x/node_modules/@scope/server-mcp/dist/index.js"
            ),
            Kind::Mcp("server-mcp".into())
        );
        assert_eq!(
            k("npx", "npx -y context7-mcp@1.2"),
            Kind::Mcp("context7-mcp".into())
        );
        assert_eq!(k("cargo", "cargo test -q"), Kind::Test);
        assert_eq!(k("rustc", "rustc --crate-name x"), Kind::Build);
        assert_eq!(k("claude", "claude --resume"), Kind::Agent);
        assert_eq!(k("claude", "claude --mcp-config x.json"), Kind::Agent);
        assert_eq!(k("node", "node srv.js --mcp-config x.json"), Kind::Other);
        assert_eq!(k("bun", "bun run dev"), Kind::DevServer);
        assert_eq!(k("chrome", "/opt/chrome --user-data-dir=/t"), Kind::Browser);
        assert_eq!(k("zsh", "-zsh"), Kind::Other);
    }

    #[test]
    fn sums_by_owner_and_kind() {
        let p = |ppid, name: &str, rss_kb| crate::scan::Proc {
            ppid,
            name: name.into(),
            args: Some(name.into()),
            rss_kb,
            ..Default::default()
        };
        let procs = Procs(
            [
                (10, p(1, "claude", 2048)),
                (11, p(10, "ctx-mcp", 1024)),
                (12, p(1, "zsh", 512)),
            ]
            .into_iter()
            .collect(),
        );
        let b = breakdown(&procs, |pid| (pid != 12).then(|| "a".to_string()));
        assert_eq!(b[&Some("a".into())][&Kind::Agent], (1, 2048));
        assert_eq!(
            b[&Some("a".into())][&Kind::Mcp("ctx-mcp".into())],
            (1, 1024)
        );
        assert_eq!(b[&None][&Kind::Other], (1, 512));
        assert!(render(&b).contains("unowned"));
    }

    #[test]
    fn host_totals_line() {
        let m = crate::event::MachineStats {
            load1: 1.5,
            memory_used: 2 << 30,
            memory_total: 8 << 30,
            swap_used: 1 << 30,
            swap_total: 4 << 30,
            ..Default::default()
        };
        assert_eq!(
            host_line(&m),
            "host: load 1.50 0.00 0.00, memory 2.0/8.0 GB, swap 1.0/4.0 GB\n"
        );
    }
}
