//! A pattern for a new agent program, not a program: copy this file to `<kind>.rs`, add `mod` and
//! a line in `IN_CODE` (`src/program.rs`), and the kind can stand in a profile. Every answer here
//! is the careful one, the same an unknown kind gets, so each may stay until a live run of the
//! program shows better. Compiled in tests only: no build of the fleet holds it.

use super::account::{Account, Gate, Quota, Sessions};
use super::screen::{ProgramScreen, StateReader, USUAL, prompt_glyph_shows};
use super::start::{BeforeBrief, Coordinator, Guard, Setup, Start};
use super::{Commands, Compaction, Offer, OneShot, Program, TokenLog};

pub(super) const PROGRAM: Program = Program {
    // What a profile's `kind` says, and herdr's `agent start --kind`.
    kind: "template",
    // Its name as a person reads it.
    title: "Template",
    // `ps` and `PATH` say it. The kill guard and the search for unmanaged agents go by it.
    process: "template",
    // `Rules` or `Alone` once it has run on the fleet: `init` then writes it a profile, which must
    // stand in docs/reference/fleet.toml.
    offered: Offer::No,
    // `true` only when a prompt typed mid-turn was seen to wait for the turn's end: otherwise the
    // fleet would type into a working agent.
    queues_input: false,
    takes_in: false,
    // `After` when its hook before a compaction also fires for one that then fails.
    compaction: Compaction::Before,
    // Where it writes down what its answers cost, if the fleet can read it.
    token_log: TokenLog::No,
    // The folders under `start.home` its conversations are in: `kill` then takes a trial with a
    // home of its own for one that holds none of the fleet's.
    conversations: &[],
    // Its folder in the user's cache dir: the sweep then takes it for no agent's.
    cache_dir: None,
    // The limit after which its turn is over: the work moves at once, without the stall grace.
    ends_turn_with: None,
    // Its own reader when its `Stop` means a turn that ran to its end and its transcript tells
    // a typed prompt from a queued one.
    turn_prompt: None,
    stop_check: false,
    typed: None,
    // `Some` once its own documents or a live run show which bytes make a new line in its box.
    newline: None,
    screen: ProgramScreen {
        // A login, a trust question: name it, and who must act, and the brief is not typed on it.
        blocking: None,
        // A reader of its screen lets it run under tmux, which knows no states.
        state: StateReader::Unread,
        input_box: prompt_glyph_shows,
        // Tells a person's unsent draft from an empty box: a restart needs it.
        typed: None,
        // `true` when a rule closes the box and a status line ticks under it.
        box_closed: false,
        box_hints: false,
        // Its own words for a rate limit, no quota, a full context, an error.
        lines: &USUAL,
    },
    start: Start {
        // Another answer only for a program that reads Claude Code's or Codex's own files. MCP
        // servers by name, `browser = false` and the lean start work for those alone.
        setup: Setup::Untouched,
        // Where its skills are.
        home: None,
        // `NoBlockingScreen` once `screen.blocking` names a screen; `InputBox` when its box is
        // told apart from every dialog.
        before_brief: BeforeBrief::Nothing,
        first_message: None,
        session_file: None,
        // Mostly the flag or the settings entry that trusts a fresh tree.
        args: None,
        proof: None,
        // When it writes a limit to its log alone.
        log_flag: None,
        // With `screen.typed`, what `agent-fleet restart` needs.
        resume: None,
        resume_word: "--resume",
        says_late: false,
        command_env: None,
        // `Args` lets `agent-fleet coordinator <kind>` start it.
        coordinator: Coordinator::USUAL,
        guard: Guard::No,
        strongest: &[],
        t3code: None,
    },
    skills: None,
    account: Account {
        // A file it writes, or a run of it that prints its limits. Until then only its screen says
        // that it is out.
        quota: Quota::Unread,
        // `Floors` when a session may drain what is left and strand the others on the host.
        gate: Gate::Spent,
        // `true` when one agent at a rate limit means that all on the host are.
        shared_rate_limit: false,
        // `true` when `start.home`'s variable holds another login.
        account_per_home: false,
        // Lets the fleet see the balance of a key, for a provider in `src/provider.rs`.
        endpoint: None,
        // For one that writes another program's files; a format of its own is a new variant, and
        // a reader beside `transcripts.rs`.
        sessions: Sessions::Unknown,
    },
    version_of: None,
    model_words: None,
    asking: super::Asking::NONE,
    detaching: None,
    commands: Commands {
        // Its first words that start no session, such as `status`: the hook then lets an agent run
        // them.
        admin: &[],
        // How it answers once and exits: the hook then lets an agent in herdr ask it.
        one_shot: OneShot::No,
        // Its npm package, so that `npx` does not start it past the hook.
        package: None,
    },
    // With a command that only asks, `setup --check` says whether it is signed in.
    sign_in: None,
};

/// Each answer above is the one the fleet gives a kind it has never heard of. A question added to
/// `Program` or its parts does not compile here until it is answered.
#[test]
fn the_template_answers_as_an_unknown_program_does() {
    use super::account::{floors, own_account, sessions_of, shares_rate_limit};
    use super::screen::{Lines, input_box_shows};
    use super::start::{before_brief, resume_args, resume_command, setup_of};
    let none = "no-such-program";
    let Program {
        kind,
        title: _,
        process: _,
        offered,
        queues_input,
        takes_in,
        compaction,
        cache_dir,
        ends_turn_with,
        turn_prompt,
        stop_check,
        typed,
        newline,
        screen,
        start,
        account,
        version_of,
        model_words,
        asking,
        detaching,
        commands,
        sign_in,
        skills,
        token_log,
        conversations,
    } = PROGRAM;
    assert!(Program::of(kind).is_none(), "the template is no program");
    assert!(offered == Offer::No && !queues_input && !takes_in);
    assert!(compaction == Compaction::of(none));
    assert!(turn_prompt.is_none() && !stop_check && typed.is_none() && newline.is_none());
    assert!(matches!(token_log, TokenLog::No) && conversations.is_empty());
    assert!(cache_dir.is_none() && ends_turn_with.is_none() && version_of.is_none());
    assert!(model_words.is_none());
    assert!(detaching.is_none());
    assert!(asking.levels.is_empty() && !asking.signalled && asking.questions.is_empty());
    assert!(skills.is_none());

    let ProgramScreen {
        blocking,
        state,
        input_box,
        typed,
        box_closed,
        box_hints,
        lines,
    } = screen;
    assert!(blocking.is_none() && typed.is_none() && !box_closed && !box_hints);
    assert!(matches!(state, StateReader::Unread));
    for shown in ["› ", "❯ go", "$ ", ""] {
        assert_eq!(input_box(shown), input_box_shows(none, shown), "{shown:?}");
    }
    let usual = Lines::of(Some(none));
    assert_eq!(lines.alert_icons, usual.alert_icons);
    for said in [
        "Rate limit: retry in 5 minutes",
        "Usage limit reached",
        "Quota exhausted",
        "0% context left",
        "API Error: 500",
        "all good",
    ] {
        assert_eq!((lines.rate_limit)(said), (usual.rate_limit)(said), "{said}");
        assert_eq!(
            (lines.out_of_quota)(said),
            (usual.out_of_quota)(said),
            "{said}"
        );
        assert_eq!(
            (lines.context_full)(said),
            (usual.context_full)(said),
            "{said}"
        );
        assert_eq!((lines.error)(said), (usual.error)(said), "{said}");
    }

    let Start {
        setup,
        home,
        before_brief: before,
        first_message,
        session_file,
        args,
        proof,
        log_flag,
        resume,
        resume_word,
        says_late,
        command_env,
        coordinator,
        guard,
        strongest,
        t3code,
    } = start;
    assert!(setup == setup_of(none) && before == before_brief(none));
    assert!(home.is_none() && args.is_none() && log_flag.is_none() && t3code.is_none());
    assert!(command_env.is_none() && proof.is_none() && first_message.is_none());
    assert!(session_file.is_none());
    assert!(resume.is_none() && resume_args(none, "s", &[]).is_none());
    assert_eq!(resume_command(none, "s"), format!("{none} {resume_word} s"));
    assert!(matches!(coordinator, Coordinator::ByPath(_)) && matches!(guard, Guard::No));
    assert!(strongest.is_empty() && !says_late);

    let Account {
        quota,
        gate,
        shared_rate_limit,
        account_per_home,
        endpoint,
        sessions,
    } = account;
    assert!(matches!(quota, Quota::Unread) && endpoint.is_none());
    assert!(matches!(gate, Gate::Spent) && floors(none).is_none());
    assert_eq!(shared_rate_limit, shares_rate_limit(none));
    assert!(!account_per_home && own_account(none, &Default::default()).is_none());
    assert!(sessions == sessions_of(none));

    let Commands {
        admin,
        one_shot,
        package,
    } = commands;
    assert!(admin.is_empty() && matches!(one_shot, OneShot::No) && package.is_none());
    assert!(sign_in.is_none());
}
