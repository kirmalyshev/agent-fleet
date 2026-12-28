//! The text a role starts with (#2823), put together at each start in three layers: the
//! program's text for the role (`agents/`), the operator's `rules.md` in the settings folder,
//! and the repository's `.agent-fleet/rules.md` as its default branch has it. They are words to
//! an agent: the guards stay in the program.

use std::path::Path;

use anyhow::{Context, Result};

use crate::event::Level;

/// The operator's rules, in the settings folder.
pub const RULES: &str = "rules.md";

/// A repository's addition, read from its default branch.
pub const ADDITION: &str = ".agent-fleet/rules.md";

/// What `init` writes as `rules.md`: it says nothing until somebody writes in it.
pub const RULES_START: &str = "\
# Our rules for the agents

<!-- Write your own rules below, in plain words. Every agent of this machine gets them after the
program's text for its role. For example:

- Never merge on a Friday.
-->
";

/// The program's name for a role and its text. The coordinator's is its whole prompt
/// (`setup::coordinator_prompt`), not one of these.
pub fn text(level: Level) -> Option<(&'static str, &'static str)> {
    match level {
        Level::RootCoordinator => None,
        Level::DomainLead => Some(("project lead", include_str!("../agents/project-lead.md"))),
        Level::ImplementationLead => Some(("goal lead", include_str!("../agents/goal-lead.md"))),
        Level::Implementer => Some(("implementer", include_str!("../agents/implementer.md"))),
    }
}

/// Whether `text` says anything beyond headings and HTML comments.
fn says_something(text: &str) -> bool {
    let mut rest = text;
    let mut bare = String::new();
    while let Some((before, after)) = rest.split_once("<!--") {
        bare.push_str(before);
        rest = after.split_once("-->").map_or("", |(_, tail)| tail);
    }
    bare.push_str(rest);
    bare.lines()
        .map(str::trim)
        .any(|l| !l.is_empty() && !l.starts_with('#'))
}

/// The operator's rules, as a section of a prompt; `None` while there is nothing in them.
pub fn operators(cfg_dir: &Path) -> Result<Option<String>> {
    let file = cfg_dir.join(RULES);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    Ok(says_something(&text).then(|| {
        format!(
            "## The operator's rules\n\nWhere these and the text above speak of one thing, these \
             count.\n\n{}",
            text.trim()
        )
    }))
}

/// The addition of the repository checked out at `checkout`, as a section of a prompt, read
/// from its default branch alone, so that no branch changes the rules of its own reader:
/// `origin/HEAD` as of the last fetch, and where there is none the local `main` or `master`.
/// No file of a working tree is ever read.
pub fn addition(checkout: &Path) -> Option<String> {
    let git = |args: &[&str]| crate::worktree::git(checkout, args);
    let bases = match git(&["rev-parse", "--abbrev-ref", "origin/HEAD"]) {
        Some(base) => vec![base],
        None => vec!["refs/heads/main".into(), "refs/heads/master".into()],
    };
    let text = bases
        .iter()
        .find_map(|base| git(&["show", &format!("{base}:{ADDITION}")]))?;
    says_something(&text).then(|| {
        format!(
            "## This repository's addition\n\nFrom `{ADDITION}` of its default branch. It adds \
             to the text above. It lifts nothing of the operator's, and nothing of what is \
             always asked of the person.\n\n{}",
            text.trim()
        )
    })
}

/// `brief` with the layers of `level` after it. The coordinator's brief is left as it is.
pub fn with_role(
    brief: String,
    level: Level,
    cfg_dir: Option<&Path>,
    checkout: Option<&Path>,
) -> Result<String> {
    let Some((name, role)) = text(level) else {
        return Ok(brief);
    };
    let mut out = format!(
        "{}\n\n## Your role: {name}\n\n{}",
        brief.trim_end(),
        role.trim()
    );
    let theirs = cfg_dir.map(operators).transpose()?.flatten();
    for layer in [theirs, checkout.and_then(addition)].into_iter().flatten() {
        out.push_str("\n\n");
        out.push_str(&layer);
    }
    out.push('\n');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_role_gets_its_text_then_the_operators_rules_then_the_repositorys() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, co) = (dir.path().join("cfg"), dir.path().join("co"));
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        let of = |level| with_role("task".into(), level, Some(&cfg), Some(&co)).unwrap();

        std::fs::write(cfg.join(RULES), RULES_START).unwrap();
        let bare = of(Level::Implementer);
        assert!(bare.contains("## Your role: implementer"), "{bare}");
        assert!(
            !bare.contains("operator's rules"),
            "an unwritten file says nothing"
        );

        std::fs::write(
            cfg.join(RULES),
            format!("{RULES_START}\nNever on Friday.\n"),
        )
        .unwrap();
        std::fs::write(co.join(ADDITION), "Tests by name.\n").unwrap();
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        assert!(
            !of(Level::DomainLead).contains("Tests by name."),
            "a working tree's file is not read"
        );
        git(&["add", "-A"]);
        git(&["commit", "-qm", "x"]);
        std::fs::write(co.join(ADDITION), "A branch's words.\n").unwrap();
        let all = of(Level::DomainLead);
        let at = |s: &str| all.find(s).unwrap_or_else(|| panic!("{s}: {all}"));
        assert!(at("task") < at("## Your role: project lead"));
        assert!(at("## Your role") < at("Never on Friday."));
        assert!(at("Never on Friday.") < at("Tests by name."));
        assert!(!all.contains("A branch's words."));
        assert!(of(Level::ImplementationLead).contains("goal lead"));
        assert_eq!(of(Level::RootCoordinator), "task");
    }
}
