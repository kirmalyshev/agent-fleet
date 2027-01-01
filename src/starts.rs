//! The record of how each agent was started (#2215): one file for each agent under
//! `<data dir>/starts/<session>/<name>.json`, readable by its user only and replaced in one
//! step, so the CLI that starts the coordinator writes beside the host.
//!
//! No secret is in it. Stored: the arguments the fleet itself added, the variables the fleet
//! itself set and the model. What came from a profile or `[coordinator]` is only named
//! ([`Source`]) and read again at a start. The latest session id stays in `sessions.json`; here
//! is only the one proved the fleet's ([`Record::fleet_session`]).
//!
//! A record that is missing or unreadable is said as such ([`Read`]), never guessed around.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::state::State;

const DIR: &str = "starts";

/// Every field has a default, so a file of an older version still reads.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Record {
    pub(crate) agent: String,
    /// The program's kind. A profile that now names another one is no start of this agent.
    pub(crate) kind: String,
    /// The arguments the fleet added, without the session choice and the first message.
    /// `None`: the file does not say.
    pub(crate) args: Option<Vec<String>>,
    pub(crate) model: Option<String>,
    /// Flags it ran with that are neither the fleet's nor its source's: names only.
    pub(crate) lost: Vec<String>,
    pub(crate) folder: String,
    /// The scratch folder as it is really named: a rename keeps the old name.
    pub(crate) scratch: Option<PathBuf>,
    /// The multiplexer: `herdr`, `tmux`, `orca`, `t3code`.
    pub(crate) mux: String,
    pub(crate) source: Source,
    /// The variables the fleet set itself.
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) origin: Origin,
    /// Its arguments, the profile's with them, start it at its program's widest level.
    pub(crate) asks_nothing: bool,
    /// The session last seen while the program in the pane ran with this record's settings
    /// file: the proof that a session is this agent's. It is not the latest session of
    /// `sessions.json`, which follows whatever runs under the name, a person's own too.
    pub(crate) fleet_session: Option<String>,
    /// When this start was recorded.
    pub(crate) at: Option<DateTime<Utc>>,
}

impl Record {
    /// The fleet's settings file the agent was started with; `None` for a program that takes
    /// none, whose session is then never proved.
    pub(crate) fn settings_file(&self) -> Option<&str> {
        let args = self.args.as_deref()?;
        let pairs = args.windows(2).filter(|w| w[0] == "--settings");
        pairs
            .map(|w| w[1].as_str())
            .find(|f| Path::new(f).ends_with("fleet-settings.json"))
    }
}

/// Whether `args` load the settings file `file`.
pub(crate) fn loads(args: &[String], file: &str) -> bool {
    args.windows(2)
        .any(|w| w[0] == "--settings" && w[1] == file)
}

/// Where the rest of the arguments and variables are read again at a start.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub(crate) enum Source {
    #[default]
    Unknown,
    Profile {
        profile: String,
        repo: String,
    },
    /// The `[coordinator]` config of the machine.
    Coordinator,
}

/// Whose agent it is. Only the fleet's own may be started again on its own.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub(crate) enum Origin {
    /// Not said: nothing may be done with it.
    #[default]
    Unknown,
    Fleet,
    /// Found running and taken in (#2193 writes it); `may_return`: the person agreed to a
    /// return.
    TakenIn {
        #[serde(default)]
        may_return: bool,
    },
}

/// What a reader gets: a good record, or which of the two ways there is none.
#[derive(Debug, PartialEq)]
pub(crate) enum Read {
    Found(Box<Record>),
    Missing,
    Unreadable(String),
}

fn file(data: &Path, agent: &str) -> Option<PathBuf> {
    let mut f = crate::tmpdir::dir_in(&data.join(DIR), agent)?.into_os_string();
    f.push(".json");
    Some(f.into())
}

pub(crate) fn read(data: &Path, agent: &str) -> Read {
    let Some(f) = file(data, agent) else {
        return Read::Unreadable(format!("{agent} is no full agent id"));
    };
    let said = |e: &dyn std::fmt::Display| Read::Unreadable(format!("{}: {e}", f.display()));
    match std::fs::read(&f) {
        Err(e) if e.kind() == ErrorKind::NotFound => Read::Missing,
        Err(e) => said(&e),
        Ok(b) => match serde_json::from_slice(&b) {
            Ok(r) => Read::Found(Box::new(r)),
            Err(e) => said(&e),
        },
    }
}

/// Replaces `r.agent`'s record in one step.
fn write(data: &Path, r: &Record) -> std::io::Result<()> {
    let f = file(data, &r.agent).ok_or_else(|| std::io::Error::other("no full agent id"))?;
    let dir = f
        .parent()
        .ok_or_else(|| std::io::Error::other("no parent"))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // Mode 0600, and a name of its own: two writers never share a temporary file.
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&serde_json::to_vec_pretty(r)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&f)?;
    std::fs::File::open(dir)?.sync_all()
}

/// Replaces a record with more known of the same start: a failure leaves the older one.
pub(crate) fn update(data: &Path, r: &Record) {
    if let Err(e) = write(data, r) {
        eprintln!("agent-fleet: record of {}: {e}", r.agent);
    }
}

/// [`write`]; a failure is said, and an older record of the name goes, so that it is never taken
/// for this start's. The start itself is not refused over it.
pub(crate) fn save(data: &Path, r: &Record) {
    if let Err(e) = write(data, r) {
        eprintln!("agent-fleet: no record of how {} was started: {e}", r.agent);
        remove(data, &r.agent);
    }
}

/// The record as `before` had it: the start noted since did not happen.
pub(crate) fn put_back(data: &Path, agent: &str, before: Read) {
    match before {
        Read::Found(r) => save(data, &r),
        _ => remove(data, agent),
    }
}

pub(crate) fn remove(data: &Path, agent: &str) {
    // What the status line last named goes with the record; a later run writes it anew.
    let _ = std::fs::remove_file(crate::context_snapshot::session_file(data, agent));
    let Some(f) = file(data, agent) else { return };
    if let Err(e) = std::fs::remove_file(&f)
        && e.kind() != ErrorKind::NotFound
    {
        eprintln!("agent-fleet: {}: {e}", f.display());
    }
}

/// `old` is now `new`: its record goes with it, over one an earlier agent of the name left.
/// `tree` is where this agent's spawn put it: a record of another folder is not this agent's,
/// and no record is better than that one.
fn follow_rename(data: &Path, old: &str, new: &str, tree: Option<&str>) {
    let (Some(from), Some(to)) = (file(data, old), file(data, new)) else {
        return;
    };
    let fits = |r: &Record| tree.is_none_or(|t| r.folder == t);
    let drop_wrong = |agent: &str| {
        eprintln!("agent-fleet: the start record of {agent} is another agent's: removed");
        remove(data, agent);
    };
    let moved = match read(data, old) {
        Read::Found(r) if fits(&r) => Some(*r),
        Read::Found(_) => {
            drop_wrong(old);
            None
        }
        // Not ours to rewrite (a newer version's, maybe): moved as it is.
        Read::Unreadable(_) => {
            if let Err(e) = std::fs::rename(&from, &to) {
                eprintln!("agent-fleet: {}: {e}", from.display());
            }
            return;
        }
        Read::Missing => None,
    };
    let there = match read(data, new) {
        Read::Found(r) => Some(r),
        _ => None,
    };
    let Some(mut r) = moved else {
        if there.is_some_and(|t| !fits(&t)) {
            drop_wrong(new);
        }
        return;
    };
    // A later start of this same agent, told by its scratch folder, is the newer record.
    let newer = there.is_some_and(|t| t.scratch.is_some() && t.scratch == r.scratch && t.at > r.at);
    if newer {
        remove(data, old);
        return;
    }
    r.agent = new.into();
    match write(data, &r) {
        Ok(()) => remove(data, old),
        Err(e) => {
            eprintln!("agent-fleet: record of {new}: {e}");
            // What stands under the new name is not this start's.
            remove(data, new);
        }
    }
}

/// The agents of `host` with a record here.
fn recorded(data: &Path, host: &str) -> Vec<String> {
    let entries = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten();
    entries(&data.join(DIR))
        .flat_map(|s| {
            let session = s.file_name().to_string_lossy().into_owned();
            entries(&s.path())
                .filter_map(|f| {
                    let name = f.file_name().into_string().ok()?;
                    let name = name.strip_suffix(".json")?;
                    Some(format!("agent:{host}/{session}/{name}"))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Keeps the records right: a renamed agent's moves, and one that is gone for good leaves none.
/// Gone for good: a retire removed it, a handoff replaced it, its folder is gone, or (an
/// unreadable record) the log holds nothing of it. An agent that is only down keeps its record: that is what it is for.
/// `checkouts` are the repositories connected here (see `folder_gone`).
pub(crate) fn reconcile(
    data: &Path,
    state: &State,
    host: &str,
    checkouts: &BTreeMap<String, PathBuf>,
) {
    for agent in recorded(data, host) {
        let spawning = state
            .spawns
            .values()
            .any(|s| s.request.agent == agent && s.result().is_none());
        if spawning {
            continue;
        }
        if let Some(new) = state.renamed.get(&agent)
            && !state.agents.contains_key(&agent)
        {
            // A rename moves the spawn record to the new name too.
            let spawn = crate::state::find_spawn(state, new);
            let tree = spawn.and_then(|s| s.result().filter(|r| r.ok)?.worktree.as_deref());
            follow_rename(data, &agent, new, tree);
            continue;
        }
        let replaced = state.successors.contains_key(&agent) && !state.agents.contains_key(&agent);
        let gone = replaced
            || match read(data, &agent) {
                Read::Found(r) => {
                    let retired = state.retires.values().any(|t| {
                        t.request.agent == agent
                            && t.removed()
                            && r.at.is_some_and(|at| at <= t.since)
                    });
                    let folder_gone = folder_gone(&r, checkouts)
                        && !state.agents.contains_key(&agent)
                        && !state.agents.returning(&agent);
                    retired || folder_gone
                }
                Read::Unreadable(_) => !state.agents.may_be_remembered(&agent, chrono::Utc::now()),
                Read::Missing => false,
            };
        if gone {
            remove(data, &agent);
        }
    }
}

/// The record's folder is proved gone. A disk not mounted yet looks the same, so its parent
/// must be there, and for a spawn its repository's main checkout too: a mount point can be an
/// empty folder of its own.
fn folder_gone(r: &Record, checkouts: &BTreeMap<String, PathBuf>) -> bool {
    let folder = Path::new(&r.folder);
    let parent_there = folder
        .parent()
        .is_some_and(|p| matches!(p.try_exists(), Ok(true)));
    let checkout_there = match &r.source {
        Source::Profile { repo, .. } => checkouts
            .get(repo)
            .is_some_and(|c| matches!(c.join(".git").try_exists(), Ok(true))),
        _ => true,
    };
    !r.folder.is_empty()
        && matches!(folder.try_exists(), Ok(false))
        && parent_there
        && checkout_there
}

/// Whether this host started `agent` itself: a spawn of its own, not an adoption.
pub(crate) fn spawned_here(state: &State, agent: &str, host: &str) -> bool {
    state
        .scratch_names(agent)
        .find_map(|a| crate::state::find_spawn(state, a))
        .is_some_and(|s| !s.adopted && s.request.host == host)
}

/// Why `agent` has no record a start can be made from; `None` when it has one.
pub(crate) fn wanting(data: &Path, agent: &str) -> Option<String> {
    match read(data, agent) {
        Read::Found(_) => None,
        Read::Missing => Some("there is none".into()),
        Read::Unreadable(why) => Some(why),
    }
}

/// The agents up here that the fleet spawned and that have no good record, with why.
pub(crate) fn unrecorded(data: &Path, state: &State, host: &str) -> Vec<(String, String)> {
    state
        .agents
        .keys()
        .filter(|a| spawned_here(state, a, host))
        .filter_map(|a| Some((a.clone(), wanting(data, a)?)))
        .collect()
}

/// The model `args` choose; the last one wins.
pub(crate) fn model_of(args: &[String]) -> Option<String> {
    let mut found = None;
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        if a == "--" {
            break;
        }
        if a == "--model" || a == "-m" {
            found = rest.next().cloned().or(found);
        } else if let Some(m) = a.strip_prefix("--model=") {
            found = Some(m.into());
        }
    }
    found
}

/// `args` without the session choice and the first message.
fn plain(kind: &str, args: &[String]) -> Vec<String> {
    match crate::program::start::resume_args(kind, "", args) {
        // The resume word or flag and the (empty) session.
        Some(a) => a.into_iter().skip(2).collect(),
        None => args.to_vec(),
    }
}

/// A flag with the values that follow it.
fn groups(args: &[String]) -> Vec<&[String]> {
    let starts: Vec<usize> = (0..args.len())
        .filter(|&i| i == 0 || args[i].starts_with('-'))
        .collect();
    let ends = starts.iter().skip(1).copied().chain([args.len()]);
    starts.iter().zip(ends).map(|(&s, e)| &args[s..e]).collect()
}

/// The folders whose files the fleet hands an agent in its arguments.
pub(crate) struct Own {
    /// The agent's scratch and the root's `lean` folder.
    pub(crate) dirs: Vec<PathBuf>,
    pub(crate) data: PathBuf,
}

impl Own {
    fn holds(&self, file: &str, name: &str) -> bool {
        let f = Path::new(file);
        f.file_name().is_some_and(|n| n == name)
            && f.parent().is_some_and(|d| self.dirs.iter().any(|o| o == d))
    }

    /// Whether `args` load the fleet's own settings file: the proof that it started them.
    pub(crate) fn settings_in(&self, args: &[String]) -> bool {
        args.windows(2)
            .any(|w| w[0] == "--settings" && self.holds(&w[1], "fleet-settings.json"))
    }

    /// Whether this flag and its values are what the fleet adds at a start.
    fn added(&self, group: &[String], settings: bool) -> bool {
        let words: Vec<&str> = group.iter().map(String::as_str).collect();
        match words.as_slice() {
            ["--settings", f] => self.holds(f, "fleet-settings.json"),
            ["--mcp-config", f] => self.holds(f, "mcp.json"),
            ["--setting-sources", "project,local"]
            | ["--strict-mcp-config"]
            | ["--no-chrome"]
            // The coordinator's, built from its config at each start.
            | ["--append-system-prompt-file", _] => settings,
            ["--name", "coordinator"] | ["--trust"] => true,
            ["-c", v] => {
                v.starts_with("projects={")
                    || *v == "check_for_update_on_startup=false"
                    || crate::program::CODEX_GUARD.iter().any(|g| v.starts_with(g))
                    || (v.starts_with("mcp_servers.") && v.ends_with(".enabled=false"))
            }
            // The log file the host gives a program that writes its failures there.
            [_, f] => f.ends_with(".log") && Path::new(f).starts_with(&self.data),
            _ => false,
        }
    }
}

/// What a running agent's arguments say: the fleet's (kept), the model, and the names of the
/// flags that are neither the fleet's nor `source`'s.
pub(crate) fn from_running(
    kind: &str,
    running: &[String],
    source: &[String],
    own: &Own,
) -> (Vec<String>, Option<String>, Vec<String>) {
    let args = plain(kind, running);
    let settings = own.settings_in(&args);
    let source = plain(kind, source);
    let mut theirs = groups(&source);
    let (mut fleet, mut lost) = (Vec::new(), Vec::new());
    for g in groups(&args) {
        let flag = g[0].split('=').next().unwrap_or_default();
        if flag == "--model" || flag == "-m" {
            continue;
        }
        if let Some(i) = theirs.iter().position(|t| *t == g) {
            theirs.remove(i);
        } else if own.added(g, settings) {
            fleet.extend_from_slice(g);
        } else if flag.starts_with('-') {
            lost.push(flag.to_string());
        }
    }
    (fleet, model_of(&args), lost)
}

/// A record of the coordinator a CLI is about to start with `args` (`claude_argv`'s after the
/// program and before the first message); `args` empty for a program that takes its prompt there.
pub(crate) fn coordinator(data: &Path, agent: &str, kind: &str, args: &[String], folder: &Path) {
    let args = args.split(|a| a == "--").next().unwrap_or_default();
    let fleet = groups(args)
        .into_iter()
        .filter(|g| g[0] != "--model")
        .flatten()
        .cloned()
        .collect();
    let record = Record {
        agent: agent.into(),
        kind: kind.into(),
        args: Some(fleet),
        model: model_of(args),
        folder: folder.to_string_lossy().into_owned(),
        mux: "herdr".into(),
        source: Source::Coordinator,
        origin: Origin::Fleet,
        at: Some(Utc::now()),
        ..Default::default()
    };
    save(data, &record);
}

#[cfg(test)]
mod tests;
