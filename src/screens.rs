//! What an agent program's screen says to the fleet: claude's input box is ready, or a startup
//! screen blocks the agent, and why. Each text stands beside the function that recognises it.
//! Pure: reading the pane is the caller's.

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

/// Why codex's unreviewed-hook startup screen blocks an agent (#368).
pub(crate) const HOOK_REVIEW_CAUSE: &str = "codex wants a hook reviewed before it runs: the operator decides (trust it in codex once, or remove the hook)";

/// Why Claude Code's folder-trust dialog holds an agent (#487): trusting a folder is the
/// operator's decision, never the fleet's.
pub(crate) const CLAUDE_TRUST_CAUSE: &str = "claude asks whether to trust this folder: the operator decides (start claude once in a worktree of the repository on this host and accept 'Yes, I trust this folder and its repository'), the fleet never answers";

/// Why codex's "Approaching rate limits" model-switch picker holds an agent (#385).
pub(crate) const SWITCH_PICKER_CAUSE: &str = "codex asks to switch models before its rate limit";

/// Startup screens that hold an agent before its brief: for each entry, the program it shows
/// in, and every phrase set must show together on one of the screen's last lines (case
/// ignored); its cause names who must act. Answering one is a security decision for the
/// operator: the fleet never types into it — no brief, no `t`, no Enter. Claude's trust dialog
/// is matched by its layout instead (`claude_trust_dialog`).
const BLOCKING_SCREENS: &[(&str, &[&[&str]], &str)] = &[
    (
        "codex",
        &[
            &["⚠", "hook", "review before"],
            &["t trust all", "enter review"],
        ],
        HOOK_REVIEW_CAUSE,
    ),
    // codex 0.172's first startup dialog for a new or changed hook.
    (
        "codex",
        &[
            &["hooks need review"],
            &["trust all and continue"],
            &["continue without trusting"],
        ],
        HOOK_REVIEW_CAUSE,
    ),
];

/// The cause of a known blocking startup screen on a `kind` agent's `screen`, if one shows.
/// Each screen is one program's: another program's pane quoting the words is never one.
pub(crate) fn blocking_screen(kind: Option<&str>, screen: &str) -> Option<&'static str> {
    let kind = kind?;
    let lines: Vec<String> = screen.lines().map(str::to_lowercase).collect();
    // Claude draws its trust dialog from the top of a fresh pane: on a tall one it sits above
    // a run of blank rows, so the whole pane is read, the dialog anchored to its layout.
    if kind == "claude" {
        return claude_trust_dialog(&lines).then_some(CLAUDE_TRUST_CAUSE);
    }
    if kind == "grok" {
        return grok_signin_screen(&lines).then_some(GROK_SIGNIN_CAUSE);
    }
    if kind == "cursor" {
        if cursor_login_screen(&lines) {
            return Some(CURSOR_LOGIN_CAUSE);
        }
        return cursor_trust_dialog(&lines).then_some(CURSOR_TRUST_CAUSE);
    }
    let tail = &lines[lines.len().saturating_sub(15)..];
    if kind == "codex" && switch_picker(tail) {
        return Some(SWITCH_PICKER_CAUSE);
    }
    BLOCKING_SCREENS
        .iter()
        .find(|(k, sets, _)| {
            *k == kind
                && sets
                    .iter()
                    .all(|set| tail.iter().any(|l| set.iter().all(|p| l.contains(p))))
        })
        .map(|(_, _, cause)| *cause)
}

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

pub(crate) const CURSOR_TRUST_CAUSE: &str = "cursor-agent asks to trust this folder: the \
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

/// codex 0.172's pre-limit model-switch picker (#385), a blocking screen too: its title alone on
/// a line, then a numbered `Keep current model` option. It shows mid-run as well, on an agent
/// that worked, so it is anchored to its layout: a worker's prose naming it, wrapped or not,
/// is no picker. The watch reads it as quota (`stuck::check`), not a permission wait.
fn switch_picker(tail: &[String]) -> bool {
    let mut lines = tail.iter().map(|l| l.trim_start_matches(['›', '>']).trim());
    lines.any(|l| l == "approaching rate limits")
        && lines.any(|l| {
            l.split_once(". ").is_some_and(|(n, rest)| {
                !n.is_empty()
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && rest.starts_with("keep current model")
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::tests::{
        CLAUDE_TRUST, CURSOR_LOGIN, HOOK_REVIEW, HOOKS_DIALOG, READY_BOX, SWITCH_PICKER, codex_pane,
    };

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

    #[test]
    fn only_a_known_startup_screen_blocks() {
        let codex = Some("codex");
        assert_eq!(blocking_screen(codex, HOOK_REVIEW), Some(HOOK_REVIEW_CAUSE));
        assert_eq!(
            blocking_screen(codex, HOOKS_DIALOG),
            Some(HOOK_REVIEW_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), HOOKS_DIALOG), None);
        // Only codex shows it: another program's pane quoting the words is prose.
        assert_eq!(blocking_screen(Some("claude"), HOOK_REVIEW), None);
        assert_eq!(blocking_screen(None, HOOK_REVIEW), None);
        // The words scattered over prose lines are no screen.
        let prose = "  A hook can wait for review before it runs;\n  do not trust all of them.\n";
        assert_eq!(blocking_screen(codex, prose), None);
        let prompt = "╭──────────────────────────────╮\n│ >_ OpenAI Codex (v0.172.0) │\n╰──────────────────────────────╯\n\n  Tip: trust all your tests\n\n› Explain this codebase\n\n  ? for shortcuts                100% context left\n";
        assert_eq!(blocking_screen(codex, prompt), None);
        assert_eq!(blocking_screen(codex, ""), None);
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

    #[test]
    fn the_switch_picker_is_a_blocking_screen() {
        assert_eq!(
            blocking_screen(Some("codex"), SWITCH_PICKER),
            Some(SWITCH_PICKER_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), SWITCH_PICKER), None);
        // The words in prose are no picker: on one line, wrapped over two, or out of order.
        for above in [
            "• Approaching rate limits? I will keep current model settings.",
            "• Handled the \"Approaching rate limits\"\n  picker; the agent picked \"Keep current model\".",
            "• Approaching rate limits\n  then picked: 2. keep current model",
            "  2. Keep current model\n  Approaching rate limits",
        ] {
            assert_eq!(
                blocking_screen(Some("codex"), &codex_pane(above)),
                None,
                "{above}"
            );
        }
    }
}
