//! Since when each project of this machine is connected (#2968): `repos-since.json` beside
//! `fleet-since.json`, for every instance, so that what a person had in a project before they
//! connected it can be told from what the fleet made there. A state machine
//! (docs/STATE-MACHINES.md). A host notes it (`connected::noted`); `sweep::before_fleet` asks it
//! for worktrees and `scan::before_fleet` for programs.
//!
//! While there is no file all goes by the computer's own time, and so does a project nobody has
//! connected. One that is connected and does not stand in the file counts as connected this
//! moment: what is there is older.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::since::{self, Line};
use crate::tmpdir::repos;

const FILE: &str = "repos-since.json";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum When {
    /// It was connected when a host first wrote this file: the computer's time holds for it.
    FromStart,
    Later {
        time: DateTime<Utc>,
    },
    /// No instance has it any more.
    Away,
}

#[derive(Clone, Copy, Debug)]
enum Event {
    /// `first`: there is no file yet.
    Listed {
        at: DateTime<Utc>,
        first: bool,
    },
    Gone,
}

/// The transition table; `None` as `from`: the project does not stand in the file. A pair it does
/// not list is refused. No I/O, no clock.
fn next(from: Option<When>, event: Event) -> Option<When> {
    match (from, event) {
        (None, Event::Listed { first: true, .. }) => Some(When::FromStart),
        // Connected again: what came in between is the person's.
        (None | Some(When::Away), Event::Listed { at, .. }) => Some(When::Later { time: at }),
        (Some(When::FromStart | When::Later { .. }), Event::Gone) => Some(When::Away),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Project {
    /// `owner/repo` as it was connected, else its folder's name.
    pub name: String,
    /// Where it is checked out. One on a disk that is not mounted is known by this alone.
    pub checkouts: BTreeSet<PathBuf>,
    /// A `--repo` flag with no name for it: only its own host knows of it, so no other can say
    /// that it is gone.
    #[serde(default)]
    pub unnamed: bool,
    /// A card asked about its old worktrees, or was about to: there is never another.
    #[serde(default)]
    pub asked: bool,
    #[serde(flatten)]
    pub when: When,
}

/// By the git folder of each project, the same from any worktree or symlink.
type Projects = BTreeMap<String, Project>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum List {
    NoFile,
    /// Unreadable; why.
    Unknown(String),
    Known(Projects),
}

/// What was in the project before.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Age {
    /// The computer's time alone holds.
    Computers,
    Since(DateTime<Utc>),
    /// Nobody can say: all in it counts as older.
    Older,
}

/// The git folder of the checkout, worktree or bare repository at `repo`, by its files alone.
pub(crate) fn folder(repo: &Path) -> Option<PathBuf> {
    let bare = || repo.join("objects").is_dir().then(|| repo.to_path_buf());
    std::fs::canonicalize(repos::common_dir(repo).or_else(bare)?).ok()
}

pub(crate) fn key(folder: &Path) -> String {
    folder.display().to_string()
}

impl List {
    pub(crate) fn of(&self, folder: &Path) -> Option<&Project> {
        match self {
            List::Known(all) => all.get(&key(folder)),
            _ => None,
        }
    }

    /// Since when the project of the git folder `at` counts; `None`: that folder cannot be found,
    /// as on a disk that is not mounted, and the project may be any.
    pub(crate) fn age(&self, at: Option<&Path>) -> Age {
        let all = match self {
            List::NoFile => return Age::Computers,
            List::Unknown(_) => return Age::Older,
            List::Known(all) => all,
        };
        match at.and_then(|at| all.get(&key(at))).map(|p| p.when) {
            Some(When::FromStart) => Age::Computers,
            Some(When::Later { time }) => Age::Since(time),
            Some(When::Away) | None => match at {
                Some(at) if self.misses(at) && connected(at) => Age::Older,
                Some(_) => Age::Computers,
                None if self.waits() => Age::Older,
                None => self.newest().map_or(Age::Computers, Age::Since),
            },
        }
    }

    /// Whether the project of the git folder `at`, if it is connected, is still to be noted, for
    /// the first time or again. What a scratch host serves never is.
    pub(crate) fn misses(&self, at: &Path) -> bool {
        let noted = self.of(at).is_some_and(|p| p.when != When::Away);
        matches!(self, List::Known(_)) && !noted && !scratch(at)
    }

    /// Whether some connected project is still to be noted.
    fn waits(&self) -> bool {
        let waits = |(_, at): &Checkout| folder(at).is_some_and(|at| self.misses(&at));
        matches!(self, List::Known(_)) && listed().map_or(true, |all| all.iter().any(waits))
    }

    /// The last time a project was connected after the start.
    fn newest(&self) -> Option<DateTime<Utc>> {
        self.later().map(|(_, _, time)| time).max()
    }

    pub(crate) fn later(&self) -> impl Iterator<Item = (&String, &Project, DateTime<Utc>)> {
        self.all().filter_map(|(at, p)| match p.when {
            When::Later { time } => Some((at, p, time)),
            _ => None,
        })
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = (&String, &Project)> {
        let all = match self {
            List::Known(all) => Some(all),
            _ => None,
        };
        all.into_iter().flatten()
    }

    /// For `doctor`: why nobody can read the file, and what follows.
    pub(crate) fn wrong(&self) -> Option<String> {
        match self {
            List::Unknown(why) => Some(format!(
                "{why}. The fleet cannot tell what was in a project before it was connected, so \
                 it deletes no worktree it has no record of making, asks about none and stops no \
                 program by itself. Run `agent-fleet setup`"
            )),
            _ => None,
        }
    }
}

impl Age {
    /// Whether a thing made at `made` was in the project before it was connected.
    pub(crate) fn older(&self, made: Option<DateTime<Utc>>) -> bool {
        match self {
            Age::Computers => false,
            Age::Since(time) => Line::Since { time: *time }.older(made),
            Age::Older => true,
        }
    }

    /// `older` for a program by its start time.
    pub(crate) fn older_program(&self, started: Option<DateTime<Utc>>) -> bool {
        match self {
            Age::Since(time) => Line::Since { time: *time }.older_program(started),
            _ => self.older(started),
        }
    }
}

pub(crate) fn file(data_dir: &Path) -> PathBuf {
    #[cfg(test)]
    return tests::file().unwrap_or_else(|| data_dir.join(FILE));
    #[cfg(not(test))]
    since::base(data_dir).join(FILE)
}

pub(crate) fn read(file: &Path) -> List {
    let unknown = |e: &dyn std::fmt::Display| {
        List::Unknown(format!("{} cannot be understood: {e}", file.display()))
    };
    match std::fs::read(file) {
        Ok(b) => serde_json::from_slice(&b).map_or_else(|e| unknown(&e), List::Known),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => List::NoFile,
        Err(e) => unknown(&e),
    }
}

/// The list as a cleanup or a stop reads it, right before it acts.
pub(crate) fn here() -> List {
    #[cfg(test)]
    return tests::pretended();
    #[cfg(not(test))]
    {
        let own = std::env::var_os("AGENT_FLEET_HOME").map(PathBuf::from);
        match crate::client::Paths::base().ok().or(own) {
            Some(base) => read(&base.join(FILE)),
            None => List::NoFile,
        }
    }
}

/// A connected checkout, with the name it was connected by.
pub(crate) type Checkout = (Option<String>, PathBuf);

/// The checkout of every repository connected on this machine, with its name: the `[repos]` of
/// `own`'s fleet.toml and of every other instance's, and the `--repo` flags of their hosts.
pub(crate) fn named(own: &str) -> anyhow::Result<Vec<Checkout>> {
    let dirs = crate::client::Paths::instance_dirs().context("the instances cannot be listed")?;
    let instances = dirs.into_iter().map(|(name, data)| {
        let config = crate::fleet_config::machine_dir(&name);
        (PathBuf::from(data), config)
    });
    let mut all = served_by(instances)?;
    if let Some(dir) = crate::fleet_config::machine_dir(own) {
        all.extend(with_names(crate::fleet_config::registered(&dir)?));
    }
    Ok(all)
}

/// What the instances with these data and config folders serve.
pub(crate) fn served_by(
    instances: impl Iterator<Item = (PathBuf, Option<PathBuf>)>,
) -> anyhow::Result<Vec<Checkout>> {
    let mut all = Vec::new();
    for (data, config) in instances {
        all.extend(with_names(crate::fleet_config::served(
            &data,
            config.as_deref(),
        )?));
    }
    Ok(all)
}

pub(crate) fn with_names(
    repos: std::collections::BTreeMap<String, PathBuf>,
) -> impl Iterator<Item = Checkout> {
    repos.into_iter().map(|(name, at)| (Some(name), at))
}

fn scratch(at: &Path) -> bool {
    #[cfg(test)]
    if tests::no_scratch() {
        return false;
    }
    crate::scratch_host::disposable(at).is_some()
}

fn listed() -> anyhow::Result<Vec<Checkout>> {
    #[cfg(not(test))]
    return named("default");
    #[cfg(test)]
    tests::listed()
}

/// Whether the project of the git folder `at` is connected now; a list nobody can read says yes.
fn connected(at: &Path) -> bool {
    listed().map_or(true, |all| {
        all.iter().any(|(_, c)| folder(c).as_deref() == Some(at))
    })
}

/// This moment; `None`: the clock is behind, as it shows a day before this program was made or
/// one before the fleet came. A time written by it would lie before what a person already had.
fn clock() -> Option<DateTime<Utc>> {
    let now = Utc::now();
    let line = since::here().time();
    (now >= since::first_day() && line.is_none_or(|t| t <= now)).then_some(now)
}

/// What `now` becomes with exactly `listed` connected at `at`. With no `at` one that would get
/// that time is left as not noted. A checkout that does not resolve, as on a
/// disk that is not mounted, still stands in the lists: its project is not away.
fn with(
    now: &List,
    listed: &[Checkout],
    at: Option<DateTime<Utc>>,
    asked: bool,
) -> Option<Projects> {
    let (mut all, first) = match now {
        List::NoFile => (Projects::new(), true),
        List::Known(all) => (all.clone(), false),
        List::Unknown(_) => return None,
    };
    let found: Vec<(&Option<String>, &PathBuf, _)> =
        (listed.iter().map(|(n, c)| (n, c, folder(c)))).collect();
    for (name, checkout, folder) in &found {
        let Some(folder) = folder else { continue };
        let was = all.get(&key(folder)).map(|p| p.when);
        let new = Event::Listed {
            at: at.unwrap_or_default(),
            first,
        };
        let when = match next(was, new) {
            Some(When::Later { .. }) if at.is_none() => continue,
            when => when.or(was)?,
        };
        let base = checkout.file_name().unwrap_or_default().to_string_lossy();
        let p = all.entry(key(folder)).or_insert_with(|| Project {
            name: Option::clone(name).unwrap_or_else(|| base.into()),
            checkouts: BTreeSet::new(),
            unnamed: name.is_none(),
            asked: first && asked,
            when,
        });
        p.when = when;
        p.checkouts.insert(checkout.to_path_buf());
        if let (true, Some(name)) = (p.unnamed, name) {
            (p.name, p.unnamed) = (name.clone(), false);
        }
    }
    for (at, p) in &mut all {
        let here =
            |(_, checkout, folder): &(&Option<String>, &PathBuf, Option<PathBuf>)| match folder {
                Some(folder) => key(folder) == *at,
                None => p.checkouts.contains(*checkout),
            };
        if !p.unnamed && !found.iter().any(here) {
            p.when = next(Some(p.when), Event::Gone).unwrap_or(p.when);
        }
    }
    Some(all)
}

fn write(file: &Path, all: &Projects) -> std::io::Result<()> {
    let tmp = file.with_extension("json.tmp");
    let text = serde_json::to_vec_pretty(all)?;
    std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(&text).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, file))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// Reads the file, and writes what `change` makes of it, if anything, whole and under the lock.
/// It never waits for the lock: a host asks this on its way to a cleanup.
fn update(file: &Path, change: impl Fn(&List) -> Option<Projects>) -> Result<List, String> {
    let now = read(file);
    let differs = |now: &List| change(now).filter(|new| *now != List::Known(new.clone()));
    if differs(&now).is_none() {
        return Ok(now);
    }
    let failed = |e: &dyn std::fmt::Display| format!("{} cannot be written: {e}", file.display());
    std::fs::create_dir_all(file.parent().unwrap_or(file)).map_err(|e| failed(&e))?;
    let _held = crate::lock::try_lock(&file.with_extension("lock"))
        .map_err(|e| failed(&format!("{e:#}")))?
        .ok_or_else(|| failed(&"another program is writing it"))?;
    let now = read(file);
    let Some(new) = differs(&now) else {
        return Ok(now);
    };
    write(file, &new).map_err(|e| failed(&e))?;
    Ok(List::Known(new))
}

/// Notes that exactly `listed` is connected, and returns the list as it stands now. `asked`:
/// where there is no file yet, a card was already made here. A scratch host writes nothing.
pub(crate) fn note(
    file: &Path,
    data_dir: &Path,
    listed: &[Checkout],
    asked: bool,
) -> Result<List, String> {
    if since::passes_by(data_dir, file.parent().unwrap_or(file)) {
        return Ok(List::NoFile);
    }
    update(file, |now| with(now, listed, clock(), asked))
}

/// Before a card is written: `true` for the one who may ask about these projects, once ever.
/// With no file there is nothing to mark, and one card on the computer.
pub(crate) fn ask(file: &Path, folders: &BTreeSet<String>) -> Result<bool, String> {
    let mine = std::cell::Cell::new(false);
    let list = update(file, |now| {
        let List::Known(all) = now else { return None };
        let mut all = all.clone();
        let mut new = false;
        for f in folders {
            if let Some(p) = all.get_mut(f) {
                new |= !std::mem::replace(&mut p.asked, true);
            }
        }
        mine.set(new);
        Some(all)
    })?;
    match list {
        List::Unknown(why) => Err(why),
        List::NoFile => Ok(true),
        List::Known(_) => Ok(mine.get()),
    }
}

/// `setup` where nobody can read the file: it is put aside, and all that is connected counts as
/// connected now and asked about, so nothing old goes and nobody is asked twice. Until the new one
/// is there the torn one stays: no file would say that all was there from the start.
pub(crate) fn mend(file: &Path, data_dir: &Path, listed: &[Checkout]) -> Result<(), String> {
    let scratch = since::passes_by(data_dir, file.parent().unwrap_or(file));
    if scratch || !matches!(read(file), List::Unknown(_)) {
        return Ok(());
    }
    let failed = |e: std::io::Error| format!("{} cannot be put right: {e}", file.display());
    let mut all = with(&List::Known(Projects::new()), listed, clock(), false)
        .expect("a list that can be read");
    all.values_mut().for_each(|p| p.asked = true);
    let aside = file.with_extension(format!("json.{}", Utc::now().format("%Y%m%d%H%M%S")));
    std::fs::copy(file, aside).map_err(failed)?;
    write(file, &all).map_err(failed)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::TimeDelta;

    thread_local! {
        static AT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
        static KEPT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static LISTED: std::cell::RefCell<Option<Vec<Checkout>>> =
            const { std::cell::RefCell::new(Some(Vec::new())) };
        static LIST: std::cell::RefCell<List> = const { std::cell::RefCell::new(List::NoFile) };
    }

    pub(super) fn no_scratch() -> bool {
        KEPT.get()
    }

    pub(super) fn listed() -> anyhow::Result<Vec<Checkout>> {
        LISTED.with_borrow(Option::clone).context("torn")
    }

    /// The file stands and is empty, and `all` is connected now; `None`: nobody can read that. A
    /// test's own folder is then no scratch.
    pub(crate) fn not_noted(all: Option<&[&Path]>) -> Pretend {
        let name = |at: &&Path| (Some("acme/shop".to_string()), at.to_path_buf());
        LISTED.set(all.map(|all| all.iter().map(name).collect()));
        KEPT.set(true);
        pretend(List::Known(Projects::new()))
    }

    pub(super) fn file() -> Option<PathBuf> {
        AT.with_borrow(Option::clone)
    }

    /// The list is `file`, read anew each time, for every data folder.
    pub(crate) fn pretend_file(file: PathBuf) -> Pretend {
        AT.set(Some(file));
        Pretend
    }

    /// No test reads the real file. Without a word of the test there is none.
    pub(super) fn pretended() -> List {
        file().map_or_else(|| LIST.with_borrow(List::clone), |file| read(&file))
    }

    pub(crate) struct Pretend;

    impl Drop for Pretend {
        fn drop(&mut self) {
            LIST.set(List::NoFile);
            AT.set(None);
            KEPT.set(false);
            LISTED.set(Some(Vec::new()));
        }
    }

    pub(crate) fn pretend(list: List) -> Pretend {
        LIST.set(list);
        Pretend
    }

    pub(crate) fn project(repo: &Path, name: &str, when: When) -> (String, Project) {
        let project = Project {
            name: name.into(),
            checkouts: BTreeSet::from([repo.to_path_buf()]),
            unnamed: false,
            asked: false,
            when,
        };
        (key(&folder(repo).unwrap()), project)
    }

    /// `repo` was connected `hours` from now, long after the start.
    pub(crate) fn connected(repo: &Path, hours: i64) -> Pretend {
        let time = Utc::now() + TimeDelta::hours(hours);
        let one = project(repo, "acme/shop", When::Later { time });
        pretend(List::Known(Projects::from([one])))
    }

    fn repo(dir: &Path, name: &str) -> PathBuf {
        let at = dir.join(name);
        std::fs::create_dir_all(at.join(".git")).unwrap();
        at
    }

    fn named(name: &str, at: &Path) -> Checkout {
        (Some(name.into()), at.into())
    }

    fn whens(list: &List) -> Vec<When> {
        list.all().map(|(_, p)| p.when).collect()
    }

    fn later(list: &List) -> Vec<bool> {
        let later = |w: When| matches!(w, When::Later { .. });
        whens(list).into_iter().map(later).collect()
    }

    /// A data folder and the file; not thrown away, or neither is the file's folder kept.
    fn place() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let file = root.join(FILE);
        (d, root, file)
    }

    #[test]
    fn the_table_of_a_project_lists_every_legal_move_and_no_other() {
        let (t, at) = (DateTime::UNIX_EPOCH, Utc::now());
        let later = Some(When::Later { time: at });
        let old = Some(When::Later { time: t });
        let (first, new) = (true, false);
        let listed = |first| Event::Listed { at, first };
        for (from, event, to) in [
            (None, listed(first), Some(When::FromStart)),
            (None, listed(new), later),
            (None, Event::Gone, None),
            (Some(When::FromStart), listed(new), None),
            (Some(When::FromStart), Event::Gone, Some(When::Away)),
            (old, listed(new), None),
            (old, Event::Gone, Some(When::Away)),
            (Some(When::Away), listed(new), later),
            (Some(When::Away), Event::Gone, None),
        ] {
            assert_eq!(next(from, event), to, "{from:?} {event:?}");
        }
    }

    #[test]
    fn a_project_is_from_the_start_or_later_and_away_only_when_no_list_has_it() {
        let (_d, dir, file) = place();
        let (a, b) = (repo(&dir, "a"), repo(&dir, "b"));
        let (a, b) = (named("acme/a", &a), named("acme/b", &b));
        let note = |all: &[Checkout]| super::note(&file, &dir, all, false).unwrap();
        assert_eq!(whens(&note(std::slice::from_ref(&a))), [When::FromStart]);
        let both = [a.clone(), b.clone()];
        let two = note(&both);
        assert_eq!(later(&two), [false, true]);
        assert_eq!(note(&both), two, "nothing moves by itself");
        assert_eq!(read(&file), two);
        assert_eq!(whens(&note(&[]))[0], When::Away);
        // Connected again: later than before, and never `from_start`.
        let again = note(&both);
        assert_eq!(later(&again), [true, true]);
        assert!(again.newest() > two.newest());
    }

    /// (c) A disk that is not mounted: its project stands in the lists and does not resolve.
    #[test]
    fn a_project_whose_folder_is_away_for_a_while_does_not_move() {
        let (_d, dir, file) = place();
        let (a, b) = (repo(&dir, "a"), repo(&dir, "disk/b"));
        let start = [named("acme/a", &a)];
        let all = [named("acme/a", &a), named("acme/b", &b)];
        for first in [&start[..], &all[..]] {
            let _ = std::fs::remove_file(&file);
            note(&file, &dir, first, false).unwrap();
            let before = note(&file, &dir, &all, false).unwrap();
            std::fs::rename(dir.join("disk"), dir.join("out")).unwrap();
            assert_eq!(note(&file, &dir, &all, false).unwrap(), before);
            // Taken away while the disk is out: that is written, and so it is away.
            let gone = note(&file, &dir, &start, false).unwrap();
            assert!(whens(&gone).contains(&When::Away));
            write(
                &file,
                &before.all().map(|(k, p)| (k.clone(), p.clone())).collect(),
            )
            .unwrap();
            std::fs::rename(dir.join("out"), dir.join("disk")).unwrap();
            assert_eq!(note(&file, &dir, &all, false).unwrap(), before);
        }
    }

    /// Only the host with the flag knows of one without a name: another instance says nothing of it.
    #[test]
    fn a_flag_without_a_name_is_not_taken_away_by_another_instance() {
        let (_d, dir, file) = place();
        let a = repo(&dir, "a");
        let mine = note(&file, &dir, &[(None, a.clone())], false).unwrap();
        assert_eq!(mine.all().next().unwrap().1.name, "a");
        assert_eq!(note(&file, &dir, &[], false).unwrap(), mine);
        let named = note(&file, &dir, &[named("acme/a", &a)], false).unwrap();
        let one = named.all().next().unwrap().1;
        assert_eq!((&*one.name, one.when), ("acme/a", When::FromStart));
        assert_eq!(whens(&note(&file, &dir, &[], false).unwrap()), [When::Away]);
    }

    /// (a) `passes_by` needs a folder that is not thrown away: this crate's own build output.
    #[test]
    fn a_scratch_host_writes_nothing() {
        let (_d, dir, _) = place();
        let a = [named("acme/a", &repo(&dir, "a"))];
        let kept = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        if !kept.is_dir() || crate::scratch_host::disposable(&kept).is_some() {
            return;
        }
        let kept = tempfile::tempdir_in(kept).unwrap();
        let file = kept.path().join(FILE);
        assert_eq!(note(&file, &dir, &a, false), Ok(List::NoFile));
        assert!(!file.exists());
        std::fs::write(&file, "{").unwrap();
        mend(&file, &dir, &a).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"{", "a scratch `setup`");
    }

    /// (b), and the project that is connected and not noted yet.
    #[test]
    fn no_file_is_not_no_entry_and_no_entry_counts_only_where_it_is_connected() {
        let (_d, dir, _) = place();
        let repo = repo(&dir, "a");
        let at = folder(&repo).unwrap();
        let empty = List::Known(Projects::new());
        let away = List::Known([project(&repo, "acme/shop", When::Away)].into());
        LISTED.set(Some(vec![named("acme/shop", &repo)]));
        assert_eq!(empty.age(Some(&at)), Age::Computers, "a scratch host's");
        for (connected, want) in [
            (Some(&[&*repo][..]), Age::Older),
            (Some(&[][..]), Age::Computers),
            (None, Age::Older),
        ] {
            let _list = not_noted(connected);
            assert_eq!(empty.age(Some(&at)), want, "{connected:?}");
            assert_eq!(List::NoFile.age(Some(&at)), Age::Computers);
            assert_eq!(
                away.age(Some(&at)),
                want,
                "connected again, not noted: {connected:?}"
            );
            assert_eq!(List::Unknown("x".into()).age(Some(&at)), Age::Older);
        }
    }

    #[test]
    fn a_list_that_cannot_be_written_or_read_moves_nothing_and_setup_puts_it_right() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_d, dir, file) = place();
        let (a, b) = (
            named("acme/a", &repo(&dir, "a")),
            named("acme/b", &repo(&dir, "b")),
        );
        note(&file, &dir, std::slice::from_ref(&a), false).unwrap();
        let both = [a, b];
        let rights = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m));
        rights(0o500).unwrap();
        let failed = note(&file, &dir, &both, false);
        rights(0o700).unwrap();
        // Root writes there all the same.
        if let Err(why) = failed {
            assert!(why.contains("cannot be written"), "{why}");
        }
        note(&file, &dir, &both[..1], false).unwrap();
        std::fs::write(&file, "{").unwrap();
        assert!(matches!(
            note(&file, &dir, &both, false),
            Ok(List::Unknown(_))
        ));
        assert_eq!(std::fs::read(&file).unwrap(), b"{");
        // It cannot be written now either: no file would make all of it `from_start`.
        let tmp = file.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        assert!(mend(&file, &dir, &both).is_err());
        assert!(matches!(read(&file), List::Unknown(_)));
        std::fs::remove_dir(&tmp).unwrap();
        mend(&file, &dir, &both).unwrap();
        let list = read(&file);
        assert_eq!(later(&list), [true, true]);
        assert!(list.all().all(|(_, p)| p.asked));
        mend(&file, &dir, &[]).unwrap();
        assert_eq!(read(&file), list, "one that can be read is left alone");
    }

    /// A computer without a battery for its clock, right after its start.
    #[test]
    fn a_clock_that_is_behind_writes_no_time() {
        let (_d, dir, file) = place();
        let (a, b) = (repo(&dir, "a"), repo(&dir, "b"));
        let both = [named("acme/a", &a), named("acme/b", &b)];
        let behind = since::tests::fleet_comes_later();
        let first = note(&file, &dir, &both[..1], false).unwrap();
        assert_eq!(whens(&first), [When::FromStart], "this needs no time");
        assert_eq!(note(&file, &dir, &both, false).unwrap(), first);
        let away = note(&file, &dir, &[], false).unwrap();
        assert_eq!(note(&file, &dir, &both, false).unwrap(), away);
        drop(behind);
        assert_eq!(
            later(&note(&file, &dir, &both, false).unwrap()),
            [true, true]
        );
    }

    /// Its main checkout lies on a disk that is out: it may be of any project.
    #[test]
    fn a_tree_whose_repository_cannot_be_found_goes_by_the_latest_connection() {
        let (_d, dir, _) = place();
        let one = |name, when| project(&repo(&dir, name), name, when);
        let time = Utc::now();
        let hour = TimeDelta::hours(1);
        let start = one("a", When::FromStart);
        let old = one("b", When::Later { time: time - hour });
        let new = one("c", When::Later { time });
        assert_eq!(
            List::Known([start.clone()].into()).age(None),
            Age::Computers
        );
        assert_eq!(
            List::Known([start, old, new].into()).age(None),
            Age::Since(time)
        );
    }

    #[test]
    fn a_project_is_asked_about_once_whatever_becomes_of_it() {
        let (_d, dir, file) = place();
        let a = repo(&dir, "a");
        let all = [named("acme/a", &a)];
        let it = BTreeSet::from([key(&folder(&a).unwrap())]);
        note(&file, &dir, &[], false).unwrap();
        note(&file, &dir, &all, false).unwrap();
        assert_eq!(ask(&file, &it), Ok(true));
        assert_eq!(ask(&file, &it), Ok(false), "the other instance");
        note(&file, &dir, &[], false).unwrap();
        let back = note(&file, &dir, &all, false).unwrap();
        assert!(back.later().all(|(_, p, _)| p.asked));
        assert_eq!(ask(&file, &it), Ok(false));
        // Where a card was made before there was this file.
        std::fs::remove_file(&file).unwrap();
        let first = note(&file, &dir, &all, true).unwrap();
        assert!(
            first
                .all()
                .all(|(_, p)| p.asked && p.when == When::FromStart)
        );
    }
}
