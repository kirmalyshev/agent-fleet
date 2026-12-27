//! A notice whose workflow cannot turn it green (#2586): the workflow is gone or disabled by
//! hand, so it is dropped; or GitHub disabled it for inactivity, which is said. Only what the
//! coordinator tells: `agent-fleet merge` reads the runs, and no hold of its moves here. GitHub
//! is asked only of an open notice, and whatever it does not say plainly keeps it.

use super::{Cache, checks, recipients, short, told};
use crate::event::MsgSent;
use crate::forge::github::text;
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;

/// What was found of the workflow of one notice.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub workflow: String,
    /// The failed run the notice is of.
    pub run: u64,
    /// It was a red branch's notice, so `agent-fleet merge` still holds for it.
    pub holds: bool,
    pub what: What,
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    /// Its file, and the last commit that touched it, where one look found them.
    Removed {
        path: Option<String>,
        sha: Option<String>,
    },
    /// Disabled by hand.
    Disabled,
    /// GitHub disabled it for inactivity: its notice stays.
    Stopped { id: u64 },
}

/// The folder GitHub takes a workflow file from. Another path (`dynamic/...`) is GitHub's own.
const FOLDER: &str = ".github/workflows";

/// Takes out of `ci` the notices whose workflow is gone or disabled by hand, and puts what was
/// found into `ci.gone`.
pub(super) async fn look(bin: &str, repo: &str, branch: &str, ci: &mut super::Ci, cache: &Cache) {
    let open = ci.red.iter().map(|r| (r.workflow_id, &r.workflow, r.run));
    let nights = ci.nights.iter();
    let open: Vec<(u64, String, u64)> = open
        .chain(nights.map(|n| (n.workflow_id, &n.workflow, n.run)))
        .map(|(id, workflow, run)| (id, workflow.clone(), run))
        .collect();
    let mut seen = BTreeMap::new();
    for (id, workflow, run) in open {
        if id == 0 || seen.contains_key(&id) {
            continue;
        }
        let what = of(bin, repo, branch, id, cache).await;
        let what = what.unwrap_or_else(|e| {
            ci.unread.push(format!(
                "{workflow}: whether the workflow is still there was not read, so its notice stays: {e:#}"
            ));
            None
        });
        if let Some(what) = &what {
            ci.gone.push(Finding {
                holds: ci.red.iter().any(|r| r.workflow_id == id),
                workflow,
                run,
                what: what.clone(),
            });
        }
        seen.insert(id, what);
    }
    let kept = |id: &u64| matches!(seen.get(id), None | Some(None | Some(What::Stopped { .. })));
    ci.red.retain(|r| kept(&r.workflow_id));
    ci.nights.retain(|n| kept(&n.workflow_id));
}

fn not_found(e: &anyhow::Error) -> bool {
    format!("{e:#}").contains("(HTTP 404)")
}

/// What stops workflow `id` from turning green; `None`: nothing, it is there.
async fn of(bin: &str, repo: &str, branch: &str, id: u64, cache: &Cache) -> Result<Option<What>> {
    let at = format!("repos/{repo}/actions/workflows/{id}");
    let v: Value = match text(bin, &["api", &at]).await {
        Ok(out) => serde_json::from_str(&out).context("gh api: bad JSON")?,
        Err(e) if not_found(&e) => {
            // A token that lost its rights gets this too, for the repository as well.
            text(bin, &["api", &format!("repos/{repo}"), "--jq", ".id"]).await?;
            return Ok(Some(What::Removed {
                path: None,
                sha: None,
            }));
        }
        Err(e) => return Err(e),
    };
    let state = v["state"].as_str().context("the workflow has no state")?;
    let path = v["path"].as_str().unwrap_or_default();
    let file = path.strip_prefix(FOLDER).and_then(|p| p.strip_prefix('/'));
    let missing = match file {
        Some(file) => !in_folder(bin, repo, branch, file).await?,
        None => false,
    };
    if state == "deleted" || missing {
        let sha = match file {
            Some(_) => removed_in(bin, repo, branch, id, path, cache).await,
            None => None,
        };
        let path = (!path.is_empty()).then(|| path.to_string());
        return Ok(Some(What::Removed { path, sha }));
    }
    Ok(match state {
        "disabled_manually" => Some(What::Disabled),
        "disabled_inactivity" => Some(What::Stopped { id }),
        _ => None,
    })
}

/// Whether the branch head has `name` in [`FOLDER`].
async fn in_folder(bin: &str, repo: &str, branch: &str, name: &str) -> Result<bool> {
    let branch = crate::merge::enc(branch);
    let at = format!("repos/{repo}/contents/{FOLDER}?ref={branch}");
    match text(bin, &["api", &at, "--jq", ".[].name"]).await {
        Ok(out) => Ok(out.lines().any(|l| l == name)),
        // No folder at all, if the token can list the repository's files.
        Err(e) if not_found(&e) => {
            let root = format!("repos/{repo}/contents?ref={branch}");
            text(bin, &["api", &root, "--jq", ".[].name"]).await?;
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// The last commit of the branch that touched `path`, which is not there now: the one that
/// removed it. Kept once found; `None` when not found, which changes nothing but the words.
async fn removed_in(
    bin: &str,
    repo: &str,
    branch: &str,
    id: u64,
    path: &str,
    cache: &Cache,
) -> Option<String> {
    let key = format!("removed {repo} {id}");
    let found = match cache.old.get(&key) {
        Some(v) => v.as_str()?.to_string(),
        None => {
            let (path, branch) = (crate::merge::enc(path), crate::merge::enc(branch));
            let at = format!("repos/{repo}/commits?path={path}&sha={branch}&per_page=1");
            let out = text(bin, &["api", &at, "--jq", ".[0].sha // empty"])
                .await
                .ok()?;
            Some(out.trim().to_string()).filter(|s| !s.is_empty())?
        }
    };
    cache.used.lock().unwrap().insert(key, found.clone().into());
    Some(found)
}

/// One tell for each finding: of a dropped notice to whom had heard of it, of a stopped check to
/// the root and the repository's up leads.
pub fn rings(
    s: &crate::state::State,
    repo: &str,
    branch: &str,
    found: &[Finding],
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let reference = format!("{repo}@{branch}");
    let mut out = Vec::new();
    for Finding {
        workflow,
        run,
        holds,
        what,
    } in found
    {
        let (mark, rest) = match what {
            What::Stopped { id } => (
                format!("{workflow} (run {run}) has silently stopped"),
                format!(
                    ": GitHub disabled its workflow for inactivity, so its red stays; `gh workflow enable {id} -R {repo}`"
                ),
            ),
            What::Disabled => (
                format!("notice of {workflow} (run {run}) is dropped"),
                ": its workflow is disabled by hand".to_string(),
            ),
            What::Removed { path, sha } => {
                let path = path.as_ref().map(|p| format!(" `{p}`"));
                let sha = sha.as_ref().map(|s| format!(" in {}", short(s)));
                (
                    format!("notice of {workflow} (run {run}) is dropped"),
                    format!(
                        ": workflow{} was removed{}",
                        path.unwrap_or_default(),
                        sha.unwrap_or_default()
                    ),
                )
            }
        };
        // The words each notice is told with: `Red::says` and `night::rings`.
        let heard_as = [
            format!(" {workflow} failed at "),
            format!("scheduled {workflow} failed on"),
            format!("scheduled {workflow}: no green"),
        ];
        for to in recipients(s, repo) {
            let heard = matches!(what, What::Stopped { .. })
                || heard_as
                    .iter()
                    .any(|m| told(s, spooled, to, &reference, &[m]));
            if heard && !told(s, spooled, to, &reference, &[&mark]) {
                let still = match what {
                    What::Stopped { .. } => "",
                    _ if *holds => "; `agent-fleet merge` still holds for it, as before",
                    _ => "",
                };
                out.push(checks(
                    to,
                    &reference,
                    format!("{branch}: {mark}{rest}{still}"),
                ));
            }
        }
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// `gh` that answers each path from the file of that name: its text, or, for a file that
    /// begins with `!`, that line on stderr and a failure. No file: no answer.
    fn gh(answers: &[(&str, &str)]) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        for (name, says) in answers {
            std::fs::write(dir.path().join(name), says).unwrap();
        }
        let at = dir.path().display();
        let gh = dir.path().join("gh");
        crate::write_script(
            &gh,
            &format!(
                r#"#!/bin/sh
case "$2" in
  repos/o/r) f=repo ;;
  */actions/workflows/*) f=workflow ;;
  */contents/.github/workflows*) f=folder ;;
  */contents\?*) f=root ;;
  */commits\?*) f=commits; echo . >> {at}/asked_commits ;;
esac
[ -f {at}/$f ] || exit 1
case "$(head -c1 {at}/$f)" in
  !) cat {at}/$f >&2; exit 1 ;;
  *) cat {at}/$f ;;
esac
"#
            ),
        );
        let gh = gh.to_str().unwrap().to_string();
        (dir, gh)
    }

    async fn found(answers: &[(&str, &str)]) -> Result<Option<What>> {
        let (_dir, gh) = gh(answers);
        of(&gh, "o/r", "main", 7, &Cache::default()).await
    }

    fn workflow(state: &str) -> String {
        format!(r#"{{"state":"{state}","path":".github/workflows/weekly.yml"}}"#)
    }

    const GONE: &str = "!gh: Not Found (HTTP 404)";
    const PATH: &str = ".github/workflows/weekly.yml";

    #[tokio::test]
    async fn a_workflow_that_github_plainly_says_is_gone_or_off_is_found_so() {
        let removed = |path: Option<&str>, sha: Option<&str>| {
            Some(What::Removed {
                path: path.map(String::from),
                sha: sha.map(String::from),
            })
        };
        let active = workflow("active");
        let there = [("workflow", active.as_str()), ("folder", "weekly.yml\n")];
        assert_eq!(found(&there).await.unwrap(), None);
        // The file is not in the branch head, or the whole folder is not.
        let out = [
            ("workflow", active.as_str()),
            ("folder", "ci.yml\n"),
            ("commits", "abc\n"),
        ];
        assert_eq!(found(&out).await.unwrap(), removed(Some(PATH), Some("abc")));
        let no_folder = [
            ("workflow", active.as_str()),
            ("folder", GONE),
            ("root", "src\n"),
        ];
        assert_eq!(
            found(&no_folder).await.unwrap(),
            removed(Some(PATH), None),
            "no commit found"
        );
        // GitHub says it itself.
        let deleted = workflow("deleted");
        let said = [("workflow", deleted.as_str()), ("folder", "weekly.yml\n")];
        assert_eq!(found(&said).await.unwrap(), removed(Some(PATH), None));
        let unknown = [("workflow", GONE), ("repo", "1\n")];
        assert_eq!(found(&unknown).await.unwrap(), removed(None, None));
        for (state, what) in [
            ("disabled_manually", What::Disabled),
            ("disabled_inactivity", What::Stopped { id: 7 }),
        ] {
            let off = workflow(state);
            let answers = [("workflow", off.as_str()), ("folder", "weekly.yml\n")];
            assert_eq!(found(&answers).await.unwrap(), Some(what), "{state}");
        }
    }

    #[tokio::test]
    async fn what_github_does_not_say_plainly_keeps_the_notice() {
        let active = workflow("active");
        let limit = "!gh: API rate limit exceeded (HTTP 403)";
        let server = "!gh: Server Error (HTTP 500)";
        let cases: [(&str, &[(&str, &str)]); 7] = [
            ("no answer", &[]),
            ("an error", &[("workflow", server)]),
            ("a rate limit", &[("workflow", limit)]),
            (
                "a token without rights",
                &[("workflow", GONE), ("repo", GONE)],
            ),
            (
                "the folder is refused",
                &[("workflow", &active), ("folder", limit)],
            ),
            (
                "no right to any file",
                &[("workflow", &active), ("folder", GONE), ("root", GONE)],
            ),
            ("no state", &[("workflow", "{}")]),
        ];
        for (case, answers) in cases {
            assert!(found(answers).await.is_err(), "{case}");
        }
    }

    #[tokio::test]
    async fn a_dropped_red_says_that_it_still_holds_merges() {
        let off = workflow("disabled_manually");
        let (_dir, gh) = gh(&[("workflow", &off), ("folder", "weekly.yml\n")]);
        let mut ci = super::super::Ci {
            red: vec![super::super::Red {
                workflow: "weekly".into(),
                workflow_id: 7,
                green: None,
                failed: vec!["abcdef0123".into()],
                run: 5,
                jobs: Vec::new(),
                waiting: None,
                unsure: None,
            }],
            ..Default::default()
        };
        let mut s = crate::state::State::default();
        root(&mut s);
        let heard = super::super::rings(&s, "o/r", "main", &ci.red, &[]);
        look(&gh, "o/r", "main", &mut ci, &Cache::default()).await;
        assert!(ci.red.is_empty());
        let said = rings(&s, "o/r", "main", &ci.gone, &heard);
        assert_eq!(
            said[0].text,
            "main: notice of weekly (run 5) is dropped: its workflow is disabled by hand; `agent-fleet merge` still holds for it, as before"
        );
    }

    fn root(s: &mut crate::state::State) {
        let id = "agent:h/s/root";
        let up = serde_json::json!({"agent": id, "host": "host:h", "state": "idle"});
        let role = serde_json::json!({"agent": id, "level": "root-coordinator"});
        for body in [
            crate::event::Known::AgentUp(serde_json::from_value(up).unwrap()),
            crate::event::Known::AgentRole(serde_json::from_value(role).unwrap()),
        ] {
            let by = crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: id.into(),
            };
            s.apply(&crate::event::Envelope::new(by, "p", body).into_event());
        }
    }

    fn ci() -> super::super::Ci {
        super::super::Ci {
            nights: vec![super::super::night::Night {
                workflow: "weekly".into(),
                workflow_id: 7,
                run: 5,
                sha: "abcdef0123".into(),
                green: None,
                failed: true,
            }],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_dropped_notice_is_said_once_and_its_commit_asked_once() {
        let active = workflow("active");
        let (dir, gh) = gh(&[
            ("workflow", &active),
            ("folder", ""),
            ("commits", "0123456789\n"),
        ]);
        let file = dir.path().join("cache.json");
        let mut s = crate::state::State::default();
        root(&mut s);
        let heard = super::super::night::rings(&s, "o/r", "main", &ci().nights, &[]);
        let mut said = Vec::new();
        for _ in 0..2 {
            let cache = Cache::load(&file);
            let mut ci = ci();
            look(&gh, "o/r", "main", &mut ci, &cache).await;
            cache.save(&file).unwrap();
            assert!(ci.nights.is_empty() && ci.unread.is_empty());
            // Nobody heard of the red: nothing to take back.
            assert_eq!(rings(&s, "o/r", "main", &ci.gone, &[]), []);
            said = rings(&s, "o/r", "main", &ci.gone, &heard);
        }
        assert_eq!(
            said[0].text,
            "main: notice of weekly (run 5) is dropped: workflow `.github/workflows/weekly.yml` was removed in 01234567"
        );
        let told: Vec<MsgSent> = heard.into_iter().chain(said).collect();
        let cache = Cache::load(&file);
        let mut ci = ci();
        look(&gh, "o/r", "main", &mut ci, &cache).await;
        assert_eq!(rings(&s, "o/r", "main", &ci.gone, &told), []);
        let asked = std::fs::read_to_string(dir.path().join("asked_commits")).unwrap();
        assert_eq!(asked.lines().count(), 1);
    }

    #[tokio::test]
    async fn a_stopped_check_and_an_unread_one_keep_their_notice() {
        let off = workflow("disabled_inactivity");
        let (_dir, gh) = gh(&[("workflow", &off), ("folder", "weekly.yml\n")]);
        let mut ci = ci();
        look(&gh, "o/r", "main", &mut ci, &Cache::default()).await;
        assert_eq!((ci.nights.len(), ci.gone.len()), (1, 1));
        let (_dir, gh) = self::gh(&[]);
        let mut ci = self::ci();
        look(&gh, "o/r", "main", &mut ci, &Cache::default()).await;
        assert_eq!((ci.nights.len(), ci.gone.len(), ci.unread.len()), (1, 0, 1));
    }
}
