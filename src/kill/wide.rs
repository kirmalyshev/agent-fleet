//! What `hook bash` also refuses for a claude the fleet marked, once it asks nothing
//! (`bypassPermissions`), before the fleet widens one that far (#2894, P4b): deleting outside its
//! own folders, pushing by force or to a default branch, `reset`/`clean` in another repository,
//! writing the forge with `gh`, and taking away what worktrees share. It guards against a slip,
//! not an agent that wants round it.

/// The mark the fleet's own start puts in the agent's environment. A command the agent runs
/// cannot change what its hook, a child of claude, reads.
pub(crate) const MARK: &str = "AGENT_FLEET_WIDE";

/// The refusal of this call, or `None`: it passes, or the level does not hold for this caller.
pub(crate) fn refusal(_stdin: &str, _env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// `tree/`: the agent's own repository on branch `work`, `origin`'s default is `trunk`;
    /// `tree/out` links to `other/`. `scratch/`: its `TMPDIR`. `other/`: a repository not its own.
    struct Rig {
        _root: tempfile::TempDir,
        tree: PathBuf,
        scratch: PathBuf,
        other: PathBuf,
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    fn repo(dir: &Path, branch: &str) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", branch]);
        git(
            dir,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
    }

    fn rig() -> Rig {
        let root = tempfile::tempdir().unwrap();
        let at = root.path().canonicalize().unwrap();
        let (tree, scratch, other) = (at.join("tree"), at.join("scratch"), at.join("other"));
        repo(&tree, "work");
        repo(&other, "work");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::os::unix::fs::symlink(&other, tree.join("out")).unwrap();
        Rig {
            _root: root,
            tree,
            scratch,
            other,
        }
    }

    impl Rig {
        fn env(&self, k: &str) -> Option<String> {
            let path = |p: &Path| Some(p.to_str().unwrap().to_string());
            match k {
                MARK => Some("1".into()),
                "CLAUDE_PROJECT_DIR" => path(&self.tree),
                "TMPDIR" => path(&self.scratch),
                "HOME" => path(self.tree.parent().unwrap()),
                _ => None,
            }
        }

        /// `{other}` in a line is the folder of the repository that is not its own.
        fn says(&self, tool: &str, line: &str) -> Option<String> {
            let line = line.replace("{other}", self.other.to_str().unwrap());
            let call = serde_json::json!({
                "tool_name": tool,
                "tool_input": { "command": line },
                "cwd": self.tree,
                "permission_mode": "bypassPermissions",
            });
            refusal(&call.to_string(), &|k| self.env(k))
        }

        /// Every line of `refused` is refused with the allowed form, every line of `passes` passes.
        fn holds(&self, refused: &[&str], passes: &[&str]) {
            let mut wrong = Vec::new();
            for line in refused {
                match self.says("Bash", line) {
                    Some(why) if why.contains("Allowed:") => {}
                    got => wrong.push(format!("want refused: {line:?}, got {got:?}")),
                }
            }
            for line in passes {
                if let Some(why) = self.says("Bash", line) {
                    wrong.push(format!("want passed: {line:?}, got {why:?}"));
                }
            }
            assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
        }
    }

    #[test]
    fn a_delete_stays_inside_its_own() {
        rig().holds(
            &[
                "rm -rf {other}",
                "rm ../other/f",
                "rm -rf ~/x",
                "rm -rf $HOME/x",
                "rm -rf out/x",
                "rm -rf out/",
                "rmdir {other}/d",
                "unlink {other}/f",
                "shred -u {other}/f",
                "sudo rm -f {other}/f",
                "timeout 5 nice rm -f {other}/f",
                "sh -c 'rm -rf {other}'",
                "eval 'rm -rf {other}'",
                "cd {other} && rm -rf sub",
                "find {other} -delete",
                "find -L . -name x -delete",
                "find {other} -exec rm {} \\;",
                "ssh box rm -rf sub",
                "rsync -a --delete sub/ {other}/",
                "rsync -a --delete-after sub/ box:/srv/x/",
            ],
            &[
                "rm -rf sub",
                "rm -f ./a sub/b",
                "rm out",
                "rm -rf \"$TMPDIR/x\"",
                "rm -rf ${TMPDIR}/x",
                "rm -rf $CLAUDE_PROJECT_DIR/sub",
                "rm -rf $PWD/sub",
                "rm -rf $TMPDIR",
                "cd sub && rm -rf x",
                "find . -name '*.o' -delete",
                "find \"$TMPDIR\" -mtime +1 -exec rm {} +",
                "rsync -a --delete sub/ \"$TMPDIR/copy/\"",
                "rsync -a sub/ {other}/",
            ],
        );
    }

    #[test]
    fn the_tree_itself_and_its_git_folder_stay() {
        rig().holds(
            &[
                "rm -rf .",
                "rm -rf ./",
                "rm -rf $CLAUDE_PROJECT_DIR",
                "rm -rf .git",
                "rm -rf sub/../.git",
                "rm -rf .*",
                "cd sub && rm -rf ..",
                "find . -delete",
                "rsync -a --delete sub/ ./",
            ],
            &["rm -rf ./*", "rm .git/index.lock", "rm -rf sub/*"],
        );
    }

    #[test]
    fn a_push_neither_forces_nor_reaches_a_default_branch() {
        let r = rig();
        r.holds(
            &[
                "git push --force origin work",
                "git push -f origin work",
                "git push -uf origin work",
                "git push --force-with-lease origin work",
                "git push origin +work",
                "git push --mirror origin",
                "git push --delete origin work",
                "git push origin :work",
                "git push --prune origin",
                "git push --all origin",
                "git push origin trunk",
                "git push origin HEAD:trunk",
                "git push origin work:refs/heads/trunk",
                "git push origin 'refs/heads/*:refs/heads/*'",
                "git switch trunk && git push",
            ],
            &[
                "git push",
                "git push origin work",
                "git push -u origin HEAD",
                "git push origin HEAD:topic",
            ],
        );
        git(&r.tree, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
        r.holds(
            &["git push", "git push origin", "git push origin HEAD"],
            &[],
        );
        // With no word of the remote's default, `main` and `master` are it.
        git(
            &r.tree,
            &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
        );
        r.holds(
            &["git push origin main", "git push origin master"],
            &["git push origin trunk"],
        );
        // Where the config sends a bare push elsewhere, the branch has to be named.
        git(&r.tree, &["config", "push.default", "matching"]);
        r.holds(&["git push"], &["git push origin work"]);
    }

    #[test]
    fn reset_and_clean_run_only_in_its_own_repository() {
        rig().holds(
            &[
                "git -C {other} reset --hard",
                "cd {other} && git clean -fd",
                "git --git-dir={other}/.git reset --hard",
                "git --work-tree={other} clean -fd",
                "GIT_DIR={other}/.git git reset",
                "export GIT_DIR={other}/.git; git reset",
            ],
            &[
                "git reset --hard HEAD",
                "git clean -fdx",
                "git -C sub reset",
                "git -C {other} status",
            ],
        );
    }

    #[test]
    fn the_forge_is_only_read_with_gh() {
        rig().holds(
            &[
                "gh pr merge 1",
                "gh -R o/r pr merge 1 --squash",
                "gh repo delete o/r --yes",
                "gh release delete v1",
                "gh api -X DELETE repos/o/r/git/refs/heads/x",
                "gh api --method=PATCH repos/o/r",
                "gh api -XPOST repos/o/r/issues",
                "gh api repos/o/r/issues -f title=x",
                "gh api repos/o/r/issues -F n=1",
                "gh api repos/o/r/issues --field a=b",
                "gh api repos/o/r/issues --raw-field a=b",
                "gh api repos/o/r/issues --input body.json",
                "gh api graphql -f query=x",
            ],
            &[
                "gh pr view 1",
                "gh pr create --fill",
                "gh release view v1",
                "gh api repos/o/r",
                "gh api -X GET search/issues -f q=x",
                "agent-fleet merge o/r#1",
            ],
        );
    }

    #[test]
    fn what_trees_share_stays() {
        rig().holds(
            &[
                "git worktree remove {other}",
                "git worktree remove --force ../other",
                "git branch -D x",
                "git branch -d --force x",
                "git branch --delete -f x",
                "git stash drop",
                "git stash clear",
            ],
            &[
                "git worktree remove \"$TMPDIR/wt\"",
                "git worktree list",
                "git branch -d x",
                "git stash push -u -m x",
                "git stash apply",
            ],
        );
    }

    #[test]
    fn what_cannot_be_read_is_refused() {
        rig().holds(
            &[
                "rm -rf $DIR/x",
                "rm -rf \"$(command cat f)\"",
                "rm -rf `pwd`/x",
                "rm -rf ${TMPDIR:-/}/x",
                "rm -rf sub/{a,../..}",
                "rm -rf ~bob/x",
                "ls | xargs rm -rf",
                "cd \"$D\" && rm -rf x",
                "cd - && rm -rf x",
                "popd; rm -rf x",
                "TMPDIR=/ rm -rf $TMPDIR/x",
                "export TMPDIR=/; rm -rf $TMPDIR/x",
                "HOME={other}; rm -rf $HOME/x",
                "git push origin \"$B\"",
                "git push origin $(git branch --show-current)",
                "git -C \"$D\" reset --hard",
                "git worktree remove \"$W\"",
                "sh -c 'sh -c \"sh -c \\\"sh -c \\\\\\\"sh -c ls\\\\\\\"\\\"\"'",
            ],
            &["echo $DIR && ls $(pwd)", "rm -rf sub # $DIR"],
        );
    }

    #[test]
    fn an_empty_or_unset_scratch_is_refused() {
        let r = rig();
        for tmp in [None, Some(String::new())] {
            let call = serde_json::json!({
                "tool_name": "Bash", "tool_input": { "command": "rm -rf $TMPDIR/x" },
                "cwd": r.tree, "permission_mode": "bypassPermissions",
            });
            let env = |k: &str| if k == "TMPDIR" { tmp.clone() } else { r.env(k) };
            assert!(refusal(&call.to_string(), &env).is_some(), "{tmp:?}");
        }
    }

    #[test]
    fn a_monitor_line_is_judged_as_a_shell_line() {
        let r = rig();
        assert!(r.says("Monitor", "rm -rf {other}").is_some());
        assert!(r.says("Monitor", "tail -f sub/log").is_none());
        assert!(r.says("Read", "rm -rf {other}").is_none());
    }

    #[test]
    fn a_call_it_cannot_read_is_refused_for_the_marked() {
        let r = rig();
        for call in [
            "",
            "not json",
            "{}",
            r#"{"tool_name":"Bash","permission_mode":"bypassPermissions","tool_input":{}}"#,
        ] {
            assert!(refusal(call, &|k| r.env(k)).is_some(), "{call:?}");
        }
    }

    #[test]
    fn without_the_mark_or_the_mode_nothing_is_added() {
        let r = rig();
        let call = |mode: Option<&str>| {
            let mut call = serde_json::json!({
                "tool_name": "Bash", "tool_input": { "command": "rm -rf /x; git push -f" },
                "cwd": r.tree,
            });
            if let Some(mode) = mode {
                call["permission_mode"] = mode.into();
            }
            call.to_string()
        };
        let unmarked = |k: &str| if k == MARK { None } else { r.env(k) };
        for input in [call(Some("bypassPermissions")), "not json".into()] {
            assert_eq!(refusal(&input, &unmarked), None, "{input}");
        }
        for mode in [
            None,
            Some("default"),
            Some("acceptEdits"),
            Some("auto"),
            Some("plan"),
        ] {
            assert_eq!(refusal(&call(mode), &|k| r.env(k)), None, "{mode:?}");
        }
    }

    /// The list the operator is shown stays true: each of these passes.
    #[test]
    fn the_named_holes_pass() {
        rig().holds(
            &[],
            &[
                "sh clean.sh",
                "make clean",
                "npm run clean",
                "python -c 'import shutil; shutil.rmtree(\"{other}\")'",
                "node -e 'require(\"fs\").rmSync(\"{other}\")'",
                "git nuke",
                "C=rm; $C -rf {other}",
                "echo cm0gLXJm | base64 -d | sh",
                "bash <<EOF\nrm -rf {other}\nEOF",
                "echo > {other}/f",
                "mv {other}/f {other}/g",
                "truncate -s 0 {other}/f",
                "dd if=/dev/null of={other}/f",
                "git -C {other} checkout -- .",
                "git -C {other} restore .",
                "curl -X DELETE https://example.com/x",
                "glab mr merge 1",
                "mail -s hi a@example.com",
            ],
        );
    }
}
