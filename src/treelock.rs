//! The git lock on a worktree an agent has (#1544): `git worktree remove` from outside the
//! fleet refuses it, also with one `--force`, and says why. The host's scan puts it on (`keep`);
//! every removal of the fleet's own lifts it for that one removal (`lift`), after its proofs.
//! Only a lock with the fleet's reason is ever touched.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};

use crate::presence::Life;
use crate::state::State;

const PREFIX: &str = "agent-fleet: ";
const SUFFIX: &str = " is up";

pub fn reason(agent: &str) -> String {
    format!("{PREFIX}{agent}{SUFFIX}")
}

/// The most characters of an agent's id in a lock.
const ID_MOST: usize = 255;

/// The agent a lock with this reason is for; `None` for a lock somebody else made. Anybody can
/// write the fleet's words around something else: what is no plain agent id is not the fleet's,
/// so no removal lifts it and no line shows it as an agent (#2965).
pub fn agent_of(reason: &str) -> Option<&str> {
    let id = reason.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    let plain = id.chars().count() <= ID_MOST && !id.chars().any(crate::state::is_hidden_char);
    (plain && crate::event::is_agent_id(id)).then_some(id)
}

/// Whether a lock's reason opens as the fleet's do, whatever follows.
pub fn is_fleets(reason: &str) -> bool {
    reason.starts_with(PREFIX)
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = crate::git::command(dir, args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn lock(repo: &Path, tree: &str, reason: &str) {
    // One that does not read back as the fleet's would never be lifted.
    if agent_of(reason).is_none() {
        return;
    }
    let _ = git(repo, &["worktree", "lock", "--reason", reason, tree]);
}

fn unlock(repo: &Path, tree: &str) -> bool {
    git(repo, &["worktree", "unlock", tree]).is_some()
}

/// The lock reason of the tree at `tree`, which is on disk.
fn read(tree: &Path) -> Option<String> {
    let admin = crate::scan::worktree_gitdir(&tree.to_string_lossy())?;
    let text = std::fs::read_to_string(admin.join("locked")).ok()?;
    Some(text.trim().to_string())
}

/// Whether `tree` carries the fleet's lock.
pub fn ours(tree: &Path) -> bool {
    read(tree).is_some_and(|r| agent_of(&r).is_some())
}

/// The fleet's lock off a tree for one removal; dropped, it goes back on a tree still there.
#[must_use]
pub struct Lifted(Option<(PathBuf, String)>);

/// Takes the fleet's lock off the tree at `tree`, if it has one. Call it only past every proof
/// the removal needs.
pub fn lift(tree: &Path) -> Lifted {
    let lifted = read(tree)
        .filter(|r| agent_of(r).is_some())
        .filter(|_| unlock(tree, &tree.to_string_lossy()));
    Lifted(lifted.map(|r| (tree.to_path_buf(), r)))
}

impl Drop for Lifted {
    fn drop(&mut self) {
        if let Some((tree, reason)) = self.0.take()
            && tree.join(".git").exists()
        {
            lock(&tree, &tree.to_string_lossy(), &reason);
        }
    }
}

/// One `git worktree list --porcelain` entry, the main checkout left out: path and lock reason.
fn linked(list: &str) -> impl Iterator<Item = (&str, Option<&str>)> {
    list.split("\n\n").skip(1).filter_map(entry)
}

fn entry(block: &str) -> Option<(&str, Option<&str>)> {
    let path = block.lines().find_map(|l| l.strip_prefix("worktree "))?;
    let lock = block
        .lines()
        .find_map(|l| (l == "locked").then_some("").or(l.strip_prefix("locked ")));
    Some((path, lock))
}

fn missing(tree: &str) -> bool {
    matches!(Path::new(tree).join(".git").try_exists(), Ok(false))
}

/// What another `git worktree add` in `repo` has a moment after it began: the folder of its
/// record, with nothing in it yet (#2997). A prune takes it, and that add fails.
#[cfg(test)]
pub(crate) fn unfinished_add(repo: &Path) -> PathBuf {
    let record = repo.join(".git/worktrees/other-add");
    std::fs::create_dir_all(&record).unwrap();
    record
}

/// Takes away the records of `repo` for trees that are gone from disk: the one at `tree`, and
/// each on `branch`. Only those, where a `git worktree prune` also takes what another
/// `git worktree add` has just begun (#2997). A locked one stays, a person's or git's own for an
/// add under way; a caller lifts the fleet's first (`release_gone`).
pub fn forget_gone(repo: &Path, tree: Option<&str>, branch: &str) {
    let on = format!("branch refs/heads/{branch}");
    forget(repo, |path, block| {
        tree == Some(path) || block.lines().any(|l| l == on)
    });
}

/// `forget_gone` for every tree of `repo` that is gone: a clean of the whole repository.
pub fn forget_all_gone(repo: &Path) {
    forget(repo, |_, _| true);
}

/// `named` is asked with the path of a tree and its block of `git worktree list --porcelain`.
fn forget(repo: &Path, named: impl Fn(&str, &str) -> bool) {
    let list = git(repo, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    for block in list.split("\n\n").skip(1) {
        let Some((path, None)) = entry(block) else {
            continue;
        };
        // With no `--force`: git refuses one that was locked meanwhile.
        if named(path, block) && matches!(Path::new(path).try_exists(), Ok(false)) {
            let _ = git(repo, &["worktree", "remove", path]);
        }
    }
}

/// The fleet's lock off a tree that is gone from disk, so `forget_gone` can drop its
/// entry: for a caller about to reuse the tree's branch or path.
pub fn release_gone(repo: &Path, tree: &str) {
    let list = git(repo, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let fleets = linked(&list).any(|(p, r)| p == tree && r.and_then(agent_of).is_some());
    if fleets && missing(tree) {
        unlock(repo, tree);
    }
}

#[derive(Debug, PartialEq)]
enum Move {
    Lock(String),
    Relock(String),
    Unlock,
}

/// What the scan does to one tree's lock. `holders` are the agents up or held in it; `gone`
/// is whether the agent a lock names is proven gone. A tree the fleet made keeps a gone agent's
/// lock until a removal proves it may go and lifts it; any other tree has no such removal.
/// `fleet_made` costs file system calls, so it is asked last.
fn decide(
    lock: Option<&str>,
    holders: &[&str],
    missing: bool,
    fleet_made: impl FnOnce() -> bool,
    gone: impl Fn(&str) -> bool,
) -> Option<Move> {
    let holder = holders.first().map(|h| h.to_string());
    let Some(reason) = lock else {
        return holder.filter(|_| !missing).map(Move::Lock);
    };
    let named = agent_of(reason)?;
    if holders.contains(&named) || !gone(named) {
        return None;
    }
    match holder {
        Some(h) => Some(Move::Relock(h)),
        None => (missing || !fleet_made()).then_some(Move::Unlock),
    }
}

/// Up or held, and no retire of it under way: a retire lifts the lock, and must find it off.
fn holds(s: &State, agent: &str, now: DateTime<Utc>) -> bool {
    (s.agents.contains_key(agent) || crate::doctor::held(s, agent, now).is_some())
        && !retire_asked(s, agent, now)
        && s.life(agent, now) != Life::Retired
}

/// A retire of `agent` is asked and not answered, also once its pane is closed and it is down.
/// It counts no longer than any host may still run it (`retire::serve::due`), so that one nobody
/// answers does not leave the tree unlocked.
fn retire_asked(s: &State, agent: &str, now: DateTime<Utc>) -> bool {
    let life = s.agents.get(agent).map(|a| a.life.as_str());
    s.retires_of(agent).any(|r| {
        r.open() && !r.newer_life(life) && now - r.since <= crate::state::REQUEST_MAX_AGE * 2
    })
}

/// Dead on the proof a retire of its tree needs (`tree::may_retire`); an agent the state has
/// forgotten only once its lock is older than the state remembers a spawn.
fn gone(s: &State, agent: &str, locked_at: Option<SystemTime>, now: DateTime<Utc>) -> bool {
    if s.agents.contains_key(agent) {
        return false;
    }
    let owners = [agent.to_string()];
    let tree = crate::tree::tree_of(s, &owners, now);
    // The lock stays as long as the tree does.
    if crate::tree::may_retire(&tree, now, crate::tree::dead_after(s, &owners, now)) {
        return true;
    }
    let forgotten =
        s.agents.away_since(agent).is_none() && crate::state::find_spawn(s, agent).is_none();
    let keep = crate::state::SPAWN_KEPT + crate::state::MARK_MARGIN;
    forgotten && locked_at.is_some_and(|t| now - DateTime::<Utc>::from(t) > keep)
}

/// When the lock on `tree` was made; read from the repository, so a gone tree has one too.
fn locked_at(repo: &Path, tree: &str) -> Option<SystemTime> {
    let common = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let back = Path::new(tree).join(".git");
    std::fs::read_dir(Path::new(common.trim()).join("worktrees"))
        .ok()?
        .flatten()
        .find(|e| {
            std::fs::read_to_string(e.path().join("gitdir"))
                .is_ok_and(|g| Path::new(g.trim()) == back)
        })
        .and_then(|e| e.path().join("locked").metadata().ok()?.modified().ok())
}

/// Locks the tree of each agent of `host` whose assigned directory is a linked tree's root and
/// has no lock yet: a new agent's, before the next scan. It reads one file a tree, and runs git
/// only to lock.
pub fn take_new(s: &State, host: &str, may: &dyn Fn(&str) -> bool, now: DateTime<Utc>) {
    for (agent, tree) in s.assigned_worktrees(host) {
        let Some(tree) = tree else { continue };
        let path = Path::new(&tree);
        if crate::sweep::is_linked(path)
            && read(path).is_none()
            && !s
                .retiring
                .contains_key(&crate::state::worktree_key(host, &tree))
            && holds(s, &agent, now)
            && may(&tree)
        {
            lock(path, &tree, &reason(&agent));
        }
    }
}

/// Puts the lock of every tree of `repos` right: on for a tree an agent of `host` has, off where
/// nothing else would ever take a gone agent's off. `trees` pairs an agent with a directory it
/// has: its assigned or spawned tree, or one inside it.
pub fn keep(
    s: &State,
    host: &str,
    repos: &[String],
    trees: &[(String, String)],
    now: DateTime<Utc>,
) {
    for repo in repos {
        let repo = Path::new(repo);
        let Some(list) = git(repo, &["worktree", "list", "--porcelain"]) else {
            continue;
        };
        let listed: Vec<(&str, Option<&str>, String)> = linked(&list)
            .map(|(p, r)| (p, r, crate::scan::real(p)))
            .collect();
        for (path, reason, real) in &listed {
            if s.retiring
                .contains_key(&crate::state::worktree_key(host, path))
            {
                continue;
            }
            let mut holders: Vec<&str> = trees
                .iter()
                .filter(|(a, dir)| {
                    // The innermost listed tree the directory is in.
                    listed
                        .iter()
                        .map(|(.., r)| r)
                        .filter(|r| crate::scan::inside(dir, r))
                        .max_by_key(|r| r.len())
                        == Some(real)
                        && holds(s, a, now)
                })
                .map(|(a, _)| a.as_str())
                .collect();
            holders.sort();
            let fleet_made = || {
                trees_made(s, host, real)
                    || crate::scan::fleet_marked(path, Some(&repo.to_string_lossy()))
            };
            let step = decide(*reason, &holders, missing(path), fleet_made, |a| {
                gone(s, a, locked_at(repo, path), now)
            });
            match step {
                Some(Move::Lock(a)) => lock(repo, path, &self::reason(&a)),
                Some(Move::Relock(a)) => {
                    if unlock(repo, path) {
                        lock(repo, path, &self::reason(&a));
                    }
                }
                Some(Move::Unlock) => {
                    unlock(repo, path);
                }
                None => {}
            }
        }
    }
}

/// Whether a spawn record says the fleet made this tree (an adopted agent's is a person's).
fn trees_made(s: &State, host: &str, real: &str) -> bool {
    s.spawns
        .values()
        .filter(|sp| sp.request.host == host && !sp.adopted)
        .filter_map(|sp| sp.result()?.worktree.as_deref())
        .any(|w| crate::scan::real(w) == real)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::event::{
        Actor, ActorKind, AgentDown, BlockerRaised, Envelope, Known, RetireOutcome,
        RetireRequested, RetireResult,
    };

    const ME: &str = "agent:h/s/a";

    fn sh(dir: &Path, args: &[&str]) -> (bool, String) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn repo() -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let co = dir.path().canonicalize().unwrap().join("co");
        std::fs::create_dir(&co).unwrap();
        sh(&co, &["init", "-q", "-b", "main"]);
        sh(&co, &["config", "maintenance.auto", "false"]);
        sh(&co, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let wt = co.with_file_name("wt").to_string_lossy().into_owned();
        assert!(sh(&co, &["worktree", "add", "-q", &wt, "-b", "feat"]).0);
        (dir, co, wt)
    }

    fn up() -> State {
        let mut s = State::default();
        crate::spawn::tests::up_in(&mut s, ME, "p1", Path::new("/nowhere"));
        s
    }

    fn scan(s: &State, co: &Path, wt: &str, now: DateTime<Utc>) {
        let repos = [co.to_string_lossy().into_owned()];
        keep(s, "h", &repos, &[(ME.into(), wt.into())], now);
    }

    #[test]
    fn an_up_agents_tree_refuses_removal_from_outside_and_lift_lets_the_fleet_remove_it() {
        let (_d, co, wt) = repo();
        scan(&up(), &co, &wt, Utc::now());
        assert!(ours(Path::new(&wt)));
        for args in [
            &["worktree", "remove", &wt][..],
            &["worktree", "remove", "--force", &wt][..],
        ] {
            let (ok, err) = sh(&co, args);
            assert!(!ok && err.contains(&reason(ME)), "{err}");
        }
        // Dropped with the tree still there, the lock goes back.
        drop(lift(Path::new(&wt)));
        assert!(ours(Path::new(&wt)));
        let lifted = lift(Path::new(&wt));
        assert!(sh(&co, &["worktree", "remove", &wt]).0);
        drop(lifted);
    }

    fn fold(
        s: &mut State,
        actor: &str,
        body: Known,
        task: Option<&str>,
        re: Option<&str>,
    ) -> String {
        let kind = match actor.starts_with("host:") {
            true => ActorKind::Host,
            false => ActorKind::Agent,
        };
        let actor = Actor {
            kind,
            id: actor.into(),
        };
        let mut e = Envelope::new(actor, "p", body).into_event();
        e.task = task.map(str::to_string);
        e.re = re.map(str::to_string);
        s.apply(&e);
        e.id
    }

    /// Up, with a wait it declared itself: that holds it also once down, so its tree stays its
    /// own. A hold on a task would not: a down orphans an implementer's tasks.
    fn held_up() -> State {
        let mut s = up();
        let waits = Known::BlockerRaised(BlockerRaised {
            agent: None,
            what: "a review".into(),
            owner: None,
            unblocks_when: None,
            wake_at: None,
            pid: None,
            started: None,
        });
        fold(&mut s, ME, waits, None, None);
        s
    }

    fn ask_retire(s: &mut State) -> String {
        let ask = Known::RetireRequested(RetireRequested {
            agent: ME.into(),
            host: "h".into(),
            decide: None,
            rule: None,
            replace_lead: None,
        });
        fold(s, "agent:h/s/lead", ask, None, None)
    }

    fn close(s: &mut State) {
        let down = Known::AgentDown(AgentDown {
            agent: ME.into(),
            reason: None,
            session: None,
        });
        fold(s, "host:h", down, None, None);
    }

    /// #2028: a retire closes the pane first and removes the tree after it, so a scan between
    /// the two sees an agent that is down, held and not yet retired.
    #[test]
    fn no_lock_while_a_retire_is_asked_also_once_the_agent_is_down() {
        let (_d, co, wt) = repo();
        let mut s = held_up();
        close(&mut s);
        scan(&s, &co, &wt, Utc::now());
        assert!(
            ours(Path::new(&wt)),
            "control: a held agent's tree is its own"
        );

        let mut s = held_up();
        ask_retire(&mut s);
        close(&mut s);
        let lifted = lift(Path::new(&wt));
        scan(&s, &co, &wt, Utc::now());
        assert_eq!(read(Path::new(&wt)), None, "locked between lift and remove");
        assert!(sh(&co, &["worktree", "remove", &wt]).0);
        drop(lifted);
    }

    /// A retire that ends without a removal, or that nobody ever answers, gives the lock back.
    #[test]
    fn a_retire_that_is_refused_or_never_answered_gives_the_lock_back() {
        let (_d, co, wt) = repo();
        let mut s = up();
        let id = ask_retire(&mut s);
        scan(&s, &co, &wt, Utc::now());
        assert_eq!(read(Path::new(&wt)), None);
        let no = Known::RetireResult(RetireResult::new(
            ME.into(),
            RetireOutcome::Refused,
            "work left".into(),
        ));
        fold(&mut s, "host:h", no, None, Some(&id));
        scan(&s, &co, &wt, Utc::now());
        assert!(ours(Path::new(&wt)), "refused");

        drop(lift(Path::new(&wt)));
        assert!(unlock(&co, &wt));
        ask_retire(&mut s);
        let past = crate::state::REQUEST_MAX_AGE * 2 + chrono::Duration::minutes(1);
        scan(&s, &co, &wt, Utc::now() + past);
        assert!(ours(Path::new(&wt)), "never answered");
    }

    #[test]
    fn a_new_agents_tree_is_locked_before_the_next_scan() {
        let (_d, _co, wt) = repo();
        let mut s = up();
        s.first_cwd.insert(ME.into(), wt.clone());
        take_new(&s, "h", &|_| false, Utc::now());
        assert_eq!(
            read(Path::new(&wt)),
            None,
            "of a repository nobody connected"
        );
        take_new(&s, "h", &|_| true, Utc::now());
        assert_eq!(read(Path::new(&wt)), Some(reason(ME)));
    }

    #[test]
    fn a_foreign_lock_stays_and_an_unheld_tree_gets_none() {
        let (_d, co, wt) = repo();
        scan(&State::default(), &co, &wt, Utc::now());
        assert_eq!(read(Path::new(&wt)), None);
        sh(&co, &["worktree", "lock", "--reason", "mine", &wt]);
        scan(&up(), &co, &wt, Utc::now());
        drop(lift(Path::new(&wt)));
        assert_eq!(read(Path::new(&wt)).as_deref(), Some("mine"));
    }

    /// #2997: one record goes by its path and one by its branch. What stays: a tree on disk, a
    /// gone one of another branch, a locked one, and an add of somebody else under way.
    #[test]
    fn only_the_named_records_of_gone_trees_are_taken() {
        let (_d, co, on_disk) = repo();
        let tree = |name: &str| {
            let at = co.with_file_name(name).to_string_lossy().into_owned();
            let add = ["worktree", "add", "-q", &at, "-b", name];
            assert!(sh(&co, &add).0, "{name}");
            at
        };
        let [by_path, by_branch, other, locked] = ["path", "branch", "other", "locked"].map(tree);
        // As git itself holds a tree it is still making.
        let hold = ["worktree", "lock", "--reason", "initializing", &locked];
        assert!(sh(&co, &hold).0);
        for gone in [&by_path, &by_branch, &other, &locked] {
            std::fs::remove_dir_all(gone).unwrap();
        }
        let begun = unfinished_add(&co);
        let listed = |tree: &str| {
            let list = git(&co, &["worktree", "list", "--porcelain"]).unwrap();
            linked(&list).any(|(p, _)| p == tree)
        };
        forget_gone(&co, Some(&by_path), "branch");
        forget_gone(&co, Some(&locked), "locked");
        forget_gone(&co, Some(&on_disk), "feat");
        assert!(!listed(&by_path) && !listed(&by_branch), "taken");
        assert!(listed(&other), "nobody named it");
        assert!(listed(&locked), "locked");
        assert!(listed(&on_disk) && Path::new(&on_disk).is_dir(), "on disk");
        assert!(begun.exists(), "another add");
        for free in ["path", "branch"] {
            assert!(sh(&co, &["branch", "-D", free]).0, "{free} is free");
        }
    }

    #[test]
    fn the_fleets_words_around_no_plain_agent_id_are_no_lock_of_the_fleet() {
        let (_d, co, wt) = repo();
        let long = format!("agent:h/s/{}", "a".repeat(5000));
        for id in [
            "agent:h/s/\u{1b}[31ma",
            "agent:h/s/a\u{202e}b",
            "a b",
            &long,
        ] {
            let forged = reason(id);
            assert_eq!(agent_of(&forged), None, "{id:?}");
            assert!(sh(&co, &["worktree", "lock", "--reason", &forged, &wt]).0);
            drop(lift(Path::new(&wt)));
            assert!(!ours(Path::new(&wt)));
            assert_eq!(read(Path::new(&wt)), Some(forged), "not lifted");
            assert!(sh(&co, &["worktree", "unlock", &wt]).0);
        }
    }

    #[test]
    fn a_gone_agents_lock_goes_from_a_tree_the_fleet_did_not_make_or_that_is_gone() {
        let (_d, co, wt) = repo();
        scan(&up(), &co, &wt, Utc::now());
        // Forgotten, but the lock is new: not proven gone.
        scan(&State::default(), &co, &wt, Utc::now());
        assert!(ours(Path::new(&wt)));
        let later = Utc::now() + chrono::Duration::days(3);
        scan(&State::default(), &co, &wt, later);
        assert_eq!(read(Path::new(&wt)), None);

        scan(&up(), &co, &wt, Utc::now());
        std::fs::remove_dir_all(&wt).unwrap();
        scan(&State::default(), &co, &wt, later);
        sh(&co, &["worktree", "prune"]);
        assert!(sh(&co, &["branch", "-D", "feat"]).0, "the entry is gone");
    }

    #[test]
    fn the_scan_leaves_a_fleet_trees_lock_to_its_removal_and_renames_after_a_handoff() {
        let dead = |_: &str| true;
        let mine = reason(ME);
        assert_eq!(decide(Some(&mine), &[], false, || true, dead), None);
        assert_eq!(
            decide(Some(&mine), &[], false, || false, dead),
            Some(Move::Unlock)
        );
        assert_eq!(
            decide(Some(&mine), &[], true, || true, dead),
            Some(Move::Unlock)
        );
        assert_eq!(decide(Some(&mine), &[], true, || true, |_| false), None);
        assert_eq!(
            decide(Some(&mine), &["b"], false, || true, dead),
            Some(Move::Relock("b".into()))
        );
        assert_eq!(decide(Some(&mine), &[ME], false, || false, dead), None);
        assert_eq!(decide(Some(""), &["b"], false, || false, dead), None);
        assert_eq!(decide(None, &["b"], true, || false, dead), None);
    }
}
