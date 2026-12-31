//! Since when this machine has a fleet (#2968): one file in the root of the data folder, for
//! every instance on it, so that what a person had there before can be told from what the fleet
//! made. A state machine (docs/STATE-MACHINES.md). What is older the fleet neither removes nor
//! stops by itself: `here` answers for programs, `sweep::before_fleet` for worktrees and folders,
//! and `tests/before_fleet.rs` counts the places that must ask.
//!
//! The machine is one user account: the folder is under its home. In doubt a thing is older than
//! the fleet, and stays.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::client::Paths;
use crate::scratch_host::disposable;

const FILE: &str = "fleet-since.json";

/// The day this file came to be: a clock before it is wrong, and a line written by it would lie
/// before things the person already had.
const FIRST_DAY: &str = "2026-12-30T00:00:00Z";

/// How close after the line a program's start still counts as before it. Linux gives a start in
/// ticks since the boot, and the boot in whole seconds that move when the clock is set, so a
/// start can read some seconds late.
const START_SLACK: TimeDelta = TimeDelta::seconds(10);

/// What the file says. `NoFile` and `Unknown` are read, never written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Line {
    /// `setup` began here, and no host has started since.
    SetUp { time: DateTime<Utc> },
    /// A new installation, on which a host has started.
    Since { time: DateTime<Utc> },
    /// A host ran here before there was this file.
    Existing,
    /// `setup --remove` took the last fleet away.
    TakenAway { time: DateTime<Utc> },
    #[serde(skip)]
    NoFile,
    /// Unreadable, or a state of a later version; why.
    #[serde(skip)]
    Unknown(String),
}

/// `ran`: a host has run here at some time.
#[derive(Clone, Copy, Debug)]
enum Event {
    /// `setup`, after the person's yes and before it starts anything.
    Setup { at: DateTime<Utc>, ran: bool },
    /// A host, before it makes its first file.
    Host { at: DateTime<Utc>, ran: bool },
    /// The last fleet of the machine is gone.
    TakenAway { at: DateTime<Utc>, ran: bool },
}

/// The transition table: a pair it does not list is refused. No I/O, no clock.
fn next(line: &Line, event: Event) -> Option<Line> {
    use {Event as E, Line as L};
    match (line, event) {
        (L::NoFile, E::Setup { ran: true, .. } | E::Host { ran: true, .. }) => Some(L::Existing),
        // A setup that was left before any host started is begun anew: what was made in between
        // is the person's.
        (L::NoFile | L::SetUp { .. } | L::TakenAway { .. }, E::Setup { at, .. }) => {
            Some(L::SetUp { time: at })
        }
        // The clock was ahead when this was written. Only `setup` puts it right: a clock that is
        // behind for a moment at boot would let a host move the line before the person's things.
        (L::Since { time }, E::Setup { at, .. }) if at < *time => Some(L::Since { time: at }),
        (L::NoFile | L::TakenAway { .. }, E::Host { at, .. }) => Some(L::Since { time: at }),
        (L::SetUp { time }, E::Host { .. }) => Some(L::Since { time: *time }),
        // The way out of a line nobody can read: what is there now stays, what comes is the
        // fleet's to clean up.
        (L::Unknown(_), E::Setup { at, .. }) => Some(L::SetUp { time: at }),
        (L::NoFile, E::TakenAway { ran: false, .. }) => None,
        (L::NoFile | L::SetUp { .. } | L::Since { .. } | L::Existing, E::TakenAway { at, .. }) => {
            Some(L::TakenAway { time: at })
        }
        _ => None,
    }
}

impl Line {
    /// Whether a thing made at `made` is older than the fleet; `None`: nobody can say when. At
    /// the same moment it is: a file system may cut a time down to the second.
    pub(crate) fn older(&self, made: Option<DateTime<Utc>>) -> bool {
        match (self, made) {
            (Line::Existing, _) => false,
            (Line::SetUp { time } | Line::Since { time }, Some(made)) => made <= *time,
            _ => true,
        }
    }

    /// `older` for a program by its start time.
    pub(crate) fn older_program(&self, started: Option<DateTime<Utc>>) -> bool {
        self.older(started.map(|s| s - START_SLACK))
    }

    /// The start of a fleet that runs here and knows when it began.
    pub(crate) fn began(&self) -> Option<DateTime<Utc>> {
        match self {
            Line::Since { time } => Some(*time),
            _ => None,
        }
    }

    pub(crate) fn time(&self) -> Option<DateTime<Utc>> {
        match self {
            Line::SetUp { time } | Line::Since { time } | Line::TakenAway { time } => Some(*time),
            _ => None,
        }
    }

    /// One plain line for `doctor`.
    pub(crate) fn said(&self) -> String {
        let at = self
            .time()
            .map_or_else(String::new, |t| t.format("%Y-%m-%d %H:%M UTC").to_string());
        match self {
            Line::SetUp { .. } => {
                format!("setup began here on {at}, and no host has started since")
            }
            Line::Since { .. } => format!("this computer has a fleet since {at}"),
            Line::Existing => "no record of when the fleet started here, so what was here before \
                               it cannot be told: the 3 days hold for every worktree"
                .into(),
            Line::TakenAway { .. } => format!("the fleet was taken off this computer on {at}"),
            Line::NoFile => "not noted yet since when this computer has a fleet: the next start \
                             of the host does it"
                .into(),
            Line::Unknown(_) => "not known since when this computer has a fleet".into(),
        }
    }

    /// What a person is to look at, and what follows from it.
    pub(crate) fn wrong(&self, now: DateTime<Utc>) -> Option<String> {
        match self {
            Line::Unknown(why) => Some(format!(
                "{why}. The fleet cannot tell what was here before it, so it deletes no worktree \
                 and stops no program by itself. Run `agent-fleet setup`"
            )),
            Line::SetUp { .. } | Line::Since { .. } if self.older(Some(now)) => Some(
                "that time lies ahead of this computer's clock, so what is made now counts as \
                 older than the fleet, which leaves it alone. Once the clock is right, \
                 `agent-fleet setup` sets it to that moment"
                    .into(),
            ),
            _ => None,
        }
    }
}

/// The root of the data folder, which every instance on this machine shares, `AGENT_FLEET_HOME`
/// or not; for a user without a home, the folder of the instance itself.
pub(crate) fn base(data_dir: &Path) -> PathBuf {
    Paths::base().unwrap_or_else(|_| data_dir.to_path_buf())
}

pub(crate) fn file(data_dir: &Path) -> PathBuf {
    base(data_dir).join(FILE)
}

pub(crate) fn read(file: &Path) -> Line {
    let unknown = |e: &dyn std::fmt::Display| {
        Line::Unknown(format!("{} cannot be understood: {e}", file.display()))
    };
    match std::fs::read(file) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| unknown(&e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Line::NoFile,
        Err(e) => unknown(&e),
    }
}

/// The line of this machine as a cleanup or a stop reads it, right before it acts. Where a host
/// ran and there is no file, its next start would write `existing`: that is what it reads as, so
/// a host that could not write it goes on cleaning up.
pub(crate) fn here() -> Line {
    #[cfg(test)]
    return tests::pretended();
    #[cfg(not(test))]
    {
        let own = std::env::var_os("AGENT_FLEET_HOME").map(PathBuf::from);
        match Paths::base().ok().or_else(|| own.clone()) {
            Some(base) => seen(&base.join(FILE), own.as_deref()),
            None => Line::Unknown("this user has no home folder".into()),
        }
    }
}

/// `own`: the data folder of an instance that is not under the file's folder.
fn seen(file: &Path, own: Option<&Path>) -> Line {
    let base = file.parent().unwrap_or(file);
    match read(file) {
        Line::NoFile if host_ran(base, own.unwrap_or(base)).unwrap_or(false) => Line::Existing,
        line => line,
    }
}

/// Why the line could not be written, and the way out.
#[derive(Debug)]
pub(crate) struct Unwritten {
    pub why: String,
    pub way_out: String,
}

impl std::fmt::Display for Unwritten {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.why, self.way_out)
    }
}

impl std::error::Error for Unwritten {}

impl Unwritten {
    fn of(file: &Path, e: &std::io::Error) -> Self {
        use std::io::ErrorKind as K;
        let dir = file.parent().unwrap_or(file).display();
        let way_out = match e.kind() {
            K::StorageFull | K::QuotaExceeded => "free some space on that disk".to_string(),
            K::PermissionDenied | K::ReadOnlyFilesystem => {
                format!("make {dir} a folder you may write to")
            }
            _ => format!("see that {dir} is a folder you may write to"),
        };
        Unwritten {
            why: format!(
                "{}, which says since when this computer has a fleet, cannot be written: {e}",
                file.display()
            ),
            way_out,
        }
    }
}

pub(crate) fn first_day() -> DateTime<Utc> {
    FIRST_DAY.parse().expect("a date")
}

/// Sends `event` to the table and writes what it answers, whole or not at all. Of two at once the
/// second reads what the first wrote. Returns the line as it stands now.
fn send(file: &Path, event: Event) -> Result<Line, Unwritten> {
    let failed = |e: &std::io::Error| Unwritten::of(file, e);
    // Most starts change nothing and need no right to write.
    let now = read(file);
    if next(&now, event).is_none() {
        return Ok(now);
    }
    let dir = file.parent().unwrap_or(file);
    std::fs::create_dir_all(dir).map_err(|e| failed(&e))?;
    let _held = crate::lock::lock_blocking(&file.with_extension("lock")).map_err(|e| {
        let io = e.chain().find_map(|c| c.downcast_ref::<std::io::Error>());
        io.map_or_else(|| failed(&std::io::Error::other(format!("{e:#}"))), failed)
    })?;
    let now = read(file);
    let Some(new) = next(&now, event) else {
        return Ok(now);
    };
    if matches!(new, Line::SetUp { .. } | Line::Since { .. })
        && new.time().is_some_and(|t| t < first_day())
    {
        return Err(Unwritten {
            why: "this computer's clock is wrong: it shows a day before this program was made"
                .into(),
            way_out: "set the clock".into(),
        });
    }
    if let Line::Unknown(_) = now {
        // A later version may still read it.
        let aside = file.with_extension(format!("json.{}", Utc::now().format("%Y%m%d%H%M%S")));
        std::fs::rename(file, aside).map_err(|e| failed(&e))?;
    }
    let tmp = file.with_extension("json.tmp");
    let text = serde_json::to_vec(&new).expect("a line is JSON");
    let wrote = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(&text).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, file));
    if let Err(e) = wrote {
        let _ = std::fs::remove_file(&tmp);
        return Err(failed(&e));
    }
    let _ = std::fs::remove_file(asked(file));
    Ok(new)
}

fn asked(file: &Path) -> PathBuf {
    file.with_extension("asked")
}

/// Whether this call is the one that tells the person of a line nobody can read: once for the
/// machine and the line, whatever starts again. `untell` takes it back, and so does a file that
/// can be read again: the next time it breaks is told anew.
fn tell_in(file: &Path, data_dir: &Path) -> bool {
    let base = file.parent().unwrap_or(file);
    if passes_by(data_dir, base) {
        return false;
    }
    if !matches!(read(file), Line::Unknown(_)) {
        let _ = std::fs::remove_file(asked(file));
        return false;
    }
    std::fs::File::create_new(asked(file)).is_ok()
}

pub(crate) fn tell(data_dir: &Path) -> bool {
    tell_in(&file(data_dir), data_dir)
}

/// The card was not sent: the next look tells it.
pub(crate) fn untell(data_dir: &Path) {
    let _ = std::fs::remove_file(asked(&file(data_dir)));
}

/// Whether a host has ever run on this machine: its copy of the log is in an instance's folder.
/// Only a host makes one, and only a host cleans up; a token, a hub's files or a spool are there
/// before the first host too. `Err` when that cannot be told.
fn host_ran(base: &Path, data_dir: &Path) -> Result<bool, Unwritten> {
    let unread = |dir: &Path, e: &dyn std::fmt::Display| Unwritten {
        why: format!(
            "whether this computer already had a fleet cannot be told: {}: {e}",
            dir.display()
        ),
        way_out: "make it a folder you may read".into(),
    };
    let ran = |dir: &Path| {
        let paths = Paths { dir: dir.into() };
        paths.replica().try_exists().map_err(|e| unread(dir, &e))
    };
    // This one first: a fleet that ran here starts whatever else cannot be read.
    let mut failed = match ran(data_dir) {
        Ok(true) => return Ok(true),
        Ok(false) => None,
        Err(e) => Some(e),
    };
    match Paths::instance_dirs_in(base) {
        Some(all) => {
            for (_, dir) in all {
                match ran(Path::new(&dir)) {
                    Ok(true) => return Ok(true),
                    Ok(false) => {}
                    Err(e) => failed = Some(e),
                }
            }
        }
        None => failed = Some(unread(&base.join("instances"), &"it cannot be listed")),
    }
    failed.map_or(Ok(false), Err)
}

/// Whether what runs on `data_dir` writes nothing in `base`: its folder is thrown away and `base`
/// is not (`scratch_host`). Neither needs to be there yet.
pub(crate) fn passes_by(data_dir: &Path, base: &Path) -> bool {
    let thrown = |dir: &Path| {
        let there = dir.ancestors().find(|d| d.canonicalize().is_ok());
        there.is_some_and(|d| disposable(d).is_some())
    };
    thrown(data_dir) && !thrown(base)
}

/// The proof that the line was settled before a host's first look at the machine
/// (`Host::scan_loop` takes it).
pub(crate) struct Settled(());

fn host_in(file: &Path, data_dir: &Path, now: DateTime<Utc>) -> Result<Settled, Unwritten> {
    let base = file.parent().unwrap_or(file);
    if passes_by(data_dir, base) {
        return Ok(Settled(()));
    }
    // With a line that is written the past is not asked: it may be unreadable.
    let ran = match read(file) {
        Line::NoFile => host_ran(base, data_dir)?,
        _ => true,
    };
    match send(file, Event::Host { at: now, ran }) {
        Ok(line) => {
            if let Line::Unknown(why) = line {
                eprintln!("agent-fleet host: {why}");
            }
        }
        Err(e) => {
            let harmless = match read(file) {
                // The next start finds the same again.
                Line::NoFile => ran,
                // The time stands, and the next `setup` moves it on.
                Line::SetUp { .. } => true,
                // Without its line a new installation would read as an old one at the next
                // start, by the log this host is about to make.
                _ => false,
            };
            if !harmless {
                return Err(e);
            }
            eprintln!("agent-fleet host: {e}");
        }
    }
    Ok(Settled(()))
}

/// A host starts; called before it makes its first file. An error is a reason not to start.
pub(crate) fn host_starts(data_dir: &Path) -> anyhow::Result<Settled> {
    Ok(host_in(&file(data_dir), data_dir, Utc::now())?)
}

fn setup_in(file: &Path, data_dir: &Path, now: DateTime<Utc>) -> Result<(), Unwritten> {
    let base = file.parent().unwrap_or(file);
    if passes_by(data_dir, base) {
        return Ok(());
    }
    let ran = match read(file) {
        Line::NoFile => host_ran(base, data_dir)?,
        _ => true,
    };
    match send(file, Event::Setup { at: now, ran }) {
        // An older fleet: the next start finds the same again.
        Err(_) if ran && read(file) == Line::NoFile => Ok(()),
        done => done.map(drop),
    }
}

/// `setup` begins, before it starts a hub or a host. An error is a reason to start neither.
pub(crate) fn setup_begins(data_dir: &Path) -> anyhow::Result<()> {
    Ok(setup_in(&file(data_dir), data_dir, Utc::now())?)
}

/// The last fleet of this machine was taken away; `data_dir` is the one that went last.
pub(crate) fn taken_away(data_dir: &Path) -> anyhow::Result<()> {
    let (file, base) = (file(data_dir), base(data_dir));
    if passes_by(data_dir, &base) {
        return Ok(());
    }
    // Not to be told counts as one that ran: the word that it is gone only protects more.
    let ran = host_ran(&base, data_dir).unwrap_or(true);
    let at = Utc::now();
    send(&file, Event::TakenAway { at, ran })?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    thread_local! {
        static LINE: std::cell::RefCell<Line> = const { std::cell::RefCell::new(Line::Existing) };
    }

    /// The machine a test runs on has a real line: no test reads it. Without a word of the test
    /// it is `existing`, under which all goes by the other rules.
    pub(super) fn pretended() -> Line {
        LINE.with_borrow(Line::clone)
    }

    pub(crate) struct Pretend;

    impl Drop for Pretend {
        fn drop(&mut self) {
            LINE.set(Line::Existing);
        }
    }

    /// A fleet that is here since an hour from now: what a test makes was there before it.
    pub(crate) fn fleet_comes_later() -> Pretend {
        pretend(Line::Since {
            time: Utc::now() + TimeDelta::hours(1),
        })
    }

    /// Under each of these all a test makes stays: a fleet that comes later, and a file nobody
    /// can read.
    pub(crate) fn sparing() -> [Line; 2] {
        let time = Utc::now() + TimeDelta::hours(1);
        [Line::Since { time }, Line::Unknown("x".into())]
    }

    /// A fleet that is here for an hour: what a test makes was made later.
    pub(crate) fn fleet_was_first() -> Pretend {
        pretend(Line::Since {
            time: Utc::now() - TimeDelta::hours(1),
        })
    }

    /// A fleet of ten days: for a test that ages what it makes. macOS moves a birth back to an
    /// earlier time of change.
    pub(crate) fn fleet_of_ten_days() -> Pretend {
        pretend(Line::Since {
            time: Utc::now() - TimeDelta::days(10),
        })
    }

    /// `here` answers `line` on this thread until the value is dropped.
    pub(crate) fn pretend(line: Line) -> Pretend {
        LINE.set(line);
        Pretend
    }

    fn t(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn day(d: u32) -> DateTime<Utc> {
        t(&format!("2027-01-{d:02}T09:00:00.5Z"))
    }

    /// A data folder of its own, and the file in it.
    fn machine() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        (dir, file)
    }

    fn host_runs_in(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("replica.db"), "").unwrap();
    }

    #[test]
    fn the_table_lists_every_legal_move_and_no_other() {
        let (time, at) = (day(5), day(9));
        let lines = [
            Line::NoFile,
            Line::SetUp { time },
            Line::Since { time },
            Line::Existing,
            Line::TakenAway { time },
            Line::Unknown("x".into()),
        ];
        let events = |at| {
            [false, true].into_iter().flat_map(move |ran| {
                [
                    ("setup", Event::Setup { at, ran }),
                    ("host", Event::Host { at, ran }),
                    ("away", Event::TakenAway { at, ran }),
                ]
                .map(|(name, e)| (name, ran, e))
            })
        };
        let legal = |line: &Line, name: &str, ran: bool, at| match (line, name, ran) {
            (Line::NoFile, "setup", false) => Some(Line::SetUp { time: at }),
            (Line::NoFile, "host", false) => Some(Line::Since { time: at }),
            (Line::NoFile, "setup" | "host", true) => Some(Line::Existing),
            (Line::NoFile, "away", true) => Some(Line::TakenAway { time: at }),
            (Line::SetUp { .. }, "setup", _) => Some(Line::SetUp { time: at }),
            (Line::SetUp { .. }, "host", _) => Some(Line::Since { time }),
            (Line::Since { .. }, "setup", _) if at < time => Some(Line::Since { time: at }),
            (Line::SetUp { .. } | Line::Since { .. } | Line::Existing, "away", _) => {
                Some(Line::TakenAway { time: at })
            }
            (Line::TakenAway { .. } | Line::Unknown(_), "setup", _) => {
                Some(Line::SetUp { time: at })
            }
            (Line::TakenAway { .. }, "host", _) => Some(Line::Since { time: at }),
            _ => None,
        };
        for at in [at, time, day(1)] {
            for line in &lines {
                for (name, ran, event) in events(at) {
                    let want = legal(line, name, ran, at);
                    assert_eq!(next(line, event), want, "{line:?} {event:?}");
                }
            }
        }
    }

    #[test]
    fn a_thing_is_older_up_to_the_very_moment_and_in_doubt() {
        let time = t("2027-01-05T09:00:00.500Z");
        for line in [Line::Since { time }, Line::SetUp { time }] {
            // A file system that keeps whole seconds says .000 of a thing made at .400.
            for made in [
                "2027-01-05T08:59:59Z",
                "2027-01-05T09:00:00Z",
                "2027-01-05T09:00:00.500Z",
            ] {
                assert!(line.older(Some(t(made))), "{made}");
            }
            assert!(!line.older(Some(t("2027-01-05T09:00:00.501Z"))));
            assert!(line.older(None));
        }
        assert!(!Line::Existing.older(None));
        assert!(!Line::Existing.older(Some(day(1))));
        for line in [
            Line::NoFile,
            Line::TakenAway { time },
            Line::Unknown("x".into()),
        ] {
            assert!(line.older(Some(day(20))) && line.older(None), "{line:?}");
        }
    }

    #[test]
    fn the_file_keeps_the_fraction_and_reads_back() {
        let (_dir, file) = machine();
        let data = file.parent().unwrap();
        host_in(&file, data, day(5)).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text,
            r#"{"state":"since","time":"2027-01-05T09:00:00.500Z"}"#
        );
        assert_eq!(read(&file), Line::Since { time: day(5) });
        for (text, line) in [
            (r#"{"state":"existing"}"#, Line::Existing),
            (
                r#"{"state":"set_up","time":"2027-01-05T09:00:00.5Z"}"#,
                Line::SetUp { time: day(5) },
            ),
            (
                r#"{"state":"taken_away","time":"2027-01-05T09:00:00.5Z"}"#,
                Line::TakenAway { time: day(5) },
            ),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(read(&file), line);
        }
    }

    #[test]
    fn what_cannot_be_understood_is_unknown_and_stays_as_it_is() {
        let (dir, file) = machine();
        for text in ["", "{", r#"{"state":"paused"}"#, r#"{"state":"since"}"#] {
            std::fs::write(&file, text).unwrap();
            let line = read(&file);
            assert!(matches!(line, Line::Unknown(_)), "{text}: {line:?}");
            assert!(line.wrong(day(5)).unwrap().contains("agent-fleet setup"));
            host_in(&file, dir.path(), day(5)).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        }
    }

    /// The one way out of an unknown line; a later version that wrote it reads the new one, as it
    /// is one of the first four states, and its own is kept beside it.
    #[test]
    fn setup_begins_anew_from_a_line_nobody_can_read_and_keeps_the_old_one() {
        let (dir, file) = machine();
        host_runs_in(dir.path());
        let later = r#"{"state":"of_a_later_version","time":"2027-01-01T09:00:00Z","more":1}"#;
        std::fs::write(&file, later).unwrap();
        setup_in(&file, dir.path(), day(5)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            r#"{"state":"set_up","time":"2027-01-05T09:00:00.500Z"}"#
        );
        host_in(&file, dir.path(), day(6)).unwrap();
        assert_eq!(read(&file), Line::Since { time: day(5) });
        let kept = std::fs::read_dir(dir.path()).unwrap().flatten();
        let kept: Vec<_> = kept
            .filter_map(|e| std::fs::read_to_string(e.path()).ok())
            .filter(|text| text == later)
            .collect();
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn a_line_nobody_can_read_is_told_once_and_a_new_one_again() {
        let (dir, file) = machine();
        assert!(!tell_in(&file, dir.path()), "no line is no trouble");
        std::fs::write(&file, "{").unwrap();
        assert!(tell_in(&file, dir.path()));
        assert!(!tell_in(&file, dir.path()), "not at each start");
        setup_in(&file, dir.path(), day(5)).unwrap();
        assert!(!tell_in(&file, dir.path()));
        std::fs::write(&file, "{").unwrap();
        assert!(tell_in(&file, dir.path()), "another time it broke");
        // Readable again with nothing written by the fleet: a newer version is back.
        std::fs::write(&file, r#"{"state":"existing"}"#).unwrap();
        assert!(!tell_in(&file, dir.path()));
        std::fs::write(&file, "{").unwrap();
        assert!(tell_in(&file, dir.path()), "and broke once more");
        assert!(!tell_in(&file, dir.path()));
    }

    #[test]
    fn a_program_that_started_near_the_line_counts_as_older() {
        let line = Line::Since { time: day(5) };
        let after = |s| Some(day(5) + TimeDelta::seconds(s));
        assert!(line.older_program(after(-60)) && line.older_program(after(2)));
        assert!(line.older_program(Some(day(5) + START_SLACK)));
        assert!(!line.older_program(Some(day(5) + START_SLACK + TimeDelta::seconds(1))));
        assert!(line.older_program(None), "a start nobody can read");
        assert!(!Line::Existing.older_program(None));
    }

    /// A host that could not write `existing` goes on; a machine no host ran on protects all.
    #[test]
    fn no_file_reads_as_existing_only_where_a_host_ran() {
        let (dir, file) = machine();
        assert_eq!(seen(&file, None), Line::NoFile);
        let own = tempfile::tempdir().unwrap();
        assert_eq!(seen(&file, Some(own.path())), Line::NoFile);
        host_runs_in(own.path());
        assert_eq!(seen(&file, Some(own.path())), Line::Existing);
        host_runs_in(dir.path());
        assert_eq!(seen(&file, None), Line::Existing);
        std::fs::write(&file, "{").unwrap();
        assert!(matches!(seen(&file, None), Line::Unknown(_)));
    }

    #[test]
    fn a_new_installation_keeps_its_first_time_through_every_start() {
        let (dir, file) = machine();
        // What a hub, a join and a waiting message leave is no trace of a host.
        for name in ["hub", "hub.db", "token", "spool.jsonl"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        setup_in(&file, dir.path(), day(5)).unwrap();
        host_in(&file, dir.path(), day(6)).unwrap();
        host_runs_in(dir.path());
        for d in 7..10 {
            host_in(&file, dir.path(), day(d)).unwrap();
            setup_in(&file, dir.path(), day(d)).unwrap();
            // A clock that is behind at boot does not let a host move it.
            host_in(&file, dir.path(), day(1)).unwrap();
            assert_eq!(read(&file), Line::Since { time: day(5) });
        }
    }

    #[test]
    fn a_setup_that_was_left_begins_anew_also_after_a_removal() {
        let (dir, file) = machine();
        setup_in(&file, dir.path(), day(2)).unwrap();
        setup_in(&file, dir.path(), day(28)).unwrap();
        assert_eq!(read(&file), Line::SetUp { time: day(28) });

        // Removed, with the old host's log still there; setup stopped; a month; setup again.
        host_in(&file, dir.path(), day(28)).unwrap();
        host_runs_in(dir.path());
        let (at, ran) = (t("2027-02-01T00:00:00Z"), true);
        send(&file, Event::TakenAway { at, ran }).unwrap();
        setup_in(&file, dir.path(), t("2027-02-02T00:00:00Z")).unwrap();
        let later = t("2027-03-02T00:00:00Z");
        setup_in(&file, dir.path(), later).unwrap();
        host_in(&file, dir.path(), t("2027-03-03T00:00:00Z")).unwrap();
        assert_eq!(read(&file), Line::Since { time: later });
    }

    #[test]
    fn a_host_that_ran_in_any_instance_makes_it_existing() {
        for at in ["", "instances/other"] {
            let (dir, file) = machine();
            host_runs_in(&dir.path().join(at));
            setup_in(&file, &dir.path().join("instances/new"), day(5)).unwrap();
            assert_eq!(read(&file), Line::Existing, "{at:?}");
        }
    }

    /// `AGENT_FLEET_HOME` set for good: the one file of the machine, and its own log counts.
    #[test]
    fn a_fleet_in_a_folder_of_its_own_uses_the_machines_file() {
        let (_dir, file) = machine();
        let own = tempfile::tempdir().unwrap();
        host_in(&file, own.path(), day(5)).unwrap();
        assert_eq!(read(&file), Line::Since { time: day(5) });
        std::fs::remove_file(&file).unwrap();
        host_runs_in(own.path());
        host_in(&file, own.path(), day(5)).unwrap();
        assert_eq!(read(&file), Line::Existing);
        assert!(!own.path().join(FILE).exists());
    }

    #[test]
    fn a_scratch_host_leaves_the_machines_file_alone() {
        let own = tempfile::tempdir().unwrap();
        let real = Path::new("/usr/share/agent-fleet-test-none");
        assert!(passes_by(own.path(), real));
        assert!(!passes_by(real, real));
        assert!(!passes_by(real, own.path()));
        assert!(!passes_by(own.path(), &own.path().join("not/yet")));
        // It starts, though it could not write there.
        host_in(&real.join(FILE), own.path(), day(5)).unwrap();
        assert!(!real.exists());
    }

    #[test]
    fn two_writers_at_once_leave_the_first_time() {
        let (dir, file) = machine();
        let wrote: Vec<Line> = std::thread::scope(|s| {
            let all: Vec<_> = (1..=16)
                .map(|d| {
                    let file = &file;
                    s.spawn(move || {
                        let event = Event::Host {
                            at: day(d),
                            ran: false,
                        };
                        send(file, event).unwrap()
                    })
                })
                .collect();
            all.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let line = read(&file);
        assert!(matches!(line, Line::Since { .. }), "{line:?}");
        assert!(wrote.iter().all(|w| *w == line), "{wrote:?}");
        assert!(!dir.path().join("fleet-since.json.tmp").exists());
    }

    #[test]
    fn a_full_disk_stops_a_new_fleet_and_not_an_old_one() {
        if !Path::new("/dev/full").exists() {
            return;
        }
        let (dir, file) = machine();
        let full = || {
            let tmp = file.with_extension("json.tmp");
            std::os::unix::fs::symlink("/dev/full", tmp).unwrap();
        };
        full();
        let e = setup_in(&file, dir.path(), day(5)).unwrap_err();
        assert!(e.way_out.contains("free some space"), "{e}");
        assert!(e.why.contains(FILE), "{e}");
        full();
        assert!(host_in(&file, dir.path(), day(5)).is_err());
        assert_eq!(read(&file), Line::NoFile);

        host_runs_in(dir.path());
        full();
        host_in(&file, dir.path(), day(5)).unwrap();
        full();
        setup_in(&file, dir.path(), day(5)).unwrap();
        assert_eq!(read(&file), Line::NoFile);

        // Taken away before: the old log is no reason to go on.
        let time = day(3);
        std::fs::write(
            &file,
            serde_json::to_vec(&Line::TakenAway { time }).unwrap(),
        )
        .unwrap();
        full();
        assert!(host_in(&file, dir.path(), day(5)).is_err());
        // Begun by setup: the time stands, and the host starts.
        std::fs::write(&file, serde_json::to_vec(&Line::SetUp { time }).unwrap()).unwrap();
        full();
        host_in(&file, dir.path(), day(5)).unwrap();
        assert_eq!(read(&file), Line::SetUp { time });
    }

    #[test]
    fn a_folder_nobody_may_write_stops_a_new_fleet_and_says_the_way_out() {
        let (dir, _) = machine();
        let base = dir.path().join("base");
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Root writes everywhere.
        if std::fs::write(base.join("x"), "").is_ok() {
            return;
        }
        let e = setup_in(&base.join(FILE), &base, day(5)).unwrap_err();
        assert!(e.way_out.contains("you may write to"), "{e}");
        assert!(host_in(&base.join(FILE), &base, day(5)).is_err());
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn a_clock_from_before_the_program_writes_no_time() {
        let (dir, file) = machine();
        let old = t("1970-01-01T00:01:00Z");
        for e in [
            setup_in(&file, dir.path(), old).unwrap_err(),
            host_in(&file, dir.path(), old).err().unwrap(),
        ] {
            assert!(e.to_string().contains("clock"), "{e}");
        }
        assert_eq!(read(&file), Line::NoFile);
    }

    #[test]
    fn a_time_ahead_of_the_clock_is_said_and_setup_puts_it_right() {
        let (dir, file) = machine();
        host_in(&file, dir.path(), day(20)).unwrap();
        assert!(read(&file).wrong(day(5)).unwrap().contains("clock"));
        assert_eq!(read(&file).wrong(day(21)), None);
        setup_in(&file, dir.path(), day(5)).unwrap();
        assert_eq!(read(&file), Line::Since { time: day(5) });
    }
}
