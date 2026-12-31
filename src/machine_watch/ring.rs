//! The message of the machine watch: its words, and who uses the most. It goes into the hub's
//! log, so it names programs and never an argument, a title or a folder of a process.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};

use super::{DISK_WELL, GB, GIB, LITTLE, Look, MEMORY_COUNTED, News, What};
use crate::event::DiskReport;
use crate::host::Freeing;
use crate::load_watch::LOAD_PER_CORE;
use crate::platform::MemoryWord;
use crate::scan::{Attrib, Procs, Whose};
use crate::state::State;

/// The most programs a message names.
const NAMED: usize = 5;
/// The time between the two readings of processor time.
const BETWEEN: std::time::Duration = std::time::Duration::from_secs(3);

/// The program's name alone: no folder, and nothing of a title a process gave itself.
pub(super) fn plain(name: &str) -> String {
    let base = name.split(':').next().unwrap_or(name);
    let base = base.rsplit('/').next().unwrap_or(base).trim();
    if base.is_empty() { "?" } else { base }.to_string()
}

/// The programs that hold the most, the largest first.
#[derive(Debug, Default)]
pub(super) struct Users {
    /// Name, bytes, and how many of them are of the fleet's processes.
    top: Vec<(String, u64, u64)>,
    /// Processes of which only the part in memory is known, not what is swapped.
    partly: usize,
}

/// Name, bytes, whether it is the fleet's, whether it could be read whole: summed by name.
pub(super) fn biggest(all: impl IntoIterator<Item = (String, u64, bool, bool)>) -> Users {
    let mut by_name: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut partly = 0;
    for (name, bytes, fleets, whole) in all {
        let sum = by_name.entry(plain(&name)).or_default();
        sum.0 += bytes;
        sum.1 += if fleets { bytes } else { 0 };
        partly += usize::from(!whole);
    }
    let mut top: Vec<_> = by_name.into_iter().map(|(n, (b, f))| (n, b, f)).collect();
    top.sort_by_key(|(_, bytes, _)| std::cmp::Reverse(*bytes));
    top.truncate(NAMED);
    Users { top, partly }
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GIB as f64)
}

/// ` (the fleet's)`, how much of it is, or nothing.
fn whose(all: u64, fleets: u64, said: impl Fn(u64) -> String) -> String {
    match fleets {
        0 => String::new(),
        f if f == all => " (the fleet's)".into(),
        f => format!(" ({} of it the fleet's)", said(f)),
    }
}

impl Users {
    /// `in_use`: the machine's memory and swap in use, so that a list that is not whole shows.
    pub(super) fn words(&self, in_use: u64) -> String {
        let named: Vec<String> = self
            .top
            .iter()
            .map(|(n, b, f)| format!("{n} {}{}", gib(*b), whose(*b, *f, gib)))
            .collect();
        let sum = self.top.iter().map(|(_, b, _)| b).sum();
        let mut out = format!(
            " Biggest programs, in memory and swap: {}; together {} of the {} in use.",
            named.join(", "),
            gib(sum),
            gib(in_use)
        );
        match self.partly {
            0 => {}
            1 => out += " 1 process could be read only in part, without what of it is swapped.",
            n => {
                out += &format!(
                    " {n} processes could be read only in part, without what of them is swapped."
                );
            }
        }
        out
    }
}

/// The pids whose marks name an agent of this fleet.
fn fleets<'a>(state: &'a State, host: &str, procs: &'a Procs) -> impl Fn(u32) -> bool + 'a {
    let attrib = Attrib::of(state, host, procs, Vec::new(), crate::scan::env_mark);
    move |pid| matches!(attrib.whose(procs, pid), Whose::Agent(_))
}

/// Who holds the most memory now. Blocks.
pub(super) fn by_memory(state: &State, host: &str) -> Users {
    let procs = Procs::read();
    let ours = fleets(state, host, &procs);
    biggest(procs.0.iter().map(|(&pid, p)| {
        let held = crate::platform::memory_held(pid);
        let name = crate::platform::program_name(pid).unwrap_or_else(|| p.name.clone());
        let whole = held.is_some() || p.zombie;
        (name, held.unwrap_or(p.rss_kb * 1024), ours(pid), whole)
    }))
}

/// Who computes the most now, in cores. Blocks for `BETWEEN`.
pub(super) fn by_load(state: &State, host: &str) -> String {
    let before: HashMap<_, _> = Procs::read()
        .0
        .into_iter()
        .map(|(pid, p)| ((pid, p.started), p.cpu_ms))
        .collect();
    let began = std::time::Instant::now();
    std::thread::sleep(BETWEEN);
    let procs = Procs::read();
    let ms = began.elapsed().as_millis().max(1) as f64;
    let ours = fleets(state, host, &procs);
    let users = biggest(procs.0.iter().filter_map(|(&pid, p)| {
        let spent = p.cpu_ms.saturating_sub(*before.get(&(pid, p.started))?);
        let name = crate::platform::program_name(pid).unwrap_or_else(|| p.name.clone());
        Some((name, spent, ours(pid), true))
    }));
    let cores = |spent: u64| format!("{:.1}", spent as f64 / ms);
    let named: Vec<String> = users
        .top
        .iter()
        .filter(|(_, spent, _)| *spent > 0)
        .map(|(n, b, f)| format!("{n} {}{}", cores(*b), whose(*b, *f, cores)))
        .collect();
    if named.is_empty() {
        return String::new();
    }
    format!(
        " Biggest programs, in cores used over {} s: {}.",
        BETWEEN.as_secs(),
        named.join(", ")
    )
}

/// What fills the disk, by kind: the folders' own names can be private.
pub(super) fn by_disk(disk: Option<&DiskReport>, now: DateTime<Utc>) -> String {
    let Some(disk) = disk.filter(|d| !d.breakdown.is_empty()) else {
        return String::new();
    };
    let mut kinds: BTreeMap<&str, u64> = BTreeMap::new();
    for entry in &disk.breakdown {
        *kinds.entry(&entry.root).or_default() += entry.bytes;
    }
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    let named: Vec<String> = kinds
        .iter()
        .map(|(kind, bytes)| format!("{kind} {:.1} GB", *bytes as f64 / GB as f64))
        .collect();
    let old = disk
        .breakdown_at
        .map(|at| (now - at).num_hours())
        .filter(|h| *h >= 1)
        .map(|h| format!(", measured {h} h ago"))
        .unwrap_or_default();
    format!(
        " What fills it{old}: {}; `agent-fleet doctor` names the folders.",
        named.join(", ")
    )
}

/// Where somebody finds what they have to decide on. The sweep's card is sent once a day.
const LIST: &str = "what it kept and why is in its `DECIDE disk floor` message of today";

/// What the host itself did about a full disk: nobody is to be asked for what it can do.
pub(super) fn freed(f: Freeing) -> String {
    let at = |t: DateTime<Utc>| t.format("%H:%M UTC").to_string();
    let gb = |b: u64| format!("{:.1} GB", b as f64 / GB as f64);
    match (f.done, f.began) {
        (Some(done), _) if f.freed == 0 => {
            format!(
                " The host looked at {} and found nothing it may delete; {LIST}.",
                at(done)
            )
        }
        (Some(done), _) => format!(
            " The host freed {} and at {} found nothing more it may delete; {LIST}.",
            gb(f.freed),
            at(done)
        ),
        (None, Some(began)) if f.freed == 0 => {
            format!(" The host has been freeing space since {}.", at(began))
        }
        (None, Some(began)) => format!(
            " The host has been freeing space since {}, {} up to now.",
            at(began),
            gb(f.freed)
        ),
        (None, None) => String::new(),
    }
}

fn numbers(l: &Look) -> String {
    let mut out = Vec::new();
    out.push(match l.memory_free {
        Some(f) => format!("{} of {} memory free", gib(f), gib(l.memory_total)),
        None => "memory unknown".into(),
    });
    out.push(format!("swap {} in use", gib(l.swap_used)));
    match l.word {
        MemoryWord::Silent => {}
        MemoryWord::Level(level) => out.push(format!(
            "the system's memory pressure level {level} (1 normal, 2 warning, 4 critical)"
        )),
        MemoryWord::Waiting(percent) => out.push(format!(
            "programs waited for memory {percent:.0}% of the last minute"
        )),
    }
    out.push(match l.disk_free {
        Some(f) => format!(
            "disk {:.1} of {:.0} GB free",
            f as f64 / GB as f64,
            l.disk_total as f64 / GB as f64
        ),
        None => "disk unknown".into(),
    });
    out.extend(l.load().map(|a| format!("load {a:.1} a core")));
    out.join(", ")
}

/// The memory that is to be free before work starts again: with it no rule of numbers rings.
fn memory_wanted(l: &Look) -> u64 {
    (l.memory_total.min(MEMORY_COUNTED) as f64 * LITTLE) as u64
}

/// When work may start again, in the numbers `agent-fleet top` prints.
fn may_start(what: What, l: &Look) -> String {
    match what {
        What::Memory => format!(
            "under {} of memory is used",
            gib(l.memory_total.saturating_sub(memory_wanted(l)))
        ),
        What::Disk => format!(
            "over {:.1} GB of disk is free",
            l.line(DISK_WELL) as f64 / GB as f64
        ),
        What::Load => format!(
            "the load is under {:.0}",
            LOAD_PER_CORE * f64::from(l.cores)
        ),
    }
}

/// Whether the numbers of [`may_start`] are met now.
fn usable(what: What, l: &Look) -> bool {
    match what {
        What::Memory => l.memory_free.is_some_and(|f| f > memory_wanted(l)),
        What::Disk => l.disk_free.is_some_and(|f| f > l.line(DISK_WELL)),
        What::Load => l.load().is_some_and(|a| a < LOAD_PER_CORE),
    }
}

/// The whole message. `users` is a sentence with a space before it, or nothing; `open` is what
/// else has an episode that is not over.
pub(super) fn said(
    host: &str,
    what: What,
    news: News,
    look: &Look,
    users: &str,
    open: &[What],
) -> String {
    let thing = what.name();
    let numbers = numbers(look);
    // An episode stays open long after the machine can be used again: what holds is the numbers.
    let short: Vec<What> = open.iter().copied().filter(|w| !usable(*w, look)).collect();
    let wait = |these: &[What]| {
        let when: Vec<String> = these.iter().map(|w| may_start(*w, look)).collect();
        format!(
            "Start no new agents and no heavy work on {host} for the next hour. Then look again \
             with `agent-fleet top` on that machine: they may start when {}, also before the \
             message that it is over.",
            when.join(" and ")
        )
    };
    let state = match news {
        News::Over => {
            let hours = match what {
                What::Disk => "three hours",
                _ => "an hour",
            };
            let rest = match short[..] {
                [] => "New agents and heavy work may start there.".to_string(),
                _ => {
                    let names: Vec<&str> = short.iter().map(|w| w.name()).collect();
                    format!(
                        "Still short there: {}. {}",
                        names.join(" and "),
                        wait(&short)
                    )
                }
            };
            return format!(
                "MACHINE OK on {host}: {thing} has been well for {hours}. Now: {numbers}. {rest}"
            );
        }
        News::Short => "MACHINE SHORT",
        News::Critical => "MACHINE CRITICAL",
    };
    let is = match (news, what) {
        (_, What::Load) => "has been over 3 a core for a quarter of an hour",
        (News::Critical, What::Disk) => "is nearly full",
        (News::Critical, _) => "is nearly gone",
        (_, What::Disk) => "is getting full",
        _ => "is getting short",
    };
    format!(
        "{state} on {host}: {thing} {is}. Now: {numbers}.{users} {} A program that is not the \
         fleet's only the operator can close: ask by a card. The host stopped nothing.",
        wait(&[&[what], &short[..]].concat())
    )
}
