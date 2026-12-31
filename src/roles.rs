//! The text a role starts with (#2823), put together at each start in three layers: the
//! program's text for the role (`agents/`), the operator's `rules.md` in the settings folder,
//! and the repository's `.agent-fleet/rules.md` as its default branch has it. They are words to
//! an agent: the guards stay in the program.

use std::path::Path;

use anyhow::{Context, Result};

use crate::event::Level;
use crate::state::State;

/// The one list of what goes to the person, which both lead roles get after their text.
const ASKS_THE_PERSON: &str = include_str!("../agents/asks-the-person.md");

/// The interview a new goal starts with (#3035), which a goal lead gets after its text. Our own
/// words after the method of `grilling` in mattpocock/skills (MIT).
const INTERVIEW: &str = include_str!("../agents/interview.md");

/// The operator's rules, in the settings folder.
pub const RULES: &str = "rules.md";

/// A repository's addition, read from its default branch.
pub const ADDITION: &str = ".agent-fleet/rules.md";

/// What `init` writes as `rules.md`: it says nothing until somebody writes in it.
pub const RULES_START: &str = "\
# Our rules for the agents

<!-- Write your rules under this line, in plain words. For example: Never merge on a
Friday. Agents started from then on get them, after the program's text for their role. -->
";

/// The program's name for a role and its text. The coordinator's is its whole prompt
/// (`setup::coordinator_prompt`), not one of these.
/// The project lead is the standing lead of a repository (`standing`), not every domain-lead:
/// most of those lead one goal.
pub fn text(level: Level, standing: bool) -> Option<(&'static str, &'static str)> {
    match level {
        Level::RootCoordinator => None,
        Level::DomainLead if standing => {
            Some(("project lead", include_str!("../agents/project-lead.md")))
        }
        Level::DomainLead | Level::ImplementationLead => {
            Some(("goal lead", include_str!("../agents/goal-lead.md")))
        }
        Level::Implementer => Some(("implementer", include_str!("../agents/implementer.md"))),
    }
}

/// Whether `agent` is the project lead of `repo`: its declared standing lead or the one who
/// holds that lead now, or the lead the log names for its project.
pub fn standing(state: &State, repo: &str, agent: &str) -> bool {
    // By the id each runs as now: a lead handed over without the name keeps its text.
    let named = state.project_lead(crate::state::task_project(repo));
    if named.is_some_and(|a| a == state.running_now(agent)) {
        return true;
    }
    state
        .standing_leads
        .values()
        .any(|l| l.repo == repo && [&l.agent, &l.holder].iter().any(|a| *a == agent))
}

/// What a rules file says: its text without HTML comments and without the file's own first
/// heading. A comment that is never closed hides nothing, so that no rule is lost without a word.
pub fn said(text: &str) -> String {
    let mut rest = text;
    let mut bare = String::new();
    while let Some((before, after)) = rest.split_once("<!--") {
        let Some((_, tail)) = after.split_once("-->") else {
            break;
        };
        bare.push_str(before);
        rest = tail;
    }
    bare.push_str(rest);
    let bare = bare.trim();
    let body = match bare.starts_with('#') {
        true => bare.split_once('\n').map_or("", |(_, body)| body),
        false => bare,
    };
    body.trim().to_string()
}

/// Whether what [`said`] gives holds more than headings.
fn says_something(said: &str) -> bool {
    said.lines()
        .map(str::trim)
        .any(|l| !l.is_empty() && !l.starts_with('#'))
}

/// The lines of the operator's `rules.md` that the agents get.
pub fn operators_lines(cfg_dir: &Path) -> Result<usize> {
    Ok(operators_said(cfg_dir)?.map_or(0, |t| t.lines().filter(|l| !l.trim().is_empty()).count()))
}

fn operators_said(cfg_dir: &Path) -> Result<Option<String>> {
    let file = cfg_dir.join(RULES);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => said(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    Ok(says_something(&text).then_some(text))
}

/// The operator's rules, as a section of a prompt; `None` while there is nothing in them.
pub fn operators(cfg_dir: &Path) -> Result<Option<String>> {
    Ok(operators_said(cfg_dir)?.map(|text| {
        // A part that `rules --take` moved here from a brief may hold a place of the brief's.
        let places = match text.contains("@@") {
            true => {
                " A name between two `@@` stands for your own: your task, your branch, your \
                 lead and so on."
            }
            false => "",
        };
        format!(
            "## The operator's rules\n\nThe operator is the person. Where these and the text above \
             speak of one thing, these count. What is always asked of the person stays \
             asked.{places}\n\n{text}"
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
    let text = said(&text);
    says_something(&text).then(|| {
        format!(
            "## This repository's addition\n\nFrom `{ADDITION}` of its default branch. It adds \
             to the text above. It lifts nothing of the operator's, and nothing of what is \
             always asked of the person: it may have the person asked more often, never \
             less.\n\n{text}",
        )
    })
}

/// `brief` with the layers of `level` after it. The coordinator's brief is left as it is.
pub fn with_role(
    brief: String,
    level: Level,
    standing: bool,
    cfg_dir: Option<&Path>,
    checkout: Option<&Path>,
) -> Result<String> {
    let Some((name, role)) = text(level, standing) else {
        return Ok(brief);
    };
    let mut out = format!(
        "{}\n\n## Your role: {name}\n\n{}",
        brief.trim_end(),
        role.trim()
    );
    if name == "goal lead" {
        out.push_str("\n\n");
        out.push_str(INTERVIEW.trim());
    }
    if matches!(level, Level::DomainLead | Level::ImplementationLead) {
        out.push_str("\n\n");
        out.push_str(ASKS_THE_PERSON.trim());
    }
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
        let of = |level| with_role("task".into(), level, true, Some(&cfg), Some(&co)).unwrap();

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
        let goal_lead = of(Level::ImplementationLead);
        assert!(goal_lead.contains("goal lead"));
        assert!(goal_lead.contains("starts with an interview"));
        assert!(!all.contains("starts with an interview"), "a project lead");
        assert_eq!(of(Level::RootCoordinator), "task");
    }

    #[test]
    fn only_a_repositorys_standing_lead_is_its_project_lead() {
        use crate::event::{Actor, ActorKind, DeclaredLead, Envelope, Known, LeadDeclared};
        let actor = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let declared = Known::LeadDeclared(LeadDeclared {
            host: "h".into(),
            leads: vec![DeclaredLead {
                repo: "o/r".into(),
                agent: "agent:h/s/r-lead".into(),
                profile: "p".into(),
                brief: "b.md".into(),
            }],
        });
        let mut state = State::default();
        state.apply(&Envelope::new(actor, "r", declared).into_event());
        assert!(standing(&state, "o/r", "agent:h/s/r-lead"));
        assert!(!standing(&state, "o/r", "agent:h/s/goal-lead"));
        assert!(!standing(&state, "o/other", "agent:h/s/r-lead"));
        let project = crate::state::task_project("o/other").to_string();
        state.project_leads.insert(project, "agent:h/s/p".into());
        assert!(standing(&state, "o/other", "agent:h/s/p"));

        let of = |level, standing| with_role("t".into(), level, standing, None, None).unwrap();
        let project = of(Level::DomainLead, true);
        let goal = of(Level::DomainLead, false);
        assert!(project.contains("role: project lead"), "{project}");
        assert!(goal.contains("role: goal lead"), "{goal}");
        assert!(of(Level::ImplementationLead, false).contains("role: goal lead"));
        // Both lead texts end with the one list.
        for text in [project, goal] {
            assert!(text.contains(ASKS_THE_PERSON.trim()), "{text}");
        }
        assert!(!of(Level::Implementer, false).contains("goes to the person, and nothing"));
    }

    #[test]
    fn what_is_written_under_the_start_text_reaches_the_agents_and_the_example_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let of = |text: &str| {
            std::fs::write(dir.path().join(RULES), text).unwrap();
            operators(dir.path()).unwrap()
        };
        assert_eq!(of(RULES_START), None);
        let added = of(&format!("{RULES_START}Never deploy at night.\n")).unwrap();
        assert!(
            added.ends_with("asked.\n\nNever deploy at night."),
            "{added}"
        );
        assert!(
            !added.contains("Friday") && !added.contains("Our rules"),
            "{added}"
        );
        // The start text this command wrote before, untouched: nothing is written there.
        let old = "# Our rules for the agents\n\n<!-- For example:\n\n- Never merge on a \
                   Friday.\n-->\n";
        assert_eq!(of(old), None);
        let open = of("# Ours\n\n<!-- a note\n- Never on Friday.\n").unwrap();
        assert!(open.contains("- Never on Friday."), "{open}");
    }

    #[test]
    fn a_lead_handed_over_without_the_name_stays_its_projects_lead() {
        let mut state = State::default();
        let project = crate::state::task_project("o/r").to_string();
        state.project_leads.insert(project, "agent:h/s/lead".into());
        state
            .successors
            .insert("agent:h/s/lead".into(), "agent:h/s/lead-next".into());
        assert!(standing(&state, "o/r", "agent:h/s/lead-next"));
        assert!(
            standing(&state, "o/r", "agent:h/s/lead"),
            "the predecessor is asked too"
        );
        assert!(!standing(&state, "o/r", "agent:h/s/other"));
    }
}
