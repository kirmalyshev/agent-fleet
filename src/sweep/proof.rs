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

use super::asked::{self, Asks};
use super::{Keep, PrHead, Prober, Report, ask, borrowed, judge_submodules, lent, scratch_merge};
use crate::forge::Headed;
use crate::tmpdir::repos;

/// How long one folder may take. A repository not looked at by then is kept.
const FOLDER_LIMIT: Duration = Duration::from_secs(120);
/// How long a retire's report may take, all folders together.
const RETIRE_LIMIT: Duration = Duration::from_secs(20);
const FETCH_LIMIT: Duration = Duration::from_secs(60);
/// Past either, ignored files are not compared, and the copy is kept.
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 1 << 30;
/// How many commits on no remote one proof of a clone asks GitHub about.
const MAX_LOOKUPS: usize = 20;
const NO_ANSWER: &str = "GitHub could not be asked about a commit";
const NOT_ASKED: &str =
    "GitHub was not asked about a commit: this host's questions of the hour are used up";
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

/// `lent` among the clones of `repos`: a linked worktree borrows through its repository.
pub(super) fn lent_among(repos: &[PathBuf]) -> Result<BTreeSet<PathBuf>, Keep> {
    let clones: Vec<PathBuf> = repos
        .iter()
        .filter(|r| r.join(".git").is_dir())
        .cloned()
        .collect();
    lent(&clones)
}

fn origin_url(common: &Path) -> Option<String> {
    let out = crate::git::untrusted(common, &["config", "--file"])
        .arg(common.join("config"))
        .args(["--get", "remote.origin.url"])
        .output()
        .ok()?;
    let url = String::from_utf8(out.stdout).ok()?;
    let url = url.trim();
    (!url.is_empty()).then(|| url.to_string())
}

/// The checkout among `checkouts` the repository with `common` is a copy of: it has the same
/// remote, or it was cloned from that checkout, a worktree of it, or a copy of one.
fn checkout_of(common: &Path, checkouts: &[PathBuf], follow: usize) -> Option<PathBuf> {
    let url = origin_url(common)?;
    let path = repos::local_remote(common, &url);
    if let Some(from) = path.as_deref().and_then(repos::repository_at) {
        let from = real(&from);
        let same = |c: &&PathBuf| repos::common_dir(c).is_some_and(|d| real(&d) == from);
        if let Some(checkout) = checkouts.iter().find(same) {
            return Some(checkout.clone());
        }
        if follow > 0
            && let Some(checkout) = checkout_of(&from, checkouts, follow - 1)
        {
            return Some(checkout);
        }
    }
    let key = |url: &str, path: Option<PathBuf>| match path {
        Some(p) => p.to_string_lossy().into_owned(),
        None => crate::fleet_config::slug_from_url(url).unwrap_or_else(|| {
            url.trim_end_matches('/')
                .trim_end_matches(".git")
                .to_string()
        }),
    };
    let wanted = key(&url, path);
    checkouts.iter().find_map(|c| {
        let theirs = repos::common_dir(c)?;
        let url = origin_url(&theirs)?;
        let path = repos::local_remote(&theirs, &url);
        (key(&url, path) == wanted).then(|| c.clone())
    })
}

/// Whether the repository at `repo`, under `root`, is one a test left though its remote looks
/// real: it lies in a folder a test names (`.tmp…`, `af-sweep-…`) or its remote is on this
/// machine's loopback, and no connected checkout has that remote.
pub(super) fn a_tests(repo: &Path, root: &Path, checkouts: &[PathBuf]) -> bool {
    let Some(common) = repos::common_dir(repo) else {
        return false;
    };
    let loopback = origin_url(&common).is_some_and(|url| {
        ["://127.0.0.1", "://localhost", "://[::1]"]
            .iter()
            .any(|h| url.contains(h))
    });
    (loopback || super::leftover::a_tests_name(repo, root))
        && checkout_of(&common, checkouts, 5).is_none()
}

/// Of `found` under `root`, the repositories that could be somebody's work.
fn of_work(
    found: &[PathBuf],
    root: &Path,
    temp: &[PathBuf],
    checkouts: &[PathBuf],
) -> Vec<PathBuf> {
    found
        .iter()
        .filter(|r| repos::could_be_work(r, temp) && !a_tests(r, root, checkouts))
        .cloned()
        .collect()
}

/// The proof, with what it asked a checkout once.
pub(crate) struct Prover {
    checkouts: Vec<PathBuf>,
    asks: Asks,
    /// Per checkout: the commits on its `origin`'s branches after a fetch, or `None` when the
    /// fetch failed.
    upstream: HashMap<PathBuf, Option<HashSet<String>>>,
}

impl Prover {
    pub(crate) fn new(checkouts: &[PathBuf], pr_head: PrHead) -> Self {
        Self::asking(checkouts, Asks::new(pr_head))
    }

    fn asking(checkouts: &[PathBuf], asks: Asks) -> Self {
        Prover {
            checkouts: checkouts.iter().map(|c| real(c)).collect(),
            asks,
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
        if no_file_in_it(&dir, lent).await {
            return Verdict::default();
        }
        let Some(common) = repos::common_dir(&dir) else {
            return Verdict::failing("its .git cannot be read");
        };
        if origin_url(&common).is_none() {
            return Verdict::failing("it has no origin to compare with");
        }
        let Some(checkout) = checkout_of(&common, &self.checkouts, 5) else {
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
        // Two that cannot be read are not one repository.
        let Some(common) = repos::common_dir(dir) else {
            return Verdict::failing("its repository cannot be read");
        };
        let checkout = self
            .checkouts
            .iter()
            .find(|c| repos::common_dir(c).is_some_and(|d| real(&d) == common));
        let Some(checkout) = checkout.cloned() else {
            return Verdict::failing("a worktree of no connected checkout");
        };
        let (env, ignored) = compare_ignored(dir, &checkout).await;
        let fails = clean(dir, false).await.err().or_else(|| {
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
        // Both, the clone's own files first: they are what a person would decide about (#2882).
        let submodules = judge_submodules(dir, Some(checkout)).await.err();
        let own = clean(dir, submodules.is_some()).await.err();
        let both = own.into_iter().chain(submodules.map(|k| k.to_string()));
        let both: Vec<String> = both.collect();
        if !both.is_empty() {
            return Err(both.join("; "));
        }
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
    /// the checkout's `origin`, under a branch or tag of the checkout, or under a merged or
    /// closed PR. What only another ref of the checkout (the stash, a remote-tracking one), a
    /// reflog or a detached HEAD holds is not: the next git command may drop it (#2567). Merges
    /// only a reflog holds, and a detached scratch merge, are no work: the scratchpad pass says
    /// the same.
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
        // Read anew each time: a branch there can go between the proof and the removal.
        let kept = ["--no-replace-objects", "rev-list", "--branches", "--tags"];
        for c in say(checkout, &kept).await?.lines() {
            missing.remove(c);
        }
        if missing.is_empty() {
            return Ok(());
        }
        let tips = [
            "--no-replace-objects",
            "rev-list",
            "--no-walk=unsorted",
            "--all",
            "--reflog",
        ];
        let tips = say(dir, &tips).await?;
        let tips: Vec<&str> = tips.lines().filter(|t| missing.contains(t)).collect();
        self.under_a_pr(dir, checkout, &tips, &mut missing).await?;
        match missing.len() {
            0 => Ok(()),
            n => Err(format!(
                "holds {n} commit{} the remote does not have",
                if n == 1 { "" } else { "s" }
            )),
        }
    }

    /// Takes out of `missing` what is under a `tips` commit that GitHub has as the head of a merged
    /// or closed pull request. After a no the next tip is asked: its yes can cover the earlier one.
    /// An error, GitHub's hourly limit too, ends the asking, and so does this host's own ceiling. A
    /// remembered yes costs no question, but counts only after a live yes about one of them in this
    /// very proof: a merged head cannot stop being one, so a no there means that another repository
    /// is behind the address now, and all of them are forgotten (#2567).
    async fn under_a_pr(
        &self,
        dir: &Path,
        checkout: &Path,
        tips: &[&str],
        missing: &mut HashSet<&str>,
    ) -> Result<(), String> {
        let asks = &self.asks;
        let repo = (asks.address)(checkout);
        let mut known = HashSet::new();
        if let (Some(repo), Some(file)) = (&repo, &asks.file) {
            known = asked::known(file, repo);
        }
        let mut left = MAX_LOOKUPS;
        let (mut new, mut forget) = (Vec::new(), false);
        let mut stop = None;
        if let Some(repo) = &repo
            && let Some(first) = tips.iter().find(|t| known.contains(**t))
        {
            left -= 1;
            match (asks.may)(1) {
                true => match (asks.headed)(repo, first).await {
                    Ok(Headed::Merged) => {}
                    Ok(_) => {
                        known.clear();
                        forget = true;
                    }
                    Err(_) => stop = Some(NO_ANSWER),
                },
                false => stop = Some(NOT_ASKED),
            }
        }
        // The question in the clone's own folder ends at its first no: there it also asks for the
        // pull requests of the clone's branch.
        let mut own = true;
        for &tip in tips {
            if stop.is_some() {
                break;
            }
            if !missing.contains(tip) {
                continue;
            }
            let mut yes = known.contains(tip);
            if !yes {
                if left == 0 {
                    continue;
                }
                left -= 1;
                if let Some(repo) = &repo {
                    if !(asks.may)(1) {
                        stop = Some(NOT_ASKED);
                        break;
                    }
                    match (asks.headed)(repo, tip).await {
                        Ok(Headed::Merged) => {
                            new.push(tip.to_string());
                            yes = true;
                        }
                        Ok(Headed::Closed) => yes = true,
                        Ok(Headed::No) => {}
                        Err(_) => {
                            stop = Some(NO_ANSWER);
                            break;
                        }
                    }
                }
                if !yes && own {
                    // Of the commit, and of the pull requests of the clone's branch.
                    if !(asks.may)(2) {
                        stop = Some(NOT_ASKED);
                        break;
                    }
                    match (asks.pr_head)(dir, tip).await {
                        Ok(true) => yes = true,
                        Ok(false) => own = false,
                        Err(_) => stop = Some(NO_ANSWER),
                    }
                }
            }
            if yes {
                let under = say(dir, &["--no-replace-objects", "rev-list", tip]).await?;
                for c in under.lines() {
                    missing.remove(c);
                }
            }
        }
        if let (Some(repo), Some(file)) = (&repo, &asks.file)
            && let Err(e) = asked::remember(file, repo, &new, forget)
        {
            eprintln!("agent-fleet host: {}: {e}", file.display());
        }
        stop.map_or(Ok(()), |why| Err(why.into()))
    }

    async fn upstream(&mut self, checkout: &Path) -> Option<HashSet<String>> {
        if let Some(known) = self.upstream.get(checkout) {
            return known.clone();
        }
        let at = checkout.to_path_buf();
        let tips = tokio::task::spawn_blocking(move || fetch_tips(&at))
            .await
            .unwrap_or_default();
        let mut all = None;
        match tips {
            Some(tips) if tips.is_empty() => all = Some(HashSet::new()),
            Some(tips) => {
                let mut args = vec!["--no-replace-objects", "rev-list"];
                args.extend(tips.iter().map(String::as_str));
                if let Ok(list) = say(checkout, &args).await {
                    all = Some(list.lines().map(str::to_string).collect());
                }
            }
            None => {}
        }
        self.upstream.insert(checkout.to_path_buf(), all.clone());
        all
    }
}

/// The tips of the branches `origin` has now, their objects fetched into the checkout at `at`.
/// No ref of it and no `FETCH_HEAD` is written: a remote-tracking ref of a deleted branch can be
/// the last thing that holds its commits.
fn fetch_tips(at: &Path) -> Option<Vec<String>> {
    let run = |args: &[&str]| {
        let mut all = vec!["-c", "gc.auto=0", "-c", "maintenance.auto=false"];
        all.extend(args);
        let mut git = crate::git::untrusted(at, &all);
        git.env("GIT_TERMINAL_PROMPT", "0");
        crate::kill::limited_sync(git, FETCH_LIMIT)
            .ok()
            .filter(|o| o.status.success())
    };
    let heads = run(&["ls-remote", "--heads", "origin"])?;
    let heads = String::from_utf8(heads.stdout).ok()?;
    let (tips, names): (Vec<&str>, Vec<&str>) =
        heads.lines().filter_map(|l| l.split_once('\t')).unzip();
    if !names.is_empty() {
        let mut args = vec![
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--refmap=",
            "origin",
        ];
        args.extend(names);
        run(&args)?;
    }
    Some(tips.into_iter().map(str::to_string).collect())
}

fn scratch_in_progress(dir: &Path) -> bool {
    let own = match std::fs::metadata(dir.join(".git")) {
        Ok(m) if m.is_dir() => Some(dir.join(".git")),
        _ => crate::scan::worktree_gitdir(&dir.to_string_lossy()),
    };
    own.is_none_or(|g| super::scratchpad::in_progress(&g))
}

/// A clone with no file in it, in its index or in any commit it holds (refs, stash and reflogs),
/// whatever its remote is: nothing to lose (#2797). The message of an empty commit is no work.
/// What cannot be read is no proof, and the other proofs are asked then.
async fn no_file_in_it(dir: &Path, lent: &BTreeSet<PathBuf>) -> bool {
    let git = dir.join(".git");
    let only = |at: &Path, is: fn(&str) -> bool| match std::fs::read_dir(at) {
        Ok(mut list) => list.all(|e| e.is_ok_and(|e| e.file_name().to_str().is_some_and(is))),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if !only(dir, |n| n == ".git")
        || !only(&git.join("hooks"), |n| n.ends_with(".sample"))
        // What a submodule left there has commits of its own.
        || !only(&git.join("modules"), |_| false)
        || !only(&git.join("worktrees"), |_| false)
        || lent.contains(dir)
        || scratch_in_progress(dir)
    {
        return false;
    }
    let trees = [
        "--no-replace-objects",
        "rev-list",
        "--all",
        "--reflog",
        "--format=tformat:%T",
    ];
    // A ref can name a file or a folder itself, which no commit shows.
    let kinds = ["for-each-ref", "--format=%(objecttype) %(*objecttype)"];
    let (Ok(empty), Ok(trees), Ok(kinds)) = (
        say(dir, &["hash-object", "-t", "tree", "/dev/null"]).await,
        say(dir, &trees).await,
        say(dir, &kinds).await,
    ) else {
        return false;
    };
    trees
        .lines()
        .filter(|l| !l.starts_with("commit "))
        .all(|tree| tree == empty.trim())
        && kinds
            .lines()
            .all(|k| matches!(k.trim(), "commit" | "tag commit"))
        && clean(dir, false).await.is_ok()
}

/// Nothing uncommitted: what `status` shows, and the files git was told not to look at.
/// `judged`: a submodule's own reason is said beside this one.
async fn clean(dir: &Path, judged: bool) -> Result<(), String> {
    let status = ["status", "--porcelain", "--untracked-files=normal"];
    if !say(dir, &status).await?.trim().is_empty() {
        const CHANGED: &str = "has uncommitted or untracked files";
        let of = match judged {
            true => super::Submodules::Judged,
            false => super::Submodules::Moved,
        };
        let files = super::named_changes(dir, of)
            .await
            .map_err(|k| k.to_string())?;
        return Err(match files {
            Some(files) => format!("{CHANGED}: {files}"),
            None if judged => return Ok(()),
            None => format!("{CHANGED} in a submodule"),
        });
    }
    super::nothing_hidden(dir).await.map_err(|k| k.to_string())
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
pub(super) async fn compare_ignored(
    dir: &Path,
    checkout: &Path,
) -> (Vec<(String, Cmp)>, Option<String>) {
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
    asks: Asks,
) -> Result<Settled, String> {
    let until = Instant::now() + FOLDER_LIMIT;
    let held = real(held);
    match probe(&held).await {
        Ok(p) if p.holders.is_empty() => {}
        Ok(_) => return Err(BUSY.into()),
        Err(e) => return Err(e),
    }
    repos::finish_move(&held).map_err(|e| format!("its git paths could not be rewritten: {e}"))?;
    let walk = held.clone();
    let connected = checkouts.to_vec();
    let (repos, work) = tokio::task::spawn_blocking(move || {
        let repos = repos::find(&walk);
        // `<base>/.held/<session>/<name>`: what was in the scratch names remotes under `base`.
        let temp = repos::temp_roots(walk.ancestors().nth(3).unwrap_or(&walk));
        let work = of_work(&repos.found, &walk, &temp, &connected);
        (repos, work)
    })
    .await
    .map_err(|e| e.to_string())?;
    // Another one's worktree moved with the dir: its repository learns where it is now.
    for tree in work.iter().filter(|r| r.join(".git").is_file()) {
        let _ = super::git(tree, &["worktree", "repair"]).await;
    }
    let lent = lent_among(&work).map_err(|k| k.to_string())?;
    let mut prover = Prover::asking(checkouts, asks);
    let mut out = Settled {
        rubbish: repos.found.len() - work.len(),
        ..Settled::default()
    };
    let mut keep: Vec<PathBuf> = repos.unread.iter().map(|p| real(p)).collect();
    let mut passing = Vec::new();
    for repo in &work {
        let verdict = match Instant::now() < until {
            true => prover.judge(repo, &lent).await,
            false => Verdict::failing("not looked at in time"),
        };
        match verdict.fails {
            None => passing.push(repo.clone()),
            Some(_) => {
                keep.extend(needed_by(repo, &held));
                out.kept.push((repo.clone(), verdict.line()));
            }
        }
    }
    // The innermost first, so one that holds a kept one is seen to.
    passing.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for repo in passing {
        if keep.iter().any(|k| k.starts_with(&repo)) {
            continue;
        }
        // Asked again right before the removal.
        let verdict = prover.judge(&repo, &lent).await;
        match verdict.fails {
            None => crate::tmpdir::remove(&repo).map_err(|e| e.to_string())?,
            Some(_) => {
                keep.extend(needed_by(&repo, &held));
                out.kept.push((repo, verdict.line()));
            }
        }
    }
    let root = held.clone();
    tokio::task::spawn_blocking(move || prune(&root, &keep))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    out.gone = !held.exists();
    Ok(out)
}

/// The folders in `held` that the kept repository at `repo` cannot do without: itself, its git
/// dir, the stores it borrows objects from, and a remote that is a repository here.
fn needed_by(repo: &Path, held: &Path) -> Vec<PathBuf> {
    let mut out = vec![repo.to_path_buf()];
    let mut todo = vec![repo.to_path_buf()];
    while let Some(at) = todo.pop() {
        let Some(common) = repos::repository_at(&at) else {
            continue;
        };
        let remotes = repos::remotes(&common).unwrap_or_default();
        let from = remotes
            .iter()
            .filter_map(|url| repos::local_remote(&common, url));
        let stores = borrowed(&at).unwrap_or_default();
        // `<repository>/.git/objects`, or `<bare>/objects`.
        let stores = stores.iter().filter_map(|s| {
            let git = s.parent()?;
            match git.file_name() {
                Some(n) if n == ".git" => git.parent(),
                _ => Some(git),
            }
        });
        let next: Vec<PathBuf> = from
            .chain(stores.map(Path::to_path_buf))
            // The whole clone a worktree belongs to, or a bare repository.
            .chain([match common.file_name() {
                Some(n) if n == ".git" => common.parent().unwrap_or(&common).to_path_buf(),
                _ => common.clone(),
            }])
            .map(|p| real(&p))
            .filter(|p| p.starts_with(held) && !out.contains(p))
            .collect();
        out.extend(next.iter().cloned());
        todo.extend(next);
    }
    out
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

/// A process still in the folder: it is asked again, and nothing is said yet.
const BUSY: &str = "a process is in it";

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
    asks: Asks,
    rep: &mut Report,
) -> Vec<(String, String)> {
    let mut tell = Vec::new();
    for (held, agent) in held_dirs(base, host) {
        let record = record_of(&held);
        // One a process was in is told once it can be looked at.
        let said =
            std::fs::read_to_string(&record).is_ok_and(|t| !t.ends_with(&format!("{BUSY}\n")));
        if said && !again {
            continue;
        }
        let words = match settle(&held, checkouts, probe, asks.clone()).await {
            Ok(settled) => {
                if settled.gone {
                    rep.removed.push(held.display().to_string());
                }
                settled.words(&real(&held))
            }
            Err(why) => {
                rep.keep(held.display().to_string(), 0, Keep::unproven(&why));
                if why == BUSY {
                    let text = format!("{}\nnot looked at yet: {BUSY}\n", held.display());
                    if !said && let Err(e) = std::fs::write(&record, text) {
                        eprintln!("agent-fleet host: {}: {e}", record.display());
                    }
                    continue;
                }
                let at = held.display();
                Some(format!(
                    "kept from a closed agent's scratch, in {at}: not looked into: {why}"
                ))
            }
        };
        match words {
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
/// and each repository with what becomes of it. What is not looked at by `until` is said so.
pub(crate) async fn stays(
    folder: &Path,
    checkouts: &[PathBuf],
    pr_head: PrHead,
    until: tokio::time::Instant,
    goes: &str,
) -> String {
    let at = folder.to_path_buf();
    let connected = checkouts.to_vec();
    let looked = tokio::task::spawn_blocking(move || {
        let size = crate::tmpdir::sizes(&at);
        let repos = repos::find(&at);
        let temp = repos::temp_roots(&at);
        let work = of_work(&repos.found, &at, &temp, &connected);
        let mut loose = Vec::new();
        secret_files(&at, &at, &repos.found, &mut loose);
        let local = without_remote(&at, &repos.found, &work, until.into_std());
        (size, repos, work, loose, local)
    });
    let (size, repos, work, mut loose, local) = match tokio::time::timeout_at(until, looked).await {
        Ok(Ok(found)) => found,
        _ => return format!("{}: not looked at in time", folder.display()),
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
    let lent = match lent_among(&work) {
        Ok(lent) => lent,
        Err(why) => return format!("{out}; not looked into: {why}"),
    };
    let mut prover = Prover::new(checkouts, pr_head);
    for repo in work.iter().take(NAMED) {
        let verdict = tokio::time::timeout_at(until, prover.judge(repo, &lent))
            .await
            .unwrap_or_else(|_| Verdict::failing("not looked at in time"));
        let at = repo.strip_prefix(folder).unwrap_or(repo);
        let at = match at.as_os_str().is_empty() {
            true => ".".into(),
            false => at.display().to_string(),
        };
        let fate = match verdict.fails {
            None => goes,
            Some(_) => "stays",
        };
        out.push_str(&format!("; {at} {fate}: {}", verdict.line()));
    }
    if work.len() > NAMED {
        out.push_str(&format!("; {} more repositories", work.len() - NAMED));
    }
    let rubbish = repos.found.len() - work.len();
    if rubbish > 0 {
        out.push_str(&format!("; {rubbish} test repositories"));
    }
    match local {
        Some(local) if local.is_empty() => {}
        Some(local) => out.push_str(&format!(
            "; {} with no remote and over {BEGUN} commits, taken for tests': {}",
            local.len(),
            named(&local)
        )),
        None => out.push_str("; repositories with no remote: not counted"),
    }
    out
}

/// A repository with more commits than this and no remote is counted: a test makes fewer.
const BEGUN: usize = 10;

/// The repositories of `found` taken for tests' that have no remote and more than `BEGUN`
/// commits: one an agent began by hand would look so. `None`: not all were looked at by `until`.
fn without_remote(
    root: &Path,
    found: &[PathBuf],
    work: &[PathBuf],
    until: Instant,
) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for repo in found.iter().filter(|r| !work.contains(r)) {
        if Instant::now() >= until {
            return None;
        }
        let dot = repo.join(".git");
        // Read before git is asked: thousands of tests' repositories have a short log.
        let long = std::fs::read_to_string(dot.join("logs/HEAD"))
            .is_ok_and(|log| log.lines().count() > BEGUN);
        if !long || !repos::remotes(&dot).is_ok_and(|r| r.is_empty()) {
            continue;
        }
        let count = ["rev-list", "--all", "--count"];
        let out_of = crate::git::untrusted(repo, &count).output().ok()?;
        let commits: usize = String::from_utf8_lossy(&out_of.stdout)
            .trim()
            .parse()
            .unwrap_or(0);
        if commits > BEGUN {
            let rel = repo.strip_prefix(root).unwrap_or(repo);
            out.push(rel.to_string_lossy().into_owned());
        }
    }
    Some(out)
}

/// The scratchpads the running processes of `agent` record. Asked before its pane closes.
pub(crate) async fn pads_of(agent: &str, configs: Vec<PathBuf>) -> BTreeSet<PathBuf> {
    let id = agent.to_string();
    tokio::task::spawn_blocking(move || {
        let procs = crate::scan::Procs::read();
        let pids = procs.0.keys().filter(|&&pid| {
            crate::scan::env_mark(pid).and_then(|m| m.agent).as_deref() == Some(id.as_str())
        });
        pids.flat_map(|&pid| crate::transcripts::scratchpads_of(&configs, pid))
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// What a retire of `agent` says it leaves outside its worktree `own`: its temp dir `temp` or
/// what was moved aside of it, the scratchpads `pads`, and the other trees its processes ran in.
/// `None`: the fleet knows of none.
pub(crate) async fn left(
    agent: &str,
    own: Option<&str>,
    data_dir: &Path,
    temp: Option<PathBuf>,
    pads: BTreeSet<PathBuf>,
    checkouts: &[PathBuf],
    pr_head: PrHead,
) -> Option<String> {
    let until = tokio::time::Instant::now() + RETIRE_LIMIT;
    let temp = temp.and_then(|t| {
        if t.is_dir() {
            return Some(t);
        }
        let base = t.ancestors().nth(2)?;
        let host = crate::state::agent_host(agent)?;
        held_dirs(base, host)
            .into_iter()
            .rfind(|(_, a)| a == agent)
            .map(|(held, _)| held)
    });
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
        // The temp dir is emptied at the pane's close; a scratchpad elsewhere by the sweep.
        let goes = match Some(folder) == temp.as_ref() {
            // A folder with a `keep` stays whole (#3235).
            true => {
                let at = folder.clone();
                let keep = tokio::task::spawn_blocking(move || crate::scratch_files::keep_of(&at));
                match keep.await {
                    Ok(crate::scratch_files::Keeping::No) => "goes",
                    _ => "stays",
                }
            }
            false => "goes with the sweep",
        };
        lines.push(stays(folder, checkouts, pr_head, until, goes).await);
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

    /// #2567: a worktree and a checkout that both cannot be read are not one repository.
    #[tokio::test]
    async fn two_unreadable_repositories_do_not_match() {
        let t = tempfile::tempdir().unwrap();
        let (tree, checkout) = (t.path().join("tree"), t.path().join("checkout"));
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(tree.join(".git"), "not a pointer").unwrap();
        let mut prover = Prover::new(&[checkout], no_pr);
        let verdict = prover.judge(&tree, &BTreeSet::new()).await;
        assert_eq!(
            verdict.fails.as_deref(),
            Some("its repository cannot be read")
        );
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
            git(&origin, &["config", "maintenance.auto", "false"]);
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
            settle(held, checkouts, idle(), Asks::new(pr_head))
                .await
                .unwrap()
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

    /// #2567: a submodule's ignored files count as its checkout's do.
    #[tokio::test]
    async fn a_submodules_ignored_file_is_compared_with_the_checkouts_submodule() {
        let f = Fixture::new();
        let lib = f.origin.parent().unwrap().join("lib");
        std::fs::create_dir(&lib).unwrap();
        git(&lib, &["init", "-q", "-b", "main"]);
        put(&lib.join(".gitignore"), "local\n");
        git(&lib, &["add", ".gitignore"]);
        git(&lib, &["commit", "-qm", "lib"]);
        let allow = ["-c", "protocol.file.allow=always"];
        let add = [
            &allow[..],
            &["submodule", "add", "-q", lib.to_str().unwrap(), "s"],
        ]
        .concat();
        git(&f.origin, &add);
        git(&f.origin, &["commit", "-qm", "with a submodule"]);
        git(&f.checkout, &["pull", "-q", "origin", "main"]);
        let update = [&allow[..], &["submodule", "update", "-q", "--init"]].concat();
        git(&f.checkout, &update);
        let copy = f.clone_of("copy");
        git(&copy, &update);
        assert_eq!(f.judge(&copy).await.fails, None);

        put(&copy.join("s/local"), "K=1");
        // The checkout has none: only in the copy.
        let why = f.judge(&copy).await.fails.unwrap();
        assert!(why.contains("submodule s: has ignored files"), "{why}");
        assert!(why.contains("local only in the copy"), "{why}");
        put(&f.checkout.join("s/local"), "K=2");
        let why = f.judge(&copy).await.fails.unwrap();
        assert!(
            why.contains("local differs") && !why.contains("K="),
            "{why}"
        );
        put(&f.checkout.join("s/local"), "K=1");
        assert_eq!(f.judge(&copy).await.fails, None);
        // A submodule the checkout has not checked out proves nothing.
        git(&f.checkout, &["submodule", "deinit", "-q", "-f", "s"]);
        let why = f.judge(&copy).await.fails.unwrap();
        assert!(why.contains("submodule s: has ignored files"), "{why}");
    }

    /// #2960: the floor pass moves a retired agent's scratch aside and this judges it: a hidden
    /// change in the repository or in its submodule keeps it.
    #[tokio::test]
    async fn hidden_changes_keep_a_scratch_repository_and_its_submodule() {
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let f = Fixture::new();
            let lib = f.origin.parent().unwrap().join("lib");
            std::fs::create_dir(&lib).unwrap();
            git(&lib, &["init", "-q", "-b", "main"]);
            put(&lib.join("a"), "x\n");
            git(&lib, &["add", "a"]);
            git(&lib, &["commit", "-qm", "lib"]);
            let allow = ["-c", "protocol.file.allow=always"];
            let add = ["submodule", "add", "-q", lib.to_str().unwrap(), "s"];
            git(&f.origin, &[&allow[..], &add].concat());
            git(&f.origin, &["commit", "-qm", "with a submodule"]);
            git(&f.checkout, &["pull", "-q", "origin", "main"]);
            let copy = f.clone_of("copy");
            let update = [&allow[..], &["submodule", "update", "-q", "--init"]].concat();
            git(&copy, &update);
            assert_eq!(f.judge(&copy).await.fails, None);
            for (repo, file) in [(copy.clone(), ".gitignore"), (copy.join("s"), "a")] {
                let was = std::fs::read(repo.join(file)).unwrap();
                git(&repo, &["update-index", flag, file]);
                put(&repo.join(file), "hidden\n");
                let why = f.judge(&copy).await.fails.unwrap_or_default();
                assert!(
                    why.contains("which git is told not to look at"),
                    "{flag} {file}: {why}"
                );
                std::fs::write(repo.join(file), was).unwrap();
                assert_eq!(f.judge(&copy).await.fails, None, "{flag} {file}");
            }
        }
    }

    #[tokio::test]
    async fn each_proof_keeps_the_copy_and_says_which_it_is() {
        let f = Fixture::new();
        let why = async |repo: &Path| f.judge(repo).await.fails.unwrap_or_default();
        let dirty = f.clone_of("dirty");
        put(&dirty.join("new"), "x");
        assert_eq!(
            why(&dirty).await,
            "has uncommitted or untracked files: 1 untracked file: new"
        );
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

    /// A trial's stand-in repository: one empty commit, and a remote that never was there.
    fn stand_in(f: &Fixture, name: &str) -> PathBuf {
        let at = f.scratch.join(name);
        std::fs::create_dir(&at).unwrap();
        git(&at, &["init", "-q", "-b", "main"]);
        git(
            &at,
            &["remote", "add", "origin", "https://example.invalid/o/r"],
        );
        git(&at, &["commit", "-q", "--allow-empty", "-m", "start"]);
        at
    }

    /// #2797: no lead is asked about a repository with no file in any commit.
    #[tokio::test]
    async fn a_repository_of_empty_commits_alone_is_no_work_and_its_scratch_goes() {
        let f = Fixture::new();
        let repo = stand_in(&f, "trial");
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]);
        git(&repo, &["tag", "-a", "v1", "-m", "v1"]);
        git(&repo, &["reset", "-q", "--hard", "HEAD~1"]);
        assert_eq!(f.judge(&repo).await.fails, None);
        put(&f.scratch.join("target/o"), "built");
        let held = repos::set_aside(&f.scratch, &repos::temp_roots(&f.base))
            .unwrap()
            .unwrap();
        let got = f.settle(&held, no_pr).await;
        assert!(got.gone && got.kept.is_empty(), "{got:?}");
    }

    /// #2797: one file anywhere in it, or something that needs it, and the other proofs decide.
    #[tokio::test]
    async fn a_file_anywhere_in_a_repository_of_empty_commits_keeps_it() {
        type Make = fn(&Path);
        let cases: [(&str, Make); 12] = [
            ("untracked", |r| put(&r.join("new"), "x")),
            ("ignored", |r| {
                put(&r.join(".git/info/exclude"), "new\n");
                put(&r.join("new"), "x");
            }),
            ("staged", |r| {
                put(&r.join("new"), "x");
                git(r, &["add", "new"]);
                std::fs::remove_file(r.join("new")).unwrap();
            }),
            ("deleted_later", |r| {
                put(&r.join("new"), "x");
                git(r, &["add", "new"]);
                git(r, &["commit", "-q", "-m", "a file"]);
                git(r, &["rm", "-q", "new"]);
                git(r, &["commit", "-q", "-m", "gone again"]);
            }),
            ("reflog", |r| {
                put(&r.join("new"), "x");
                git(r, &["add", "new"]);
                git(r, &["commit", "-q", "-m", "a file"]);
                git(r, &["reset", "-q", "--hard", "HEAD~1"]);
            }),
            ("branch", |r| {
                git(r, &["checkout", "-q", "-b", "side"]);
                put(&r.join("new"), "x");
                git(r, &["add", "new"]);
                git(r, &["commit", "-q", "-m", "a file"]);
                git(r, &["checkout", "-q", "main"]);
            }),
            ("stash", |r| {
                put(&r.join("new"), "x");
                git(r, &["stash", "-q", "-u"]);
            }),
            ("tagged_file", |r| {
                put(&r.join("new"), "x");
                git(r, &["hash-object", "-w", "new"]);
                git(
                    r,
                    &["tag", "file", "c1b0730e0133447badcfd47fd144e254807b06e1"],
                );
                std::fs::remove_file(r.join("new")).unwrap();
            }),
            ("hook", |r| put(&r.join(".git/hooks/pre-push"), "mine")),
            ("module", |r| put(&r.join(".git/modules/s/HEAD"), "x")),
            ("worktree", |r| {
                git(r, &["worktree", "add", "-q", "--detach", "../beside"]);
            }),
            ("merge", |r| put(&r.join(".git/MERGE_HEAD"), "x")),
        ];
        for (name, make) in cases {
            // One each: a worktree of one lies beside it.
            let f = Fixture::new();
            let repo = stand_in(&f, name);
            assert_eq!(f.judge(&repo).await.fails, None, "{name}: before");
            make(&repo);
            assert_eq!(
                f.judge(&repo).await.fails.as_deref(),
                Some("no connected checkout on this host has its remote"),
                "{name}"
            );
        }
        let f = Fixture::new();
        let repo = stand_in(&f, "lent");
        let lent = BTreeSet::from([real(&repo)]);
        let mut prover = Prover::new(std::slice::from_ref(&f.checkout), no_pr);
        assert!(prover.judge(&repo, &lent).await.fails.is_some());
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
        assert_eq!(
            why.as_deref(),
            Some("has uncommitted or untracked files: 1 untracked file: new")
        );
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

    /// The gits a pass over a scratch with `n` test repositories and one clone with work starts.
    async fn gits_with(n: usize) -> usize {
        let f = Fixture::new();
        for n in 0..n {
            let inside = f.scratch.join(format!("t/{n}/origin"));
            rubbish(
                &f.scratch.join(format!("t/{n}/co")),
                (n % 2 == 0).then_some(inside.as_path()),
            );
        }
        let work = f.clone_of("review");
        git(&work, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        put(&f.scratch.join("notes"), "loose");
        let held = repos::set_aside(&f.scratch, &repos::temp_roots(&f.base))
            .unwrap()
            .unwrap();
        assert!(held.starts_with(f.base.join(repos::HELD).join("s")));
        // Other tests run beside this one: only what was started under this one's root.
        let root = f.base.parent().unwrap().to_path_buf();
        let started = || {
            let all = crate::git::STARTED.lock().unwrap();
            all.iter().filter(|d| d.starts_with(&root)).count()
        };
        let before = started();
        let got = f.settle(&held, no_pr).await;
        assert_eq!((got.kept.len(), got.rubbish), (1, n));
        assert!(held.join("review/.git").is_dir());
        assert!(!held.join("t").exists() && !held.join("notes").exists());
        started() - before
    }

    #[tokio::test]
    async fn the_gits_of_a_pass_do_not_grow_with_the_test_repositories() {
        let few = gits_with(10).await;
        assert!(few > 0);
        assert_eq!(gits_with(100).await, few);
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
            sweep_held(
                &f.base,
                "h",
                checkouts,
                again,
                idle(),
                Asks::new(no_pr),
                &mut rep,
            )
            .await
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
    async fn a_folder_that_cannot_be_looked_into_is_said_once_and_stays() {
        let f = Fixture::new();
        let copy = f.clone_of("copy");
        std::fs::create_dir_all(copy.join(".git/objects/info/alternates")).unwrap();
        crate::tmpdir::remove_logged(&f.scratch);
        let mut rep = Report::default();
        let told = sweep_held(&f.base, "h", &[], false, idle(), Asks::new(no_pr), &mut rep).await;
        assert!(
            told.len() == 1 && told[0].1.contains("not looked into"),
            "{told:?}"
        );
        let again = sweep_held(&f.base, "h", &[], true, idle(), Asks::new(no_pr), &mut rep).await;
        assert!(again.is_empty());
        assert!(held_records(&f.base, "h")[0].0.join("copy").is_dir());
    }

    #[tokio::test]
    async fn a_worktree_and_a_borrower_of_a_clone_in_the_same_scratch_are_work_after_the_move() {
        let f = Fixture::new();
        let main = f.clone_of("main");
        git(&main, &["worktree", "add", "-q", "--detach", "../tree"]);
        put(&f.scratch.join("tree/new"), "uncommitted");
        let from = main.to_str().unwrap();
        git(&f.scratch, &["clone", "-q", "--shared", from, "shared"]);
        put(&f.scratch.join("shared/new"), "uncommitted");
        crate::tmpdir::remove_logged(&f.scratch);
        let held = held_dirs(&f.base, "h")[0].0.clone();
        f.settle(&held, no_pr).await;
        assert!(held.join("tree/new").is_file() && held.join("shared/new").is_file());
        // git still reads both: the worktree's repository and the borrowed objects are there.
        git(&held.join("tree"), &["status"]);
        git(&held.join("shared"), &["log", "--oneline"]);
    }

    #[tokio::test]
    async fn a_clone_of_a_clone_in_the_scratch_keeps_its_commits_at_every_pass() {
        let f = Fixture::new();
        let review = f.clone_of("review");
        let from = review.to_str().unwrap();
        git(&f.scratch, &["clone", "-q", from, "try"]);
        let tried = f.scratch.join("try");
        git(&tried, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        crate::tmpdir::remove_logged(&f.scratch);
        let held = held_dirs(&f.base, "h")[0].0.clone();
        for _ in 0..2 {
            let got = f.settle(&held, no_pr).await;
            assert_eq!(got.kept.len(), 1, "{got:?}");
            assert!(held.join("try/.git").is_dir() && held.join("review/.git").is_dir());
        }
    }

    #[tokio::test]
    async fn a_clone_inside_a_test_repository_and_one_at_the_root_are_found() {
        let f = Fixture::new();
        rubbish(&f.scratch.join("test"), None);
        let from = f.origin.to_str().unwrap();
        git(&f.scratch, &["clone", "-q", from, "test/real"]);
        let real = f.scratch.join("test/real");
        git(&real, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        crate::tmpdir::remove_logged(&f.scratch);
        let held = held_dirs(&f.base, "h")[0].0.clone();
        let got = f.settle(&held, no_pr).await;
        assert!(held.join("test/real/.git").is_dir(), "{got:?}");
        assert!(!held.join("test/f").exists());

        std::fs::create_dir_all(&f.scratch).unwrap();
        git(&f.scratch, &["clone", "-q", from, "."]);
        git(&f.scratch, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        crate::tmpdir::remove_logged(&f.scratch);
        let held = held_dirs(&f.base, "h");
        assert_eq!(held.len(), 2);
        let root = held.iter().find(|(h, _)| h.join(".git").is_dir()).unwrap();
        assert_eq!(f.settle(&root.0, no_pr).await.kept.len(), 1);
    }

    #[tokio::test]
    async fn a_copy_cloned_from_the_checkout_is_its_copy_and_no_ref_of_the_checkout_moves() {
        let f = Fixture::new();
        git(&f.origin, &["branch", "gone"]);
        git(&f.checkout, &["fetch", "-q", "origin"]);
        git(&f.origin, &["branch", "-D", "gone"]);
        let from = f.checkout.to_str().unwrap();
        git(&f.scratch, &["clone", "-q", from, "local"]);
        assert_eq!(f.judge(&f.scratch.join("local")).await.fails, None);
        git(
            &f.checkout,
            &["rev-parse", "--verify", "refs/remotes/origin/gone"],
        );
    }

    /// #2567, the fifth case: another agent's branch, which came along with a clone of the
    /// checkout, is not the clone's own work while the checkout has it.
    #[tokio::test]
    async fn a_commit_that_a_branch_or_tag_of_the_checkout_holds_is_not_unique() {
        let f = Fixture::new();
        let (co, from) = (&f.checkout, f.checkout.to_str().unwrap());
        git(co, &["checkout", "-q", "-b", "theirs"]);
        git(co, &["commit", "-q", "--allow-empty", "-m", "theirs"]);
        git(co, &["checkout", "-q", "main"]);
        let copy = f.scratch.join("copy");
        git(&f.scratch, &["clone", "-q", from, "copy"]);
        assert_eq!(f.judge(&copy).await.fails, None);

        // One of its own beside it still keeps it, and is the one that is counted.
        git(&copy, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        let one = Some("holds 1 commit the remote does not have");
        assert_eq!(f.judge(&copy).await.fails.as_deref(), one);
        // Pushed to the checkout, it is there.
        git(&copy, &["push", "-q", "origin", "HEAD:refs/heads/mine"]);
        assert_eq!(f.judge(&copy).await.fails, None);
        git(co, &["tag", "kept", "mine"]);
        git(co, &["branch", "-q", "-D", "mine"]);
        assert_eq!(f.judge(&copy).await.fails, None, "a tag");
        git(co, &["tag", "-d", "kept"]);
        assert_eq!(f.judge(&copy).await.fails.as_deref(), one);
    }

    /// #2567: what git drops in time is no proof: a detached HEAD, a reflog entry, the object, and
    /// every ref that is no branch or tag.
    #[tokio::test]
    async fn a_commit_that_no_branch_or_tag_of_the_checkout_holds_keeps_the_clone() {
        let f = Fixture::new();
        let (co, from) = (&f.checkout, f.checkout.to_str().unwrap());
        git(co, &["checkout", "-q", "-b", "theirs"]);
        git(co, &["commit", "-q", "--allow-empty", "-m", "theirs"]);
        let copy = f.scratch.join("copy");
        git(&f.scratch, &["clone", "-q", from, "copy"]);
        let one = Some("holds 1 commit the remote does not have");
        git(co, &["checkout", "-q", "--detach"]);
        git(co, &["branch", "-q", "-D", "theirs"]);
        assert_eq!(f.judge(&copy).await.fails.as_deref(), one, "a HEAD");
        git(co, &["checkout", "-q", "main"]);
        assert_eq!(f.judge(&copy).await.fails.as_deref(), one, "a reflog");
        git(co, &["reflog", "expire", "--expire=now", "--all"]);
        assert_eq!(f.judge(&copy).await.fails.as_deref(), one, "the object");
        for name in [
            "refs/stash",
            "refs/remotes/origin/gone",
            "refs/bisect/bad",
            "refs/original/refs/heads/theirs",
        ] {
            git(co, &["fetch", "-q", copy.to_str().unwrap(), "theirs"]);
            git(co, &["update-ref", name, "FETCH_HEAD"]);
            assert_eq!(f.judge(&copy).await.fails.as_deref(), one, "{name}");
            git(co, &["update-ref", "-d", name]);
        }
    }

    /// The made-up GitHub of a checkout: a folder, named by the checkout's config alone. A file
    /// in it named as a commit is the answer about it, and `asked` has the questions.
    fn made_up(checkout: &Path) -> Option<String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(checkout)
            .args(["config", "--get", "test.github"])
            .output()
            .unwrap();
        let at = String::from_utf8(out.stdout).unwrap().trim().to_string();
        (!at.is_empty()).then_some(at)
    }

    fn answers<'a>(hub: &'a str, sha: &'a str) -> asked::Answer<'a> {
        Box::pin(async move {
            let hub = Path::new(hub);
            let log = hub.join("asked");
            let before = std::fs::read_to_string(&log).unwrap_or_default();
            std::fs::write(&log, format!("{before}{sha}\n")).unwrap();
            match std::fs::read_to_string(hub.join(sha)).as_deref() {
                Ok("merged") => Ok(Headed::Merged),
                Ok("closed") => Ok(Headed::Closed),
                Ok(_) => Err("gh: limit".into()),
                Err(_) => Ok(Headed::No),
            }
        })
    }

    /// A clone of the checkout with branches the checkout has no more, a commit each.
    struct Tips {
        f: Fixture,
        hub: PathBuf,
        file: PathBuf,
        held: PathBuf,
        tips: Vec<String>,
    }

    impl Tips {
        /// `chain`: each commit stands on the one before.
        fn new(n: usize, chain: bool) -> Self {
            let f = Fixture::new();
            let top = f.base.parent().unwrap().to_path_buf();
            let (hub, held) = (top.join("hub"), f.scratch.join("held"));
            std::fs::create_dir_all(&hub).unwrap();
            std::fs::create_dir_all(&held).unwrap();
            let co = &f.checkout;
            git(co, &["config", "test.github", hub.to_str().unwrap()]);
            for i in 0..n {
                if !chain || i == 0 {
                    git(co, &["checkout", "-q", "--detach", "main"]);
                }
                git(
                    co,
                    &["commit", "-q", "--allow-empty", "-m", &format!("t{i}")],
                );
                git(co, &["branch", &format!("t{i:02}")]);
            }
            git(co, &["checkout", "-q", "main"]);
            git(&held, &["clone", "-q", co.to_str().unwrap(), "copy"]);
            for i in 0..n {
                git(co, &["branch", "-q", "-D", &format!("t{i:02}")]);
            }
            // By name, as the proof takes them.
            let list = [
                "for-each-ref",
                "--format=%(objectname)",
                "refs/remotes/origin/t*",
            ];
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(held.join("copy"))
                .args(list)
                .output()
                .unwrap();
            let tips = String::from_utf8(out.stdout).unwrap();
            let tips: Vec<String> = tips.lines().map(str::to_string).collect();
            assert_eq!(tips.len(), n);
            let file = top.join(asked::FILE);
            Tips {
                f,
                hub,
                file,
                held,
                tips,
            }
        }

        fn says(&self, tip: usize, answer: &str) {
            put(&self.hub.join(&self.tips[tip]), answer);
        }

        /// One pass over the folder: whether the clone went, what was said, and the questions.
        async fn pass(&self) -> (bool, String, usize) {
            let _ = std::fs::remove_file(self.hub.join("asked"));
            let asks = Asks {
                pr_head: no_pr,
                address: made_up,
                headed: answers,
                may: |n| {
                    let left = LEFT.get();
                    let may = n <= left;
                    LEFT.set(if may { left - n } else { left });
                    may
                },
                file: Some(self.file.clone()),
            };
            let checkouts = std::slice::from_ref(&self.f.checkout);
            let settled = settle(&self.held, checkouts, idle(), asks).await.unwrap();
            let said = settled.kept.iter().map(|k| k.1.clone()).collect();
            let asked = std::fs::read_to_string(self.hub.join("asked")).unwrap_or_default();
            (settled.gone, said, asked.lines().count())
        }

        fn known(&self) -> usize {
            asked::known(&self.file, self.hub.to_str().unwrap()).len()
        }
    }

    /// #2567: a clone of the checkout has no address of its own: the checkout's is asked.
    #[tokio::test]
    async fn a_clone_of_the_checkout_is_asked_about_at_the_checkouts_address() {
        let t = Tips::new(1, false);
        let (gone, said, asked) = t.pass().await;
        assert!(!gone && said.contains("holds 1 commit"), "{said}");
        assert_eq!((asked, t.known()), (1, 0), "a no is not remembered");
        t.says(0, "merged");
        let (gone, said, _) = t.pass().await;
        assert!(gone, "{said}");
        assert_eq!(t.known(), 1);
    }

    #[tokio::test]
    async fn what_one_pass_had_no_questions_left_for_the_next_one_asks() {
        let t = Tips::new(MAX_LOOKUPS + 5, false);
        (0..t.tips.len()).for_each(|i| t.says(i, "merged"));
        let (gone, said, asked) = t.pass().await;
        assert!(!gone && said.contains("holds 5 commits"), "{said}");
        assert_eq!((asked, t.known()), (MAX_LOOKUPS, MAX_LOOKUPS));
        // One of those remembered and the five; before the removal one again.
        let (gone, said, asked) = t.pass().await;
        assert!(gone, "{said}");
        assert_eq!(asked, 1 + 5 + 1);
    }

    /// #2567: a remembered yes lets nothing go alone.
    #[tokio::test]
    async fn a_clone_goes_by_remembered_answers_only_beside_a_live_one() {
        let t = Tips::new(2, false);
        let hub = t.hub.to_str().unwrap();
        asked::remember(&t.file, hub, &t.tips, false).unwrap();
        t.says(0, "limit");
        t.says(1, "limit");
        let (gone, said, asked) = t.pass().await;
        assert!(!gone && said.contains(NO_ANSWER), "{said}");
        assert_eq!((asked, t.known()), (1, 2));
        // A no where there was a yes: another repository has the address now, and nothing
        // remembered of it counts.
        for tip in &t.tips {
            std::fs::remove_file(t.hub.join(tip)).unwrap();
        }
        let (gone, said, asked) = t.pass().await;
        assert!(!gone && said.contains("holds 2 commits"), "{said}");
        assert_eq!((asked, t.known()), (1 + 2, 0));
        t.says(0, "merged");
        t.says(1, "merged");
        assert!(t.pass().await.0);
    }

    thread_local! {
        static LEFT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    }

    /// #2567: the ceiling is one for all clones; what is over it stays as not asked, and a
    /// remembered yes does not pass it by.
    #[tokio::test]
    async fn past_the_hours_questions_a_clone_stays_as_not_asked() {
        let (a, b) = (Tips::new(3, false), Tips::new(3, false));
        for t in [&a, &b] {
            (0..3).for_each(|i| t.says(i, "merged"));
        }
        // Three, and one again before the removal; one is left for the other clone.
        LEFT.set(3 + 1 + 1);
        assert!(a.pass().await.0);
        let (gone, said, asked) = b.pass().await;
        assert!(!gone && said.contains(NOT_ASKED), "{said}");
        assert_eq!((asked, b.known()), (1, 1));
        let (gone, said, asked) = b.pass().await;
        assert!(!gone && said.contains(NOT_ASKED) && asked == 0, "{said}");
        LEFT.set(usize::MAX);
        assert!(b.pass().await.0);
    }

    #[tokio::test]
    async fn after_a_no_the_next_tip_is_asked_and_its_yes_covers_what_is_under_it() {
        let t = Tips::new(2, true);
        // The older one, a no, comes first.
        t.says(1, "merged");
        let (gone, said, _) = t.pass().await;
        assert!(gone, "{said}");
    }

    #[tokio::test]
    async fn an_error_ends_the_asking_and_what_was_answered_before_is_remembered() {
        let t = Tips::new(4, false);
        for (i, a) in ["merged", "closed", "limit", "merged"].iter().enumerate() {
            t.says(i, a);
        }
        let (gone, said, asked) = t.pass().await;
        assert!(!gone && said.contains(NO_ANSWER), "{said}");
        assert_eq!((asked, t.known()), (3, 1), "a closed one is not remembered");
        t.says(2, "closed");
        let (gone, said, _) = t.pass().await;
        assert!(gone, "a closed one counts: {said}");
        assert_eq!(t.known(), 2);
    }

    #[tokio::test]
    async fn a_yes_for_another_repository_or_from_a_torn_file_counts_for_nothing() {
        let t = Tips::new(1, false);
        asked::remember(&t.file, "o/r", &t.tips, false).unwrap();
        let (gone, said, _) = t.pass().await;
        assert!(!gone && said.contains("holds 1 commit"), "{said}");
        let torn = format!("{} {}", t.hub.display(), &t.tips[0][..30]);
        std::fs::write(&t.file, torn).unwrap();
        let (gone, said, _) = t.pass().await;
        assert!(!gone && said.contains("holds 1 commit"), "{said}");
    }

    /// #2567: a yes is about commits: a stash and a file that is not committed keep the clone.
    #[tokio::test]
    async fn a_stash_or_a_file_keeps_a_clone_whose_every_commit_is_covered() {
        let t = Tips::new(1, false);
        t.says(0, "merged");
        let hub = t.hub.to_str().unwrap();
        asked::remember(&t.file, hub, &t.tips, false).unwrap();
        let copy = t.held.join("copy");
        put(&copy.join(".gitignore"), "mine\n");
        let (gone, _, asked) = t.pass().await;
        assert!(!gone && asked == 0, "a changed file");
        git(&copy, &["stash", "-q"]);
        let (gone, said, _) = t.pass().await;
        assert!(!gone && said.contains("has a stash"), "{said}");
        git(&copy, &["stash", "drop", "-q"]);
        // Its reflog entry is gone with it: now it goes.
        assert!(t.pass().await.0);
    }

    #[tokio::test]
    async fn a_test_folders_repository_with_a_made_up_remote_goes_unless_a_checkout_has_it() {
        let f = Fixture::new();
        for (at, url) in [
            (".tmpAbc123/co", "https://github.com/o/r"),
            ("forge/co", "http://127.0.0.1:1/team/app"),
        ] {
            put(
                &f.scratch.join(at).join(".git/config"),
                &format!("[remote \"origin\"]\n\turl = {url}\n"),
            );
        }
        let real = f.clone_of(".tmpReal");
        git(&real, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        crate::tmpdir::remove_logged(&f.scratch);
        let held = held_dirs(&f.base, "h")[0].0.clone();
        let got = f.settle(&held, no_pr).await;
        assert_eq!((got.kept.len(), got.rubbish), (1, 2), "{got:?}");
        assert!(held.join(".tmpReal/.git").is_dir() && !held.join(".tmpAbc123").exists());
    }

    #[tokio::test]
    async fn a_rewrite_that_fails_loses_nothing_and_is_done_before_anything_is_judged() {
        use std::os::unix::fs::PermissionsExt as _;
        let f = Fixture::new();
        let review = f.clone_of("review");
        git(
            &f.scratch,
            &["clone", "-q", review.to_str().unwrap(), "try"],
        );
        git(
            &f.scratch.join("try"),
            &["commit", "-q", "--allow-empty", "-m", "mine"],
        );
        // As a full disk: nothing new can be written beside `try`'s config.
        let lock = |at: &Path, mode| {
            std::fs::set_permissions(at, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        lock(&f.scratch.join("try/.git"), 0o500);
        crate::tmpdir::remove_logged(&f.scratch);
        let held = held_dirs(&f.base, "h")[0].0.clone();
        let config = held.join("try/.git/config");
        let old = std::fs::read_to_string(&config).unwrap();
        assert!(old.contains(f.scratch.to_str().unwrap()), "{old}");
        let got = settle(
            &held,
            std::slice::from_ref(&f.checkout),
            idle(),
            Asks::new(no_pr),
        )
        .await;
        assert!(got.unwrap_err().contains("could not be rewritten"));
        assert!(held.join("try/.git").is_dir() && held.join("review/.git").is_dir());
        lock(&held.join("try/.git"), 0o700);
        assert_eq!(f.settle(&held, no_pr).await.kept.len(), 1);
        let new = std::fs::read_to_string(&config).unwrap();
        assert!(new.contains(held.to_str().unwrap()), "{new}");
        assert!(!repos::moved_from(&held).exists());
    }

    #[tokio::test]
    async fn a_move_a_crash_cut_short_is_finished_by_the_next_pass() {
        let f = Fixture::new();
        let main = f.clone_of("main");
        git(&main, &["worktree", "add", "-q", "--detach", "../tree"]);
        put(&f.scratch.join("tree/new"), "uncommitted");
        let held = f.base.join(repos::HELD).join("s/dv-1@1");
        std::fs::create_dir_all(held.parent().unwrap()).unwrap();
        put(
            &repos::moved_from(&held),
            &format!("{}\n", f.scratch.display()),
        );
        std::fs::rename(&f.scratch, &held).unwrap();
        f.settle(&held, no_pr).await;
        assert!(held.join("tree/new").is_file());
        git(&held.join("tree"), &["status"]);
    }

    #[tokio::test]
    async fn the_sweep_removes_a_clone_with_an_equal_env_file_and_keeps_a_differing_one() {
        let f = Fixture::new();
        let root = f.base.join("claude");
        let pad = root.join("s/abc/scratchpad");
        std::fs::create_dir_all(&pad).unwrap();
        let (equal, differs) = (pad.join("equal"), pad.join("differs"));
        for (at, env) in [(&equal, "K=1"), (&differs, "K=2")] {
            let name = at.file_name().unwrap().to_str().unwrap();
            git(&pad, &["clone", "-q", f.origin.to_str().unwrap(), name]);
            put(&at.join(".env"), env);
            private_and_old(&root, at);
        }
        let mut rep = Report::default();
        let checkouts = std::slice::from_ref(&f.checkout);
        super::super::sweep_scratch_clones(&root, checkouts, idle(), no_pr, &mut rep).await;
        assert!(!equal.exists() && differs.exists(), "{rep:?}");
        let why = rep.kept[0].2.to_string();
        assert!(why.starts_with("has ignored files. Seen now: "), "{why}");
        assert!(
            why.contains(".env differs") && !why.contains("K=2"),
            "{why}"
        );
    }

    /// As the sweep's walk asks: folders no one else may write in, untouched for days.
    fn private_and_old(root: &Path, clone: &Path) {
        let run = |prog: &str, args: &[&str], at: &Path| {
            let ok = std::process::Command::new(prog).args(args).arg(at).status();
            assert!(ok.unwrap().success());
        };
        run("chmod", &["-R", "go-w"], root);
        for f in ["", ".git", ".git/HEAD", ".git/index", ".git/logs/HEAD"] {
            run("touch", &["-c", "-t", "202001010000"], &clone.join(f));
        }
    }

    /// #3235: of a scratch folder with a `keep` the retire does not say that it goes.
    #[tokio::test]
    async fn a_scratch_folder_with_a_keep_is_said_to_stay() {
        let f = Fixture::new();
        put(&f.clone_of("proven").join(".env"), "K=1");
        let said = async || {
            let checkouts = std::slice::from_ref(&f.checkout);
            let temp = Some(f.scratch.clone());
            let data = f.base.join("data");
            left(
                "agent:h/s/dv-1",
                None,
                &data,
                temp,
                BTreeSet::new(),
                checkouts,
                no_pr,
            )
            .await
            .unwrap()
        };
        let before = said().await;
        assert!(before.contains("proven goes:"), "{before}");
        put(&f.scratch.join("keep"), "");
        let after = said().await;
        assert!(after.contains("proven stays:"), "{after}");
    }

    #[tokio::test]
    async fn a_retire_leaves_a_proven_clone_to_the_sweep_and_counts_local_ones() {
        let f = Fixture::new();
        let pad = f.base.join("pad");
        std::fs::create_dir_all(&pad).unwrap();
        git(&pad, &["clone", "-q", f.origin.to_str().unwrap(), "proven"]);
        put(&pad.join("proven/.env"), "K=1");
        let begun = pad.join("begun");
        git(&pad, &["init", "-q", "begun"]);
        for n in 0..11 {
            git(
                &begun,
                &["commit", "-q", "--allow-empty", "-m", &n.to_string()],
            );
        }
        let until = tokio::time::Instant::now() + RETIRE_LIMIT;
        let checkouts = std::slice::from_ref(&f.checkout);
        let said = stays(&pad, checkouts, no_pr, until, "goes with the sweep").await;
        assert!(
            said.contains("; proven goes with the sweep: env files: .env equal;"),
            "{said}"
        );
        assert!(
            said.ends_with("with no remote and over 10 commits, taken for tests': begun"),
            "{said}"
        );
        assert!(pad.join("proven").exists() && begun.exists());
    }

    #[tokio::test]
    async fn the_floor_takes_what_a_kept_repository_built_and_nothing_committed() {
        let f = Fixture::new();
        let held = f.base.join(repos::HELD).join("s/dv-1@1");
        std::fs::create_dir_all(&held).unwrap();
        git(&held, &["clone", "-q", f.origin.to_str().unwrap(), "kept"]);
        let kept = held.join("kept");
        put(&kept.join("target/o"), "built");
        put(&kept.join("node_modules/o"), "not ignored here");
        let got = super::super::floor_candidates(None, Some(&f.base), &[], &[]);
        let got: Vec<PathBuf> = got.into_iter().map(|c| c.path).collect();
        assert_eq!(got, [kept.join("target")]);
    }

    #[tokio::test]
    async fn a_retire_names_what_it_leaves_env_files_first() {
        let f = Fixture::new();
        put(&f.clone_of("copy").join(".env"), "K=9");
        put(&f.scratch.join("x/prod.pem"), "p");
        let until = tokio::time::Instant::now() + RETIRE_LIMIT;
        let said = stays(
            &f.scratch,
            std::slice::from_ref(&f.checkout),
            no_pr,
            until,
            "goes",
        )
        .await;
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
