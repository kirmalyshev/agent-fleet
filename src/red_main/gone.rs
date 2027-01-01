//! A notice whose workflow cannot turn it green (#2586): the workflow is gone or disabled by
//! hand, so it is dropped; or GitHub disabled it for inactivity, which is said. Only what the
//! coordinator tells: `agent-fleet merge` reads the runs, and no hold of its moves here. GitHub
//! is asked only of an open notice, and whatever it does not say plainly keeps it.

use super::{Cache, checks, recipients, short, told};
use crate::event::MsgSent;
use crate::forge;
use anyhow::Result;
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
    /// Dismissed by hand, up to this run.
    Dismissed {
        by: String,
        reason: String,
        upto: u64,
    },
    /// It failed again after `dismissed` was dismissed: its notice is back.
    /// `day`: when the scheduled run that failed was made; empty for a branch's.
    Again { dismissed: u64, day: String },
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

/// Takes out of `ci` the notices dismissed by hand, and notes those that failed again since.
pub fn dismiss(s: &crate::state::State, repo: &str, ci: &mut super::Ci) {
    use super::night::What::{Dark, NoStart};
    let dismissed = |workflow: &str| s.dismissal(repo, workflow);
    // Runs in a row that answer nothing are one thing, however many follow: nothing failed again.
    let silent = |n: &super::night::Night| matches!(n.what, Dark | NoStart);
    let upto = |n: &super::night::Night| if silent(n) { n.first_run } else { n.run };
    let red = ci.red.iter();
    let red = red.map(|r| (&r.workflow, r.run, r.first_run, true, "", false));
    let nights = ci.nights.iter();
    let nights = nights.map(|n| {
        let (run, day) = (upto(n), n.day.as_str());
        (&n.workflow, run, n.first_run, false, day, silent(n))
    });
    for (workflow, run, first_run, holds, day, silent) in red.chain(nights) {
        let (run, what) = match dismissed(workflow) {
            None => continue,
            Some(d) if run <= d.run => {
                // A failure and the silence after it are one workflow's: said once.
                if !holds && ci.gone.iter().any(|f| !f.holds && f.workflow == *workflow) {
                    continue;
                }
                let what = What::Dismissed {
                    by: d.by.clone(),
                    reason: d.reason.clone(),
                    upto: d.run,
                };
                // The newest run of a silence moves each night.
                (if silent { d.run } else { run }, what)
            }
            // A streak that began after the dismissed run is told as any new one is.
            Some(d) if silent || first_run > d.run => continue,
            Some(d) => {
                let (dismissed, day) = (d.run, day.to_string());
                (run, What::Again { dismissed, day })
            }
        };
        ci.gone.push(Finding {
            workflow: workflow.clone(),
            run,
            holds,
            what,
        });
    }
    let quiet = |workflow: &str, run| dismissed(workflow).is_some_and(|d| run <= d.run);
    ci.red.retain(|r| !quiet(&r.workflow, r.run));
    ci.nights.retain(|n| !quiet(&n.workflow, upto(n)));
}

fn not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<forge::NotFound>().is_some()
}

/// What stops workflow `id` from turning green; `None`: nothing, it is there.
async fn of(bin: &str, repo: &str, branch: &str, id: u64, cache: &Cache) -> Result<Option<What>> {
    let (state, path) = match forge::workflow(bin, repo, id).await {
        Ok(found) => found,
        Err(e) if not_found(&e) => {
            // A token that lost its rights gets this too, for the repository as well.
            forge::answers_for(bin, repo).await?;
            return Ok(Some(What::Removed {
                path: None,
                sha: None,
            }));
        }
        Err(e) => return Err(e),
    };
    let file = path.strip_prefix(FOLDER).and_then(|p| p.strip_prefix('/'));
    let missing = match file {
        Some(file) => !in_folder(bin, repo, branch)
            .await?
            .iter()
            .any(|n| n == file),
        None => false,
    };
    if state == "deleted" || missing {
        let sha = match file {
            Some(_) => removed_in(bin, repo, branch, id, &path, cache).await,
            None => None,
        };
        let path = Some(path).filter(|p| !p.is_empty());
        return Ok(Some(What::Removed { path, sha }));
    }
    Ok(match state.as_str() {
        "disabled_manually" => Some(What::Disabled),
        "disabled_inactivity" => Some(What::Stopped { id }),
        _ => None,
    })
}

/// The names in [`FOLDER`] at the branch head.
async fn in_folder(bin: &str, repo: &str, branch: &str) -> Result<Vec<String>> {
    match forge::names_in(bin, repo, branch, FOLDER).await {
        Ok(names) => Ok(names),
        // No folder at all, if the token can list the repository's files.
        Err(e) if not_found(&e) => {
            forge::names_in(bin, repo, branch, "").await?;
            Ok(Vec::new())
        }
        Err(e) => Err(e),
    }
}

/// The commit that removed the workflow of `red`, where that ends its hold on merges (#2628):
/// its file is not on the branch, that commit is newer than the newest failed one, and no
/// workflow of the red's name is there. `None` or an Err: it holds as before.
pub(super) async fn removed_after(
    bin: &str,
    repo: &str,
    branch: &str,
    red: &super::Red,
) -> Result<Option<String>> {
    if red.workflow_id == 0 {
        return Ok(None);
    }
    let (_, path) = forge::workflow(bin, repo, red.workflow_id).await?;
    let Some(file) = path.strip_prefix(FOLDER).and_then(|p| p.strip_prefix('/')) else {
        return Ok(None);
    };
    let names = in_folder(bin, repo, branch).await?;
    if names.iter().any(|n| n == file) {
        return Ok(None);
    }
    let yaml = |n: &&String| n.ends_with(".yml") || n.ends_with(".yaml");
    for other in names.iter().filter(yaml) {
        let text = super::workflow_file(bin, repo, branch, other).await?;
        // A name that is not read plainly could be this one.
        match super::filters::plain_name(&text) {
            Some(name) if name != Some(red.workflow.as_str()) => {}
            _ => return Ok(None),
        }
    }
    let Some(by) = forge::last_commit_of(bin, repo, branch, &path).await? else {
        return Ok(None);
    };
    let failed = &red.failed[0];
    Ok((by != *failed && super::contains(bin, repo, &by, failed).await?).then_some(by))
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
        None => forge::last_commit_of(bin, repo, branch, path)
            .await
            .ok()??,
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
            What::Dismissed { by, reason, .. } => (
                format!("notice of {workflow} (run {run}) is dropped"),
                format!(": dismissed by {by}: {reason}"),
            ),
            What::Again { dismissed, day } => (
                // Once for each dismissal, however often it fails after it.
                format!("{workflow} failed again after run {dismissed} was dismissed"),
                format!(": {}", super::night::dated(*run, day)),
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
            format!("scheduled {workflow} does not start on"),
            format!("scheduled {workflow}: no green"),
        ];
        for to in recipients(s, repo) {
            let heard = match what {
                What::Stopped { .. } => true,
                // A night that failed again is said where an older failure was heard of, and none
                // as new as this one.
                What::Again { .. } if !holds => {
                    let nights = super::night::heard(s, spooled, to, &reference, workflow);
                    nights.iter().any(|(w, _)| *w == super::night::What::Failed)
                        && nights.iter().all(|(_, told)| told < run)
                }
                // Only what it covers: a silence told since is not dropped with an old failure.
                What::Dismissed { upto, .. } if !holds => {
                    let nights = super::night::heard(s, spooled, to, &reference, workflow);
                    nights.iter().any(|(_, told)| told <= upto)
                }
                _ => heard_as
                    .iter()
                    .any(|m| told(s, spooled, to, &reference, &[m])),
            };
            if heard && !told(s, spooled, to, &reference, &[&mark]) {
                let still = match what {
                    What::Stopped { .. } | What::Again { .. } => "",
                    What::Removed { .. } if *holds => {
                        "; `agent-fleet merge` lets it pass only where the removal is newer than the failure"
                    }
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
[ "$2" != -H ] || shift 2
case "$2" in
  repos/o/r) f=repo ;;
  */actions/workflows/*) f=workflow ;;
  */contents/.github/workflows/*) f=file ;;
  */contents/.github/workflows*) f=folder ;;
  */compare/*) f=compare ;;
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

    /// What `holding` says of a red of `weekly`, its file gone unless `answers` says otherwise.
    async fn holds(answers: &[(&str, &str)]) -> (usize, Vec<String>) {
        let active = workflow("active");
        let mut all = vec![
            ("workflow", active.as_str()),
            ("folder", "ci.yml\n"),
            ("file", "name: ci\n"),
            ("commits", "0123456789\n"),
            ("compare", "ahead\n"),
        ];
        for (name, says) in answers {
            all.retain(|(n, _)| n != name);
            all.push((name, says));
        }
        let (_dir, gh) = gh(&all);
        let red = super::super::Red {
            workflow: "weekly".into(),
            workflow_id: 7,
            green: None,
            failed: vec!["abcdef0123".into()],
            run: 5,
            first_run: 5,
            jobs: Vec::new(),
            waiting: None,
            unsure: None,
            mac: false,
            state: Default::default(),
        };
        let (holds, said) = super::super::holding(&gh, "o/r", "main", "fff", &[red]).await;
        (holds.len(), said)
    }

    #[tokio::test]
    async fn a_workflow_removed_after_it_failed_holds_no_merge_and_says_by_which_commit() {
        let (held, said) = holds(&[]).await;
        assert_eq!(held, 0, "{said:?}");
        assert_eq!(
            said,
            [
                "goes past the red weekly (run 5): 01234567 removed its workflow file, after the failed abcdef01, and no workflow of that name is on main"
            ]
        );
    }

    #[tokio::test]
    async fn every_other_answer_keeps_the_hold() {
        let server = "!gh: Server Error (HTTP 500)";
        let off = workflow("disabled_manually");
        let cases: [(&str, &[(&str, &str)]); 12] = [
            ("removed before the red run", &[("compare", "behind\n")]),
            ("removed on a side branch", &[("compare", "diverged\n")]),
            (
                "removed by the failed commit",
                &[("commits", "abcdef0123\n")],
            ),
            ("renamed, the name kept", &[("file", "name: weekly\n")]),
            ("a name not read plainly", &[("file", "\"name\": x\n")]),
            (
                "disabled by hand, its file there",
                &[("workflow", &off), ("folder", "weekly.yml\n")],
            ),
            ("no workflow answer", &[("workflow", server)]),
            ("no folder answer", &[("folder", server)]),
            ("no file answer", &[("file", server)]),
            ("no commit answer", &[("commits", server)]),
            ("no comparison", &[("compare", server)]),
            ("no commit found", &[("commits", "")]),
        ];
        for (case, answers) in cases {
            assert_eq!(holds(answers).await.0, 1, "{case}");
        }
    }

    #[test]
    fn a_dismissed_notice_is_quiet_until_a_newer_run_fails() {
        let mut s = crate::state::State::default();
        root(&mut s);
        let by = |id: &str| crate::event::Actor {
            kind: crate::event::ActorKind::Agent,
            id: id.into(),
        };
        let event = |who: &str, run| {
            let data = crate::event::RedDismissed {
                repo: "O/R".into(),
                workflow: "weekly".into(),
                run,
                reason: "runs elsewhere now".into(),
            };
            let body = crate::event::Known::RedDismissed(data);
            crate::event::Envelope::new(by(who), "p", body).into_event()
        };
        let heard = super::super::night::rings(&s, "o/r", "main", &ci().nights, &[]);
        // Nobody but the coordinator and the repository's leads.
        s.apply(&event("agent:h/s/c-1", 5));
        assert!(s.dismissed.is_empty());
        s.apply(&event("agent:h/s/root", 5));
        let mut quiet = ci();
        dismiss(&s, "o/r", &mut quiet);
        assert!(quiet.nights.is_empty());
        let said = rings(&s, "o/r", "main", &quiet.gone, &heard);
        assert_eq!(
            said[0].text,
            "main: notice of weekly (run 5) is dropped: dismissed by agent:h/s/root: runs elsewhere now"
        );
        let mut newer = ci();
        newer.nights[0].run = 6;
        dismiss(&s, "o/r", &mut newer);
        assert_eq!(newer.nights.len(), 1);
        let again = rings(&s, "o/r", "main", &newer.gone, &heard);
        assert_eq!(
            again[0].text,
            "main: weekly failed again after run 5 was dismissed: run 6 of 2026-12-15"
        );
        let told: Vec<MsgSent> = heard.into_iter().chain(again).collect();
        newer.nights[0].run = 7;
        newer.gone.clear();
        dismiss(&s, "o/r", &mut newer);
        assert_eq!(rings(&s, "o/r", "main", &newer.gone, &told), []);
        // Green since the dismissed run: a new streak, told as any new one and not a second time.
        newer.nights[0].first_run = 6;
        newer.gone.clear();
        dismiss(&s, "o/r", &mut newer);
        assert!(newer.gone.is_empty() && newer.nights.len() == 1);
        // An older run's dismissal, late, changes nothing.
        s.apply(&event("agent:h/s/root", 4));
        assert_eq!(s.dismissed["o/r weekly"].run, 5);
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
                first_run: 5,
                jobs: Vec::new(),
                waiting: None,
                unsure: None,
                mac: false,
                state: Default::default(),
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
                day: "2026-12-15".into(),
                first_run: 5,
                sha: "abcdef0123".into(),
                green: None,
                what: super::super::night::What::Failed,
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
