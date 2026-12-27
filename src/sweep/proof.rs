//! #2567: what says that a repository an agent leaves behind holds nothing unique. A copy of a
//! connected checkout goes only when everything of it is in that checkout or on its remote: the
//! commits (as the checkout sees them after a fetch), no uncommitted change, no stash, no hook or
//! setting of its own, and every ignored file equal byte by byte. The first proof that fails keeps
//! it and is what is said. Of env and secret files only the path and how they compare are ever
//! said: no content, hash or size. The checkout is read, and written by the fetch alone.
//!
//! Here too: the scratch dirs that `tmpdir::repos` moved aside, proved and emptied.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{Keep, PrHead, Prober, Report, ask, judge_submodules, lent, scratch_merge};
use crate::tmpdir::repos;

/// How long one folder may take. A repository not looked at by then is kept.
const FOLDER_LIMIT: Duration = Duration::from_secs(120);
const FETCH_LIMIT: Duration = Duration::from_secs(60);
/// Past either, ignored files are not compared, and the copy is kept.
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 1 << 30;
/// How many commits on no remote are asked about at GitHub.
const MAX_LOOKUPS: usize = 20;
/// How many names one line says.
const NAMED: usize = 10;

/// What stands after a kept folder's path in its record.
const RECORD: &str = "stays";

/// How a file of the copy compares with the one at the same path of the checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cmp {
    Equal,
    Differs,
    OnlyInCopy,
    Unreadable,
    NotCompared,
}

impl std::fmt::Display for Cmp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Cmp::Equal => "equal",
            Cmp::Differs => "differs",
            Cmp::OnlyInCopy => "only in the copy",
            Cmp::Unreadable => "cannot be read",
            Cmp::NotCompared => "not compared",
        })
    }
}

/// What the proof says of one repository.
#[derive(Debug, Default)]
pub(crate) struct Verdict {
    /// Its env and secret files that git does not track.
    pub(crate) env: Vec<(String, Cmp)>,
    /// The first proof that failed. `None`: nothing in it is unique.
    pub(crate) fails: Option<String>,
}

impl Verdict {
    fn failing(why: impl Into<String>) -> Self {
        Verdict {
            fails: Some(why.into()),
            ..Verdict::default()
        }
    }

    /// `env files: .env equal, …; <the failing proof>`.
    pub(crate) fn line(&self) -> String {
        let env: Vec<String> = self.env.iter().map(|(p, c)| format!("{p} {c}")).collect();
        let why = self.fails.as_deref().unwrap_or("nothing unique");
        match env.is_empty() {
            true => why.to_string(),
            false => format!("env files: {}; {why}", named(&env)),
        }
    }
}

fn named(all: &[String]) -> String {
    let more = match all.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("{}{more}", all[..all.len().min(NAMED)].join(", "))
}

/// Whether a file of this name is one for secrets. By name alone.
pub(crate) fn is_secret_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == ".env"
        || name == ".envrc"
        || name.starts_with(".env.")
        || [".env", ".pem", ".key"].iter().any(|e| name.ends_with(e))
}

/// Git's answer, or words with nothing of its output: a remote's URL can hold a token.
async fn say(dir: &Path, args: &[&str]) -> Result<String, String> {
    ask(dir, args)
        .await
        .map_err(|_| format!("git {} cannot be run in it", args[0]))
}

fn real(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// What one remote URL stands for, so two spellings of one remote compare.
fn remote_key(url: &str, at: &Path) -> String {
    if let Some(path) = repos::local_path(url) {
        return real(&at.join(path)).to_string_lossy().into_owned();
    }
    crate::fleet_config::slug_from_url(url).unwrap_or_else(|| {
        url.trim_end_matches('/')
            .trim_end_matches(".git")
            .to_string()
    })
}

fn origin(repo: &Path) -> Option<String> {
    let common = repos::common_dir(repo)?;
    let out = crate::git::untrusted(repo, &["config", "--file"])
        .arg(common.join("config"))
        .args(["--get", "remote.origin.url"])
        .output()
        .ok()?;
    let url = String::from_utf8(out.stdout).ok()?;
    let url = url.trim();
    let at = common.parent().unwrap_or(repo);
    (!url.is_empty()).then(|| remote_key(url, at))
}

/// The proof, with what it asked a checkout once.
pub(crate) struct Prover {
    checkouts: Vec<PathBuf>,
    pr_head: PrHead,
    /// Per checkout: the commits on its `origin`'s branches after a fetch, or `None` when the
    /// fetch failed.
    upstream: HashMap<PathBuf, Option<HashSet<String>>>,
}

impl Prover {
    pub(crate) fn new(checkouts: &[PathBuf], pr_head: PrHead) -> Self {
        Prover {
            checkouts: checkouts.iter().map(|c| real(c)).collect(),
            pr_head,
            upstream: HashMap::new(),
        }
    }

    /// Whether the repository at `repo` holds nothing unique. `lent` are those another one
    /// borrows objects from.
    pub(crate) async fn judge(&mut self, repo: &Path, lent: &BTreeSet<PathBuf>) -> Verdict {
        let dir = real(repo);
        if self.checkouts.iter().any(|c| c.starts_with(&dir)) {
            return Verdict::failing("it is or holds a connected checkout");
        }
        let dot = dir.join(".git");
        match std::fs::symlink_metadata(&dot) {
            Ok(m) if m.is_dir() => {}
            Ok(m) if m.is_file() => return self.judge_worktree(&dir).await,
            _ => return Verdict::failing("its .git cannot be read"),
        }
        if nothing_in_it(&dir).await {
            return Verdict::default();
        }
        let Some(url) = origin(&dir) else {
            return Verdict::failing("it has no origin to compare with");
        };
        let checkout = self
            .checkouts
            .iter()
            .find(|c| origin(c).as_deref() == Some(url.as_str()));
        let Some(checkout) = checkout.cloned() else {
            return Verdict::failing("no connected checkout on this host has its remote");
        };
        let (env, ignored) = compare_ignored(&dir, &checkout).await;
        let mut fails = self.judge_git(&dir, &checkout, lent).await.err();
        fails = fails.or_else(|| own_settings(&dir, &checkout).err());
        Verdict {
            env,
            fails: fails.or(ignored),
        }
    }

    /// A linked worktree is no copy: its commits live in its repository. What would go with its
    /// folder is what is not committed, and what git ignores.
    async fn judge_worktree(&mut self, dir: &Path) -> Verdict {
        let common = repos::common_dir(dir);
        let checkout = self
            .checkouts
            .iter()
            .find(|c| repos::common_dir(c).map(|d| real(&d)) == common);
        let Some(checkout) = checkout.cloned() else {
            return Verdict::failing("a worktree of no connected checkout");
        };
        let (env, ignored) = compare_ignored(dir, &checkout).await;
        let fails = clean(dir).await.err().or_else(|| {
            scratch_in_progress(dir).then(|| "a rebase or merge in progress".to_string())
        });
        let on_a_ref = say(dir, &["for-each-ref", "--count=1", "--contains", "HEAD"]).await;
        let fails = fails.or_else(|| match on_a_ref {
            Ok(r) if r.trim().is_empty() => Some("its HEAD is on no branch".into()),
            Ok(_) => None,
            Err(why) => Some(why),
        });
        Verdict {
            env,
            fails: fails.or(ignored),
        }
    }

    async fn judge_git(
        &mut self,
        dir: &Path,
        checkout: &Path,
        lent: &BTreeSet<PathBuf>,
    ) -> Result<(), String> {
        if scratch_in_progress(dir) {
            return Err("a rebase, merge, cherry-pick, revert or bisect in progress".into());
        }
        judge_submodules(dir)
            .await
            .map_err(|k: Keep| k.to_string())?;
        clean(dir).await?;
        if !say(dir, &["stash", "list"]).await?.trim().is_empty() {
            return Err("has a stash".into());
        }
        let trees = say(dir, &["worktree", "list", "--porcelain"]).await?;
        if trees.lines().filter(|l| l.starts_with("worktree ")).count() > 1 {
            return Err("has linked worktrees".into());
        }
        if lent.contains(dir) {
            return Err("another clone borrows its objects".into());
        }
        self.on_the_remote(dir, checkout).await
    }

    /// Every commit of the clone, a commit only its reflog holds included, is on a branch of
    /// the checkout's `origin` or under a merged or closed PR. Merges only a reflog holds, and a
    /// detached scratch merge, are no work: the scratchpad pass says the same.
    async fn on_the_remote(&mut self, dir: &Path, checkout: &Path) -> Result<(), String> {
        let upstream = self.upstream(checkout).await;
        let Some(upstream) = upstream else {
            return Err("the checkout could not fetch from its remote".into());
        };
        let scratch = scratch_merge(dir).await.map_err(|k| k.to_string())?;
        let refs = if scratch { "--glob=refs/*" } else { "--all" };
        let held = say(dir, &["--no-replace-objects", "rev-list", refs]).await?;
        let logged = [
            "--no-replace-objects",
            "rev-list",
            "--no-merges",
            "--reflog",
            "--all",
        ];
        let logged = say(dir, &logged).await?;
        let mut missing: HashSet<&str> = held
            .lines()
            .chain(logged.lines())
            .filter(|c| !upstream.contains(*c))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let tips = ["rev-list", "--no-walk=unsorted", "--all", "--reflog"];
        let tips = say(dir, &tips).await?;
        let tips: Vec<&str> = tips.lines().filter(|t| missing.contains(t)).collect();
        for tip in tips.into_iter().take(MAX_LOOKUPS) {
            if !missing.contains(tip) {
                continue;
            }
            match (self.pr_head)(dir, tip).await {
                Ok(true) => {
                    let under = say(dir, &["rev-list", tip]).await?;
                    for c in under.lines() {
                        missing.remove(c);
                    }
                }
                Ok(false) => break,
                Err(_) => return Err("GitHub could not be asked about a commit".into()),
            }
        }
        match missing.len() {
            0 => Ok(()),
            n => Err(format!(
                "holds {n} commit{} the remote does not have",
                if n == 1 { "" } else { "s" }
            )),
        }
    }

    async fn upstream(&mut self, checkout: &Path) -> Option<HashSet<String>> {
        if let Some(known) = self.upstream.get(checkout) {
            return known.clone();
        }
        let at = checkout.to_path_buf();
        let fetched = tokio::task::spawn_blocking(move || {
            let args = ["fetch", "--quiet", "--prune", "origin"];
            let mut fetch = crate::git::untrusted(&at, &args);
            fetch.env("GIT_TERMINAL_PROMPT", "0");
            crate::kill::limited_sync(fetch, FETCH_LIMIT).is_ok_and(|o| o.status.success())
        })
        .await
        .unwrap_or(false);
        let mut all = None;
        if fetched {
            let args = ["--no-replace-objects", "rev-list", "--remotes=origin"];
            if let Ok(list) = say(checkout, &args).await {
                all = Some(list.lines().map(str::to_string).collect());
            }
        }
        self.upstream.insert(checkout.to_path_buf(), all.clone());
        all
    }
}

fn scratch_in_progress(dir: &Path) -> bool {
    let own = match std::fs::metadata(dir.join(".git")) {
        Ok(m) if m.is_dir() => Some(dir.join(".git")),
        _ => crate::scan::worktree_gitdir(&dir.to_string_lossy()),
    };
    own.is_none_or(|g| super::scratchpad::in_progress(&g))
}

/// A clone with no commit, no stash and no file: nothing to lose.
async fn nothing_in_it(dir: &Path) -> bool {
    let empty =
        std::fs::read_dir(dir).is_ok_and(|list| list.flatten().all(|e| e.file_name() == ".git"));
    empty
        && say(dir, &["rev-list", "--all", "--reflog", "--max-count=1"])
            .await
            .is_ok_and(|out| out.is_empty())
}

/// Nothing uncommitted: what `status` shows, and the files git was told not to look at.
async fn clean(dir: &Path) -> Result<(), String> {
    let status = ["status", "--porcelain", "--untracked-files=normal"];
    if !say(dir, &status).await?.trim().is_empty() {
        return Err("has uncommitted or untracked files".into());
    }
    let marked = say(dir, &["ls-files", "-v", "-z"]).await?;
    for entry in marked.split('\0') {
        let Some((tag, path)) = entry.split_once(' ') else {
            continue;
        };
        if tag != "S" && !tag.starts_with(|c: char| c.is_ascii_lowercase()) {
            continue;
        }
        // One left out by a sparse checkout is not there to differ.
        if std::fs::symlink_metadata(dir.join(path)).is_err() {
            continue;
        }
        let index = say(dir, &["ls-files", "-s", "--", path]).await?;
        let file = say(dir, &["hash-object", "--no-filters", "--", path]).await?;
        if index.split_whitespace().nth(1) != Some(file.trim()) {
            return Err(format!(
                "{path}, which git is told not to look at, is changed"
            ));
        }
    }
    Ok(())
}

/// The hooks and settings of the clone at `dir` that the checkout does not have. A value is never
/// said: it may hold a token.
fn own_settings(dir: &Path, checkout: &Path) -> Result<(), String> {
    let git = dir.join(".git");
    let theirs = repos::common_dir(checkout).ok_or("the checkout cannot be read")?;
    let hooks = match std::fs::read_dir(git.join("hooks")) {
        Ok(list) => list.collect::<Result<Vec<_>, _>>(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    };
    for hook in hooks.map_err(|_| "its hooks cannot be read")? {
        let name = hook.file_name().to_string_lossy().into_owned();
        let same = theirs.join("hooks").join(&name);
        if !name.ends_with(".sample")
            && compare(&hook.path(), &same, &mut Budget::new()) != Cmp::Equal
        {
            return Err(format!("has a hook of its own: {name}"));
        }
    }
    let settings = |config: PathBuf| -> Result<Vec<(String, String)>, String> {
        let out = crate::git::untrusted(dir, &["config", "--file"])
            .arg(config)
            .args(["--list", "-z"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .ok_or("its config cannot be read")?;
        Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|e| !e.is_empty())
            .map(|e| {
                let (k, v) = e.split_once('\n').unwrap_or((e, ""));
                (k.to_string(), v.to_string())
            })
            .collect())
    };
    let known = settings(theirs.join("config"))?;
    // What a clone, a branch and an agent's own name write.
    const PLAIN: [&str; 9] = [
        "core.repositoryformatversion",
        "core.filemode",
        "core.bare",
        "core.logallrefupdates",
        "core.ignorecase",
        "core.precomposeunicode",
        "core.symlinks",
        "remote.origin.url",
        "remote.origin.fetch",
    ];
    for own in settings(git.join("config"))? {
        let key = &own.0;
        if PLAIN.contains(&key.as_str())
            || ["branch.", "submodule.", "user."]
                .iter()
                .any(|p| key.starts_with(p))
            || known.contains(&own)
        {
            continue;
        }
        // The middle of a key can be a URL with a token.
        let section = key.split('.').next().unwrap_or_default();
        let name = key.rsplit('.').next().unwrap_or_default();
        return Err(format!("its config sets {section}.{name} of its own"));
    }
    Ok(())
}

/// What is left of the bound on comparing.
struct Budget {
    files: usize,
    bytes: u64,
    until: Instant,
}

impl Budget {
    fn new() -> Self {
        Budget {
            files: MAX_FILES,
            bytes: MAX_BYTES,
            until: Instant::now() + FETCH_LIMIT,
        }
    }
}

/// `ours` against `theirs`, byte by byte; two links by where they point.
fn compare(ours: &Path, theirs: &Path, left: &mut Budget) -> Cmp {
    let Ok(a) = std::fs::symlink_metadata(ours) else {
        return Cmp::Unreadable;
    };
    let b = match std::fs::symlink_metadata(theirs) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Cmp::OnlyInCopy,
        Err(_) => return Cmp::Unreadable,
    };
    if a.is_symlink() || b.is_symlink() {
        return match (std::fs::read_link(ours), std::fs::read_link(theirs)) {
            (Ok(x), Ok(y)) if x == y => Cmp::Equal,
            _ => Cmp::Differs,
        };
    }
    if !a.is_file() {
        return Cmp::Unreadable;
    }
    if !b.is_file() || a.len() != b.len() {
        return Cmp::Differs;
    }
    let out_of_time = Instant::now() >= left.until;
    if left.files == 0 || left.bytes < a.len() || out_of_time {
        return Cmp::NotCompared;
    }
    left.files -= 1;
    left.bytes -= a.len();
    let read = || -> std::io::Result<bool> {
        let (mut x, mut y) = (std::fs::File::open(ours)?, std::fs::File::open(theirs)?);
        let (mut p, mut q) = (vec![0; 1 << 16], vec![0; 1 << 16]);
        loop {
            let n = x.read(&mut p)?;
            if n == 0 {
                return Ok(y.read(&mut q)? == 0);
            }
            if y.read_exact(&mut q[..n]).is_err() || p[..n] != q[..n] {
                return Ok(false);
            }
        }
    };
    match read() {
        Ok(true) => Cmp::Equal,
        Ok(false) => Cmp::Differs,
        Err(_) => Cmp::Unreadable,
    }
}

/// The ignored files of `dir`, outside build output, against `checkout`: how its secret files
/// compare, and the failing proof.
async fn compare_ignored(dir: &Path, checkout: &Path) -> (Vec<(String, Cmp)>, Option<String>) {
    let args = [
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
    ];
    let list = match say(dir, &args).await {
        Ok(list) => list,
        Err(why) => return (Vec::new(), Some(why)),
    };
    let (dir, checkout) = (dir.to_path_buf(), checkout.to_path_buf());
    let compared = tokio::task::spawn_blocking(move || {
        let mut left = Budget::new();
        let (mut env, mut unique, mut nested) = (Vec::new(), Vec::new(), None);
        for rel in list.split('\0').filter(|r| !r.is_empty()) {
            if super::copies::regenerable_dir(rel).is_some() {
                continue;
            }
            if rel.ends_with('/') {
                nested.get_or_insert_with(|| format!("holds another repository: {rel}"));
                continue;
            }
            let theirs = checkout.join(rel);
            // A file of the checkout that lies in the copy is no second one.
            let inside = theirs.parent().is_some_and(|p| real(p).starts_with(&dir));
            let cmp = match inside {
                true => Cmp::OnlyInCopy,
                false => compare(&dir.join(rel), &theirs, &mut left),
            };
            if is_secret_name(rel) {
                env.push((rel.to_string(), cmp));
            }
            if cmp != Cmp::Equal {
                unique.push(format!("{rel} {cmp}"));
            }
        }
        let fails = nested
            .or_else(|| (!unique.is_empty()).then(|| format!("ignored files: {}", named(&unique))));
        (env, fails)
    });
    compared
        .await
        .unwrap_or_else(|_| (Vec::new(), Some("ignored files not compared".into())))
}

/// What a pass did with one dir moved aside.
#[derive(Debug, Default)]
pub(crate) struct Settled {
    /// Nothing of it is left.
    pub(crate) gone: bool,
    /// The repositories kept, each with what keeps it.
    pub(crate) kept: Vec<(PathBuf, String)>,
    /// How many repositories no one's work is in went with the rest.
    pub(crate) rubbish: usize,
}

impl Settled {
    /// What the agent's lead and doctor are told; `None` when nothing is kept.
    pub(crate) fn words(&self, held: &Path) -> Option<String> {
        if self.kept.is_empty() {
            return None;
        }
        let mut out = format!("kept from a closed agent's scratch, in {}:", held.display());
        for (repo, why) in self.kept.iter().take(NAMED) {
            let at = repo.strip_prefix(held).unwrap_or(repo);
            out.push_str(&format!(" {} ({why});", at.display()));
        }
        if self.kept.len() > NAMED {
            out.push_str(&format!(" and {} more;", self.kept.len() - NAMED));
        }
        out.push_str(&format!(
            " {} test repositories went with the rest. Push or copy what is needed, then delete \
             the folder; the host also asks again at its disk pass",
            self.rubbish
        ));
        Some(out)
    }
}

/// Proves each repository of `held`, a scratch dir moved aside, and removes everything but those
/// that fail, with the folders that lead to them.
pub(crate) async fn settle(
    held: &Path,
    checkouts: &[PathBuf],
    probe: Prober,
    pr_head: PrHead,
) -> Result<Settled, String> {
    let until = Instant::now() + FOLDER_LIMIT;
    let held = real(held);
    match probe(&held).await {
        Ok(p) if p.holders.is_empty() => {}
        Ok(_) => return Err("a process is in it".into()),
        Err(e) => return Err(e),
    }
    let walk = held.clone();
    let (repos, work) = tokio::task::spawn_blocking(move || {
        let repos = repos::find(&walk);
        // `<base>/.held/<session>/<name>`: what was in the scratch names remotes under `base`.
        let temp = repos::temp_roots(walk.ancestors().nth(3).unwrap_or(&walk));
        let work: Vec<PathBuf> = repos
            .found
            .iter()
            .filter(|r| repos::could_be_work(r, &temp))
            .cloned()
            .collect();
        (repos, work)
    })
    .await
    .map_err(|e| e.to_string())?;
    // Another one's worktree moved with the dir: its repository learns where it is now.
    for tree in work.iter().filter(|r| r.join(".git").is_file()) {
        let _ = super::git(tree, &["worktree", "repair"]).await;
    }
    let lent = lent(&repos.found).map_err(|k| k.to_string())?;
    let mut prover = Prover::new(checkouts, pr_head);
    let mut out = Settled {
        rubbish: repos.found.len() - work.len(),
        ..Settled::default()
    };
    for repo in &work {
        let mut verdict = match Instant::now() < until {
            true => prover.judge(repo, &lent).await,
            false => Verdict::failing("not looked at in time"),
        };
        // Asked again right before the removal.
        if verdict.fails.is_none() {
            verdict = prover.judge(repo, &lent).await;
        }
        match verdict.fails {
            None => crate::tmpdir::remove(repo).map_err(|e| e.to_string())?,
            Some(_) => out.kept.push((repo.clone(), verdict.line())),
        }
    }
    let mut keep: Vec<PathBuf> = out.kept.iter().map(|(r, _)| r.clone()).collect();
    keep.extend(repos.unread.iter().map(|p| real(p)));
    let root = held.clone();
    tokio::task::spawn_blocking(move || prune(&root, &keep))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    out.gone = !held.exists();
    Ok(out)
}

/// Removes `at` but for the folders of `keep` and what leads to them.
fn prune(at: &Path, keep: &[PathBuf]) -> std::io::Result<()> {
    if keep.iter().any(|k| k == at) {
        return Ok(());
    }
    if !keep.iter().any(|k| k.starts_with(at)) {
        return crate::tmpdir::remove(at);
    }
    for entry in std::fs::read_dir(at)? {
        let entry = entry?;
        match entry.file_type()?.is_dir() {
            true => prune(&entry.path(), keep)?,
            false => std::fs::remove_file(entry.path())?,
        }
    }
    Ok(())
}

/// The record beside a kept folder: its first line is the folder, the rest what is said of it.
fn record_of(held: &Path) -> PathBuf {
    let mut name = held.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{RECORD}"));
    held.with_file_name(name)
}

/// The dirs under `base/.held`, each with the agent whose scratch it was.
fn held_dirs(base: &Path, host: &str) -> Vec<(PathBuf, String)> {
    let dirs = |at: &Path| -> Vec<PathBuf> {
        let list = std::fs::read_dir(at).into_iter().flatten().flatten();
        let mut out: Vec<PathBuf> = list
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        out.sort();
        out
    };
    let name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for session in dirs(&base.join(repos::HELD)) {
        for held in dirs(&session) {
            // `<name>@<when>`.
            let full = name(&held);
            let short = full.rsplit_once('@').map_or(full.as_str(), |(n, _)| n);
            let agent = format!("agent:{host}/{}/{short}", name(&session));
            out.push((held, agent));
        }
    }
    out
}

/// The dirs moved aside under `base`: each new one proved and emptied, and with `again` those
/// already said too. Returns what to tell each agent's lead, once per dir.
pub(crate) async fn sweep_held(
    base: &Path,
    host: &str,
    checkouts: &[PathBuf],
    again: bool,
    probe: Prober,
    pr_head: PrHead,
    rep: &mut Report,
) -> Vec<(String, String)> {
    let mut tell = Vec::new();
    for (held, agent) in held_dirs(base, host) {
        let record = record_of(&held);
        let said = record.exists();
        if said && !again {
            continue;
        }
        let settled = match settle(&held, checkouts, probe, pr_head).await {
            Ok(s) => s,
            Err(why) => {
                rep.keep(held.display().to_string(), 0, Keep::unproven(why));
                continue;
            }
        };
        if settled.gone {
            rep.removed.push(held.display().to_string());
        }
        match settled.words(&real(&held)) {
            Some(words) => {
                let text = format!("{}\n{words}\n", held.display());
                if let Err(e) = std::fs::write(&record, text) {
                    eprintln!("agent-fleet host: {}: {e}", record.display());
                }
                if !said {
                    tell.push((agent, words));
                }
            }
            None => {
                let _ = std::fs::remove_file(&record);
            }
        }
    }
    tell
}

/// What doctor says of the folders under `base/.held`: the folder and its record's words.
pub(crate) fn held_records(base: &Path, host: &str) -> Vec<(PathBuf, String, String)> {
    held_dirs(base, host)
        .into_iter()
        .map(|(held, agent)| {
            let words = std::fs::read_to_string(record_of(&held))
                .ok()
                .and_then(|t| t.split_once('\n').map(|(_, w)| w.trim().to_string()))
                .unwrap_or_else(|| "moved aside, not looked at yet".into());
            (held, agent, words)
        })
        .collect()
}

/// What a retire says of one folder the fleet knows an agent leaves: its size, its secret files,
/// and each repository with what becomes of it.
pub(crate) async fn stays(folder: &Path, checkouts: &[PathBuf], pr_head: PrHead) -> String {
    let until = Instant::now() + FOLDER_LIMIT;
    let at = folder.to_path_buf();
    let (size, repos, work, mut loose) = match tokio::task::spawn_blocking(move || {
        let size = crate::tmpdir::sizes(&at);
        let repos = repos::find(&at);
        let temp = repos::temp_roots(&at);
        let work: Vec<PathBuf> = repos
            .found
            .iter()
            .filter(|r| repos::could_be_work(r, &temp))
            .cloned()
            .collect();
        let mut loose = Vec::new();
        secret_files(&at, &at, &repos.found, &mut loose);
        (size, repos, work, loose)
    })
    .await
    {
        Ok(found) => found,
        Err(e) => return format!("{}: not looked at: {e}", folder.display()),
    };
    // What removing it would free is known only where no two files share blocks.
    let size = match size.exact && size.own_blocks {
        true => format!("{:.1} MB", size.freed as f64 / 1e6),
        false => "size not known".to_string(),
    };
    let mut out = format!("{} ({size})", folder.display());
    if !loose.is_empty() {
        loose.sort();
        out.push_str(&format!(
            "; env or secret files outside repositories: {}",
            named(&loose)
        ));
    }
    let lent = match lent(&repos.found) {
        Ok(lent) => lent,
        Err(why) => return format!("{out}; not looked into: {why}"),
    };
    let mut prover = Prover::new(checkouts, pr_head);
    for repo in work.iter().take(NAMED) {
        let verdict = match Instant::now() < until {
            true => prover.judge(repo, &lent).await,
            false => Verdict::failing("not looked at in time"),
        };
        let at = repo.strip_prefix(folder).unwrap_or(repo);
        let fate = match verdict.fails {
            None => "goes",
            Some(_) => "stays",
        };
        out.push_str(&format!("; {} {fate}: {}", at.display(), verdict.line()));
    }
    if work.len() > NAMED {
        out.push_str(&format!("; {} more repositories", work.len() - NAMED));
    }
    let rubbish = repos.found.len() - work.len();
    if rubbish > 0 {
        out.push_str(&format!("; {rubbish} test repositories"));
    }
    out
}

/// What a retire of `agent` says it leaves outside its worktree `own`: its temp dir, the
/// scratchpads its running sessions record, and the other trees its processes ran in. `None`:
/// the fleet knows of none.
pub(crate) async fn left(
    agent: &str,
    own: Option<&str>,
    data_dir: &Path,
    temp: Option<PathBuf>,
    configs: Vec<PathBuf>,
    checkouts: &[PathBuf],
    pr_head: PrHead,
) -> Option<String> {
    let id = agent.to_string();
    let pads = tokio::task::spawn_blocking(move || {
        let procs = crate::scan::Procs::read();
        let pids = procs.0.keys().filter(|&&pid| {
            crate::scan::env_mark(pid).and_then(|m| m.agent).as_deref() == Some(id.as_str())
        });
        pids.flat_map(|&pid| crate::transcripts::scratchpads_of(&configs, pid))
            .collect::<BTreeSet<_>>()
    })
    .await
    .unwrap_or_default();
    let temp = temp.filter(|t| t.is_dir());
    let mut folders: Vec<PathBuf> = temp.iter().cloned().collect();
    folders
        .extend(pads.into_iter().filter(|p| {
            p.is_dir() && !temp.as_ref().is_some_and(|t| real(p).starts_with(real(t)))
        }));
    let trees = match super::read(data_dir) {
        Ok(mut a) => a.remove(agent).unwrap_or_default(),
        Err(_) => BTreeSet::new(),
    };
    let own = own.map(|o| real(Path::new(o)));
    let trees: Vec<String> = trees
        .into_iter()
        .filter(|t| {
            let t = Path::new(t);
            t.is_dir()
                && Some(real(t)) != own
                && !checkouts.iter().any(|c| real(c) == real(t))
                && !folders.iter().any(|f| real(t).starts_with(real(f)))
        })
        .collect();
    if folders.is_empty() && trees.is_empty() {
        return None;
    }
    let mut lines = Vec::new();
    for folder in &folders {
        lines.push(stays(folder, checkouts, pr_head).await);
    }
    lines.extend(
        trees
            .iter()
            .map(|t| format!("{t} (a tree the sweep judges)")),
    );
    Some(format!(
        "; outside its tree: {}; other folders: not known",
        lines.join(" | ")
    ))
}

/// The first files of a secret's name in `dir`, its repositories' included.
pub(crate) fn secret_names(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    secret_files(dir, dir, &[], &mut out);
    out.sort();
    out.truncate(NAMED);
    out
}

/// The files of a secret's name under `at`, outside repositories and build output.
fn secret_files(root: &Path, at: &Path, repos: &[PathBuf], out: &mut Vec<String>) {
    for entry in std::fs::read_dir(at).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let built = name
                .to_str()
                .is_some_and(|n| super::REGENERABLE.contains(&n));
            if !built && !repos.contains(&path) {
                secret_files(root, &path, repos, out);
            }
        } else if name.to_str().is_some_and(is_secret_name) {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            out.push(rel.to_string_lossy().into_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Probe;

    fn git(at: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(at)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn put(at: &Path, text: &str) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }

    fn idle() -> Prober {
        |_| Box::pin(async { Ok(Probe::default()) })
    }

    type Answer<'a> =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + 'a>>;

    fn no_pr<'a>(_: &'a Path, _: &'a str) -> Answer<'a> {
        Box::pin(async { Ok(false) })
    }

    /// Says the commit is a PR's, and changes the clone's `.env` while it is being asked.
    fn a_pr_while_env_changes<'a>(dir: &'a Path, _: &'a str) -> Answer<'a> {
        Box::pin(async move {
            put(&dir.join(".env"), "K=2");
            Ok(true)
        })
    }

    /// A remote, a connected checkout of it with an ignored `.env`, and a scratch base.
    struct Fixture {
        _root: tempfile::TempDir,
        origin: PathBuf,
        checkout: PathBuf,
        base: PathBuf,
        scratch: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let at = std::fs::canonicalize(root.path()).unwrap();
            let origin = at.join("origin");
            std::fs::create_dir(&origin).unwrap();
            git(&origin, &["init", "-q", "-b", "main"]);
            put(&origin.join(".gitignore"), ".env\nout/\ntarget/\n");
            git(&origin, &["add", ".gitignore"]);
            git(&origin, &["commit", "-q", "-m", "i"]);
            let checkout = at.join("checkout");
            git(&at, &["clone", "-q", "origin", "checkout"]);
            put(&checkout.join(".env"), "K=1");
            let base = at.join("tmp");
            let scratch = base.join("s/dv-1");
            std::fs::create_dir_all(&scratch).unwrap();
            Fixture {
                _root: root,
                origin,
                checkout,
                base,
                scratch,
            }
        }

        fn clone_of(&self, name: &str) -> PathBuf {
            let to = self.scratch.join(name);
            let from = self.origin.to_str().unwrap();
            git(&self.scratch, &["clone", "-q", from, name]);
            to
        }

        async fn judge(&self, repo: &Path) -> Verdict {
            let mut prover = Prover::new(std::slice::from_ref(&self.checkout), no_pr);
            prover.judge(repo, &BTreeSet::new()).await
        }

        async fn settle(&self, held: &Path, pr_head: PrHead) -> Settled {
            let checkouts = std::slice::from_ref(&self.checkout);
            settle(held, checkouts, idle(), pr_head).await.unwrap()
        }
    }

    #[tokio::test]
    async fn an_ignored_file_equal_to_the_checkouts_is_not_unique_and_a_differing_one_is_named() {
        let f = Fixture::new();
        let copy = f.clone_of("copy");
        put(&copy.join(".env"), "K=1");
        put(&copy.join("target/o"), "built");
        let v = f.judge(&copy).await;
        assert_eq!(v.fails, None);
        assert_eq!(v.env, [(".env".to_string(), Cmp::Equal)]);
        put(&copy.join(".env"), "K=9");
        put(&copy.join("out/notes"), "only here");
        let line = f.judge(&copy).await.line();
        assert_eq!(
            line,
            "env files: .env differs; ignored files: .env differs, out/notes only in the copy"
        );
    }

    #[tokio::test]
    async fn each_proof_keeps_the_copy_and_says_which_it_is() {
        let f = Fixture::new();
        let why = async |repo: &Path| f.judge(repo).await.fails.unwrap_or_default();
        let dirty = f.clone_of("dirty");
        put(&dirty.join("new"), "x");
        assert_eq!(why(&dirty).await, "has uncommitted or untracked files");
        let hidden = f.clone_of("hidden");
        git(
            &hidden,
            &["update-index", "--assume-unchanged", ".gitignore"],
        );
        put(&hidden.join(".gitignore"), ".env\n");
        assert!(why(&hidden).await.starts_with(".gitignore, which git"));
        let stash = f.clone_of("stash");
        put(&stash.join(".gitignore"), ".env\n");
        git(&stash, &["stash", "-q"]);
        assert_eq!(why(&stash).await, "has a stash");
        let reflog = f.clone_of("reflog");
        git(&reflog, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        assert_eq!(
            why(&reflog).await,
            "holds 1 commit the remote does not have"
        );
        git(&reflog, &["reset", "-q", "--hard", "origin/main"]);
        assert_eq!(
            why(&reflog).await,
            "holds 1 commit the remote does not have"
        );
        // Its own remote-tracking ref says nothing.
        let claims = f.clone_of("claims");
        git(&claims, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        git(&claims, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        assert_eq!(
            why(&claims).await,
            "holds 1 commit the remote does not have"
        );
        let hook = f.clone_of("hook");
        put(&hook.join(".git/hooks/pre-push"), "mine");
        assert_eq!(why(&hook).await, "has a hook of its own: pre-push");
        let set = f.clone_of("set");
        git(&set, &["config", "url.https://token@h/.insteadof", "x:"]);
        assert_eq!(why(&set).await, "its config sets url.insteadof of its own");
        let nested = f.clone_of("nested");
        git(&nested, &["init", "-q", "out/inner"]);
        assert!(why(&nested).await.contains("holds another repository"));
    }

    #[tokio::test]
    async fn a_checkout_or_a_worktree_of_it_is_never_taken_for_a_copy() {
        let f = Fixture::new();
        let why = f.judge(&f.checkout).await.fails;
        assert_eq!(why.as_deref(), Some("it is or holds a connected checkout"));
        // A worktree is judged by what is not committed alone, and only of a connected one.
        let tree = f.scratch.join("tree");
        git(
            &f.checkout,
            &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
        );
        put(&tree.join("new"), "x");
        let why = f.judge(&tree).await.fails;
        assert_eq!(why.as_deref(), Some("has uncommitted or untracked files"));
        let mut other = Prover::new(&[], no_pr);
        let why = other.judge(&tree, &BTreeSet::new()).await.fails;
        assert_eq!(why.as_deref(), Some("a worktree of no connected checkout"));
    }

    #[tokio::test]
    async fn a_fetch_that_fails_keeps_the_copy() {
        let f = Fixture::new();
        let copy = f.clone_of("copy");
        std::fs::rename(&f.origin, f.origin.with_extension("gone")).unwrap();
        let why = f.judge(&copy).await.fails;
        assert_eq!(
            why.as_deref(),
            Some("the checkout could not fetch from its remote")
        );
    }

    #[tokio::test]
    async fn an_env_file_that_changes_between_the_proof_and_the_removal_keeps_the_copy() {
        let f = Fixture::new();
        let copy = f.clone_of("copy");
        git(&copy, &["commit", "-q", "--allow-empty", "-m", "a PR's"]);
        put(&copy.join(".env"), "K=1");
        let temp = repos::temp_roots(&f.base);
        let held = repos::set_aside(&f.scratch, &temp).unwrap().unwrap();
        let got = f.settle(&held, a_pr_while_env_changes).await;
        assert!(held.join("copy").exists() && !copy.exists());
        assert!(
            got.kept[0].1.starts_with("env files: .env differs"),
            "{got:?}"
        );
    }

    /// A repository as a killed test run leaves one: no git is asked about it.
    fn rubbish(at: &Path, remote: Option<&Path>) {
        let remote = remote.map_or(String::new(), |r| {
            format!("[remote \"origin\"]\n\turl = {}\n", r.display())
        });
        put(&at.join(".git/config"), &remote);
        put(&at.join("f"), "x");
    }

    #[tokio::test]
    async fn a_thousand_test_repositories_go_and_the_one_clone_with_work_stays() {
        let f = Fixture::new();
        for n in 0..1000 {
            let inside = f.scratch.join(format!("t/{n}/origin"));
            rubbish(
                &f.scratch.join(format!("t/{n}/co")),
                (n % 2 == 0).then_some(inside.as_path()),
            );
        }
        let work = f.clone_of("review");
        git(&work, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        put(&f.scratch.join("notes"), "loose");
        let started = Instant::now();
        let held = repos::set_aside(&f.scratch, &repos::temp_roots(&f.base))
            .unwrap()
            .unwrap();
        assert!(held.starts_with(f.base.join(repos::HELD).join("s")));
        let got = f.settle(&held, no_pr).await;
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!((got.kept.len(), got.rubbish), (1, 1000));
        assert!(held.join("review/.git").is_dir());
        assert!(!held.join("t").exists() && !held.join("notes").exists());
    }

    #[tokio::test]
    async fn a_scratch_dir_with_no_work_in_it_goes_whole_and_one_with_work_is_said_once() {
        let f = Fixture::new();
        rubbish(&f.scratch.join("t"), None);
        crate::tmpdir::remove_logged(&f.scratch);
        assert!(!f.scratch.exists() && !f.base.join(repos::HELD).exists());

        std::fs::create_dir_all(&f.scratch).unwrap();
        let copy = f.clone_of("copy");
        put(&copy.join(".env"), "K=9");
        put(&f.clone_of("proven").join(".env"), "K=1");
        crate::tmpdir::remove_logged(&f.scratch);
        assert!(!f.scratch.exists());
        let checkouts = std::slice::from_ref(&f.checkout);
        let pass = async |again| {
            let mut rep = Report::default();
            sweep_held(&f.base, "h", checkouts, again, idle(), no_pr, &mut rep).await
        };
        let told = pass(false).await;
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].0, "agent:h/s/dv-1");
        assert!(
            told[0].1.contains("copy (env files: .env differs"),
            "{told:?}"
        );
        assert!(!told[0].1.contains("K=9"), "no content");
        let records = held_records(&f.base, "h");
        assert_eq!(records.len(), 1);
        let held = records[0].0.clone();
        assert!(held.join("copy").is_dir() && !held.join("proven").exists());
        assert!(pass(false).await.is_empty() && pass(true).await.is_empty());
        // It passes later: it goes, and the record with it.
        put(&held.join("copy/.env"), "K=1");
        pass(true).await;
        assert!(!held.exists() && held_records(&f.base, "h").is_empty());
    }

    #[tokio::test]
    async fn a_retire_names_what_it_leaves_env_files_first() {
        let f = Fixture::new();
        put(&f.clone_of("copy").join(".env"), "K=9");
        put(&f.scratch.join("x/prod.pem"), "p");
        let said = stays(&f.scratch, std::slice::from_ref(&f.checkout), no_pr).await;
        assert!(
            said.contains("; env or secret files outside repositories: x/prod.pem"),
            "{said}"
        );
        assert!(
            said.contains("; copy stays: env files: .env differs;"),
            "{said}"
        );
    }
}
