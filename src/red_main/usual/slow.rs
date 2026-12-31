//! #3173: a running job that takes twice its usual time and 5 minutes more, told once for each
//! attempt. Only where the step it is in has no known limit: with one, [`silent`] tells that the
//! machine is gone, and one loss has one voice. It ends and starts nothing: a test may really hang.
//!
//! A job whose times spread widely by nature would be told each day. So once it was told at
//! [`GREENS`] heads and each ended green, nothing is said of it for [`QUIET`].

use super::*;
use crate::red_main::silent::Live;

const MORE: i64 = 5 * 60;
const GREENS: usize = 3;
const QUIET: chrono::Duration = chrono::Duration::days(7);
/// A told job of which GitHub gives no end is forgotten after this.
const KEPT: chrono::Duration = chrono::Duration::days(30);

/// A job that was told.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Told {
    repo: String,
    workflow: String,
    job: String,
    head: String,
    run: u64,
    attempt: u64,
    at: DateTime<Utc>,
    /// It ended green, and is kept to be counted. One that ended otherwise is dropped.
    is_green: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Quiet {
    repo: String,
    workflow: String,
    job: String,
    until: DateTime<Utc>,
}

/// What was told, in `ci-slow.json`.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Book {
    told: Vec<Told>,
    quiet: Vec<Quiet>,
}

impl Told {
    fn is_job(&self, repo: &str, workflow: &str, job: &str) -> bool {
        self.repo.eq_ignore_ascii_case(repo) && (&*self.workflow, &*self.job) == (workflow, job)
    }
}

/// What finds the tell again: it is sent once for each attempt.
pub(in crate::red_main) fn mark(run: u64, job: &str, attempt: u64) -> String {
    format!("run {run} job `{job}` (attempt {attempt}) is slower than usual")
}

/// Whether anyone has the tell with `mark`.
fn is_told(s: &State, spooled: &[MsgSent], reference: &str, mark: &str) -> bool {
    let mut to = s.agents.keys();
    to.any(|to| told(s, spooled, to, reference, &[mark]))
}

/// Whether anyone was told that this job of `run` is slow, at any attempt.
pub(in crate::red_main) fn was_told(
    s: &State,
    spooled: &[MsgSent],
    reference: &str,
    (run, job): (u64, &str),
) -> bool {
    let (job, slow) = (
        format!("run {run} job `{job}` (attempt "),
        ") is slower than usual",
    );
    let mut to = s.agents.keys();
    to.any(|to| told(s, spooled, to, reference, &[&job, slow]))
}

fn minutes(secs: i64) -> i64 {
    secs / 60
}

/// The jobs of `live` that are slow at `now`, each as a tell; and what `book` then holds.
pub(super) async fn look(
    (gh, cache): (&str, &Cache),
    s: &State,
    usual: &Usual,
    book: &mut Book,
    live: &[Live],
    now: DateTime<Utc>,
    spooled: &[MsgSent],
) -> Vec<MsgSent> {
    let mut out = ends(gh, s, book, live, now).await;
    book.quiet.retain(|q| q.until > now);
    book.told.retain(|t| now - t.at < KEPT);
    for l in live {
        let workflow = text(&l.run, "name");
        for j in l.jobs.iter().filter(|j| j["status"] == "in_progress") {
            let (job, run) = (text(j, "name"), id_of_run(&l.run));
            let attempt = j["run_attempt"].as_u64().unwrap_or(1);
            let Ok(began) = DateTime::parse_from_rfc3339(text(j, "started_at")) else {
                continue;
            };
            let ran = (now - began.with_timezone(&Utc)).num_seconds();
            let Some(usually) = usual.runs_for(&l.repo, workflow, job) else {
                if ran >= 2 * MORE {
                    eprintln!(
                        "agent-fleet: tick: {} run {run} job {job}: no usual time is known, so none is slow",
                        l.repo
                    );
                }
                continue;
            };
            let is_same =
                |t: &Told| t.is_job(&l.repo, workflow, job) && (t.run, t.attempt) == (run, attempt);
            let quiet = |q: &Quiet| {
                q.repo.eq_ignore_ascii_case(&l.repo) && (&*q.workflow, &*q.job) == (workflow, job)
            };
            if ran < (2 * usually).max(usually + MORE)
                || book.told.iter().any(is_same)
                || book.quiet.iter().any(quiet)
            {
                continue;
            }
            let steps = j["steps"].as_array().into_iter().flatten();
            let Some(step) = steps.into_iter().find(|s| s["status"] == "in_progress") else {
                continue;
            };
            let step = text(step, "name");
            let path = text(&l.run, "path").split('@').next().unwrap_or_default();
            let head = text(&l.run, "head_sha");
            let Some(file) = cache.file(gh, &l.repo, path, head).await else {
                eprintln!(
                    "agent-fleet: tick: {} run {run} job {job}: its workflow file was not read, so nothing is said of its time",
                    l.repo
                );
                continue;
            };
            if filters::limit(&file, job, step).is_some() {
                continue;
            }
            let reference = l.of.reference(&l.repo);
            let mark = mark(run, job, attempt);
            let lost = silent::mark(run, job, attempt);
            let is_known = [&mark, &lost]
                .iter()
                .any(|m| is_told(s, spooled, &reference, m));
            // Known from its mail when the file was lost: not told again, only written down.
            if !is_known {
                let says = format!(
                    "{mark}: {} min, usually {}; it is in step `{step}`, which has no limit of its own. It may hang, or its machine is gone. Nothing was ended or started",
                    minutes(ran),
                    minutes(usually)
                );
                let to = l.of.to(s, &l.repo);
                out.extend(to.iter().map(|to| checks(to, &reference, says.clone())));
            }
            book.told.push(Told {
                repo: l.repo.clone(),
                workflow: workflow.to_string(),
                job: job.to_string(),
                head: head.to_string(),
                run,
                attempt,
                at: now,
                is_green: false,
            });
        }
    }
    out
}

/// How each told job ended, and the word that a job is quiet from now on.
async fn ends(
    gh: &str,
    s: &State,
    book: &mut Book,
    live: &[Live],
    now: DateTime<Utc>,
) -> Vec<MsgSent> {
    let mut out = Vec::new();
    let open: Vec<Told> = book.told.iter().filter(|t| !t.is_green).cloned().collect();
    for t in open {
        let of_it = |j: &&Value| {
            text(j, "name") == t.job && j["run_attempt"].as_u64().unwrap_or(1) == t.attempt
        };
        // GitHub lists the newest attempt only.
        let is_later = |j: &Value| j["run_attempt"].as_u64().unwrap_or(1) > t.attempt;
        let same = |l: &&Live| l.repo.eq_ignore_ascii_case(&t.repo) && id_of_run(&l.run) == t.run;
        let jobs: Option<Vec<Value>> = match live.iter().find(same) {
            Some(l) => Some(l.jobs.clone()),
            // The run is over: one more question for each job that was told.
            None => match crate::forge::run_jobs(gh, &t.repo, t.run).await {
                Ok(jobs) => listed(&jobs).cloned(),
                Err(_) => None,
            },
        };
        let Some(jobs) = jobs else {
            continue;
        };
        let is_green = match jobs.iter().find(of_it) {
            Some(j) if j["status"] == "completed" => j["conclusion"] == "success",
            // Started again since: it did not end well.
            None if jobs.iter().any(is_later) => false,
            _ => continue,
        };
        let is_job = |o: &Told| o.is_job(&t.repo, &t.workflow, &t.job);
        if !is_green {
            // The word was right, so the green ones before it are no pattern.
            book.told.retain(|o| *o != t && !(o.is_green && is_job(o)));
            continue;
        }
        let mut own = book.told.iter_mut().filter(|o| **o == t);
        if let Some(own) = own.next() {
            own.is_green = true;
        }
        let greens = book.told.iter().filter(|o| o.is_green && is_job(o));
        let heads: BTreeSet<&str> = greens.map(|o| o.head.as_str()).collect();
        if heads.len() < GREENS {
            continue;
        }
        book.told.retain(|o| !(o.is_green && is_job(o)));
        book.quiet.push(Quiet {
            repo: t.repo.clone(),
            workflow: t.workflow.clone(),
            job: t.job.clone(),
            until: now + QUIET,
        });
        let says = format!(
            "job `{}` of {} was told as slower than usual at {GREENS} heads and ended green each time: nothing is said of its time for {} days",
            t.job,
            t.workflow,
            QUIET.num_days()
        );
        let to = recipients(s, &t.repo);
        out.extend(to.into_iter().map(|to| checks(to, &t.repo, says.clone())));
    }
    out
}

fn id_of_run(run: &Value) -> u64 {
    run["id"].as_u64().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::usual;
    use super::*;
    use crate::red_main::silent::Of;
    use crate::red_main::silent::tests::{FILE, Gh, HEAD, fleet};

    /// `mac-rest`, usually 10 min.
    fn known() -> Usual {
        usual("o/r", "mac-rest", "mac", 600, 60)
    }

    fn now() -> DateTime<Utc> {
        "2026-12-31T09:00:00Z".parse().unwrap()
    }

    /// `mac-rest` in its tests since `ran` seconds, after two hours in the queue.
    fn job(ran: i64, conclusion: &str) -> Value {
        let ago = |secs| (now() - chrono::Duration::seconds(secs)).to_rfc3339();
        let (status, conclusion) = match conclusion {
            "" => ("in_progress", Value::Null),
            c => ("completed", json!(c)),
        };
        json!({"id": 51, "name": "mac-rest", "status": status, "conclusion": conclusion, "run_attempt": 1,
               "created_at": ago(ran + 7200), "started_at": ago(ran),
               "steps": [{"name": "Run tests", "number": 3, "status": status, "started_at": ago(ran)}]})
    }

    fn live(run: u64, head: &str, job: Value) -> Live {
        Live {
            repo: "o/r".into(),
            of: Of::Pr {
                number: 3153,
                branch: "names".into(),
                base: "main".into(),
            },
            run: json!({"id": run, "name": "Rust", "head_sha": head, "path": ".github/workflows/rust.yml"}),
            jobs: vec![job],
        }
    }

    /// Its file gives no step a limit.
    fn unlimited() -> Gh {
        let gh = Gh::new("09:00:00");
        let lines = FILE.lines().filter(|l| !l.contains("timeout-minutes"));
        gh.put("file", &lines.collect::<Vec<_>>().join("\n"));
        gh
    }

    async fn ask(
        gh: &Gh,
        usual: &Usual,
        book: &mut Book,
        live: Live,
        at: DateTime<Utc>,
    ) -> Vec<MsgSent> {
        // From the disk each time, as after a restart.
        *book = serde_json::from_slice(&serde_json::to_vec(book).unwrap()).unwrap();
        let bin = gh.0.path().join("gh").display().to_string();
        let cache = Cache::default();
        look((&bin, &cache), &fleet(), usual, book, &[live], at, &[]).await
    }

    #[tokio::test]
    async fn twice_its_usual_time_is_told_once_to_the_author_and_its_lead() {
        let (gh, usual, mut book) = (unlimited(), known(), Book::default());
        let on = |ran| live(7, HEAD, job(ran, ""));
        assert_eq!(ask(&gh, &usual, &mut book, on(1199), now()).await, []);
        let sent = ask(&gh, &usual, &mut book, on(1200), now()).await;
        let to: Vec<&str> = sent.iter().map(|m| &*m.to).collect();
        assert_eq!(to, ["agent:h/s/w", "agent:h/s/lead"]);
        assert_eq!(sent[0].reference, "o/r#3153");
        assert_eq!(
            sent[0].text,
            "run 7 job `mac-rest` (attempt 1) is slower than usual: 20 min, usually 10; it is in step `Run tests`, which has no limit of its own. It may hang, or its machine is gone. Nothing was ended or started"
        );
        assert_eq!(ask(&gh, &usual, &mut book, on(3000), now()).await, []);
        assert_eq!(gh.calls("POST"), 0);
        // The file was lost, and the tell is still in the mail or the spool.
        let bin = gh.0.path().join("gh").display().to_string();
        let (cache, mut lost, s) = (Cache::default(), Book::default(), fleet());
        let on = [on(3000)];
        let of = (bin.as_str(), &cache);
        let again = look(of, &s, &usual, &mut lost, &on, now(), &sent);
        assert_eq!(again.await, []);
    }

    #[tokio::test]
    async fn each_attempt_is_told_by_itself() {
        let (gh, usual, mut book) = (unlimited(), known(), Book::default());
        for attempt in [1, 2] {
            let mut j = job(1300, "");
            j["run_attempt"] = json!(attempt);
            let sent = ask(&gh, &usual, &mut book, live(7, HEAD, j), now()).await;
            assert_eq!(sent.len(), 2, "{attempt}");
        }
    }

    #[tokio::test]
    async fn a_short_job_has_five_minutes_more() {
        let (gh, mut book) = (unlimited(), Book::default());
        let usual = usual("o/r", "mac-rest", "mac", 60, 0);
        let on = |ran| live(7, HEAD, job(ran, ""));
        assert_eq!(ask(&gh, &usual, &mut book, on(359), now()).await, []);
        assert_eq!(ask(&gh, &usual, &mut book, on(360), now()).await.len(), 2);
    }

    #[tokio::test]
    async fn in_doubt_and_where_the_step_has_a_limit_nothing_is_said() {
        let (gh, mut book) = (unlimited(), Book::default());
        let on = || live(7, HEAD, job(9000, ""));
        let other = usual("o/r", "another", "mac", 600, 60);
        assert_eq!(ask(&gh, &other, &mut book, on(), now()).await, []);
        gh.put("file", FILE);
        assert_eq!(ask(&gh, &known(), &mut book, on(), now()).await, []);
        std::fs::remove_file(gh.0.path().join("file")).unwrap();
        assert_eq!(ask(&gh, &known(), &mut book, on(), now()).await, []);
        assert!(book.told.is_empty());
    }

    #[tokio::test]
    async fn green_at_three_heads_makes_it_quiet_for_a_week_and_a_red_one_counts_anew() {
        let (gh, usual, mut book) = (unlimited(), known(), Book::default());
        let mut said = Vec::new();
        let heads = ["a", "b", "red", "c", "d", "e"];
        for (run, head) in heads.iter().enumerate() {
            let run = run as u64;
            let slow = ask(
                &gh,
                &usual,
                &mut book,
                live(run, head, job(1300, "")),
                now(),
            )
            .await;
            assert_eq!(slow.len(), 2, "{head}");
            let ended = if *head == "red" { "failure" } else { "success" };
            said.push(
                ask(
                    &gh,
                    &usual,
                    &mut book,
                    live(run, head, job(1500, ended)),
                    now(),
                )
                .await,
            );
        }
        let last = said.pop().unwrap();
        assert!(said.iter().all(Vec::is_empty), "{said:?}");
        assert!(
            last[0]
                .text
                .contains("ended green each time: nothing is said of its time for 7 days")
        );
        let slow = || live(9, "f", job(1300, ""));
        let later = |days| now() + chrono::Duration::days(days);
        assert_eq!(ask(&gh, &usual, &mut book, slow(), later(6)).await, []);
        assert_eq!(ask(&gh, &usual, &mut book, slow(), later(8)).await.len(), 2);
    }

    #[tokio::test]
    async fn a_job_started_again_is_not_asked_for_without_end() {
        let (gh, usual, mut book) = (unlimited(), known(), Book::default());
        ask(&gh, &usual, &mut book, live(7, HEAD, job(1300, "")), now()).await;
        let elsewhere = || live(8, "other", job(1, ""));
        // Not read: asked for again.
        gh.put("jobs", "{}");
        ask(&gh, &usual, &mut book, elsewhere(), now()).await;
        assert_eq!((book.told.len(), gh.calls("runs/7/jobs")), (1, 1));
        let mut second = job(1500, "success");
        second["run_attempt"] = json!(2);
        gh.jobs("jobs", &[second]);
        for _ in 0..3 {
            ask(&gh, &usual, &mut book, elsewhere(), now()).await;
        }
        assert_eq!((book.told.len(), gh.calls("runs/7/jobs")), (0, 2));
    }

    #[tokio::test]
    async fn the_end_of_a_run_that_is_over_is_asked_for() {
        let (gh, usual, mut book) = (unlimited(), known(), Book::default());
        ask(&gh, &usual, &mut book, live(7, HEAD, job(1300, "")), now()).await;
        gh.jobs("jobs", &[job(1500, "success")]);
        ask(&gh, &usual, &mut book, live(8, "other", job(1, "")), now()).await;
        assert!(book.told[0].is_green);
        let asked = gh.calls("runs/7/jobs");
        ask(&gh, &usual, &mut book, live(8, "other", job(1, "")), now()).await;
        assert_eq!((asked, gh.calls("runs/7/jobs")), (1, 1));
    }
}
