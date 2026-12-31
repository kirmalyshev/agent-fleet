//! #3161: the host's watch of its own machine: memory with swap, disk and load, all the time, on
//! every machine and with no setting. It rings the coordinator before the limit, once when a
//! shortage begins, once more when it becomes critical, and once when it is over.
//!
//! This file is the judge: pure, over the looks it is given. The numbers were replayed over a
//! month of `host.health` of two machines; the notes (`serve::NOTES`) are there to check them.

mod ring;
mod serve;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::host::Freeing;
use crate::load_watch::LOAD_PER_CORE;
use crate::platform::MemoryWord;

#[cfg(test)]
pub(crate) use serve::ring_for_test;
pub(crate) use serve::watch_loop;

const GB: u64 = 1_000_000_000;
const GIB: u64 = 1 << 30;

/// Shares of memory are of this much at most: a tenth of a very large machine is no shortage.
const MEMORY_COUNTED: u64 = 40 * GIB;
/// Memory: swap over this share while less than `LITTLE` is free.
const SWAPPED: f64 = 0.30;
const LITTLE: f64 = 0.25;
/// Memory: under `NEAR` a trend counts, when it leads to `GONE`.
const NEAR: f64 = 0.20;
const GONE: f64 = 0.05;
const CRITICAL: f64 = 0.10;
/// Memory is well again over `WELL`, with the swap down to `SWAP_WELL` or `MUCH` free.
const WELL: f64 = 0.15;
const SWAP_WELL: f64 = 0.22;
const MUCH: f64 = 0.30;
/// The percent of the last minute in which something waited for memory (Linux). A first value:
/// no log had it before. The notes show in a week whether it is right.
const WAITING: f64 = 10.0;
/// macOS' own levels: 1 is normal.
const LEVEL_WARNING: u32 = 2;
const LEVEL_CRITICAL: u32 = 4;

/// Disk: bytes free, and the share of the disk each is at most.
const DISK_CRITICAL: (u64, f64) = (2 * GB, 0.02);
const DISK_FLOOR: (u64, f64) = (5 * GB, 0.05);
const DISK_WELL: (u64, f64) = (10 * GB, 0.10);
const DISK_NEAR: (u64, f64) = (15 * GB, 0.15);
/// Disk: how long the host's own sweep has before somebody is rung, and how long it is waited
/// for where none begins.
const SWEEP_HAS: i64 = 10;
const NO_SWEEP: i64 = 25;

/// Load is well again under this per core.
const LOAD_WELL: f64 = 2.0;

/// A trend is read over this many minutes, needs at least `TREND_LEAST` of them, and counts when
/// it leads to the limit within `AHEAD`.
const TREND: i64 = 30;
const TREND_LEAST: i64 = 20;
const AHEAD: f64 = 20.0;
/// All must be well for this many minutes before an episode is over. A disk that fills and is
/// freed all day is one shortage: with an hour, a day of the replay had five.
const OVER: i64 = 60;
const DISK_OVER: i64 = 180;
/// A machine that was out of `Critical` for this many hours rings anew when it is critical again,
/// though the episode never ended: one of memory stood open for 71 hours in the replay.
const ANEW: i64 = 6;
/// No look for this many minutes: the machine slept or the host was stopped. Waits begin anew.
const AWAY: i64 = 5;
/// What was told, in the host's data dir: a restart rings nothing twice and forgets no end. An
/// older host leaves it alone.
const FILE: &str = "machine-watch.json";

/// What one look read of the machine. `None` or 0: it could not be read, which is no shortage.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Look {
    pub at: DateTime<Utc>,
    pub cores: u32,
    pub load1: f64,
    pub memory_free: Option<u64>,
    pub memory_total: u64,
    pub swap_used: u64,
    pub disk_free: Option<u64>,
    pub disk_total: u64,
    pub word: MemoryWord,
}

impl Look {
    /// `bytes` as a share of the memory that counts.
    fn share(&self, bytes: u64) -> f64 {
        bytes as f64 / self.memory_total.clamp(1, MEMORY_COUNTED) as f64
    }

    /// The free memory's share; `None` where it could not be read.
    fn free(&self) -> Option<f64> {
        let free = self.memory_free.filter(|_| self.memory_total > 0)?;
        Some(self.share(free))
    }

    fn free_under(&self, share: f64) -> bool {
        self.free().is_some_and(|f| f < share)
    }

    fn swapped(&self) -> bool {
        self.memory_total > 0 && self.share(self.swap_used) > SWAPPED
    }

    /// The system's own word. macOS' warning can be ordinary: it needs a second sign.
    fn pressed(&self) -> bool {
        match self.word {
            MemoryWord::Silent => false,
            MemoryWord::Waiting(percent) => percent > WAITING,
            MemoryWord::Level(level) => {
                level >= LEVEL_CRITICAL
                    || level >= LEVEL_WARNING && (self.swapped() || self.free_under(LITTLE))
            }
        }
    }

    fn memory_critical(&self) -> bool {
        matches!(self.word, MemoryWord::Level(l) if l >= LEVEL_CRITICAL)
            || self.free_under(CRITICAL)
    }

    fn load(&self) -> Option<f64> {
        (self.cores > 0).then(|| self.load1 / f64::from(self.cores))
    }

    /// A line of this disk: bytes, or the share of a small one.
    fn line(&self, (bytes, share): (u64, f64)) -> u64 {
        bytes.min((self.disk_total as f64 * share) as u64)
    }

    fn disk_under(&self, line: (u64, f64)) -> bool {
        self.disk_total > 0 && self.disk_free.is_some_and(|f| f < self.line(line))
    }
}

/// What is watched; each has an episode of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    Memory,
    Disk,
    Load,
}

impl What {
    fn over(self) -> i64 {
        match self {
            What::Disk => DISK_OVER,
            What::Memory | What::Load => OVER,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            What::Memory => "memory",
            What::Disk => "disk",
            What::Load => "load",
        }
    }
}

/// What somebody is to be told of an episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum News {
    Short,
    Critical,
    Over,
}

/// The worst that was told of an episode. It grows until the episode is over, but for a
/// `Critical` that was left `ANEW` ago: that one is told again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Told {
    #[default]
    Nothing,
    Short,
    Critical {
        /// When it was left; while it lasts, when it was told.
        left: DateTime<Utc>,
    },
}

/// Where an episode stands, with what belongs to that place alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Episode {
    #[default]
    Calm,
    /// A sign is there, and has not held long enough.
    Building,
    Short {
        told: Told,
    },
    Critical {
        told: Told,
    },
    /// All is well since `since`; not yet long enough.
    Easing {
        since: DateTime<Utc>,
        told: Told,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Calm,
    Building,
    Short,
    Critical,
    Easing,
}

impl Phase {
    /// The one table of moves.
    fn may_become(self, to: Phase) -> bool {
        use Phase::*;
        matches!(
            (self, to),
            (Calm, Building)
                | (Building, Calm | Short | Critical)
                | (Short, Critical | Easing)
                | (Critical, Short | Easing)
                | (Easing, Calm | Short | Critical)
        )
    }
}

impl Episode {
    fn phase(self) -> Phase {
        match self {
            Episode::Calm => Phase::Calm,
            Episode::Building => Phase::Building,
            Episode::Short { .. } => Phase::Short,
            Episode::Critical { .. } => Phase::Critical,
            Episode::Easing { .. } => Phase::Easing,
        }
    }

    fn told(self) -> Told {
        match self {
            Episode::Calm | Episode::Building => Told::Nothing,
            Episode::Short { told } | Episode::Critical { told } | Episode::Easing { told, .. } => {
                told
            }
        }
    }

    /// The only writer: a move the table does not list is refused.
    fn go(&mut self, to: Episode) {
        if self.phase().may_become(to.phase()) {
            *self = to;
        }
    }

    fn tell(&mut self, worst: Told) {
        if let Episode::Short { told } | Episode::Critical { told } = self {
            *told = (*told).max(worst);
        }
    }

    /// One look at what `signs` say. The move to `Calm` of an episode that was told waits for
    /// its message ([`Watch::told`]).
    fn step(&mut self, signs: Signs, over: i64, now: DateTime<Utc>) -> Option<News> {
        if signs.any {
            self.go(Episode::Building);
        } else if *self == Episode::Building {
            self.go(Episode::Calm);
        }
        let told = match self.told() {
            Told::Critical { .. } if self.phase() == Phase::Critical => {
                Told::Critical { left: now }
            }
            Told::Critical { left } if now - left >= Duration::hours(ANEW) => Told::Short,
            told => told,
        };
        if signs.critical {
            self.go(Episode::Critical { told });
        } else if signs.short || self.phase() == Phase::Critical && !signs.well {
            self.go(Episode::Short { told });
        } else if signs.well {
            self.go(Episode::Easing { since: now, told });
        } else if let Episode::Easing { since, .. } = self {
            // Neither short nor well: the wait begins again.
            *since = now;
        }
        match *self {
            Episode::Critical { told } if told <= Told::Short => Some(News::Critical),
            Episode::Short { told } if told < Told::Short => Some(News::Short),
            Episode::Easing { since, told } if now - since >= Duration::minutes(over) => {
                if told > Told::Nothing {
                    return Some(News::Over);
                }
                self.go(Episode::Calm);
                None
            }
            _ => None,
        }
    }
}

/// What the looks up to now say of one thing.
#[derive(Debug, Clone, Copy)]
struct Signs {
    /// Something points to a shortage, however short a time.
    any: bool,
    /// It held long enough.
    short: bool,
    critical: bool,
    well: bool,
}

/// A look with what the trend up to it said.
#[derive(Debug, Clone, Copy)]
struct Seen {
    look: Look,
    memory_leads: bool,
    disk_leads: bool,
}

impl Seen {
    fn swapping(&self) -> bool {
        self.look.swapped() && self.look.free_under(LITTLE)
    }

    fn disk_short(&self) -> bool {
        self.look.disk_under(DISK_FLOOR) || self.disk_leads
    }

    fn loaded(&self) -> bool {
        self.look.load().is_some_and(|l| l > LOAD_PER_CORE)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Watch {
    #[serde(default)]
    memory: Episode,
    #[serde(default)]
    disk: Episode,
    #[serde(default)]
    load: Episode,
    /// The last half hour. In memory only: after a restart the waits begin anew.
    #[serde(skip)]
    seen: VecDeque<Seen>,
}

impl Watch {
    /// What was told before; an unreadable note is none.
    pub(crate) fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, dir: &Path) {
        let written = serde_json::to_vec(self)
            .map_err(std::io::Error::from)
            .and_then(|b| crate::files::write_private(dir, FILE, &b));
        if let Err(e) = written {
            eprintln!("agent-fleet host: {FILE}: {e}");
        }
    }

    /// What there is to save, for a thread of its own.
    fn save_later(&self) -> Self {
        Self {
            memory: self.memory,
            disk: self.disk,
            load: self.load,
            seen: VecDeque::new(),
        }
    }

    /// The states alone, to see whether there is something to save.
    fn states(&self) -> [Episode; 3] {
        [self.memory, self.disk, self.load]
    }

    /// Whether somebody was told that `what` is short, in an episode that is not over.
    pub(crate) fn has_told(&self, what: What) -> bool {
        self.of(what).told() > Told::Nothing
    }

    /// Whether a sign of short memory is there that nobody was told of: the biggest users are
    /// read now, while the machine still can.
    fn memory_builds(&self) -> bool {
        self.memory == Episode::Building
    }

    fn of(&self, what: What) -> Episode {
        match what {
            What::Memory => self.memory,
            What::Disk => self.disk,
            What::Load => self.load,
        }
    }

    fn at(&mut self, what: What) -> &mut Episode {
        match what {
            What::Memory => &mut self.memory,
            What::Disk => &mut self.disk,
            What::Load => &mut self.load,
        }
    }

    /// One look: what somebody is to be told now. It stays due until [`Watch::told`] has it.
    pub(crate) fn look(&mut self, look: Look, freeing: Freeing) -> Vec<(What, News)> {
        let now = look.at;
        let gap = self.seen.back().is_some_and(|s| {
            let gone = now - s.look.at;
            gone > Duration::minutes(AWAY) || gone < Duration::zero()
        });
        if gap {
            self.seen.clear();
            for what in [What::Memory, What::Disk, What::Load] {
                if let Episode::Easing { since, .. } = self.at(what) {
                    *since = now;
                }
            }
        }
        self.seen.push_back(Seen {
            look,
            memory_leads: false,
            disk_leads: false,
        });
        self.seen
            .retain(|s| now - s.look.at <= Duration::minutes(TREND));
        let memory_leads = look.free_under(NEAR) && self.leads_to(GONE, |l| l.free());
        let disk_leads = look.disk_under(DISK_NEAR)
            && self.leads_to(look.line(DISK_FLOOR) as f64, |l| {
                l.disk_free.map(|f| f as f64)
            });
        if let Some(last) = self.seen.back_mut() {
            (last.memory_leads, last.disk_leads) = (memory_leads, disk_leads);
        }
        // The host's own message about this full disk went out: that was the ring.
        let said = freeing.said.is_some();
        let mut out = Vec::new();
        for (what, signs) in [
            (What::Memory, self.memory_signs(&look)),
            (What::Disk, self.disk_signs(&look, freeing)),
            (What::Load, self.load_signs(&look)),
        ] {
            let news = self.at(what).step(signs, what.over(), now);
            if what == What::Disk && said && news == Some(News::Short) {
                self.at(what).tell(Told::Short);
                continue;
            }
            out.extend(news.map(|n| (what, n)));
        }
        out
    }

    /// What became of a message: only one that went out moves the episode.
    pub(crate) fn told(&mut self, what: What, news: News, sent: bool) {
        let Some(now) = self.seen.back().map(|s| s.look.at).filter(|_| sent) else {
            return;
        };
        let episode = self.at(what);
        match news {
            News::Short => episode.tell(Told::Short),
            News::Critical => episode.tell(Told::Critical { left: now }),
            News::Over => episode.go(Episode::Calm),
        }
    }

    /// Whether `sign` was there in every look of the last `minutes`.
    fn held(&self, minutes: i64, sign: impl Fn(&Seen) -> bool) -> bool {
        let first = self.seen.iter().rev().take_while(|s| sign(s)).last();
        first
            .zip(self.seen.back())
            .is_some_and(|(f, l)| l.look.at - f.look.at >= Duration::minutes(minutes))
    }

    /// Whether the line through the last half hour falls to `limit` within `AHEAD` minutes.
    fn leads_to(&self, limit: f64, of: impl Fn(&Look) -> Option<f64>) -> bool {
        let points: Vec<(f64, f64)> = self
            .seen
            .iter()
            .filter_map(|s| Some((s.look.at.timestamp() as f64 / 60.0, of(&s.look)?)))
            .collect();
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            return false;
        };
        if last.0 - first.0 < TREND_LEAST as f64 {
            return false;
        }
        let n = points.len() as f64;
        let (x, y) = points
            .iter()
            .fold((0.0, 0.0), |(x, y), p| (x + p.0 / n, y + p.1 / n));
        let (mut both, mut square) = (0.0, 0.0);
        for p in &points {
            both += (p.0 - x) * (p.1 - y);
            square += (p.0 - x) * (p.0 - x);
        }
        let slope = both / square.max(f64::MIN_POSITIVE);
        slope < 0.0 && (last.1 - limit) / -slope <= AHEAD
    }

    fn memory_signs(&self, l: &Look) -> Signs {
        let leads = self.seen.back().is_some_and(|s| s.memory_leads);
        let swapping = l.swapped() && l.free_under(LITTLE);
        let any = l.pressed() || l.memory_critical() || swapping || leads;
        let free = l.free();
        Signs {
            any,
            critical: self.held(1, |s| s.look.memory_critical()),
            short: self.held(5, |s| s.look.pressed())
                || self.held(10, Seen::swapping)
                || self.held(3, |s| s.memory_leads),
            well: !any
                && free.is_some_and(|f| f > WELL && (f > MUCH || l.share(l.swap_used) < SWAP_WELL)),
        }
    }

    fn disk_signs(&self, l: &Look, freeing: Freeing) -> Signs {
        let any = self.seen.back().is_some_and(Seen::disk_short);
        let swept = freeing
            .began
            .is_some_and(|b| l.at - b >= Duration::minutes(SWEEP_HAS));
        let waited = if swept { 5 } else { NO_SWEEP };
        let open = !matches!(self.disk.phase(), Phase::Calm | Phase::Building);
        Signs {
            any,
            // Nearly full: waiting for the sweep would be wrong.
            critical: l.disk_under(DISK_CRITICAL),
            // An episode that is open waits for no sweep.
            short: open && any || self.held(waited, Seen::disk_short),
            well: !any && l.disk_free.is_some() && l.disk_total > 0 && !l.disk_under(DISK_WELL),
        }
    }

    fn load_signs(&self, l: &Look) -> Signs {
        Signs {
            any: self.seen.back().is_some_and(Seen::loaded),
            critical: false,
            short: self.held(15, Seen::loaded),
            well: l.load().is_some_and(|l| l < LOAD_WELL),
        }
    }
}
