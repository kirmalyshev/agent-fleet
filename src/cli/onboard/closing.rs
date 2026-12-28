//! What the end of a good `setup` says beyond that it is up (#2823): a repository where the fleet
//! could merge nothing, and to a new fleet, once, where own rules go and that the fleet can look
//! for improvements.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;

use super::{Line, fyi, note};
use crate::forge::Forge;
use crate::{forge, merge, red_main};

/// For all that GitHub is asked here: the run does not wait longer to say a hint.
const LIMIT: Duration = Duration::from_secs(20);

/// Where the guide says how a repository gets a check.
const CHECKS_GUIDE: &str =
    "https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#give-a-repository-a-check";

/// Said once, last of the sentences of a new fleet's first good run.
pub(super) const IMPROVEMENTS: &str = "\
The fleet can also look through your repository and propose improvements. Nothing starts by
itself: when you want it, ask the coordinator. The look changes nothing in your project.
It is paid by your own subscription to Claude, Codex or another AI program.";

/// The `!` line on `repo`, where `agent-fleet merge` would refuse every pull request for want of
/// a proof. `None` too where GitHub does not say: nothing is claimed that was not read.
pub(super) async fn unproven(dir: &Path, repo: &str) -> Option<Line> {
    if forge::to_ask(repo) != Forge::GitHub {
        return None;
    }
    let gh = forge::program();
    let looked = tokio::time::timeout(LIMIT, proves_nothing(&gh, dir, repo));
    matches!(looked.await, Ok(Ok(true))).then(|| nothing_merges(repo))
}

/// Whether `repo`'s default branch requires no check and no gate of its own stands for one, as
/// `agent-fleet merge` judges it on this machine.
async fn proves_nothing(gh: &str, dir: &Path, repo: &str) -> Result<bool> {
    let branch = forge::default_branch(gh, repo).await?;
    if red_main::requires_checks(gh, repo, &branch).await? {
        return Ok(false);
    }
    let machine = merge::machine_config(Some(dir), repo)?;
    let config = merge::config(gh, repo, &branch, &machine).await?;
    Ok(!config.gate_proves())
}

fn nothing_merges(repo: &str) -> Line {
    note(format!(
        "{repo} requires no checks on GitHub and has no gate of its own, so the fleet can merge \
         nothing there, also with your yes. How to add one: {CHECKS_GUIDE}"
    ))
}

/// Where a new fleet's person writes rules of their own.
pub(super) fn own_rules(dir: &Path) -> Line {
    fyi(format!(
        "your own rules for the agents go into {}. The fleet's rules come with the program and \
         are renewed with it",
        dir.join(crate::roles::RULES).display()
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

        async fn proves_nothing(&self, machine: &str) -> Result<bool> {
            let cfg = tempfile::tempdir().unwrap();
            std::fs::write(cfg.path().join("fleet.toml"), machine).unwrap();
            let gh = self.0.path().join("gh");
            proves_nothing(gh.to_str().unwrap(), cfg.path(), "o/r").await
        }
    }

    #[tokio::test]
    async fn a_repository_with_no_check_and_no_gate_of_its_own_proves_nothing() {
        let bare = Gh::new(Some(NONE), "[]", None);
        assert!(bare.proves_nothing("").await.unwrap());
        // The machine-wide gate does not stand for the checks of a repository's own file.
        let own = Gh::new(Some(NONE), "[]", Some("brief = \"b.md\"\n[merge]\n"));
        assert!(own.proves_nothing("[merge]\ngate = \"g\"\n").await.unwrap());
    }

    #[tokio::test]
    async fn a_required_check_or_a_gate_of_its_own_says_nothing() {
        let protected = Gh::new(Some(BUILD), "[]", None);
        assert!(!protected.proves_nothing("").await.unwrap());
        let ruled = r#"[{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"build"}]}}]"#;
        let ruled = Gh::new(Some(NONE), ruled, None);
        assert!(!ruled.proves_nothing("").await.unwrap());
        let bare = Gh::new(Some(NONE), "[]", None);
        let machine = "[merge.repos.\"o/r\"]\ngate = \"g\"\n";
        assert!(!bare.proves_nothing(machine).await.unwrap());
        let own = "brief = \"b.md\"\n[merge]\ngate = \"g\"\n";
        let own = Gh::new(Some(NONE), "[]", Some(own));
        assert!(!own.proves_nothing("").await.unwrap());
    }

    /// An error is not a "no": `unproven` says nothing for one.
    #[tokio::test]
    async fn an_answer_that_did_not_come_is_no_finding() {
        assert!(Gh::new(None, "[]", None).proves_nothing("").await.is_err());
        let odd = Gh::new(Some("not json"), "[]", None);
        assert!(odd.proves_nothing("").await.is_err());
        let broken = Gh::new(Some(NONE), "[]", Some("[merge"));
        assert!(broken.proves_nothing("").await.is_err());
    }

    #[test]
    fn the_lines_have_the_agreed_words() {
        assert_eq!(
            nothing_merges("o/r").render(false),
            format!(
                "  ! o/r requires no checks on GitHub and has no gate of its own, so the fleet \
                 can merge nothing there, also with your yes. How to add one: {CHECKS_GUIDE}\n"
            )
        );
        assert_eq!(
            own_rules(Path::new("/s")).render(false),
            "  · your own rules for the agents go into /s/rules.md. The fleet's rules come with \
             the program and are renewed with it\n"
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

    /// The agent tells it in the words the program prints.
    #[test]
    fn the_setup_guide_tells_the_improvements_in_the_same_words() {
        let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat(super::super::GUIDE).contains(&flat(IMPROVEMENTS)));
    }
}
