//! The `fleet` skill `setup` gives the person's own agent programs, so that a chat of theirs can
//! give the fleet work (#2192): only after a yes, never over a file it did not write, and taken
//! away by `setup --remove` while it is as written.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::run;
use crate::program;

const SKILL: &str = include_str!("../../../skills/fleet/SKILL.md");

/// The skill's file for each program of `kinds` that reads the person's skills.
pub(super) fn places(kinds: &[&str], env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let home = env("HOME").map(PathBuf::from);
    program::all()
        .iter()
        .filter(|p| kinds.contains(&p.kind))
        .filter_map(|p| p.skills)
        .filter_map(|s| {
            let own = s.var.and_then(&env).filter(|v| !v.is_empty());
            let dir = own.map(PathBuf::from);
            let dir = dir.or_else(|| home.as_ref().map(|h| h.join(s.dot)))?;
            Some(dir.join("skills/fleet/SKILL.md"))
        })
        .collect()
}

/// What the yes costs, said with the question.
fn question(files: &[&PathBuf]) -> String {
    let files: Vec<String> = files.iter().map(|f| format!("  {}", f.display())).collect();
    format!(
        "A chat of yours can give the fleet work through a skill, `fleet`. A yes writes a file in \
         your own folder:\n{}\nEach new session reads one line about it, and while a task runs the \
         chat takes one short turn about every two hours without news.\nAdd it (yes/no)",
        files.join("\n")
    )
}

/// The question put to a person, and their answer.
pub(super) type Asks<'a> = &'a dyn Fn(&str) -> Result<String>;

/// Writes the skill where it is wanted: asked with `ask` where a file is new, unless `agreed`.
/// A yes given here is written down with `record` before the first file. Returns what is left to
/// say to the person: nothing after their no.
pub(super) fn give(
    data_dir: &Path,
    files: &[PathBuf],
    agreed: bool,
    ask: Option<Asks<'_>>,
    record: &dyn Fn() -> Result<()>,
) -> Result<Vec<String>> {
    let written = run::skill_files(data_dir)?;
    let mut said = Vec::new();
    let mut new = Vec::new();
    for file in files {
        if file.symlink_metadata().is_err() {
            new.push(file);
            continue;
        }
        let now = std::fs::read(file).ok();
        if now.as_deref() == Some(SKILL.as_bytes()) {
            continue;
        }
        if written
            .iter()
            .any(|w| w.file == *file && run::as_written(w))
        {
            std::fs::write(file, SKILL).with_context(|| format!("write {}", file.display()))?;
            run::note_skill(data_dir, file)?;
        } else {
            said.push(format!(
                "kept {}: it is not as this fleet's setup wrote it",
                file.display()
            ));
        }
    }
    if new.is_empty() {
        return Ok(said);
    }
    if !agreed {
        let Some(ask) = ask else {
            said.push(
                "for a chat of yours to give the fleet work (skill `fleet`): \
                 `agent-fleet setup --agreed chat-skill`"
                    .into(),
            );
            return Ok(said);
        };
        if ask(&question(&new))? != "yes" {
            return Ok(said);
        }
        record()?;
    }
    for file in new {
        let dir = file.parent().context("a skill file has a folder")?;
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        std::fs::File::create_new(file)
            .and_then(|mut f| f.write_all(SKILL.as_bytes()))
            .with_context(|| format!("write {}", file.display()))?;
        run::note_skill(data_dir, file)?;
    }
    Ok(said)
}

/// For `setup --remove`: the files `setup` wrote that are as it left them, and their empty folder.
pub(super) fn take_away(data_dir: &Path) -> Result<Vec<String>> {
    let mut said = Vec::new();
    for wrote in run::skill_files(data_dir)? {
        let file = &wrote.file;
        if run::as_written(&wrote) {
            std::fs::remove_file(file).with_context(|| format!("delete {}", file.display()))?;
            if let Some(dir) = file.parent() {
                // Refused while something else is in it.
                let _ = std::fs::remove_dir(dir);
            }
            said.push(format!("removed {}", file.display()));
        } else if file.symlink_metadata().is_ok() {
            said.push(format!(
                "kept {}: changed since setup wrote it",
                file.display()
            ));
        }
        run::drop_skill(data_dir, file)?;
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places_in(home: &Path) -> Vec<PathBuf> {
        let home = home.as_os_str().to_owned();
        places(&["claude", "codex", "omp"], |v| {
            (v == "HOME").then(|| home.clone())
        })
    }

    #[test]
    fn each_program_reads_it_from_its_own_folder() {
        let at = places_in(Path::new("/h"));
        assert_eq!(
            at,
            [
                PathBuf::from("/h/.claude/skills/fleet/SKILL.md"),
                PathBuf::from("/h/.agents/skills/fleet/SKILL.md"),
            ]
        );
        let moved = places(&["claude"], |v| {
            (v == "CLAUDE_CONFIG_DIR").then(|| "/c".into())
        });
        assert_eq!(moved, [PathBuf::from("/c/skills/fleet/SKILL.md")]);
    }

    #[test]
    fn written_after_a_yes_only_and_taken_away_while_unchanged() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let files = places_in(d.path());
        let no = |_: &str| Ok("no".to_string());
        let yes = |q: &str| {
            assert!(q.contains(".agents") && q.contains("two hours"), "{q}");
            Ok("yes".to_string())
        };
        let recorded = std::cell::Cell::new(0);
        let record = || {
            assert!(
                files.iter().all(|f| !f.exists()),
                "the yes comes before a file"
            );
            recorded.set(recorded.get() + 1);
            Ok(())
        };
        // No terminal and no flag: the way is said. A no: nothing more.
        let said = give(&data, &files, false, None, &record).unwrap();
        assert!(said[0].contains("--agreed chat-skill"), "{said:?}");
        let said = give(&data, &files, false, Some(&no), &record).unwrap();
        assert!(said.is_empty(), "{said:?}");
        assert!(files.iter().all(|f| !f.exists()) && recorded.get() == 0);
        let said = give(&data, &files, false, Some(&yes), &record).unwrap();
        assert!(said.is_empty() && recorded.get() == 1, "{said:?}");
        assert!(
            files
                .iter()
                .all(|f| std::fs::read_to_string(f).unwrap() == SKILL)
        );
        // Again: nothing to ask and nothing to say.
        assert!(
            give(&data, &files, false, None, &record)
                .unwrap()
                .is_empty()
        );

        std::fs::write(&files[0], "mine now").unwrap();
        let said = give(&data, &files, true, None, &record).unwrap();
        assert!(said[0].starts_with("kept "), "{said:?}");
        let said = take_away(&data).unwrap();
        assert!(said.iter().any(|l| l.contains("changed since")), "{said:?}");
        assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), "mine now");
        assert!(!files[1].parent().unwrap().exists());
        assert!(take_away(&data).unwrap().is_empty());
    }

    #[test]
    fn a_file_of_the_persons_own_is_never_written_over() {
        let d = tempfile::tempdir().unwrap();
        let files = places_in(d.path());
        std::fs::create_dir_all(files[0].parent().unwrap()).unwrap();
        std::fs::write(&files[0], "their own fleet skill").unwrap();
        let said = give(d.path(), &files[..1], true, None, &|| Ok(())).unwrap();
        assert!(said[0].starts_with("kept "), "{said:?}");
        assert_eq!(
            std::fs::read_to_string(&files[0]).unwrap(),
            "their own fleet skill"
        );
        assert!(take_away(d.path()).unwrap().is_empty());
    }
}
