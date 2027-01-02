//! How an agent program is started, resumed and made the coordinator. Here is what the programs
//! share, and the questions the fleet asks by `kind`; an unknown kind gets the answer that stands
//! here.

use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, Utc};

use super::Program;
use crate::event::Level;

/// The seconds after which `hook bash` refuses, for a program that passes a call whose hook runs
/// over its limit. A variable, not a flag: an older binary after a roll back reads past it.
pub(crate) const HOOK_SECS: &str = "AGENT_FLEET_HOOK_SECS";

/// The mark of an agent that asks nothing, for its guard (`kill::wide`): the fleet's own start
/// puts it where only the hook reads it, or where a command the agent runs cannot change it.
pub(crate) const WIDE: &str = "AGENT_FLEET_WIDE";
/// The tree and the scratch folder of such an agent, for a program that names neither to its
/// hook. Read for that program alone.
pub(crate) const TREE: &str = "AGENT_FLEET_TREE";
pub(crate) const SCRATCH: &str = "AGENT_FLEET_SCRATCH";

/// How the fleet starts one program.
pub(crate) struct Start {
    pub setup: Setup,
    /// The variable that moves its own folder, and that folder's name in the home directory; a
    /// checkout has one of that name too. `None`: the fleet does not know where its skills are.
    pub home: Option<(&'static str, &'static str)>,
    pub before_brief: BeforeBrief,
    /// The arguments that give the program a first message, `{line}` in them replaced by the
    /// line that names the brief's file: a spawn then types no brief (#3290). `None`: it is
    /// not known to take one, and the brief is typed once it rests at its prompt.
    pub first_message: Option<&'static [&'static str]>,
    /// Where its sessions write what they were told (`first_turn`). `None`: not known.
    pub session_file: Option<SessionFile>,
    /// The arguments a start in a fresh tree needs beside the profile's own, once whatever else
    /// it needs is done: mostly the answer to "do you trust this folder?", which would hold the
    /// brief.
    pub args: Option<StartArgs>,
    /// What must be true of a start before the program runs, asked of its final arguments: at a
    /// spawn and at every resume. It gives the arguments this version needs beside them; an `Err`
    /// keeps it from starting.
    pub proof: Option<Proof>,
    /// The flag that names its log file, for a program that writes a failure only there: the
    /// host gives each agent a file it can watch, and a profile may not choose one.
    pub log_flag: Option<&'static str>,
    /// The arguments that take up a session again with those it was started with. `None`: it
    /// cannot be restarted with its conversation kept.
    pub resume: Option<ResumeArgs>,
    /// The word before a session's id that resumes it, in a command shown to a person.
    pub resume_word: &'static str,
    /// Resumed, it tells herdr its session only at its next turn: seen with the program.
    pub says_late: bool,
    pub coordinator: Coordinator,
    pub guard: Guard,
    /// The variable that names a file this program's shell runs before each command, so the
    /// fleet can act on the command alone, not the program (`spawn::pane::goes_first`).
    /// `None`: it has no such thing, and its commands rank as the program does.
    pub command_env: Option<&'static str>,
    /// Its models' names, the strongest first; empty where nothing needs to choose one.
    pub strongest: &'static [&'static str],
    /// The provider T3 Code runs it as. `None`: T3 Code does not start it.
    pub t3code: Option<&'static str>,
}

pub(crate) type StartArgs = fn(&At<'_>) -> Result<Vec<String>>;
/// The session's id and the arguments it was started with.
pub(crate) type ResumeArgs = fn(&str, &[String]) -> Vec<String>;

/// Where a program is started: what `Start::args` may look at.
pub(crate) struct At<'a> {
    /// The agent's tree as given, and with every link in it resolved.
    pub tree: &'a str,
    pub real: String,
    /// The home directory; a test's own.
    pub home: Option<&'a Path>,
    pub level: Option<Level>,
    /// The agent's own scratch folder, its `TMPDIR`.
    pub scratch: Option<&'a Path>,
    /// The profile's arguments.
    pub args: &'a [String],
    /// Whether the program gets these arguments: T3 Code starts it itself, with a model alone.
    pub given: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Proof {
    /// The variables that pick the program's config: the pane's shell tells them (`Told`).
    pub env: &'static [&'static str],
    pub ask: fn(&Final) -> Result<Vec<String>>,
}

/// What a program is given of some variables, by the shell that starts it. `None`: unset, or not
/// exported.
pub(crate) type Told = std::collections::BTreeMap<String, Option<String>>;

/// A start as it will be: what `Start::proof` may look at.
pub(crate) struct Final {
    /// Every argument, in its order.
    pub args: Vec<String>,
    pub folder: String,
    /// What is set and taken out on top of this process's environment.
    pub env: std::collections::BTreeMap<String, String>,
    pub unset: Vec<String>,
    /// What the program gets whatever `env`, `unset` and this process say. `None`: nobody knows,
    /// so a question may be to another config than the start's.
    pub told: Option<Told>,
    /// The very file that will start. `None`: none was found.
    pub program: Option<PathBuf>,
}

/// `path`'s `name`, the one a shell would start.
pub(crate) fn on(path: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// The file a shell with `env` on top of this process's environment starts for `kind`. Where
/// `bin`, the agent's own folder of links, is on that `PATH`, it is the link in it, also when a
/// wrapper that runs by now put another folder before it.
pub(crate) fn found(kind: &str, env: &Env, bin: Option<&Path>) -> Option<PathBuf> {
    let word = Program::of(kind)?.process;
    let (own, home) = machine();
    let path = full(env, home.as_deref()).remove("PATH").map(Into::into);
    let path: std::ffi::OsString = path.or(own)?;
    match bin.filter(|b| std::env::split_paths(&path).any(|d| d == *b)) {
        Some(bin) => Some(bin.join(word)),
        None => on(&path, word),
    }
}

type Env = std::collections::BTreeMap<String, String>;

/// This process's `PATH` and the home folder. A test's start finds its own stand-in, never the
/// machine's program.
fn machine() -> (Option<std::ffi::OsString>, Option<PathBuf>) {
    if cfg!(test) {
        let base = crate::tmpdir::base();
        (base.as_ref().map(|b| b.join("bin").into()), base)
    } else {
        (std::env::var_os("PATH"), crate::tmpdir::home())
    }
}

/// `env` with each `~/` at the start of a value written out.
fn full(env: &Env, home: Option<&Path>) -> Env {
    let full = |v: &String| match (v.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => v.clone(),
    };
    env.iter().map(|(k, v)| (k.clone(), full(v))).collect()
}

/// Runs the program's `proof` of `program`, the file that will start, on a thread of its own: it
/// may wait for the program's answer. What it returns goes behind `args`.
pub(crate) async fn proved(
    kind: &str,
    program: Option<PathBuf>,
    told: Option<Told>,
    args: &[String],
    folder: &str,
    env: &Env,
    unset: &[String],
) -> Result<Vec<String>> {
    let Some(proof) = Program::of(kind).and_then(|p| p.start.proof) else {
        return Ok(Vec::new());
    };
    let start = Final {
        args: args.to_vec(),
        folder: folder.into(),
        told,
        program,
        env: full(env, machine().1.as_deref()),
        unset: unset.to_vec(),
    };
    tokio::task::spawn_blocking(move || (proof.ask)(&start)).await?
}

/// Whose settings the fleet can read and replace for one run (`lean.rs`): a format, so another
/// program with the same one gives the same answer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Setup {
    /// It starts with the operator's own, whatever they hold.
    Untouched,
    /// Claude Code's `settings.json` and `.claude.json`: it starts lean, keeps MCP servers by
    /// name, says which folders it trusts, and runs the fleet's hooks and status line.
    Claude,
    /// Codex's `config.toml`: its browser servers are switched off by `-c`.
    Codex,
}

/// What must be seen on the screen before the brief is typed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BeforeBrief {
    /// Nothing: no startup screen of it is known to take keys as answers.
    Nothing,
    /// None of its known blocking screens shows.
    NoBlockingScreen,
    /// Its own input box shows, before every key. Stricter: a dialog with a new wording holds the
    /// brief too (#487).
    InputBox,
}

/// How the program is started as the coordinator. Whether it may be is `coordinates`.
#[derive(Clone, Copy)]
pub(crate) enum Coordinator {
    /// By `setup::claude_argv`: the prompt from a file, in a pane or here. It can hand the role
    /// to a fresh session of itself.
    PromptFile,
    /// With these arguments, `{prompt}` and `{opening}` in them replaced by the prompt and the
    /// first message. In the current terminal only.
    Args(&'static [&'static str]),
    /// The same, with `{prompt}` one line that names the prompt's file: any program that takes a
    /// first message can read it.
    ByPath(&'static [&'static str]),
}

impl Coordinator {
    /// What a program needs no answer of its own for.
    pub(crate) const USUAL: Coordinator = Coordinator::ByPath(&["--", "{prompt} {opening}"]);

    /// Whether `agent-fleet coordinator` had a start for it before the guard was asked about.
    pub(crate) fn before_the_rule(&self) -> bool {
        !matches!(self, Coordinator::ByPath(_))
    }
}

/// Where the fleet's guard (`hook bash`) reaches the program.
#[derive(Clone, Copy)]
pub(crate) enum Guard {
    /// Nowhere by the fleet's doing.
    No,
    /// Nowhere by the fleet's doing, but a person can add its hook to the program's settings
    /// (GUIDE, "Wire the agents"). The fleet does not read whether one did.
    ByHand,
    /// In a worktree of the agent's own: it is a file there, and a person's checkout gets none.
    InTree,
    /// The same, and a spawn refuses it anywhere else, so nobody has to be warned.
    TreeOnly,
    /// Wherever it works, since it goes with the start. What a start outside a spawn adds for
    /// it; `None` where the program's own start has it (`setup::claude_argv`).
    OnStart(Option<StartArgs>),
}

/// Where a program is started, for the question whether the guard reaches it there.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    /// In a person's checkout, no worktree of its own.
    pub checkout: bool,
    /// The program gets the fleet's arguments (`At::given`).
    pub given: bool,
}

fn reaches(p: &Program, at: Place) -> bool {
    match p.start.guard {
        Guard::No | Guard::ByHand => false,
        Guard::InTree | Guard::TreeOnly => !at.checkout,
        Guard::OnStart(_) => at.given,
    }
}

/// What `agent-fleet coordinator <program>` answers.
pub(crate) enum Fit {
    Guarded,
    /// It starts, and this is said.
    Warned(String),
    Refused(String),
}

/// The rule of `agent-fleet coordinator <program>`, whose coordinator works in place: it opens to
/// a program when the guard reaches it there. One it started before this rule goes on, with a
/// warning. A spawn and a handoff take every program: `unguarded`.
pub(crate) fn coordinates(kind: &str) -> Fit {
    const HERE: Place = Place {
        checkout: true,
        given: true,
    };
    let p = Program::of(kind);
    match p {
        Some(p) if reaches(p, HERE) => return Fit::Guarded,
        Some(p) if p.start.coordinator.before_the_rule() => return Fit::Warned(warning(p)),
        _ => {}
    }
    let can = crate::program::all().iter();
    let can: Vec<String> = can
        .filter(|p| reaches(p, HERE) || p.start.coordinator.before_the_rule())
        .map(|p| format!("`{}`", p.kind))
        .collect();
    let (last, first) = can.split_last().expect("a program can coordinate");
    let others = format!("use {} or {last}", first.join(", "));
    Fit::Refused(match p {
        None => format!("coordinator: `{kind}` is not supported; {others}"),
        Some(_) => format!(
            "coordinator: this command does not start `{kind}` yet: a coordinator works in place, \
             and the fleet's guard does not reach `{kind}` there; {others}"
        ),
    })
}

/// What is said at a start of `kind` by a spawn or a handoff, where the guard does not reach it by
/// design: of the coordinator, of a lead and of anyone in a person's checkout. It stops nothing: a
/// guard that should arrive and does not is refused by `proof`.
pub(crate) fn unguarded(kind: &str, level: Option<Level>, at: Place) -> Option<String> {
    let leads = !matches!(level, None | Some(Level::Implementer));
    let p = Program::of(kind)?;
    if at.checkout && matches!(p.start.guard, Guard::TreeOnly) {
        return None;
    }
    ((leads || at.checkout) && !reaches(p, at)).then(|| warning(p))
}

fn warning(
    Program {
        title, kind, start, ..
    }: &Program,
) -> String {
    let unless = match start.guard {
        Guard::ByHand => ", unless you added its hook yourself (GUIDE, \"Wire the agents\"): then",
        _ => ":",
    };
    format!(
        "{title} (`{kind}`) works without the fleet's guard here{unless} nothing checks \
         whether a command of its ends processes that are not its own or starts agents outside \
         the fleet. Only its instructions say so"
    )
}

/// Where a program keeps the file of a session, and what in it is a user's message.
#[derive(Clone, Copy)]
pub(crate) struct SessionFile {
    /// The variable that moves the program's own folder, and that folder's name in the home
    /// directory.
    pub env: &'static str,
    pub dot: &'static str,
    /// The folders a session started at the time, in the tree, writes into.
    pub folders: fn(&Path, &str, DateTime<Utc>) -> Vec<PathBuf>,
    /// The `content` of a line of it that is a user's message.
    pub said: fn(&serde_json::Value) -> Option<&serde_json::Value>,
}

/// What marks the line that names a brief's file, so that no later start repeats it.
pub(crate) const BRIEF_MARK: &str = "is the brief the fleet gives you";

/// The first message of an agent whose brief is the file `path`.
pub(crate) fn brief_line(path: &Path, name: &str) -> String {
    format!(
        "The file {} {BRIEF_MARK}, the agent {name}: read all of it now and follow it. \
         Read it again after your context is compacted.",
        path.display()
    )
}

/// How `kind` takes a first message, if it is known to.
pub(crate) fn first_message(kind: &str) -> Option<&'static [&'static str]> {
    #[cfg(test)]
    if TYPED_ONLY.get() {
        return None;
    }
    Program::of(kind)?.start.first_message
}

#[cfg(test)]
thread_local!(static TYPED_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// While it lives, this test's spawns type the brief, as for a program that takes no first
/// message: the typed path keeps its tests on claude's and codex's screens.
#[cfg(test)]
pub(crate) struct TypedOnly;

#[cfg(test)]
impl TypedOnly {
    pub(crate) fn here() -> Self {
        TYPED_ONLY.set(true);
        TypedOnly
    }
}

#[cfg(test)]
impl Drop for TypedOnly {
    fn drop(&mut self) {
        TYPED_ONLY.set(false);
    }
}

/// `Coordinator::Args` filled in. A `{opening}` inside the prompt stays as it is.
pub(crate) fn coordinator_args(args: &[&str], prompt: &str, opening: &str) -> Vec<String> {
    let fill = |arg: &&str| {
        let parts = arg.split("{prompt}");
        let parts: Vec<String> = parts.map(|p| p.replace("{opening}", opening)).collect();
        parts.join(prompt)
    };
    args.iter().map(fill).collect()
}

/// What happens to an argument of the old session's start (`kept`).
pub(super) enum Old {
    Keep,
    Drop,
    /// It goes with its value, if one follows.
    DropWithValue,
}

/// The arguments of the old start that the new one repeats: no session choice, no opening prompt.
pub(super) fn kept(args: &[String], old: impl Fn(&str) -> Old) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = args.iter().peekable();
    while rest.next_if(|a| !a.starts_with('-')).is_some() {}
    while let Some(a) = rest.next() {
        let what = match a.as_str() {
            "--continue" | "--fork-session" => Old::Drop,
            a => old(a),
        };
        match what {
            Old::Keep => out.push(a.clone()),
            Old::Drop => {}
            Old::DropWithValue => {
                rest.next_if(|v| !v.starts_with('-'));
            }
        }
    }
    out
}

pub(crate) fn setup_of(kind: &str) -> Setup {
    Program::of(kind).map_or(Setup::Untouched, |p| p.start.setup)
}

/// Whether the fleet reads and replaces Claude Code's settings for this program.
pub(crate) fn claude_setup(kind: &str) -> bool {
    setup_of(kind) == Setup::Claude
}

pub(crate) fn before_brief(kind: &str) -> BeforeBrief {
    Program::of(kind).map_or(BeforeBrief::Nothing, |p| p.start.before_brief)
}

/// The arguments that resume `session` with what `args` started: the old session choice and the
/// opening prompt go, everything else stays. `None` when `kind` cannot be resumed.
pub(crate) fn resume_args(kind: &str, session: &str, args: &[String]) -> Option<Vec<String>> {
    let resume = Program::of(kind)?.start.resume?;
    // Claude takes its opening after `--`; a hand start may put it first.
    let args = args.split(|a| a == "--").next().unwrap_or_default();
    Some(resume(session, args))
}

/// The command a person types to resume `session`.
pub(crate) fn resume_command(kind: &str, session: &str) -> String {
    let word = Program::of(kind).map_or("--resume", |p| p.start.resume_word);
    format!("{kind} {word} {session}")
}

pub(crate) fn says_late(kind: &str) -> bool {
    Program::of(kind).is_some_and(|p| p.start.says_late)
}

pub(crate) fn can_resume(kind: &str) -> bool {
    Program::of(kind).is_some_and(|p| p.start.resume.is_some())
}

/// The session `args` resume, as the program's own line says it.
pub(crate) fn resumed<'a>(kind: &str, args: &'a [String]) -> Option<&'a str> {
    let word = Program::of(kind)?.start.resume_word;
    let pair = args.windows(2).find(|w| w[0] == word)?;
    Some(&pair[1])
}

/// Whether the program can hand the coordinator's role to a fresh session of itself.
pub(crate) fn rotates(kind: Option<&str>) -> bool {
    kind.and_then(Program::of)
        .is_some_and(|p| matches!(p.start.coordinator, Coordinator::PromptFile))
}

/// Whether `args` choose the log file the host assigns this program (`Start::log_flag`).
pub(crate) fn chosen_log(kind: &str, args: &[String]) -> Option<&'static str> {
    let flag = Program::of(kind)?.start.log_flag?;
    let sets = |a: &String| {
        a.strip_prefix(flag)
            .is_some_and(|r| r.is_empty() || r.starts_with('='))
    };
    args.iter().any(sets).then_some(flag)
}

/// Profile arguments that would undo the lean start: claude's MCP and Chrome switches, a codex
/// `-c mcp_servers.…` override.
pub(crate) fn browser_arg_conflict<'a>(kind: &str, args: &'a [String]) -> Option<&'a str> {
    let flag = |a: &str, f: &str| a == f || a.starts_with(&format!("{f}="));
    let setup = setup_of(kind);
    args.iter()
        .find(|a| match setup {
            Setup::Claude => [
                "--mcp-config",
                "--strict-mcp-config",
                "--chrome",
                "--no-chrome",
            ]
            .iter()
            .any(|f| flag(a, f)),
            Setup::Codex => a.contains("mcp_servers"),
            Setup::Untouched => false,
        })
        .map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every program by both doors, so that no change takes one away unseen.
    #[test]
    fn who_may_coordinate() {
        let root = Some(Level::RootCoordinator);
        let here = |checkout, given| Place { checkout, given };
        let mut seen = Vec::new();
        for (kind, command, spawned, own_tree, on_t3code) in [
            ("claude", "yes", "yes", "yes", "warned"),
            ("codex", "yes", "yes", "yes", "warned"),
            ("omp", "warned", "warned", "warned", "warned"),
            ("cursor", "warned", "warned", "warned", "warned"),
            ("opencode", "no", "warned", "warned", "warned"),
            ("devin", "no", "warned", "warned", "warned"),
            ("agy", "no", "warned", "yes", "warned"),
            // A spawn in place is refused (`spawn::grok::admit`).
            ("grok", "no", "refused", "yes", "refused"),
        ] {
            let by_command = match coordinates(kind) {
                Fit::Guarded => "yes",
                Fit::Warned(why) => {
                    assert!(why.contains(kind), "{why}");
                    "warned"
                }
                Fit::Refused(why) => {
                    assert!(why.contains(kind), "{why}");
                    "no"
                }
            };
            // A spawn and a handoff refuse no other for want of a guard.
            let tree_only = matches!(Program::of(kind).unwrap().start.guard, Guard::TreeOnly);
            let by_spawn = |at: Place| match unguarded(kind, root, at) {
                None if tree_only && at.checkout => "refused",
                None => "yes",
                Some(why) => {
                    assert!(why.contains(kind), "{why}");
                    assert_eq!(why.contains("its hook yourself"), kind == "devin", "{why}");
                    "warned"
                }
            };
            assert_eq!(
                (
                    by_command,
                    by_spawn(here(true, true)),
                    by_spawn(here(false, true)),
                    by_spawn(here(true, false)),
                ),
                (command, spawned, own_tree, on_t3code),
                "{kind}"
            );
            seen.push(kind);
        }
        let mut known: Vec<&str> = crate::program::all().iter().map(|p| p.kind).collect();
        known.sort();
        seen.sort();
        assert_eq!(seen, known, "a program is missing in this list");
        assert!(matches!(coordinates("no-such-program"), Fit::Refused(_)));
    }

    #[test]
    fn an_implementer_is_warned_of_in_a_persons_checkout_only() {
        let at = |checkout| Place {
            checkout,
            given: true,
        };
        for level in [None, Some(Level::Implementer)] {
            assert!(unguarded("devin", level, at(false)).is_none());
            assert!(unguarded("devin", level, at(true)).is_some());
        }
        for level in [Level::DomainLead, Level::ImplementationLead] {
            assert!(unguarded("devin", Some(level), at(false)).is_some());
            assert!(unguarded("codex", Some(level), at(true)).is_none());
        }
    }
}
