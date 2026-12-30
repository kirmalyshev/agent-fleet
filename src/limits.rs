//! A limit on memory and tasks for each command of an agent, for each agent's commands together,
//! for all of them and for the merge gate (#2216), so that one runaway cannot take the fleet
//! down. Switched off unless the machine's fleet.toml says `[limits] on`.
//!
//! The command moves itself: the file a program's shell sources before each command
//! ([`command_env_file`]) puts that shell in a scope of its own, inside the agent's slice. The
//! host writes that file, sets the slices' limits and drops the empty ones ([`tick`]). The agent's
//! program is moved nowhere, so it lives on when a group, or the service manager, ends. Nothing
//! here ends a process: the kernel does, at a limit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::platform::{GroupLimits, groups};

mod outside;
pub(crate) use outside::{DEV_SERVICE, leave, start_outside};
mod word;
pub(crate) use word::{has_job, job_ended, note_job, sweep_jobs, word};

const GB: u64 = 1 << 30;
const MB: u64 = 1 << 20;
/// Each the smaller of a size and a share of the machine's memory.
const COMMAND_MEMORY: (u64, u64) = (16 * GB, 60);
const AGENT_MEMORY: (u64, u64) = (24 * GB, 75);
const AGENT_SWAP_GB: u64 = 2;
const COMMAND_TASKS: u64 = 6000;
/// This repository's web tests alone use 2,288 processes and threads.
const AGENT_TASKS: u64 = 8192;
const ALL_MEMORY_PERCENT: u64 = 85;

/// An agent's command goes before the agent's program when memory runs out, so that the program
/// survives it (`oom_score_adj`).
const COMMAND_SCORE: u32 = 800;
/// In the host's data folder: what a program's shell runs before each of its commands.
const COMMAND_ENV: &str = "command-env.sh";
/// Beside it: the part of it that limits, there only while a live agent is limited.
const COMMAND_LIMITS: &str = "command-limits.sh";
/// Beside them: there while the host has slices of its own to set or drop.
const IN_USE: &str = "limits-in-use";
/// Before the name of a slice: how many moves into it failed in a row, when, and why.
const FAILED: &str = "nolimit-";
/// Before the name of a slice: what its agent was last told of commands ended for memory.
const ENDED: &str = "ended-";
/// What a gate the kernel ended for memory says: not a red one, and it may run again.
pub(crate) const UNFINISHED: &str = "did not finish: memory limit";
/// The slice of the merge gate, set by the host and read by whoever runs a gate.
const GATE_SLICE: &str = "af-gate.slice";
/// In `[limits] on`, the merge gate.
const GATE_NAME: &str = "gate";

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum On {
    All(bool),
    /// Agents' names or profiles, and `gate`.
    Only(Vec<String>),
}

/// `[limits]` of the machine's fleet.toml. A repository's file sets none of it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    on: Option<On>,
    command_memory_gb: Option<u64>,
    command_tasks: Option<u64>,
    agent_memory_gb: Option<u64>,
    agent_swap_gb: Option<u64>,
    agent_tasks: Option<u64>,
    all_agents_memory_percent: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct Limits {
    on: On,
    command: GroupLimits,
    agent: GroupLimits,
    all: GroupLimits,
}

impl Limits {
    fn off(&self) -> bool {
        match &self.on {
            On::All(all) => !all,
            On::Only(names) => names.is_empty(),
        }
    }

    fn covers(&self, names: &[&str]) -> bool {
        match &self.on {
            On::All(all) => *all,
            On::Only(only) => only.iter().any(|o| names.contains(&o.as_str())),
        }
    }
}

/// The limits of the fleet.toml in `config_dir`, on a machine with `total` bytes of memory; no
/// file or no table: the defaults, switched off.
fn read(config_dir: Option<&Path>, total: u64) -> Result<Limits> {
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
    // Whole megabytes, which the service manager keeps as they are given.
    let share = |percent: u64| total / 100 * percent / MB * MB;
    let memory = |set: Option<u64>, (most, percent): (u64, u64)| match set {
        Some(gb) => gb * GB,
        None => most.min(share(percent)),
    };
    let swap = Some(t.agent_swap_gb.unwrap_or(AGENT_SWAP_GB) * GB);
    let command = GroupLimits {
        memory: memory(t.command_memory_gb, COMMAND_MEMORY),
        swap,
        tasks: Some(t.command_tasks.unwrap_or(COMMAND_TASKS)),
    };
    let agent = GroupLimits {
        memory: memory(t.agent_memory_gb, AGENT_MEMORY),
        swap,
        tasks: Some(t.agent_tasks.unwrap_or(AGENT_TASKS)),
    };
    ensure!(
        [command, agent]
            .iter()
            .all(|l| l.memory > 0 && l.tasks != Some(0)),
        "a limit of 0 would let nothing start"
    );
    Ok(Limits {
        on: t.on.unwrap_or(On::All(false)),
        command,
        agent,
        all: GroupLimits {
            memory: share(percent),
            swap: None,
            tasks: None,
        },
    })
}

/// The group all agents are in. A scratch host has one of its own, so that a trial never sets a
/// limit on the live fleet's agents.
fn top(scratch: bool) -> &'static str {
    if scratch { "afscratch" } else { "af" }
}

/// `name` as one part of a slice's name, and no other name's: letters and digits stay, every
/// other byte is `_` and its number. So there is no `-`, which would nest it under another
/// slice, and no `:`, which ends the session's part.
fn part(name: &str) -> String {
    name.bytes()
        .map(|b| match b.is_ascii_alphanumeric() {
            true => char::from(b).to_string(),
            false => format!("_{b:02x}"),
        })
        .collect()
}

/// What the slices of `session`'s agents start with, and no other session's.
fn session_slices(scratch: bool, session: &str) -> String {
    format!("{}-{}:", top(scratch), part(session))
}

/// The slice of `agent` (`agent:<host>/<session>/<name>`).
fn agent_slice(scratch: bool, agent: &str) -> String {
    let own = agent.split_once('/').map_or(agent, |(_, rest)| rest);
    let (session, name) = own.split_once('/').unwrap_or(("", own));
    format!("{}{}.slice", session_slices(scratch, session), part(name))
}

/// An agent of this host, as the file for its commands tells it from the others.
#[derive(Debug, Clone)]
pub(crate) struct Agent {
    pub id: String,
    /// Its herdr pane, which its shell names as `HERDR_PANE_ID`; in another multiplexer the
    /// shell names the agent itself.
    pub pane: Option<String>,
    pub profile: Option<String>,
}

/// Where the line asks the kernel, each a word of the shell.
struct Kernel {
    /// Where the groups are.
    groups: String,
    /// The file that names the group of the shell that reads it.
    own: String,
}

impl Kernel {
    fn this() -> Self {
        let (groups, own) = crate::platform::groups::shell_view();
        Self {
            groups: groups.into(),
            own: own.into(),
        }
    }
}

/// The part of the file sourced before each command that puts the command's shell in a scope of
/// its own in its agent's slice. `None`: no agent of `agents` is limited. It runs in bash, zsh
/// and sh, says nothing, and whatever fails in it the command runs, with no limit: it is a
/// subshell, so an error that ends a shell ends only it, and `$$` there still names the shell
/// of the command.
fn script(
    l: &Limits,
    scratch: bool,
    data_dir: &Path,
    kernel: &Kernel,
    agents: &[Agent],
) -> Option<String> {
    let quote = |s: &str| crate::cmdline::sh_quote(s);
    let mut arms = String::new();
    for a in agents {
        let name = crate::agent_id::short(&a.id);
        let names: Vec<&str> = [Some(a.id.as_str()), Some(name), a.profile.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        if !l.covers(&names) {
            continue;
        }
        let mut pattern = format!("{}\\|*", quote(&a.id));
        if let Some(pane) = &a.pane {
            pattern += &format!("|*\\|{}", quote(pane));
        }
        let slice = agent_slice(scratch, &a.id);
        arms += &format!("{pattern}) af_a={} ;;\n", quote(&slice));
    }
    if arms.is_empty() {
        return None;
    }
    let data = quote(&data_dir.to_string_lossy());
    let c = &l.command;
    let (memory, swap, tasks) = (c.memory, c.swap.unwrap_or(0), c.tasks.unwrap_or(0));
    let Kernel { groups, own } = kernel;
    Some(format!(
        r#"(
af_a=
case "${{AGENT_FLEET_AGENT:-}}|${{HERDR_PANE_ID:-}}" in
{arms}esac
# Only the one tree of groups: with the older layout no line of a shell's own file is sure to
# name the scope, and every command would wait the move out.
if [ -n "$af_a" ] && [ -e {groups}/cgroup.controllers ]; then
    af_m={data}/{FAILED}$af_a
    af_n=0 af_then=0
    [ -r "$af_m" ] && read -r af_n af_then <"$af_m"
    # What is not a plain number counts as none: `08` is one the shells refuse to add.
    case "$af_n" in ''|0?*|*[!0-9]*) af_n=0 af_then=0 ;; esac
    case "$af_then" in ''|0?*|*[!0-9]*) af_n=0 af_then=0 ;; esac
    read -r af_t af_x </proc/uptime
    af_t=${{af_t%.*}}${{af_t#*.}}
    # After two failures in a row, no try for a minute (the clock is in hundredths).
    if [ "$af_n" -lt 2 ] || [ $((af_t - af_then)) -ge 6000 ]; then
        af_s=afc-$$-$af_t.scope
        af_move() {{
            XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}" timeout 2 busctl --user --timeout=1 call \
                org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager \
                StartTransientUnit 'ssa(sv)a(sa(sv))' "$af_s" fail "$@" PIDs au 1 $$ Slice s "$af_a" \
                Description s "an agent's command" CollectMode s inactive-or-failed \
                MemoryMax t {memory} MemorySwapMax t {swap} TasksMax t {tasks} 0 2>&1 >/dev/null
        }}
        af_ok= af_group=
        if af_e=$(af_move 8 OOMPolicy s kill); then
            af_ok=1
        else
            # A scope takes `OOMPolicy` from systemd 253 on. Before it, the shell asks the
            # kernel itself to end the command whole.
            case "$af_e" in
            *OOMPolicy*) af_e=$(af_move 7) && af_ok=1 af_group=1 ;;
            esac
        fi
        af_in=
        if [ -n "$af_ok" ]; then
            af_e='the manager took the scope and the shell did not move into it'
            af_i=0
            while [ "$af_i" -lt 100 ]; do
                read -r af_c <{own}
                case "$af_c" in *"$af_s")
                    af_in=1
                    break
                    ;;
                esac
                sleep 0.01
                af_i=$((af_i + 1))
            done
        fi
        if [ -n "$af_in" ]; then
            [ -n "$af_group" ] && echo 1 >|{groups}"${{af_c#0::}}/memory.oom.group"
            [ -e "$af_m" ] && echo "0 0" >|"$af_m"
        else
            printf '%s %s\n%s\n' $((af_n + 1)) "$af_t" "$af_e" >|"$af_m"
        fi
    fi
fi
) >/dev/null 2>&1 || :
"#
    ))
}

/// Write `text` to `file` whole, unless it says that now.
fn replace(file: &Path, text: &str) -> Result<()> {
    if std::fs::read_to_string(file).is_ok_and(|now| now == text) {
        return Ok(());
    }
    // A name of its own: two spawns at once would else take each other's file.
    let tmp = file.with_extension(format!("{}.tmp", ulid::Ulid::new()));
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, file))
        .with_context(|| format!("write {}", file.display()))
}

/// Write the file of [`COMMAND_ENV`] and say where it is. One for every agent of this host,
/// replaced whole, so there is nothing to remove later. A program may read it once and paste
/// its text before each command (Claude Code does, at the first one), so it holds only what
/// never changes: the score, and a line that reads [`COMMAND_LIMITS`] anew each time, in a
/// subshell so that no state of that file can fail the command.
pub(crate) fn command_env_file(data_dir: &Path, score: &str) -> Result<PathBuf> {
    let file = data_dir.join(COMMAND_ENV);
    let limits = crate::cmdline::sh_quote(&data_dir.join(COMMAND_LIMITS).to_string_lossy());
    let text = format!(
        "{{ echo {COMMAND_SCORE} >| \"{score}\"; }} 2>/dev/null || :\n\
         [ -r {limits} ] && ( . {limits} ) >/dev/null 2>&1 || :\n"
    );
    replace(&file, &text)?;
    Ok(file)
}

/// Write what the next command of each agent in `agents` is to do.
fn write_line(data_dir: &Path, score: &str, script: Option<String>) -> Result<()> {
    let limits = data_dir.join(COMMAND_LIMITS);
    match script {
        Some(s) => replace(&limits, &s)?,
        None if limits.exists() => {
            std::fs::remove_file(&limits).with_context(|| format!("remove {}", limits.display()))?
        }
        None => {}
    }
    // With limits off too: a shell that reads its text now obeys them once they are on.
    command_env_file(data_dir, score).map(drop)
}

/// The host this is, and what of the machine its limits go by.
pub(crate) struct Host<'a> {
    pub config_dir: Option<&'a Path>,
    pub data_dir: &'a Path,
    pub session: &'a str,
    pub scratch: bool,
}

/// One pass of the host's limits loop: the line for the next command, the slices' limits, the empty slices of
/// gone agents. `kept` are the agents that are up or being spawned. What it returns is to be said
/// once each, by its first part. Blocks; nothing in a test, which would set limits on the machine
/// that runs it.
pub(crate) fn tick(host: &Host, agents: &[Agent], kept: &[String]) -> Vec<(String, String)> {
    if cfg!(test) {
        return Vec::new();
    }
    let Some(score) = crate::platform::FACTS.oom_score else {
        return Vec::new();
    };
    let mut say = Vec::new();
    if let Err(e) = pass(host, score, agents, kept, &mut say) {
        say_once(&mut say, &format!("limits: {e:#}"));
    }
    say
}

fn pass(
    host: &Host,
    score: &str,
    agents: &[Agent],
    kept: &[String],
    say: &mut Vec<(String, String)>,
) -> Result<()> {
    let l = read(host.config_dir, crate::platform::memory().total)?;
    let in_use = host.data_dir.join(IN_USE);
    // The line goes by the switch and the agents alone: a manager that is slow to answer, as
    // when memory is short, takes no limit away. Where it is gone the line does nothing.
    let script = match l.off() {
        false => script(&l, host.scratch, host.data_dir, &Kernel::this(), agents),
        true => None,
    };
    let limited: Vec<String> = agents
        .iter()
        .map(|a| agent_slice(host.scratch, &a.id))
        .filter(|s| {
            script
                .as_ref()
                .is_some_and(|text| text.contains(&format!("af_a={}", crate::cmdline::sh_quote(s))))
        })
        .collect();
    // A scratch host leaves the gate alone: whoever runs a gate reads the live fleet's slice.
    let gate = !l.off() && l.covers(&[GATE_NAME]) && !host.scratch;
    if !limited.is_empty() || gate {
        replace(&in_use, "")?;
    }
    write_line(host.data_dir, score, script)?;
    if l.off() {
        say_once(
            say,
            "agents have no memory limit: switched off ([limits] on in fleet.toml)",
        );
    }
    if !in_use.exists() {
        return Ok(());
    }
    failures(host, agents, say);
    if let Some(why) = groups::unavailable() {
        say_once(say, &format!("limits are not set: {why}"));
        return Ok(());
    }
    if !limited.is_empty() || gate {
        let all = format!("{}.slice", top(host.scratch));
        let mut set = vec![(all.as_str(), &l.all)];
        set.extend(limited.iter().map(|s| (s.as_str(), &l.agent)));
        if gate {
            set.push((GATE_SLICE, &l.agent));
        }
        for (slice, limits) in set {
            if let Err(e) = groups::limit(slice, limits) {
                say_once(say, &format!("limits: {slice}: {e:#}"));
            }
        }
    }
    // Slices of this host's session alone: another host of this machine has its own.
    let own = session_slices(host.scratch, host.session);
    let kept: BTreeSet<String> = kept.iter().map(|a| agent_slice(host.scratch, a)).collect();
    let mut left = !limited.is_empty() || gate;
    // Switched off since: the gate's slice goes, unless a gate runs in it.
    let mut gone = Vec::new();
    if !gate && !host.scratch && groups::limited(GATE_SLICE) {
        gone.push(GATE_SLICE.to_string());
    }
    for slice in groups::list(&own)? {
        match kept.contains(&slice) {
            true => left = true,
            false => gone.push(slice),
        }
    }
    for slice in gone {
        match groups::drop_if_empty(&slice) {
            Ok(Some(peak)) => say_once(
                say,
                &format!(
                    "limits: {slice} is empty and dropped; it held at most {} MB",
                    peak / MB
                ),
            ),
            Ok(None) => left = true,
            Err(e) => {
                say_once(say, &format!("limits: {slice}: {e:#}"));
                left = true;
            }
        }
    }
    if !left {
        std::fs::remove_file(&in_use).context("remove the limits' note")?;
    }
    Ok(())
}

/// A line the host says once, told from the others by its whole text.
fn say_once(say: &mut Vec<(String, String)>, line: &str) {
    say.push((line.to_string(), line.to_string()));
}

/// What the lines said of moves that failed, and what is kept of gone agents removed.
fn failures(host: &Host, agents: &[Agent], say: &mut Vec<(String, String)>) {
    let live: BTreeMap<String, &str> = agents
        .iter()
        .map(|a| (agent_slice(host.scratch, &a.id), a.id.as_str()))
        .collect();
    let Ok(dir) = std::fs::read_dir(host.data_dir) else {
        return;
    };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let (failed, slice) = match (name.strip_prefix(FAILED), name.strip_prefix(ENDED)) {
            (Some(slice), _) => (true, slice),
            (None, Some(slice)) => (false, slice),
            (None, None) => continue,
        };
        let Some(agent) = live.get(slice) else {
            let _ = std::fs::remove_file(entry.path());
            continue;
        };
        if !failed {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        let mut lines = text.lines();
        let count = lines.next().and_then(|l| l.split(' ').next());
        if count.and_then(|c| c.parse::<u32>().ok()).unwrap_or(0) >= 2 {
            let why = lines.next().unwrap_or("no reason given");
            say.push((
                name.clone(),
                format!("limits: commands of {agent} run with no limit: {why}"),
            ));
        }
    }
}

/// Of `agents`, those this host's line limits whose group has held no command: either none ran
/// since, or their shells hold a text from before and are never moved.
pub(crate) fn never_held<'a>(data_dir: &Path, agents: &[&'a str]) -> Vec<&'a str> {
    let line = std::fs::read_to_string(data_dir.join(COMMAND_LIMITS)).unwrap_or_default();
    empty_of(&line, agents, groups::peak)
}

/// [`never_held`] of this line, `peak` saying the most a group has held.
fn empty_of<'a>(
    line: &str,
    agents: &[&'a str],
    peak: impl Fn(&str) -> Option<u64>,
) -> Vec<&'a str> {
    let unused = |agent: &&str| {
        let slice = agent_slice(false, agent);
        line.contains(&format!("af_a={} ", crate::cmdline::sh_quote(&slice)))
            && peak(&slice) == Some(0)
    };
    agents.iter().copied().filter(unused).collect()
}

/// Why a command of an agent here gets no limit.
#[derive(Debug, PartialEq)]
enum NoLimit {
    /// The file that sets them cannot be read.
    Unread(String),
    /// This system cannot set one; `wanted`: they are switched on.
    Cannot { why: String, wanted: bool },
    /// The default, and a person's own choice.
    SwitchedOff,
}

impl NoLimit {
    fn of(limits: Result<Limits>, unavailable: impl FnOnce() -> Option<String>) -> Option<Self> {
        match limits {
            Err(e) => Some(Self::Unread(format!("{e:#}"))),
            Ok(l) => unavailable()
                .map(|why| Self::Cannot {
                    why,
                    wanted: !l.off(),
                })
                .or_else(|| l.off().then_some(Self::SwitchedOff)),
        }
    }

    fn here(config_dir: Option<&Path>) -> Option<Self> {
        if cfg!(test) {
            return None;
        }
        let limits = read(config_dir, crate::platform::memory().total);
        Self::of(limits, groups::unavailable)
    }

    fn line(&self) -> String {
        let why = match self {
            Self::Unread(why) | Self::Cannot { why, .. } => why,
            Self::SwitchedOff => "they are switched off",
        };
        format!("agents here have no memory or process limit: {why}")
    }

    /// Whether what the person's file asks for does not hold, or cannot be known. Else nobody asked
    /// for a limit, and a run of `setup` has nothing to warn of.
    fn against_the_file(&self) -> bool {
        matches!(self, Self::Unread(_) | Self::Cannot { wanted: true, .. })
    }

    /// [`Self::line`] with what it means and the one step.
    fn full(&self, config_dir: Option<&Path>) -> String {
        let file = config_dir.map_or_else(
            || "fleet.toml".to_string(),
            |d| d.join("fleet.toml").display().to_string(),
        );
        let step = match self {
            Self::Unread(_) => format!("Mend `[limits]` in {file}"),
            Self::Cannot { .. } => "If that happens, run fewer agents at once".to_string(),
            Self::SwitchedOff => {
                format!("To limit them, set `on = true` under `[limits]` in {file}")
            }
        };
        format!(
            "{}. One that uses too much can slow or stop this computer. {step}",
            self.line()
        )
    }
}

/// The one line `setup --check` and `doctor` say when a command of an agent here gets no limit.
pub(crate) fn off_line(config_dir: Option<&Path>) -> Option<String> {
    NoLimit::here(config_dir).map(|why| why.full(config_dir))
}

/// The line of a run of `setup`: only where the person's own setting does not hold.
pub(crate) fn warning_line(config_dir: Option<&Path>) -> Option<String> {
    NoLimit::here(config_dir)
        .filter(NoLimit::against_the_file)
        .map(|why| why.line())
}

/// The slice a merge gate runs in, and how the kernel says it ended something there.
pub(crate) struct Gate {
    /// The command that puts what follows it in the slice.
    pub wrap: Vec<String>,
    /// How many processes of the slice the kernel has ended for memory.
    pub ended: Box<dyn Fn() -> u64 + Send + Sync>,
}

/// The limit a merge gate runs under; `None`: the host set none, or no scope can be made now.
pub(crate) fn gate() -> Option<Gate> {
    if cfg!(test) || !groups::limited(GATE_SLICE) {
        return None;
    }
    wrapped(
        groups::scope_in(GATE_SLICE),
        Box::new(|| groups::ended_for_memory(GATE_SLICE)),
    )
}

/// `wrap` tried with `true` first: a wrap that cannot start would fail the gate as if its
/// script had, which is a verdict on the code.
fn wrapped(wrap: Vec<String>, ended: Box<dyn Fn() -> u64 + Send + Sync>) -> Option<Gate> {
    match tries(&wrap) {
        Ok(()) => Some(Gate { wrap, ended }),
        Err(why) => {
            eprintln!("agent-fleet: the merge gate runs with no limit: {why}");
            None
        }
    }
}

/// `wrap` run with `true` behind it; `Err` says why it cannot start anything.
fn tries(wrap: &[String]) -> Result<(), String> {
    let tried = std::process::Command::new("timeout")
        .arg("10")
        .args(wrap)
        .arg("true")
        .stdin(std::process::Stdio::null())
        .output();
    match tried {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests;
