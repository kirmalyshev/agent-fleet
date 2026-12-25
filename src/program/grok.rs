//! xAI's Grok Build. How it is guarded: `spawn/grok.rs`.

use super::account::{Account, Gate, Quota, Sessions};
use super::screen::{ProgramScreen, StateReader, USUAL, prompt_glyph_shows};
use super::start::{BeforeBrief, Coordinator, Setup, Start};
use super::{Commands, Compaction, Offer, OneShot, Program};

/// Its binary takes the name of the link it was started by (`grok`, `agent-host`, Cursor's
/// `cursor-agent` and `agent`), so `kill::name_program` renames the last ones.
pub(crate) const GROK: &str = "grok";

pub(super) const PROGRAM: Program = Program {
    kind: GROK,
    process: GROK,
    offered: Offer::Alone,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: Some("grok"),
    ends_turn_with: None,
    screen: ProgramScreen {
        blocking: Some(blocking),
        state: StateReader::Unread,
        input_box: prompt_glyph_shows,
        typed: None,
        box_closed: false,
        lines: &USUAL,
    },
    start: Start {
        setup: Setup::Untouched,
        home: None,
        before_brief: BeforeBrief::NoBlockingScreen,
        args: None,
        log_flag: None,
        resume: None,
        resume_word: "--resume",
        coordinator: Coordinator::No,
        t3code: None,
    },
    account: Account {
        quota: Quota::Unread,
        gate: Gate::Spent,
        shared_rate_limit: false,
        account_per_home: false,
        endpoint: None,
        sessions: Sessions::Unknown,
    },
    commands: Commands {
        admin: &["whoami", "usage", "inspect", "about"],
        one_shot: OneShot::Option(&["-p", "--single", "--prompt-file", "--prompt-json"]),
        package: None,
    },
};

fn blocking(lines: &[String]) -> Option<&'static str> {
    grok_signin_screen(lines).then_some(GROK_SIGNIN_CAUSE)
}

/// The version the fleet's guard was proven on (`scripts/grok-live-proof.sh`).
pub(crate) const PROVEN_VERSION: &str = "2.0.25";

pub(crate) const GROK_SIGNIN_CAUSE: &str = "Grok Build is not signed in on this host: \
    the operator runs its `login` there (`grok --version` of the right program starts with \
    `grok `)";

/// Grok Build 2.0.25's screen while signed out, where Enter starts a sign-in: the question on
/// a line of its own, and the last line that says anything offers to continue signed out.
fn grok_signin_screen(lines: &[String]) -> bool {
    let mut said = lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty());
    said.next()
        .is_some_and(|l| l.contains("continue signed out"))
        && said.any(|l| l == "choose a sign-in method")
}
