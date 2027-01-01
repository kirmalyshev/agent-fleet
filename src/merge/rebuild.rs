//! Built files that are committed conflict whenever two PRs change their sources (#1459). When an
//! approved PR conflicts with its base only in them, the merge rebuilds them and pushes the merge
//! commit. The same [`merge_tree`] proves such a commit when the approval is carried over it.
//!
//! The base branch opts in with [`SCRIPT`]; without it a conflict refuses as before.

use std::path::{Path, PathBuf};

use super::{Ask, GATE_LOCK, GATE_MAX, GateTree, git, grouped, reap_scratch, short};

/// The base branch's script: `--list` prints the built paths, without arguments it builds them.
pub(super) const SCRIPT: &str = ".agent-fleet/rebuild.sh";

pub(super) const AS_FLEET: [&str; 4] = [
    "-c",
    "user.name=agent-fleet",
    "-c",
    "user.email=agent-fleet@localhost",
];

/// The tree a merge of `base_side` into `pr_side` must have: git's own answer when they merge
/// clean; when they conflict only in built files, that answer with those files freshly built.
/// Err says why there is none.
pub(super) async fn merge_tree(
    a: &Ask<'_>,
    co: &Path,
    base: &str,
    pr_side: &str,
    base_side: &str,
    say: &(dyn Fn(String) + Sync),
) -> Result<String, String> {
    let (tree, conflicts) = git_merge_tree(co, pr_side, base_side).await?;
    if conflicts.is_empty() {
        return Ok(tree);
    }
    let conflicted = || format!("conflicts in {}", conflicts.join(", "));
    let Some((script, built)) = script_of(a, co, base, say)
        .await
        .map_err(|e| format!("{}; {e}", conflicted()))?
    else {
        return Err(conflicted());
    };
    if !conflicts.iter().all(|c| built.contains(c)) {
        return Err(conflicted());
    }
    say(format!(
        "#{}: {} and {} {}, all built files: building them",
        a.pr,
        short(pr_side),
        short(base_side),
        conflicted()
    ));
    freshly_built(a, co, &script, &built, &tree, pr_side, base_side, say).await
}

/// [`merge_tree`] with the built files built also where git merges them clean: two clean sides
/// may give a built file that matches neither source (#2006).
pub(super) async fn built_tree(
    a: &Ask<'_>,
    co: &Path,
    base: &str,
    pr_side: &str,
    base_side: &str,
    say: &(dyn Fn(String) + Sync),
) -> Result<String, String> {
    let (tree, conflicts) = git_merge_tree(co, pr_side, base_side).await?;
    let Some((script, built)) = script_of(a, co, base, say).await? else {
        return Err(format!("{base} has no {SCRIPT}"));
    };
    if !conflicts.iter().all(|c| built.contains(c)) {
        return Err(format!("conflicts in {}", conflicts.join(", ")));
    }
    freshly_built(a, co, &script, &built, &tree, pr_side, base_side, say).await
}

/// Whether `found`, the tree of a merge of `base_side` into `pr_side` that git merges clean as
/// `clean`, differs from that only in built files, and in them is what the build gives.
pub(super) async fn is_rebuild(
    a: &Ask<'_>,
    co: &Path,
    base: &str,
    (pr_side, base_side): (&str, &str),
    (clean, found): (&str, &str),
    say: &(dyn Fn(String) + Sync),
) -> Result<bool, String> {
    let (_, conflicts) = git_merge_tree(co, pr_side, base_side).await?;
    // With conflicts, `clean` is already the built answer.
    if !conflicts.is_empty() {
        return Ok(false);
    }
    let Some((_, built)) = script_of(a, co, base, say).await? else {
        return Ok(false);
    };
    let differs = diff_names(co, clean, found).await?;
    if !differs.iter().all(|p| built.contains(p)) {
        return Ok(false);
    }
    Ok(built_tree(a, co, base, pr_side, base_side, say).await? == found)
}

/// The base branch's script and the paths it says it builds; `None` without one.
async fn script_of(
    a: &Ask<'_>,
    co: &Path,
    base: &str,
    say: &(dyn Fn(String) + Sync),
) -> Result<Option<(String, Vec<String>)>, String> {
    let script = format!("refs/remotes/origin/{base}:{SCRIPT}");
    let Ok(script) = git(co, &["show", &script]).await else {
        return Ok(None);
    };
    let listed = grouped(
        sh(&script, co, &["--list"]),
        &format!("{SCRIPT} --list"),
        a.pr,
        say,
        None,
    )
    .await
    .map_err(|e| format!("{e:#}"))?;
    if !listed.status.success() {
        return Err(format!("{SCRIPT} --list failed"));
    }
    let listed = String::from_utf8_lossy(&listed.stdout);
    let built = listed.lines().filter(|l| !l.is_empty()).map(str::to_string);
    Ok(Some((script, built.collect())))
}

/// `tree`, git's merge of the two sides, with the built files built from its sources.
#[allow(clippy::too_many_arguments)]
async fn freshly_built(
    a: &Ask<'_>,
    co: &Path,
    script: &str,
    built: &[String],
    tree: &str,
    pr_side: &str,
    base_side: &str,
    say: &(dyn Fn(String) + Sync),
) -> Result<String, String> {
    let built: Vec<&str> = built.iter().map(String::as_str).collect();
    let commit = commit(co, tree, pr_side, base_side, "the unbuilt merge").await?;
    let new = build(a, co, script, &commit, &built, say).await?;
    // The build runs the PR's code, so what it left in the index is checked, not trusted.
    let touched = diff_names(co, tree, &new).await?;
    if let Some(p) = touched.iter().find(|p| !built.contains(&p.as_str())) {
        return Err(format!("the build changed {p}, which is not a built file"));
    }
    let mb = git(co, &["merge-base", pr_side, base_side])
        .await
        .map_err(|e| format!("merge-base: {e}"))?;
    let before = own_change(co, &mb, pr_side, &built).await?;
    if before != own_change(co, base_side, &new, &built).await? {
        return Err(
            "the PR's own diff without the built files is not the same after the merge".into(),
        );
    }
    Ok(new)
}

/// `git merge-tree --write-tree`: its tree and the paths that conflict.
pub(super) async fn git_merge_tree(
    co: &Path,
    ours: &str,
    theirs: &str,
) -> Result<(String, Vec<String>), String> {
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "-z",
        ours,
        theirs,
    ];
    let mut cmd = crate::git::command_async(co, &args);
    cmd.stdin(std::process::Stdio::null());
    super::scrub_git_env(&mut cmd);
    let out = cmd
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("run git: {e}"))?;
    // 0 is clean, 1 is conflicts; anything else is no answer.
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let out = String::from_utf8(out.stdout).map_err(|_| "a path that is not UTF-8".to_string())?;
    let mut fields = out
        .split('\0')
        .filter(|f| !f.is_empty())
        .map(str::to_string);
    let tree = fields.next().ok_or("merge-tree printed no tree")?;
    Ok((tree, fields.collect()))
}

async fn commit(
    co: &Path,
    tree: &str,
    p1: &str,
    p2: &str,
    message: &str,
) -> Result<String, String> {
    let mut args = AS_FLEET.to_vec();
    args.extend(["commit-tree", tree, "-p", p1, "-p", p2, "-m", message]);
    git(co, &args)
        .await
        .map_err(|e| format!("git commit-tree: {e}"))
}

/// The base's script, run with `sh`, so no file of the merge is what starts.
fn sh(script: &str, cwd: &Path, args: &[&str]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.args(["-c", script, SCRIPT]).args(args).current_dir(cwd);
    super::scrub_git_env(&mut cmd);
    cmd
}

/// The paths `script` says it builds, asked in `co`.
pub(super) async fn listed(script: &str, co: &Path) -> anyhow::Result<Vec<String>> {
    let mut cmd = sh(script, co, &["--list"]);
    cmd.kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output()).await??;
    anyhow::ensure!(out.status.success(), "{SCRIPT} --list failed");
    let said = String::from_utf8_lossy(&out.stdout);
    Ok(said
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

/// Builds in a scratch worktree of `commit`, like a gate: under the gate's lock, in its own
/// process group, in the line at its merge's own place, and named so the next run removes it if this one dies. Ok is the built tree.
async fn build(
    a: &Ask<'_>,
    co: &Path,
    script: &str,
    commit: &str,
    built: &[&str],
    say: &(dyn Fn(String) + Sync),
) -> Result<String, String> {
    let co = co
        .canonicalize()
        .map_err(|e| format!("{}: {e}", co.display()))?;
    let common = git(
        &co,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let lock = PathBuf::from(common).join(GATE_LOCK);
    // A rebuild tells nobody its place.
    let stands = std::sync::atomic::AtomicU32::new(0);
    let _held = super::line::take(&lock, a.pr, &a.place, GATE_MAX, say, &stands)
        .await
        .map_err(|e| format!("{e:#}"))?;
    reap_scratch(&co).await.map_err(|e| format!("{e:#}"))?;
    let path = co.parent().unwrap_or_else(|| Path::new("/")).join(format!(
        "merge-gate.base.{}",
        ulid::Ulid::new().to_string().to_lowercase()
    ));
    let name = path.display().to_string();
    let added = git(&co, &["worktree", "add", "--detach", &name, commit]).await;
    let out = match added {
        Ok(_) => build_in(a, &path, script, built, say).await,
        Err(e) => Err(format!("git worktree add: {e}")),
    };
    match (out, GateTree(path).cleanup(&co).await) {
        (out, Ok(())) => out,
        (Ok(_), Err(c)) => Err(format!("build worktree cleanup: {c}")),
        (Err(e), Err(c)) => Err(format!("{e}; build worktree cleanup: {c}")),
    }
}

async fn build_in(
    a: &Ask<'_>,
    tree: &Path,
    script: &str,
    built: &[&str],
    say: &(dyn Fn(String) + Sync),
) -> Result<String, String> {
    // Removed first: a file the build does not write must not keep its conflict markers.
    let mut had = Vec::new();
    for p in built {
        match std::fs::remove_file(tree.join(p)) {
            Ok(()) => had.push(*p),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("remove {p}: {e}")),
        }
    }
    let out = grouped(sh(script, tree, &[]), SCRIPT, a.pr, say, None)
        .await
        .map_err(|e| format!("{e:#}"))?;
    if !out.status.success() {
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        say(crate::cmdline::tail(said.trim()));
        return Err(format!("the build failed ({})", out.status));
    }
    if let Some(p) = had.iter().find(|p| !tree.join(p).is_file()) {
        return Err(format!("the build did not write {p}"));
    }
    for p in built.iter().filter(|p| tree.join(p).is_file()) {
        git(tree, &["add", "-f", "--", &format!(":(literal){p}")]).await?;
    }
    let other = git(tree, &["diff", "--name-only"]).await?;
    let new = git(tree, &["ls-files", "--others", "--exclude-standard"]).await?;
    if !other.is_empty() || !new.is_empty() {
        return Err(format!(
            "the build also wrote files {SCRIPT} --list does not name: {other} {new}"
        ));
    }
    git(tree, &["write-tree"]).await
}

async fn diff_names(co: &Path, from: &str, to: &str) -> Result<Vec<String>, String> {
    let out = git(co, &["diff", "--no-renames", "--name-only", "-z", from, to]).await?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

/// The changed lines of `from..to` outside the built files, without the line numbers and blob
/// ids a base that moved changes on its own.
async fn own_change(co: &Path, from: &str, to: &str, built: &[&str]) -> Result<String, String> {
    let skip: Vec<String> = built
        .iter()
        .map(|p| format!(":(exclude,literal){p}"))
        .collect();
    let mut args = vec![
        "diff",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--full-index",
        "-U0",
        from,
        to,
        "--",
        ".",
    ];
    args.extend(skip.iter().map(String::as_str));
    let out = git(co, &args).await?;
    let mut kept = Vec::new();
    for file in out.split("\ndiff --git ") {
        // A binary file has no changed lines: its blob ids are what it has, so its own stay.
        let binary = file.lines().any(|l| l.starts_with("Binary files "));
        kept.extend(
            file.lines()
                .filter(|l| !l.starts_with("@@ ") && (binary || !l.starts_with("index "))),
        );
    }
    Ok(kept.join("\n"))
}

/// Merges `origin/<base>` into the PR's `head` with the built files built and pushes that merge
/// to the PR's branch: a plain push, so a branch that moved refuses it. `also_clean`: built also
/// where git merges them clean. Ok is the new head.
pub(super) async fn push(
    a: &Ask<'_>,
    base: &str,
    head: &str,
    also_clean: bool,
    say: &(dyn Fn(String) + Sync),
) -> Result<String, String> {
    let n = a.pr;
    let of = crate::forge::head_branch(a.via(), a.repo, a.pr)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let branch = match of.name {
        Some(b) if !b.is_empty() && b != base => format!("refs/heads/{b}"),
        _ => return Err("the PR names no branch of its own".into()),
    };
    if of.elsewhere != Some(false) {
        return Err("the PR's branch is in another repository".into());
    }
    let co = (a.checkout)().map_err(|e| format!("no checkout to rebuild in: {e:#}"))?;
    let remote = format!("refs/remotes/origin/{base}");
    let fetch = format!("+refs/heads/{base}:{remote}");
    let pull = format!("pull/{n}/head");
    let args = ["fetch", "-q", "origin", &fetch, &pull];
    crate::update::retry_fetch(|| git(&co, &args))
        .await
        .map_err(|e| format!("git fetch in {}: {e}", co.display()))?;
    let tip = git(&co, &["rev-parse", &remote]).await?;
    let tree = match also_clean {
        true => built_tree(a, &co, base, head, &tip, say).await?,
        false => merge_tree(a, &co, base, head, &tip, say).await?,
    };
    let message = format!("Merge branch '{base}' and rebuild the built files");
    let new = commit(&co, &tree, head, &tip, &message).await?;
    // A branch rewound while the build ran would still take a plain push.
    let at = git(&co, &["ls-remote", "origin", &branch]).await?;
    if at.split_whitespace().next() != Some(head) {
        return Err(format!("head moved while building (approved {head})"));
    }
    git(&co, &["push", "-q", "origin", &format!("{new}:{branch}")])
        .await
        .map_err(|e| format!("git push: {e}"))?;
    say(format!(
        "#{n}: pushed {new}: {} merged into {} with the built files rebuilt",
        short(&tip),
        short(head)
    ));
    Ok(new)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::tests::{Fake, verdict_state};

    fn sh(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    }

    fn commit(co: &Path, file: &str, body: &str) -> String {
        std::fs::write(co.join(file), body).unwrap();
        sh(co, &["add", "-A"]);
        sh(co, &["commit", "-q", "-m", file]);
        sh(co, &["rev-parse", "HEAD"])
    }

    /// `page` is `src` on one line, so two changes of `src` always conflict in it.
    const PAGE: &str = "tr '\\n' ' ' < src > page";

    /// A PR (branch `feat`, approved at the returned sha) that conflicts with `main`. `build` is
    /// the base script's build; `theirs` is what `main` did to `src`.
    fn conflicting(build: &str, theirs: &str) -> (Fake, PathBuf, String) {
        conflicting_with(build, theirs, None)
    }

    /// Bytes git takes for a picture: no changed lines, only blob ids.
    const PICTURE: &[u8] = b"\0picture";

    /// `conflicting`, the PR adding `picture` too when given.
    fn conflicting_with(
        build: &str,
        theirs: &str,
        picture: Option<&[u8]>,
    ) -> (Fake, PathBuf, String) {
        let f = Fake::new();
        let dir = f.dir.path().to_path_buf();
        let co = dir.join("checkout");
        sh(&dir, &["init", "-q", "--bare", "origin"]);
        std::fs::create_dir(&co).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["config", "maintenance.auto", "false"]);
        sh(&co, &["remote", "add", "origin", "../origin"]);
        std::fs::create_dir(co.join(".agent-fleet")).unwrap();
        std::fs::write(
            co.join(super::SCRIPT),
            format!("[ \"$1\" = --list ] && {{ echo page; exit; }}\n{build}\n"),
        )
        .unwrap();
        std::fs::write(co.join("page"), "a b c d e f g ").unwrap();
        commit(&co, "src", "a\nb\nc\nd\ne\nf\ng\n");
        sh(&co, &["checkout", "-q", "-b", "feat"]);
        std::fs::write(co.join("page"), "a b c d e f G ").unwrap();
        if let Some(bytes) = picture {
            std::fs::write(co.join("card.png"), bytes).unwrap();
        }
        let x = commit(&co, "src", "a\nb\nc\nd\ne\nf\nG\n");
        sh(
            &co,
            &["push", "-q", "origin", "feat", "feat:refs/pull/7/head"],
        );
        sh(&co, &["checkout", "-q", "main"]);
        std::fs::write(co.join("page"), theirs.replace('\n', " ")).unwrap();
        commit(&co, "src", theirs);
        sh(&co, &["push", "-q", "origin", "main"]);

        // GitHub's two answers about the branch, in front of the usual fake.
        std::fs::rename(dir.join("gh"), dir.join("gh.base")).unwrap();
        let d = dir.display();
        crate::write_script(
            &dir.join("gh"),
            &format!(
                r#"#!/bin/sh
d={d}
head=$(git --git-dir $d/origin rev-parse refs/heads/feat)
echo $head > $d/head
case "$*" in
  *headRefName,isCrossRepository) echo '{{"headRefName":"feat","isCrossRepository":false}}' ;;
  *--json\ state,*)
    out=$($d/gh.base "$@")
    [ $head = {x} ] && out=$(echo "$out" | sed 's/"MERGEABLE"/"CONFLICTING"/')
    echo "$out" ;;
  *) exec $d/gh.base "$@" ;;
esac
"#
            ),
        );
        f.put("head", &x);
        (f, co, x)
    }

    const THEIRS: &str = "A\nb\nc\nd\ne\nf\ng\n";

    async fn merge(f: &Fake, sha: &str, approved: &str) -> (anyhow::Result<String>, Vec<String>) {
        let state = verdict_state(approved);
        let (r, said) = f.run_review(sha, None, None, Some(&state)).await;
        (r.map(|m| m.head), said)
    }

    fn feat(co: &Path) -> String {
        sh(co, &["ls-remote", "origin", "refs/heads/feat"])[..40].to_string()
    }

    #[tokio::test]
    async fn a_conflict_in_built_files_only_is_rebuilt_pushed_and_merged() {
        let (f, co, x) = conflicting(PAGE, THEIRS);
        let (r, said) = merge(&f, &x, &x).await;
        let new = r.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!(feat(&co), new);
        assert_eq!(sh(&co, &["rev-parse", &format!("{new}^1")]), x);
        assert_eq!(
            sh(&co, &["rev-parse", &format!("{new}^2")]),
            sh(&co, &["rev-parse", "main"])
        );
        assert_eq!(sh(&co, &["show", &format!("{new}:page")]), "A b c d e f G");
        assert!(f.calls().contains(&format!("--match-head-commit {new}")));
        let trees = sh(&co, &["worktree", "list"]);
        assert_eq!(trees.lines().count(), 1, "{trees}");

        // A later run, at the pushed head, proves the same merge again by building it.
        std::fs::remove_file(f.dir.path().join("merged")).unwrap();
        let (r, said) = merge(&f, &new, &x).await;
        assert!(r.is_ok(), "{r:?} {said:?}");

        // A built file that is not the fresh build does not carry.
        std::fs::remove_file(f.dir.path().join("merged")).unwrap();
        sh(&co, &["fetch", "-q", "origin", "feat"]);
        sh(&co, &["checkout", "-q", "--detach", &new]);
        std::fs::write(co.join("page"), "by hand").unwrap();
        sh(&co, &["commit", "-q", "-a", "--amend", "--no-edit"]);
        let edited = sh(&co, &["rev-parse", "HEAD"]);
        sh(&co, &["push", "-q", "-f", "origin", "HEAD:refs/heads/feat"]);
        let (r, _) = merge(&f, &edited, &x).await;
        assert!(format!("{:#}", r.unwrap_err()).contains("not the clean auto-merge"),);
    }

    /// A picture in the PR must not keep the blob ids of its text files in the comparison: the
    /// base changed another line of one, so its ids differ on the two sides.
    #[tokio::test]
    async fn a_pr_with_a_picture_is_rebuilt_when_the_base_changed_its_text_file_too() {
        let (f, co, x) = conflicting_with(PAGE, THEIRS, Some(PICTURE));
        let (r, said) = merge(&f, &x, &x).await;
        let new = r.unwrap_or_else(|e| panic!("{e:#}: {said:?}"));
        assert_eq!(feat(&co), new);
    }

    #[tokio::test]
    async fn a_changed_picture_is_a_changed_diff() {
        let dir = tempfile::tempdir().unwrap();
        let co = dir.path();
        sh(co, &["init", "-q", "-b", "main"]);
        sh(co, &["config", "maintenance.auto", "false"]);
        let base = commit(co, "a", "a\n");
        let with = |bytes: &[u8]| {
            sh(co, &["checkout", "-q", &base]);
            std::fs::write(co.join("card.png"), bytes).unwrap();
            commit(co, "a", "b\n")
        };
        let (one, other) = (with(PICTURE), with(b"\0another"));
        let own = |to: String| {
            let (co, base) = (co.to_path_buf(), base.clone());
            async move { super::own_change(&co, &base, &to, &[]).await.unwrap() }
        };
        assert_ne!(own(one).await, own(other).await);
    }

    #[tokio::test]
    async fn any_other_conflict_or_a_build_that_proves_nothing_pushes_nothing() {
        let other = "echo x > src; tr '\\n' ' ' < src > page";
        for (build, theirs, why) in [
            (PAGE, "a\nb\nc\nd\ne\nf\nZ\n", "conflicts in page, src"),
            ("exit 3", THEIRS, "the build failed"),
            ("true", THEIRS, "the build did not write page"),
            (other, THEIRS, "the build also wrote files"),
            (
                "echo x > src; git add src; echo p > page",
                THEIRS,
                "is not a built file",
            ),
        ] {
            let (f, co, x) = conflicting(build, theirs);
            let (r, said) = merge(&f, &x, &x).await;
            let e = format!("{:#}", r.unwrap_err());
            assert!(e.starts_with("#7 CONFLICTS with main: "), "{e}");
            assert!(e.contains(why), "{why}: {e} {said:?}");
            assert!(!e.contains('\n'), "{e}");
            assert_eq!(feat(&co), x, "{why}");
            assert!(!f.calls().contains("pr merge"));
            assert_eq!(sh(&co, &["worktree", "list"]).lines().count(), 1);
        }
    }

    /// #1989: a script that stops on a missing tool says why: its line reaches whoever merges,
    /// and the PR stays as it was.
    #[tokio::test]
    async fn the_line_a_stopped_build_prints_is_shown_and_nothing_is_pushed() {
        let build = "echo 'rebuild.sh needs Bun 1.2.3, found none' >&2; exit 1";
        let (f, co, x) = conflicting(build, THEIRS);
        let (r, said) = merge(&f, &x, &x).await;
        assert!(r.is_err());
        assert!(
            said.iter()
                .any(|l| l.contains("rebuild.sh needs Bun 1.2.3, found none")),
            "{said:?}"
        );
        assert_eq!(feat(&co), x);
        assert!(!f.calls().contains("pr merge"));
    }

    #[tokio::test]
    async fn a_branch_that_moves_during_the_build_is_not_pushed_over() {
        // The build rewinds the branch: a plain push alone would fast-forward it back.
        let build = format!("{PAGE}; git push -q -f origin main~1:refs/heads/feat");
        let (f, co, x) = conflicting(&build, THEIRS);
        let base = sh(&co, &["rev-parse", "main~1"]);
        let (r, said) = merge(&f, &x, &x).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("head moved while building"), "{e} {said:?}");
        assert_eq!(feat(&co), base);
    }
}
