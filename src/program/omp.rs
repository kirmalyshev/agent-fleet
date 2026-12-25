//! Oh My Pi.

use super::account::{Account, Gate, Quota, Sessions};
use super::screen::{ProgramScreen, StateReader, USUAL, prompt_glyph_shows};
use super::start::{BeforeBrief, Coordinator, Setup, Start};
use super::{Commands, Compaction, Offer, OneShot, Program};

pub(super) const OMP: Program = Program {
    kind: "omp",
    process: "omp",
    offered: Offer::Alone,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: None,
    ends_turn_with: None,
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Unread,
        input_box: prompt_glyph_shows,
        typed: None,
        box_closed: false,
        lines: &USUAL,
    },
    start: Start {
        setup: Setup::Untouched,
        home: None,
        before_brief: BeforeBrief::Nothing,
        args: None,
        log_flag: None,
        resume: None,
        resume_word: "--resume",
        coordinator: Coordinator::Args(coordinator),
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
    version_of: None,
    commands: Commands {
        admin: &[],
        one_shot: OneShot::No,
        package: None,
    },
    sign_in: None,
};

fn coordinator(prompt: String, opening: &str) -> Vec<String> {
    vec!["--append-system-prompt".into(), prompt, opening.into()]
}
