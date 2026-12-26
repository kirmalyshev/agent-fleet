//! What an agent is told when the kernel ended a command of its own for memory (#2216): the
//! command itself shows only "Killed" and 137. Read from the agent's slice by the hook that runs
//! after a tool call: a few files, no call of the service manager, nothing where there is no slice.
//! The numbers are the ones in force, not the settings: what the kernel and the line hold.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::{COMMAND_LIMITS, ENDED, GB, agent_slice, groups};
use crate::platform::SliceMemory;

/// The word for an agent, and what to remember once it is handed over.
pub(crate) struct Word {
    pub text: String,
    mark: PathBuf,
    now: String,
}

impl Word {
    /// It is in what the hook hands over: say it no more. Until then it is said again.
    pub(crate) fn told(self) {
        let _ = super::replace(&self.mark, &self.now);
    }
}

/// How long after the first answer the journal is asked again: its line may come a moment after
/// the pid is gone.
const ASK_AGAIN: Duration = Duration::from_secs(2);
/// How long the record of a job is kept once it is gone and nothing waits on it.
const JOB_KEPT: Duration = Duration::from_secs(60 * 60);

/// Beside the job's log, `run/<pid>.job`: the scope of the command that started it, when the
/// job started (ms), and the agent that started it.
fn job_file(data_dir: &Path, pid: u32) -> PathBuf {
    data_dir.join("run").join(format!("{pid}.job"))
}

/// Keep where a job this command detached runs, so that its end can be told (#2475). Only a
/// command that limits hold is in a scope: with them off nothing is written.
pub(crate) fn note_job(data_dir: &Path, pid: u32, started: DateTime<Utc>, agent: &str) {
    if let Some(scope) = groups::own_command_scope() {
        let _ = write_job(&job_file(data_dir, pid), &scope, started, agent);
    }
}

fn write_job(file: &Path, scope: &str, started: DateTime<Utc>, agent: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut to = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(file)?;
    writeln!(to, "{scope} {} {agent}", started.timestamp_millis())
}

/// Whether a record was kept of the job `pid`.
pub(crate) fn has_job(data_dir: &Path, pid: u32) -> bool {
    job_file(data_dir, pid).is_file()
}

/// What to add to the word that a detached job is gone, for `waiter`, when the group it ran in
/// was ended for memory. The caps are those of the agent that started it. Where that is the one
/// that waits, it is then told: its hook does not count that end again. Blocks, a few seconds at
/// most.
pub(crate) fn job_ended(
    data_dir: &Path,
    waiter: &str,
    pid: u32,
    started: DateTime<Utc>,
) -> Option<String> {
    let kept = std::fs::read_to_string(job_file(data_dir, pid)).ok()?;
    let (scope, starter) = job_record(&kept, started)?;
    let since = started.timestamp();
    if !asked_twice(|| groups::scope_ended_for_memory(scope, since), ASK_AGAIN) {
        return None;
    }
    let line = std::fs::read_to_string(data_dir.join(COMMAND_LIMITS)).unwrap_or_default();
    Some(counted(
        data_dir,
        slice_of(starter).as_ref(),
        command_cap(&line),
        starter == waiter,
    ))
}

fn asked_twice(ask: impl Fn() -> bool, pause: Duration) -> bool {
    ask() || {
        std::thread::sleep(pause);
        ask()
    }
}

/// The scope of this job and the agent that started it: a record of an earlier job with the
/// same pid is not it.
fn job_record(kept: &str, started: DateTime<Utc>) -> Option<(&str, &str)> {
    let mut words = kept.split_whitespace();
    let (scope, at, agent) = (words.next()?, words.next()?, words.next()?);
    (at.parse() == Ok(started.timestamp_millis())).then_some((scope, agent))
}

/// The words for a job ended for memory. `own`: the agent that waits is the one of `slice`, and
/// one end of it is marked as told. The mark is a number, not which command: when the hook has
/// told one end and another is still untold as the host looks, that other one is taken for the
/// job's.
fn counted(
    data_dir: &Path,
    slice: Option<&(String, SliceMemory)>,
    command: Option<u64>,
    own: bool,
) -> String {
    let mut caps = Vec::new();
    if let Some(command) = command {
        caps.push(format!("one command {} GB", gb(command)));
    }
    if let Some((slice, memory)) = slice {
        if let Ok(all) = memory.max.trim().parse() {
            let whose = match own {
                true => "all yours",
                false => "its agent's commands",
            };
            caps.push(format!("{whose} together {} GB", gb(all)));
        }
        let mark = data_dir.join(format!("{ENDED}{slice}"));
        let (mut had, agents_own) = read_mark(&mark);
        if own && had < count(&memory.events, "oom_group_kill") {
            had += 1;
            let _ = super::replace(&mark, &format!("{had} {agents_own}\n"));
        }
    }
    let caps = match caps.is_empty() {
        true => String::new(),
        false => format!(" (at most: {})", caps.join(", ")),
    };
    format!(
        "the group of the command that started it was ended for memory{caps}; the same start is \
         likely to end the same way"
    )
}

/// Remove what was kept of jobs that are gone: `wanted` says of a pid that it runs or that
/// something waits on it.
pub(crate) fn sweep_jobs(data_dir: &Path, wanted: impl Fn(u32) -> bool) {
    let Ok(dir) = std::fs::read_dir(data_dir.join("run")) else {
        return;
    };
    for entry in dir.flatten() {
        let name = entry.file_name();
        let pid = name
            .to_str()
            .and_then(|n| n.strip_suffix(".job")?.parse().ok());
        let Some(pid) = pid else {
            continue;
        };
        let age = entry.metadata().and_then(|m| m.modified());
        let old = age.is_ok_and(|at| at.elapsed().is_ok_and(|a| a >= JOB_KEPT));
        if old && !wanted(pid) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The agent's slice and what its files say. A scratch host's agents are in a group of its own.
fn slice_of(agent: &str) -> Option<(String, SliceMemory)> {
    [false, true].into_iter().find_map(|scratch| {
        let slice = agent_slice(scratch, agent);
        let memory = groups::slice_memory(&slice)?;
        Some((slice, memory))
    })
}

fn count(text: &str, key: &str) -> u64 {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')?.parse::<u64>().ok())
        .unwrap_or(0)
}

/// What was last told: commands ended whole, and ends by the agent's own limit.
fn read_mark(mark: &Path) -> (u64, u64) {
    let had = std::fs::read_to_string(mark).unwrap_or_default();
    let mut had = had.split_whitespace().map(|n| n.parse().unwrap_or(0));
    (had.next().unwrap_or(0), had.next().unwrap_or(0))
}

/// The word for `agent`, when its slice counts a command ended since the last look.
pub(crate) fn word(data_dir: &Path, agent: &str) -> Option<Word> {
    let (slice, memory) = slice_of(agent)?;
    let line = std::fs::read_to_string(data_dir.join(COMMAND_LIMITS)).unwrap_or_default();
    look(data_dir, &slice, &memory, command_cap(&line))
}

/// What the line gives each command, when there is one.
fn command_cap(line: &str) -> Option<u64> {
    let after = line.split_once("MemoryMax t ")?.1;
    after.split_whitespace().next()?.parse().ok()
}

fn look(data_dir: &Path, slice: &str, memory: &SliceMemory, command: Option<u64>) -> Option<Word> {
    // Every command ended whole, and how often the agent's own limit was what ran out.
    let now = (
        count(&memory.events, "oom_group_kill"),
        count(&memory.local, "oom"),
    );
    let mark = data_dir.join(format!("{ENDED}{slice}"));
    let mut had = read_mark(&mark);
    // A count that went back is a new slice's.
    if now.0 < had.0 || now.1 < had.1 {
        had = (0, 0);
    }
    let (ended, agents_own) = (now.0 - had.0, now.1 - had.1);
    if ended == 0 {
        return None;
    }
    let mut text = "agent-fleet: a command of yours was ended because it went over a memory limit \
                    (exit 137), a background one too. Run it smaller or in parts: a retry as it \
                    is is likely to end the same way."
        .to_string();
    // `memory.max` says `max` where there is no limit.
    let cap = |text: &str| text.trim().parse::<u64>().ok().map(gb);
    let (command, agent, all) = (command.map(gb), cap(&memory.max), cap(&memory.all_max));
    text += &match (agents_own, command, agent, all) {
        (0, Some(command), _, Some(all)) => {
            format!(" One command may use at most {command} GB, and all agents together {all} GB.")
        }
        (n, _, Some(agent), _) if n == ended => {
            format!(" All your commands together may use at most {agent} GB.")
        }
        (n, Some(command), Some(agent), _) if n > 0 => {
            format!(" One command may use at most {command} GB, all yours together {agent} GB.")
        }
        _ => String::new(),
    };
    Some(Word {
        text,
        mark,
        now: format!("{} {}\n", now.0, now.1),
    })
}

fn gb(bytes: u64) -> String {
    match bytes % GB {
        0 => (bytes / GB).to_string(),
        _ => format!("{:.1}", bytes as f64 / GB as f64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(kills: u64, agents_own: u64) -> SliceMemory {
        SliceMemory {
            events: format!("low 0\noom 9\noom_kill 40\noom_group_kill {kills}\n"),
            local: format!("low 0\noom {agents_own}\noom_kill 0\noom_group_kill 0\n"),
            max: format!("{}\n", 24 * GB),
            all_max: format!("{}\n", 53 * GB),
        }
    }

    fn said(dir: &Path, kills: u64, agents_own: u64) -> Option<String> {
        let line = format!("MemoryMax t {} MemorySwapMax t 0", 16 * GB);
        let word = look(
            dir,
            "af-s:a.slice",
            &memory(kills, agents_own),
            command_cap(&line),
        )?;
        let text = word.text.clone();
        word.told();
        Some(text)
    }

    #[test]
    fn a_rise_is_said_once_and_names_the_limit_it_can_tell() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert_eq!(said(d, 0, 0), None);
        let command = said(d, 1, 0).unwrap();
        assert!(command.contains("exit 137"), "{command}");
        let either = "One command may use at most 16 GB, and all agents together 53 GB.";
        assert!(command.ends_with(either), "{command}");
        assert_eq!(said(d, 1, 0), None);
        let agents = said(d, 2, 1).unwrap();
        let own = "All your commands together may use at most 24 GB.";
        assert!(agents.ends_with(own), "{agents}");
        let both = said(d, 4, 2).unwrap();
        assert!(
            both.ends_with("at most 16 GB, all yours together 24 GB."),
            "{both}"
        );
        // Fewer than before: a slice made since.
        assert!(said(d, 1, 0).is_some());
    }

    #[test]
    fn a_job_ended_for_memory_is_told_with_the_caps_and_the_hook_stays_silent() {
        let dir = tempfile::tempdir().unwrap();
        let slice = ("af-s:a.slice".to_string(), memory(1, 0));
        let word = counted(dir.path(), Some(&slice), Some(16 * GB), true);
        assert_eq!(
            word,
            "the group of the command that started it was ended for memory (at most: one command \
             16 GB, all yours together 24 GB); the same start is likely to end the same way"
        );
        assert!(look(dir.path(), &slice.0, &slice.1, None).is_none());
        // Another command ended beside it is still the hook's to say.
        let two = memory(2, 0);
        assert!(look(dir.path(), &slice.0, &two, None).is_some());
    }

    #[test]
    fn another_who_waits_gets_the_starters_caps_and_nothing_is_marked() {
        let dir = tempfile::tempdir().unwrap();
        let slice = ("af-s:a.slice".to_string(), memory(1, 0));
        let word = counted(dir.path(), Some(&slice), None, false);
        assert!(
            word.contains("(at most: its agent's commands together 24 GB)"),
            "{word}"
        );
        assert!(!word.contains("yours"), "{word}");
        // The starter's hook still has it to say.
        assert!(look(dir.path(), &slice.0, &slice.1, None).is_some());
    }

    #[test]
    fn only_the_record_of_this_very_job_names_its_scope() {
        let started = DateTime::from_timestamp_millis(5000).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        // None was written: limits off, or a job of before this.
        assert_eq!(job_ended(d, "agent:h/s/a", 1, started), None);
        std::fs::create_dir(d.join("run")).unwrap();
        write_job(&job_file(d, 1), "afc-1-2.scope", started, "agent:h/s/a").unwrap();
        assert!(has_job(d, 1));
        let mode = std::fs::metadata(job_file(d, 1)).unwrap().permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );
        let kept = std::fs::read_to_string(job_file(d, 1)).unwrap();
        let record = Some(("afc-1-2.scope", "agent:h/s/a"));
        assert_eq!(job_record(&kept, started), record);
        // The third has no agent: the note of today.
        for broken in [
            "",
            "afc-1-2.scope",
            "afc-1-2.scope 5000",
            "afc-1-2.scope 4000 agent:h/s/a",
            "afc-1-2.scope x agent:h/s/a",
        ] {
            assert_eq!(job_record(broken, started), None, "{broken}");
        }
    }

    #[test]
    fn a_line_that_comes_late_is_asked_for_once_more() {
        let asked = std::cell::Cell::new(0);
        let second = || {
            asked.set(asked.get() + 1);
            asked.get() == 2
        };
        assert!(asked_twice(second, Duration::ZERO));
        assert!(!asked_twice(|| false, Duration::ZERO));
    }

    #[test]
    fn what_is_kept_of_a_job_goes_an_hour_after_nothing_wants_it() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        std::fs::create_dir(&run).unwrap();
        let hours_ago = std::time::SystemTime::now() - 2 * JOB_KEPT;
        for (name, old) in [
            ("1.job", true),
            ("2.job", true),
            ("3.job", false),
            ("1.log", true),
        ] {
            let file = std::fs::File::create(run.join(name)).unwrap();
            if old {
                file.set_modified(hours_ago).unwrap();
            }
        }
        sweep_jobs(dir.path(), |pid| pid == 2);
        let mut left: Vec<String> = std::fs::read_dir(&run)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["1.log", "2.job", "3.job"]);
    }

    #[test]
    fn a_word_that_was_not_handed_over_is_said_again() {
        let dir = tempfile::tempdir().unwrap();
        let look = || look(dir.path(), "af-s:a.slice", &memory(1, 0), None);
        assert!(look().is_some() && look().is_some());
        look().unwrap().told();
        assert!(look().is_none());
    }
}
