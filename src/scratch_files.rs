//! What in an agent's scratch folder keeps it (#3235). It reads names, deletes nothing, follows
//! no link and knows no caller. std only, so that every caller lies above it.

use std::path::{Path, PathBuf};

/// A file of this name where `keep_of` looks: a person keeps the whole folder.
pub const KEEP: &str = "keep";

/// The `keep` that holds the scratch folder `dir`: at its top, in a scratchpad in it, or in a
/// folder above one. One that cannot be said not to be there holds too, and so does a folder or
/// an entry that cannot be read: what lies in it is not known.
pub fn keep_of(dir: &Path) -> Option<PathBuf> {
    let there = |at: &Path| {
        let keep = at.join(KEEP);
        (!matches!(keep.try_exists(), Ok(false))).then_some(keep)
    };
    /// Looks below `at`; true when a scratchpad is there.
    fn below(
        at: &Path,
        there: &impl Fn(&Path) -> Option<PathBuf>,
        found: &mut Option<PathBuf>,
    ) -> bool {
        // What is gone since it was listed holds nothing.
        let unread = |e: std::io::Error, found: &mut Option<PathBuf>| {
            if e.kind() != std::io::ErrorKind::NotFound && found.is_none() {
                *found = Some(at.join(KEEP));
            }
        };
        let list = match std::fs::read_dir(at) {
            Ok(list) => list,
            Err(e) => {
                unread(e, found);
                return false;
            }
        };
        let mut pads = false;
        for entry in list {
            let (entry, kind) = match entry.and_then(|e| Ok((e.file_type()?, e))) {
                Ok((kind, entry)) => (entry, kind),
                Err(e) => {
                    unread(e, found);
                    continue;
                }
            };
            if !kind.is_dir() {
                continue;
            }
            let path = entry.path();
            let pad = entry.file_name() == "scratchpad";
            let holds = below(&path, there, found);
            if (pad || holds) && found.is_none() {
                *found = there(&path);
            }
            pads |= pad || holds;
        }
        pads
    }
    let mut found = there(dir);
    if found.is_none() {
        below(dir, &there, &mut found);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn put(dir: &Path, path: &str) {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "").unwrap();
    }

    #[test]
    fn a_keep_holds_at_the_top_in_a_scratchpad_and_above_one() {
        for at in [
            "keep",
            "claude-1001/s/h/x/scratchpad/keep",
            "claude-1001/keep",
        ] {
            let d = tempfile::tempdir().unwrap();
            put(d.path(), "claude-1001/s/h/x/scratchpad/f");
            put(d.path(), at);
            assert_eq!(keep_of(d.path()), Some(d.path().join(at)));
        }
    }

    #[test]
    fn no_other_keep_holds_and_a_missing_folder_has_none() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "one/keep");
        put(d.path(), "claude-1001/s/scratchpad/sub/keep");
        put(d.path(), "claude-1001/s/scratchpad/keep.txt");
        assert_eq!(keep_of(d.path()), None);
        assert_eq!(keep_of(&d.path().join("gone")), None);
    }

    #[test]
    fn what_cannot_be_looked_up_or_listed_keeps() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "shut/f");
        let shut = d.path().join("shut");
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0)).unwrap();
        let read = std::fs::read_dir(&shut).is_ok();
        let (below, itself) = (keep_of(d.path()), keep_of(&shut));
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root reads it all the same.
        if !read {
            assert!(below.is_some(), "not listed");
            assert!(itself.is_some(), "not looked up");
        }
    }
}
