//! Claude Code. In code, not a file: its settings, dialogs, screen and quota are formats of its
//! own.

use super::account::{Account, Endpoint, Gate, Quota, Sessions};
use super::screen::{
    Blocking, Lines, ProgramScreen, StateReader, USUAL, blocking_screen, chrome_lines, dialog_open,
    draft,
};
use super::start::{At, BeforeBrief, Coordinator, Guard, Old, SessionFile, Setup, Start, kept};
use super::{Commands, Compaction, Offer, OneShot, PersonalSkills, Program, SignIn, TokenLog};
use crate::event::{AgentState, Level};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod sessions;

pub(super) const CLAUDE: Program = Program {
    kind: "claude",
    title: "Claude Code",
    process: "claude",
    offered: Offer::Rules,
    queues_input: true,
    takes_in: true,
    token_log: TokenLog::Transcripts,
    conversations: &[],
    compaction: Compaction::Before,
    cache_dir: Some("claude"),
    ends_turn_with: None,
    turn_prompt: Some(crate::shown::prompted),
    stop_check: true,
    typed: Some(crate::typed::since),
    newline: Some("\n"),
    screen: ProgramScreen {
        blocking: Some(Blocking::Code(blocking)),
        state: StateReader::Plain(state),
        input_box: claude_ready,
        typed: Some(typed),
        box_closed: true,
        box_hints: false,
        lines: &LINES,
    },
    start: Start {
        setup: Setup::Claude,
        home: Some(("CLAUDE_CONFIG_DIR", ".claude")),
        before_brief: BeforeBrief::InputBox,
        first_message: Some(&["--", "{line}"]),
        session_file: Some(SessionFile {
            env: "CLAUDE_CONFIG_DIR",
            dot: ".claude",
            folders: session_folders,
            said: user_said,
        }),
        args: Some(args),
        proof: None,
        log_flag: None,
        resume: Some(resume),
        resume_word: "--resume",
        says_late: false,
        command_env: Some("CLAUDE_ENV_FILE"),
        coordinator: Coordinator::PromptFile,
        guard: Guard::OnStart(None),
        strongest: &["fable", "opus", "sonnet", "haiku"],
        t3code: Some("claudeAgent"),
    },
    skills: Some(PersonalSkills {
        var: Some("CLAUDE_CONFIG_DIR"),
        dot: ".claude",
    }),
    account: Account {
        quota: Quota::StatusLine,
        gate: Gate::Spent,
        shared_rate_limit: false,
        account_per_home: true,
        endpoint: Some(endpoint),
        sessions: Sessions::Claude,
    },
    version_of: Some(version_of),
    model_words: Some(model_words),
    asking: super::Asking {
        levels: &[
            &["--permission-mode", "acceptEdits"],
            &["--permission-mode", "auto"],
            &["--dangerously-skip-permissions"],
        ],
        signalled: true,
        questions: &["AskUserQuestion", "ExitPlanMode"],
    },
    detaching: Some(sessions::DETACHING),
    commands: Commands {
        admin: &[],
        one_shot: OneShot::Option(&["-p", "--print"]),
        package: Some("@anthropic-ai/claude-code"),
    },
    sign_in: Some(SignIn {
        status: &["auth", "status"],
        says: signed_in,
        login: "claude auth login",
    }),
};

/// `claude-opus-5-6` is `Opus 5.6`.
fn model_words(id: &str) -> Option<String> {
    let (family, version) = id.strip_prefix("claude-")?.split_once('-')?;
    // A date after the version is the build's, not a name anybody says.
    let version: Vec<&str> = version.split('-').filter(|p| p.len() < 8).collect();
    let is_number = |p: &&str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit());
    let is_named = family.starts_with(|c: char| c.is_ascii_lowercase());
    (is_named && !version.is_empty() && version.iter().all(is_number)).then(|| {
        let (first, rest) = family.split_at(1);
        format!("{}{rest} {}", first.to_ascii_uppercase(), version.join("."))
    })
}

/// Its native install keeps `…/claude/versions/<x.y.z>`, one executable each, and links
/// `claude` to one of them. An npm install runs as `node` and tells nothing.
fn version_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let numbered = name
        .split('.')
        .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let versions = path.parent()?;
    let claude = versions.parent()?;
    (numbered && versions.ends_with("versions") && claude.ends_with("claude")).then(|| name.into())
}

/// `loggedIn` of its JSON answer. The rest names the account and is never repeated.
fn signed_in(said: &str) -> Option<bool> {
    serde_json::from_str::<serde_json::Value>(said)
        .ok()?
        .get("loggedIn")?
        .as_bool()
}

pub(super) const LINES: Lines = Lines {
    context_full: |l| claude_context_pct(l).is_some_and(|p| p <= 10.0),
    session_list,
    ..USUAL
};

/// Its interrupt line is `Working`, else a dialog or a blocking screen `Blocked`, else its empty
/// input box `Idle`.
fn state(screen: &str) -> Option<AgentState> {
    let working = screen
        .lines()
        .zip(chrome_lines(Some("claude"), screen))
        .any(|(l, chrome)| chrome && l.contains("esc to interrupt"));
    if working {
        Some(AgentState::Working)
    } else if dialog_open(screen) || blocking_screen(Some("claude"), screen).is_some() {
        Some(AgentState::Blocked)
    } else {
        claude_ready(screen).then_some(AgentState::Idle)
    }
}

/// Claude Code's list of sessions (`←` in an empty box, `claude agents`). Its box takes "a task
/// for a new session", so a line typed there starts another one (#2617). Known by its headings,
/// or by what stands at the bottom: a long list in a short pane draws not all of them. A long list
/// with text in its box is known by its footer alone.
fn session_list(screen: &str) -> bool {
    list_headings(screen) || list_box(screen)
}

/// Its three headings, each a line of its own. A conversation that quotes them has a prompt or a
/// reply above them, which the list has not.
fn list_headings(screen: &str) -> bool {
    let mut headings = ["  Needs input", "  Working", "  Completed"].into_iter();
    let mut next = headings.next();
    let first = next;
    for line in screen.lines().map(str::trim_end) {
        if Some(line) == next {
            next = headings.next();
        } else if next == first && (line.starts_with("● ") || line.starts_with("❯ ")) {
            return false;
        }
    }
    next.is_none()
}

/// The last lines of the screen: the list's own input box, its rules around it, one footer below.
/// What a conversation quotes stands higher up.
fn list_box(screen: &str) -> bool {
    let rule = |l: &str| l.starts_with(&"─".repeat(10)) && l.ends_with('─');
    let mut up = screen
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    let (Some(footer), Some(below)) = (up.next(), up.next()) else {
        return false;
    };
    if !rule(below) {
        return false;
    }
    // With text typed there the footer says what `enter` does.
    footer.starts_with("enter to create")
        || footer.ends_with("? for shortcuts")
            && up
                .next()
                .and_then(|l| l.strip_prefix('❯'))
                .is_some_and(|l| l.trim() == LIST_OFFER)
            && up.next().is_some_and(rule)
}

/// What its list of sessions offers in its empty box.
const LIST_OFFER: &str = "describe a task for a new session";

/// Its box: a rule, the prompt glyph, a rule below. What the list of sessions offers in its own is
/// no text, also in a read that lost its dim style (#1390).
fn typed(ansi: &str) -> Option<String> {
    let text = box_text(ansi)?;
    let offer: String = LIST_OFFER.split_whitespace().collect();
    let offered = text == offer && list_box(&crate::program::screen::plain(ansi));
    Some(if offered { String::new() } else { text })
}

fn box_text(ansi: &str) -> Option<String> {
    let rule = |l: &str| {
        let t = l.trim();
        t.starts_with(&"─".repeat(10)) && t.ends_with('─')
    };
    let start = |plain: &[String]| {
        (1..plain.len()).rev().find(|&i| {
            rule(&plain[i - 1])
                && plain[i].trim_start().starts_with(['❯', '>'])
                && plain[i + 1..].iter().any(|l| rule(l))
        })
    };
    draft(ansi, &['❯', '>'], start, rule)
}

/// It draws its trust dialog from the top of a fresh pane: on a tall one it sits above a run of
/// blank rows, so the whole pane is read, the dialog anchored to its layout.
fn blocking(lines: &[String]) -> Option<&'static str> {
    if claude_trust_dialog(lines) {
        return Some(CLAUDE_TRUST_CAUSE);
    }
    offer_dialog(lines).then_some(CLAUDE_OFFER_CAUSE)
}

/// Why its offer of the fullscreen renderer holds an agent (#3253): the choice is a person's.
pub(crate) const CLAUDE_OFFER_CAUSE: &str = "claude offers its fullscreen renderer: answer it once in a claude of your own, then start the agent again";

/// The offer by its layout: the title on its own line, both options, and its footer as the last
/// line. Text that quotes it has the input box below, so it is no dialog.
fn offer_dialog(lines: &[String]) -> bool {
    let mut up = lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty());
    up.next() == Some("enter to confirm · esc to cancel")
        && up.next().is_some_and(|l| l.ends_with("2. not now"))
        && up.next().is_some_and(|l| l.ends_with("1. yes, try it"))
        && up.any(|l| l == "try the new fullscreen renderer?")
}

/// `tui` of its settings file came in this version, by its changelog.
const TUI_SINCE: &str = "2.1.110";

/// The variables that choose its renderer, whatever `tui` says.
pub(crate) const RENDERER_VARS: [&str; 2] = [
    "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN",
    "CLAUDE_CODE_NO_FLICKER",
];

/// What `claude --version` says for the program `path` finds, the host's `PATH` by default.
pub(crate) fn claude_version(path: Option<&str>) -> Option<String> {
    // A test never runs the operator's own program: it is told a claude that knows `tui`.
    if cfg!(test) {
        return Some("2.1.358 (Claude Code)".into());
    }
    let program = std::env::split_paths(&path.map_or_else(
        || std::env::var_os("PATH").unwrap_or_default(),
        std::ffi::OsString::from,
    ))
    .map(|dir| dir.join("claude"))
    .find(|p| p.is_file())?;
    let within = std::time::Duration::from_secs(20);
    crate::platform::tools::output_within(program.to_str()?, &["--version"], within)
}

/// The `tui` the fleet's settings file names for a claude of `version`: what the person saved
/// (`theirs`, their settings, which a spawned claude does not read), and the classic renderer,
/// whose text the multiplexer keeps, when they saved none. Always one of these two words and never
/// a text from a file: a value claude does not take drops the whole file, the fleet's guard with
/// it. None where that claude does not know the key, and where the renderer was named for the
/// start: a variable of the profile, or `tui` in the settings of one of `folders`, which the
/// fleet's file would override.
pub(crate) fn renderer<'a>(
    theirs: &Value,
    version: Option<&str>,
    asked_by_env: bool,
    folders: impl IntoIterator<Item = &'a Path>,
) -> Option<&'static str> {
    let said = version?.split_whitespace().next()?;
    if crate::version::triple(said) < crate::version::triple(TUI_SINCE) || asked_by_env {
        return None;
    }
    let names_tui = |file: std::path::PathBuf| {
        std::fs::read_to_string(file)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_some_and(|v| !v["tui"].is_null())
    };
    let mut files = folders.into_iter().flat_map(|dir| {
        ["settings.json", "settings.local.json"].map(|f| dir.join(".claude").join(f))
    });
    if files.any(names_tui) {
        return None;
    }
    let on = |name: &str| {
        let v = theirs["env"][name].as_str()?.to_ascii_lowercase();
        match v.as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        }
    };
    let [classic, fullscreen] = RENDERER_VARS;
    match (on(classic), on(fullscreen), &theirs["tui"]) {
        (Some(true), _, _) | (_, Some(false), _) => Some("default"),
        (_, Some(true), _) => Some("fullscreen"),
        (_, _, Value::Null) => Some("default"),
        (_, _, v) if v == "default" => Some("default"),
        (_, _, v) if v == "fullscreen" => Some("fullscreen"),
        _ => None,
    }
}

/// How the refusal of a claude start begins where its config would ask about the folder, before
/// any pane is made (#489).
pub(crate) const CLAUDE_WOULD_ASK: &str = "Claude Code would ask to trust";

/// Why Claude Code's folder-trust dialog holds an agent (#487): trusting a folder is the
/// operator's decision, never the fleet's.
pub(crate) const CLAUDE_TRUST_CAUSE: &str = "claude asks whether to trust this folder: the operator decides (start claude once in a worktree of the repository on this host and accept 'Yes, I trust this folder and its repository'), the fleet never answers";

/// Claude Code's own input box, ready for a brief: its top edge (a rule of `─`, which may carry
/// the session's `--name` near its end, as `──── coordinator ─`), a line starting with the
/// prompt glyph right below it, and a plain rule further down (the box's bottom edge).
pub(crate) fn claude_ready(screen: &str) -> bool {
    let rule = |l: &str| {
        let t = l.trim();
        t.chars().count() >= 10 && t.chars().all(|c| c == '─')
    };
    let top = |l: &str| {
        let t = l.trim();
        t.starts_with(&"─".repeat(10)) && t.ends_with('─')
    };
    let lines: Vec<&str> = screen.lines().collect();
    (1..lines.len()).any(|i| {
        top(lines[i - 1])
            && lines[i].trim_start().starts_with(['❯', '>'])
            && lines[i + 1..].iter().any(|l| rule(l))
    })
}

/// Claude Code 2.1's folder-trust dialog (#487), in any of its forms: its labels change with
/// the folder (a plain folder, a folder in a repository, a list of worktrees, settings that
/// grant permissions or hooks), so it is matched by its shape. A "yes" and a "no" option, each a
/// line of its own starting `yes, ` / `no, ` after the cursor and an optional `N. `; a line
/// naming trust; and the dialog's own `Accessing workspace:` title or `enter to confirm` footer
/// alone on a line. A brief or prose quoting the options lacks the title and footer.
fn claude_trust_dialog(lines: &[String]) -> bool {
    let options: Vec<&str> = lines
        .iter()
        .map(|l| {
            let l = l.trim().trim_start_matches(['❯', '>']).trim_start();
            match l.split_once(". ") {
                Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest,
                _ => l,
            }
        })
        .collect();
    let option = |label: &str| options.iter().any(|o| o.starts_with(label));
    let frame = lines.iter().any(|l| {
        let l = l.trim();
        l == "accessing workspace:" || l.starts_with("enter to confirm")
    });
    frame && lines.iter().any(|l| l.contains("trust")) && option("yes, ") && option("no, ")
}

/// Claude's `Context left until auto-compact: P%`.
fn claude_context_pct(line: &str) -> Option<f64> {
    let low = line.to_lowercase();
    let rest = low.split("context left until auto-compact:").nth(1)?;
    let rest = rest.trim_start();
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    rest[digits.len()..]
        .trim_start()
        .starts_with('%')
        .then(|| digits.parse().ok())?
}

/// (#466) Every coordinator session is named `coordinator`, a spawned root's too, unless its
/// profile already names the session.
fn args(at: &At<'_>) -> Result<Vec<String>> {
    let named = at
        .args
        .iter()
        .any(|a| a == "-n" || a == "--name" || a.starts_with("--name="));
    Ok(if at.level == Some(Level::RootCoordinator) && !named {
        vec!["--name".into(), "coordinator".into()]
    } else {
        Vec::new()
    })
}

/// The folder name for `path` under `<config dir>/projects/` and the scratch root: every char
/// that is not an ASCII letter or digit a `-`.
pub fn project_folder(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn session_folders(root: &Path, tree: &str, _: DateTime<Utc>) -> Vec<PathBuf> {
    let tree = project_folder(&crate::scan::real(tree));
    vec![root.join("projects").join(tree)]
}

fn user_said(entry: &Value) -> Option<&Value> {
    (entry["type"] == "user" && entry["message"]["role"] == "user")
        .then(|| &entry["message"]["content"])
}

fn resume(session: &str, args: &[String]) -> Vec<String> {
    let mut out = vec!["--resume".to_string(), session.to_string()];
    out.extend(kept(args, |a| match a {
        "-c" => Old::Drop,
        "--resume" | "-r" | "--session-id" | "--from-pr" => Old::DropWithValue,
        a if a.starts_with("--resume=") || a.starts_with("--session-id=") => Old::Drop,
        _ => Old::Keep,
    }));
    out
}

fn endpoint(_: &[String], env: &BTreeMap<String, String>) -> Option<Endpoint> {
    Some(Endpoint {
        url: env.get("ANTHROPIC_BASE_URL")?.clone(),
        key_var: "ANTHROPIC_AUTH_TOKEN".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::tests::{CLAUDE_TRUST, READY_BOX};

    /// As Claude Code 2.1.358 drew it in a trial that forced it.
    const OFFER: &str = "────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────\n\
  Try the new fullscreen renderer?\n\
\n\
  · Flicker-free output: no more flashing during long responses\n\
  · Mouse support: click to move your cursor or expand results\n\
  · Selected text auto-copies to your clipboard\n\
\n\
  ❯ 1. Yes, try it\n\
    2. Not now\n\
\n\
  enter to confirm · esc to cancel\n";

    #[test]
    fn claudes_offer_of_its_renderer_is_a_blocked_cause_and_a_quote_of_it_is_none() {
        let tall = format!("{OFFER}{}", "\n".repeat(40));
        for screen in [OFFER, &tall] {
            assert_eq!(
                blocking_screen(Some("claude"), screen),
                Some(CLAUDE_OFFER_CAUSE)
            );
        }
        assert_eq!(blocking_screen(Some("codex"), OFFER), None);
        let quoted = format!("{OFFER}{READY_BOX}");
        assert_eq!(blocking_screen(Some("claude"), &quoted), None);
        let loose = "Try the new fullscreen renderer?\n";
        assert_eq!(blocking_screen(Some("claude"), loose), None);
    }

    #[test]
    fn claudes_folder_trust_dialog_is_a_blocked_cause_for_the_operator() {
        assert_eq!(
            blocking_screen(Some("claude"), CLAUDE_TRUST),
            Some(CLAUDE_TRUST_CAUSE)
        );
        // Another program's pane quoting it is prose; one phrase alone is no dialog.
        assert_eq!(blocking_screen(Some("codex"), CLAUDE_TRUST), None);
        assert_eq!(blocking_screen(None, CLAUDE_TRUST), None);
        let half = "  the dialog says: Yes, I trust this folder\n❯ \n";
        assert_eq!(blocking_screen(Some("claude"), half), None);
        // A tall pane: Claude draws from the top, blank rows below. The whole pane is read.
        let tall = format!("{CLAUDE_TRUST}{}", "\n".repeat(40));
        assert_eq!(
            blocking_screen(Some("claude"), &tall),
            Some(CLAUDE_TRUST_CAUSE)
        );
        // Its other forms in Claude Code 2.1: a folder in a repository, numbered options, and
        // the list of worktrees.
        for (yes, no) in [
            (
                "❯ 1. Yes, I trust this folder and its repository",
                "  2. No, exit",
            ),
            (
                "  Yes, I trust this folder",
                "❯ No, continue without trusting the repository",
            ),
            (
                "❯ Yes, trust every listed worktree",
                "  No, exit Claude Code",
            ),
            // Its "no" changes with what the folder's settings grant.
            (
                "  1. Yes, I trust this folder and its repository",
                "❯ 2. No, continue without these permissions",
            ),
            (
                "  Yes, I trust this folder",
                "❯ No, continue without this folder's plugins and agent hooks",
            ),
        ] {
            let screen = format!(" Accessing workspace:\n\n {yes}\n {no}\n\n enter to confirm\n");
            assert_eq!(
                blocking_screen(Some("claude"), &screen),
                Some(CLAUDE_TRUST_CAUSE),
                "{screen}"
            );
        }
        // The title or the footer alone frames it; another yes/no select is no trust dialog.
        let opts = " ❯ 1. Yes, I trust this folder\n   2. No, exit\n";
        for frame in [
            " Accessing workspace:\n",
            " enter to confirm · esc to cancel\n",
        ] {
            let screen = format!("{frame}{opts}");
            assert_eq!(
                blocking_screen(Some("claude"), &screen),
                Some(CLAUDE_TRUST_CAUSE),
                "{screen}"
            );
        }
        let select = " Do you want to proceed?\n ❯ 1. Yes, and don't ask again\n   2. No, tell Claude what to do\n enter to confirm · esc to cancel\n";
        assert_eq!(blocking_screen(Some("claude"), select), None);
        // A brief quoting the options as a numbered list, echoed with its lines: no title, no
        // footer, so no dialog.
        let listed =
            "> Claude shows:\n  1. Yes, I trust this folder and its repository\n  2. No, exit\n";
        assert_eq!(blocking_screen(Some("claude"), listed), None);
        // A brief quoting both options is prose: neither stands alone on its line.
        let quoted = "fix #487: the dialog shows ❯ No, exit / Yes, I trust this folder\nit offers \"Yes, I trust this folder\" and \"No, exit\"\n";
        assert_eq!(blocking_screen(Some("claude"), quoted), None);
    }

    /// #487: claude is ready only when its own input box shows; a dialog, a blank or any other
    /// screen is not, whatever its wording.
    #[test]
    fn claude_is_ready_only_at_its_own_input_box() {
        assert!(claude_ready(READY_BOX));
        // A session started with `--name` (the root coordinator's) shows it in the top edge,
        // as Claude Code 2.1.346 draws it.
        let named = "                     ◐ medium · /effort\n──────────────────────────────────── coordinator ─\n❯ Try \"edit <filepath> to…\"\n────────────────────────────────────────────────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n";
        assert!(claude_ready(named));
        // A brief sitting pasted in the box: still the box.
        let pasted = "──────────────\n❯ line one of the brief\n  line two\n──────────────\n";
        assert!(claude_ready(pasted));
        assert!(!claude_ready(CLAUDE_TRUST));
        assert!(!claude_ready(""));
        // A text line that only contains a rule is no top edge.
        assert!(!claude_ready(
            "  Pick one ──────────────\n❯ 1. Yes\n──────────────\n"
        ));
        // Text framed by rules, but no prompt glyph under the top one: no box.
        assert!(!claude_ready(
            "──────────────\n  Choose a theme\n──────────────\n"
        ));
        // A select under a rule, its cursor right below, but no bottom edge: no box.
        assert!(!claude_ready(
            "──────────────\n❯ 1. Yes, go ahead\n  2. No\n\n enter to confirm\n"
        ));
        assert!(!claude_ready(
            "  Welcome! Please log in.\n ❯ 1. Claude account\n"
        ));
    }
}

#[cfg(test)]
mod session_list_tests {
    use super::*;

    // The screens of the real 2.1.358 in #2617; the row's name and words replaced.
    const EMPTY: &str = r"
 ▐▛███▛█   Claude Code v2.1.358
▝▜██████▀  New sessions: Opus 5.6 · medium effort · ~/w
 ▝▝   ▝▝   nothing running

  Needs input
  Sessions that have a question or need your decision land here

  Working
  Sessions at work, even after you exit. New ones default to a git worktree

  Completed
  Finished sessions wait here for you to review
















  A different way to work with Claude: hand off a bigger task than you would chat through, and Claude organizes it in
  the sections above so you know when it needs you.

───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
❯ describe a task for a new session
───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  ? for shortcuts
";
    const ONE: &str = r"
 ▐▛███▛█   Claude Code v2.1.358
▝▜██████▀  New sessions: Opus 5.6 · medium effort · ~/w
 ▝▝   ▝▝   1 awaiting input

  Your session moved to the background · enter to open · esc to return · ctrl+c twice to exit and keep it running

  Needs input
  Sessions that have a question or need your decision land here
❯ ✻ a name        some last words                                    0s

  Working
  Sessions at work, even after you exit. New ones default to a git worktree

  Completed
  Finished sessions wait here for you to review
















  A different way to work with Claude: hand off a bigger task than you would chat through, and Claude organizes it in
  the sections above so you know when it needs you.

───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
❯ describe a task for a new session
───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  enter to return · space to reply · ctrl+x to remove · ? for shortcuts
";
    const TYPED: &str = r"
 ▐▛███▛█   Claude Code v2.1.358
▝▜██████▀  New sessions: Opus 5.6 · medium effort · ~/w
 ▝▝   ▝▝   1 awaiting input

  Needs input
  Sessions that have a question or need your decision land here
❯ ✻ a name        some last words      0s

  Working
  Sessions at work, even after you exit. New ones default to a git worktree

  Completed
  Finished sessions wait here for you to review
















  A different way to work with Claude: hand off a bigger task than you would chat through, and Claude organizes it in
  the sections above so you know when it needs you.

───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
❯ half a thought
───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  enter to create · ? for shortcuts
";

    #[test]
    fn the_list_of_sessions_is_known_by_its_headings() {
        for screen in [EMPTY, ONE, TYPED] {
            assert!(session_list(screen), "{screen}");
        }
    }

    /// Real 2.1.358, 120x14 with 12 sessions: only one heading is drawn.
    const SHORT: &str = r"
12 working

  Working
❯ ✻ a name        ok, done.      14s
  ✻ a name        ok, done.      18s

────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
❯ describe a task for a new session
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  enter to open · space to reply · ctrl+x to remove · ? for shortcuts
";
    /// The same, with words typed into the box.
    const SHORT_TYPED: &str = r"
12 working

  Working
  ✻ a name        ok, done.      26s

────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
❯ half a thought
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  enter to create · esc twice to clear · ctrl+f to find
";

    /// #1390: what the list offers in its own empty box is nobody's text, whether or not the
    /// screen was read with its style; what a person typed there is.
    #[test]
    fn the_lists_own_words_in_its_box_are_not_typed_text() {
        for screen in [TYPED, SHORT_TYPED] {
            assert_eq!(typed(screen).as_deref(), Some("halfathought"), "{screen}");
        }
        for screen in [EMPTY, ONE, SHORT] {
            assert_eq!(typed(screen).as_deref(), Some(""), "{screen}");
        }
    }

    #[test]
    fn a_list_without_its_headings_is_known_by_its_box() {
        let busy = SHORT.replace(
            "enter to open · space to reply · ctrl+x to remove",
            "session still running · ctrl+x to stop · enter to return",
        );
        for screen in [SHORT, SHORT_TYPED, &busy] {
            assert!(!list_headings(screen), "{screen}");
            assert!(session_list(screen), "{screen}");
        }
    }

    #[test]
    fn a_conversation_that_quotes_the_list_is_none() {
        let boxed = "───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────\n❯ \n───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────\n  ? for shortcuts\n";
        for said in ["● The list shows:", "❯ what is on this screen?"] {
            let quoted = format!("{said}\n{ONE}\n{boxed}");
            assert!(!session_list(&quoted), "{quoted}");
        }
        for part in [
            "  Needs input\n  Working\n",
            "Working\nCompleted\n",
            "❯ describe a task for a new session\n",
        ] {
            assert!(!session_list(&format!("{part}{boxed}")), "{part}");
        }
        // The box and the footer of a list, quoted above a conversation's own empty box.
        for screen in [SHORT, SHORT_TYPED] {
            assert!(!session_list(&format!("{screen}\n{boxed}")), "{screen}");
        }
    }
}
