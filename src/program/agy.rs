//! Google's Antigravity CLI.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::screen::{ProgramScreen, StateReader, USUAL, last_said, plain};
use super::start::{At, BeforeBrief, Coordinator, Setup, Start};
use super::{Compaction, Offer, Program};
use crate::event::{AgentState, StuckCause};

pub(super) const AGY: Program = Program {
    kind: "agy",
    process: "agy",
    offered: Offer::Rules,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: None,
    ends_turn_with: Some(StuckCause::Quota),
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Plain(agy_screen),
        input_box,
        typed: Some(typed),
        box_closed: true,
        lines: &USUAL,
    },
    start: Start {
        setup: Setup::Untouched,
        home: None,
        before_brief: BeforeBrief::Nothing,
        args: Some(args),
        log_flag: Some("--log-file"),
        resume: None,
        resume_word: "--resume",
        coordinator: Coordinator::No,
        t3code: None,
    },
};

/// Its box is a bare `>` row that stays drawn while it works, so the `esc to cancel` footer
/// refuses it; a `> text` line reads as its own submitted echo.
fn input_box(screen: &str) -> bool {
    !screen.contains("esc to cancel") && last_said(screen).iter().any(|l| l.trim() == ">")
}

/// What an agy screen says: its input box (`>` between two rules) with `esc to cancel` in the
/// footer under it is `Working`; an empty box is `Idle`. `None`: no box, or text typed in it.
/// agy's blocked screens are not read (none observed).
pub(crate) fn agy_screen(screen: &str) -> Option<AgentState> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let top = (1..lines.len().saturating_sub(1)).rev().find(|&i| {
        lines[i].trim_start().starts_with('>') && rule(lines[i - 1]) && rule(lines[i + 1])
    })?;
    if lines[top + 2..].iter().any(|l| l.contains("esc to cancel")) {
        Some(AgentState::Working)
    } else if lines[top].trim() == ">" {
        Some(AgentState::Idle)
    } else {
        None
    }
}

/// agy's box: `>` between two rules, empty or holding what was typed.
fn typed(ansi: &str) -> Option<bool> {
    let plain = plain(ansi);
    let lines: Vec<&str> = plain.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let at = (1..lines.len().saturating_sub(1)).rev().find(|&i| {
        lines[i].trim_start().starts_with('>') && rule(lines[i - 1]) && rule(lines[i + 1])
    })?;
    Some(lines[at].trim() != ">")
}

fn args(at: &At<'_>) -> Result<Vec<String>> {
    let home = at.home.context("agy trust: no home directory")?;
    let settings = home.join(".gemini/antigravity-cli/settings.json");
    trust(&settings, [at.tree, &at.real]).context("trusting the worktree for agy")?;
    Ok(Vec::new())
}

/// agy asks "Do you trust this folder?" in every folder its settings do not list (#628), and the
/// brief would wait on that dialog until the spawn times out. Add `trees`, the worktree as given
/// and as resolved, to `trustedWorkspaces` in `settings` (agy's `settings.json`) before it starts. Other
/// keys stay; entries are never removed (the list only grows); a settings
/// file that is not a JSON object is left alone and fails the spawn.
fn trust(settings: &Path, trees: [&str; 2]) -> Result<()> {
    // Spawns run concurrently in one host process: an unlocked read-modify-write loses an entry.
    // ponytail: other processes writing agy's settings are not covered.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut v: Value = match std::fs::read_to_string(settings) {
        Ok(s) => serde_json::from_str(&s)
            .ok()
            .filter(Value::is_object)
            .with_context(|| format!("{} is not a JSON object", settings.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e).with_context(|| format!("read {}", settings.display())),
    };
    let list = v["trustedWorkspaces"].take();
    let mut list = match list {
        Value::Null => Vec::new(),
        Value::Array(a) => a,
        _ => bail!("{}: trustedWorkspaces is not a list", settings.display()),
    };
    let mut changed = false;
    for key in trees {
        if !list.iter().any(|x| x.as_str() == Some(key)) {
            list.push(Value::String(key.to_string()));
            changed = true;
        }
    }
    v["trustedWorkspaces"] = Value::Array(list);
    if changed {
        if let Some(dir) = settings.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = settings.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&v)?)?;
        std::fs::rename(&tmp, settings).with_context(|| format!("write {}", settings.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_trusts_its_worktree_and_keeps_the_rest_of_its_settings() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("g/settings.json");
        trust(&f, ["/w/a"; 2]).unwrap();
        std::fs::write(&f, r#"{"theme":"x","trustedWorkspaces":["/old","/w/a"]}"#).unwrap();
        trust(&f, ["/w/a"; 2]).unwrap();
        trust(&f, ["/w/b"; 2]).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["theme"], "x");
        assert_eq!(v["trustedWorkspaces"], json!(["/old", "/w/a", "/w/b"]));
        std::fs::write(&f, "not json").unwrap();
        assert!(trust(&f, ["/w/c"; 2]).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "not json");
    }

    #[test]
    fn concurrent_agy_trusts_lose_no_entry() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("settings.json");
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let f = f.clone();
                std::thread::spawn(move || trust(&f, [&format!("/w/{i}"); 2]).unwrap())
            })
            .collect();
        hs.into_iter().for_each(|h| h.join().unwrap());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(v["trustedWorkspaces"].as_array().unwrap().len(), 8);
    }
}
