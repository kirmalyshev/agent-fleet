//! The `fleet` skill for the person's own agent programs, so that a chat of theirs can give the
//! fleet work (#2192). On trial: only `setup --chat-skill` writes it, never over a file it did not
//! write, and it is taken away while it is as written.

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

/// Writes the skill into `files`: the command is the person's yes, written down before the first
/// file. A file `setup` did not write, or one changed since, stays. Returns a line for each.
pub(super) fn give(data_dir: &Path, files: &[PathBuf]) -> Result<Vec<String>> {
    let written = run::skill_files(data_dir)?;
    let mut said = Vec::new();
    for file in files {
        let shown = file.display();
        let is_new = file.symlink_metadata().is_err();
        if !is_new {
            if std::fs::read(file).ok().as_deref() == Some(SKILL.as_bytes()) {
                said.push(format!("already there: {shown}"));
                continue;
            }
            let ours = written
                .iter()
                .any(|w| w.file == *file && run::as_written(w));
            if !ours {
                said.push(format!(
                    "kept {shown}: it is not as this fleet's setup wrote it"
                ));
                continue;
            }
        }
        run::note_yes(data_dir, &["chat-skill"])?;
        let dir = file.parent().context("a skill file has a folder")?;
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        match is_new {
            true => std::fs::File::create_new(file).and_then(|mut f| f.write_all(SKILL.as_bytes())),
            false => std::fs::write(file, SKILL),
        }
        .with_context(|| format!("write {shown}"))?;
        run::note_skill(data_dir, file)?;
        said.push(format!("wrote {shown}"));
    }
    Ok(said)
}

/// For `setup --chat-skill --remove`, and `setup --remove`: the files `setup` wrote that are as it left them, and their empty folder.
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
    fn written_updated_and_taken_away_while_unchanged() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let files = places_in(d.path());
        let said = give(&data, &files).unwrap();
        assert!(said.iter().all(|l| l.starts_with("wrote ")), "{said:?}");
        assert!(
            files
                .iter()
                .all(|f| std::fs::read_to_string(f).unwrap() == SKILL)
        );
        let record = std::fs::read_to_string(data.join("setup-record.json")).unwrap();
        assert!(record.contains("\"chat-skill\""), "the yes is written down");
        let said = give(&data, &files).unwrap();
        assert!(said[0].starts_with("already there: "), "{said:?}");

        std::fs::write(&files[0], "mine now").unwrap();
        let said = give(&data, &files).unwrap();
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
        let said = give(d.path(), &files[..1]).unwrap();
        assert!(said[0].starts_with("kept "), "{said:?}");
        assert_eq!(
            std::fs::read_to_string(&files[0]).unwrap(),
            "their own fleet skill"
        );
        assert!(take_away(d.path()).unwrap().is_empty());
    }
}
