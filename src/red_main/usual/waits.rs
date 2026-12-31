//! #3173: jobs that wait for a machine [`LONGER`] more than usual. One word for each kind of
//! machine and owner on GitHub, however many pull requests wait, and one at its end to whoever
//! heard the beginning. Kept in `ci-waits.json`, so a restart of the host tells nothing twice.

use super::*;
use crate::red_main::silent::Live;

const LONGER: i64 = 20 * 60;

/// A long wait that was told and goes on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Told {
    owner: String,
    labels: BTreeSet<String>,
    to: String,
    /// The seconds of waiting at which it was due.
    from: i64,
    at: DateTime<Utc>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Book {
    told: Vec<Told>,
}

/// The jobs that wait for one kind of machine, the longest first.
struct Queue<'a> {
    jobs: Vec<(i64, &'a Live, &'a Value)>,
    /// Whether a job works on such a machine now.
    is_taken: bool,
}

fn owner(repo: &str) -> String {
    repo.split('/').next().unwrap_or(repo).to_ascii_lowercase()
}

/// Whether the machine is GitHub's own, by its labels. Any other is somebody's, and may be off.
fn is_githubs(labels: &BTreeSet<String>) -> bool {
    let known = |l: &String| {
        ["ubuntu-", "macos-", "windows-"]
            .iter()
            .any(|p| l.starts_with(p))
    };
    !labels.contains("self-hosted") && labels.iter().any(known)
}

fn queues(live: &[Live], now: DateTime<Utc>) -> BTreeMap<(String, BTreeSet<String>), Queue<'_>> {
    let mut out: BTreeMap<_, Queue<'_>> = BTreeMap::new();
    for l in live {
        for j in &l.jobs {
            let (waits, works) = (j["status"] == "queued", j["status"] == "in_progress");
            let since = DateTime::parse_from_rfc3339(text(j, "created_at"));
            let labels = labels(j);
            let (true, Ok(since), false) = (waits || works, since, labels.is_empty()) else {
                continue;
            };
            let q = out.entry((owner(&l.repo), labels)).or_insert(Queue {
                jobs: Vec::new(),
                is_taken: false,
            });
            q.is_taken |= works;
            if waits {
                let waited = (now - since.with_timezone(&Utc)).num_seconds();
                q.jobs.push((waited, l, j));
            }
        }
    }
    out.values_mut()
        .for_each(|q| q.jobs.sort_by_key(|(waited, ..)| -waited));
    out
}

/// The words owed at `now`. `who` hears of the machines of a repository. `unread` are the
/// repositories whose jobs were not read: of their owner no wait is called over.
pub(super) async fn look(
    gh: &str,
    usual: &Usual,
    book: &mut Book,
    live: &[Live],
    unread: &[String],
    now: DateTime<Utc>,
    who: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Vec<MsgSent> {
    let mut out = Vec::new();
    let queues = queues(live, now);
    book.told.retain(|t| {
        let key = (t.owner.clone(), t.labels.clone());
        let longest = queues.get(&key).and_then(|q| q.jobs.first());
        let longest = longest.map_or(0, |(waited, ..)| *waited);
        if longest * 2 >= t.from || unread.iter().any(|r| owner(r) == t.owner) {
            return true;
        }
        let says = format!(
            "the long wait for {} since {} is over: the longest now {} min",
            named(&t.labels),
            t.at.format("%H:%M UTC"),
            longest / 60
        );
        out.push(checks(&t.to, &reference(&t.owner), says));
        false
    });
    for ((owner, labels), q) in &queues {
        let is_told = |t: &Told| (&t.owner, &t.labels) == (owner, labels);
        let Some((waited, l, job)) = q.jobs.first() else {
            continue;
        };
        if book.told.iter().any(is_told) || *waited < LONGER {
            continue;
        }
        let Some(usually) = usual.waits_for(&l.repo, labels) else {
            eprintln!(
                "agent-fleet: tick: {} waits {} min for {}: no usual wait is known, so nothing is said",
                l.repo,
                waited / 60,
                named(labels)
            );
            continue;
        };
        if *waited < usually + LONGER || !still_waits(gh, l, job).await {
            continue;
        }
        let Some(to) = who(&l.repo) else {
            continue;
        };
        let of = |l: &Live| (l.repo.clone(), text(&l.run, "head_branch").to_string());
        let branches: BTreeSet<_> = q.jobs.iter().map(|(_, l, _)| of(l)).collect();
        let (jobs, on) = (q.jobs.len(), branches.len());
        let mut says = format!(
            "{jobs} job{} of {on} branch{} for {}, the longest {} min, usually {}. ",
            if jobs == 1 { "" } else { "s" },
            if on == 1 { " waits" } else { "es wait" },
            named(labels),
            waited / 60,
            usually / 60
        );
        says.push_str(&if is_githubs(labels) || q.is_taken {
            "Nothing to start again".to_string()
        } else {
            format!(
                "No machine with the labels {} has taken a job for {} min; it may be off",
                named(labels),
                waited / 60
            )
        });
        out.push(checks(&to, &reference(owner), says));
        book.told.push(Told {
            owner: owner.clone(),
            labels: labels.clone(),
            to,
            from: usually + LONGER,
            at: now,
        });
    }
    out
}

fn named(labels: &BTreeSet<String>) -> String {
    let all: Vec<&str> = labels.iter().map(String::as_str).collect();
    format!("`{}`", all.join("`, `"))
}

fn reference(owner: &str) -> String {
    format!("{owner}@machines")
}

/// Once more, right before the tell: the run may have been cancelled or replaced meanwhile.
async fn still_waits(gh: &str, l: &Live, job: &Value) -> bool {
    let run = l.run["id"].as_u64().unwrap_or_default();
    let Ok(jobs) = crate::forge::run_jobs(gh, &l.repo, run).await else {
        return false;
    };
    let same = |j: &&Value| j["id"] == job["id"];
    let now = listed(&jobs).and_then(|all| all.iter().find(same));
    now.is_some_and(|j| j["status"] == "queued")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::usual;
    use super::*;
    use crate::red_main::silent::Of;
    use crate::red_main::silent::tests::Gh;

    const MAC: &str = "macos-26-intel";

    fn now() -> DateTime<Utc> {
        "2026-12-30T21:35:00Z".parse().unwrap()
    }

    fn job(id: u64, label: &str, status: &str, minutes: i64) -> Value {
        let since = now() - chrono::Duration::minutes(minutes);
        json!({"id": id, "name": "mac-rest", "status": status, "labels": [label],
               "created_at": since.to_rfc3339()})
    }

    fn live(repo: &str, branch: &str, jobs: Vec<Value>) -> Live {
        Live {
            repo: repo.into(),
            of: Of::Branch("main".into()),
            run: json!({"id": 7, "head_branch": branch}),
            jobs,
        }
    }

    async fn ask(
        gh: &Gh,
        usual: &Usual,
        book: &mut Book,
        live: &[Live],
        unread: &[String],
    ) -> Vec<MsgSent> {
        *book = serde_json::from_slice(&serde_json::to_vec(book).unwrap()).unwrap();
        let bin = gh.0.path().join("gh").display().to_string();
        let who = |repo: &str| Some(format!("lead of {repo}"));
        look(&bin, usual, book, live, unread, now(), &who).await
    }

    /// The Mac jam of 30 Dec: 11 jobs, the longest 80 min at its height.
    #[tokio::test]
    async fn a_full_queue_is_one_word_and_its_end_goes_to_who_heard_it() {
        let (gh, mut book) = (Gh::new("21:35:00"), Book::default());
        let usual = usual("o/r", "mac-rest", MAC, 900, 6 * 60);
        let jam = |longest: i64| {
            let jobs = |from: u64, n: u64| {
                let of = |i| job(i, MAC, "queued", longest - i as i64);
                (from..from + n).map(of).collect::<Vec<_>>()
            };
            [
                live("o/r", "main", jobs(0, 4)),
                live("o/r", "a", jobs(4, 4)),
                live("O/other", "a", jobs(8, 3)),
            ]
        };
        gh.jobs("jobs", &[job(0, MAC, "queued", 30)]);
        assert_eq!(ask(&gh, &usual, &mut book, &jam(25), &[]).await, []);
        let sent = ask(&gh, &usual, &mut book, &jam(26), &[]).await;
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (&*sent[0].to, &*sent[0].reference),
            ("lead of o/r", "o@machines")
        );
        assert_eq!(
            sent[0].text,
            "11 jobs of 3 branches wait for `macos-26-intel`, the longest 26 min, usually 6. Nothing to start again"
        );
        assert_eq!(ask(&gh, &usual, &mut book, &jam(80), &[]).await, []);
        assert_eq!(
            ask(&gh, &usual, &mut book, &jam(13), &[]).await,
            [],
            "not under half"
        );
        let unread = ["o/other".to_string()];
        assert_eq!(
            ask(&gh, &usual, &mut book, &[], &unread).await,
            [],
            "not known"
        );
        let sent = ask(&gh, &usual, &mut book, &jam(12), &[]).await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, "lead of o/r");
        assert_eq!(
            sent[0].text,
            "the long wait for `macos-26-intel` since 21:35 UTC is over: the longest now 12 min"
        );
        assert_eq!(ask(&gh, &usual, &mut book, &jam(12), &[]).await, []);
    }

    /// 31 Dec: main's Linux jobs at 10:42, and the Mac jobs about 08:00.
    #[tokio::test]
    async fn the_two_waits_of_31_december_are_none() {
        let gh = Gh::new("10:49:00");
        for (label, usually, waited) in [("ubuntu-latest", 6, 7), (MAC, 690, 30)] {
            let usual = usual("o/r", "mac-rest", label, 900, usually);
            let on = [live("o/r", "main", vec![job(1, label, "queued", waited)])];
            assert_eq!(ask(&gh, &usual, &mut Book::default(), &on, &[]).await, []);
        }
        assert_eq!(gh.calls("runs/"), 0);
    }

    #[tokio::test]
    async fn a_run_cancelled_or_begun_meanwhile_and_no_usual_wait_say_nothing() {
        let (gh, mut book) = (Gh::new("21:35:00"), Book::default());
        let on = [live("o/r", "main", vec![job(1, MAC, "queued", 90)])];
        let known = usual("o/r", "mac-rest", MAC, 900, 60);
        for status in ["completed", "in_progress"] {
            gh.jobs("jobs", &[job(1, MAC, status, 90)]);
            assert_eq!(ask(&gh, &known, &mut book, &on, &[]).await, [], "{status}");
        }
        gh.jobs("jobs", &[job(1, MAC, "queued", 90)]);
        let other = usual("o/r", "mac-rest", "ubuntu-latest", 900, 60);
        assert_eq!(ask(&gh, &other, &mut book, &on, &[]).await, []);
        assert_eq!(ask(&gh, &known, &mut book, &on, &[]).await.len(), 1);
    }

    #[tokio::test]
    async fn a_machine_of_ones_own_may_be_off_unless_it_works() {
        let gh = Gh::new("21:35:00");
        let usual = usual("o/r", "mac-rest", "our-mac", 900, 60);
        let waits = job(1, "our-mac", "queued", 40);
        gh.jobs("jobs", std::slice::from_ref(&waits));
        let off = [live("o/r", "main", vec![waits.clone()])];
        let sent = ask(&gh, &usual, &mut Book::default(), &off, &[]).await;
        assert_eq!(
            sent[0].text,
            "1 job of 1 branch waits for `our-mac`, the longest 40 min, usually 1. No machine with the labels `our-mac` has taken a job for 40 min; it may be off"
        );
        let busy = [live(
            "o/r",
            "main",
            vec![waits, job(2, "our-mac", "in_progress", 50)],
        )];
        let sent = ask(&gh, &usual, &mut Book::default(), &busy, &[]).await;
        assert!(sent[0].text.ends_with("Nothing to start again"));
        let set = |l: &[&str]| l.iter().map(|l| l.to_string()).collect();
        assert!(is_githubs(&set(&["ubuntu-latest"])));
        assert!(!is_githubs(&set(&["self-hosted", "macos-15"])));
    }
}
