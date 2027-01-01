//! How an agent program is started, resumed and made the coordinator. Here is what the programs
//! share, and the questions the fleet asks by `kind`; an unknown kind gets the answer that stands
//! here.

use std::path::Path;

use anyhow::Result;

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
    /// The arguments a start in a fresh tree needs beside the profile's own, once whatever else
    /// it needs is done: mostly the answer to "do you trust this folder?", which would hold the
    /// brief.
    pub args: Option<StartArgs>,
    /// What must be true of a start before the program runs, asked of its final arguments: at a
    /// spawn and at every resume. An `Err` keeps it from starting.
    pub proof: Option<fn(&Final) -> Result<()>>,
    /// The flag that names its log file, for a program that writes a failure only there: the
    /// host gives each agent a file it can watch, and a profile may not choose one.
    pub log_flag: Option<&'static str>,
    /// The arguments that take up a session again with those it was started with. `None`: it
    /// cannot be restarted with its conversation kept.
    pub resume: Option<ResumeArgs>,
    /// The word before a session's id that resumes it, in a command shown to a person.
    pub resume_word: &'static str,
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

/// A start as it will be: what `Start::proof` may look at.
pub(crate) struct Final {
    /// Every argument, in its order.
    pub args: Vec<String>,
    pub folder: String,
    /// What is set and taken out on top of this process's environment.
    pub env: std::collections::BTreeMap<String, String>,
    pub unset: Vec<String>,
    /// Where the program is looked for.
    pub path: std::ffi::OsString,
}

/// Runs the program's `proof`, on a thread of its own: it may wait for the program's answer.
pub(crate) async fn proved(
    kind: &str,
    args: &[String],
    folder: &str,
    env: &std::collections::BTreeMap<String, String>,
    unset: &[String],
) -> Result<()> {
    let Some(proof) = Program::of(kind).and_then(|p| p.start.proof) else {
        return Ok(());
    };
    // A test's start asks its own stand-in, never the machine's program.
    let (path, home) = if cfg!(test) {
        let base = crate::tmpdir::base();
        (base.as_ref().map(|b| b.join("bin").into()), base)
    } else {
        (std::env::var_os("PATH"), crate::tmpdir::home())
    };
    let full = |v: &String| match (v.strip_prefix("~/"), &home) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => v.clone(),
    };
    let env: std::collections::BTreeMap<_, _> =
        env.iter().map(|(k, v)| (k.clone(), full(v))).collect();
    let start = Final {
        args: args.to_vec(),
        folder: folder.into(),
        path: env.get("PATH").map(Into::into).or(path).unwrap_or_default(),
        env,
        unset: unset.to_vec(),
    };
    tokio::task::spawn_blocking(move || proof(&start)).await?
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
    /// first message. In a pane `{prompt}` is as in `ByPath`: herdr types one line.
    Args(&'static [&'static str]),
    /// The same, with `{prompt}` one line that names the prompt's file: any program that takes a
    /// first message can read it.
    ByPath(&'static [&'static str]),
}

impl Coordinator {
    /// What a program needs no answer of its own for.
    pub(crate) const USUAL: Coordinator = Coordinator::ByPath(&["--", "{prompt} {opening}"]);
}

/// Where the fleet's guard (`hook bash`) reaches the program.
#[derive(Clone, Copy)]
pub(crate) enum Guard {
    /// Nowhere by the fleet's doing.
    No,
    /// In a worktree of the agent's own: it is a file there, and a person's checkout gets none.
    InTree,
    /// Wherever it works, since it goes with the start. What a start outside a spawn adds for
    /// it; `None` where the program's own start has it (`setup::claude_argv`).
    OnStart(Option<StartArgs>),
}

/// Whether the guard reaches `p` in a checkout that is not its own worktree. `given`: the program
/// gets the fleet's arguments (`At::given`).
fn reaches_in_place(p: &Program, given: bool) -> bool {
    given && matches!(p.start.guard, Guard::OnStart(_))
}

/// Whether a program may be started as the coordinator.
pub(crate) enum Fit {
    Guarded,
    /// It may, and this is said at each start.
    Warned(String),
    Refused(String),
}

/// The one rule for a coordinator, which works in place, by each door: a program coordinates when
/// the guard reaches it there. One that coordinated before this rule goes on, with a warning.
pub(crate) fn coordinates(kind: &str, given: bool) -> Fit {
    let p = Program::of(kind);
    match p {
        Some(p) if reaches_in_place(p, given) => return Fit::Guarded,
        Some(p) if !matches!(p.start.coordinator, Coordinator::ByPath(_)) => {
            return Fit::Warned(unguarded(p));
        }
        _ => {}
    }
    let can = crate::program::all().iter().filter(|p| {
        reaches_in_place(p, true) || !matches!(p.start.coordinator, Coordinator::ByPath(_))
    });
    let can: Vec<String> = can.map(|p| format!("`{}`", p.kind)).collect();
    let (last, first) = can.split_last().expect("a program can coordinate");
    let others = format!("use {} or {last}", first.join(", "));
    Fit::Refused(match p {
        None => format!("coordinator: `{kind}` is not supported; {others}"),
        Some(_) if !given => format!(
            "coordinator: `{kind}` cannot be it here yet: the fleet's guard does not reach a \
             program that T3 Code starts"
        ),
        Some(_) => format!(
            "coordinator: `{kind}` cannot be it yet: a coordinator works in place, and the \
             fleet's guard does not reach `{kind}` there; {others}"
        ),
    })
}

/// What is said at a start of `kind` in place, a lead's say, where the guard does not reach it.
pub(crate) fn unguarded_in_place(kind: &str, given: bool) -> Option<String> {
    let p = Program::of(kind)?;
    (!reaches_in_place(p, given)).then(|| unguarded(p))
}

fn unguarded(p: &Program) -> String {
    format!(
        "{} works here without the fleet's guard: only its instructions keep it from ending \
         processes that are not its own or starting agents outside the fleet",
        p.title
    )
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

    /// The one rule, program by program. A change here changes who may hold the role.
    #[test]
    fn who_may_coordinate() {
        let fit = |kind: &str, given| match coordinates(kind, given) {
            Fit::Guarded => "guarded",
            Fit::Warned(why) => {
                assert!(why.contains("without the fleet's guard"), "{why}");
                "warned"
            }
            Fit::Refused(_) => "refused",
        };
        for (kind, here, on_t3code) in [
            ("claude", "guarded", "warned"),
            ("codex", "guarded", "refused"),
            ("omp", "warned", "warned"),
            ("cursor", "warned", "warned"),
            ("grok", "refused", "refused"),
            ("agy", "refused", "refused"),
            ("devin", "refused", "refused"),
            ("opencode", "refused", "refused"),
            ("no-such-program", "refused", "refused"),
        ] {
            assert_eq!(
                (fit(kind, true), fit(kind, false)),
                (here, on_t3code),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_start_in_place_without_the_guard_is_said() {
        for kind in ["claude", "codex"] {
            assert_eq!(unguarded_in_place(kind, true), None);
        }
        for kind in ["omp", "cursor", "opencode", "agy", "devin"] {
            let said = unguarded_in_place(kind, true).unwrap();
            let title = Program::of(kind).unwrap().title;
            assert!(said.starts_with(title) && said.contains("guard"), "{said}");
        }
        assert!(unguarded_in_place("codex", false).is_some());
    }
}
