//! Commits that only a tree's own HEAD reflog or `refs/worktree` holds are written to a git
//! bundle in the host's data dir before a retire takes the tree (#1891). The tree's own gitdir
//! notes each bundle, and `repos_pushed` counts what a noted bundle still lists as held. A
//! commit made since is not in it and keeps the tree; so does any failure here. Nothing removes
//! a bundle: `doctor` says how many there are and their size.

use super::{ONE_RETIRE, git, git_fed, merged_heads, own_only};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The bundles' folder in the host's data dir.
pub(crate) const DIR: &str = "bundles";
/// In the tree's own gitdir, which goes with it: the bundles written for it, one path a line.
const NOTE: &str = "agent-fleet-kept";

fn note(tree: &Path) -> Option<PathBuf> {
    let args = ["rev-parse", "--path-format=absolute", "--git-path", NOTE];
    Some(PathBuf::from(git(tree, &args)?.trim_end()))
}

fn listed(tree: &Path, bundle: &Path) -> Vec<String> {
    let path = bundle.to_string_lossy();
    let heads = git(tree, &["bundle", "list-heads", &path]).unwrap_or_default();
    let shas = heads.lines().filter_map(|l| l.split(' ').next());
    shas.map(str::to_string).collect()
}

/// The commits the bundles written for `tree` list, as far as those files are still there.
pub(super) fn held(tree: &Path) -> Vec<String> {
    let text = note(tree).and_then(|n| std::fs::read_to_string(n).ok());
    let bundles = text.unwrap_or_default();
    bundles
        .lines()
        .flat_map(|b| listed(tree, Path::new(b)))
        .collect()
}

/// Writes the bundle of what only `tree`'s own reflog and `refs/worktree` hold. `None`: nothing
/// is only there.
pub(super) fn keep(tree: &Path, data_dir: &Path, agent: &str) -> Result<Option<PathBuf>, String> {
    // A shared checkout's reflog stays: only a linked worktree takes its own with it.
    if !tree.join(".git").is_file() {
        return Ok(None);
    }
    let merged = |t: &Path| merged_heads(t, ONE_RETIRE);
    let Some(own) = own_only(tree, &merged).map_err(|why| why.to_string())? else {
        return Ok(None);
    };
    let ask = |args: &[&str]| git(tree, args).ok_or_else(|| format!("git {args:?} failed"));
    let lost = git_fed(
        tree,
        &["rev-list", "--missing=allow-any", "--stdin"],
        &own.input,
    )
    .ok_or("git could not list them")?;
    let lost: std::collections::HashSet<&str> = lost.lines().collect();
    let held_by = |r: &String| r.split(' ').nth(1).map(str::to_string);
    let mut named: Vec<String> = (own.entries.iter().cloned())
        .chain(own.own_refs.iter().filter_map(held_by))
        .filter(|sha| lost.contains(sha.as_str()))
        .collect();
    named.sort();
    named.dedup();
    // An annotated tag's own message would not be in it.
    if own
        .own_refs
        .iter()
        .any(|r| r.split(' ').nth(2).is_some_and(|p| !p.is_empty()))
    {
        return Err("a refs/worktree ref is an annotated tag".into());
    }
    let mut args = vec!["merge-base", "--independent"];
    args.extend(named.iter().map(String::as_str));
    let tips: Vec<String> = ask(&args)?.lines().map(str::to_string).collect();
    if tips.is_empty() {
        return Err("git named no tip of them".into());
    }
    if ask(&["rev-parse", "--is-shallow-repository"])?.trim() != "false" {
        return Err("the checkout is shallow".into());
    }

    let dir = data_dir.join(DIR);
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(&dir).map_err(io)?;
    // Removed whole, with all in it, when this returns. Only this user reads in it.
    let tmp = tempfile::tempdir_in(&dir).map_err(io)?;
    // A bundle takes refs, not bare commits: they are made in a repository of its own that
    // borrows the checkout's objects, so nothing is written into the checkout.
    let hold = tmp.path().join("hold");
    let format = ask(&["rev-parse", "--show-object-format"])?;
    let format = format!("--object-format={}", format.trim());
    let in_hold = |args: &[&str]| {
        git(&hold, args).ok_or_else(|| format!("git {args:?} failed in {}", hold.display()))
    };
    std::fs::create_dir(&hold).map_err(io)?;
    in_hold(&["init", "--bare", "-q", &format])?;
    let objects = ask(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
    ])?;
    std::fs::write(hold.join("objects/info/alternates"), objects).map_err(io)?;
    for sha in &tips {
        in_hold(&["update-ref", &format!("refs/kept/{sha}"), sha])?;
    }
    let file = tmp.path().join("kept.bundle");
    let path = file.to_string_lossy().into_owned();
    let mut create = vec!["bundle", "create", "-q", &path, "--glob=refs/kept"];
    let default = ["origin/HEAD", "origin/main", "origin/master"]
        .iter()
        .find_map(|r| {
            git(
                tree,
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("refs/remotes/{r}^{{commit}}"),
                ],
            )
        });
    if let Some(main) = &default {
        in_hold(&["update-ref", "refs/base", main.trim()])?;
        create.extend(["--not", "refs/base"]);
    }
    in_hold(&create)?;
    in_hold(&["bundle", "verify", "-q", &path])?;
    let in_it = listed(tree, &file);
    if let Some(sha) = tips.iter().find(|t| !in_it.contains(t)) {
        return Err(format!("the bundle does not list {sha}"));
    }
    std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .map_err(io)?;
    let kept = place(&file, &dir, agent).map_err(io)?;
    let note = note(tree).ok_or("git could not name its gitdir")?;
    std::fs::File::options()
        .create(true)
        .append(true)
        .open(&note)
        .and_then(|mut f| writeln!(f, "{}", kept.display()))
        .map_err(|e| format!("{}: {e}", note.display()))?;
    Ok(Some(kept))
}

/// `<date>-<agent>.bundle`, numbered where that name is taken: an older one is never replaced.
fn place(file: &Path, dir: &Path, agent: &str) -> std::io::Result<PathBuf> {
    let name: String = (agent.rsplit('/').next().unwrap_or(agent).chars())
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let stem = format!("{}-{name}", chrono::Utc::now().format("%Y-%m-%d"));
    let mut n = 1;
    loop {
        let nth = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let to = dir.join(format!("{stem}{nth}.bundle"));
        match std::fs::hard_link(file, &to) {
            Ok(()) => return Ok(to),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}
