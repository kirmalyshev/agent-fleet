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
    /// Each directory holding a `.git`, directory or file, the root and the ones inside
    /// another included. A submodule checked out in its repository is that repository's.
    pub found: Vec<PathBuf>,
    /// The directories that could not be listed.
    pub unread: Vec<PathBuf>,
}

/// The repositories in `dir`, links not followed.
pub fn find(dir: &Path) -> Repos {
    let mut out = Repos::default();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(at) = todo.pop() {
        if std::fs::symlink_metadata(at.join(".git")).is_ok() && !a_submodule(&at, &out.found) {
            out.found.push(at.clone());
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
                && !name
                    .to_str()
                    .is_some_and(|n| n == ".git" || REGENERABLE.contains(&n))
            {
                todo.push(entry.path());
            }
        }
    }
    out.found.sort();
    out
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

/// The git dir that holds the config and objects of the repository at `repo`: `.git`, or for a
/// linked worktree the one it belongs to. `None`: it cannot be read.
pub fn common_dir(repo: &Path) -> Option<PathBuf> {
    let dot = repo.join(".git");
    if std::fs::metadata(&dot).ok()?.is_dir() {
        return Some(dot);
    }
    let gitdir = pointed_at(repo)?;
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

/// How far a remote that is a repository of a temp root is followed.
const CHAIN: usize = 5;

/// Whether the repository at `repo` could be somebody's work: it has a remote that is an address,
/// a path outside every temp root, or a repository here that could be. One whose config cannot be
/// read could be. No remote, or only temp ones, is what tests leave. A repository begun by hand
/// with no remote counts as that too.
pub fn could_be_work(repo: &Path, temp: &[PathBuf]) -> bool {
    // A worktree whose repository is gone: git can say nothing about its files.
    common_dir(repo).is_some_and(|common| a_remote_of_work(&common, temp, CHAIN))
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

/// After `from` was renamed to `to`: the absolute paths git keeps in the repositories `repos`
/// (paths under `from`) name the new place, so what was one repository before is one still.
fn relocate(from: &[PathBuf], to: &Path, repos: &[PathBuf]) {
    let rewrite = |file: &Path| {
        let Ok(text) = std::fs::read_to_string(file) else {
            return;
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
        if new != text
            && let Err(e) = std::fs::write(file, new)
        {
            eprintln!("agent-fleet: {}: {e}", file.display());
        }
    };
    for repo in repos {
        let dot = repo.join(".git");
        if dot.is_file() {
            rewrite(&dot);
            continue;
        }
        let mut git_dirs = vec![dot];
        while let Some(git) = git_dirs.pop() {
            rewrite(&git.join("config"));
            rewrite(&git.join("objects/info/alternates"));
            let below = |name: &str| std::fs::read_dir(git.join(name)).into_iter().flatten();
            for tree in below("worktrees").flatten() {
                rewrite(&tree.path().join("gitdir"));
            }
            git_dirs.extend(
                below("modules")
                    .flatten()
                    .map(|m| m.path())
                    .filter(|m| m.is_dir()),
            );
        }
    }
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
    let was = [Some(dir.to_path_buf()), std::fs::canonicalize(dir).ok()];
    let was: Vec<PathBuf> = was.into_iter().flatten().collect();
    std::fs::rename(dir, &to)?;
    let moved: Vec<PathBuf> = repos
        .found
        .iter()
        .filter_map(|r| r.strip_prefix(dir).ok())
        .map(|r| to.join(r))
        .collect();
    relocate(&was, &to, &moved);
    Ok(Some(to))
}
