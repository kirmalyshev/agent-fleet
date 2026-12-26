use super::*;
use serde_json::json;

fn manifest(v: &str) -> String {
    format!("[package]\nname = \"x\"\nversion = \"{v}\"\n")
}

#[test]
fn the_patch_rises_from_the_releases_and_minor_comes_from_cargo_toml() {
    let tags = [(0, 1, 0), (0, 1, 1)];
    assert_eq!(next(&manifest("0.1.1"), &tags).unwrap(), "0.1.2");
    assert_eq!(next(&manifest("0.1.0"), &[(0, 1, 9)]).unwrap(), "0.1.10");
    assert_eq!(next(&manifest("0.2.0"), &tags).unwrap(), "0.2.0");
    assert_eq!(next(&manifest("0.1.1"), &[]).unwrap(), "0.1.1");
    let lower = next(&manifest("0.1.0"), &[(0, 2, 0)])
        .unwrap_err()
        .to_string();
    assert!(lower.contains("below the release 0.2.0"), "{lower}");
}

#[test]
fn the_notes_say_what_is_done_by_hand_first_and_link_each_pr() {
    let pr = |n: u64, oid: &str, body: &str| {
        json!({"number": n, "title": format!("t{n}"), "body": body,
               "url": format!("https://x/{n}"), "mergeCommit": {"oid": oid}})
    };
    let prs = [
        pr(3, "c", "text\n- **By hand:** run `x`\n"),
        pr(2, "b", "By hand: restart"),
        pr(1, "older", "By hand: not in this release"),
    ];
    assert_eq!(
        notes(&prs, &["b", "c"].into()),
        "## By hand\n\n- restart ([#2](https://x/2))\n- run `x` ([#3](https://x/3))\n\n\
         ## Changes\n\n- t2 ([#2](https://x/2))\n- t3 ([#3](https://x/3))\n"
    );
    assert_eq!(notes(&prs, &["b0"].into()), "## Changes\n\n");
}

/// A clone with `origin/main` and a `gh` that says which runs passed.
struct Fleet {
    dir: tempfile::TempDir,
}

impl Fleet {
    fn git(&self, args: &[&str]) -> String {
        let out = crate::git::command(self.dir.path(), args)
            .envs(["AUTHOR", "COMMITTER"].into_iter().flat_map(|who| {
                [
                    (format!("GIT_{who}_NAME"), "t"),
                    (format!("GIT_{who}_EMAIL"), "t@example.invalid"),
                ]
            }))
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(&self, file: &str, text: &str) -> String {
        let path = self.dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", file]);
        self.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// `rust` and `desktop` are `(commit, conclusion)` of their runs.
    async fn plan(
        &self,
        rust: &[(&str, &str)],
        desktop: &[(&str, &str)],
    ) -> std::result::Result<Release, String> {
        let runs = |r: &[(&str, &str)]| {
            serde_json::Value::from_iter(
                r.iter()
                    .map(|(c, x)| json!({"headSha": c, "conclusion": x})),
            )
        };
        let gh = self.dir.path().join(".git/gh");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n*rust.yml*) echo '{}' ;;\n*desktop.yml*) echo '{}' ;;\n\
                 *) echo '[]' ;;\nesac\n",
                runs(rust),
                runs(desktop)
            ),
        );
        super::plan(self.dir.path(), gh.to_str().unwrap())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn the_newest_green_commit_with_mains_workflows_is_released() {
    let f = Fleet {
        dir: tempfile::tempdir().unwrap(),
    };
    f.git(&["init", "-q"]);
    std::fs::write(f.dir.path().join("Cargo.toml"), manifest("0.1.1")).unwrap();
    f.commit(".github/workflows/a.yml", "1");
    f.git(&["tag", "v0.1.1"]);
    let docs = f.commit("docs/x.md", "1");
    let old_workflow = f.commit("src/a.rs", "1");
    f.commit(".github/workflows/a.yml", "2");
    let green = f.commit("src/a.rs", "2");
    let red = f.commit("src/a.rs", "3");

    let rust = [
        (red.as_str(), "failure"),
        (green.as_str(), "success"),
        (old_workflow.as_str(), "success"),
    ];
    let r = f.plan(&rust, &[]).await.unwrap();
    assert_eq!(
        (r.commit.as_str(), r.version.as_str()),
        (green.as_str(), "0.1.2")
    );
    // A red desktop run of it, or a run still going, keeps a commit out.
    for conclusion in ["failure", ""] {
        let why = f.plan(&rust, &[(&green, conclusion)]).await.unwrap_err();
        assert!(why.contains("no commit of main"), "{why}");
    }
    f.git(&["tag", "0.1.2", &green]);
    let why = f.plan(&rust, &[]).await.unwrap_err();
    assert!(why.contains("no commit of main"), "nothing after it: {why}");
    // Only docs since the release before these commits.
    f.git(&["tag", "-d", "0.1.2"]);
    f.git(&["reset", "-q", "--hard", &docs]);
    f.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let why = f.plan(&[(&docs, "success")], &[]).await.unwrap_err();
    assert!(why.contains("nothing the program is built from"), "{why}");
}

#[tokio::test]
async fn the_approved_commit_is_released_and_no_other_until_a_release_holds_it() {
    let f = Fleet {
        dir: tempfile::tempdir().unwrap(),
    };
    f.git(&["init", "-q"]);
    std::fs::write(f.dir.path().join("Cargo.toml"), manifest("0.1.1")).unwrap();
    f.commit(".github/workflows/a.yml", "1");
    f.git(&["tag", "v0.1.1"]);
    let approved = f.commit("src/a.rs", "1");
    let newer = f.commit("src/a.rs", "2");
    f.commit(APPROVED, &format!("# said yes to\n{approved}\n"));
    let both = [(newer.as_str(), "success"), (approved.as_str(), "success")];

    let r = f.plan(&both, &[]).await.unwrap();
    assert_eq!(r.commit, approved, "not the newer green one");
    // Not green: none, and why.
    for conclusion in ["failure", ""] {
        let why = f.plan(&both, &[(&approved, conclusion)]).await.unwrap_err();
        assert!(why.contains("checks have not all passed"), "{why}");
    }
    f.commit(APPROVED, &"0".repeat(40));
    let why = f.plan(&both, &[]).await.unwrap_err();
    assert!(why.contains("no commit of main"), "{why}");
    f.commit(APPROVED, &approved);
    // Released: the line counts for nothing, and the newest green one is next.
    f.git(&["tag", "0.1.2", &approved]);
    let r = f.plan(&both, &[]).await.unwrap();
    assert_eq!((r.commit, r.version.as_str()), (newer, "0.1.3"));
}
