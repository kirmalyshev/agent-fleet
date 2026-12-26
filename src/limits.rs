//! A limit on memory and on processes and threads for each agent, and on memory for all of them
//! together (#2216), so that one agent's runaway cannot take the fleet down.
//!
//! Where the system has groups to limit (`platform::groups`), each agent has one of its own, made
//! when it is spawned and dropped once nothing runs in it. Where it has none, nothing is limited
//! and `setup` and `doctor` say why. An agent already up gets its group at its next spawn: no
//! running process is moved.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::platform::{GroupLimits, groups};

const GB: u64 = 1 << 30;
/// Memory of one agent: at most this, and at most half the machine's.
const AGENT_MEMORY_GB: u64 = 24;
const AGENT_SWAP_GB: u64 = 2;
/// Processes and threads: this repository's web tests alone use 2,288.
const AGENT_TASKS: u64 = 8192;
/// Memory of all agents together, so that the hub, the host and the multiplexer keep room.
const ALL_MEMORY_PERCENT: u64 = 85;

/// `[limits]` of the machine's fleet.toml. A repository's file sets none of it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    agent_memory_gb: Option<u64>,
    agent_swap_gb: Option<u64>,
    agent_tasks: Option<u64>,
    all_agents_memory_percent: Option<u64>,
}

/// What this machine gives each agent, and all of them together.
#[derive(Debug, PartialEq)]
pub(crate) struct Limits {
    pub agent: GroupLimits,
    /// Bytes for all agents together.
    pub all_memory: u64,
}

/// The limits a machine with `total` bytes of memory gives, by the `[limits]` of the fleet.toml
/// in `config_dir`; no file or no table: the defaults.
pub(crate) fn read(config_dir: Option<&Path>, total: u64) -> Result<Limits> {
    let file = config_dir.map(|d| d.join("fleet.toml"));
    let src = match &file {
        Some(f) if f.exists() => {
            std::fs::read_to_string(f).with_context(|| format!("read {}", f.display()))?
        }
        _ => String::new(),
    };
    of(&src, total).context("fleet.toml: [limits]")
}

fn of(src: &str, total: u64) -> Result<Limits> {
    #[derive(Deserialize)]
    struct File {
        #[serde(default)]
        limits: Table,
    }
    let t = toml::from_str::<File>(src)?.limits;
    let percent = t.all_agents_memory_percent.unwrap_or(ALL_MEMORY_PERCENT);
    ensure!(
        (1..=100).contains(&percent),
        "all_agents_memory_percent is 1 to 100"
    );
    let memory = match t.agent_memory_gb {
        Some(gb) => gb * GB,
        None => (AGENT_MEMORY_GB * GB).min(total / 2),
    };
    let tasks = t.agent_tasks.unwrap_or(AGENT_TASKS);
    ensure!(
        memory > 0 && tasks > 0,
        "a limit of 0 would let nothing start"
    );
    Ok(Limits {
        agent: GroupLimits {
            memory,
            swap: t.agent_swap_gb.unwrap_or(AGENT_SWAP_GB) * GB,
            tasks,
        },
        all_memory: total / 100 * percent,
    })
}

/// The group all agents are in. A scratch host has one of its own, so that a trial never sets a
/// limit on the live fleet's agents.
fn top(scratch: bool) -> &'static str {
    if scratch { "afscratch" } else { "af" }
}

/// `name` as one part of a group's name: a `-` there would nest it under another group.
fn part(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// The group of `agent` (`agent:<host>/<session>/<name>`).
pub(crate) fn agent_group(scratch: bool, agent: &str) -> String {
    let own = agent.split_once('/').map_or(agent, |(_, rest)| rest);
    format!("{}-{}.slice", top(scratch), part(own))
}

/// The group of the merge gate: one gate runs at a time on a machine.
pub(crate) fn gate_group(scratch: bool) -> String {
    format!("{}-gate.slice", top(scratch))
}

/// Put the shell of `pane`, which is about to start `agent`, in the agent's group. Nothing in a
/// test: it would move processes of the machine that runs it.
pub(crate) async fn spawn(
    mux: &crate::mux::Mux,
    config_dir: Option<&Path>,
    scratch: bool,
    pane: &str,
    agent: &str,
) -> Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    let params = serde_json::json!({ "pane_id": pane });
    let info = crate::mux::herdr_call(mux, "pane.process_info", params).await?;
    let pid = info["process_info"]["shell_pid"]
        .as_u64()
        .context("the pane names no shell")? as u32;
    let dir = config_dir.map(Path::to_path_buf);
    let agent = agent.to_string();
    tokio::task::spawn_blocking(move || apply(dir.as_deref(), scratch, &agent, pid))
        .await
        .context("the limit group")?
}

/// Put `pid`, a shell that is about to start `agent`, in the agent's group under its limits.
fn apply(config_dir: Option<&Path>, scratch: bool, agent: &str, pid: u32) -> Result<()> {
    let l = read(config_dir, crate::platform::memory().total)?;
    groups::limit_memory(&format!("{}.slice", top(scratch)), l.all_memory)?;
    groups::enter(pid, &agent_group(scratch, agent), &l.agent)
}

/// Drop every agent's group that is empty and whose agent is not one of `live`. Each with the
/// most memory it held, to look at the defaults by.
pub(crate) fn sweep(scratch: bool, live: &[String]) -> Result<Vec<(String, u64)>> {
    let kept: Vec<String> = live.iter().map(|a| agent_group(scratch, a)).collect();
    let mut dropped = Vec::new();
    for group in groups::list(&format!("{}-", top(scratch)))? {
        // The gate's too: each gate sets its limits anew.
        if !kept.contains(&group)
            && let Some(peak) = groups::drop_if_empty(&group)?
        {
            dropped.push((group, peak));
        }
    }
    Ok(dropped)
}

/// The group for the merge gate's job, its limits set: those of one agent. `None`, said on
/// stderr, where it cannot be limited.
pub(crate) fn gate(config_dir: Option<&Path>, scratch: bool) -> Option<String> {
    if cfg!(test) || groups::unavailable().is_some() {
        return None;
    }
    let group = gate_group(scratch);
    let set = read(config_dir, crate::platform::memory().total).and_then(|l| {
        groups::limit_memory(&format!("{}.slice", top(scratch)), l.all_memory)?;
        groups::limit(&group, &l.agent)
    });
    match set {
        Ok(()) => Some(group),
        Err(e) => {
            eprintln!("agent-fleet: the merge gate runs with no limit: {e:#}");
            None
        }
    }
}

/// The one line `setup` and `doctor` say when an agent started here gets no limit.
pub(crate) fn missing_line() -> Option<String> {
    if cfg!(test) {
        return None;
    }
    let (why, fix) = groups::unavailable()?;
    let fix = fix.map_or(String::new(), |c| format!("; `{c}` brings it"));
    Some(format!(
        "agents here have no memory or process limit: {why}{fix}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_follow_the_machine_and_a_setting_wins() {
        let l = of("", 64 * GB).unwrap();
        assert_eq!(l.agent.memory, 24 * GB);
        assert_eq!((l.agent.swap, l.agent.tasks), (2 * GB, 8192));
        assert_eq!(l.all_memory, 64 * GB / 100 * 85);
        // Half of a small machine, not 24 GB of it.
        assert_eq!(of("", 16 * GB).unwrap().agent.memory, 8 * GB);
        let set = "[limits]\nagent_memory_gb = 40\nagent_swap_gb = 0\nagent_tasks = 100\n\
                   all_agents_memory_percent = 50\n";
        let l = of(set, 64 * GB).unwrap();
        assert_eq!(
            (l.agent.memory, l.agent.swap, l.agent.tasks),
            (40 * GB, 0, 100)
        );
        assert_eq!(l.all_memory, 64 * GB / 100 * 50);
    }

    #[test]
    fn a_setting_that_cannot_work_or_is_misspelt_is_refused() {
        for bad in [
            "[limits]\nagent_memory = 3\n",
            "[limits]\nagent_tasks = 0\n",
            "[limits]\nagent_memory_gb = 0\n",
            "[limits]\nall_agents_memory_percent = 101\n",
        ] {
            assert!(of(bad, 64 * GB).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_group_is_named_after_the_agent_and_never_nests() {
        assert_eq!(agent_group(false, "agent:h/s/s-7"), "af-s_s_7.slice");
        assert_eq!(agent_group(true, "agent:h/s/s-7"), "afscratch-s_s_7.slice");
        assert_eq!(gate_group(false), "af-gate.slice");
    }
}
