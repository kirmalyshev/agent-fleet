//! What an agent program's account and sessions tell: where its quota is read, when that holds a
//! spawn, which provider it is pointed at, and whose session files it leaves. Here is what the
//! programs share, and the questions the fleet asks by `kind`; an unknown kind gets the answer
//! that stands here. The files and processes are read in `quota.rs` and `host/quota.rs`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::Program;
use crate::event::AgentQuota;

pub(crate) struct Account {
    pub quota: Quota,
    pub gate: Gate,
    /// Whether a rate limit seen on one agent holds every agent of the program on its host: it is
    /// the login's, not the turn's (#297).
    pub shared_rate_limit: bool,
    /// Whether a profile that sets the program's own folder (`Start::home`) names another account.
    /// Only `Quota::StatusLine` is read for each of them; any other is read for the stock one.
    pub account_per_home: bool,
    /// The provider the arguments and variables of a profile point it at. `None`: the fleet does
    /// not know how it is pointed at one, so no key of its profiles is ever sent.
    pub endpoint: Option<FindEndpoint>,
    pub sessions: Sessions,
}

/// Where a program's quota on this machine is read.
pub(crate) enum Quota {
    /// Nowhere: its agents are held only by what their screens say.
    Unread,
    /// In the newest file the program itself writes.
    File(QuotaFile),
    /// In the answer of a run of it.
    Probe(QuotaProbe),
    /// In the file the fleet's own status line for Claude Code writes, one per account
    /// (`quota::statusline`).
    StatusLine,
}

pub(crate) struct QuotaFile {
    pub dir: fn() -> Option<PathBuf>,
    /// The start of the file's name, and its extension.
    pub name: (&'static str, &'static str),
    /// Only this many bytes at its end are read, from a line's start. `None`: all of it.
    pub last: Option<u64>,
    /// `(host, text)`; `None` when the text tells nothing.
    pub read: fn(&str, &str) -> Option<AgentQuota>,
    /// A run of the program that makes it write the file anew.
    pub refresh: Option<Run>,
}

pub(crate) struct QuotaProbe {
    pub run: Run,
    /// `(host, output, read_at)`, of its stdout, then of its stderr.
    pub read: fn(&str, &str, DateTime<Utc>) -> Option<AgentQuota>,
}

/// A run of the program itself, with these arguments, at most every `every` and for `limit`.
pub(crate) struct Run {
    pub args: &'static [&'static str],
    pub every: Duration,
    pub limit: Duration,
}

/// When the program's quota report holds a spawn.
pub(crate) enum Gate {
    /// When it says that the account is spent, or is older than its reset.
    Spent,
    /// Also when too little is left, and when there is no fresh report.
    Floors(Floors),
}

/// For an account that all agents of a host share and a few can drain in one session.
pub(crate) struct Floors {
    /// An older report is none.
    pub stale: chrono::Duration,
    /// In the order they are checked.
    pub windows: &'static [Floor],
}

/// One window of a report that a session may not start under.
pub(crate) struct Floor {
    /// Its name in the report, and in a refusal.
    pub window: &'static str,
    pub label: &'static str,
    /// What must be left, in percent.
    pub min_left: f64,
    /// Less is enough when the window resets within this.
    pub near_reset: Option<chrono::Duration>,
    /// `Some(prefix)`: a report without this window passes this floor, and the others decide.
    /// Not when it has a window named `prefix…` that no floor knows: that may be this one,
    /// renamed. `None`: a report without it is refused.
    pub may_be_absent: Option<&'static str>,
}

/// Where a profile sends its requests, and the variable that holds the key for it.
#[derive(Debug, PartialEq)]
pub(crate) struct Endpoint {
    pub url: String,
    pub key_var: String,
}

/// `(args, env)` of a profile.
pub(crate) type FindEndpoint = fn(&[String], &BTreeMap<String, String>) -> Option<Endpoint>;

/// Whose session files a program leaves on a host. A format, so another program that writes the
/// same files gives the same answer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sessions {
    /// The fleet does not know: no tokens are counted, and a retire leaves them.
    Unknown,
    /// Claude Code's transcripts (`transcripts.rs`), which hold the tokens too (`tokens.rs`).
    Claude,
    /// Devin's database (`devin.rs`).
    Devin,
}

fn account(kind: &str) -> Option<&'static Account> {
    Program::of(kind).map(|p| &p.account)
}

pub(crate) fn sessions_of(kind: &str) -> Sessions {
    account(kind).map_or(Sessions::Unknown, |a| a.sessions)
}

pub(crate) fn shares_rate_limit(kind: &str) -> bool {
    account(kind).is_some_and(|a| a.shared_rate_limit)
}

/// The floors of the program, if it has any. A `kind` that names one of several accounts has none.
pub(crate) fn floors(kind: &str) -> Option<&'static Floors> {
    match &account(kind)?.gate {
        Gate::Floors(floors) => Some(floors),
        Gate::Spent => None,
    }
}

/// The folder in `env` that makes a profile of `kind` another account than the program's stock
/// one. Only the tilde spelling of the stock folder is known here: every machine must compute the
/// same answer, and an absolute home path means something on one of them.
pub(crate) fn own_account<'a>(kind: &str, env: &'a BTreeMap<String, String>) -> Option<&'a str> {
    let program = Program::of(kind).filter(|p| p.account.account_per_home)?;
    let (var, dot) = program.start.home?;
    let dir = env.get(var).filter(|d| !d.is_empty())?;
    // `Path` equality ignores a trailing slash.
    let stock = std::path::Path::new("~").join(dot);
    (*std::path::Path::new(dir) != *stock).then_some(dir)
}

/// A timestamp: unix seconds (or millis, over 1e12), or an RFC 3339 string.
pub(crate) fn ts(v: &Value) -> Option<DateTime<Utc>> {
    if let Some(n) = v.as_i64() {
        let (s, n) = if n > 1_000_000_000_000 {
            (n / 1000, (n % 1000) * 1_000_000)
        } else {
            (n, 0)
        };
        DateTime::from_timestamp(s, n as u32)
    } else {
        ts_str(v.as_str()?)
    }
}

pub(super) fn ts_str(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}
