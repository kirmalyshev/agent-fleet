//! xAI's Grok Build. How it is guarded: `spawn/grok.rs`. In code, not a file: its limit is told
//! by the shape of a box.

use super::account::{Account, Gate, Quota, Sessions};
use chrono::{DateTime, Utc};

use super::screen::{
    Blocking, ProgramScreen, Screen, StateReader, USUAL, bottom, prompt_glyph_shows,
};
use super::start::{BeforeBrief, Coordinator, Guard, Setup, Start};
use super::{Commands, Compaction, Offer, OneShot, Program, TokenLog};
use crate::event::{AgentState, StuckCause};

/// Its binary takes the name of the link it was started by (`grok`, `agent-host`, Cursor's
/// `cursor-agent` and `agent`), so `kill::name_program` renames the last ones.
pub(crate) const GROK: &str = "grok";

pub(super) const PROGRAM: Program = Program {
    kind: GROK,
    title: "Grok",
    process: GROK,
    offered: Offer::Alone,
    queues_input: false,
    takes_in: false,
    token_log: TokenLog::No,
    conversations: &[],
    compaction: Compaction::Before,
    cache_dir: Some("grok"),
    ends_turn_with: Some(StuckCause::Quota),
    turn_prompt: None,
    stop_check: false,
    typed: None,
    newline: Some("\x1b\r"),
    screen: ProgramScreen {
        blocking: Some(Blocking::Code(blocking)),
        state: StateReader::LimitOnly(limit),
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
        args: None,
        proof: None,
        log_flag: None,
        resume: None,
        resume_word: "--resume",
        says_late: false,
        command_env: None,
        coordinator: Coordinator::USUAL,
        guard: Guard::TreeOnly,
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
        levels: &[&["--permission-mode", "auto"]],
        signalled: false,
        questions: &[],
    },
    detaching: None,
    commands: Commands {
        admin: &["whoami", "usage", "inspect", "about"],
        one_shot: OneShot::Option(&["-p", "--single", "--prompt-file", "--prompt-json"]),
        package: None,
    },
    sign_in: None,
};

fn blocking(lines: &[String]) -> Option<&'static str> {
    grok_signin_screen(lines).then_some(GROK_SIGNIN_CAUSE)
}

/// Grok Build 2.0.25 at its account's usage limit, where herdr calls the turn done: `Blocked`
/// on quota, with no reset, as the screen names none. Anything else is herdr's to tell.
fn limit(screen: &str, _: DateTime<Utc>, _: chrono::FixedOffset) -> Option<Screen> {
    let lines: Vec<String> = screen
        .lines()
        .map(|l| l.to_lowercase().replace('’', "'"))
        .filter(|l| !l.trim().is_empty())
        .collect();
    (limit_box(&lines) || limit_line(&lines)).then_some(Screen {
        state: AgentState::Blocked,
        until: None,
        fixed: false,
        signal: "quota",
    })
}

const LIMIT: &str = "you've hit your usage limit";

/// What a line says behind Grok's `┃`, whatever side column stands left of it.
fn marked(line: &str) -> Option<&str> {
    line.rsplit_once('┃').map(|(_, said)| said.trim())
}

/// The failed turn's line as the last thing above the input box: once the agent goes on, its
/// output stands between them, and words it quotes carry no `┃`.
fn limit_line(lines: &[String]) -> bool {
    let Some(input) = lines.iter().rposition(|l| l.contains('╭')) else {
        return false;
    };
    let above = lines[..input].iter().rev().map(|l| marked(l));
    above.take_while(Option::is_some).flatten().any(|said| {
        said.strip_prefix("retry failed: ")
            .unwrap_or(said)
            .starts_with(LIMIT)
    })
}

/// The box an account's limit draws where the input box was: the title, then numbered choices
/// (`3 (○) Try Again`). What stands between depends on the plan.
fn limit_box(lines: &[String]) -> bool {
    let tail = bottom(lines, 20);
    let Some(title) = tail.iter().rposition(|l| marked(l) == Some(LIMIT)) else {
        return false;
    };
    let below = &tail[title..];
    let choice = |name: &str| {
        below.iter().filter_map(|l| marked(l)).any(|said| {
            said.starts_with(|c: char| c.is_ascii_digit())
                && said
                    .split_once(") ")
                    .is_some_and(|(_, rest)| rest.starts_with(name))
        })
    };
    !below.iter().any(|l| l.contains('╭')) && choice("view usage") && choice("try again")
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

#[cfg(test)]
mod tests {
    use super::*;

    fn reads(screen: &str) -> Option<Screen> {
        limit(
            screen,
            Utc::now(),
            chrono::FixedOffset::east_opt(0).unwrap(),
        )
    }

    /// The bottom of a real 2.0.25 pane, as `herdr agent read` gave it: a side column left of it.
    const BOX: &str = "
       │  ┃
       │  ┃  You've hit your usage limit
       │  ┃
       │  ┃  Premium gives you more Agent usage, plus Grok Bot, Grok, and X.
       │  ┃
       │  ┃  1 (○) View Usage          www.cursor.com/dashboard?tab=usage
       │  ┃  2 (○) Upgrade to Premium
       │  ┃  3 (○) Try Again           Resubmit the last prompt once you have usage again
       │  ┃
       │  ┃  ↑/↓ navigate · y copy                                   Enter:submit
       │  ┃
       │
       │  Tab:next answer  │  Esc:scrollback  │  Shift+x:dismiss            [unified]
       │
";

    /// A refused turn of a model with its own key, as 2.0.25 drew the stand-in's 429.
    const LINE: &str = "
     ❯ You are agent gk-1

  ┃  Retry failed: You've hit your usage limit: Premium gives you more Agent usage.


  ╭───────────────────────────────╮
  │ ❯                             │
  ╰───── standin · auto-review ───╯

  Shift+Tab:mode  │  Ctrl+.:shortcuts
";

    #[test]
    fn a_grok_at_its_usage_limit_is_blocked_on_quota() {
        for screen in [BOX, LINE] {
            let got = reads(screen).expect(screen);
            assert_eq!(
                (got.state, got.signal, got.until),
                (AgentState::Blocked, "quota", None)
            );
            // Neither reads as a dialog, which the host would leave to herdr.
            assert!(!crate::program::screen::dialog_open(screen), "{screen}");
        }
        assert!(reads(&BOX.replace('\'', "’")).is_some());
    }

    #[test]
    fn a_grok_that_only_speaks_of_a_limit_is_left_to_herdr() {
        let input = "  ╭──╮\n  │ ❯│\n  ╰──╯\n";
        for screen in [
            // The agent went on: its output stands under the old line.
            LINE.replace("\n\n\n  ╭", "\n\n     done\n\n  ╭"),
            // Its own words above the input box, unmarked.
            format!(
                "  You've hit your usage limit\n  1 (○) View Usage\n  3 (○) Try Again\n{input}"
            ),
            // The box's text shown to it, the input box under it.
            format!("{BOX}{input}"),
            BOX.replace("Try Again", "Something else"),
        ] {
            assert!(reads(&screen).is_none(), "{screen}");
        }
    }
}
