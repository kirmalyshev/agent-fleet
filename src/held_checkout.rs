//! What keeps a connected checkout behind its default branch (#3062): the processes that work in
//! it, and the machine's record of what holds each checkout, since when, and what was told of it.
//! The host's sweep writes the record, `doctor` on the same machine reads it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::git::Cause;
use crate::platform::Proc;
use crate::scan::{self, Procs};

const FILE: &str = "checkouts-held.json";

/// A cause that went is not told again when it comes back within this, and a checkout held
/// longer than this is `doctor`'s to name.
const DAY: Duration = Duration::hours(24);

/// What tells one sitting shell from another, and from itself once it did anything: its start,
/// and the CPU time of it and of the children it reaped.
type Sign = (
    Option<crate::platform::BootStart>,
    Option<DateTime<Utc>>,
    u64,
);

/// The processes whose working directory is in one checkout, at one moment.
#[derive(Debug, Default)]
pub(crate) struct Look {
    /// Shells at their prompt with nothing running.
    idle: HashMap<u32, Sign>,
    /// Everything else, by name.
    working: BTreeMap<u32, String>,
}

impl Look {
    fn of(procs: &Procs, root: &str, on_terminal: impl Fn(u32) -> bool) -> Self {
        let mut look = Self::default();
        for (&pid, p) in &procs.0 {
            let inside = |cwd: &str| scan::inside(&scan::real(cwd), root);
            if pid == std::process::id() || !p.cwd.as_deref().is_some_and(inside) {
                continue;
            }
            if sits(procs, pid, p) && on_terminal(pid) {
                look.idle
                    .insert(pid, (p.start.clone(), p.started, p.cpu_ms));
            } else {
                look.working.insert(pid, p.name.clone());
            }
        }
        look
    }

    /// The machine's processes now; `None` when they cannot be read.
    pub(crate) async fn now(root: &str) -> Option<Self> {
        let procs = scan::table_wait().await?;
        let root = root.to_string();
        // Off the runtime: the terminal of a process is an `lsof` on a Mac.
        tokio::task::spawn_blocking(move || {
            Self::of(&procs, &root, |pid| {
                crate::platform::terminal_of(pid).is_some()
            })
        })
        .await
        .ok()
    }
}

/// A shell somebody sits in, with nothing running in it: the sweep's rule, and no argument but
/// those of an interactive one. `sh build.sh` has no child either, between two commands.
fn sits(procs: &Procs, pid: u32, p: &Proc) -> bool {
    let words = p.args.as_deref().unwrap_or_default().split_whitespace();
    crate::sweep::idle_shell(procs, pid, &BTreeSet::from([pid]))
        && words
            .skip(1)
            .all(|w| matches!(w, "-i" | "-l" | "--login" | "-il" | "-li"))
}

/// What of `now` holds the checkout. A shell does not when it sat idle in `before` too, and did
/// nothing between the two looks. Processes that cannot be read prove nothing, so they hold it.
pub(crate) fn holds(before: Option<&Look>, now: Option<&Look>) -> Option<(Cause, String)> {
    let Some(now) = now else {
        let why = "what runs in it cannot be read".to_string();
        return Some((Cause::Unreadable, why));
    };
    let sat = |pid: &u32, sign: &Sign| {
        (sign.0.is_some() || sign.1.is_some())
            && before.is_some_and(|b| b.idle.get(pid) == Some(sign))
    };
    let working = now.working.iter().map(|(pid, name)| (*pid, name.as_str()));
    let woke = now.idle.iter().filter(|(pid, sign)| !sat(pid, sign));
    let (pid, name) = working
        .min()
        .or_else(|| woke.map(|(pid, _)| (*pid, "a shell just used")).min())?;
    Some((
        Cause::Process,
        format!("process {pid} ({name}) works in it"),
    ))
}

/// Who can end `cause` and how, for the notice and for `doctor`.
fn who_clears(cause: Cause) -> &'static str {
    match cause {
        Cause::Process => {
            "Whoever runs it clears this, by ending it or leaving the folder; nobody else ends it"
        }
        Cause::Branch => {
            "Whoever works on that branch clears this: put the checkout back on the default \
             branch; its changes may be the only copy, so nobody else removes them"
        }
        Cause::Commits => {
            "Whoever made them clears this: push them on a branch of their own, then put the \
             default branch back to its remote; they may be the only copy, so nobody else \
             removes them"
        }
        Cause::Changes => {
            "Whoever left them clears this: commit them on a branch or take them away; they may \
             be the only copy, so nobody else removes them"
        }
        Cause::Stash => {
            "Whoever left it clears this: commit it on a branch or drop it; it may be the only \
             copy, so nobody else removes it"
        }
        Cause::Stopped => {
            "Whoever began it clears this: finish or abort it; what it holds may be the only \
             copy, so nobody else does"
        }
        Cause::Gate => "It clears itself when the gate ends",
        Cause::Unreadable => "The next sweep looks again by itself",
        Cause::Pull => "The repository's lead clears this, with a pull by hand",
    }
}

/// What holds a checkout now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Hold {
    /// Since when it is held, whatever the cause was then.
    since: DateTime<Utc>,
    cause: Cause,
    why: String,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    /// `None`: not behind at the last look.
    hold: Option<Hold>,
    /// The causes told, each with when it was last seen.
    told: BTreeMap<Cause, DateTime<Utc>>,
}

impl Entry {
    /// Takes in one look that found it held; whether that is to be told.
    fn held(&mut self, cause: Cause, why: &str, now: DateTime<Utc>) -> bool {
        let last = self.hold.as_ref().map(|h| h.cause);
        self.told
            .retain(|c, seen| last == Some(*c) || now - *seen < DAY);
        self.hold = Some(Hold {
            since: self.hold.as_ref().map_or(now, |h| h.since),
            cause,
            why: why.to_string(),
        });
        match self.told.get_mut(&cause) {
            Some(seen) => {
                *seen = now;
                false
            }
            None => true,
        }
    }
}

/// The machine's record, by the checkout's real path. One in another shape, as a binary before
/// #3062 wrote it, reads as nothing told.
#[derive(Debug, Default)]
pub(crate) struct Record {
    file: PathBuf,
    all: BTreeMap<String, Entry>,
}

impl Record {
    pub(crate) fn load(data_dir: &Path) -> Self {
        let file = data_dir.join(FILE);
        let all = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self { file, all }
    }

    fn save(&self) {
        let json = serde_json::to_vec(&self.all).expect("a map of plain values");
        if let Err(e) = std::fs::write(&self.file, json) {
            eprintln!("agent-fleet host: {}: {e}", self.file.display());
        }
    }

    /// `root` is not behind any more.
    pub(crate) fn free(&mut self, root: &str) {
        if let Some(e) = self.all.get_mut(root)
            && e.hold.take().is_some()
        {
            self.save();
        }
    }

    /// `root` is held: the end of the notice to send, `None` when this cause was told.
    pub(crate) fn held(
        &mut self,
        root: &str,
        cause: Cause,
        why: &str,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let tell = self
            .all
            .entry(root.to_string())
            .or_default()
            .held(cause, why, now);
        self.save();
        tell.then(|| {
            format!(
                "{}. This is said once; held for more than a day, it stands in `agent-fleet \
                 doctor` on that host.",
                who_clears(cause)
            )
        })
    }

    /// The notice about `cause` went out.
    pub(crate) fn told(&mut self, root: &str, cause: Cause, now: DateTime<Utc>) {
        if let Some(e) = self.all.get_mut(root) {
            e.told.insert(cause, now);
            self.save();
        }
    }
}

/// What `doctor` says of a hold by a process, from its own look; `why` is the last sweep's.
fn working_now(look: Option<&Look>, why: &str) -> String {
    let Some(look) = look else {
        return format!("the last sweep saw {why}; what runs in it cannot be read now");
    };
    let seen: Vec<String> = look
        .working
        .iter()
        .map(|(pid, name)| format!("{pid} ({name})"))
        .collect();
    if seen.is_empty() {
        return format!("the last sweep saw {why}; now nothing is seen to");
    }
    format!("processes work in it: {}", seen.join(", "))
}

/// The connected checkouts held behind for more than a day, each with what `doctor` says of it.
pub(crate) async fn long_held(
    data_dir: &Path,
    checkouts: &BTreeMap<String, PathBuf>,
    now: DateTime<Utc>,
) -> Vec<(String, String)> {
    let record = Record::load(data_dir);
    let mut out = Vec::new();
    for (repo, dir) in checkouts {
        let root = scan::real(&dir.to_string_lossy());
        let Some(hold) = record.all.get(&root).and_then(|e| e.hold.as_ref()) else {
            continue;
        };
        let behind = ["rev-list", "--count", "HEAD..origin/HEAD"];
        // Pulled by hand since the last sweep.
        if now - hold.since <= DAY
            || !dir.exists()
            || crate::worktree::git(dir, &behind).is_some_and(|n| n.trim() == "0")
        {
            continue;
        }
        let why = match hold.cause {
            Cause::Process => working_now(Look::now(&root).await.as_ref(), &hold.why),
            _ => hold.why.clone(),
        };
        out.push((
            repo.clone(),
            format!(
                "the checkout {root} is behind its default branch since {} and is not pulled: \
                 {why}. {}",
                crate::ui::at(now, hold.since),
                who_clears(hold.cause)
            ),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(ppid: u32, cwd: &str, name: &str, args: Option<&str>) -> Proc {
        Proc {
            ppid,
            name: name.into(),
            cwd: Some(cwd.into()),
            args: args.map(Into::into),
            started: Some(DateTime::UNIX_EPOCH),
            ..Proc::default()
        }
    }

    fn look(procs: &[(u32, Proc)]) -> Look {
        Look::of(&Procs(procs.iter().cloned().collect()), "/w", |_| true)
    }

    #[test]
    fn only_a_bare_childless_shell_at_a_terminal_leaves_the_checkout_free() {
        for (name, args, free) in [
            ("zsh", Some("/usr/bin/zsh"), true),
            ("zsh", Some("-zsh"), true),
            ("bash", Some("-bash -l"), true),
            ("bash", Some("-bash -c make"), false),
            ("zsh", Some("zsh build.sh"), false),
            ("sh", Some("sh -c make"), false),
            ("zsh", None, false),
            ("vim", Some("vim"), false),
        ] {
            let l = look(&[(5, proc(1, "/w/src", name, args))]);
            assert_eq!(holds(Some(&l), Some(&l)).is_none(), free, "{args:?}");
        }
        let shell = (5, proc(1, "/w", "zsh", Some("zsh")));
        // A child counts wherever it works.
        let parent = look(&[
            shell.clone(),
            (6, proc(5, "/else", "sleep", Some("sleep 9"))),
        ]);
        let (cause, why) = holds(Some(&parent), Some(&parent)).unwrap();
        assert_eq!(cause, Cause::Process);
        assert!(why.contains("process 5 (zsh)"), "{why}");
        // Commands piped into a shell: bare, but at no terminal.
        let piped = Look::of(&Procs(HashMap::from([shell])), "/w", |_| false);
        assert!(holds(Some(&piped), Some(&piped)).is_some());
        // Beside the folder, not in it.
        let beside = look(&[(5, proc(1, "/w2", "vim", Some("vim")))]);
        assert_eq!(holds(None, Some(&beside)), None);
        let (cause, why) = holds(Some(&beside), None).unwrap();
        assert_eq!(cause, Cause::Unreadable);
        assert!(why.contains("cannot be read"), "{why}");
    }

    #[test]
    fn a_shell_is_idle_only_when_both_looks_say_so() {
        let shell = |cpu_ms| {
            let mut p = proc(1, "/w", "zsh", Some("zsh"));
            p.cpu_ms = cpu_ms;
            (5, p)
        };
        let idle = look(&[shell(10)]);
        assert_eq!(holds(Some(&idle), Some(&look(&[shell(10)]))), None);
        let busy = look(&[shell(10), (6, proc(5, "/w", "make", Some("make")))]);
        for before in [None, Some(&look(&[])), Some(&busy)] {
            assert!(holds(before, Some(&idle)).is_some(), "{before:?}");
        }
        assert!(holds(Some(&idle), Some(&busy)).is_some());
        // Its CPU time moved: it ran something between the looks.
        assert!(holds(Some(&idle), Some(&look(&[shell(20)]))).is_some());
        // Another process under the same pid.
        let mut other = shell(10);
        other.1.started = Some(DateTime::UNIX_EPOCH + Duration::hours(1));
        assert!(holds(Some(&idle), Some(&look(&[other]))).is_some());
    }

    #[test]
    fn a_cause_is_told_once_while_it_lasts_and_not_again_within_a_day() {
        let t = |h| DateTime::<Utc>::UNIX_EPOCH + Duration::hours(h);
        let mut e = Entry::default();
        assert!(e.held(Cause::Process, "7", t(0)));
        // Not sent: told at the next look.
        assert!(e.held(Cause::Process, "7", t(1)));
        e.told.insert(Cause::Process, t(1));
        // Days between two looks, and another process: the same cause.
        assert!(!e.held(Cause::Process, "8", t(90)));
        assert!(e.held(Cause::Stash, "a stash", t(91)));
        e.told.insert(Cause::Stash, t(91));
        assert_eq!(e.hold.as_ref().unwrap().since, t(0), "held all along");
        e.hold = None;
        assert!(!e.held(Cause::Process, "9", t(100)), "back within a day");
        assert_eq!(e.hold.as_ref().unwrap().since, t(100));
        e.hold = None;
        assert!(e.held(Cause::Process, "9", t(125)), "back after a day");
    }

    /// The file's name stayed and its shape changed, so either binary may meet the other's file.
    #[test]
    fn a_record_of_either_shape_reads_as_nothing_told_by_the_other_binary() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(FILE);
        std::fs::write(&file, r#"{"/w":"339acf20"}"#).unwrap();
        let mut r = Record::load(d.path());
        assert!(r.all.is_empty());
        assert!(r.held("/w", Cause::Process, "7", Utc::now()).is_some());
        r.told("/w", Cause::Process, Utc::now());
        let mut again = Record::load(d.path());
        assert_eq!(again.all, r.all);
        assert_eq!(again.held("/w", Cause::Process, "8", Utc::now()), None);
        // The read of 0.1.14 and before, as it stood in `Host::catch_up`.
        let old: BTreeMap<String, String> = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        assert!(old.is_empty());
    }

    #[test]
    fn processes_that_cannot_be_read_are_not_said_to_be_gone() {
        let why = "process 7 (vim) works in it";
        let unread = working_now(None, why);
        assert!(unread.contains("cannot be read now"), "{unread}");
        assert!(!unread.contains("nothing is seen"), "{unread}");
        assert!(working_now(Some(&Look::default()), why).contains("nothing is seen"));
    }

    #[tokio::test]
    async fn doctor_names_a_checkout_held_for_more_than_a_day_until_it_is_pulled() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let all = [&["-c", "user.name=t", "-c", "user.email=t@t"][..], args].concat();
            let out = crate::git::command(dir, &all).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        let (origin, co) = (root.join("origin"), root.join("co"));
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        git(&origin, &["config", "maintenance.auto", "false"]);
        git(&origin, &["commit", "-q", "--allow-empty", "-m", "a"]);
        git(&root, &["clone", "-q", "origin", "co"]);
        git(&co, &["config", "maintenance.auto", "false"]);
        git(&origin, &["commit", "-q", "--allow-empty", "-m", "b"]);
        git(&co, &["fetch", "-q"]);
        let checkouts = BTreeMap::from([("o/r".to_string(), co.clone())]);
        let (key, then) = (co.to_string_lossy().into_owned(), Utc::now());
        let mut r = Record::load(&root);
        r.held(&key, Cause::Process, "process 7 (vim) works in it", then);
        let late = then + Duration::hours(25);
        let said = async |now| long_held(&root, &checkouts, now).await;
        assert!(said(then + Duration::hours(23)).await.is_empty());
        let gone = said(late).await;
        assert_eq!(gone.len(), 1, "{gone:?}");
        assert!(
            gone[0].1.contains("the last sweep saw process 7"),
            "{gone:?}"
        );
        // It names what is there at its own look.
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(&co)
            .spawn()
            .unwrap();
        let seen = said(late).await;
        let pid = child.id();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(seen[0].1.contains(&format!("{pid} (")), "{seen:?}");
        assert!(!seen[0].1.contains("process 7"), "{seen:?}");
        git(&co, &["merge", "-q", "--ff-only", "origin/main"]);
        assert!(said(late).await.is_empty(), "pulled by hand");
    }
}
