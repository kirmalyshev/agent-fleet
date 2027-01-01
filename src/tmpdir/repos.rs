//! #2567: the repositories in an agent's scratch dir, found before the dir is removed. One that
//! could be somebody's work is not removed with the dir: the whole dir is moved aside, under
//! `<base>/.held`, and the sweep's proof says what of it goes. Nothing here runs git: thousands
//! of repositories that killed test runs left are told apart by their config alone.

use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The folder under the scratch base that holds the dirs moved aside. No session is named so.
pub const HELD: &str = ".held";

/// What `find` saw.
#[derive(Debug, Default)]
pub struct Repos {
    /// Each directory holding a `.git`, directory or file, the root and the ones inside
    /// another included. A submodule checked out in its repository is that repository's.
    pub found: Vec<PathBuf>,
    /// The directories that could not be listed or looked into, one without the rights too.
    pub unread: Vec<PathBuf>,
}

/// The repositories in `dir`, links not followed. Every folder is looked into, build output and
/// packages too (#2567): a clone can lie in any. No rights are changed.
pub fn find(dir: &Path) -> Repos {
    find_with(dir, None)
}

/// Gives back the rights on every folder of `dir` this user locked, through no link.
pub fn open_all(dir: &Path) {
    // SAFETY: no arguments, never fails.
    let _ = find_with(dir, Some(unsafe { libc::geteuid() }));
}

/// [`find`]; with `owner`, a folder of that user's that lacks its owner's rights gets them back
/// before it is looked into (a tool's sandbox leaves such, #2288), and keeps them.
fn find_with(dir: &Path, owner: Option<u32>) -> Repos {
    // What is gone since it was listed hides nothing: a test run removes its own as we look.
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let mut out = Repos::default();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(at) = todo.pop() {
        if let Some(owner) = owner {
            open_own(&at, owner);
        }
        let mut unread = false;
        match std::fs::symlink_metadata(at.join(".git")) {
            Ok(_) if !a_submodule(&at, &out.found) => out.found.push(at.clone()),
            Err(e) if !gone(&e) => unread = true,
            _ => {}
        }
        match std::fs::read_dir(&at) {
            Ok(list) => {
                for entry in list {
                    match entry.and_then(|e| Ok((e.file_type()?, e))) {
                        Ok((kind, entry)) if kind.is_dir() && entry.file_name() != ".git" => {
                            todo.push(entry.path());
                        }
                        Err(e) if !gone(&e) => unread = true,
                        _ => {}
                    }
                }
            }
            Err(e) if !gone(&e) => unread = true,
            Err(_) => {}
        }
        if unread {
            out.unread.push(at);
        }
    }
    out.found.sort();
    out
}

/// Gives `owner` the rights on its folder `at` back where one is missing, through no link. What
/// cannot be given shows when the folder is looked into.
fn open_own(at: &Path, owner: u32) {
    use rustix::fs::{Mode, OFlags};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    let Ok(m) = std::fs::symlink_metadata(at) else {
        return;
    };
    if !m.is_dir() || m.uid() != owner || m.mode() & 0o700 == 0o700 {
        return;
    }
    let (Some(parent), Some(name)) = (at.parent(), at.file_name()) else {
        return;
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let Ok(parent) = rustix::fs::open(parent, flags, Mode::empty()) else {
        return;
    };
    if let Ok(name) = std::ffi::CString::new(name.as_bytes()) {
        use std::os::fd::AsFd as _;
        if let Err(e) = crate::platform::open_to_owner(parent.as_fd(), &name, owner) {
            eprintln!("agent-fleet: {}: {e}", at.display());
        }
    }
}

/// Whether the checkout at `at` is a submodule of one of `outer`: its git dir lies in that
/// one's `modules`.
fn a_submodule(at: &Path, outer: &[PathBuf]) -> bool {
    let Some(gitdir) = pointed_at(at) else {
        return false;
    };
    let gitdir = std::fs::canonicalize(&gitdir).unwrap_or(gitdir);
    outer
        .iter()
        .filter(|o| at.starts_with(o))
        .any(|o| std::fs::canonicalize(o.join(".git/modules")).is_ok_and(|m| gitdir.starts_with(m)))
}

/// The git dir the `.git` file of `repo` names.
fn pointed_at(repo: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(repo.join(".git")).ok()?;
    Some(repo.join(text.trim().strip_prefix("gitdir:")?.trim()))
}

/// What [`common`] found. `Gone` alone says there is no repository any more (#2567).
#[derive(Debug, PartialEq)]
pub enum Common {
    There(PathBuf),
    Gone,
    /// Out of reach or not understood: it may hold work.
    Unread,
}

/// The git dir that holds the config and objects of the repository at `repo`: `.git`, or for a
/// linked worktree the one it belongs to.
pub fn common(repo: &Path) -> Common {
    let failed = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => Common::Gone,
        _ => Common::Unread,
    };
    let dot = repo.join(".git");
    match std::fs::metadata(&dot) {
        Ok(m) if m.is_dir() => return Common::There(dot),
        Ok(_) => {}
        Err(e) => return failed(e),
    }
    let text = match std::fs::read_to_string(&dot) {
        Ok(text) => text,
        Err(e) => return failed(e),
    };
    let Some(gitdir) = text.trim().strip_prefix("gitdir:") else {
        return Common::Unread;
    };
    let gitdir = repo.join(gitdir.trim());
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(c) => gitdir.join(c.trim()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => gitdir,
        Err(_) => return Common::Unread,
    };
    std::fs::canonicalize(common).map_or_else(failed, Common::There)
}

/// The git dir [`common`] finds, when it can be read.
pub fn common_dir(repo: &Path) -> Option<PathBuf> {
    match common(repo) {
        Common::There(dir) => Some(dir),
        Common::Gone | Common::Unread => None,
    }
}

/// The URL of every remote the config of `common` names.
pub fn remotes(common: &Path) -> std::io::Result<Vec<String>> {
    let text = std::fs::read_to_string(common.join("config"))?;
    let mut in_remote = false;
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[') {
            in_remote = section.starts_with("remote ");
        } else if in_remote
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("url")
        {
            out.push(value.trim().trim_matches('"').to_string());
        }
    }
    Ok(out)
}

/// The path a remote URL names on this machine; `None` for an address of another one.
pub fn local_path(url: &str) -> Option<&str> {
    if let Some(path) = url.strip_prefix("file://") {
        return Some(path);
    }
    let host = url.split('/').next().unwrap_or_default();
    (!url.contains("://") && !host.contains(':')).then_some(url)
}

/// Where temp files of this machine live, `base` (the scratch base) among them: a remote in one
/// is a test's.
pub fn temp_roots(base: &Path) -> Vec<PathBuf> {
    let mut out = vec![base.to_path_buf()];
    // A test's own repositories are all in the machine's temp dir: it names its roots itself.
    if !cfg!(test) {
        out.extend([PathBuf::from("/tmp"), std::env::temp_dir()]);
        out.extend(super::base());
    }
    out.iter()
        .flat_map(|r| [Some(r.clone()), std::fs::canonicalize(r).ok()])
        .flatten()
        .collect()
}

/// How far a remote that is a repository of a temp root is followed.
const CHAIN: usize = 5;

/// Whether the repository at `repo` could be somebody's work: it has a remote that is an address,
/// a path outside every temp root, or a repository here that could be. One whose config cannot be
/// read could be. No remote, or only temp ones, is what tests leave. A repository begun by hand
/// with no remote counts as that too.
pub fn could_be_work(repo: &Path, temp: &[PathBuf]) -> bool {
    match common(repo) {
        Common::There(dir) => a_remote_of_work(&dir, temp, CHAIN),
        // A worktree whose repository is gone: git can say nothing about its files.
        Common::Gone => false,
        Common::Unread => true,
    }
}

fn a_remote_of_work(common: &Path, temp: &[PathBuf], follow: usize) -> bool {
    let Ok(urls) = remotes(common) else {
        return true;
    };
    urls.iter().any(|url| match local_remote(common, url) {
        None => true,
        Some(path) => {
            !temp.iter().any(|root| path.starts_with(root))
                || (follow > 0
                    && repository_at(&path).is_some_and(|c| a_remote_of_work(&c, temp, follow - 1)))
        }
    })
}

/// The path on this machine the remote `url` of the repository with `common` names.
pub fn local_remote(common: &Path, url: &str) -> Option<PathBuf> {
    // A relative path starts at the checkout, or at a bare repository itself.
    let at = match common.file_name() {
        Some(n) if n == ".git" => common.parent()?,
        _ => common,
    };
    let path = at.join(local_path(url)?);
    Some(std::fs::canonicalize(&path).unwrap_or(path))
}

/// The git dir of the repository at `path`, a bare one too.
pub fn repository_at(path: &Path) -> Option<PathBuf> {
    if std::fs::symlink_metadata(path.join(".git")).is_ok() {
        return common_dir(path);
    }
    (path.join("HEAD").is_file() && path.join("config").is_file()).then(|| path.to_path_buf())
}

/// Puts `text` at `file` by a new file beside it and a rename: a full disk or a crash leaves
/// the old text, never a part of one.
fn replace(file: &Path, text: &str) -> std::io::Result<()> {
    let dir = file
        .parent()
        .ok_or_else(|| std::io::Error::other("no folder"))?;
    let mut new = tempfile::NamedTempFile::new_in(dir)?;
    new.write_all(text.as_bytes())?;
    if let Ok(was) = std::fs::metadata(file) {
        new.as_file().set_permissions(was.permissions())?;
    }
    new.as_file().sync_all()?;
    new.persist(file)?;
    Ok(())
}

/// The absolute paths git keeps in the repositories `repos`, moved from under `from` to under
/// `to`, name the new place, so what was one repository before is one still. Done twice it
/// changes nothing.
fn relocate(from: &[PathBuf], to: &Path, repos: &[PathBuf]) -> std::io::Result<()> {
    let rewrite_one = |file: &Path| -> std::io::Result<()> {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut new = text.clone();
        for old in from {
            let (old, to) = (old.to_string_lossy(), to.to_string_lossy());
            // A whole path component: `dv-1` is not the start of `dv-10`.
            for end in ["/", "\n", "\""] {
                new = new.replace(&format!("{old}{end}"), &format!("{to}{end}"));
            }
            if new.ends_with(old.as_ref()) {
                new.replace_range(new.len() - old.len().., &to);
            }
        }
        match new == text {
            true => Ok(()),
            false => replace(file, &new),
        }
    };
    let rewrite = |file: &Path| rewrite_one(file).map_err(|e| named(file, e));
    for repo in repos {
        let dot = repo.join(".git");
        if dot.is_file() {
            rewrite(&dot)?;
            continue;
        }
        let mut git_dirs = vec![dot];
        while let Some(git) = git_dirs.pop() {
            rewrite(&git.join("config"))?;
            rewrite(&git.join("objects/info/alternates"))?;
            let below = |name: &str| std::fs::read_dir(git.join(name)).into_iter().flatten();
            for tree in below("worktrees").flatten() {
                rewrite(&tree.path().join("gitdir"))?;
            }
            git_dirs.extend(
                below("modules")
                    .flatten()
                    .map(|m| m.path())
                    .filter(|m| m.is_dir()),
            );
        }
    }
    Ok(())
}

/// `e`, naming the file it happened on.
fn named(file: &Path, e: std::io::Error) -> std::io::Error {
    std::io::Error::new(e.kind(), format!("{}: {e}", file.display()))
}

/// Beside a dir moved aside, until git's paths in it are rewritten: where it was.
pub fn moved_from(held: &Path) -> PathBuf {
    let mut name = held.file_name().unwrap_or_default().to_os_string();
    name.push(".from");
    held.with_file_name(name)
}

/// Finishes the move of `held`: rewrites what still names the old place. Nothing in it may be
/// judged before this says `Ok`.
///
/// Two runs may meet on one folder, the retire's and the host's look. The note goes only after
/// a whole pass, and a run that finds it makes its own, so no note means a rewritten folder.
/// The slower run may still write while the faster one's look empties the folder: its temp
/// file then fails an `rmdir`, which keeps the folder for a later pass, or its write finds the
/// folder gone, which is a line in the log.
pub fn finish_move(held: &Path) -> std::io::Result<()> {
    finish_move_then(held, || {})
}

/// `finish_move`, with `rewritten` run between the rewrite and the removal of the note.
fn finish_move_then(held: &Path, rewritten: impl FnOnce()) -> std::io::Result<()> {
    let note = moved_from(held);
    let text = match std::fs::read_to_string(&note) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(named(&note, e)),
    };
    let was: Vec<PathBuf> = text.lines().map(PathBuf::from).collect();
    relocate(&was, held, &find(held).found)?;
    rewritten();
    match std::fs::remove_file(&note) {
        // Another run finished the same rewrite.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        done => done.map_err(|e| named(&note, e)),
    }
}

/// `dir`, a scratch dir (`<base>/<session>/<name>`), moved under `<base>/.held` when a
/// repository in it could be somebody's work, or not all of it could be listed. `Ok(None)`:
/// nothing in it asks for that.
pub fn set_aside(dir: &Path, temp: &[PathBuf]) -> std::io::Result<Option<PathBuf>> {
    // SAFETY: no arguments, never fails.
    let repos = find_with(dir, Some(unsafe { libc::geteuid() }));
    if repos.unread.is_empty() && !repos.found.iter().any(|r| could_be_work(r, temp)) {
        return Ok(None);
    }
    let parts = || {
        let session = dir.parent()?;
        Some((session.parent()?, session.file_name()?, dir.file_name()?))
    };
    let Some((base, session, name)) = parts() else {
        return Err(std::io::Error::other("no scratch dir of an agent"));
    };
    let held = base.join(HELD).join(session);
    std::fs::create_dir_all(&held)?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // `@` is in no agent name.
    let mut to = held.join(format!("{}@{secs}", name.to_string_lossy()));
    let mut n = 0;
    while to.try_exists()? {
        n += 1;
        to = held.join(format!("{}@{secs}-{n}", name.to_string_lossy()));
    }
    let was: Vec<String> = [Some(dir.to_path_buf()), std::fs::canonicalize(dir).ok()]
        .into_iter()
        .flatten()
        .map(|p| format!("{}\n", p.display()))
        .collect();
    // The old place is on disk before anything moves.
    let note = moved_from(&to);
    replace(&note, &was.concat())?;
    if let Err(e) = std::fs::rename(dir, &to) {
        let _ = std::fs::remove_file(&note);
        return Err(e);
    }
    // Moved: what fails here is done again before anything in it is judged.
    if let Err(e) = finish_move(&to) {
        eprintln!("agent-fleet: {}: {e}", to.display());
    }
    Ok(Some(to))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder moved aside from `/old/s/a`, with one repository and the note beside it.
    fn moved() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let held = dir.path().join("a@1");
        std::fs::create_dir_all(held.join("r/.git")).unwrap();
        let config = held.join("r/.git/config");
        std::fs::write(&config, "url = /old/s/a/up\n").unwrap();
        std::fs::write(moved_from(&held), "/old/s/a\n").unwrap();
        (dir, held, config)
    }

    /// A scratch dir `<base>/s/a` with a clone of an address at `at`.
    fn with_clone(at: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("s/a");
        let git = dir.join(at).join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let url = "[remote \"origin\"]\n\turl = https://example.com/o/r.git\n";
        std::fs::write(git.join("config"), url).unwrap();
        let at = dir.join(at);
        (t, dir, at)
    }

    fn set_mode(at: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(at, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_clone_in_a_locked_folder_sets_the_scratch_aside() {
        for mode in [0o000, 0o600] {
            let (t, dir, clone) = with_clone("box/r");
            set_mode(&dir.join("box"), mode);
            let held = set_aside(&dir, &[]).unwrap().expect("held");
            assert!(held.join("box/r/.git").is_dir(), "{mode:o} {clone:?}");
            drop(t);
        }
    }

    /// A plain look changes no rights and says what it could not look into; so does one by
    /// somebody whose folder it is not.
    #[test]
    fn a_folder_that_stays_shut_counts_as_unread() {
        use std::os::unix::fs::MetadataExt as _;
        let (t, dir, _) = with_clone("box/r");
        let other = std::fs::metadata(t.path()).unwrap().uid() + 1;
        // Entered but not listed: the look for `.git` answers there, so only the listing fails.
        let unlisted = dir.join("ear");
        std::fs::create_dir(&unlisted).unwrap();
        for owner in [None, Some(other)] {
            set_mode(&unlisted, 0o300);
            set_mode(&dir.join("box"), 0);
            let seen = find_with(&dir, owner);
            let mode = std::fs::metadata(dir.join("box")).unwrap().mode() & 0o777;
            set_mode(&dir.join("box"), 0o700);
            set_mode(&unlisted, 0o700);
            let mut unread = seen.unread;
            unread.sort();
            assert_eq!(unread, [dir.join("box"), unlisted.clone()], "{owner:?}");
            assert_eq!(mode, 0, "{owner:?}");
        }
    }

    #[test]
    fn an_empty_locked_folder_asks_for_nothing() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("s/a");
        std::fs::create_dir_all(dir.join("box")).unwrap();
        set_mode(&dir.join("box"), 0);
        assert_eq!(set_aside(&dir, &[]).unwrap(), None);
    }

    #[test]
    fn a_clone_under_build_output_or_packages_is_found() {
        for under in ["target/r", "node_modules/r", ".venv/r"] {
            let (_t, dir, clone) = with_clone(under);
            assert_eq!(find(&dir).found, [clone], "{under}");
        }
    }

    /// #2567: a worktree whose repository cannot be read could be work; one whose repository
    /// is gone is not.
    #[test]
    fn a_worktree_of_an_unreadable_repository_could_be_work() {
        let t = tempfile::tempdir().unwrap();
        let tree = t.path().join("tree");
        let gitdir = t.path().join("repo/.git/worktrees/tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(gitdir.join("commondir")).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        assert_eq!(common(&tree), Common::Unread);
        assert!(could_be_work(&tree, &[]));
        std::fs::remove_dir_all(t.path().join("repo")).unwrap();
        assert_eq!(common(&tree), Common::Gone);
        assert!(!could_be_work(&tree, &[]));
    }

    #[test]
    fn a_second_run_that_finishes_first_is_no_error() {
        let (_dir, held, config) = moved();
        finish_move_then(&held, || finish_move(&held).unwrap()).unwrap();
        let text = std::fs::read_to_string(config).unwrap();
        assert_eq!(text, format!("url = {}/up\n", held.display()));
        assert!(!moved_from(&held).exists());
    }

    #[test]
    fn a_rewrite_that_fails_names_its_file_and_keeps_the_note() {
        let (_dir, held, config) = moved();
        std::fs::remove_file(&config).unwrap();
        std::fs::create_dir(&config).unwrap();
        let err = finish_move(&held).unwrap_err().to_string();
        assert!(err.starts_with(&format!("{}: ", config.display())), "{err}");
        assert!(moved_from(&held).exists());
    }
}
