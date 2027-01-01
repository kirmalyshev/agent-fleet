//! What `fleet.toml` per key (#2823) reads differently for one repository: its own file over the
//! machine's (`fleet_config::parse_over`) and its `[merge]` (`layers::merge_layers`). `repo
//! rules` prints it, `doctor` names what is held.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::doctor::{Finding, finding};
use crate::fleet_config::MergeMode;
use crate::fleet_config::layers::{self, Difference, Source};

/// What `repo`, checked out at `checkout`, reads differently per key than it did whole, with the
/// machine's file in `machine`; and why the two files are not read together, if they are not.
/// `[merge]` is compared as the default branch has it (`origin/HEAD`, as of the last fetch).
pub fn report(
    machine: &Path,
    repo: &str,
    checkout: &Path,
) -> anyhow::Result<(Vec<Difference>, Option<String>)> {
    if !machine.join("fleet.toml").exists() {
        return Ok((Vec::new(), None));
    }
    let file = checkout.join(".agent-fleet/fleet.toml");
    let here = std::fs::read_to_string(file).ok();
    let whole = |src: &String| !crate::fleet_config::is_addition(src);
    let (mut found, mut why) = (Vec::new(), None);
    if let Some(src) = here.clone().filter(whole) {
        let (_, differ, alone) = crate::fleet_config::parse_over(&src, Some(machine), checkout)?;
        (found, why) = (differ, alone);
    }
    let theirs = on_base(checkout)
        .map(|src| super::merge_table(&src))
        .transpose()?;
    let under = super::machine_config(Some(machine), repo)?.under;
    let (keys, mut merge) =
        layers::merge_layers(under.section.as_ref(), theirs.as_ref(), &under.wide);
    let gate = keys.get("gate").and_then(toml::Value::as_str);
    for d in &mut merge {
        if d.key == "merge.gate" && d.held.is_none() && gate.is_some_and(|g| !has_file(checkout, g))
        {
            d.note = Some("the repository has no such script, so every merge there is refused");
        }
    }
    found.extend(merge);
    Ok((found, why))
}

/// Whether the default branch has `path`; the checkout, where there is no `origin/HEAD`.
fn has_file(checkout: &Path, path: &str) -> bool {
    let git = |args: &[&str]| crate::worktree::git(checkout, args);
    match git(&["rev-parse", "--abbrev-ref", "origin/HEAD"]) {
        Some(base) => git(&["cat-file", "-t", &format!("{base}:{path}")]).is_some(),
        None => checkout.join(path).is_file(),
    }
}

/// `fleet-rules`: a value the per-key reading of `fleet.toml` found and does not take, as it
/// would loosen a gate or a protection (#2823), and a repository's file that cannot be read
/// with the machine's. `on`: [`crate::writers::WRITERS_ON`].
pub fn held_rule_findings(
    checkouts: &BTreeMap<String, PathBuf>,
    machine: &Path,
    on: bool,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for (repo, dir) in checkouts {
        // A file that does not load is another finding's to tell.
        let Ok((found, why)) = report(machine, repo, dir) else {
            continue;
        };
        if let Some(why) = why {
            out.push(finding(
                "fleet-rules",
                repo,
                format!("its fleet.toml is read alone, without the machine's: {why}"),
            ));
        }
        out.extend(
            found
                .iter()
                .filter(|d| d.held.is_some() || d.note.is_some())
                // While the switch is off nothing is decided by `[decide]`, so nothing of it is
                // held to settle. With it on a held key is said here alone: `decide_findings`
                // names only the words that no row reads.
                .filter(|d| on || !d.key.starts_with("decide."))
                .map(|d| {
                    // What settles it: a value in the machine's section is read before the
                    // repository's, so writing into the repository's changes nothing there.
                    let settle = match (d.held, d.from) {
                        (None, _) => "",
                        // The repository's file has the key already, and is read over yours.
                        (Some(_), _) if d.key.starts_with("decide.") => {
                            "; make the two the same to settle it"
                        }
                        (Some(_), Source::MachineRepo) => {
                            "; take the key out of the machine's section for the repository, or \
                             make the two the same"
                        }
                        (Some(_), _) => {
                            "; write the key into the repository's fleet.toml to settle it"
                        }
                    };
                    finding("fleet-rules", repo, format!("{d}{settle}"))
                }),
        );
    }
    out.extend(mode_findings(checkouts, machine));
    out.extend(decide_findings(checkouts, machine, on));
    out
}

/// The word of the `[merge] mode` that `repo`'s merges are held to, as its default branch at
/// `checkout` and the `machine`'s settings have it: `Some(None)` where none is set, `None` where
/// that cannot be read.
pub(crate) fn mode_of(repo: &str, checkout: &Path, machine: &Path) -> Option<Option<String>> {
    modes(repo, checkout, machine).ok().map(|m| m.held)
}

/// What [`mode_of`] answers, with where it comes from: the words as the files have them.
pub(crate) struct Modes {
    pub held: Option<String>,
    /// The machine's settings alone.
    pub yours: Option<String>,
    /// The repository's file alone, on its default branch.
    pub theirs: Option<String>,
    /// The machine's own section for this repository has a `mode`: the person has said which.
    pub own: bool,
    /// `[merge] host` as it counts for this repository: the computer its merges run on.
    pub host: Option<String>,
    /// Why the repository's file is not read; `held` is then `yours`.
    pub unread: Option<anyhow::Error>,
}

pub(crate) fn modes(repo: &str, checkout: &Path, machine: &Path) -> anyhow::Result<Modes> {
    let under = super::machine_config(Some(machine), repo)?;
    let yours = under.mode.clone();
    let section = under.under.section.as_ref();
    let own = section.is_some_and(|s| s.contains_key("mode"));
    let mut host = under.host.clone();
    let read = on_base(checkout).map(|src| {
        let table = super::merge_table(&src)?;
        let theirs = table.get("mode").and_then(toml::Value::as_str);
        let base = super::of_base(&src, &under)?;
        anyhow::Ok((base.mode, base.host, theirs.map(String::from)))
    });
    let (held, theirs, unread) = match read {
        Some(Ok((held, there, theirs))) => {
            host = there;
            (held, theirs, None)
        }
        Some(Err(e)) => (yours.clone(), None, Some(e)),
        None => (yours.clone(), None, None),
    };
    Ok(Modes {
        held,
        yours,
        theirs,
        own,
        host,
        unread,
    })
}

/// `[decide]` (#2823). Until the release turns it on, nothing acts on it and who sets it is
/// told so; after, a word or key that no row reads is named.
fn decide_findings(
    checkouts: &BTreeMap<String, PathBuf>,
    machine: &Path,
    on: bool,
) -> Vec<Finding> {
    let said = |src: String| match on {
        true => crate::decide::unknown_words(&src),
        false => {
            let sets = src
                .parse::<toml::Table>()
                .is_ok_and(|t| t.contains_key("decide"));
            let why =
                "[decide] has no effect in this release: who decides what stays as it is today";
            sets.then(|| why.to_string())
        }
    };
    let wide = std::fs::read_to_string(machine.join("fleet.toml")).ok();
    let mut out: Vec<Finding> = (wide.and_then(said))
        .map(|why| finding("fleet-rules", "decide", why))
        .into_iter()
        .collect();
    out.extend(checkouts.iter().filter_map(|(repo, dir)| {
        let why = on_base(dir).and_then(said)?;
        Some(finding("fleet-rules", repo, why))
    }));
    out
}

/// `merge-mode`: a `[merge] mode` this program does not know, and the repositories with none.
fn mode_findings(checkouts: &BTreeMap<String, PathBuf>, machine: &Path) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut unset = Vec::new();
    for (repo, dir) in checkouts {
        let Some(mode) = mode_of(repo, dir, machine) else {
            continue;
        };
        match mode {
            None => unset.push(repo.as_str()),
            Some(word) if !MergeMode::known(&word) => out.push(finding(
                "merge-mode",
                repo,
                format!("[merge] mode {word:?} is not known here: it is read as \"ask\""),
            )),
            Some(_) => {}
        }
    }
    // Nobody may set the key yet: an older binary refuses the file.
    if crate::writers::WRITERS_ON && !unset.is_empty() {
        out.push(finding(
            "merge-mode",
            "merges",
            format!(
                "not set for {}, so only the agents' texts say who decides. To set it: \
                 agent-fleet setup --merges ask (or visible, leads, never)",
                unset.join(", ")
            ),
        ));
    }
    out
}

/// The repository's whole fleet.toml as the default branch has it; the checkout's, where there
/// is no `origin/HEAD`.
fn on_base(checkout: &Path) -> Option<String> {
    let git = |args: &[&str]| crate::worktree::git(checkout, args);
    let found = match git(&["rev-parse", "--abbrev-ref", "origin/HEAD"]) {
        Some(base) => git(&["show", &format!("{base}:.agent-fleet/fleet.toml")]),
        None => std::fs::read_to_string(checkout.join(".agent-fleet/fleet.toml")).ok(),
    };
    found.filter(|src| !crate::fleet_config::is_addition(src))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_decide_table_is_said_to_have_no_effect() {
        let d = tempfile::tempdir().unwrap();
        let of = |on| super::decide_findings(&Default::default(), d.path(), on);
        assert!(of(false).is_empty() && of(true).is_empty());
        std::fs::write(d.path().join("fleet.toml"), "[decide]\ndeploy = 7\n").unwrap();
        assert!(of(false)[0].detail.contains("has no effect"));
        assert!(of(true)[0].detail.contains("neither"));
        std::fs::write(d.path().join("fleet.toml"), "[decide]\ndeploy = \"lead\"\n").unwrap();
        assert!(of(true).is_empty());
    }

    use super::*;

    #[test]
    fn the_merge_host_the_screen_reads_is_the_one_a_merge_runs_on() {
        let git = |dir: &Path, args: &[&str]| {
            let mut git = std::process::Command::new("git");
            git.current_dir(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
            assert!(git.args(args).output().unwrap().status.success());
        };
        let theirs = "[merge]\nhost = \"theirs\"\n";
        for (yours, host) in [
            ("[merge]\nhost = \"wide\"\n", "theirs"),
            ("[merge.repos.\"o/r\"]\nhost = \"section\"\n", "section"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (origin, co) = (dir.path().join("origin"), dir.path().join("co"));
            std::fs::create_dir_all(origin.join(".agent-fleet")).unwrap();
            git(&origin, &["init", "-q", "-b", "main"]);
            std::fs::write(origin.join(".agent-fleet/fleet.toml"), theirs).unwrap();
            git(&origin, &["add", "-A"]);
            git(&origin, &["commit", "-q", "-m", "rules"]);
            git(dir.path(), &["clone", "-q", "origin", "co"]);
            std::fs::write(dir.path().join("fleet.toml"), yours).unwrap();
            let read = modes("o/r", &co, dir.path()).unwrap();
            let under = super::super::machine_config(Some(dir.path()), "o/r").unwrap();
            let merged = super::super::of_base(theirs, &under).unwrap();
            assert_eq!(read.host.as_deref(), Some(host));
            assert_eq!(read.host, merged.host);
        }
    }

    #[test]
    fn a_held_decide_key_is_said_once() {
        let (machine, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(
            machine.path().join("fleet.toml"),
            "[decide]\ndeploy = \"you\"\n",
        )
        .unwrap();
        std::fs::create_dir(repo.path().join(".agent-fleet")).unwrap();
        let theirs = "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n\
                      [[rules]]\nprofile = \"p\"\n[decide]\ndeploy = \"lead\"\n";
        std::fs::write(repo.path().join(".agent-fleet/fleet.toml"), theirs).unwrap();
        let checkouts = BTreeMap::from([("o/r".to_string(), repo.path().to_path_buf())]);
        let said = |on| {
            let found = held_rule_findings(&checkouts, machine.path(), on);
            let found = found.into_iter().filter(|f| f.kind == "fleet-rules");
            found.map(|f| f.detail).collect::<Vec<_>>()
        };
        let off = said(false);
        assert!(off.iter().all(|d| !d.contains("settle")), "{off:?}");
        assert!(off.iter().any(|d| d.contains("no effect")), "{off:?}");
        let on = said(true);
        assert_eq!(on.len(), 1, "{on:?}");
        assert!(on[0].starts_with("decide.deploy: stays \"you\""), "{on:?}");
        assert!(
            on[0].ends_with("make the two the same to settle it"),
            "{on:?}"
        );
    }

    #[test]
    fn the_report_names_what_a_repositorys_file_gains_and_what_it_is_kept_from() {
        let dir = tempfile::tempdir().unwrap();
        let (machine, co) = (dir.path().join("m"), dir.path().join("co"));
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            "base = \"origin/dev\"\n[merge]\ngate = \"wide.sh\"\n[merge.repos.\"O/R\"]\nhost = \"box\"\n",
        )
        .unwrap();
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n[merge]\ngate = \"own.sh\"\n",
        )
        .unwrap();
        let (found, why) = report(&machine, "o/r", &co).unwrap();
        assert_eq!(why, None);
        let lines: Vec<String> = found.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                "base: before unset (built in), after \"origin/dev\", from the machine's fleet.toml",
                "merge.host: before unset (built in), after \"box\", from the machine's section for the repository",
            ]
        );
    }

    /// The finding names `setup --merges`. A word nobody knows is named too.
    #[test]
    fn a_repository_with_no_mode_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let checkouts = BTreeMap::from([("o/r".to_string(), dir.path().join("co"))]);
        let said = |toml: &str| {
            std::fs::write(dir.path().join("fleet.toml"), toml).unwrap();
            let found = held_rule_findings(&checkouts, dir.path(), true);
            found.into_iter().map(|f| f.detail).collect::<Vec<_>>()
        };
        let none = said("[merge]\n");
        assert!(none.iter().any(|d| d.contains("--merges")), "{none:?}");
        let odd = said("[merge]\nmode = \"later\"\n");
        assert!(
            odd.iter().any(|d| d.contains("\"later\" is not known")),
            "{odd:?}"
        );
    }

    #[test]
    fn an_inherited_gate_the_repository_lacks_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let (machine, co) = (dir.path().join("m"), dir.path().join("co"));
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::create_dir_all(&co).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            "[merge]\ngate = \"wide.sh\"\n[merge.repos.\"o/r\"]\nhost = \"box\"\n",
        )
        .unwrap();
        let repos = BTreeMap::from([("o/r".to_string(), co.clone())]);
        let rules = |repos| {
            let all = held_rule_findings(repos, &machine, true).into_iter();
            all.filter(|f| f.kind == "fleet-rules").collect::<Vec<_>>()
        };
        let named = rules(&repos);
        assert_eq!(named.len(), 1, "{named:?}");
        assert!(format!("{named:?}").contains("no such script"), "{named:?}");
        std::fs::write(co.join("wide.sh"), "").unwrap();
        assert!(rules(&repos).is_empty());
    }

    #[test]
    fn a_value_held_from_the_machines_section_is_settled_there() {
        let dir = tempfile::tempdir().unwrap();
        let (machine, co) = (dir.path().join("m"), dir.path().join("co"));
        std::fs::create_dir_all(co.join(".agent-fleet")).unwrap();
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            "[merge.repos.\"o/r\"]\nup_to_date = false\n",
        )
        .unwrap();
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n[merge]\nup_to_date = true\n",
        )
        .unwrap();
        let repos = BTreeMap::from([("o/r".to_string(), co)]);
        let named = format!("{:?}", held_rule_findings(&repos, &machine, true));
        assert!(named.contains("out of the machine's section"), "{named}");
        assert!(!named.contains("into the repository's"), "{named}");
    }
}
