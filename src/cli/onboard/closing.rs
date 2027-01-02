//! What the end of a good `setup` says beyond that it is up (#2823): a repository where the fleet
//! could merge nothing, and to a new fleet, once, that the fleet can look for improvements.

use std::path::Path;
use std::time::Duration;

use super::{Line, note};
use crate::forge::Forge;
use crate::{forge, merge};

/// For all that GitHub is asked here: the run does not wait longer to say a hint.
const LIMIT: Duration = Duration::from_secs(20);

/// Where the guide says how a repository gets a check.
const CHECKS_GUIDE: &str =
    "https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#give-a-repository-a-check";

/// Said once, last of the sentences of a new fleet's first good run.
/// What the look costs and does is the agent's to say: `setup --guide` has it.
pub(super) const IMPROVEMENTS: &str = "Want ideas for your project? Ask the coordinator.";

/// Said once, with it: what meets the person at their first goal (#3035).
pub(super) const GOALS: &str = "A new goal begins with questions to you.";

/// The `!` line on `repo`, where `agent-fleet merge` would refuse every pull request for want of
/// a proof. `None` too where GitHub does not say: nothing is claimed that was not read.
pub(super) async fn unproven(dir: &Path, repo: &str) -> Option<Line> {
    if forge::to_ask(repo) != Forge::GitHub {
        return None;
    }
    let gh = forge::program();
    let looked = tokio::time::timeout(super::patience(LIMIT), proves_nothing(&gh, dir, repo));
    looked
        .await
        .is_ok_and(|nothing| nothing)
        .then(|| nothing_merges(repo))
}

/// Whether nothing could prove a merge into `repo`'s default branch, by what the merge itself
/// asks on this machine.
async fn proves_nothing(gh: &str, dir: &Path, repo: &str) -> bool {
    let Ok(machine) = merge::machine_config(Some(dir), repo) else {
        return false;
    };
    match forge::default_branch(gh, repo).await {
        Ok(branch) => merge::nothing_could_prove(gh, repo, &branch, &machine).await,
        Err(_) => false,
    }
}

fn nothing_merges(repo: &str) -> Line {
    note(format!(
        "{repo} requires no checks on GitHub and has no gate of its own, so the fleet can merge \
         nothing there, also with your yes. How to add one: {CHECKS_GUIDE}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: &str = r#"{"protection":{"required_status_checks":{"enforcement_level":"off","contexts":[],"checks":[]}}}"#;
    const BUILD: &str = r#"{"protection":{"required_status_checks":{"enforcement_level":"non_admins","contexts":["build"]}}}"#;

    /// A `gh` for `o/r`: what it answers for the branch and its rulesets, and the repository's
    /// own fleet.toml. `None`: it fails, as with no network.
    struct Gh(tempfile::TempDir);

    impl Gh {
        fn new(branch: Option<&str>, rules: &str, file: Option<&str>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().display();
            if let Some(branch) = branch {
                std::fs::write(dir.path().join("branch"), branch).unwrap();
            }
            std::fs::write(dir.path().join("rules"), rules).unwrap();
            if let Some(file) = file {
                std::fs::write(dir.path().join("file"), file).unwrap();
            }
            let script = format!(
                "#!/bin/sh\n\
                 case \"$*\" in\n\
                 *fleet.toml*) [ -f {at}/file ] && exec cat {at}/file\n\
                 \x20 echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;\n\
                 'api repos/o/r --jq .default_branch') echo trunk ;;\n\
                 'api repos/o/r/branches/trunk') exec cat {at}/branch ;;\n\
                 'api repos/o/r/rules/branches/trunk') exec cat {at}/rules ;;\n\
                 *) echo \"not asked for: $*\" >&2; exit 3 ;;\n\
                 esac\n"
            );
            crate::write_script(&dir.path().join("gh"), &script);
            Gh(dir)
        }

        async fn proves_nothing(&self, machine: &str) -> bool {
            let cfg = tempfile::tempdir().unwrap();
            std::fs::write(cfg.path().join("fleet.toml"), machine).unwrap();
            let gh = self.0.path().join("gh");
            proves_nothing(gh.to_str().unwrap(), cfg.path(), "o/r").await
        }
    }

    #[tokio::test]
    async fn a_repository_with_no_check_and_no_gate_of_its_own_proves_nothing() {
        let bare = Gh::new(Some(NONE), "[]", None);
        assert!(bare.proves_nothing("").await);
        // The machine-wide gate does not stand for the checks of a repository's own file.
        let own = Gh::new(Some(NONE), "[]", Some("brief = \"b.md\"\n[merge]\n"));
        assert!(own.proves_nothing("[merge]\ngate = \"g\"\n").await);
    }

    #[tokio::test]
    async fn a_required_check_or_a_gate_of_its_own_says_nothing() {
        let protected = Gh::new(Some(BUILD), "[]", None);
        assert!(!protected.proves_nothing("").await);
        let ruled = r#"[{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"build"}]}}]"#;
        let ruled = Gh::new(Some(NONE), ruled, None);
        assert!(!ruled.proves_nothing("").await);
        let bare = Gh::new(Some(NONE), "[]", None);
        let machine = "[merge.repos.\"o/r\"]\ngate = \"g\"\n";
        assert!(!bare.proves_nothing(machine).await);
        let own = "brief = \"b.md\"\n[merge]\ngate = \"g\"\n";
        let own = Gh::new(Some(NONE), "[]", Some(own));
        assert!(!own.proves_nothing("").await);
    }

    /// What was not read claims nothing.
    #[tokio::test]
    async fn an_answer_that_did_not_come_is_no_finding() {
        for (branch, file) in [
            (None, None),
            (Some("not json"), None),
            (Some(NONE), Some("[merge")),
        ] {
            let gh = Gh::new(branch, "[]", file);
            assert!(!gh.proves_nothing("").await, "{branch:?} {file:?}");
        }
        let bare = Gh::new(Some(NONE), "[]", None);
        assert!(!bare.proves_nothing("[merge").await);
    }

    #[test]
    fn the_line_has_the_agreed_words() {
        assert_eq!(
            nothing_merges("o/r").render(false),
            format!(
                "  ! o/r requires no checks on GitHub and has no gate of its own, so the fleet \
                 can merge nothing there, also with your yes. How to add one: {CHECKS_GUIDE}\n"
            )
        );
    }

    #[test]
    fn the_guide_has_the_section_the_line_leads_to() {
        let guide = include_str!("../../../docs/GUIDE.md");
        let (_, anchor) = CHECKS_GUIDE.split_once('#').unwrap();
        let has = guide
            .lines()
            .filter_map(|l| l.strip_prefix("### "))
            .any(|title| title.to_lowercase().replace(' ', "-") == anchor);
        assert!(has, "no section #{anchor}");
    }

    /// The program prints one short line, so the person learns only from their agent who pays,
    /// that nothing starts by itself and that the look changes nothing.
    #[test]
    fn the_setup_guide_says_what_a_look_for_improvements_costs_and_does() {
        let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat(super::super::GUIDE).contains(
            "You can ask the coordinator to look through your repository for improvements. It \
             uses your own AI subscription, nothing starts by itself, and the look changes nothing."
        ));
    }
}
