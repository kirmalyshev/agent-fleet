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

    /// `rust` is `(commit, how its run ended)`: `success`, `failure` (of a Linux job),
    /// `mac failure`, or `mac cancelled`. `desktop` is `(commit, conclusion)`.
    async fn plan(
        &self,
        rust: &[(&str, &str)],
        desktop: &[(&str, &str)],
    ) -> std::result::Result<Release, String> {
        self.plan_of(None, rust, desktop).await
    }

    async fn plan_of(
        &self,
        named: Option<&str>,
        rust: &[(&str, &str)],
        desktop: &[(&str, &str)],
    ) -> std::result::Result<Release, String> {
        let runs = |r: &[(&str, &str)]| {
            serde_json::Value::from_iter(
                r.iter()
                    .enumerate()
                    .map(|(i, (c, x))| json!({"headSha": c, "conclusion": x, "databaseId": i})),
            )
        };
        let views: String = rust
            .iter()
            .enumerate()
            .map(|(i, (_, how))| {
                let jobs = serde_json::Value::from_iter(LINUX.iter().chain(&MAC).map(|name| {
                    let ended = match (*how, MAC.contains(name)) {
                        ("mac failure", true) => "failure",
                        ("mac cancelled", true) => "cancelled",
                        ("failure", false) if *name == "web-shard" => "failure",
                        _ => "success",
                    };
                    let name = if *name == "binary" {
                        "binary (x)"
                    } else {
                        name
                    };
                    json!({"name": name, "conclusion": ended})
                }));
                // A run made again counts by its newest attempt: only a view that names none is
                // answered, which is what GitHub answers with that one.
                format!(
                    "\"run view {i} --json jobs\") echo '{}' ;;\n",
                    json!({ "jobs": jobs })
                )
            })
            .collect();
        let gh = self.dir.path().join(".git/gh");
        crate::write_script(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n{views}*rust.yml*) echo '{}' ;;\n\
                 *desktop.yml*) echo '{}' ;;\n*) echo '[]' ;;\nesac\n",
                runs(rust),
                runs(desktop)
            ),
        );
        super::plan(self.dir.path(), gh.to_str().unwrap(), named)
            .await
            .unwrap()
    }
}

/// A job of rust.yml that `pick` neither asks for nor is said to pass over fails here.
#[test]
fn every_job_of_the_rust_workflow_is_judged_or_said_not_to_be() {
    let text = include_str!("../../.github/workflows/rust.yml");
    let (_, jobs) = text.split_once("\njobs:\n").unwrap();
    let mut said: Vec<&str> = jobs
        .lines()
        .filter_map(|l| l.strip_prefix("  ")?.strip_suffix(':'))
        .filter(|l| !l.starts_with([' ', '#']))
        .collect();
    // Why a release stands on none of these:
    let others = [
        "publish",       // it needs the Mac job, which is asked for by itself
        "prune-caches",  // cleans up
        "linux-program", // publishes what `binary` built, after the checks asked for here
    ];
    let mut judged = [&LINUX[..], &MAC, &MAC_PARTS, &others].concat();
    said.sort_unstable();
    judged.sort_unstable();
    assert_eq!(said, judged);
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
    let red_mac = f.commit("src/a.rs", "4");

    let rust = [
        (red_mac.as_str(), "mac failure"),
        (red.as_str(), "failure"),
        (green.as_str(), "success"),
        (old_workflow.as_str(), "success"),
    ];
    let r = f.plan(&rust, &[]).await.unwrap();
    assert_eq!(
        (r.commit.as_str(), r.version.as_str()),
        (green.as_str(), "0.1.2")
    );
    // A Mac job that was thrown out says nothing about the commit: the release tests it.
    let thrown_out = [(red_mac.as_str(), "mac cancelled")];
    assert_eq!(f.plan(&thrown_out, &[]).await.unwrap().commit, red_mac);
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
async fn a_named_commit_is_released_only_with_every_check_and_the_mac() {
    let f = Fleet {
        dir: tempfile::tempdir().unwrap(),
    };
    f.git(&["init", "-q"]);
    std::fs::write(f.dir.path().join("Cargo.toml"), manifest("0.1.1")).unwrap();
    let before = f.commit(".github/workflows/a.yml", "1");
    let released = f.commit("src/a.rs", "1");
    f.git(&["tag", "0.1.1"]);
    let docs = f.commit("docs/x.md", "1");
    let old_workflow = f.commit("src/a.rs", "2");
    f.commit(".github/workflows/a.yml", "2");
    let green = f.commit("src/a.rs", "3");
    let newer = f.commit("src/a.rs", "4");
    let rust = [
        (newer.as_str(), "success"),
        (green.as_str(), "success"),
        (old_workflow.as_str(), "success"),
        (docs.as_str(), "success"),
    ];
    // Not the newest: the one that was named.
    let r = f.plan_of(Some(&green), &rust, &[]).await.unwrap();
    assert_eq!((r.commit, r.version.as_str()), (green.clone(), "0.1.2"));
    let off = "0".repeat(40);
    for (commit, why) in [
        (&green[..12], "not a commit of 40 hex"),
        (&off, "not a commit of main"),
        (&before, "not after the last release"),
        (&released, "not after the last release"),
        (&old_workflow, "has to wait"),
    ] {
        let said = f.plan_of(Some(commit), &rust, &[]).await.unwrap_err();
        assert!(said.contains(why), "{commit}: {said}");
    }
    for (how, why) in [
        ("failure", "not passed in rust.yml: web-shard"),
        ("mac failure", "not passed in rust.yml: build-macos"),
        ("mac cancelled", "not passed in rust.yml: build-macos"),
    ] {
        let rust = [(green.as_str(), how)];
        let said = f.plan_of(Some(&green), &rust, &[]).await.unwrap_err();
        assert!(said.contains(why), "{how}: {said}");
    }
    let said = f.plan_of(Some(&green), &[], &[]).await.unwrap_err();
    assert!(said.contains("no run of rust.yml"), "{said}");
    let said = f
        .plan_of(Some(&green), &rust, &[(&green, "")])
        .await
        .unwrap_err();
    assert!(said.contains("desktop run has not passed"), "{said}");
}
