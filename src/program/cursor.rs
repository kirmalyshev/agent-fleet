//! Cursor's CLI. In code, not a file: its trust dialog is told by its shape, and its process is
//! renamed from its argv (`kill::name_program`).

use anyhow::Result;

use super::account::{Account, Gate, Quota, Sessions};
use super::screen::{Blocking, ProgramScreen, StateReader, USUAL, prompt_glyph_shows};
use super::start::{At, BeforeBrief, Coordinator, Guard, Setup, Start};
use super::{Commands, Compaction, Offer, OneShot, Program, TokenLog};

/// It runs on its own bundled node, so both process tables give it this name
/// (`kill::name_program`).
pub(crate) const CURSOR: &str = "cursor-agent";

pub(super) const PROGRAM: Program = Program {
    kind: "cursor",
    title: "Cursor",
    process: CURSOR,
    offered: Offer::Alone,
    queues_input: false,
    takes_in: false,
    token_log: TokenLog::No,
    conversations: &[],
    compaction: Compaction::Before,
    cache_dir: Some("cursor"),
    ends_turn_with: None,
    turn_prompt: None,
    stop_check: false,
    typed: None,
    newline: Some("\n"),
    screen: ProgramScreen {
        blocking: Some(Blocking::Code(blocking)),
        state: StateReader::Unread,
        input_box: prompt_glyph_shows,
        typed: None,
        box_closed: false,
        box_hints: false,
        lines: &USUAL,
    },
    start: Start {
        setup: Setup::Untouched,
        home: None,
        before_brief: BeforeBrief::NoBlockingScreen,
        first_message: None,
        session_file: None,
        args: Some(args),
        proof: None,
        log_flag: None,
        resume: None,
        resume_word: "--resume",
        says_late: false,
        command_env: None,
        // It has no flag for a system prompt: the rules open its first message.
        coordinator: Coordinator::Args(&["{prompt}\n\n{opening}"]),
        guard: Guard::No,
        strongest: &[],
        t3code: None,
    },
    skills: None,
    account: Account {
        quota: Quota::Unread,
        gate: Gate::Spent,
        shared_rate_limit: false,
        account_per_home: false,
        endpoint: None,
        sessions: Sessions::Unknown,
    },
    version_of: None,
    model_words: None,
    asking: super::Asking {
        levels: &[&["--force"]],
        signalled: false,
        questions: &[],
    },
    detaching: None,
    commands: Commands {
        admin: &["status", "whoami", "about", "--list-models"],
        one_shot: OneShot::Option(&["-p", "--print"]),
        package: None,
    },
    sign_in: None,
};

fn blocking(lines: &[String]) -> Option<&'static str> {
    if cursor_login_screen(lines) {
        return Some(CURSOR_LOGIN_CAUSE);
    }
    cursor_trust_dialog(lines).then_some(CURSOR_TRUST_CAUSE)
}

pub(crate) const CURSOR_LOGIN_CAUSE: &str = "cursor-agent is not signed in on this host: \
    the operator runs `cursor-agent login` there";

/// cursor-agent 2026.10's screen while signed out, where any key starts a login: the title,
/// the version and `Press any key to log in...`, centred in the pane with blank rows below. It is
/// matched as the last three lines that say anything, so prose quoting it is not it.
fn cursor_login_screen(lines: &[String]) -> bool {
    let mut said = lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty());
    said.next()
        .is_some_and(|l| l.starts_with("press any key to log in"))
        && said.next().is_some_and(|l| l.starts_with('v'))
        && said.next() == Some("cursor agent")
}

const CURSOR_TRUST_CAUSE: &str = "cursor-agent asks to trust this folder: the \
    operator decides that, never the fleet";

/// cursor-agent's `Workspace Trust Required` dialog, which answers to single keys: `a` trusts the
/// folder and every MCP server of it. `--trust` should skip it. Its words are read off the
/// 2026.10.01 program, not off a captured screen: the question alone on a line, inside a border
/// or not, then an option to trust and one to quit.
fn cursor_trust_dialog(lines: &[String]) -> bool {
    let bare = |l: &String| {
        l.trim_matches(|c: char| c.is_whitespace() || "│┃|".contains(c))
            .to_string()
    };
    let mut rest = lines.iter().map(bare);
    rest.any(|l| l == "do you trust the contents of this directory?") && {
        let options: Vec<String> = rest.collect();
        options.iter().any(|l| l.contains("trust this workspace"))
            && options.iter().any(|l| l.contains("quit"))
    }
}

/// Every fresh worktree is a folder it has not seen, and it asks to trust it.
fn args(at: &At<'_>) -> Result<Vec<String>> {
    let given = at.args.iter().any(|a| a == "--trust");
    Ok((!given).then(|| "--trust".into()).into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::screen::blocking_screen;
    use crate::spawn::tests::CURSOR_LOGIN;

    #[test]
    fn cursors_login_screen_is_a_blocking_screen() {
        assert_eq!(
            blocking_screen(Some("cursor"), CURSOR_LOGIN),
            Some(CURSOR_LOGIN_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), CURSOR_LOGIN), None);
        // A screen that only quotes it, with the agent's own box below, is not it.
        let quoted = format!("{CURSOR_LOGIN}\n> ask a question\n");
        assert_eq!(blocking_screen(Some("cursor"), &quoted), None);
    }

    /// The dialog's words as the 2026.10.01 program holds them; the layout is a guess.
    #[test]
    fn cursors_trust_dialog_is_a_blocking_screen() {
        let dialog = "  Workspace Trust Required\n\n  Cursor Agent can execute code and access files in this directory.\n  Do you trust the contents of this directory?\n\n  /w/x\n\n  [a] Trust this workspace\n  [q] Quit\n";
        let boxed: String = dialog.lines().map(|l| format!("│ {l} │\n")).collect();
        for screen in [dialog, &boxed] {
            assert_eq!(
                blocking_screen(Some("cursor"), screen),
                Some(CURSOR_TRUST_CAUSE),
                "{screen}"
            );
            assert_eq!(blocking_screen(Some("claude"), screen), None);
        }
        // Prose that names it is not the dialog.
        let prose = "• It asks \"Do you trust the contents of this directory?\" with Trust this workspace or Quit.\n";
        assert_eq!(blocking_screen(Some("cursor"), prose), None);
    }
}
