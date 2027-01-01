//! What in an agent's scratch folder keeps it (#3235). It reads names, deletes nothing, follows
//! no link and knows no caller. std only, so that every caller lies above it.

use std::path::Path;

/// A file of this name where `keep_of` looks: a person keeps the whole folder.
pub const KEEP: &str = "keep";

/// Whether a `keep` holds a scratch folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keeping {
    /// There is one.
    There,
    /// A folder or an entry cannot be read, or a `keep` not looked up: it may hold one.
    NotKnown,
    No,
}

/// Looks for a `keep` at the top of `dir`, in a scratchpad in it and in a folder above one.
pub fn keep_of(dir: &Path) -> Keeping {
    /// What is gone since it was listed holds nothing.
    fn unread(e: &std::io::Error, found: &mut Keeping) {
        if e.kind() != std::io::ErrorKind::NotFound && *found == Keeping::No {
            *found = Keeping::NotKnown;
        }
    }
    fn there(at: &Path, found: &mut Keeping) {
        match at.join(KEEP).try_exists() {
            Ok(true) => *found = Keeping::There,
            Ok(false) => {}
            Err(e) => unread(&e, found),
        }
    }
    /// Looks below `at`; true when a scratchpad is there.
    fn below(at: &Path, found: &mut Keeping) -> bool {
        let list = match std::fs::read_dir(at) {
            Ok(list) => list,
            Err(e) => {
                unread(&e, found);
                return false;
            }
        };
        let mut pads = false;
        for entry in list {
            let (entry, kind) = match entry.and_then(|e| Ok((e.file_type()?, e))) {
                Ok((kind, entry)) => (entry, kind),
                Err(e) => {
                    unread(&e, found);
                    continue;
                }
            };
            if !kind.is_dir() {
                continue;
            }
            let path = entry.path();
            let pad = entry.file_name() == "scratchpad";
            let holds = below(&path, found);
            if pad || holds {
                there(&path, found);
            }
            pads |= pad || holds;
        }
        pads
    }
    let mut found = Keeping::No;
    there(dir, &mut found);
    if found != Keeping::There {
        below(dir, &mut found);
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
            assert_eq!(keep_of(d.path()), Keeping::There, "{at}");
        }
    }

    #[test]
    fn no_other_keep_holds_and_a_missing_folder_has_none() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "one/keep");
        put(d.path(), "claude-1001/s/scratchpad/sub/keep");
        put(d.path(), "claude-1001/s/scratchpad/keep.txt");
        assert_eq!(keep_of(d.path()), Keeping::No);
        assert_eq!(keep_of(&d.path().join("gone")), Keeping::No);
    }

    #[test]
    fn what_cannot_be_looked_up_or_listed_keeps() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "shut/f");
        let shut = d.path().join("shut");
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o0)).unwrap();
        let read = std::fs::read_dir(&shut).is_ok();
        let (below, itself) = (keep_of(d.path()), keep_of(&shut));
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root reads it all the same.
        if !read {
            assert_eq!(below, Keeping::NotKnown, "not listed");
            assert_eq!(itself, Keeping::NotKnown, "not looked up");
        }
    }
}
