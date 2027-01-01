//! The agent programs the fleet knows: what is true of a program stands in one file and nowhere
//! else (#1823). Most can be a data file, `programs/<kind>.toml` (`file.rs`); one that needs code
//! is a module under `program/`. A `Program` has no default, so a new module does not compile
//! until it answers every question.
//!
//! In events, state and fleet.toml a program is its `kind`, a string. An unknown kind is allowed
//! there and has no `Program`: the caller says what holds for it.

use crate::event::StuckCause;
pub(crate) use codex::guard::GUARD as CODEX_GUARD;
#[cfg(test)]
pub(crate) use codex::guard::{stand_in as codex_stand_in, test_args as codex_guard_args};

pub(crate) mod account;
mod agy;
mod claude;
mod codex;
pub(crate) mod cursor;
pub(crate) mod devin;
mod file;
pub(crate) mod grok;
pub(crate) mod screen;
pub(crate) mod start;
#[cfg(test)]
mod template;

pub use claude::project_folder;
pub(crate) use claude::{RENDERER_VARS, claude_version, renderer as claude_renderer};
pub(crate) use cursor::CURSOR;
pub(crate) use grok::GROK;

/// What a program answers about its permission prompts.
#[derive(Clone, Copy)]
pub struct Asking {
    /// The arguments of each permission level above its own default, lowest first.
    pub levels: &'static [&'static [&'static str]],
    /// It says itself that a prompt waits (a `permission` signal). One that does not is judged
    /// by its screen.
    pub signalled: bool,
    /// The tools whose prompt is a question to a person, not a request for a permission.
    pub questions: &'static [&'static str],
}

impl Asking {
    pub const NONE: Asking = Asking {
        levels: &[],
        signalled: false,
        questions: &[],
    };

    /// Whether `args` start it at its widest level, whatever else they name.
    pub fn widest(&self, args: &[String]) -> bool {
        self.levels.last().is_some_and(|l| Self::names(l, args))
    }

    /// Whether `args` hold `level`, in each spelling a program may take: a flag with one dash or
    /// two, alone or with a value that is no false.
    fn names(level: &[&str], args: &[String]) -> bool {
        const OFF: [&str; 6] = ["false", "False", "FALSE", "f", "F", "0"];
        match level {
            [flag] => args.iter().any(|a| {
                let (name, value) = a.split_once('=').unwrap_or((a, ""));
                name.starts_with('-')
                    && name.trim_start_matches('-') == flag.trim_start_matches('-')
                    && !OFF.contains(&value)
            }),
            [flag, value] => {
                let joined = format!("{flag}={value}");
                args.windows(2).any(|w| w[0] == *flag && w[1] == *value) || args.contains(&joined)
            }
            _ => false,
        }
    }

    /// The level `args` start it at, in the arguments' own words: `none` without any, the flag
    /// and value as written where its value names no level of the list, `unknown` where two are
    /// named.
    pub fn level(&self, args: &[String]) -> String {
        let mut found: Vec<String> = self
            .levels
            .iter()
            .filter(|l| Self::names(l, args))
            .map(|l| l.join(" "))
            .collect();
        for (i, arg) in args.iter().enumerate() {
            let (flag, value) = match arg.split_once('=') {
                Some((flag, value)) => (flag, Some(value)),
                None => (arg.as_str(), args.get(i + 1).map(String::as_str)),
            };
            let mut known = self.levels.iter().filter(|l| l.len() == 2 && l[0] == flag);
            if let Some(value) = value
                && let Some(first) = known.next()
                && first[1] != value
                && known.all(|l| l[1] != value)
            {
                found.push(format!("{flag} {value}"));
            }
        }
        match found.as_slice() {
            [] => "none".into(),
            [one] => one.clone(),
            _ => "unknown".into(),
        }
    }

    /// Whether a start with `next` may ask a person less than one with `now` does (#3075): a
    /// higher level, or any other argument that is not the same in both, but for [`HARMLESS`].
    /// What cannot be told counts as less.
    pub(crate) fn asks_less(&self, now: &[String], next: &[String]) -> bool {
        let rank = |args| {
            let level = self.level(args);
            let at = |l: &&[&str]| l.join(" ") == level;
            match level.as_str() {
                "none" => Some(0),
                _ => self.levels.iter().position(at).map(|i| i + 1),
            }
        };
        let higher = match (rank(now), rank(next)) {
            (Some(now), Some(next)) => next > now,
            _ => self.level(now) == "unknown" || self.level(now) != self.level(next),
        };
        higher || self.others(now) != self.others(next)
    }

    /// The flags of `args`, each with its values, less the levels', the [`HARMLESS`] ones and
    /// the opening prompt.
    fn others(&self, args: &[String]) -> std::collections::BTreeSet<Vec<String>> {
        let mut flags: Vec<Vec<String>> = Vec::new();
        for arg in args.iter().take_while(|a| *a != "--") {
            match (arg.starts_with('-'), flags.last_mut()) {
                (true, _) => flags.push(arg.splitn(2, '=').map(str::to_string).collect()),
                (false, Some(flag)) => flag.push(arg.clone()),
                (false, None) => {}
            }
        }
        flags.retain(|f| {
            !HARMLESS.contains(&f[0].as_str()) && !self.levels.iter().any(|l| l[0] == f[0])
        });
        flags.into_iter().collect()
    }
}

/// Flags that change nothing of what a program asks: its model, its effort, its session.
const HARMLESS: [&str; 7] = [
    "--model",
    "-m",
    "--effort",
    "--resume",
    "--continue",
    "--session-id",
    "--fork-session",
];

pub(crate) struct Program {
    /// Its name in fleet.toml, in events, and as herdr calls it.
    pub kind: &'static str,
    /// Its name as a person reads it.
    pub title: &'static str,
    /// Its process's name, and its executable's on `PATH`. Unlike the kind for cursor alone.
    pub process: &'static str,
    pub offered: Offer,
    /// Whether it takes a prompt typed mid-turn and reads it at the next turn boundary. Any
    /// other program is never typed into while busy.
    pub queues_input: bool,
    /// Whether a T3 Code chat of it may be taken in (#2193): the fleet's line was tried into
    /// one. Any other is listed only.
    pub takes_in: bool,
    /// The hook signal that proves a compaction of its context.
    pub compaction: Compaction,
    /// Its own directory in the user's cache dir, which no agent owns, whatever its name.
    pub cache_dir: Option<&'static str>,
    /// The limit its own notice ends a turn with, for good or for longer than the stall grace:
    /// waiting that out would only leave the work parked.
    pub ends_turn_with: Option<StuckCause>,
    /// The tell that was the prompt of the turn its `Stop` hook just ended, read from the
    /// session's transcript (#2160); `None`: it does not prove that, so the tell is rung again.
    pub turn_prompt: Option<fn(&std::path::Path) -> Option<String>>,
    /// Its `Stop` hook can refuse the end of a turn and hands over the last message and the
    /// transcript, so the check for a step left without a card runs there (#1538).
    pub stop_check: bool,
    /// What a person typed in its session since a byte of the transcript (#2509), and where the
    /// read ended; `None`: not known, and nothing typed in its pane is kept.
    pub typed: Option<crate::typed::Since>,
    /// What Shift+Enter in its pane types (#2093): the bytes its input box takes for a new line;
    /// `None`: not known, and the terminal's own Enter goes to it.
    pub newline: Option<&'static str>,
    /// How its screen is read.
    pub screen: screen::ProgramScreen,
    /// How it is started, resumed and made the coordinator.
    pub start: start::Start,
    /// Where it reads the person's own skills, for one that `setup` may give a skill (#2192).
    pub skills: Option<PersonalSkills>,
    /// Where its quota is read, and whose sessions it leaves.
    pub account: account::Account,
    /// The version of the program whose executable is `path`, for an installation that keeps one
    /// per version side by side; `None` when its path does not tell.
    pub version_of: Option<fn(&std::path::Path) -> Option<String>>,
    /// A model id of its token counts in the words the board shows (#3258), `None` for one it
    /// has no words for; `None`: its ids are shown as they are written.
    pub model_words: Option<fn(&str) -> Option<String>>,
    /// How it asks for permissions, and how far it can be let go without (#2894).
    pub asking: Asking,
    /// How a session of it can go on apart from its pane (#2409); `None`: it cannot, and a pane
    /// at its shell is proof that the session ended.
    pub detaching: Option<Detaching>,
    /// Which of its command lines are no session.
    pub commands: Commands,
    /// How `setup --check` asks it whether it is signed in; `None`: the fleet cannot tell.
    pub sign_in: Option<SignIn>,
    /// Where a host counts the tokens it spent (#1721).
    pub token_log: TokenLog,
    /// The folders its conversations are in, under the folder `start.home` names; empty: not
    /// known, and that folder says nothing of whose they are.
    pub conversations: &'static [&'static str],
}

type FolderOf = fn(&dyn Fn(&str) -> Option<String>) -> Option<std::path::PathBuf>;
type HeldBy = fn(&std::path::Path, u32) -> anyhow::Result<Option<(String, i64)>>;

/// The records a program keeps of its sessions, for one whose session can outlive the pane it
/// ran in (#2409).
pub(crate) struct Detaching {
    /// The folder they are in, from the environment of one of its processes.
    pub folder: FolderOf,
    /// The session its process `pid` says it holds, and when it wrote that, in ms; `Ok(None)`: it
    /// wrote no such record.
    pub held: HeldBy,
    /// All it wrote of its sessions. `Err`: a record is there and cannot be read.
    pub records: fn(&std::path::Path) -> anyhow::Result<Records>,
    /// Why each record that cannot be read cannot; empty when `records` reads them all.
    pub unreadable: fn(&std::path::Path) -> Vec<String>,
    /// Whether it ever ran a session in the background: where not, no other record is read.
    pub has_background: fn(&std::path::Path) -> bool,
    /// Whether its record of the process `pid` says a background session.
    pub background: fn(&std::path::Path, u32) -> bool,
    /// The variable that names its folder, when a person set one.
    pub folder_var: &'static str,
    /// Its commands that end a session, and that also take what the session left.
    pub stop: &'static str,
    pub remove: &'static str,
    /// In the environment of a shell it started: the session that started it.
    pub shell_session: &'static str,
    /// In the same environment: a folder beside which the shells' output is written, in `tasks`.
    pub shell_notes: &'static str,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Records {
    /// What it wrote of sessions that run; one may have ended since.
    pub live: Vec<Live>,
    /// `(from, to)`: the session `from` went on as `to`, moved by the program itself. A copy a
    /// person started is not one.
    pub moved: Vec<(String, String)>,
    /// The sessions whose own record says they began in the background (#2619).
    pub born: std::collections::HashSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Live {
    pub session: String,
    pub pid: u32,
    /// When it wrote that the session began, in ms: a process started later has only the pid.
    pub since_ms: i64,
    /// What `stop` and `remove` take; `None`: they take no such session.
    pub job: Option<String>,
    /// Not in a turn.
    pub at_rest: bool,
    /// It may have a worktree of its own, which `remove` would delete.
    pub own_worktree: bool,
}

/// Where a program writes down what its answers cost.
#[derive(Clone, Copy)]
pub(crate) enum TokenLog {
    /// Nowhere the fleet reads: the totals its work is in say they are partial.
    No,
    /// Claude Code's transcripts, under each config dir's `projects`.
    Transcripts,
    /// Codex's rollout files, under the folder this gives for the user's home.
    Rollouts(fn(&std::path::Path) -> std::path::PathBuf),
}

/// `$var` when the program reads it, else `dot` under the home directory; `skills/` is in it.
#[derive(Clone, Copy)]
pub(crate) struct PersonalSkills {
    pub var: Option<&'static str>,
    pub dot: &'static str,
}

/// A run of the program that only says whether it is signed in.
pub(crate) struct SignIn {
    pub status: &'static [&'static str],
    /// Its answer read; `None` when it proves neither.
    pub says: fn(&str) -> Option<bool>,
    /// The command a person signs in with.
    pub login: &'static str,
}

/// The command lines of a program that start no session: the hook that refuses an agent outside
/// herdr lets them pass.
pub(crate) struct Commands {
    /// First words that only look or set up, beside those of every program (`--version`, `doctor`,
    /// `auth status`: `kill/hook.rs`).
    pub admin: &'static [&'static str],
    /// A run that answers and exits.
    pub one_shot: OneShot,
    /// Its npm package: `npx` and the like start the program too.
    pub package: Option<&'static str>,
}

/// How a program is told to answer once and exit.
pub(crate) enum OneShot {
    /// It cannot, or nobody has looked: each run counts as a session.
    No,
    /// Any of these options, wherever it stands.
    Option(&'static [&'static str]),
    /// This word, before any other that is not an option.
    Word(&'static str),
}

/// Whether `init` looks for the program and writes it a profile.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Offer {
    No,
    /// With a place in the example rules and their fallback chain.
    Rules,
    /// Outside that chain: its profile is the default only when no other program is there.
    Alone,
}

/// Which hook tells that a program compacted its context.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compaction {
    /// The one before it (`compacting`): the program compacts whenever that fires.
    Before,
    /// Only the one after it (`compacted`): the program fires the other for every attempt, a
    /// failed one included, so that one says nothing (#651).
    After,
}

impl Compaction {
    /// The compaction signal of the program of `kind`; an unknown one's is `Before`.
    pub fn of(kind: &str) -> Self {
        Program::in_code(kind).map_or(Compaction::Before, |p| p.compaction)
    }
}

/// The programs that are code, each because a file cannot say all of it (its module's head).
const IN_CODE: [&Program; 6] = [
    &claude::CLAUDE,
    &codex::CODEX,
    &devin::DEVIN,
    &agy::AGY,
    &cursor::PROGRAM,
    &grok::PROGRAM,
];

/// Every program this machine knows, in the order `init` lists them.
pub(crate) fn all() -> &'static [&'static Program] {
    &file::registry().all
}

/// The process name of every program: anything running one outside a pane is unmanaged.
pub(crate) fn processes() -> &'static [&'static str] {
    &file::registry().processes
}

/// Every program this machine knows, and where it comes from: `built-in`, `shipped` or `local`.
pub(crate) fn listed() -> Vec<(&'static str, &'static str)> {
    let source = |p: &&Program| (p.kind, file::source(p.kind));
    all().iter().map(source).collect()
}

/// The programs of this machine's own folder, with their files.
pub(crate) fn local() -> &'static [(&'static str, std::path::PathBuf)] {
    &file::registry().local
}

/// Why `kind` cannot be started on this machine; `None` when the fleet knows it.
pub(crate) fn unknown(kind: &str) -> Option<String> {
    if Program::of(kind).is_some() {
        return None;
    }
    let folder = file::folder().map_or_else(
        || "the programs folder".to_string(),
        |d| d.display().to_string(),
    );
    let why = refused()
        .iter()
        .find(|(file, _)| file.file_stem().is_some_and(|s| s == kind))
        .map_or_else(String::new, |(_, why)| {
            format!(" (the file there was refused: {why})")
        });
    Some(format!(
        "kind \"{kind}\" is no program the fleet knows: put {kind}.toml in {folder} and restart \
         the host{why}"
    ))
}

/// The files of this machine's own folder that are no program, and why.
pub(crate) fn refused() -> &'static [(std::path::PathBuf, String)] {
    &file::registry().refused
}

/// The kinds `init` looks for.
pub(crate) fn offered() -> Vec<&'static str> {
    let offered = all().iter().copied().filter(|p| p.offered != Offer::No);
    offered.map(|p| p.kind).collect()
}

impl Program {
    pub fn of(kind: &str) -> Option<&'static Program> {
        all().iter().copied().find(|p| p.kind == kind)
    }

    /// As `of`, among the programs in code alone, and reading no file: for the reducer, which
    /// asks only what no file may set.
    pub fn in_code(kind: &str) -> Option<&'static Program> {
        IN_CODE.iter().copied().find(|p| p.kind == kind)
    }

    /// The program a process of this name runs. Cursor's and Grok's processes get their name
    /// from `kill::name_program` first.
    pub fn of_process(name: &str) -> Option<&'static Program> {
        all().iter().copied().find(|p| p.process == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_found_by_its_kind_and_by_its_process() {
        for p in all() {
            assert_eq!(Program::of(p.kind).unwrap().kind, p.kind);
            assert_eq!(Program::of_process(p.process).unwrap().kind, p.kind);
        }
        assert_eq!(Program::of_process("cursor-agent").unwrap().kind, "cursor");
        assert!(Program::of_process("cursor").is_none());
        assert!(Program::of("cursor-agent").is_none());
        assert!(Program::of("bash").is_none());
    }

    #[test]
    fn a_start_asks_less_with_a_higher_level_or_an_argument_the_other_lacks() {
        let args = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        let less = |kind: &str, now: &str, next: &str| {
            let asking = Program::of(kind).unwrap().asking;
            asking.asks_less(&args(now), &args(next))
        };
        let skip = "--dangerously-skip-permissions";
        for (now, next, want) in [
            ("", "--model opus", false),
            (
                "--model sonnet --resume s1 -- do it",
                "--model=opus --effort high",
                false,
            ),
            (skip, "--permission-mode auto", false),
            ("--permission-mode=auto", "--permission-mode auto", false),
            ("--permission-mode plan", "--permission-mode plan", false),
            ("", skip, true),
            ("--permission-mode auto", skip, true),
            ("--permission-mode plan", "", true),
            ("", "--allowedTools Bash", true),
            ("--disallowedTools Bash", "", true),
            ("--allowedTools Read", "--allowedTools Read Bash", true),
        ] {
            assert_eq!(less("claude", now, next), want, "{now:?} to {next:?}");
        }
        // Two levels at once: which one holds is not known, so neither is "as much".
        let both = format!("--permission-mode auto {skip}");
        assert!(less("claude", &both, &both));
        // A program whose levels the fleet does not know: only the same arguments are as much.
        assert!(!less("devin", "--x y", "--x y"));
        assert!(less("devin", "", "--x y"));
    }

    #[test]
    fn an_unknown_program_compacts_as_most_do() {
        assert!(Compaction::of("bash") == Compaction::Before);
        assert!(Compaction::of("devin") == Compaction::After);
    }
}
