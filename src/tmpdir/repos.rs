//! #2567: the repositories in an agent's scratch dir, found before the dir is removed. One that
//! could be somebody's work is not removed with the dir: the whole dir is moved aside, under
//! `<base>/.held`, and the sweep's proof says what of it goes. Nothing here runs git: thousands
//! of repositories that killed test runs left are told apart by their config alone.

use std::path::{Path, PathBuf};

/// The folder under the scratch base that holds the dirs moved aside. No session is named so.
pub const HELD: &str = ".held";

/// The directory names a repository is not looked for in: build output and packages.
const REGENERABLE: [&str; 3] = ["target", "node_modules", ".venv"];

/// What `find` saw.
#[derive(Debug, Default)]
pub struct Repos {
    /// Each directory holding a `.git`, directory or file. None lies inside another.
    pub found: Vec<PathBuf>,
    /// The directories that could not be listed.
    pub unread: Vec<PathBuf>,
}

/// The repositories in `dir`, links not followed.
pub fn find(dir: &Path) -> Repos {
    let mut out = Repos::default();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(at) = todo.pop() {
        if at != dir && std::fs::symlink_metadata(at.join(".git")).is_ok() {
            out.found.push(at);
            continue;
        }
        let list = match std::fs::read_dir(&at) {
            Ok(list) => list,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                // Not one of ours that a sandbox locked: that one is removed as before (#2288).
                if e.kind() != std::io::ErrorKind::PermissionDenied {
                    out.unread.push(at);
                }
                continue;
            }
        };
        for entry in list.flatten() {
            let name = entry.file_name();
            if entry.file_type().is_ok_and(|t| t.is_dir())
                && !name.to_str().is_some_and(|n| REGENERABLE.contains(&n))
            {
                todo.push(entry.path());
            }
        }
    }
    out.found.sort();
    out
}

/// The git dir that holds the config and objects of the repository at `repo`: `.git`, or for a
/// linked worktree the one it belongs to. `None`: it cannot be read.
pub fn common_dir(repo: &Path) -> Option<PathBuf> {
    let dot = repo.join(".git");
    if std::fs::metadata(&dot).ok()?.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let gitdir = repo.join(text.trim().strip_prefix("gitdir:")?.trim());
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(c) => gitdir.join(c.trim()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => gitdir,
        Err(_) => return None,
    };
    std::fs::canonicalize(common).ok()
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

/// Whether the repository at `repo` could be somebody's work: it has a remote that is an address,
/// or a path outside every temp root. One whose config cannot be read could be. No remote, or
/// only temp ones, is what tests leave. A repository begun by hand with no remote counts as that
/// too.
pub fn could_be_work(repo: &Path, temp: &[PathBuf]) -> bool {
    let Some(common) = common_dir(repo) else {
        // A worktree whose repository is gone: its files are all there is to see of it, and
        // git can say nothing about them.
        return false;
    };
    let Ok(urls) = remotes(&common) else {
        return true;
    };
    let at = common.parent().unwrap_or(repo);
    urls.iter().any(|url| {
        let Some(path) = local_path(url) else {
            return true;
        };
        let path = at.join(path);
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        !temp.iter().any(|root| path.starts_with(root))
    })
}

/// `dir`, a scratch dir (`<base>/<session>/<name>`), moved under `<base>/.held` when a
/// repository in it could be somebody's work, or not all of it could be listed. `Ok(None)`:
/// nothing in it asks for that.
pub fn set_aside(dir: &Path, temp: &[PathBuf]) -> std::io::Result<Option<PathBuf>> {
    let repos = find(dir);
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
    std::fs::rename(dir, &to)?;
    Ok(Some(to))
}
