//! The host's loop of the machine watch: it reads the machine, asks the judge, and tells.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::oneshot;

use super::{Look, News, Watch, What, ring};
use crate::event::{COORDINATOR, Level, MachineStats, TellKind};
use crate::host::Host;
use crate::platform::MemoryWord;
use crate::state::State;

/// The time between two looks.
const LOOK: Duration = Duration::from_secs(30);
/// How long one reading may take: a machine that is short can hold it for good.
const LIMIT: Duration = Duration::from_secs(20);
/// A reading that failed is stood in for by the one before for this long.
const STANDS: chrono::Duration = chrono::Duration::minutes(3);
/// Those of one kind that hang at a time; with so many no further one is begun.
const HANGING: usize = 3;

/// #3161: the numbers behind the rules, for whoever checks these. In the host's data dir and
/// nowhere else: time, free memory, swap, load, free disk, the system's level (0: none) and the
/// percent waited for memory (-1: none). The oldest line goes when a new one comes. The file goes
/// with the data dir, or by hand; a later version that no longer needs it removes it.
pub(super) const NOTES: &str = "machine-watch.log";
const NOTE_EVERY: chrono::Duration = chrono::Duration::minutes(5);
/// Two weeks of them.
pub(super) const NOTES_KEPT: usize = 14 * 24 * 12;

/// Does something that blocks, with a limit. What hangs or panics is lost alone: the next one is
/// begun beside it. A thread of its own and not one of the runtime's, which would wait for it
/// when the host ends.
pub(super) struct Reader<T> {
    of: &'static str,
    limit: Duration,
    hanging: Vec<oneshot::Receiver<T>>,
}

impl<T: Send + 'static> Reader<T> {
    pub(super) fn new(of: &'static str, limit: Duration) -> Self {
        Self {
            of,
            limit,
            hanging: Vec::new(),
        }
    }

    pub(super) async fn read(&mut self, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        self.hanging
            .retain_mut(|h| matches!(h.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
        if self.hanging.len() >= HANGING {
            return None;
        }
        let (answer, mut reading) = oneshot::channel();
        let begun = std::thread::Builder::new()
            .name("machine-watch".into())
            .spawn(move || answer.send(f()).is_ok());
        let why = match begun {
            Err(e) => e.to_string(),
            Ok(_) => match tokio::time::timeout(self.limit, &mut reading).await {
                Ok(Ok(read)) => return Some(read),
                Ok(Err(_)) => "it panicked".into(),
                Err(_) => {
                    self.hanging.push(reading);
                    format!("not done within {} s", self.limit.as_secs())
                }
            },
        };
        eprintln!("agent-fleet host: machine watch: {}: {why}", self.of);
        None
    }
}

/// The last reading of one kind and when it was.
struct Last<T>(Option<(DateTime<Utc>, T)>);

impl<T: Clone> Last<T> {
    /// `new`, or for a while the one before it.
    fn or_before(&mut self, new: Option<T>, now: DateTime<Utc>) -> Option<T> {
        if let Some(new) = new {
            self.0 = Some((now, new));
        }
        (self.0.as_ref())
            .filter(|(at, _)| now - *at <= STANDS)
            .map(|(_, v)| v.clone())
    }
}

/// `None`: the memory in use could not be read, which reads as 0.
fn read_machine() -> Option<(MachineStats, MemoryWord)> {
    let m = crate::stats::machine_usage();
    (m.memory_total == 0 || m.memory_used > 0).then(|| (m, crate::platform::memory_word()))
}

/// One line more in the notes, the oldest out.
pub(super) fn note(dir: &Path, l: &Look) {
    let mut lines: Vec<String> = std::fs::read_to_string(dir.join(NOTES))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let (level, waiting) = match l.word {
        MemoryWord::Silent => (0, -1.0),
        MemoryWord::Level(level) => (level, -1.0),
        MemoryWord::Waiting(percent) => (0, percent),
    };
    lines.push(format!(
        "{} {} {} {:.2} {} {level} {waiting:.1}",
        l.at.timestamp(),
        l.memory_free.unwrap_or(0),
        l.swap_used,
        l.load1,
        l.disk_free.unwrap_or(0),
    ));
    let from = lines.len().saturating_sub(NOTES_KEPT);
    let text = lines[from..].join("\n") + "\n";
    if let Err(e) = crate::files::write_private(dir, NOTES, text.as_bytes()) {
        eprintln!("agent-fleet host: {NOTES}: {e}");
    }
}

/// The worse of two words, so that a note does not miss what came and went since the last.
fn worse(a: MemoryWord, b: MemoryWord) -> MemoryWord {
    match (a, b) {
        (MemoryWord::Level(x), MemoryWord::Level(y)) => MemoryWord::Level(x.max(y)),
        (MemoryWord::Waiting(x), MemoryWord::Waiting(y)) => MemoryWord::Waiting(x.max(y)),
        (MemoryWord::Silent, b) => b,
        (a, _) => a,
    }
}

/// Whom to tell: the coordinator; while none is up the leads of this machine too.
pub(super) fn receivers(s: &State, host: &str) -> Vec<String> {
    let mut to = vec![COORDINATOR.to_string()];
    if s.coordinator().is_none() {
        let leads = s.roles.iter().filter(|(id, r)| {
            matches!(r.level, Level::DomainLead | Level::ImplementationLead)
                && s.agents.get(id).is_some_and(|a| a.host == host)
        });
        to.extend(leads.map(|(id, _)| id.clone()));
    }
    to
}

/// The heavy jobs that run now, by their command without its arguments.
fn jobs(root: Option<&Path>) -> String {
    let mut jobs: Vec<String> = root
        .map(crate::heavy::jobs)
        .unwrap_or_default()
        .iter()
        .map(crate::load_watch::command)
        .collect();
    jobs.sort();
    jobs.dedup();
    match jobs.is_empty() {
        true => String::new(),
        false => format!(" Heavy jobs running: {}.", jobs.join(", ")),
    }
}

pub(crate) async fn watch_loop(host: Arc<Host>) {
    // A scratch host is not the machine's own: that one rings.
    if host.cfg.scratch.is_some() {
        return std::future::pending().await;
    }
    let dir = host.cfg.data_dir.clone();
    let volume = host.worktree_volume();
    let mut watch = Watch::load(&dir);
    let mut machine = Reader::new("memory and load", LIMIT);
    let mut disk = Reader::new("the disk", LIMIT);
    let mut users = Reader::new("the biggest programs", LIMIT);
    let mut files = Reader::new("its own files", LIMIT);
    let (mut machine_was, mut disk_was) = (Last(None), Last(None));
    // Who held the most when the shortage began to build, in case nobody can be read later.
    let mut early: Option<String> = None;
    let mut noted: Option<DateTime<Utc>> = None;
    let mut worst = MemoryWord::Silent;
    let mut every = tokio::time::interval(LOOK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let (fs, at) = (host.fs, volume.clone());
        let (m, d) = tokio::join!(machine.read(read_machine), disk.read(move || fs(&at)));
        let now = Utc::now();
        let m = machine_was.or_before(m.flatten(), now);
        let d = disk_was.or_before(d.flatten(), now);
        let (m, word) = m.unwrap_or((MachineStats::default(), MemoryWord::Silent));
        let look = Look {
            at: now,
            cores: m.cores,
            load1: m.load1,
            memory_free: (m.memory_total > 0).then(|| m.memory_total.saturating_sub(m.memory_used)),
            memory_total: m.memory_total,
            swap_used: m.swap_used,
            disk_free: d.map(|(_, free, _)| free),
            disk_total: d.map_or(0, |(.., total)| total),
            word,
        };
        worst = worse(worst, word);
        if noted.is_none_or(|n| now - n >= NOTE_EVERY) {
            noted = Some(now);
            let (at, line) = (
                dir.clone(),
                Look {
                    word: worst,
                    ..look
                },
            );
            files.read(move || note(&at, &line)).await;
            worst = MemoryWord::Silent;
        }

        let before = watch.states();
        let news = watch.look(look, host.freeing());
        if !news.is_empty() || watch.memory_builds() && early.is_none() {
            // With no state nobody can be told; what is due stays due.
            let Ok(view) = host.view() else {
                continue;
            };
            for (what, news) in news {
                serve(
                    &host,
                    &view.state,
                    &mut watch,
                    (what, news),
                    &look,
                    &mut users,
                    &early,
                )
                .await;
            }
            if watch.memory_builds() && early.is_none() {
                early = who(&mut users, &host, What::Memory, &look).await;
            }
        }
        if watch.of(What::Memory) == super::Episode::Calm {
            early = None;
        }
        if watch.states() != before {
            let saved = watch.save_later();
            let at = dir.clone();
            files.read(move || saved.save(&at)).await;
        }
    }
}

/// Who uses the most of `what`, as a sentence; `None` when it could not be read in time.
async fn who(
    users: &mut Reader<String>,
    host: &Arc<Host>,
    what: What,
    look: &Look,
) -> Option<String> {
    let view = host.view().ok()?;
    let (now, freeing) = (look.at, host.freeing());
    let (name, root) = (host.cfg.host.clone(), host.cfg.heavy_root.clone());
    let free = look.memory_free.unwrap_or(0);
    let in_use = look.memory_total.saturating_sub(free) + look.swap_used;
    users
        .read(move || match what {
            What::Memory => {
                ring::by_memory(&view.state, &name).words(in_use) + &jobs(root.as_deref())
            }
            What::Load => ring::by_load(&view.state, &name) + &jobs(root.as_deref()),
            What::Disk => {
                let disk = view.state.hosts.get(&name).and_then(|h| h.disk.as_ref());
                ring::by_disk(disk, now) + &ring::freed(freeing)
            }
        })
        .await
}

async fn serve(
    host: &Arc<Host>,
    state: &State,
    watch: &mut Watch,
    (what, news): (What, News),
    look: &Look,
    users: &mut Reader<String>,
    early: &Option<String>,
) {
    let biggest = match news {
        News::Over => String::new(),
        _ => match (who(users, host, what, look).await, early) {
            (Some(now), _) => now,
            (None, Some(early)) if what == What::Memory => {
                format!(" Read when it began, as it cannot be read now:{early}")
            }
            _ => " Who uses the most could not be read.".into(),
        },
    };
    let open: Vec<What> = [What::Memory, What::Disk, What::Load]
        .into_iter()
        .filter(|w| *w != what && watch.has_told(*w))
        .collect();
    let text = ring::said(&host.cfg.host, what, news, look, &biggest, &open);
    let kind = match news {
        News::Over => "INFO",
        _ => TellKind::HighLoad.wire(),
    };
    let mut sent = false;
    for to in receivers(state, &host.cfg.host) {
        sent |= host
            .tell_ref(to, kind, &format!("machine:{}", what.name()), text.clone())
            .await;
    }
    watch.told(what, news, sent);
}

/// One look at a machine with nearly no memory left, told as the loop tells it: whether the
/// episode has it.
#[cfg(test)]
pub(crate) async fn ring_for_test(host: &Arc<Host>, state: &State) -> bool {
    let gone = |s: i64| Look {
        at: DateTime::from_timestamp(1_800_000_000 + s, 0).unwrap(),
        cores: 4,
        load1: 1.0,
        memory_free: Some(1 << 28),
        memory_total: 8 << 30,
        swap_used: 0,
        disk_free: None,
        disk_total: 0,
        word: MemoryWord::Silent,
    };
    let mut watch = Watch::default();
    watch.look(gone(0), host.freeing());
    let mut users = Reader::new("test", LIMIT);
    for due in watch.look(gone(60), host.freeing()) {
        serve(host, state, &mut watch, due, &gone(60), &mut users, &None).await;
    }
    watch.has_told(What::Memory)
}
