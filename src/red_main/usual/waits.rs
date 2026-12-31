//! #3173: jobs that wait for a machine [`LONGER`] more than usual. One word for each kind of
//! machine and owner on GitHub, however many pull requests wait, and one at its end to whoever
//! heard the beginning. A job that its `concurrency` group holds waits for no machine, and
//! GitHub's `created_at` does not tell the two apart, so the look keeps when it first saw a job
//! queued. Kept in `ci-waits.json`, so a restart of the host tells nothing twice.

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

/// A job first seen queued later than this after its creation was held, or nobody looked: its
/// wait counts from then. In doubt too short, never too long.
const PROMPT: chrono::Duration = chrono::Duration::minutes(10);

/// What the looks saw of a job that has no machine yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Sight {
    repo: String,
    /// It was seen held, by its group or for an approval.
    was_held: bool,
    /// When it was first seen in the queue for a machine.
    queued: Option<DateTime<Utc>>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Book {
    told: Vec<Told>,
    /// By the job's id; one that is seen no more has its machine, and is forgotten.
    #[serde(default)]
    seen: BTreeMap<u64, Sight>,
}

impl Book {
    /// Notes the jobs of `live` that have no machine at `now`. Those of an `unread` repository
    /// stay as they were, or their waits would begin anew.
    fn see(&mut self, live: &[Live], unread: &[String], now: DateTime<Utc>) {
        let mut seen = BTreeMap::new();
        for (l, j) in live.iter().flat_map(|l| l.jobs.iter().map(move |j| (l, j))) {
            let is_queued = j["status"] == "queued";
            let is_held = ["pending", "waiting", "requested"].contains(&text(j, "status"));
            let (Some(id), true) = (j["id"].as_u64(), is_queued || is_held) else {
                continue;
            };
            let mut sight = self.seen.remove(&id).unwrap_or_default();
            if is_held {
                (sight.was_held, sight.queued) = (true, None);
            } else {
                sight.queued.get_or_insert(now);
            }
            sight.repo.clone_from(&l.repo);
            seen.insert(id, sight);
        }
        self.seen
            .retain(|_, s| unread.iter().any(|r| r.eq_ignore_ascii_case(&s.repo)));
        self.seen.append(&mut seen);
    }

    /// Since when `job`, which is queued, waits for a machine.
    fn since(&self, job: &Value) -> Option<DateTime<Utc>> {
        let created = DateTime::parse_from_rfc3339(text(job, "created_at")).ok()?;
        let created = created.with_timezone(&Utc);
        let sight = self.seen.get(&job["id"].as_u64()?)?;
        let first = sight.queued?;
        let is_prompt = !sight.was_held && first - created <= PROMPT;
        Some(if is_prompt { created } else { first })
    }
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

fn queues<'a>(
    book: &Book,
    live: &'a [Live],
    now: DateTime<Utc>,
) -> BTreeMap<(String, BTreeSet<String>), Queue<'a>> {
    let mut out: BTreeMap<_, Queue<'a>> = BTreeMap::new();
    for l in live {
        for j in &l.jobs {
            let (waits, works) = (j["status"] == "queued", j["status"] == "in_progress");
            let labels = labels(j);
            if !(waits || works) || labels.is_empty() {
                continue;
            }
            let q = out.entry((owner(&l.repo), labels)).or_insert(Queue {
                jobs: Vec::new(),
                is_taken: false,
            });
            q.is_taken |= works;
            if let Some(since) = book.since(j).filter(|_| waits) {
                q.jobs.push(((now - since).num_seconds(), l, j));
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
    book.see(live, unread, now);
    let queues = queues(book, live, now);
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

    /// A look `minutes` after [`now`], with the book as read from the disk.
    async fn at(minutes: i64, of: (&Gh, &Usual), book: &mut Book, live: &[Live]) -> Vec<MsgSent> {
        at_unread(minutes, of, book, live, &[]).await
    }

    async fn at_unread(
        minutes: i64,
        (gh, usual): (&Gh, &Usual),
        book: &mut Book,
        live: &[Live],
        unread: &[String],
    ) -> Vec<MsgSent> {
        *book = serde_json::from_slice(&serde_json::to_vec(book).unwrap()).unwrap();
        let bin = gh.0.path().join("gh").display().to_string();
        let who = |repo: &str| Some(format!("lead of {repo}"));
        let now = now() + chrono::Duration::minutes(minutes);
        look(&bin, usual, book, live, unread, now, &who).await
    }

    /// A look at [`now`], where each job was seen in the queue from its creation on.
    async fn ask(
        gh: &Gh,
        usual: &Usual,
        book: &mut Book,
        live: &[Live],
        unread: &[String],
    ) -> Vec<MsgSent> {
        *book = serde_json::from_slice(&serde_json::to_vec(book).unwrap()).unwrap();
        for (l, j) in live.iter().flat_map(|l| l.jobs.iter().map(move |j| (l, j))) {
            let created = text(j, "created_at").parse().unwrap();
            let sight = Sight {
                repo: l.repo.clone(),
                was_held: false,
                queued: Some(created),
            };
            book.seen.insert(j["id"].as_u64().unwrap(), sight);
        }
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

    /// 31 Dec: main's Linux jobs at 10:42 waited 7 min, the Mac jobs about 08:00 half an hour.
    #[tokio::test]
    async fn the_two_waits_of_31_december_are_none_and_one_word() {
        let gh = Gh::new("10:49:00");
        for (label, usually, waited, words) in [("ubuntu-latest", 6, 7, 0), (MAC, 288, 30, 1)] {
            let usual = usual("o/r", "mac-rest", label, 900, usually);
            let waits = job(1, label, "queued", waited);
            gh.jobs("jobs", std::slice::from_ref(&waits));
            let on = [live("o/r", "main", vec![waits])];
            let sent = ask(&gh, &usual, &mut Book::default(), &on, &[]).await;
            assert_eq!(sent.len(), words, "{label}");
        }
    }

    /// Run 52954703209: `mac-unit` stood behind the older one of its group, `pending`, while
    /// `mac-rest` of the same second had its machine after 20 s. Held 40 min here.
    #[tokio::test]
    async fn a_job_held_by_its_group_waits_for_no_machine() {
        let gh = Gh::new("11:15:51");
        let usual = usual("o/r", "mac-unit", MAC, 1800, 20);
        let of = (&gh, &usual);
        let on = |status: &str| [live("o/r", "main", vec![job(1, MAC, status, 0)])];
        gh.jobs("jobs", &[job(1, MAC, "queued", 0)]);
        let mut book = Book::default();
        for minute in (0..=40).step_by(5) {
            assert_eq!(at(minute, of, &mut book, &on("pending")).await, []);
        }
        // From here on it waits: 20 min and its usual 20 s are not over before minute 66.
        for minute in (45..=65).step_by(5) {
            assert_eq!(
                at(minute, of, &mut book, &on("queued")).await,
                [],
                "{minute}"
            );
        }
        let sent = at(70, of, &mut book, &on("queued")).await;
        assert!(sent[0].text.contains("the longest 25 min"), "{sent:?}");

        // Nobody looked while it was held: its wait begins with the first look.
        let mut book = Book::default();
        assert_eq!(at(41, of, &mut book, &on("queued")).await, []);
        assert_eq!(at(61, of, &mut book, &on("queued")).await, []);
        assert_eq!(at(62, of, &mut book, &on("queued")).await.len(), 1);

        // Never held, and seen at once: from its creation.
        let mut book = Book::default();
        assert_eq!(at(4, of, &mut book, &on("queued")).await, []);
        assert_eq!(at(20, of, &mut book, &on("queued")).await, []);
        assert_eq!(at(21, of, &mut book, &on("queued")).await.len(), 1);
        assert_eq!(at(26, of, &mut book, &[]).await.len(), 1, "its end");
        assert!(book.seen.is_empty());
    }

    /// Told at 30 min, one tick with nothing read, then queued as before: the wait goes on.
    #[tokio::test]
    async fn a_tick_that_could_not_read_begins_no_wait_anew() {
        let gh = Gh::new("11:15:51");
        let usual = usual("o/r", "mac-unit", MAC, 1800, 20);
        let (of, unread) = ((&gh, &usual), ["O/r".to_string()]);
        let on = || [live("o/r", "main", vec![job(1, MAC, "queued", 0)])];
        gh.jobs("jobs", &on()[0].jobs);
        let mut book = Book::default();
        assert_eq!(at(5, of, &mut book, &on()).await, []);
        assert_eq!(at(30, of, &mut book, &on()).await.len(), 1);
        assert_eq!(at_unread(35, of, &mut book, &[], &unread).await, []);
        for minute in [40, 45, 90] {
            assert_eq!(at(minute, of, &mut book, &on()).await, [], "{minute}");
        }
        // Not told yet: the unread tick takes nothing from its wait either.
        let mut book = Book::default();
        assert_eq!(at(5, of, &mut book, &on()).await, []);
        assert_eq!(at_unread(15, of, &mut book, &[], &unread).await, []);
        let sent = at(21, of, &mut book, &on()).await;
        assert!(sent[0].text.contains("the longest 21 min"), "{sent:?}");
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
