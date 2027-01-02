//! `agent-fleet hub`: the log, the fold, and the one sequencer for exclusive writes, over HTTP + SSE.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::convert::Infallible;
use std::fs::OpenOptions;
use std::io::Write;
use std::net::SocketAddr;
use std::os::fd::RawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use axum::body::Bytes;
use axum::extract::{
    DefaultBodyLimit, Extension, FromRequest, Path as AxPath, Query, Request, State as AxState,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;

use crate::event::{self, ActorKind, Known, Reject};
use crate::flow;
use crate::follow::{Refusal, file_id, follow_binary, restart_command, version_follows};
use crate::state::{ANSWER_SHOWN, AskState, BOARD_TASK, Ended, SENT_BACK, SENT_BACK_FOR, State};
use crate::stats::{self, Dist};
use crate::store::{Store, UnknownCursor};

mod app;
mod board_fields;
mod book;
mod chats;
mod commit;
mod delta;
mod differs;
mod files;
mod fonts;
mod goals;
mod link;
mod owed;
mod panes;
mod peers;
mod phones;
mod said;
mod say;
mod unread;
mod wait;
mod words;

/// How many recent timings of a posted event the hub keeps for its percentiles.
const TIMINGS: usize = 1000;

pub struct Hub {
    store: Store,
    state: State,
    tx: broadcast::Sender<(String, String)>,
    started: Instant,
    /// Lock wait + validation + append of recent posts, µs.
    post_us: VecDeque<u64>,
    /// Posts by outcome since start: `accepted`, `duplicate`, or the status code.
    outcomes: BTreeMap<&'static str, u64>,
    /// Where asks' pictures are kept, one directory per ask id (#761); `None`: nowhere.
    images: Option<PathBuf>,
    /// Where the board's uploaded files are kept (#1713); `None`: nowhere.
    files: Option<PathBuf>,
    /// `[hub] pane_message_field`, told to the board's page.
    pane_message_field: bool,
    /// The list prices the board shows tokens with (#1721).
    prices: crate::prices::Table,
    /// The phones this hub listens for (#1853); `None`: none.
    phones: Option<phones::Door>,
    /// The hosts that said they bring those files to their agents, and when.
    fetchers: std::collections::HashMap<String, Instant>,
    /// The links to other hubs (#2570).
    peers: peers::Peers,
    /// The log's path when the store has one: `/stats` opens a read-only twin on it, so the
    /// whole-log fold never sits inside this lock (#774).
    db: Option<PathBuf>,
    /// The presses of the goals page the hub remembers (#2191).
    goal_presses: goals::press::Presses,
    /// Completed picture uploads since start; with the names' hash, part of `/board`'s ETag.
    images_version: u64,
    /// The events in the log: counted when it opened and at each append, so that no request
    /// counts them under the lock (#2363).
    events: u64,
    /// This hub process's unique start, part of `/board`'s ETag across restarts.
    board_start: String,
    /// What `look_at_own_host` last found: served beside the state, never stored.
    runs: Option<crate::state::HubRuns>,
    /// What the host on this machine read of the work and the quota, and in which minute the hub
    /// took it from the host's files (#2576).
    rest_read: (u64, Option<crate::idle_work::page::Read>),
    /// Behind a lock of its own: a board is built from a hub nobody changes.
    rest_next: Mutex<crate::idle_work::page::Ranked>,
    /// The newest `/board` body of each mode: without all tasks, and with.
    board_cache: [Option<Built>; 3],
    /// What changed on the board of each mode, for those who ask with `since`.
    board_deltas: [Arc<Mutex<delta::Deltas>>; 3],
    /// What was said of a page whose merged board was not the hub's.
    differs: differs::Said,
    /// The `/board` requests kept until the board is another one.
    waiters: wait::Waiters,
    /// One `/stats` fold at a time; the vitals are computed fresh each answer.
    stats_gate: StatsGate,
    /// The `/flow` answer, folded once at a time and served again for `FLOW_FRESH`.
    flow_gate: StatsGate,
    /// The records `/assess` serves, read once at a time and kept for `ASSESS_FRESH`.
    assess_gate: AssessGate,
    /// The freed-space tally and the log position it has read to (#1715): each `/disk` answer
    /// adds only what the log got since.
    freed: Arc<tokio::sync::Mutex<(crate::freed::Tally, i64)>>,
    /// The same for what the fleet did (#2008), which `GET /did` answers from.
    did: Arc<tokio::sync::Mutex<(crate::did::Tally, i64)>>,
    /// Whole-log folds this hub has run: the dedup tests count them.
    stats_folds: u64,
    #[cfg(test)]
    stats_hold: Arc<StatsHold>,
    /// Events read into `freed` and `did`: a test counts what a second opening reads.
    tally_reads: u64,
    /// What this machine can show of the leads' panes (#1397).
    local: panes::Local,
    /// The other machines that offer their panes (#2500).
    remote: panes::Remote,
    /// The pages that type into this machine's panes and gave their name (#2879).
    pane_names: panes::PageNames,
    /// The hub's `pane-tokens` file, read at each connection.
    pane_tokens: Option<PathBuf>,
    /// The fleet instance this hub serves: its tmux server holds the panes it may show.
    instance: Option<String>,
    /// The machine's `[tells] quiet_to_leads`, read when the hub starts.
    quiet_tells: bool,
    /// The machine's settings folder, and what was last read there for the Rules screens.
    machine_dir: Option<PathBuf>,
    rules_read: goals::rules::Readings,
    /// One "Save" of Rules at a time.
    saving: Arc<tokio::sync::Mutex<()>>,
    /// The decisions of the log (#2191); `None` while they are being read.
    book: book::ReadingBook,
    /// Commits what the writes leave waiting (#2649); `None`: each write commits itself.
    committer: Option<Arc<commit::Committer>>,
    /// How far it got, for the answers that wait.
    progress: tokio::sync::watch::Sender<commit::Progress>,
}

/// The `/stats` dedup gate: `lock_owned` lets the guard ride inside `spawn_blocking`, so the
/// fold holds the gate even if the request that started it goes away; queued callers then
/// take the cached `log` instead of folding again (#774). `Some((when, window seconds, log))`.
type StatsGate = Arc<tokio::sync::Mutex<Option<(Instant, i64, Arc<Value>)>>>;

/// While a test holds `lock`, each `/stats` fold waits at the first event it reads.
#[cfg(test)]
#[derive(Default)]
struct StatsHold {
    lock: tokio::sync::Mutex<()>,
    /// The folds that have read an event. A test asks here and not the hub, whose lock a broken
    /// fold may hold: it then fails and does not hang.
    reading: std::sync::atomic::AtomicU64,
}

/// How long a `/stats` answer may be served again: the page polls every 30 s, so a 25 s
/// answer is never older than one poll.
/// How long a `/flow` answer is served again (the log fold behind it is not cheap).
const FLOW_FRESH: Duration = Duration::from_secs(60);
const ASSESS_FRESH: Duration = Duration::from_secs(300);
type AssessGate = Arc<tokio::sync::Mutex<Option<(Instant, Arc<Vec<crate::assess::Record>>)>>>;
const STATS_FRESH: Duration = Duration::from_secs(25);

/// The longest question `agent-fleet ask` raises (#1415): facts go in `--context`, choices in
/// `--option`. Only the CLI refuses; the hub and the reducer take what an older host sends.
pub const MAX_ASK_QUESTION: usize = 300;

/// The longest line of `--context` `agent-fleet ask` raises, a link's own length not counted, and
/// the most links one line holds (#1498). Only the CLI refuses, as with the question.
pub const MAX_ASK_CONTEXT_LINE: usize = 280;
pub const MAX_ASK_LINE_LINKS: usize = 1;

/// The longest command `agent-fleet ask --run` takes, and the longest `$ ` line of `--context`:
/// a command is one line that is copied whole, so it may be longer than a line of facts (#1641).
pub const MAX_ASK_COMMAND: usize = 1000;

/// The shape a `--context` takes, shown when one is refused. The help of `--context`, the brief
/// and the coordinator text carry the same lines (a test holds them to it).
pub const ASK_CONTEXT_EXAMPLE: &str = "\
- owner/repo#101 developer tool: also deletes old test databases
- owner/repo#102 two-way sync: users edit fields, the other side gets the change
All are green and need one approval. This only asks for reviews; nothing merges.";

/// The most pictures one ask carries, and the largest picture the hub keeps (#761).
pub const MAX_ASK_IMAGES: usize = 8;
pub const MAX_IMAGE_BYTES: usize = 5 << 20;

pub use crate::files::image_kind;

/// The most bytes all asks' pictures together may take; past it the hub refuses another (#767
/// prunes them).
pub const MAX_IMAGES_TOTAL: u64 = 512 << 20;

/// How long a closed ask's pictures stay on disk (#767).
const IMAGES_KEEP: chrono::Duration = chrono::Duration::days(7);

/// How often the hub looks for closed asks' pictures to remove.
const IMAGES_PRUNE_EVERY: Duration = Duration::from_secs(3600);

/// Removes the pictures of asks closed longer than `IMAGES_KEEP`; returns how many directories.
fn prune_images(hub: &Shared, now: chrono::DateTime<chrono::Utc>) -> usize {
    let dirs = hub.lock().unwrap().stale_image_dirs(now);
    dirs.iter()
        .filter(|d| match std::fs::remove_dir_all(d) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("agent-fleet hub: remove {}: {e}", d.display());
                false
            }
        })
        .count()
}

async fn prune_images_forever(hub: Shared) {
    loop {
        let h = hub.clone();
        let dir = hub.lock().unwrap().files.clone();
        if let Some(dir) = dir {
            let pruned =
                tokio::task::spawn_blocking(move || crate::files::prune(&dir, chrono::Utc::now()));
            if let Ok(n) = pruned.await
                && n > 0
            {
                eprintln!("agent-fleet hub: removed {n} files older than 7 days");
            }
        }
        // The disk work stays off the async threads and outside the hub lock.
        if let Ok(n) =
            tokio::task::spawn_blocking(move || prune_images(&h, chrono::Utc::now())).await
            && n > 0
        {
            eprintln!("agent-fleet hub: removed the pictures of {n} closed asks");
        }
        tokio::time::sleep(IMAGES_PRUNE_EVERY).await;
    }
}

/// The pictures in one ask's directory, by number: only `<n>.<ext>` names the hub writes.
fn list_images(dir: &Path) -> Vec<String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("agent-fleet hub: read {}: {e}", dir.display());
            return Vec::new();
        }
    };
    let mut names: Vec<(u32, String)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let (n, ext) = name.split_once('.')?;
            let n = n
                .parse()
                .ok()
                .filter(|_| n.bytes().all(|b| b.is_ascii_digit()))?;
            ["png", "jpg", "gif", "webp"]
                .contains(&ext)
                .then_some((n, name))
        })
        .collect();
    names.sort();
    names.into_iter().map(|(_, name)| name).collect()
}

fn read_image(dir: &Path, ask: &str, name: &str) -> Result<(Vec<u8>, &'static str), Reject> {
    if !list_images(dir).iter().any(|n| n == name) {
        return Err(Reject::BadRequest(format!("no picture {name} on {ask}")));
    }
    let bytes = std::fs::read(dir.join(name)).map_err(|e| Reject::Internal(e.to_string()))?;
    Ok((bytes, image_type(name)))
}

/// The bytes every ask's pictures take, summed over the picture root.
fn images_total(root: &Path) -> u64 {
    let files = |d: std::fs::DirEntry| std::fs::read_dir(d.path()).into_iter().flatten().flatten();
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(files)
        .filter_map(|f| f.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// Writes a checked picture into `dir` (an ask's, under the picture root): the count and the
/// total cap, then a number after the highest one there. Runs outside the hub lock.
// ponytail: two uploads at once can both pass the caps; one more picture than the cap at worst.
fn store_image(dir: &Path, ask: &str, bytes: &[u8]) -> Result<String, Reject> {
    let ext = image_kind(bytes).ok_or_else(|| Reject::BadRequest("not a picture".into()))?;
    let have = list_images(dir);
    if have.len() >= MAX_ASK_IMAGES {
        return Err(Reject::Conflict(format!(
            "{ask} already has {MAX_ASK_IMAGES} pictures"
        )));
    }
    let total = dir.parent().map(images_total).unwrap_or(0);
    if total + bytes.len() as u64 > MAX_IMAGES_TOTAL {
        return Err(Reject::Conflict(format!(
            "the hub's pictures already take {} of {} MiB",
            total >> 20,
            MAX_IMAGES_TOTAL >> 20
        )));
    }
    // After the highest number, not the count: a picture removed by hand frees no number.
    let last = have
        .iter()
        .filter_map(|n| n.split_once('.')?.0.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    let name = format!("{}.{ext}", last + 1);
    let internal = |e: std::io::Error| Reject::Internal(e.to_string());
    std::fs::create_dir_all(dir).map_err(internal)?;
    // Written aside and linked in, so a listing never names half a picture and nothing that
    // is there already is replaced. The part file is this upload's alone (a fresh name, made
    // with `create_new`), and goes once it was made, linked or not.
    let part = part_path(dir, &name);
    let stored = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .and_then(|mut f| {
            let linked = f
                .write_all(bytes)
                .and_then(|()| std::fs::hard_link(&part, dir.join(&name)));
            let _ = std::fs::remove_file(&part);
            linked
        });
    match stored {
        Ok(()) => Ok(name),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(Reject::Conflict(format!(
            "another picture for {ask} went up at the same time; send it again"
        ))),
        Err(e) => Err(internal(e)),
    }
}

/// A part-file path for one upload of `name` into `dir`: never the same twice in this process,
/// so two uploads at once never write into one file.
fn part_path(dir: &Path, name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(".{name}.{}.{n}.part", std::process::id()))
}

/// Whether `id` is a ULID in its one canonical spelling (upper case), the only form that names a
/// picture directory.
fn canonical(id: &str) -> bool {
    event::is_canonical_ulid(id)
}

fn image_type(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("png") => "image/png",
        Some("jpg") => "image/jpeg",
        Some("gif") => "image/gif",
        _ => "image/webp",
    }
}

/// Whether the `ask.raised` `id`, just appended as `json`, waits in the Inbox: the asks the
/// hub announces and may open the board for.
///
/// An implementer's ask waits in the Inbox too (#1181) but is not announced: the operator
/// answers it when they look, and is not woken by it.
fn is_announced(i: &crate::state::InboxItem) -> bool {
    i.answer.is_none() && i.level >= event::Level::ImplementationLead
}

fn board_ask(state: &State, id: &str, json: &str) -> bool {
    let raised =
        serde_json::from_str::<Value>(json).is_ok_and(|v| v["type"].as_str() == Some("ask.raised"));
    raised && state.inbox().iter().any(|i| i.id == id && is_announced(i))
}

#[derive(Debug, PartialEq)]
pub struct Accepted {
    pub id: String,
    pub duplicate: bool,
}

/// `agent-fleet hub --check`: whether this binary can start a hub on the log at `db` and the
/// token table at `tokens`, writing neither: the checks `serve` makes before it listens. The state
/// it folded is saved beside the log, so that start need not fold it again (`checkpoint`).
/// Returns how many events the log holds.
pub fn check(db: &Path, tokens: &Path) -> Result<u64> {
    let store = Store::open_readonly(db)?;
    crate::checkpoint::state_of(&store)?;
    // The shared token is read (or made) by the real start; its table is parsed by this binary.
    Tokens::load(String::new(), tokens)?;
    store.len()
}

impl Hub {
    /// As a release with the stages' switch on: what was folded without them is not put back.
    #[cfg(test)]
    pub(crate) fn switch_stages_on(&mut self) {
        self.state.stages_off = false;
    }

    pub fn new(store: Store) -> Result<Self> {
        let state = crate::checkpoint::state_of(&store)?;
        let events = store.len()?;
        let db = store.path().map(Path::to_path_buf);
        let mut hub = Self {
            store,
            state,
            tx: broadcast::channel(4096).0,
            started: Instant::now(),
            post_us: VecDeque::with_capacity(TIMINGS),
            outcomes: BTreeMap::new(),
            images: None,
            files: None,
            prices: crate::prices::Table::load(None)?,
            phones: None,
            fetchers: Default::default(),
            goal_presses: Default::default(),
            peers: Default::default(),
            book: Default::default(),
            images_version: 0,
            events,
            board_start: ulid::Ulid::new().to_string(),
            runs: None,
            rest_read: (0, None),
            rest_next: Default::default(),
            board_cache: [None, None, None],
            board_deltas: Default::default(),
            differs: Default::default(),
            committer: None,
            progress: Default::default(),
            waiters: wait::Waiters::default(),
            db,
            stats_gate: Arc::new(tokio::sync::Mutex::new(None)),
            flow_gate: Arc::new(tokio::sync::Mutex::new(None)),
            assess_gate: AssessGate::default(),
            freed: Default::default(),
            did: Default::default(),
            stats_folds: 0,
            #[cfg(test)]
            stats_hold: Default::default(),
            tally_reads: 0,
            local: panes::Local::default(),
            remote: Default::default(),
            pane_names: Default::default(),
            pane_tokens: None,
            instance: None,
            quiet_tells: false,
            machine_dir: None,
            rules_read: Default::default(),
            saving: Default::default(),
            pane_message_field: false,
        };
        hub.bring_stage_waits_in_line();
        Ok(hub)
    }

    /// #3035: going forward again to a release with the stages' switch on, the waits a build
    /// without it did not write are written, and those it did not end are ended. A write that
    /// fails keeps no hub down: it says so, and the next start tries again.
    fn bring_stage_waits_in_line(&mut self) {
        if self.state.stages_off {
            return;
        }
        let due = self.state.stage_waits_due(chrono::Utc::now());
        if due.is_empty() {
            return;
        }
        if let Err(e) = self.append_all(due) {
            eprintln!("agent-fleet hub: a goal's stage waits are not brought in line: {e:?}");
        }
    }

    /// Keeps asks' pictures under `dir`.
    pub fn with_images(mut self, dir: PathBuf) -> Self {
        self.images = Some(dir);
        self
    }

    /// Keeps the board's uploaded files under `dir`.
    pub fn with_files(mut self, dir: PathBuf) -> Self {
        self.files = Some(dir);
        self
    }

    /// The directory of the ask `ask`'s pictures, for an ask in the log. The id is checked
    /// before it becomes a path.
    fn ask_dir(&self, ask: &str) -> Option<PathBuf> {
        (canonical(ask) && self.state.asks.contains_key(ask))
            .then(|| self.images.as_ref().map(|d| d.join(ask)))?
    }

    /// Picture directories of the open Inbox asks: `/board` scans these, not every answered or
    /// withdrawn ask that still has files on disk.
    fn open_inbox_image_dirs(&self) -> Vec<(String, PathBuf)> {
        self.state
            .inbox()
            .into_iter()
            .filter(|i| i.answer.is_none())
            .filter_map(|i| self.ask_dir(&i.id).map(|dir| (i.id, dir)))
            .collect()
    }

    /// Picture directories of asks closed (answered or withdrawn) before `now - IMAGES_KEEP`
    /// (#767). A closed ask takes no more pictures and the board shows none, so an old one is
    /// proven unused; a directory of an ask not in the log is left alone.
    fn stale_image_dirs(&self, now: chrono::DateTime<chrono::Utc>) -> Vec<PathBuf> {
        let cutoff = now - IMAGES_KEEP;
        self.state
            .asks
            .iter()
            .filter(|(_, a)| match a {
                AskState::Open(_) | AskState::Passed(_) | AskState::Pending(_) => false,
                AskState::Answered(a) => a.at < cutoff,
                AskState::Withdrawn(w) => w.at < cutoff,
            })
            .filter_map(|(id, _)| self.ask_dir(id))
            .filter(|d| d.is_dir())
            .collect()
    }

    /// The names of the ask's pictures, in the order they were attached.
    #[cfg(test)]
    pub fn images_of(&self, ask: &str) -> Vec<String> {
        self.ask_dir(ask)
            .map(|d| list_images(&d))
            .unwrap_or_default()
    }

    #[cfg(test)]
    /// One stored picture and its content type; only a name `images_of` lists is read.
    pub fn image(&self, ask: &str, name: &str) -> Result<(Vec<u8>, &'static str), Reject> {
        let dir = self
            .ask_dir(ask)
            .ok_or_else(|| Reject::BadRequest(format!("no picture {name} on {ask}")))?;
        read_image(&dir, ask, name)
    }

    #[cfg(test)]
    /// Stores a picture for the open Inbox ask `ask`, posted with a token of `scope`: one that
    /// may post as the asker. Returns the picture's name.
    pub fn attach_image(
        &mut self,
        ask: &str,
        bytes: &[u8],
        scope: &Scope,
    ) -> Result<String, Reject> {
        let dir = self.image_slot(ask, bytes, scope)?;
        store_image(&dir, ask, bytes)
    }

    /// Everything that decides whether the picture may go up, read off the state alone (no
    /// I/O, so it runs under the hub lock): the directory it goes in.
    fn image_slot(&self, ask: &str, bytes: &[u8], scope: &Scope) -> Result<PathBuf, Reject> {
        if !canonical(ask) {
            return Err(Reject::BadRequest(format!("{ask:?} is not an ask id")));
        }
        let open = match self.state.asks.get(ask).map(|a| a.open()) {
            Some(Some(a)) => a,
            Some(None) => return Err(Reject::Conflict(format!("{ask} is answered or withdrawn"))),
            None => return Err(Reject::BadRequest(format!("no open ask {ask}"))),
        };
        let asker = event::Actor {
            kind: if open.by.starts_with("host:") {
                ActorKind::Host
            } else {
                ActorKind::Agent
            },
            id: open.by.clone(),
        };
        if !scope.may_post(&asker) {
            return Err(Reject::Forbidden(format!(
                "this token may not attach pictures for {}",
                asker.id
            )));
        }
        // Only the operator looks at pictures, and only in the Inbox.
        if !self.state.inbox().iter().any(|i| i.id == ask) {
            return Err(Reject::Forbidden(format!(
                "{ask} is not in the board's Inbox; pictures go only on asks the operator answers"
            )));
        }
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(Reject::BadRequest(format!(
                "a picture is at most {} MiB",
                MAX_IMAGE_BYTES >> 20
            )));
        }
        if image_kind(bytes).is_none() {
            return Err(Reject::BadRequest(
                "not a PNG, JPEG, GIF or WebP picture".into(),
            ));
        }
        self.ask_dir(ask)
            .ok_or_else(|| Reject::Internal("this hub keeps no pictures".into()))
    }

    fn record(&mut self, outcome: &'static str, started: Instant) {
        if self.post_us.len() == TIMINGS {
            self.post_us.pop_front();
        }
        self.post_us.push_back(started.elapsed().as_micros() as u64);
        *self.outcomes.entry(outcome).or_default() += 1;
    }

    /// The hub's own vitals: cheap in-memory counters and `/proc`, so reading them never makes
    /// a write or a board poll wait (#774). The log's share of `GET /stats` comes from
    /// `stats_report`, which runs the fold on `store`.
    fn vitals(&self) -> Value {
        let (max_rss_kb, cpu_ms) = stats::self_usage();
        json!({
            "uptime_s": self.started.elapsed().as_secs(),
            "max_rss_kb": max_rss_kb,
            "cpu_ms": cpu_ms,
            "followers": self.tx.receiver_count(),
            "post_us": Dist::of(self.post_us.iter().copied().collect()),
            "outcomes": self.outcomes,
        })
    }

    /// The `hub` object of `GET /stats`: the vitals plus the log's size, all cheap, all fresh
    /// per answer — only the `log` fold is shared from `stats_gate` (#774).
    fn stats_hub(&self) -> anyhow::Result<Value> {
        let mut vitals = self.vitals();
        vitals["events"] = json!(self.events);
        let failed = self.progress.borrow().failed;
        if failed > 0 {
            vitals["commit_failures"] = json!(failed);
        }
        if let Some(since) = self.store.closed_since() {
            vitals["cannot_write_since"] = json!(since);
        }
        vitals["db_bytes"] = json!(self.store.bytes()?);
        // The Doorbells tab's words about what waits differ with it.
        if self.quiet_tells {
            vitals["quiet_to_leads"] = json!(true);
        }
        Ok(vitals)
    }

    /// The agent a tell is to when the fold does not know it, so only the log can.
    fn not_in_fold<'a>(&self, e: &'a event::Envelope<Known>) -> Option<&'a str> {
        match &e.body {
            Known::MsgSent(m)
                if m.to.starts_with("agent:") && !self.state.knows_agent(&m.to, e.ts) =>
            {
                Some(&m.to)
            }
            _ => None,
        }
    }

    /// What `submit_seen` will have to find in the log for `raw`: what to search for before
    /// the lock is taken for it.
    fn to_search(&self, raw: &Value) -> Option<String> {
        // A replay is acknowledged by its id: nothing to search for.
        let replay = |id| self.store.contains(id).unwrap_or(false);
        if raw["type"] != "msg.sent" || raw["id"].as_str().is_some_and(replay) {
            return None;
        }
        let mut e = event::parse_strict(raw).ok()?;
        self.state.canonical(&mut e);
        self.not_in_fold(&e).map(str::to_string)
    }

    /// With the release's switch off (`on`) every `project.ordered` is taken, as before: the
    /// fold leaves the order as it is for one that does not move.
    fn refuses_order(&self, on: bool, e: &event::Event) -> Option<String> {
        let project = matches!(e.body, event::Body::Known(Known::ProjectOrdered(_)));
        if project && !on {
            return None;
        }
        self.state.refuses_order(e)
    }

    /// `submit_seen` with no search made: the log is read here where it is needed.
    #[cfg(test)]
    pub fn submit_as(&mut self, raw: &Value, scope: &Scope) -> Result<Accepted, Reject> {
        self.submit_seen(raw, scope, None)
    }

    /// Validates and appends one event posted with a token of `scope`. Runs under the hub lock,
    /// so the 409 check and the append are one step: this is the sequencer. `seen`: the search
    /// of the log made before the lock was taken (`to_search`).
    pub fn submit_seen(
        &mut self,
        raw: &Value,
        scope: &Scope,
        seen: Option<&Searched>,
    ) -> Result<Accepted, Reject> {
        let internal = |err: anyhow::Error| Reject::Internal(err.to_string());
        // A known id is acknowledged before anything else, so replaying an event this hub
        // already accepted never fails, even if the rules have tightened since.
        if let Some(id) = raw["id"].as_str()
            && self.store.contains(id).map_err(internal)?
        {
            return Ok(Accepted {
                id: id.to_string(),
                duplicate: true,
            });
        }
        let mut e = event::parse_strict(raw)?;
        // Before every other rule: what has no check yet gets into the log by no path of theirs.
        self.refuses_unchecked(&e)?;
        // An old id a rename replaced, that nothing holds again, is written as the current one:
        // a tell queued before the rename, a task write, a host that has not folded it (#711).
        self.state.canonical(&mut e);
        if !scope.may_post(&e.actor) {
            return Err(Reject::Forbidden(format!(
                "this token may not post as {}",
                e.actor.id
            )));
        }
        if let Some(why) = self
            .state
            .refuses_provenance(&e.clone().into_event(), scope.host())
        {
            return Err(Reject::Forbidden(why));
        }
        // Assignment, release and every task-state write move through the same ownership table
        // the fold uses: the sequencer refuses what the table does not list, and a first
        // sighting of a task another open task's issue already covers (#456).
        if let Some(why) = self.state.refuses_task_event(&e.clone().into_event()) {
            return Err(Reject::Conflict(why));
        }
        // #742: a host's ring or rule-made retire ask for an agent that is down, or past the
        // stretch it was decided for, is refused instead of logged and delivered.
        if let Some(why) = self.state.refuses_stale_ring(&e.clone().into_event()) {
            return Err(Reject::Conflict(why));
        }
        if let Some(why) = self.state.refuses_goal(&e.body) {
            return Err(Reject::Conflict(why));
        }
        if let Some(why) = self.state.refuses_stages(&e.clone().into_event()) {
            return Err(Reject::Conflict(why));
        }
        if let Some(why) = self.refuses_order(crate::writers::WRITERS_ON, &e.clone().into_event()) {
            return Err(Reject::Conflict(why));
        }
        self.refuses_start_text(&e)?;
        self.refuses_close(&e)?;
        self.refuses_answer(&e)?;
        self.refuses_skip(&e)?;
        self.refuses_mark(&e)?;
        if matches!(e.body, Known::SaidKept(_)) {
            return self.keep_said(e);
        }
        let mut retry = self.refuses_note(&e)?;
        // The correction it was made into is held to the same rules.
        if let Some(id) = &retry
            && self.marks_by_correcting(&mut e, id)?
        {
            retry = self.refuses_note(&e)?;
        }
        if let Some(id) = retry {
            return Ok(Accepted {
                id,
                duplicate: true,
            });
        }
        self.keeps_from_now_on(&mut e);
        let raw_event = e.clone().into_event();
        if let Some(why) = self
            .state
            .refuses_rename(&raw_event)
            .or_else(|| {
                self.state
                    .takeover_unfollowed(&raw_event, crate::cmdline::COMMIT)
            })
            .or_else(|| self.state.refuses_succession(&raw_event))
            .or_else(|| self.state.refuses_task_rename(&raw_event))
            .or_else(|| self.state.refuses_adoption(&raw_event))
            .or_else(|| self.state.refuses_old_name(&raw_event))
            .or_else(|| {
                self.state
                    .refuses_second_root(&raw_event, self.instance.as_deref())
            })
        {
            return Err(Reject::Conflict(why));
        }
        // #456: a second `msg.read` of a tell already read says nothing new: acknowledged,
        // never logged.
        if let (Known::MsgRead(_), Some(tell)) = (&e.body, &e.re)
            && self
                .state
                .mail
                .get(tell)
                .is_some_and(|m| matches!(m.state(), crate::tell::MailState::Read { .. }))
        {
            return Ok(Accepted {
                id: e.id.clone(),
                duplicate: true,
            });
        }
        // #456: a tell to an agent id the log never had can only dead-letter hours later; it
        // is refused at send time instead. One the fold has pruned still dead-letters.
        if let Some(to) = self.not_in_fold(&e)
            && !self.logged(to, None, seen)?
        {
            return Err(Reject::BadRequest(format!(
                "no agent {to:?}: it never came up or was asked for here"
            )));
        }
        // No link carries it yet: logged, it would wait for ever with nobody told (#2570).
        if let Known::MsgSent(m) = &e.body
            && crate::agent_id::peer_of(&m.to).is_some()
        {
            return Err(Reject::BadRequest(format!(
                "this hub cannot send across hubs yet: {:?} is not reached",
                m.to
            )));
        }
        // A `CARD` tell is the fleet's word that a card waits (#2173): no agent or person
        // writes it.
        if let Known::MsgSent(m) = &e.body
            && m.kind
                .eq_ignore_ascii_case(crate::event::TellKind::Card.wire())
            && e.actor.kind != ActorKind::Host
        {
            return Err(Reject::Forbidden(
                "a CARD tell is written by the fleet's hosts alone".into(),
            ));
        }
        // An answer to a board task: refused here with the reason, not merely passed over (#1902).
        if let Some(why) = self.state.refuses_board_answer(&e.clone().into_event()) {
            return Err(Reject::Conflict(why));
        }
        // A handoff request is sequenced through its target incarnation's one table too: a
        // second initiator's request is refused here, not merely ignored after it logged (#640).
        if let Some(why) = self.state.refuses_handoff_request(&e.clone().into_event()) {
            return Err(Reject::Conflict(why));
        }
        // An agent never answers for the operator (#1750): only a question that is for an agent,
        // by that agent or the root coordinator, and only the first answer.
        if let (Known::AskAnswered(d), Some(ask)) = (&e.body, &e.re)
            && e.actor.kind == ActorKind::Agent
        {
            match self.state.asks.get(ask) {
                Some(crate::state::AskState::Open(a))
                    if !d.approve && self.state.may_answer(&e.actor.id, a) => {}
                Some(crate::state::AskState::Open(_)) => {
                    return Err(Reject::Forbidden(format!(
                        "{} may not answer {ask}: an agent answers a question for it (or as the root coordinator), never its own, and approves nothing",
                        e.actor.id
                    )));
                }
                Some(_) => {
                    return Err(Reject::Conflict(format!(
                        "{ask} is answered, passed on to the operator or withdrawn"
                    )));
                }
                None => return Err(Reject::BadRequest(format!("no open ask {ask}"))),
            }
            let (ask, d) = (ask.clone(), d.clone());
            return self.agent_answer(e.into_event(), ask, d);
        }
        // A card passes on open questions its writer may answer, one card for each (#1750).
        if let Known::AskRaised(d) = &e.body {
            for id in &d.passes {
                let may = matches!(
                    self.state.asks.get(id),
                    Some(crate::state::AskState::Open(a)) if self.state.may_answer(&e.actor.id, a)
                );
                if !may {
                    return Err(Reject::Conflict(format!(
                        "{id} is not an open question {} may pass on",
                        e.actor.id
                    )));
                }
            }
            if let Some(why) = self.state.refuses_merge_yes(d) {
                return Err(Reject::BadRequest(why));
            }
            if let Some(why) = self.state.refuses_builds(d) {
                return Err(Reject::BadRequest(why));
            }
        }
        // The chat that handed a task in closes a question of it with the person's words
        // (#2192), and nothing else.
        let from_chat = matches!(e.body, Known::AskWithdrawn(_)) && self.state.is_chat(&e.actor.id);
        if from_chat && let (Known::AskWithdrawn(d), Some(ask)) = (&e.body, &e.re) {
            if let Some(how) = self.state.closed_how(ask) {
                return Err(Reject::Conflict(format!("{ask} {how}")));
            }
            let answer = d.answer.as_deref();
            if let Some(why) = self.state.refuses_chat_answer(&e.actor.id, ask, answer) {
                return Err(Reject::Forbidden(format!("{ask} {WAITS_FOR_PRESS}: {why}")));
            }
        }
        // A withdrawal decides nothing, but it still closes someone's ask: only the asker, an
        // agent on its lead chain or the root coordinator may write it, and only while the ask
        // is undecided.
        if let (Known::AskWithdrawn(d), Some(ask)) = (&e.body, &e.re)
            && !from_chat
        {
            match self.state.asks.get(ask) {
                Some(crate::state::AskState::Answered(_)) => {
                    return Err(Reject::Conflict(format!("{ask} is already answered")));
                }
                Some(crate::state::AskState::Withdrawn(_)) => {
                    return Err(Reject::Conflict(format!("{ask} is already withdrawn")));
                }
                None => return Err(Reject::BadRequest(format!("no open ask {ask}"))),
                Some(
                    crate::state::AskState::Open(a)
                    | crate::state::AskState::Passed(crate::state::Passed { ask: a, .. })
                    | crate::state::AskState::Pending(crate::state::Pending { ask: a, .. }),
                ) if !self.state.may_withdraw(&e.actor.id, a) => {
                    return Err(Reject::Forbidden(format!(
                        "{} is not the asker, on its lead chain or the root coordinator (a host's escalation: a host or the root coordinator; one about a PR's review rounds, also a lead of that work)",
                        e.actor.id
                    )));
                }
                // The person has pressed: without words of theirs it would erase the press, and the
                // answer it changes (#2898).
                Some(AskState::Pending(_)) if d.answer.is_none() => {
                    let being = crate::state::BEING_ANSWERED;
                    return Err(Reject::Conflict(format!("{ask} {being}")));
                }
                _ => {}
            }
        }
        // Another agent's word for the operator's does not close a card that needs a press
        // (#2173). Without an answer a stale one is still withdrawn.
        if let (Known::AskWithdrawn(d), Some(ask)) = (&e.body, &e.re)
            && d.answer.is_some()
            && !from_chat
            && self.state.needs_press(&e.actor.id, ask)
        {
            return Err(Reject::Forbidden(format!(
                "{ask} {WAITS_FOR_PRESS}: a chat answer written by another agent does not close a card that has a command to run, comes from a host, or names a rule of merge approval, deploy, money, deleting, sending outside, access or login, personal or customer data, fleet settings or guards, an unknown rule or none"
            )));
        }
        // A card answered in chat: each question it passed on hears that answer (#1750), and so
        // does the agent that raised it, when someone else wrote it down (#2173).
        if let (Known::AskWithdrawn(d), Some(card)) = (&e.body, &e.re)
            && let Some(answer) = &d.answer
        {
            let by = e.actor.id.as_str();
            let mut hear: Vec<(&str, &crate::state::Ask, &str)> = self
                .state
                .asks
                .iter()
                .filter_map(|(id, a)| match a {
                    AskState::Passed(p) if p.card == *card => {
                        Some((id.as_str(), &p.ask, "question"))
                    }
                    _ => None,
                })
                .collect();
            let raised = match self.state.asks.get(card) {
                Some(
                    AskState::Open(a)
                    | AskState::Passed(crate::state::Passed { ask: a, .. })
                    | AskState::Pending(crate::state::Pending { ask: a, .. }),
                ) => Some(a),
                _ => None,
            };
            if let Some(a) = raised
                && self.state.current(&a.by) != self.state.current(by)
                && a.by.starts_with("agent:")
                && !hear
                    .iter()
                    .any(|(_, q, _)| self.state.current(&q.by) == self.state.current(&a.by))
            {
                hear.push((card, a, "card"));
            }
            let mut events: Vec<event::Event> = hear
                .into_iter()
                .map(|(id, q, what)| {
                    let question = &q.question;
                    let text = match from_chat {
                        true => format!(
                            "your {what} \"{question}\" was answered from the chat {by}, in the person's words, which approve nothing: {answer}"
                        ),
                        false => format!(
                            "the operator answered your {what} \"{question}\" in chat, as {by} reports it: {answer}"
                        ),
                    };
                    let mut tell = board_event(q, e.ts, answer_tell(&q.by, id, "ANSWER", text));
                    tell.actor = e.actor.clone();
                    checked(tell)
                })
                .collect::<Result<_, _>>()?;
            if !events.is_empty() {
                events.insert(0, e.into_event());
                let id = events[0].id.clone();
                self.append_all(events)?;
                return Ok(Accepted {
                    id,
                    duplicate: false,
                });
            }
        }
        // A PR that ends takes the goals' waits on it along, in the same transaction.
        if let Known::PrState(d) = &e.body
            && !self
                .store
                .contains(&e.id)
                .map_err(|e| Reject::Internal(format!("{e:#}")))?
        {
            let ended = self.state.waits_ended_by(d, e.ts);
            if !ended.is_empty() {
                let at = e.ts;
                let mut events = vec![e.into_event()];
                for (wait, project) in ended {
                    let hub = event::Actor {
                        kind: ActorKind::Hub,
                        id: "hub".into(),
                    };
                    let body = Known::GoalWaitEnded(event::GoalWaitEnded {});
                    let mut end = event::Envelope::new(hub, project, body).re(wait);
                    end.ts = at;
                    events.push(end.into_event());
                }
                let id = events[0].id.clone();
                self.append_all(events)?;
                return Ok(Accepted {
                    id,
                    duplicate: false,
                });
            }
        }
        self.append(e.into_event())
    }

    /// An agent's `ask.answered`, already checked (#1750), with the doorbell to the asker that it
    /// names, written here so that both are in the log or neither is.
    fn agent_answer(
        &mut self,
        answered: event::Event,
        ask: String,
        d: event::AskAnswered,
    ) -> Result<Accepted, Reject> {
        if !canonical(&d.msg) || self.state.mail.contains_key(&d.msg) {
            return Err(Reject::BadRequest(format!(
                "`msg` {:?} is not a new tell id",
                d.msg
            )));
        }
        let Some(AskState::Open(open)) = self.state.asks.get(&ask) else {
            return Err(Reject::Conflict(format!("{ask} is not open")));
        };
        let by = answered.actor.id.clone();
        let who = if self.state.coordinator() == Some(by.as_str()) {
            "the coordinator"
        } else {
            "your lead"
        };
        let text = format!(
            "{by} ({who}, not the operator) answered your question \"{}\": {}",
            open.question, d.answer
        );
        let mut tell = board_event(
            open,
            answered.ts,
            answer_tell(&open.by, &ask, "ANSWER", text),
        );
        tell.actor = answered.actor.clone();
        tell.id = d.msg.clone();
        let tell = checked(tell)?;
        let id = answered.id.clone();
        self.append_all(vec![tell, answered])?;
        Ok(Accepted {
            id,
            duplicate: false,
        })
    }

    fn append(&mut self, e: event::Event) -> Result<Accepted, Reject> {
        if !self.state.stages_off && crate::state::stage_followed(&e) {
            return self.append_all(vec![e]);
        }
        let internal = |err: anyhow::Error| Reject::Internal(err.to_string());
        if self.store.append(&e).map_err(internal)? {
            self.events += 1;
        }
        self.applied(e)
    }

    /// Folds an event the log now holds and tells the followers.
    fn applied(&mut self, e: event::Event) -> Result<Accepted, Reject> {
        let internal = |err: anyhow::Error| Reject::Internal(err.to_string());
        self.state.apply(&e);
        if let Some(book) = self.book.get_mut() {
            book.apply(&self.state, &e);
        }
        // A write that waits for its commit is sent after it (`commit`).
        if !self.store.is_deferred() {
            let json = serde_json::to_string(&e).map_err(|err| internal(err.into()))?;
            let _ = self.tx.send((e.id.clone(), json));
            self.waiters.changed();
        }
        Ok(Accepted {
            id: e.id,
            duplicate: false,
        })
    }

    /// `answer.marked` is not kept in the state: the decision book says whether it is taken.
    fn refuses_mark(&self, e: &event::Envelope<Known>) -> Result<(), Reject> {
        let Known::AnswerMarked(d) = &e.body else {
            return Ok(());
        };
        let book = self.book.read_or_retry().map_err(Reject::Conflict)?;
        let re = e.re.as_deref().unwrap_or_default();
        match book.marked(&self.state, &e.actor, re, d.decision) {
            Ok(_) => Ok(()),
            Err(why) => Err(Reject::Conflict(why.into())),
        }
    }

    /// `goal.created` with `re` makes the words the person's own, so they have to stand in that
    /// text.
    fn refuses_start_text(&self, e: &event::Envelope<Known>) -> Result<(), Reject> {
        let (Known::GoalCreated(goal), Some(re)) = (&e.body, &e.re) else {
            return Ok(());
        };
        let words = [Some(goal.text.as_str()), goal.known.as_deref()];
        self.refuses_quote(re, &e.actor.id, words.into_iter().flatten())
    }

    /// Words given as the person's from the text `re`: it has to be one they sent, `writer` the
    /// one it went to or the coordinator, and the words stand in it.
    fn refuses_quote<'a>(
        &self,
        re: &str,
        writer: &str,
        mut words: impl Iterator<Item = &'a str>,
    ) -> Result<(), Reject> {
        let persons = |from: &str| from == event::BOARD_ACTOR || from == crate::state::OPERATOR;
        // Only a Start new text: the board sends other tells, which are the hub's words.
        let went_to = match self.state.mail.get(re) {
            Some(m) => (persons(&m.msg.from) && m.msg.kind == BOARD_TASK)
                .then(|| (m.msg.to.clone(), m.msg.text.clone())),
            // The fold drops an ended tell after a while: the log still has it.
            None => {
                let logged = self.store.event(re);
                let logged = logged.map_err(|e| Reject::Internal(format!("{e:#}")))?;
                logged
                    .filter(|t| persons(&t.actor.id))
                    .and_then(|t| match t.body {
                        event::Body::Known(Known::MsgSent(m)) if m.kind == BOARD_TASK => {
                            Some((m.to, m.text))
                        }
                        _ => None,
                    })
            }
        };
        let coordinator = self.state.coordinator() == Some(writer);
        match went_to {
            Some((to, said)) if coordinator || self.state.recipient(&to) == Some(writer) => {
                // Not the line under them: a title is not what the person wrote there.
                let said = say::words_of(&said);
                if words.all(|w| words::stands_in(said, w)) {
                    return Ok(());
                }
                Err(Reject::Conflict(format!(
                    "the words must stand in {re} as the person wrote them: quote them, or \
                     leave out --re"
                )))
            }
            Some(_) => Err(Reject::Conflict(format!(
                "{re} was not sent to you: the one it went to or the coordinator writes from it"
            ))),
            None => Err(Reject::Conflict(format!(
                "{re} is no text the person sent: leave out --re"
            ))),
        }
    }

    /// `decision.noted` is not kept in the state: the decision book says whether it is taken.
    /// The id of the note a retry stands for, where there is one.
    fn refuses_note(&self, e: &event::Envelope<Known>) -> Result<Option<String>, Reject> {
        let Known::DecisionNoted(d) = &e.body else {
            return Ok(None);
        };
        let book = self.book.read_or_retry().map_err(Reject::Conflict)?;
        let taking = book
            .takes_note(&self.state, &e.actor, &e.project, d)
            .map_err(Reject::Conflict)?;
        if let crate::state::decisions::Taking::Again(id) = taking {
            return Ok(Some(id));
        }
        // From a chat the hub hears nothing; from a Start new text it has the words.
        if d.said != "chat" {
            self.refuses_quote(&d.said, &e.actor.id, std::iter::once(d.words.as_str()))?;
        }
        Ok(None)
    }

    /// #2584: a note said again with `--from-now-on`, where the one that stands has no such mark,
    /// is no retry: it is written as a correction of that note, so the mark is not dropped. Also
    /// where the command named a note to correct or change that no longer holds, or that note
    /// itself. Where the one named to correct still holds beside it, nothing is written: marking
    /// the other would leave both standing.
    fn marks_by_correcting(
        &self,
        e: &mut event::Envelope<Known>,
        retried: &str,
    ) -> Result<bool, Reject> {
        let Known::DecisionNoted(d) = &mut e.body else {
            return Ok(false);
        };
        let book = self.book.read_or_retry().map_err(Reject::Conflict)?;
        if d.standing != Some(true) {
            return Ok(false);
        }
        if let Some(other) = &d.corrects
            && other != retried
            && book.holds(other)
        {
            return Err(Reject::Conflict(format!(
                "{retried} already says these words and {other} still stands, so nothing is \
                 written: word it so that it replaces {other}, or leave out --corrects to mark \
                 {retried}"
            )));
        }
        if book.entries.get(retried).and_then(|e| e.holds) == Some(true) {
            return Ok(false);
        }
        if d.changes.as_deref() == Some(retried) {
            d.changes = None;
        }
        d.corrects = Some(retried.into());
        Ok(true)
    }

    /// #2584: a note that corrects or changes one that holds from now on holds so too, flag or
    /// no flag: a forgotten one takes no standing word off the open list. And a correction of a
    /// note that was never marked stays unmarked: a mended spelling takes nothing off that list,
    /// while a change is a new word and keeps what its writer said of it.
    fn keeps_from_now_on(&self, e: &mut event::Envelope<Known>) {
        let Known::DecisionNoted(d) = &mut e.body else {
            return;
        };
        let Ok(book) = self.book.read() else {
            return;
        };
        let old = |id: &Option<String>| id.as_ref().and_then(|id| book.entries.get(id));
        let held = |id| old(id).is_some_and(|e| e.holds == Some(true));
        if held(&d.corrects) || held(&d.changes) {
            d.standing = Some(true);
        } else if d.standing == Some(false)
            && let Some(was) = old(&d.corrects)
            && was.holds.is_none()
            && (d.changes.is_none() || d.changes == was.changes)
        {
            d.standing = None;
        }
    }

    /// The board's human channel: the operator answers an open Inbox question, or changes an
    /// answer already given — the asker gets a fresh `msg.sent` that says it replaces the old
    /// one. Appends the doorbell to the asker and `ask.answered` naming it in one transaction,
    /// so an answer is never recorded without its message. `approve` makes it an approval of the
    /// exact question text. `replaces` is the answer the card held when it was rendered; a
    /// re-answer that names anything else is a conflict, so a stale tab cannot silently replace
    /// a newer answer, while a post that repeats the held answer and `approve` is a duplicate —
    /// the held tell's id comes back and nothing is appended. Only an ask in the Inbox (a
    /// lead's or the coordinator's) can be answered.
    pub fn answer(
        &mut self,
        ask: &str,
        answer: &str,
        said: impl Into<Said>,
        replaces: Option<&str>,
    ) -> Result<Accepted, Reject> {
        let said = said.into();
        let now = chrono::Utc::now();
        self.send_due(now);
        match self.answerable(ask, answer, said, replaces)? {
            Answerable::Duplicate(id) => Ok(Accepted {
                id,
                duplicate: true,
            }),
            Answerable::New { open, prior, said } => {
                let events =
                    self.answer_events(ask, &open, prior.as_deref(), answer.trim(), said, now)?;
                self.append_all(events)
            }
        }
    }

    /// Whether any logged event holds `value`. `seen` is a search for it made outside the
    /// lock: then only what was appended since is read here.
    fn logged(
        &self,
        value: &str,
        ty: Option<&str>,
        seen: Option<&Searched>,
    ) -> Result<bool, Reject> {
        let after = match seen.filter(|s| s.value == value) {
            Some(s) if s.found => return Ok(true),
            Some(s) => s.to,
            None => 0,
        };
        self.store
            .mentions_after(value, ty, after)
            .map_err(|e| Reject::Internal(format!("{e:#}")))
    }

    /// The board's task of the press `reference` names, while the fold keeps its tell.
    fn press_held(&self, reference: &str) -> Option<&String> {
        let mut mail = self.state.mail.iter();
        mail.find(|(_, m)| m.msg.from == event::BOARD_ACTOR && m.msg.reference == reference)
            .map(|(id, _)| id)
    }

    /// `give_after` with no search made: the whole log is read here.
    #[cfg(test)]
    pub fn give(
        &mut self,
        text: &str,
        press: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Accepted, Reject> {
        self.give_after(text, press, now, None)
    }

    /// The board's other human write (#1496): a `TASK` tell to whoever holds the
    /// root-coordinator role. Its `ref` names the press, so the same press is one message: a
    /// retry is found in the log, however old, also after a restart or once the fold pruned
    /// the tell. `seen`: the search of the log made before the lock was taken.
    pub fn give_after(
        &mut self,
        text: &str,
        press: &str,
        now: chrono::DateTime<chrono::Utc>,
        seen: Option<&Searched>,
    ) -> Result<Accepted, Reject> {
        check_press(press)?;
        let reference = format!("{PRESS_REF}{press}");
        if let Some(id) = self.press_held(&reference) {
            return Ok(Accepted {
                id: id.clone(),
                duplicate: true,
            });
        }
        if self.logged(&reference, Some(PRESS_TYPE), seen)? {
            return Ok(Accepted {
                id: String::new(),
                duplicate: true,
            });
        }
        let text = text.trim();
        if text.is_empty() {
            return Err(Reject::BadRequest("the task is empty".into()));
        }
        // One ask a repository: a second browser may still show the question (#1902).
        if let Some(repo) = self.asks_again(text, now) {
            return Err(Reject::Conflict(format!(
                "cleanup scripts for {repo} are asked for already"
            )));
        }
        let root = self.state.coordinator().map(str::to_string);
        self.check_files(text, &root.iter().map(String::as_str).collect::<Vec<_>>())?;
        // The event's `project` is the coordinator's session, as on a host's own events.
        let project = self
            .state
            .coordinator()
            .and_then(|c| c.split('/').nth(1))
            .map(str::to_string)
            .ok_or_else(|| {
                Reject::Conflict(
                    "no coordinator is up; start one with `agent-fleet coordinator claude`".into(),
                )
            })?;
        let mut e = event::Envelope::new(
            board_operator(),
            project,
            Known::MsgSent(event::MsgSent {
                to: event::COORDINATOR.into(),
                kind: BOARD_TASK.into(),
                reference,
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        e.ts = now;
        self.append(checked(e)?)
    }

    /// The merges whose host says nothing of them (#1388), counted by this hub's clock from when
    /// its log took each.
    fn untaken(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> BTreeMap<String, crate::state::Untaken> {
        let arrived = |id: &str| {
            self.store.arrived(id).unwrap_or_else(|e| {
                eprintln!("agent-fleet hub: when {id} arrived cannot be read: {e:#}");
                None
            })
        };
        self.state.untaken_merges(&arrived, now)
    }

    /// What the board's task field shows: who would get a task now, and what became of the
    /// newest ones sent from the board (the fold keeps an ended tell for a day).
    fn given(&self, now: chrono::DateTime<chrono::Utc>) -> Value {
        let mail = self.board_tasks();
        // Listed while its tell is kept, and after that while its work is unfinished.
        let ids = self.task_ids(&mail);
        // Of every task: one cleared from the list still counts as asked.
        let repos = self.cleanup_repos(&ids, now);
        let dismissed = self.dismissed();
        let answered_at = |id: &String| match &self.state.given_work.get(id)?.phase {
            crate::state::GivenPhase::Answered { at, .. } => Some(*at),
            crate::state::GivenPhase::Open => None,
        };
        let is_over = |id: &String| {
            let finished = self.state.given_work.get(id).and_then(|w| w.finished_at);
            let shown = if answered_at(id).is_some() {
                ANSWER_SHOWN
            } else {
                DONE_SHOWN
            };
            // A report that comes late is shown its own day.
            let from = finished.map(|at| answered_at(id).map_or(at, |said| at.max(said)));
            from.is_some_and(|at| now - at >= shown)
        };
        let sent: Vec<Value> = ids
            .into_iter()
            .filter(|(_, id)| !dismissed.contains(*id) && !is_over(id))
            .map(|(since, id)| {
                let m = mail.get(id);
                let state = say::how_far(m.copied(), since, now);
                let work = self.state.given_work.get(id);
                let text = m.map(|m| m.msg.text.as_str());
                let goal = self.state.goal_of_given(id).and_then(|(goal, is_new)| {
                    let g = self.state.goals.get(goal)?;
                    let mut out = json!({ "id": goal, "text": g.words.text, "project": g.project,
                        "isNew": is_new, "version": g.words.version });
                    if let Some(known) = &g.words.known {
                        out["known"] = json!(known);
                    }
                    Some(out)
                });
                let mut row = json!({
                    "id": id,
                    "press": m.and_then(|m| m.msg.reference.strip_prefix(PRESS_REF)),
                    "text": text.or_else(|| work.map(|w| w.text.as_str())).map(say::words_of),
                    // An answer's line counts its age from the answer.
                    "since": answered_at(id).unwrap_or(since),
                    "state": state,
                    "outcome": work.map(|w| self.state.line_outcome(w)),
                    "answer": work.and_then(|w| match &w.phase {
                        crate::state::GivenPhase::Answered { words, .. } => Some(words),
                        crate::state::GivenPhase::Open => None,
                    }),
                    "agents": work.map(|w| self.started_for(w)).unwrap_or_default(),
                });
                if let Some(card) = work.and_then(|w| self.report_card(id, w)) {
                    row["card"] = card;
                }
                if let Some(goal) = goal {
                    row["goal"] = goal;
                }
                row
            })
            .collect();
        let mut sent = sent;
        let older = sent.split_off(sent.len().min(GIVEN_SHOWN));
        let mut given = json!({ "coordinator": self.state.coordinator(), "sent": sent, "repos": repos,
            "says": true });
        // Start new offers "Start without questions" only where goals are asked about at all.
        if !self.state.stages_off {
            given["stages"] = json!(true);
        }
        // Absent when there is nothing of a chat, so an older page sees what it saw.
        if !older.is_empty() {
            given["older"] = Value::Array(older);
        }
        if let Some(chats) = self.chats(now, &dismissed) {
            given["chats"] = chats;
        }
        given
    }

    /// The kept tells of tasks given on the board, by id.
    fn board_tasks(&self) -> BTreeMap<&String, &crate::tell::Mail> {
        self.state
            .mail
            .iter()
            .filter(|(_, m)| m.msg.from == event::BOARD_ACTOR && m.msg.kind == BOARD_TASK)
            .collect()
    }

    /// Every board task, kept or followed, newest first; none from a chat (#2192).
    fn task_ids<'a>(
        &'a self,
        mail: &BTreeMap<&'a String, &crate::tell::Mail>,
    ) -> Vec<(chrono::DateTime<chrono::Utc>, &'a String)> {
        let mut ids: Vec<(chrono::DateTime<chrono::Utc>, &String)> =
            mail.iter().map(|(id, m)| (m.msg.since, *id)).collect();
        ids.extend(
            self.state
                .given_work
                .iter()
                .filter(|(id, w)| {
                    w.chat.is_none() && !w.waits_for_report() && !mail.contains_key(id)
                })
                .map(|(id, w)| (w.since, id)),
        );
        ids.sort_by(|a, b| b.cmp(a));
        ids
    }

    /// The repository whose cleanup scripts `text` asks for while they are asked for already:
    /// by a task not yet acted on, or by an agent that is at them.
    fn asks_again(&self, text: &str, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
        let mut repos = self.state.hosts.values().flat_map(|h| &h.repos);
        let repo = repos.find(|r| crate::repo_scripts::asks_for_scripts(text, r))?;
        let mail = self.board_tasks();
        let ids = self.task_ids(&mail);
        let is_open = crate::repo_scripts::sample_open(&self.state, repo, now).is_some()
            || self.waiting_task(repo, &ids).is_some();
        is_open.then(|| repo.clone())
    }

    /// The press of the newest task that asks for `repo`'s scripts and still waits.
    fn waiting_task<'a>(
        &'a self,
        repo: &str,
        ids: &[(chrono::DateTime<chrono::Utc>, &'a String)],
    ) -> Option<&'a str> {
        ids.iter().find_map(|&(since, id)| {
            let mail = self.state.mail.get(id);
            let work = self.state.given_work.get(id);
            let text = mail
                .map(|m| m.msg.text.as_str())
                .or_else(|| work.map(|w| w.text.as_str()))?;
            if !crate::repo_scripts::asks_for_scripts(text, repo) {
                return None;
            }
            let is_dead = mail
                .is_some_and(|m| matches!(m.state(), crate::tell::MailState::DeadLettered { .. }));
            let has_ended = work.is_some_and(|w| {
                use crate::state::Outcome;
                matches!(
                    self.state.outcome_of(w),
                    Outcome::Done | Outcome::Failed | Outcome::Answered
                )
            });
            // An agent started for the repository since: the task has been acted on,
            // and what became of it is that agent's to say.
            let was_started = self.state.spawns.values().any(|s| {
                s.since >= since
                    && s.request.repo == repo
                    && s.request
                        .agent
                        .ends_with(&format!("/{}", crate::repo_scripts::sample_name(repo)))
            });
            let press = mail.and_then(|m| m.msg.reference.strip_prefix(PRESS_REF));
            (!is_dead && !has_ended && !was_started).then(|| press.unwrap_or(id))
        })
    }

    /// Each repository a host serves, for the board's offer to have its cleanup scripts written
    /// (#1902): the agent on them, else the press of the board's task that still waits for one.
    /// `ids` is every board task, newest first: the one asked for is found however many came
    /// after it.
    fn cleanup_repos(
        &self,
        ids: &[(chrono::DateTime<chrono::Utc>, &String)],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Vec<Value> {
        let mut repos: BTreeMap<&String, Vec<&String>> = BTreeMap::new();
        for (host, h) in &self.state.hosts {
            for repo in &h.repos {
                repos.entry(repo).or_default().push(host);
            }
        }
        repos
            .into_iter()
            .map(|(repo, hosts)| {
                let agent = crate::repo_scripts::sample_open(&self.state, repo, now);
                let waits = self.waiting_task(repo, ids);
                // Asked of the row's hosts that report: one gone or no longer serving the
                // repository has no say.
                let has = self.state.hosts.iter().any(|(name, h)| {
                    hosts.contains(&name)
                        && crate::doctor::host_live(h.ts, now)
                        && h.with_cleanup.contains(repo)
                });
                json!({ "repo": repo, "hosts": hosts, "agent": agent, "waits": waits, "has": has })
            })
            .collect()
    }

    /// The notes the operator took off the Inbox.
    fn cleared_notes(&self) -> BTreeSet<String> {
        let kept = self.store.meta(CLEARED).ok().flatten();
        kept.and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn clear_notes(&mut self, ids: &[String]) -> Result<(), Reject> {
        let mut cleared = self.cleared_notes();
        let before = cleared.len();
        cleared.extend(ids.iter().cloned());
        if cleared.len() == before {
            return Ok(());
        }
        let internal = |e: String| Reject::Internal(e);
        let note = serde_json::to_string(&cleared).map_err(|e| internal(e.to_string()))?;
        self.store
            .set_meta(CLEARED, &note)
            .map_err(|e| internal(e.to_string()))?;
        // No event says so: the board is built anew.
        self.board_cache = [None, None, None];
        self.waiters.changed();
        Ok(())
    }

    fn dismissed(&self) -> BTreeSet<String> {
        let kept = self.store.meta(DISMISSED).ok().flatten();
        kept.and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Clears the sent task `id` from the board's list. Only a listed one is taken; one cleared
    /// already is fine. The note keeps no id the fleet has forgotten, which bounds it.
    fn dismiss(&mut self, id: &str, now: chrono::DateTime<chrono::Utc>) -> Result<(), Reject> {
        let mut dismissed = self.dismissed();
        if dismissed.contains(id) {
            return Ok(());
        }
        let listed = self.given(now);
        let is_listed = [&listed["sent"], &listed["older"], &listed["chats"]["tasks"]]
            .iter()
            .filter_map(|l| l.as_array())
            .any(|l| l.iter().any(|g| g["id"] == id));
        if !is_listed {
            return Err(Reject::BadRequest(format!("no sent task {id}")));
        }
        dismissed
            .retain(|d| self.state.mail.contains_key(d) || self.state.given_work.contains_key(d));
        dismissed.insert(id.to_string());
        let note =
            serde_json::to_string(&dismissed).map_err(|e| Reject::Internal(e.to_string()))?;
        self.store
            .set_meta(DISMISSED, &note)
            .map_err(|e| Reject::Internal(e.to_string()))?;
        // No event says so: the board is built anew.
        self.board_cache = [None, None, None];
        Ok(())
    }

    /// The agents of one board task's work, each under the one that linked it.
    fn started_for(&self, work: &crate::state::GivenWork) -> Vec<Value> {
        work.agents
            .iter()
            .map(|(id, linked)| {
                let agent = self.state.agents.get(id);
                let host = crate::agent_id::agent_host(id);
                let tasks: Vec<Value> = linked
                    .tasks
                    .iter()
                    .filter_map(|t| {
                        let task = self.state.tasks.get(t)?;
                        Some(json!({ "id": t, "title": task.title, "state": task.state() }))
                    })
                    .collect();
                json!({
                    "id": id,
                    "by": linked.by,
                    "host": host,
                    // Absent: the agent is not up, so queued, retired or gone.
                    "state": agent.map(|a| a.state),
                    "tasks": tasks,
                })
            })
            .collect()
    }

    /// Whether the operator may answer `ask` with `answer` now; writes nothing.
    fn answerable(
        &self,
        ask: &str,
        answer: &str,
        said: Said,
        replaces: Option<&str>,
    ) -> Result<Answerable, Reject> {
        let (open, prior) = match self.state.asks.get(ask) {
            Some(AskState::Answered(a)) => (&a.ask, Some(a)),
            Some(AskState::Open(a)) => (a, None),
            Some(AskState::Passed(p)) => {
                return Err(Reject::Conflict(format!(
                    "{ask} is passed on; answer the card {}",
                    p.card
                )));
            }
            // The first press wins, whichever device it came from (#1269).
            Some(AskState::Pending(p)) => {
                return Err(Reject::Conflict(format!(
                    "{ask} is already answered (\"{}\"); undo that answer first",
                    p.answer
                )));
            }
            _ => return Err(Reject::BadRequest(format!("no open ask {ask}"))),
        };
        let answer = answer.trim();
        if answer.is_empty() {
            return Err(Reject::BadRequest("the answer is empty".into()));
        }
        // A host's escalation is no asker's question: it takes no tick (#1741).
        let avoidable = said.avoidable.filter(|_| !open.by.starts_with("host:"));
        // A card sent back (#2881) is no yes to what it asked, whatever the post says.
        let sent_back = avoidable == Some(true) && answer.starts_with(SENT_BACK);
        // Where the asker marked the yes (#2898), only that option is one, whatever the post says.
        let approve = match &open.merge_yes {
            Some(mark) => mark.is_yes(answer),
            None => said.approve,
        };
        let said = Said {
            avoidable,
            approve: approve && !sent_back,
        };
        if let Some(a) = prior {
            let held = &a.answer;
            // Another tick is another answer; a post that shows none repeats the one held.
            let same_tick = said.avoidable.is_none_or(|t| a.avoidable == Some(t));
            if answer == *held && said.approve == a.approve && same_tick {
                return Ok(Answerable::Duplicate(a.msg.clone()));
            }
            // An implementer acts on the first answer (its lead may have answered it already, or
            // the operator on another tab): a second one is refused.
            if self.is_implementer(&open.by) {
                return Err(Reject::Conflict(format!(
                    "{ask} is already answered (\"{held}\"); an implementer's ask takes one answer"
                )));
            }
            if replaces != Some(held.as_str()) {
                return Err(Reject::Conflict(format!(
                    "the held answer changed since the card loaded: it now reads \"{held}\""
                )));
            }
        }
        // The asker, and an implementer's lead, who is told the answer too.
        let lead = self
            .is_implementer(&open.by)
            .then(|| {
                self.state
                    .roles
                    .get(&open.by)
                    .and_then(|r| r.lead.as_deref())
            })
            .flatten();
        // A host's escalation goes to whoever is the coordinator then; with none up there is
        // no machine to ask about files.
        let asker = match host_of(open) {
            Some(_) => self.state.recipient(event::COORDINATOR),
            None => Some(open.by.as_str()),
        };
        // Sent back (#2881), the words are read by who decides and by the asker while it is up.
        let now_runs = self.state.running_now(&open.by);
        let decider = (sent_back.then(|| self.state.decides_sent_back(open))).flatten();
        let to: Vec<&str> = match &decider {
            Some(decider) => {
                let up = self.state.agents.contains_key(&now_runs);
                let asker = up.then_some(now_runs.as_str());
                [asker, Some(decider.as_str())]
                    .into_iter()
                    .flatten()
                    .collect()
            }
            None => [asker, lead].into_iter().flatten().collect(),
        };
        self.check_files(answer, &to)?;
        Ok(Answerable::New {
            open: Box::new(open.clone()),
            prior: prior.map(|a| a.answer.clone()),
            said,
        })
    }

    fn is_implementer(&self, agent: &str) -> bool {
        self.state
            .roles
            .get(agent)
            .is_some_and(|r| r.level == event::Level::Implementer)
    }

    /// What an answer to `ask` writes: the tell to the asker, the one to an implementer's lead,
    /// and the `ask.answered`, last.
    fn answer_events(
        &self,
        ask: &str,
        open: &crate::state::Ask,
        prior: Option<&str>,
        answer: &str,
        Said { approve, avoidable }: Said,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<event::Event>, Reject> {
        let tell = |to: &str, kind: &str, text: String| {
            board_event(
                open,
                now,
                Known::MsgSent(event::MsgSent {
                    to: to.into(),
                    kind: kind.into(),
                    reference: ask.into(),
                    text,
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
        };
        let mut text = if approve {
            format!(
                "{answer} (approves: {})",
                self.state.what_a_yes_approves(open)
            )
        } else {
            answer.to_string()
        };
        if !approve && (open.merge_yes.as_ref()).is_some_and(|m| m.is_yes_with_note(answer)) {
            text = format!(
                "{text} [a yes with a note approves no merge yet: do what the note says, then ask again at the head you have]"
            );
        }
        if let Some(old) = prior {
            text = format!("{text} (replaces: {old})");
        }
        // A host has no inbox and acts on no free text: the coordinator hears the answer to its
        // escalation, with the question, which says nothing of who asked (#1758).
        let to = match host_of(open) {
            Some(host) => {
                text = format!(
                    "{text} [the operator's answer to the escalation of host {host}; see to it. Question: \"{}\"]",
                    open.question
                );
                if let Some(order) = open
                    .cause
                    .as_deref()
                    .and_then(|c| crate::cleanup_watch::order(c, answer))
                {
                    text = format!("{text} {order}");
                }
                if let Some(order) = crate::old_trees::order(open, prior, answer) {
                    text = format!("{text} {order}");
                }
                event::COORDINATOR
            }
            None => open.by.as_str(),
        };
        // "Already decided" never goes back to the operator (#2509): the one above the asker
        // finds the decision and answers it.
        let finder = (!approve
            && host_of(open).is_none()
            && crate::state::repeats::only_says_decided(answer))
        .then(|| self.state.next_up(&open.by, |_| false))
        .flatten();
        if let Some(finder) = &finder {
            text = format!(
                "{text} [this says only that it was decided: {finder} finds what and tells you; do not put it to the operator again]"
            );
        }
        // The questions this card passes on that get its answer below (#1750).
        let card_at = match self.state.asks.get(ask) {
            Some(AskState::Answered(a)) => Some(a.at),
            Some(AskState::Pending(p)) => p.prior.as_ref().map(|a| a.at),
            _ => None,
        };
        let passed: Vec<(&String, &crate::state::Ask)> = (open.passes.iter())
            .filter_map(|id| match self.state.asks.get(id) {
                Some(AskState::Passed(p)) if p.card == ask => Some((id, &p.ask)),
                // The one this card wrote: in the same step as the card's own answer.
                Some(AskState::Answered(a)) if a.by.is_none() && card_at == Some(a.at) => {
                    Some((id, &a.ask))
                }
                _ => None,
            })
            .collect();
        // A card sent back (#2881): who decides, as the button said, and whether the asker is
        // there to be told so. Nobody is told to wait for itself.
        let sent_back = avoidable == Some(true) && answer.starts_with(SENT_BACK);
        let decider = (sent_back.then(|| self.state.decides_sent_back(open))).flatten();
        let asker = self.state.running_now(&open.by);
        let asker_up = self.state.agents.contains_key(&asker);
        let mut to = to.to_string();
        // The order to a decider that is not the asker, where the asker is told beside it.
        let mut order = None;
        if sent_back {
            let waiting: Vec<String> = (passed.iter())
                .map(|(_, q)| self.state.running_now(&q.by))
                .filter(|who| Some(who) != decider.as_ref())
                .collect();
            let theirs = match waiting.is_empty() {
                true => String::new(),
                false => format!(
                    " [{} wait for your answer: tell them what is decided]",
                    waiting.join(", ")
                ),
            };
            match &decider {
                Some(decider) if *decider != asker && asker_up => {
                    to = asker.clone();
                    text = format!(
                        "{text} [the operator sent this back: your lead {decider} decides, wait for its word; do not raise the same card again]"
                    );
                    let tell_it = order_to_decide(&open.by, &open.question, answer, Some(&asker));
                    order = Some((decider.clone(), tell_it + &theirs));
                }
                Some(decider) if *decider != asker => {
                    to = decider.clone();
                    let tell_it = order_to_decide(&open.by, &open.question, answer, None);
                    text = tell_it + &theirs;
                }
                _ => {
                    if asker_up {
                        to = asker.clone();
                    }
                    text = format!(
                        "{text} [the operator sent this back: decide it yourself by your lead's rules, or ask your own lead; what those rules keep for the operator stays the operator's; do not raise the same card again]{theirs}"
                    );
                }
            }
        }
        let msg = tell(&to, if approve { "APPROVED" } else { "ANSWER" }, text);
        let find_msg = finder.as_ref().map(|finder| {
            tell(
                finder,
                "FYI",
                format!(
                    "{} asked \"{}\" and the operator answered only \"{answer}\": find the decision (`agent-fleet decisions <words>`, the repository, the log) and answer {} with it; do not put it back to the operator",
                    open.by, open.question, open.by
                ),
            )
        });
        // The implementer's lead hears what the operator told it. A card sent back is its
        // decider's order instead: a kind that is acted on and handed on, and acks no card.
        let told_lead = (self.is_implementer(&open.by) && !sent_back)
            .then(|| self.state.roles.get(&open.by).and_then(|r| r.lead.clone()))
            .flatten()
            .filter(|lead| finder.as_ref() != Some(lead));
        let lead_msg = match order {
            Some((decider, said)) => Some(tell(&decider, "DECIDE", said)),
            None => told_lead.as_ref().map(|lead| {
                let said = format!(
                    "the operator answered {}'s ask \"{}\": {answer}",
                    open.by, open.question
                );
                tell(lead, "FYI", said)
            }),
        };
        // A question that waits on an agent is closed for it too: without this it would not
        // hear (#2823). So are those its reminders reached above it; an escalated one has passed
        // the project lead too, though it keeps no trace of that. Once each: not where one of
        // the tells above already goes there.
        let lead = || self.state.project_lead(&open.project);
        let above = match open.reminder {
            crate::state::Reminder::Raised { .. } => [lead(), None],
            crate::state::Reminder::Escalated { .. } => {
                [self.state.coordinator().map(str::to_string), lead()]
            }
            _ => [None, None],
        };
        let mut waiting: Vec<String> = Vec::new();
        for a in (self.state.answerer(open).into_iter()).chain(above.into_iter().flatten()) {
            let told = a == to
                || a == open.by
                || finder.as_ref() == Some(&a)
                || told_lead.as_ref() == Some(&a)
                || decider.as_ref() == Some(&a);
            if !told && !waiting.contains(&a) {
                waiting.push(a);
            }
        }
        let waits_msgs = waiting.iter().map(|agent| {
            tell(
                agent,
                "FYI",
                format!(
                    "the operator answered {}'s ask \"{}\": {answer}. It is closed for you",
                    open.by, open.question
                ),
            )
        });
        let mut answered = board_event(
            open,
            now,
            Known::AskAnswered(event::AskAnswered {
                said: None,
                rule: None,
                why: None,
                avoidable,
                answer: answer.into(),
                approve,
                approves: approve.then(|| open.question.clone()),
                msg: msg.id.clone(),
            }),
        )
        .re(ask);
        answered.task = open.task.clone();
        let mut events: Vec<_> = [Some(msg), find_msg, lead_msg]
            .into_iter()
            .flatten()
            .chain(waits_msgs)
            .chain([answered])
            .collect();
        // The questions this card passes on get the same answer, in the same transaction
        // (#1750); a changed answer replaces the one they had from this card.
        for (id, question) in passed {
            let by = self.state.running_now(&question.by);
            let who = decider.as_deref().unwrap_or(&asker);
            // What the record says: the words that went to the card say nothing to this asker.
            let recorded = match sent_back {
                true => format!("{SENT_BACK_FOR}{} decides", short_name(who)),
                false => answer.to_string(),
            };
            // One that is gone waits for nothing: its tell is the decider's, to decide.
            let is_gone = sent_back && !self.state.agents.contains_key(&by);
            let mut text = if sent_back && (who == by || is_gone) {
                format!(
                    "the operator sent your question \"{}\", passed on by {}, back: it is yours to decide, by your lead's rules; what those keep for the operator stays the operator's",
                    question.question, open.by
                )
            } else if sent_back {
                format!(
                    "the operator sent your question \"{}\", passed on by {}, back: {who} decides and tells you; do not decide it yourself",
                    question.question, open.by
                )
            } else {
                format!(
                    "the operator answered your question \"{}\", passed on by {}: {answer}",
                    question.question, open.by
                )
            };
            if approve {
                text = format!(
                    "{text} (approves: {})",
                    self.state.what_a_yes_approves(open)
                );
            }
            if let Some(old) = prior {
                text = format!("{text} (replaces: {old})");
            }
            let to = match (sent_back, is_gone) {
                (false, _) => question.by.as_str(),
                (true, false) => by.as_str(),
                (true, true) => who,
            };
            let msg = board_event(question, now, answer_tell(to, id, "ANSWER", text));
            let mut answered = board_event(
                question,
                now,
                Known::AskAnswered(event::AskAnswered {
                    said: None,
                    rule: None,
                    why: None,
                    avoidable: sent_back.then_some(true),
                    answer: recorded,
                    approve: false,
                    approves: None,
                    msg: msg.id.clone(),
                }),
            )
            .re(id);
            answered.task = question.task.clone();
            events.extend([msg, answered]);
        }
        events.into_iter().map(checked).collect()
    }

    /// Appends `events` in one transaction and folds them: the log has all of them or none.
    fn append_all(&mut self, events: Vec<event::Event>) -> Result<Accepted, Reject> {
        let asked = events.last().map(|e| e.id.clone());
        let events = self.with_stage_follows(events);
        self.store
            .bulk(&events)
            .map_err(|e| Reject::Internal(e.to_string()))?;
        self.events += events.len() as u64;
        let mut last = Err(Reject::Internal("no event to write".into()));
        for e in events {
            let asked = asked.as_ref() == Some(&e.id);
            let accepted = self.applied(e);
            if asked || accepted.is_err() {
                last = accepted;
            }
        }
        last
    }

    /// `events` with what the hub writes of its own for a goal's stages (#3035), each after the
    /// one that causes it and in the same commit: every path that appends comes through here.
    fn with_stage_follows(&self, events: Vec<event::Event>) -> Vec<event::Event> {
        if self.state.stages_off || !events.iter().any(crate::state::stage_followed) {
            return events;
        }
        let mut after = self.state.clone();
        let mut out = Vec::new();
        for e in events {
            let follows = after.stage_follows(&e);
            after.apply(&e);
            out.push(e);
            for f in follows {
                after.apply(&f);
                out.push(f);
            }
        }
        out
    }

    /// Saves the operator's answer without sending it (#1269): `send_due` sends it `HOLD` later,
    /// unless `undo` takes it back first. The same `press` again is the same press, also after
    /// the send.
    pub fn hold(
        &mut self,
        ask: &str,
        answer: &str,
        said: impl Into<Said>,
        replaces: Option<&str>,
        press: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Held, Reject> {
        let said = said.into();
        check_press(press)?;
        self.send_due(now);
        let known = match self.state.asks.get(ask) {
            Some(AskState::Pending(p)) => Some(&p.hold),
            Some(AskState::Answered(a)) => a.hold.as_ref(),
            _ => None,
        };
        if let Some(h) = known.filter(|h| h.press == press) {
            return Ok(Held {
                hold: Some(h.clone()),
                duplicate: true,
            });
        }
        let (open, prior, said) = match self.answerable(ask, answer, said, replaces)? {
            // The answer in force already says this: there is nothing to hold or to undo.
            Answerable::Duplicate(_) => {
                return Ok(Held {
                    hold: None,
                    duplicate: true,
                });
            }
            Answerable::New { open, prior, said } => (open, prior, said),
        };
        let answer = answer.trim();
        // What the deadline will write is checked now, while the operator can still be told.
        self.answer_events(ask, &open, prior.as_deref(), answer, said, now)?;
        let until = now + HOLD;
        let e = checked(
            board_event(
                &open,
                now,
                Known::AnswerHeld(event::AnswerHeld {
                    avoidable: said.avoidable,
                    answer: answer.into(),
                    approve: said.approve,
                    replaces: prior,
                    press: press.into(),
                    until,
                }),
            )
            .re(ask),
        )?;
        let held = self.append(e)?.id;
        Ok(Held {
            hold: Some(crate::state::AnswerHold {
                held,
                press: press.into(),
                until,
            }),
            duplicate: false,
        })
    }

    /// Takes back the held answer `held` before it is sent (#1269): the ask is open again, or
    /// has the answer it had before. A conflict once it was sent, or when another one is held.
    pub fn undo(
        &mut self,
        ask: &str,
        held: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), Reject> {
        // One whose time is up is sent first, so a late Undo hears what stands.
        self.send_due(now);
        let state = self
            .state
            .asks
            .get(ask)
            .ok_or_else(|| Reject::BadRequest(format!("no ask {ask}")))?;
        let Some(p) = state.pending().filter(|_| {
            state
                .next(&crate::state::AskMove::Undone { held, at: now })
                .is_some()
        }) else {
            return Err(Reject::Conflict(match state {
                AskState::Answered(a) => {
                    format!("too late to undo: the answer \"{}\" was sent", a.answer)
                }
                AskState::Pending(p) => format!(
                    "that is not the answer waiting to be sent, or its time is up: \"{}\"",
                    p.answer
                ),
                AskState::Open(_) | AskState::Passed(_) => "there is no answer to undo".into(),
                AskState::Withdrawn(_) => {
                    "there is no answer to undo: the ask was withdrawn".into()
                }
            }));
        };
        let e = checked(
            board_event(
                &p.ask,
                now,
                Known::AnswerUndone(event::AnswerUndone { held: held.into() }),
            )
            .re(ask),
        )?;
        self.append(e).map(drop)
    }

    /// Sends every held answer whose time is up at `now`, the oldest deadline first (#1269).
    /// Returns whether all of them went out; one that did not stays pending and is tried again.
    fn send_due(&mut self, now: chrono::DateTime<chrono::Utc>) -> bool {
        let mut due: Vec<(String, crate::state::Pending)> = self
            .state
            .asks
            .iter()
            .filter_map(|(id, a)| Some((id, a.pending()?)))
            .filter(|(_, p)| p.hold.until <= now)
            .map(|(id, p)| (id.clone(), p.clone()))
            .collect();
        due.sort_by_key(|(_, p)| p.hold.until);
        let mut all = true;
        for (ask, p) in due {
            let prior = p.prior.as_ref().map(|a| a.answer.as_str());
            let sent = self
                .answer_events(
                    &ask,
                    &p.ask,
                    prior,
                    &p.answer,
                    Said {
                        approve: p.approve,
                        avoidable: p.avoidable,
                    },
                    now,
                )
                .and_then(|events| self.append_all(events));
            if let Err(e) = sent {
                self.complain(format_args!("the held answer to {ask} was not sent: {e:?}"));
                all = false;
            }
        }
        all
    }

    /// Hands each answer nobody took for `HAND_ON` to the next one up who is up: the asker's
    /// leads, nearest first, then the coordinator (#1350). Each gets it once; the last keeps it.
    fn hand_on(&mut self, now: chrono::DateTime<chrono::Utc>) {
        let s = &self.state;
        let due: Vec<event::Event> = s
            .asks
            .iter()
            .filter_map(|(ask, state)| match state {
                // A host's escalation is answered to the coordinator: nobody stands above.
                AskState::Answered(a)
                    if a.acked.is_none()
                        && host_of(&a.ask).is_none()
                        && !(a.by.is_none()
                            && a.avoidable == Some(true)
                            && a.answer.starts_with(SENT_BACK_FOR)) =>
                {
                    Some((ask, a))
                }
                _ => None,
            })
            .filter_map(|(ask, a)| {
                let tells = s.answer_tells(ask, a);
                let (_, first) = tells.first()?;
                let (_, last) = tells.last()?;
                if now - last.since < HAND_ON {
                    return None;
                }
                let by = a.ask.by.as_str();
                let whose = a
                    .by
                    .as_ref()
                    .map_or_else(|| "the operator's".into(), |l| format!("{l}'s"));
                let next = s.next_up(by, |to| tells.iter().any(|(_, m)| m.to == to))?;
                // Sent back (#2881), the one above is told to decide, never to wait for
                // whom the asker's own tell names, which can be itself.
                let sent_back = a.by.is_none()
                    && a.avoidable == Some(true)
                    && a.answer.starts_with(SENT_BACK);
                let said = match sent_back {
                    true => {
                        let waiting: Vec<String> = (a.ask.passes.iter())
                            .filter_map(|id| match s.asks.get(id) {
                                Some(AskState::Answered(p)) if p.at == a.at => {
                                    Some(s.running_now(&p.ask.by))
                                }
                                _ => None,
                            })
                            .filter(|who| *who != next)
                            .collect();
                        let order = order_to_decide(by, &a.ask.question, &a.answer, None);
                        match waiting.is_empty() {
                            true => order,
                            false => format!(
                                "{order} [{} wait for your answer: tell them what is decided]",
                                waiting.join(", ")
                            ),
                        }
                    }
                    false => first.text.clone(),
                };
                let e = board_event(
                    &a.ask,
                    now,
                    Known::MsgSent(event::MsgSent {
                        to: next,
                        kind: first.kind.clone(),
                        reference: ask.clone(),
                        text: format!(
                            "[{whose} answer, relayed from {by}, who did not take it; see to it. Question: \"{}\"] {}",
                            a.ask.question, said
                        ),
                        closes: Vec::new(),
                        group: None,
                        answer_by: None,
                    }),
                );
                checked(e)
                    .map_err(|err| eprintln!("agent-fleet hub: {ask} was not handed on: {err:?}"))
                    .ok()
            })
            .collect();
        for e in due {
            if let Err(err) = self.append(e) {
                self.complain(format_args!("an answer was not handed on: {err:?}"));
            }
        }
    }
}

/// The host that raised `ask` as its escalation.
fn host_of(ask: &crate::state::Ask) -> Option<&str> {
    ask.by.strip_prefix("host:")
}

/// The last part of an agent's id.
fn short_name(agent: &str) -> &str {
    agent.rsplit('/').next().unwrap_or(agent)
}

/// What the one who decides a card sent back is told. `asker`: who waits for the decision, where
/// it is still there.
fn order_to_decide(by: &str, question: &str, answer: &str, asker: Option<&str>) -> String {
    let tell = asker.map_or_else(String::new, |a| format!(". Tell {a} what you decide"));
    format!(
        "the operator sent {by}'s ask \"{question}\" back ({answer}): it is yours to decide now, by your lead's rules; what those keep for the operator stays the operator's; do not raise the same card again{tell}"
    )
}

/// How long a held answer waits for an Undo before the hub sends it (#1269).
const HOLD: chrono::Duration = crate::state::UNDO_TIME;

/// How long the one who has an answer may leave it unread before it goes one higher (#1350).
const HAND_ON: chrono::Duration = chrono::Duration::minutes(3);

/// A search of the log made outside the hub lock (#2363): whether the log up to position `to`
/// holds `value`. What was appended after `to` is for `Hub::logged` to read.
pub struct Searched {
    value: String,
    to: i64,
    found: bool,
}

impl Searched {
    /// On a read-only twin of the log at `db`.
    fn in_log(db: &Path, value: String, ty: Option<&str>) -> anyhow::Result<Self> {
        let store = Store::open_readonly(db)?;
        // The position first: a row appended during the search is read again, never missed.
        let to = store.last_seq()?;
        let found = store.mentions_after(&value, ty, 0)?;
        Ok(Self { value, to, found })
    }
}

/// `Searched::in_log` off the runtime and the lock. `None` with no file to open (tests) or a
/// read that failed: the search then runs under the lock.
async fn search_outside(hub: &Shared, value: String, ty: Option<&'static str>) -> Option<Searched> {
    let db = hub.lock().unwrap().db.clone()?;
    tokio::task::spawn_blocking(move || Searched::in_log(&db, value, ty).ok())
        .await
        .ok()?
}

/// The longest press id a page may send.
const MAX_PRESS: usize = 64;

fn check_press(press: &str) -> Result<(), Reject> {
    if press.is_empty() || press.chars().count() > MAX_PRESS {
        return Err(Reject::BadRequest(format!(
            "this needs `press`: 1 to {MAX_PRESS} characters"
        )));
    }
    Ok(())
}

/// The start of the `ref` of the tell the board's task field sends (#1496).
const PRESS_REF: &str = "press:";
/// The one event type `Hub::give` writes a press in: every earlier press is one of these, so
/// only they are searched, all of them, however old the retry.
const PRESS_TYPE: &str = "msg.sent";
/// How many sent tasks the board lists.
const GIVEN_SHOWN: usize = 3;
/// How long a finished one stays listed (#1971).
const DONE_SHOWN: chrono::Duration = chrono::Duration::minutes(10);
/// The store's note of the sent tasks the operator cleared from the list: a JSON list of ids.
/// The hub's own, not an event: it changes nothing about the work.
const DISMISSED: &str = "board.dismissed";
/// The meta key of the notes cleared from the Inbox.
const CLEARED: &str = "board.notes.cleared";

/// How often the hub looks for held answers whose time is up, and how soon it tries again after
/// one could not be written. Polled by the wall clock: a sleep to the deadline would stand still
/// while the machine does.
const SEND_POLL: Duration = Duration::from_millis(250);
const SEND_RETRY: Duration = Duration::from_secs(5);

/// Compares this hub's commit with the one the host of its machine reports (#2507). `name` is the
/// node name, as `panes` takes it: a host under another name is not found, and nothing is said.
async fn look_at_own_host(
    hub: &Shared,
    name: &str,
    commit: Option<&str>,
    clone: &Path,
    now: chrono::DateTime<chrono::Utc>,
    proved: &mut Option<String>,
) {
    let (theirs, last) = {
        let hub = hub.lock().unwrap();
        let host = hub.state.hosts.get(name);
        (host.and_then(|h| h.commit.clone()), hub.runs.clone())
    };
    let differs = commit.zip(theirs).filter(|(ours, theirs)| ours != theirs);
    let runs = match differs {
        None => None,
        // Git answered for this commit of the host, whichever way: it is not asked again.
        Some((_, theirs)) if proved.as_ref() == Some(&theirs) => return,
        Some((ours, theirs)) => {
            let says = format!("agent-fleet - {theirs}");
            let older = match crate::update::can_follow(clone, Some(ours), &says).await {
                Ok(()) => Some(true),
                // Proved not older: a restart of the hub would bring it nothing.
                Err(Refusal::Definite(_)) => None,
                Err(Refusal::Retry(_)) => Some(false),
            };
            // "Cannot tell" is no proof: asked again at the next look.
            *proved = (older != Some(false)).then(|| theirs.clone());
            older.map(|older| crate::state::HubRuns {
                host: name.into(),
                commit: ours.into(),
                since: last.map_or(now, |l| l.since),
                host_commit: theirs,
                older,
            })
        }
    };
    hub.lock().unwrap().runs = runs;
}

/// Apart from the sending loop, which must not wait for git.
async fn look_at_own_host_forever(hub: Shared) {
    let name = panes::Local::default().host;
    let mut proved = None;
    loop {
        let clone = crate::update::clone_dir();
        let commit = crate::cmdline::COMMIT;
        let now = chrono::Utc::now();
        look_at_own_host(&hub, &name, commit, &clone, now, &mut proved).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// How often the hub looks for due tasks and for questions nobody answered.
const DUE_POLL: Duration = Duration::from_secs(60);

async fn ring_due_forever(hub: Shared) {
    loop {
        tokio::time::sleep(DUE_POLL).await;
        let (mut hub, now) = (hub.lock().unwrap(), chrono::Utc::now());
        hub.ring_due(now);
        hub.remind_owed(now);
    }
}

impl Hub {
    /// Writes each ring a due task asks for (#2656). The hub is the one writer, so an owner on
    /// any host hears it once; the fold reads back from the log who has.
    fn ring_due(&mut self, now: chrono::DateTime<chrono::Utc>) {
        for ring in self.state.due_rings(now) {
            let actor = event::Actor {
                kind: ActorKind::Hub,
                id: "hub".into(),
            };
            let tell = Known::MsgSent(event::MsgSent {
                to: ring.to,
                // Every host that runs rings it; with no `re` it marks no question as rung.
                kind: crate::state::STILL_WAITING.into(),
                reference: ring.task.clone(),
                text: ring.text,
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let mut e = event::Envelope::new(actor, ring.project, tell).task(ring.task);
            e.ts = now;
            if let Err(why) = self.append(e.into_event()) {
                self.complain(format_args!("cannot ring a due task: {why:?}"));
            }
        }
    }
}

async fn send_due_forever(hub: Shared) {
    loop {
        let all = {
            let mut hub = hub.lock().unwrap();
            let now = chrono::Utc::now();
            hub.hand_on(now);
            let closed = hub.close_held_goals(now);
            hub.send_due(now) && closed
        };
        tokio::time::sleep(if all { SEND_POLL } else { SEND_RETRY }).await;
    }
}

/// What the refusal of a chat answer says (#2173); `ask withdraw` adds the way on to it.
pub(crate) const WAITS_FOR_PRESS: &str = "waits for a press on the board";

/// What `Hub::hold` did. `hold` is `None` only when the answer in force already says the same.
#[derive(Debug, PartialEq)]
pub struct Held {
    hold: Option<crate::state::AnswerHold>,
    duplicate: bool,
}

/// What the operator says with an answer's words: an approval, and the tick (#1741).
#[derive(Debug, Clone, Copy)]
pub struct Said {
    pub approve: bool,
    /// "The asker should have answered this"; `None`: no tick was shown.
    pub avoidable: Option<bool>,
}

/// An answer with no tick shown.
impl From<bool> for Said {
    fn from(approve: bool) -> Self {
        Self {
            approve,
            avoidable: None,
        }
    }
}

/// What an answer the operator may give would do.
enum Answerable {
    /// The answer in force says the same: the id of its tell.
    Duplicate(String),
    New {
        open: Box<crate::state::Ask>,
        /// The answer it replaces.
        prior: Option<String>,
        /// As it is to be written.
        said: Said,
    },
}

fn board_operator() -> event::Actor {
    event::Actor {
        kind: ActorKind::Human,
        id: event::BOARD_ACTOR.into(),
    }
}

/// The doorbell that carries an answer about the ask `reference`.
fn answer_tell(to: &str, reference: &str, kind: &str, text: String) -> Known {
    Known::MsgSent(event::MsgSent {
        to: to.into(),
        kind: kind.into(),
        reference: reference.into(),
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    })
}

/// An event the board's operator writes about the ask `open`.
fn board_event(
    open: &crate::state::Ask,
    now: chrono::DateTime<chrono::Utc>,
    body: Known,
) -> event::Envelope<Known> {
    let mut e = event::Envelope::new(board_operator(), open.project.clone(), body);
    e.ts = now;
    e
}

/// Through the same parser as every write, with the human channel open.
fn checked(e: event::Envelope<Known>) -> Result<event::Event, Reject> {
    let raw = serde_json::to_value(&e).map_err(|err| Reject::Internal(err.to_string()))?;
    event::parse_human(&raw)?;
    Ok(e.into_event())
}

/// Which actors a bearer token may post as.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    /// The shared token file: every actor, except a host that has a token of its own (named here).
    Shared(Arc<BTreeSet<String>>),
    /// `host:<name>` in the token table: that host and the agents on it.
    Host(String),
    /// `agent:<name>` in the token table: the agents on that host.
    Agents(String),
}

impl Scope {
    /// The one host a scoped token speaks for: `None` for the shared (operator) token.
    pub(crate) fn host(&self) -> Option<&str> {
        match self {
            Scope::Shared(_) => None,
            Scope::Host(h) | Scope::Agents(h) => Some(h),
        }
    }

    fn may_post(&self, a: &event::Actor) -> bool {
        let host = a.id.strip_prefix("host:");
        let agent_host = crate::agent_id::agent_host(&a.id);
        match (self, &a.kind) {
            (Scope::Shared(own), ActorKind::Host) => !host.is_some_and(|h| own.contains(h)),
            (Scope::Shared(_), _) => true,
            (Scope::Host(h), ActorKind::Host) => host == Some(h),
            (Scope::Host(h) | Scope::Agents(h), ActorKind::Agent) => agent_host == Some(h),
            _ => false,
        }
    }
}

fn parse_scope(s: &str) -> Result<Scope> {
    let (kind, name) = s.split_once(':').unwrap_or_default();
    if name.is_empty() || name.contains(|c: char| c == '/' || c.is_whitespace()) {
        bail!("scope {s:?}: expected host:<name> or agent:<name>");
    }
    match kind {
        "host" => Ok(Scope::Host(name.into())),
        "agent" => Ok(Scope::Agents(name.into())),
        _ => bail!("scope {s:?}: expected host:<name> or agent:<name>"),
    }
}

/// The hub's bearer tokens: the shared token file, and the scoped ones in the token table.
pub struct Tokens {
    shared: String,
    scoped: Vec<(String, Scope)>,
    /// Hosts with a `host:` token, which the shared token may no longer post as.
    own: Arc<BTreeSet<String>>,
    /// The file of pane tokens (#2500). Its tokens are no [`Scope`]: they open the two sockets
    /// of a host's panes and nothing else.
    panes: Option<PathBuf>,
    /// Where the files of the links to other hubs are (#2570). A peer's token is no [`Scope`]:
    /// it opens `/peer/link` and nothing else.
    peers_dir: Option<PathBuf>,
}

impl Tokens {
    pub fn new(shared: String) -> Self {
        Self {
            shared,
            scoped: Vec::new(),
            own: Arc::default(),
            panes: None,
            peers_dir: None,
        }
    }

    /// The shared token plus the table's `<scope> <token>` lines; no table is an empty one.
    pub fn load(shared: String, table: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(table) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", table.display())),
        };
        let mut t = Self::new(shared);
        let mut own = BTreeSet::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // Never echo the line: it holds a token.
            let mut words = line.split_whitespace();
            let (Some(scope), Some(token), None) = (words.next(), words.next(), words.next())
            else {
                bail!("{}:{}: expected `<scope> <token>`", table.display(), n + 1);
            };
            let scope =
                parse_scope(scope).with_context(|| format!("{}:{}", table.display(), n + 1))?;
            if let Scope::Host(h) = &scope {
                own.insert(h.clone());
            }
            t.scoped.push((token.into(), scope));
        }
        t.own = Arc::new(own);
        t.panes = Some(table.with_file_name(crate::remote_pane::TOKENS));
        t.peers_dir = table.parent().map(Path::to_path_buf);
        Ok(t)
    }

    /// The host `presented` is the pane token of, as `table` says now.
    fn pane_host(table: &Path, presented: &str) -> Option<String> {
        let text = std::fs::read_to_string(table).ok()?;
        let mut found = None;
        for line in text.lines() {
            if let Some((scope, token)) = line.trim().split_once(' ')
                && let Some(host) = scope.strip_prefix("panes:")
                && same(presented.as_bytes(), token.trim().as_bytes())
            {
                found = Some(host.to_string());
            }
        }
        found
    }

    /// Whether `table` holds a pane token for `host`.
    fn names_pane_host(table: &Path, host: &str) -> bool {
        let line = format!("panes:{host} ");
        std::fs::read_to_string(table).is_ok_and(|t| t.lines().any(|l| l.trim().starts_with(&line)))
    }

    /// The token a browser signs in with.
    fn shared(&self) -> &str {
        &self.shared
    }

    /// Compares against every token, so timing does not tell which one matched.
    fn scope_of(&self, presented: &str) -> Option<Scope> {
        let p = presented.as_bytes();
        let mut found = same(p, self.shared.as_bytes()).then(|| Scope::Shared(self.own.clone()));
        for (t, s) in &self.scoped {
            if same(p, t.as_bytes()) {
                found = Some(s.clone());
            }
        }
        found
    }
}

/// `agent-fleet mint-token`: a new token for `scope` in `out` (mode 0600, never overwritten),
/// and its line in the hub's token table. The hub reads the table when it starts.
pub fn mint(table: &Path, scope: &str, out: &Path) -> Result<()> {
    // A pane token and a peer's go into files of their own, which no older hub reads.
    if let Some(peer) = scope.strip_prefix("peer:") {
        crate::peers::check_name(peer)?;
        let dir = table.parent().context("the token table has no directory")?;
        crate::peers::may_let_in(dir, peer)?;
        let token = crate::client::write_new_token(out)?;
        return crate::peers::let_in(dir, peer, &token);
    }
    let pane = scope.strip_prefix("panes:");
    let pane_table = table.with_file_name(crate::remote_pane::TOKENS);
    let table = match pane {
        Some(host) => {
            parse_scope(&format!("host:{host}"))?;
            pane_table.as_path()
        }
        None => {
            parse_scope(scope)?;
            table
        }
    };
    let token = crate::client::write_new_token(out)?;
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(table)
        .with_context(|| format!("open {}", table.display()))?;
    writeln!(f, "{scope} {token}")?;
    Ok(())
}

type Shared = Arc<Mutex<Hub>>;

/// How often the hub looks whether its binary was replaced.
const BINARY_POLL: Duration = Duration::from_secs(5);

/// Names the listening sockets a restarting hub hands to the binary that replaces it (#789):
/// `<addr>=<fd>,…`. Every hub reads it since #790, so the writer is on (#793).
const HANDED_FDS: &str = "AGENT_FLEET_HUB_FDS";

/// The sockets this hub serves, kept for `restart_in_place` to hand on.
static LISTENING: std::sync::OnceLock<Vec<(SocketAddr, RawFd)>> = std::sync::OnceLock::new();

/// The `HANDED_FDS` value for `socks`.
fn handed_spec(socks: &[(SocketAddr, RawFd)]) -> String {
    let e: Vec<String> = socks.iter().map(|(a, fd)| format!("{a}={fd}")).collect();
    e.join(",")
}

/// Makes `c` hand `socks` to the program it execs: the spec in the environment, and close-on-exec
/// cleared in the child after the fork, so no child the hub forked earlier inherits a listener.
fn hand_over(c: &mut std::process::Command, socks: &[(SocketAddr, RawFd)]) {
    use std::os::unix::process::CommandExt;
    c.env(HANDED_FDS, handed_spec(socks));
    let fds: Vec<RawFd> = socks.iter().map(|(_, fd)| *fd).collect();
    // SAFETY: only async-signal-safe calls (fcntl) between fork and exec.
    unsafe {
        c.pre_exec(move || {
            for &fd in &fds {
                let f = libc::fcntl(fd, libc::F_GETFD);
                if f >= 0 {
                    libc::fcntl(fd, libc::F_SETFD, f & !libc::FD_CLOEXEC);
                }
            }
            Ok(())
        });
    }
}

/// The sockets in a `HANDED_FDS` value. A malformed entry is skipped.
fn handed(spec: &str) -> HashMap<SocketAddr, RawFd> {
    spec.split(',')
        .filter_map(|e| {
            let (a, fd) = e.rsplit_once('=')?;
            Some((a.parse().ok()?, fd.parse().ok()?))
        })
        .collect()
}

/// The listener for `a`: the socket a predecessor handed over for it, else a fresh bind. A handed
/// fd is taken only when it is a listening socket on exactly `a`; any other is left untouched.
async fn listener(
    a: SocketAddr,
    from: &mut HashMap<SocketAddr, RawFd>,
) -> std::io::Result<tokio::net::TcpListener> {
    use std::os::fd::FromRawFd;
    if let Some(fd) = from.remove(&a) {
        // SAFETY: the fd came from our predecessor through `HANDED_FDS`; `ManuallyDrop` leaves
        // it open whenever it is not the socket we expect.
        let l = std::mem::ManuallyDrop::new(unsafe { std::net::TcpListener::from_raw_fd(fd) });
        if listening_stream(fd) && l.local_addr().is_ok_and(|got| got == a) {
            let l = std::mem::ManuallyDrop::into_inner(l);
            set_cloexec(fd);
            // A handed socket that cannot be taken is closed, and the address bound afresh.
            if l.set_nonblocking(true).is_ok()
                && let Ok(l) = tokio::net::TcpListener::from_std(l)
            {
                return Ok(l);
            }
        }
    }
    tokio::net::TcpListener::bind(a).await
}

/// Whether `fd` is an unconnected TCP socket: a UDP socket or a connected stream on the same
/// address is not one to accept on. (`SO_ACCEPTCONN` would say "listening" directly, but macOS
/// refuses it with ENOPROTOOPT.)
fn listening_stream(fd: RawFd) -> bool {
    let mut ty: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: getsockopt writes at most `len` bytes into `ty`; a non-socket fd returns -1.
    let stream = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut ty).cast(),
            &raw mut len,
        )
    } == 0
        && ty == libc::SOCK_STREAM;
    let mut peer: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut plen = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: getpeername writes at most `plen` bytes into `peer`; it fails on an unconnected socket.
    let connected = unsafe { libc::getpeername(fd, (&raw mut peer).cast(), &raw mut plen) } == 0;
    stream && !connected
}

/// Marks a taken-over socket close-on-exec again, so the hub's own children never inherit it.
fn set_cloexec(fd: RawFd) {
    // SAFETY: F_GETFD/F_SETFD on an fd this process holds; a failure leaves the flag as it was.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

/// Replaces this process with the new binary: same pid, so a supervisor sees no exit, and with
/// none nothing is lost. The listening sockets go to the new hub (#793), which serves them before
/// it loads the log (#789). If the exec fails, exit 75 and let a supervisor start it.
fn restart_in_place(exe: &Path) -> ! {
    use std::os::unix::process::CommandExt;
    let mut c = restart_command(exe);
    hand_over(&mut c, LISTENING.get().map_or(&[], |v| v));
    crate::daemon_log::hand_back(&mut c);
    let err = c.exec();
    eprintln!(
        "agent-fleet hub: cannot start {}: {err}; exiting",
        exe.display()
    );
    crate::daemon_log::exit(crate::update::RESTART_STATUS)
}

/// How long the new binary may take to read the whole log.
const CHECK_LIMIT: Duration = Duration::from_secs(120);
/// How soon a follow check that proved nothing is run again.
const RETRY: Duration = Duration::from_secs(60);

/// The real check before the exec: the new binary runs and names itself, it is the same commit
/// as this one or built on it (not a rollback; unknown refuses), and it can run this hub's log
/// (`hub --check`, read-only, with this hub's own arguments): replacing the only hub with a
/// binary that cannot start would leave no hub.
async fn followable(exe: &Path, config: Option<&Path>) -> Result<(), Refusal> {
    // The commit the machine holds; a table that cannot be read holds none, so older is refused.
    let held = config
        .and_then(|d| crate::fleet_config::update_config(d).ok())
        .and_then(|c| c.hold)
        .map(|h| h.commit);
    // A Homebrew install has no clone: the version orders two builds.
    let clone = crate::update::clone_dir();
    followable_with(
        exe,
        crate::cmdline::homebrew()
            .is_none()
            .then_some(clone.as_path()),
        crate::cmdline::COMMIT,
        held.as_deref(),
        CHECK_LIMIT,
    )
    .await
}

async fn followable_with(
    exe: &Path,
    clone: Option<&Path>,
    running: Option<&str>,
    held: Option<&str>,
    limit: Duration,
) -> Result<(), Refusal> {
    // It did not run, or not in time: nothing is proved either way.
    let says = crate::update::binary_says(exe)
        .await
        .map_err(|e| Refusal::Retry(format!("{e:#}")))?;
    // An older build is followed only when it is the very commit the machine holds (#2003).
    let goes_back = held.is_some_and(|h| says.split_whitespace().last() == Some(h));
    match clone {
        _ if goes_back => {}
        Some(clone) => crate::update::can_follow(clone, running, &says).await?,
        None => version_follows(crate::cmdline::VERSION, running, &says)?,
    }
    let mut check = tokio::process::Command::from(restart_command(exe));
    check.arg("--check");
    crate::update::probe(check, limit)
        .await
        .map_err(|e| match e {
            Refusal::Definite(w) => Refusal::Definite(format!("it cannot run this hub's log: {w}")),
            Refusal::Retry(w) => {
                Refusal::Retry(format!("could not run {} hub --check: {w}", exe.display()))
            }
        })
}

/// The pointer file a hub on `db` writes: the instance's own `hub` file for its own db (or none
/// given), else none, so a test or copy never repoints the instance's clients (#809).
pub fn hub_file_for(db: Option<&Path>, paths: &crate::client::Paths) -> Option<PathBuf> {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    db.is_none_or(|d| canon(d) == canon(&paths.hub_db()))
        .then(|| paths.hub_file())
}

/// Puts `url` in the hub file by a file beside it and a rename: a client that reads meanwhile finds
/// the old address or the new one, never an empty file, which it takes for the default hub (#2780).
fn write_hub_file(file: &Path, url: &str) -> std::io::Result<()> {
    let tmp = file.with_extension("tmp");
    let put = || {
        std::fs::write(&tmp, url)?;
        if let Ok(was) = std::fs::metadata(file) {
            std::fs::set_permissions(&tmp, was.permissions())?;
        }
        std::fs::rename(&tmp, file)
    };
    put().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Serves the hub on every address in `listen`. Once bound, writes one URL to `hub_file` when
/// given (#809: not for a hub on a db that is not the instance's), where this instance's clients
/// look: the loopback one when given, so a client on this host does not
/// depend on the network the other addresses ride (3 Nov: a Tailscale blip cut the hub off from
/// its own host).
#[allow(clippy::too_many_arguments)]
pub async fn serve(
    listen: &[SocketAddr],
    db: &Path,
    hub_file: Option<&Path>,
    tokens: Tokens,
    switches: crate::fleet_config::HubConfig,
    host: String,
    instance: String,
    phones: Option<crate::fleet_config::PhonesConfig>,
) -> Result<()> {
    if let Some(a) = listen.iter().find(|a| a.ip().is_unspecified()) {
        bail!("refusing to listen on {a}: bind a specific address (default 127.0.0.1)");
    }
    // Taken before the log loads, which can take a while: a replacement meanwhile is noticed.
    let exe = crate::cmdline::this_exe();
    let started_as = crate::cmdline::running_exe().ok().and_then(|e| file_id(&e));
    // Bound before the log loads (#789): a client meanwhile waits in the accept queue instead of
    // being refused. A restarted hub takes the sockets its predecessor handed over.
    let mut from = std::env::var(HANDED_FDS)
        .map(|s| handed(&s))
        .unwrap_or_default();
    // SAFETY: read once at start, before any other thread looks at the environment.
    unsafe { std::env::remove_var(HANDED_FDS) };
    // With a loopback address to fall back on, an address that will not bind yet (a Tailscale IP
    // before Tailscale is up, 3 Nov) is retried in the background instead of taking the hub down.
    let has_loopback = listen.iter().any(|a| a.ip().is_loopback());
    let mut listeners = Vec::new();
    let mut late = Vec::new();
    for a in listen {
        match listener(*a, &mut from).await {
            Ok(l) => listeners.push(l),
            Err(e)
                if has_loopback
                    && !a.ip().is_loopback()
                    && e.kind() == std::io::ErrorKind::AddrNotAvailable =>
            {
                eprintln!("agent-fleet hub: bind {a}: {e}; retrying every {LATE_BIND_RETRY:?}");
                late.push(*a);
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("bind {a}; if another instance's hub holds it, pass --listen")
                });
            }
        }
    }
    // Pictures live beside the log, one directory per ask (#761).
    let images = db.with_file_name("ask-images");
    let mut hub = Hub::new(Store::open(db)?)?
        .with_images(images)
        .with_files(db.with_file_name("files"));
    hub.local.host = host;
    hub.local.data = db.parent().map(Path::to_owned);
    hub.pane_message_field = switches.pane_message_field;
    // A broken fleet.toml never keeps the hub down: the repository's own prices then.
    let config_dir = crate::fleet_config::machine_dir(&instance);
    let own_prices = config_dir
        .clone()
        .map(|d| crate::fleet_config::prices_override(&d))
        .transpose()
        .and_then(|own| crate::prices::Table::load(own.flatten()));
    match own_prices {
        Ok(table) => hub.prices = table,
        Err(e) => eprintln!("agent-fleet hub: [prices]: {e:#}; going by the repository's"),
    }
    hub.quiet_tells = crate::fleet_config::tells_quiet(config_dir.as_deref());
    hub.machine_dir = config_dir.clone();
    hub.instance = Some(instance);
    // A held answer whose time ran out while no hub ran goes out before any request (#1269).
    hub.send_due(chrono::Utc::now());
    {
        use std::os::fd::AsRawFd;
        let socks = listeners
            .iter()
            .filter_map(|l| Some((l.local_addr().ok()?, l.as_raw_fd())))
            .collect();
        let _ = LISTENING.set(socks);
    }
    let bound = listeners
        .iter()
        .map(|l| l.local_addr())
        .collect::<std::io::Result<Vec<_>>>()?;
    let shown: Vec<String> = bound.iter().map(|a| format!("http://{a}")).collect();
    eprintln!(
        "agent-fleet hub: {} events in {}, listening on {}",
        hub.store.len()?,
        db.display(),
        shown.join(", ")
    );
    // A supervisor's short PATH has no gh, and every verdict is then refused (#634): say so at start.
    let gh = crate::forge::program();
    if !crate::forge::no_connected_repo_on_github()
        && let Err(e) = crate::forge::runs(&gh)
    {
        eprintln!(
            "agent-fleet hub: cannot run {gh}: {e}; verdicts will be refused. Set PATH in the hub's service file"
        );
    }
    if let Some(f) = hub_file {
        write_hub_file(f, &format!("http://{}\n", hub_file_addr(&bound)?))?;
    }
    let shared: Shared = Arc::new(Mutex::new(hub));
    commit::start(&shared, db, Box::new(|_| Ok(())))?;
    let local = format!("http://{}", hub_file_addr(&bound)?);
    // No token in the URL: it would sit in the opener's argv, which every local user can read.
    // The browser has it from `agent-fleet ui`; without it the page asks for it.
    let opener = switches.open_asks.then(|| format!("{local}/#tab=inbox"));
    tokio::spawn(announce_asks(shared.clone(), shown.clone(), opener));
    tokio::spawn(prune_images_forever(shared.clone()));
    tokio::spawn(send_due_forever(shared.clone()));
    tokio::spawn(ring_due_forever(shared.clone()));
    tokio::spawn(look_at_own_host_forever(shared.clone()));
    book::start(&shared, db);
    tokio::spawn(read_tallies(shared.clone()));
    // Only the instance's own hub: another db beside this machine's fleet.toml is a trial.
    if let Some(config) = phones
        && hub_file.is_some()
    {
        let dir = db.parent().unwrap_or(Path::new("."));
        let operator = Scope::Shared(tokens.own.clone());
        phones::start(&shared, config, dir, operator);
    }
    (shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pane_names
        .ends)
        .are_mine();
    let app = router_shared(shared.clone(), tokens);
    match exe {
        Ok(exe) => {
            let at = exe.clone();
            let check = exe.clone();
            tokio::spawn(follow_binary(
                exe,
                started_as,
                BINARY_POLL,
                RETRY,
                move || {
                    let (exe, config) = (check.clone(), config_dir.clone());
                    async move { followable(&exe, config.as_deref()).await }
                },
                move || {
                    // A kept `/board` is answered now, not cut off by the replacement.
                    shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .waiters
                        .release();
                    // Before the lock below, which each write into a pane asks for.
                    let last_words = async {
                        let wait = tokio::time::sleep(Duration::from_millis(200));
                        tokio::join!(wait, crate::pane_keeper::last_word());
                    };
                    let runtime = tokio::runtime::Handle::current();
                    tokio::task::block_in_place(|| runtime.block_on(last_words));
                    // Between requests: one that writes twice (an answer) is not cut in half.
                    let mut held = shared.lock().unwrap_or_else(|e| e.into_inner());
                    held.drain();
                    eprintln!("agent-fleet hub: binary replaced; starting the new one");
                    restart_in_place(&at)
                },
            ));
        }
        Err(e) => eprintln!("agent-fleet hub: cannot follow its binary: {e:#}"),
    }
    let mut set = tokio::task::JoinSet::new();
    for l in listeners {
        let app = app.clone();
        set.spawn(async move {
            let app = app.into_make_service_with_connect_info::<link::Ends>();
            axum::serve(AtOnce(l), app).await
        });
    }
    for a in late {
        let app = app.clone();
        set.spawn(async move {
            loop {
                tokio::time::sleep(LATE_BIND_RETRY).await;
                if let Ok(l) = tokio::net::TcpListener::bind(a).await {
                    eprintln!("agent-fleet hub: now also listening on http://{a}");
                    let app = app.into_make_service_with_connect_info::<link::Ends>();
                    return axum::serve(AtOnce(l), app).await;
                }
            }
        });
    }
    if let Some(r) = set.join_next().await {
        r??;
    }
    Ok(())
}

/// The hub's listener. Each message leaves as it is written. A pane writes several small ones in
/// a row, and held back for the reader's acknowledgement a frame would wait tens of milliseconds
/// behind the word before it (#1855). A type of its own, for `link::Ends` to be read from it.
struct AtOnce(tokio::net::TcpListener);

impl axum::serve::Listener for AtOnce {
    type Io = tokio::net::TcpStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, peer) = axum::serve::Listener::accept(&mut self.0).await;
        // A socket that refuses is only slower.
        let _ = stream.set_nodelay(true);
        (stream, peer)
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// Prints the board's Inbox address for every ask that lands there, and with `[hub] open_asks`
/// opens it in this machine's browser (`open`: the signed-in loopback URL).
async fn announce_asks(hub: Shared, urls: Vec<String>, open: Option<String>) {
    let mut rx = hub.lock().unwrap().tx.subscribe();
    // ponytail: every id announced since start is kept; a hub restart is the reset.
    let mut announced = BTreeSet::new();
    loop {
        let due: Vec<String> = match rx.recv().await {
            Ok((id, json)) => {
                let state = &hub.lock().unwrap().state;
                if board_ask(state, &id, &json) {
                    vec![id]
                } else {
                    Vec::new()
                }
            }
            // Events went by unseen: whatever open Inbox ask was among them is announced now.
            Err(broadcast::error::RecvError::Lagged(n)) => {
                eprintln!("agent-fleet hub: missed {n} events; announcing the open Inbox again");
                let state = &hub.lock().unwrap().state;
                state
                    .inbox()
                    .into_iter()
                    .filter(is_announced)
                    .map(|i| i.id)
                    .collect()
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        for id in due {
            if !announced.insert(id.clone()) {
                continue;
            }
            let at: Vec<String> = urls.iter().map(|u| format!("{u}/#tab=inbox")).collect();
            eprintln!(
                "agent-fleet hub: ask {id} waits on the board: {}",
                at.join(" ")
            );
            if let Some(url) = open.clone() {
                // Not awaited: a browser binary as `$BROWSER` may not exit until it closes.
                tokio::task::spawn_blocking(move || {
                    if let Err(opener) = crate::ui::open_in_browser(&url) {
                        eprintln!(
                            "agent-fleet hub: could not run {opener} to open the board for ask {id}"
                        );
                    }
                });
            }
        }
    }
}

const LATE_BIND_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// The address the hub file names: the first loopback one, else the first.
fn hub_file_addr(listen: &[SocketAddr]) -> Result<SocketAddr> {
    listen
        .iter()
        .find(|a| a.ip().is_loopback())
        .or_else(|| listen.first())
        .copied()
        .context("--listen: no address")
}

/// A router whose one token may post as anyone the hub accepts.
pub fn router(hub: Hub, token: String) -> Router {
    scoped_router(hub, Tokens::new(token))
}

pub fn scoped_router(hub: Hub, tokens: Tokens) -> Router {
    router_shared(Arc::new(Mutex::new(hub)), tokens)
}

fn router_shared(hub: Shared, tokens: Tokens) -> Router {
    {
        let mut held = hub.lock().unwrap();
        held.pane_tokens = tokens.panes.clone();
        held.remote.start();
    }
    let ping = panes::Ping(hub.lock().unwrap().local.ping);
    if let Some(dir) = tokens.peers_dir.clone() {
        peers::start(&hub, dir);
    }
    let tokens = Arc::new(tokens);
    let links = Arc::new(link::Links::default());
    let api = Router::new()
        .route("/events", post(post_event).get(get_events))
        .route("/events/batch", post(post_batch))
        .route("/events/stream", get(stream))
        .route("/state", get(get_state))
        .route("/decisions", get(get_decisions))
        .route("/said", get(said::get_said))
        .route("/said/forget", post(said::post_forget))
        .route("/stats", get(get_stats))
        .route("/flow", get(get_flow))
        .route("/assess", get(get_assess))
        .route("/disk", get(get_disk))
        .route("/did", get(get_did))
        .route("/did/field", get(get_field))
        .route("/did/names", get(get_names))
        .route("/did/sent-back", get(get_sent_back))
        .route("/kept", get(get_kept))
        .route("/tokens", get(get_tokens))
        .route("/board", get(get_board))
        .route("/board/differs", differs::route())
        .route("/board/answer", post(post_answer))
        .route("/board/undo", post(post_undo))
        .route("/board/task", post(post_task))
        .route("/board/dismiss", post(post_dismiss))
        .route("/board/say", get(say::get_say).post(say::post_say))
        .route("/board/retake", post(chats::post_retake))
        .route("/board/goals", post(goals::press::post_goal))
        .route("/board/goals/goal", get(goals::get_goal))
        .route(
            "/board/goals/rules",
            get(goals::rules::get_rules).post(goals::rules::post_rules),
        )
        .route("/board/goals/rules/models", post(goals::rules::post_models))
        .route(
            "/board/goals/rules/save",
            post(goals::rules::save::post_save),
        )
        .route("/board/goals/history", get(goals::get_history))
        .route("/board/goals/none", get(goals::get_no_goal))
        .route("/board/goals/reached", get(goals::get_reached))
        .route(
            "/board/goals/proposals",
            get(goals::proposals::get_proposals),
        )
        .route("/board/goals/notes", get(goals::decisions::get_notes))
        .route(
            "/board/goals/decisions",
            get(goals::decisions::get_decisions),
        )
        .route("/board/panes", get(panes::get_panes))
        .route(
            "/asks/{ask}/images",
            post(post_image).layer(DefaultBodyLimit::max(MAX_IMAGE_BYTES)),
        )
        .route("/asks/{ask}/images/{name}", get(get_image))
        .route(
            "/files",
            get(files::get_fetcher)
                .post(files::post_file)
                .layer(DefaultBodyLimit::max(crate::files::MAX_FILE_BYTES)),
        )
        .route("/files/{file}", get(files::get_file))
        .route("/schema", get(|| async { Json(event::api_schema()) }))
        .route("/peer/tell", post(peers::post_tell))
        .route("/peers", get(peers::get_links))
        .merge(phones::operator_routes())
        .route("/ui/code", post(link::make).layer(Extension(links.clone())))
        .layer(middleware::from_fn_with_state(
            hub.clone(),
            commit::committed,
        ))
        .layer(middleware::from_fn_with_state(tokens.clone(), auth));
    // The board page holds no data: it asks for the token and reads `/board` with it. A
    // pane's WebSocket carries no `Authorization` header, so it checks its token itself.
    Router::new()
        .route("/", get(board_page))
        .route("/board/font/{file}", get(fonts::board_font))
        .route("/board/app/{build}/{name}", get(app::app_file))
        .route("/board/term.js", get(before_the_files))
        .route("/board/late.js", get(before_the_files))
        .route(
            "/board/pane",
            get(panes::open_pane).layer(Extension(tokens.clone())),
        )
        // A host's two pane sockets: a pane token and nothing else opens them.
        .route("/host/panes", get(panes::control).layer(Extension(ping)))
        .route("/host/pane", get(panes::host_view))
        // Another hub dials in (#2570): its token opens this and nothing else.
        .route(
            "/peer/link",
            get(peers::accept).layer(Extension(tokens.clone())),
        )
        .route("/ui/fleet", get(link::fleet))
        .route(
            "/ui/sign-in",
            post(link::sign_in).layer(Extension((links, tokens))),
        )
        .merge(api)
        .with_state(hub)
}

/// A file of the board as it is sent, gzipped once. Each encoding has its own strong `ETag`
/// from the file's bytes, so a binary with another one never answers 304 for the old one.
struct Page {
    plain: &'static str,
    zipped: Bytes,
    tag: String,
    zipped_tag: String,
}

impl Page {
    fn new(plain: &'static str) -> Page {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        let zipped = encoder
            .write_all(plain.as_bytes())
            .and_then(|()| encoder.finish())
            .expect("gzip into memory cannot fail");
        let hash = fnv1a(FNV_START, plain.as_bytes());
        Page {
            plain,
            zipped: zipped.into(),
            tag: format!("\"{hash:016x}\""),
            zipped_tag: format!("\"{hash:016x}-gz\""),
        }
    }

    /// The browser keeps the file and asks each time whether it is still this one (#1534).
    fn send(&self, headers: &HeaderMap, content_type: &'static str) -> Response {
        let gzip = accepts_gzip(headers);
        let etag = if gzip { &self.zipped_tag } else { &self.tag };
        let mut response = if if_none_match(headers, etag) {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            let mut response = if gzip {
                self.zipped.clone().into_response()
            } else {
                self.plain.into_response()
            };
            let h = response.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            if gzip {
                h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            }
            response
        };
        let h = response.headers_mut();
        h.insert(
            header::ETAG,
            HeaderValue::from_str(etag).expect("the hub builds ASCII etags"),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        h.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
        response
    }
}

/// The built page with its files' path written in.
static BUILT: LazyLock<String> = LazyLock::new(|| BOARD.replace("__BOARD_APP__", &app::BUILD));
/// Which page this binary serves (#1963): the hash of the page with that path, so an update that
/// leaves page and files as they are names the same one. It is written into the page and sent with
/// `/board`.
static PAGE_NAME: LazyLock<String> =
    LazyLock::new(|| format!("{:016x}", fnv1a(FNV_START, BUILT.as_bytes())));
static PAGE: LazyLock<Page> =
    LazyLock::new(|| Page::new(BUILT.replacen("__BOARD_PAGE__", &PAGE_NAME, 1).leak()));

/// The board. A query is ignored, so `/?next` and `/?old`, its addresses while it moved to this
/// design, still open it (#1253).
async fn board_page(headers: HeaderMap) -> Response {
    let mut response = PAGE.send(&headers, "text/html; charset=utf-8");
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(BOARD_CSP),
    );
    response
}

/// A page open since before the files (#2090) still asks for its terminal and late code, and takes
/// a 404 as another build: it loads again or says to. With no route it would get the token's 401,
/// which it only retries.
async fn before_the_files() -> StatusCode {
    StatusCode::NOT_FOUND
}

/// The board page loads nothing from elsewhere, runs only its own files and the one inline script
/// named by its hash (the build writes the file), and is never framed by another page. A file of its own, with
/// no newline at its end (a header value with one is refused): the web tests read it too.
const BOARD_CSP: &str = include_str!(concat!(env!("AGENT_FLEET_PAGE_DIR"), "/board-csp.txt"));

/// One state of the board, built for whoever asks for it.
struct Built {
    /// State, mode, time bucket and pictures: what a build is of.
    key: String,
    /// The body's own: an event that changes nothing on the board leaves it.
    etag: String,
    /// Uncompressed, without its `now`.
    body: Bytes,
    at: Instant,
}

/// The board to answer with.
struct Board {
    etag: String,
    body: Bytes,
    /// When it was built.
    at: Instant,
    /// `None`: it is the board of now. Otherwise it was built before the last change, and the
    /// next build is due then.
    due: Option<Instant>,
}

/// The board as it is at `now`. With `every`, a body built less than that ago stands for now, so
/// kept requests build no more often.
fn current_board(
    hub: &Shared,
    ended: Ended,
    every: Option<Duration>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Board, Reject> {
    // Time alone changes a board (a finding, a card that is long over): each minute builds anew.
    let minute = now.timestamp() as u64 / 60;
    let (scan_dirs, rest_files) = {
        let hub = hub.lock().unwrap();
        let due = hub.rest_read.0 != minute;
        let files = due.then(|| hub.local.data.clone()).flatten();
        (hub.open_inbox_image_dirs(), files)
    };
    // The host's files are read as the images are: with nobody waiting for the hub meanwhile.
    let rest = rest_files.map(|d| crate::idle_watch::kept_for_board(&d, now));
    let scanned: BTreeMap<String, Vec<String>> = scan_dirs
        .into_iter()
        .filter_map(|(id, dir)| {
            let names = list_images(&dir);
            (!names.is_empty()).then_some((id, names))
        })
        .collect();
    let mut hub = hub.lock().unwrap();
    // Two requests may have read them in one minute, or one may come late: the newer stays.
    if let Some(rest) = rest.filter(|_| hub.rest_read.0 < minute) {
        hub.rest_read = (minute, rest);
    }
    let open: BTreeSet<String> = hub
        .state
        .inbox()
        .into_iter()
        .filter(|i| i.answer.is_none())
        .map(|i| i.id)
        .collect();
    let images: BTreeMap<String, Vec<String>> = scanned
        .into_iter()
        .filter(|(id, _)| open.contains(id))
        .collect();
    let key = board_key(
        hub.events,
        ended,
        &hub.board_start,
        minute,
        // Both only rise, so the sum changes with either.
        hub.images_version + hub.peers.turns,
        &images,
    );
    if let Some(built) = &hub.board_cache[ended as usize] {
        let is_current = built.key == key;
        let due = every
            .map(|every| built.at + every)
            .filter(|at| *at > Instant::now());
        if is_current || due.is_some() {
            return Ok(Board {
                etag: built.etag.clone(),
                body: built.body.clone(),
                at: built.at,
                due: due.filter(|_| !is_current),
            });
        }
    }
    let mut body = board_json(&hub, ended, now)?;
    let mut spliced = serde_json::to_vec(&images).map_err(|e| Reject::Internal(e.to_string()))?;
    spliced.extend_from_slice(b"}");
    body.pop(); // the closing brace makes room for `"images":…`
    body.extend_from_slice(b",\"images\":");
    body.extend_from_slice(&spliced);
    let etag = content_etag(&body);
    let body = Bytes::from(body);
    let at = Instant::now();
    hub.board_cache[ended as usize] = Some(Built {
        key,
        etag: etag.clone(),
        body: body.clone(),
        at,
    });
    Ok(Board {
        etag,
        body,
        at,
        due: None,
    })
}

/// What the board shows: the state its views render, `doctor`'s findings, and which worktree
/// each agent is in. `?wait=<seconds>` with the board's `ETag` is answered when there is another
/// board, or with `304` when the time is over. `?since=<ETag>` is answered with what changed since
/// that board, where the hub can tell and it is less.
async fn get_board(
    AxState(hub): AxState<Shared>,
    Query(q): Query<BoardQuery>,
    headers: HeaderMap,
) -> Response {
    let ended = if q.all.as_deref() == Some("1") || q.all.as_deref() == Some("true") {
        Ended::All
    } else if q.ended.as_deref() == Some("1d") {
        Ended::Day
    } else {
        Ended::Week
    };
    let asked = q.wait.map(|s| Duration::from_secs(s).min(wait::HOLD));
    let mut kept = asked.and_then(|_| hub.lock().unwrap().waiters.keep());
    // Told to the page unless a wait is refused: only a hub that says so is asked to wait.
    let holds = asked.is_none() || kept.is_some();
    let until = tokio::time::Instant::now() + asked.unwrap_or_default();
    let (etag, body) = loop {
        let every = kept.is_some().then_some(wait::BUILD_EVERY);
        let board = match current_board(&hub, ended, every, chrono::Utc::now()) {
            Ok(board) => board,
            Err(r) => return reject(r),
        };
        if !if_none_match(&headers, &board.etag) {
            break match &q.since {
                Some(since) => {
                    let deltas = hub.lock().unwrap().board_deltas[ended as usize].clone();
                    let newest = delta::Newest {
                        at: board.at,
                        etag: board.etag,
                        body: board.body,
                    };
                    let is_whole = q.whole.as_deref() == Some("1");
                    // Off the hub's lock: nobody but those who ask so waits for it.
                    deltas.lock().unwrap().answer(newest, since, is_whole)
                }
                None => (board.etag, board.body),
            };
        }
        let Some((_, changes)) = kept.as_mut() else {
            return not_modified(&board.etag, holds);
        };
        if tokio::time::Instant::now() >= until {
            return not_modified(&board.etag, holds);
        }
        match board.due {
            // What changed since that build is seen when the next one is due.
            Some(due) => tokio::select! {
                _ = changes.wait_for(Option::is_none) => {}
                () = tokio::time::sleep_until(until.min(due.into())) => {}
            },
            None => tokio::select! {
                _ = changes.changed() => {}
                () = tokio::time::sleep_until(until) => {}
            },
        }
        if changes.borrow().is_none() {
            return not_modified(&board.etag, holds);
        }
    };
    // The clock is this answer's, not the cached body's: the page counts a held answer's
    // seconds down from it (#1269).
    let now = chrono::Utc::now();
    let mut stamped = Vec::with_capacity(body.len() + 48);
    if let Err(r) = put(&mut stamped, b"{\"now\":", &now) {
        return reject(r);
    }
    stamped.push(b',');
    stamped.extend_from_slice(&body[1..]);
    let body = Bytes::from(stamped);

    let gzip = accepts_gzip(&headers);
    let body = if gzip {
        match gzip_body(&body, flate2::Compression::default()) {
            Ok(body) => Bytes::from(body),
            Err(r) => return reject(r),
        }
    } else {
        body
    };
    let mut response = (StatusCode::OK, body).into_response();
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    name_page(h);
    h.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).expect("the hub builds ASCII etags"),
    );
    if holds {
        h.insert(BOARD_WAIT, HeaderValue::from(wait::HOLD.as_secs()));
    }
    if gzip {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    response
}

/// On a `/board` answer: the seconds this hub keeps a `wait`.
const BOARD_WAIT: header::HeaderName = header::HeaderName::from_static("board-wait");
const BOARD_PAGE: header::HeaderName = header::HeaderName::from_static("board-page");

/// Tells an open board which page the hub serves now (`PAGE_NAME`).
fn name_page(h: &mut HeaderMap) {
    let name = HeaderValue::from_str(&PAGE_NAME).expect("a hex name");
    h.insert(BOARD_PAGE, name);
}

fn content_etag(body: &[u8]) -> String {
    format!("W/\"{:016x}\"", fnv1a(FNV_START, body))
}

#[derive(Deserialize)]
struct BoardQuery {
    all: Option<String>,
    /// `1d`: of the finished tasks only those of `Ended::Day`.
    ended: Option<String>,
    wait: Option<u64>,
    /// The `ETag` of the board the asker holds; empty: none yet, and it will ask for changes.
    since: Option<String>,
    /// `1`, with `since`: the changes and the whole board, both of one build, to compare.
    whole: Option<String>,
}

pub(crate) const FNV_START: u64 = 0xcbf29ce484222325;

pub(crate) fn fnv1a(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

/// Names what a build is of, so an unchanged hub builds nothing.
fn board_key(
    events: u64,
    ended: Ended,
    start: &str,
    minute: u64,
    images_version: u64,
    images: &BTreeMap<String, Vec<String>>,
) -> String {
    let mut hash = FNV_START;
    let mut mix = |bytes: &[u8]| hash = fnv1a(hash, bytes);
    for (ask, names) in images {
        mix(ask.as_bytes());
        mix(&[0]);
        for name in names {
            mix(name.as_bytes());
            mix(&[0]);
        }
    }
    let build = option_env!("AGENT_FLEET_COMMIT").unwrap_or("dev");
    let build = build.get(..12).unwrap_or(build);
    format!(
        "{events:x}-{}-{build}-{start}-{minute:x}-{images_version:x}-{hash:x}",
        match ended {
            Ended::All => "all",
            Ended::Week => "window",
            Ended::Day => "day",
        }
    )
}

fn weak_etag(tag: &str) -> &str {
    tag.strip_prefix("W/").unwrap_or(tag)
}

fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',').any(|candidate| {
                let candidate = candidate.trim();
                candidate == "*" || weak_etag(candidate) == weak_etag(etag)
            })
        })
}

fn not_modified(etag: &str, holds: bool) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    let h = response.headers_mut();
    h.insert(
        header::ETAG,
        HeaderValue::from_str(etag).expect("the hub builds ASCII etags"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    name_page(h);
    if holds {
        h.insert(BOARD_WAIT, HeaderValue::from(wait::HOLD.as_secs()));
    }
    response
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',').any(|encoding| {
                let mut parts = encoding.trim().split(';');
                if !parts
                    .next()
                    .is_some_and(|e| e.trim().eq_ignore_ascii_case("gzip"))
                {
                    return false;
                }
                !parts.any(|p| {
                    p.trim()
                        .strip_prefix("q=")
                        .and_then(|q| q.parse::<f32>().ok())
                        .is_some_and(|q| q <= 0.0)
                })
            })
        })
}

fn gzip_body(body: &[u8], level: flate2::Compression) -> Result<Vec<u8>, Reject> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), level);
    encoder
        .write_all(body)
        .and_then(|()| encoder.finish())
        .map_err(|e| Reject::Internal(e.to_string()))
}

/// `/board` without its pictures and its `now`. `findings`, `worktree_of`, `under` and the Inbox are
/// computed from the full state; `state` itself is only what the browser's views read.
fn board_json(
    hub: &Hub,
    ended: Ended,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<u8>, Reject> {
    let s = &hub.state;
    let worktree_of: BTreeMap<&String, &String> = s
        .agents
        .iter()
        .filter_map(|(id, a)| Some((id, crate::state::worktree_of(s, a)?.0)))
        .collect();
    let mut inbox = s.inbox();
    inbox.retain(|i| !i.is_long_over(now));
    // A card says its task's title: that task is always sent.
    let carded: Vec<String> = inbox.iter().filter_map(|i| i.ask.task.clone()).collect();
    let inbox = hub.inbox_shown(inbox);
    let mut body = Vec::with_capacity(64 * 1024);
    let limits = crate::doctor::HeavyLimits {
        quiet_tells: hub.quiet_tells,
        ..Default::default()
    };
    let mut findings = crate::doctor::findings_with(s, now, limits);
    findings.extend(
        hub.runs
            .as_ref()
            .and_then(|h| crate::doctor::hub_finding(h, now)),
    );
    findings.extend(crate::doctor::untaken_findings(s, &hub.untaken(now)));
    // So do an open question and a finding.
    let named: BTreeSet<&str> = (carded.iter().map(String::as_str))
        .chain(s.asks.values().filter_map(|a| a.open()?.task.as_deref()))
        .chain(findings.iter().map(|f| f.subject.as_str()))
        .collect();
    let mut projected = s.board_window(now, ended, &named);
    // The newest event's id is another with every event, and the page never reads it.
    projected.last = None;
    put(&mut body, b"{\"findings\":", &findings)?;
    put(&mut body, b",\"worktree_of\":", &worktree_of)?;
    put(&mut body, b",\"under\":", &s.folded_under())?;
    // Whom each waiting task waits for (#3241); a page from before reads none of it.
    let waits: BTreeMap<&String, crate::state::TaskWait> = (projected.tasks.iter())
        .filter_map(|(id, t)| Some((id, s.task_wait(id, t)?)))
        .collect();
    put(&mut body, b",\"waits\":", &waits)?;
    put(&mut body, b",\"running_on\":", &crate::ui::running_on(s))?;
    put(&mut body, b",\"heavy\":", &crate::broadcast::queues(s))?;
    let rest = crate::idle_work::page::page(
        s,
        hub.rest_read.1.as_ref(),
        &mut hub.rest_next.lock().unwrap(),
        now,
    );
    put(&mut body, b",\"rest\":", &rest)?;
    put(&mut body, b",\"inbox\":", &inbox)?;
    put(&mut body, b",\"given\":", &hub.given(now))?;
    put(&mut body, b",\"goals\":", &hub.goals_board(now))?;
    if hub.pane_message_field {
        put(&mut body, b",\"pane_message_field\":", &true)?;
    }
    let mut window = json!({
        "total": s.tasks.len(),
        "shipped": projected.tasks.len(),
        "all": ended == Ended::All,
    });
    // Says the older finished tasks of the 7 days are not here; a hub from before says nothing.
    if ended == Ended::Day {
        window["ended_days"] = 1.into();
    }
    put(&mut body, b",\"task_window\":", &window)?;
    let peers = hub.peer_links();
    if !peers.is_empty() {
        put(&mut body, b",\"peers\":", &peers)?;
    }
    let today = now.date_naive();
    if let Some(tokens) = crate::tokens::report::on_board(s, today, &projected.tasks, &hub.prices) {
        put(&mut body, b",\"tokens\":", &tokens)?;
    }
    let mut state =
        serde_json::to_value(&projected).map_err(|e| Reject::Internal(e.to_string()))?;
    board_fields::leave_out(&mut state);
    put(&mut body, b",\"state\":", &state)?;
    body.extend_from_slice(b"}");
    Ok(body)
}

/// `"key":<json of v>` onto `body`.
fn put<T: serde::Serialize + ?Sized>(body: &mut Vec<u8>, key: &[u8], v: &T) -> Result<(), Reject> {
    body.extend_from_slice(key);
    serde_json::to_writer(body, v).map_err(|e| Reject::Internal(e.to_string()))
}

fn reject_parts(r: Reject) -> (StatusCode, String) {
    match r {
        Reject::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
        Reject::Forbidden(m) => (StatusCode::FORBIDDEN, m),
        Reject::Conflict(m) => (StatusCode::CONFLICT, m),
        Reject::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}

fn reject(r: Reject) -> Response {
    let (status, m) = reject_parts(r);
    error(status, &m)
}

/// `agent-fleet ask --image`: the asker's client attaches a picture to its open ask (#761).
async fn post_image(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    AxPath(ask): AxPath<String>,
    body: axum::body::Bytes,
) -> Response {
    // Decided under the lock, written outside it: the disk does not hold up every other write.
    let slot = hub.lock().unwrap().image_slot(&ask, &body, &scope);
    match slot.and_then(|dir| store_image(&dir, &ask, &body)) {
        Ok(name) => {
            let mut hub = hub.lock().unwrap();
            hub.images_version += 1;
            hub.waiters.changed();
            drop(hub);
            Json(json!({ "name": name })).into_response()
        }
        Err(r) => reject(r),
    }
}

/// One picture of an ask, for the board, which fetches it with the token.
async fn get_image(
    AxState(hub): AxState<Shared>,
    AxPath((ask, name)): AxPath<(String, String)>,
) -> Response {
    let dir = hub.lock().unwrap().ask_dir(&ask);
    let read = dir
        .ok_or_else(|| Reject::BadRequest(format!("no picture {name} on {ask}")))
        .and_then(|dir| read_image(&dir, &ask, &name));
    match read {
        Ok((bytes, ty)) => (
            [
                (header::CONTENT_TYPE, ty),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; sandbox",
                ),
                (header::CACHE_CONTROL, "private, max-age=86400"),
            ],
            bytes,
        )
            .into_response(),
        Err(Reject::BadRequest(m)) => error(StatusCode::NOT_FOUND, &m),
        Err(r) => reject(r),
    }
}

#[derive(Deserialize)]
struct AnswerBody {
    ask: String,
    answer: String,
    #[serde(default)]
    approve: bool,
    /// The tick "the asker should have answered this" (#1741), as the card showed it; absent
    /// from a page or a command that shows none.
    #[serde(default)]
    avoidable: Option<bool>,
    /// The answer the card held, on a re-answer; a re-answer naming anything else is refused.
    #[serde(default)]
    replaces: Option<String>,
    /// Save it now and send it after the Undo time (#1269).
    #[serde(default)]
    hold: bool,
    /// The page's id of this press, with `hold`.
    #[serde(default)]
    press: Option<String>,
}

#[derive(Deserialize)]
struct UndoBody {
    ask: String,
    held: String,
}

#[derive(Deserialize)]
struct DismissBody {
    id: String,
}

#[derive(Deserialize)]
struct TaskBody {
    text: String,
    /// The page's id of this press.
    press: String,
    /// "Start without questions": a goal made from this text begins with none (#3035).
    #[serde(default)]
    without_questions: bool,
}

/// Refuses a scoped token on the board's human channel: it is a host's or an agent's, never the
/// operator's.
fn operator_only(scope: &Scope) -> Result<(), Reject> {
    match scope {
        Scope::Shared(_) => Ok(()),
        _ => Err(Reject::Forbidden(
            "only the shared token answers the board".into(),
        )),
    }
}

/// `r` in the hub's error shape with the hub's clock, and `extra`'s fields on a conflict.
fn board_reject(r: Reject, now: chrono::DateTime<chrono::Utc>, extra: Value) -> Response {
    let conflict = matches!(r, Reject::Conflict(_));
    let (status, m) = reject_parts(r);
    let mut body = json!({ "error": m, "now": now });
    if let (true, Value::Object(extra), Some(body)) = (conflict, extra, body.as_object_mut()) {
        body.extend(extra);
    }
    (status, Json(body)).into_response()
}

/// The one way a human writes: the holder of the shared token answers an Inbox question from
/// the board. With `hold` the answer is saved at once and sent after the Undo time.
async fn post_answer(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<AnswerBody>,
) -> Response {
    let mut hub = hub.lock().unwrap();
    let now = chrono::Utc::now();
    let replaces = b.replaces.as_deref();
    let said = Said {
        approve: b.approve,
        avoidable: b.avoidable,
    };
    let done = operator_only(&scope).and_then(|()| {
        if b.hold {
            let press = b.press.as_deref().unwrap_or("");
            let h = hub.hold(&b.ask, &b.answer, said, replaces, press, now)?;
            Ok(json!({
                "held": h.hold.as_ref().map(|x| &x.held),
                "until": h.hold.as_ref().map(|x| x.until),
                "duplicate": h.duplicate,
                "now": now,
            }))
        } else {
            let a = hub.answer(&b.ask, &b.answer, said, replaces)?;
            Ok(json!({ "id": a.id, "duplicate": a.duplicate, "now": now }))
        }
    });
    match done {
        Ok(v) => Json(v).into_response(),
        Err(r) => {
            // Another device's press waits: this one hears what it says.
            let extra = match hub.state.asks.get(&b.ask).and_then(|a| a.pending()) {
                Some(p) => json!({ "pending": crate::state::PendingAnswer::from(p) }),
                None => json!({}),
            };
            board_reject(r, now, extra)
        }
    }
}

/// Takes back a held answer within its time (#1269); later, a 409 names the answer that stands.
async fn post_undo(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<UndoBody>,
) -> Response {
    let mut hub = hub.lock().unwrap();
    let now = chrono::Utc::now();
    match operator_only(&scope).and_then(|()| hub.undo(&b.ask, &b.held, now)) {
        Ok(()) => Json(json!({ "undone": true, "now": now })).into_response(),
        Err(r) => {
            let (answer, at) = match hub.state.asks.get(&b.ask) {
                Some(AskState::Answered(a)) => (Some(&a.answer), Some(a.at)),
                Some(AskState::Pending(p)) => (Some(&p.answer), Some(p.at)),
                _ => (None, None),
            };
            let extra = json!({ "answer": answer, "at": at });
            board_reject(r, now, extra)
        }
    }
}

/// The operator gives the fleet work from the board (#1496).
async fn post_task(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<TaskBody>,
) -> Response {
    let reference = format!("{PRESS_REF}{}", b.press);
    // No search for a press that is refused or that the fold still holds.
    let search = operator_only(&scope)
        .and_then(|()| check_press(&b.press))
        .is_ok()
        && hub.lock().unwrap().press_held(&reference).is_none();
    let seen = match search {
        true => search_outside(&hub, reference, Some(PRESS_TYPE)).await,
        false => None,
    };
    let mut hub = hub.lock().unwrap();
    let now = chrono::Utc::now();
    let given = operator_only(&scope).and_then(|()| {
        if b.without_questions && hub.state.stages_off {
            return Err(Reject::Conflict("goals have no questions here yet".into()));
        }
        let a = hub.give_after(&b.text, &b.press, now, seen.as_ref())?;
        // Under the same lock: no goal is made from the text in between.
        if b.without_questions && !a.id.is_empty() && !hub.state.no_questions.contains(&a.id) {
            hub.no_questions(&a.id, now)?;
        }
        Ok(a)
    });
    match given {
        Ok(a) => Json(json!({ "id": a.id, "duplicate": a.duplicate, "now": now })).into_response(),
        Err(r) => board_reject(r, now, json!({})),
    }
}

async fn post_dismiss(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<DismissBody>,
) -> Response {
    let mut hub = hub.lock().unwrap();
    let now = chrono::Utc::now();
    match operator_only(&scope).and_then(|()| hub.dismiss(&b.id, now)) {
        Ok(()) => Json(json!({ "now": now })).into_response(),
        Err(r) => board_reject(r, now, json!({})),
    }
}

async fn auth(AxState(tokens): AxState<Arc<Tokens>>, mut req: Request, next: Next) -> Response {
    let scope = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .and_then(|t| tokens.scope_of(t));
    let Some(scope) = scope else {
        let no = error(StatusCode::UNAUTHORIZED, "missing or wrong bearer token");
        return unread::refuse(req, no).await;
    };
    req.extensions_mut().insert(scope);
    next.run(req).await
}

/// Constant-time comparison, so response timing does not leak how much of a guess was right.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

/// 410 for a cursor this log does not have (the follower should start over), 500 otherwise.
fn read_error(e: anyhow::Error) -> Response {
    let status = if e.is::<UnknownCursor>() {
        StatusCode::GONE
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    error(status, &e.to_string())
}

/// A `review.verdict`'s `at_head` is the hub's own observation of the PR: whatever the writer
/// claimed is dropped, so a stale or forged claim cannot outrank a kept verdict (#627). Err: the
/// head could not be read, so the verdict cannot be ranked.
async fn stamp_at_head(gh: &str, raw: &mut Value) -> Result<(), String> {
    if raw["type"].as_str() != Some("review.verdict") {
        return Ok(());
    }
    let Some(data) = raw.get_mut("data").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    data.remove("at_head");
    let (Some(repo), Some(pr), Some(sha)) = (
        data.get("repo").and_then(Value::as_str),
        data.get("pr").and_then(Value::as_u64),
        data.get("sha").and_then(Value::as_str),
    ) else {
        return Ok(());
    };
    let at_head = crate::merge::is_live_head(gh, repo, pr, sha)
        .await
        .map_err(|why| format!("hub could not read the PR head: {why}"))?;
    data.insert("at_head".into(), at_head.into());
    Ok(())
}

/// Stamp, then sequence. The stamp runs before the lock: `gh` is a network call.
async fn take(hub: &Shared, gh: &str, mut raw: Value, scope: &Scope) -> Result<Accepted, Reject> {
    said::prepare(&mut raw);
    let stamped = stamp_at_head(gh, &mut raw).await;
    let search = hub.lock().unwrap().to_search(&raw);
    let seen = match search {
        Some(to) => search_outside(hub, to, None).await,
        None => None,
    };
    let mut h = hub.lock().unwrap();
    if let Err(why) = stamped {
        // A replay of an event already in the log is still acknowledged.
        let known = match raw["id"].as_str() {
            Some(id) => h
                .store
                .contains(id)
                .map_err(|e| Reject::Internal(e.to_string()))?,
            None => false,
        };
        if !known {
            return Err(Reject::Conflict(why));
        }
    }
    h.submit_seen(&raw, scope, seen.as_ref())
}

/// The event body, with extraction failures answered in the hub's own error shape. Without
/// this wrapper axum answers a body-limit 413 as plain text, which a client cannot tell from a
/// proxy that never showed the event to the hub.
struct EventJson(Value);

impl<S> FromRequest<S> for EventJson
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        Json::<Value>::from_request(req, state)
            .await
            .map(|Json(raw)| Self(raw))
            .map_err(|rejection| error(rejection.status(), &rejection.body_text()))
    }
}

async fn post_event(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    EventJson(raw): EventJson,
) -> Response {
    let started = Instant::now();
    let gh = crate::forge::program();
    let result = take(&hub, &gh, raw, &scope).await;
    let (status, outcome, body) = verdict(result);
    hub.lock().unwrap().record(outcome, started);
    (status, Json(body)).into_response()
}

/// What the hub says of one event it was sent: the status, its name in the counters, the body.
fn verdict(result: Result<Accepted, Reject>) -> (StatusCode, &'static str, Value) {
    let (status, outcome, why) = match result {
        Ok(a) => {
            let outcome = if a.duplicate { "duplicate" } else { "accepted" };
            let body = json!({ "id": a.id, "duplicate": a.duplicate });
            return (StatusCode::OK, outcome, body);
        }
        Err(Reject::BadRequest(m)) => (StatusCode::BAD_REQUEST, "400", m),
        Err(Reject::Forbidden(m)) => (StatusCode::FORBIDDEN, "403", m),
        Err(Reject::Conflict(m)) => (StatusCode::CONFLICT, "409", m),
        Err(Reject::Internal(m)) => (StatusCode::INTERNAL_SERVER_ERROR, "500", m),
    };
    (status, outcome, json!({ "error": why }))
}

/// The most lines of one `POST /events/batch` the hub takes.
const BATCH_LINES: usize = 100;

/// After this long a batch begins no further line: its sender waits `client::post_timeout`.
const BATCH_BEGINS: Duration = Duration::from_secs(3);

/// `POST /events/batch` (#2676): many events in one request, so that a replayed spool waits for
/// one commit and not for one per line.
async fn post_batch(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    EventJson(mut body): EventJson,
) -> Response {
    let Some(Value::Array(lines)) = body.get_mut("events").map(Value::take) else {
        return error(StatusCode::BAD_REQUEST, "no `events` list");
    };
    let gh = crate::forge::program();
    let results = take_batch(&hub, &gh, lines, &scope, BATCH_BEGINS).await;
    Json(json!({ "results": results })).into_response()
}

/// Takes `lines` in order, each as `take` takes a single post, and answers them from the first:
/// `status`, and what `POST /events` would have said, with the id that was sent on a refusal
/// too. The answer is shorter than the request where the hub stopped: before a line that would
/// answer 500, after `BATCH_LINES`, or once `begins` has passed. The first line is always begun.
async fn take_batch(
    hub: &Shared,
    gh: &str,
    lines: Vec<Value>,
    scope: &Scope,
    begins: Duration,
) -> Vec<Value> {
    let began = Instant::now();
    let mut results = Vec::new();
    for raw in lines.into_iter().take(BATCH_LINES) {
        if !results.is_empty() && began.elapsed() >= begins {
            break;
        }
        let started = Instant::now();
        let id = raw["id"].clone();
        let (status, outcome, mut body) = verdict(take(hub, gh, raw, scope).await);
        hub.lock().unwrap().record(outcome, started);
        if status.is_server_error() {
            break;
        }
        body["status"] = status.as_u16().into();
        if !status.is_success() {
            body["id"] = id;
        }
        results.push(body);
    }
    results
}

#[derive(Deserialize)]
struct Cursor {
    after: Option<String>,
    limit: Option<usize>,
    /// Comma-separated event types: only these (#1722). A hub from before ignores it and
    /// answers every type, so a reader still picks its own.
    types: Option<String>,
}

async fn get_events(AxState(hub): AxState<Shared>, Query(q): Query<Cursor>) -> Response {
    let limit = q.limit.unwrap_or(1000);
    let events = {
        let h = hub.lock().unwrap();
        match &q.types {
            None => h.store.after(q.after.as_deref(), limit),
            Some(types) => h.store.position(q.after.as_deref()).and_then(|seq| {
                let types: Vec<&str> = types.split(',').collect();
                let got = h.store.of_types(&types, seq, "", limit)?;
                Ok(got.into_iter().map(|(_, e)| e).collect())
            }),
        }
    };
    match events {
        Ok(v) => Json(v).into_response(),
        Err(e) => read_error(e),
    }
}

/// Gzipped for a client that asks (#1664), at the fastest level: it is another body each time.
async fn get_state(AxState(hub): AxState<Shared>, headers: HeaderMap) -> Response {
    let state = {
        let hub = hub.lock().unwrap();
        let mut state = hub.state.clone();
        state.hub = hub.runs.clone();
        state.untaken = hub.untaken(chrono::Utc::now());
        state
    };
    // For a caller that must run the same build as the hub (#2227).
    let build = [("x-agent-fleet-build", crate::cmdline::build())];
    (build, zipped_json(&headers, &state)).into_response()
}

fn zipped_json<T: Serialize>(headers: &HeaderMap, value: &T) -> Response {
    if !accepts_gzip(headers) {
        return Json(value).into_response();
    }
    let body = serde_json::to_vec(value).map_err(|e| Reject::Internal(e.to_string()));
    match body.and_then(|b| gzip_body(&b, flate2::Compression::fast())) {
        Ok(body) => {
            let kind = [
                (header::CONTENT_TYPE, "application/json"),
                (header::CONTENT_ENCODING, "gzip"),
            ];
            (kind, body).into_response()
        }
        Err(r) => reject(r),
    }
}

#[derive(Deserialize)]
struct Sought {
    #[serde(default)]
    q: String,
    task: Option<String>,
    asker: Option<String>,
    #[serde(default)]
    all: bool,
}

/// `GET /decisions` (#2509): the decisions that hold and match, off the decision book; a conflict
/// while the book is being read.
async fn get_decisions(AxState(hub): AxState<Shared>, Query(q): Query<Sought>) -> Response {
    let hub = hub.lock().unwrap();
    let book = match hub.book.read_or_retry() {
        Ok(book) => book,
        Err(why) => return reject(Reject::Conflict(why)),
    };
    let sought = crate::state::decisions::search::Sought {
        words: &q.q,
        task: q.task.as_deref(),
        asker: q.asker.as_deref(),
        all: q.all,
    };
    Json(book.search(&hub.state, &sought)).into_response()
}

#[derive(Deserialize)]
struct Window {
    /// Seconds back from now; a day by default.
    since: Option<i64>,
}

async fn get_stats(AxState(hub): AxState<Shared>, Query(q): Query<Window>) -> Response {
    let window = chrono::Duration::seconds(q.since.unwrap_or(86_400));
    let secs = window.num_seconds();
    let gate = hub.lock().unwrap().stats_gate.clone();
    // One fold at a time: callers that arrive while it runs queue here and all take the
    // fresh `log` the first one produced, instead of each loading the whole log (#774).
    let last = gate.lock_owned().await;
    if let Some((at, w, log)) = &*last
        && at.elapsed() < STATS_FRESH
        && *w == secs
    {
        return stats_response(&hub, (**log).clone());
    }
    // A long window deserializes much of the log — seconds on a fleet's log. It runs on
    // a blocking thread with the gate's guard riding in the closure, so a caller going away
    // never lets a second fold stack on; for a file-backed hub it reads a read-only twin of
    // the log, so it holds neither a worker nor the hub lock.
    let hub2 = hub.clone();
    let r = tokio::task::spawn_blocking(move || {
        let mut last = last;
        let log = log_fold(&hub2, window)?;
        *last = Some((Instant::now(), secs, Arc::new(log)));
        Ok::<Arc<Value>, anyhow::Error>(last.as_ref().unwrap().2.clone())
    })
    .await;
    match r {
        Ok(Ok(log)) => stats_response(&hub, (*log).clone()),
        Ok(Err(e)) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `{hub, log}` with the vitals read fresh; `log` comes from the fold or `stats_gate`'s cache.
fn stats_response(hub: &Shared, log: Value) -> Response {
    match hub.lock().unwrap().stats_hub() {
        Ok(hub) => Json(json!({ "hub": hub, "log": log })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// The log's share of `GET /stats`: the window's part of the log, on a read-only twin of a
/// file-backed store, so it never sits inside the lock; a store with no file (tests) reads the
/// live one under it.
fn log_fold(hub: &Shared, window: chrono::Duration) -> anyhow::Result<Value> {
    let (db, state, quiet) = {
        let mut h = hub.lock().unwrap();
        h.stats_folds += 1;
        (h.db.clone(), h.state.clone(), h.quiet_tells)
    };
    #[cfg(test)]
    let (hold, mut first) = (hub.lock().unwrap().stats_hold.clone(), true);
    let mut fold = stats::Window::new(chrono::Utc::now(), window).quiet(quiet);
    let from = fold.read_from_ms();
    let mut read = |s: &Store| {
        s.arrived_from(from, &stats::BEFORE_WINDOW, |e, at| {
            #[cfg(test)]
            {
                if std::mem::take(&mut first) {
                    hold.reading
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                drop(hold.lock.blocking_lock());
            }
            fold.add(e, at)
        })
    };
    match db {
        Some(db) => read(&Store::open_readonly(&db)?)?,
        None => read(&hub.lock().unwrap().store)?,
    }
    Ok(json!(fold.finish(&state)))
}

/// Reads what `/disk` and `/did` answer from before the first page asks (#2572): after a start
/// that first reading takes seconds on a long log, each later one only what is new.
async fn read_tallies(hub: Shared) {
    for (what, read) in [
        ("/disk", read_freed(hub.clone()).await.err()),
        ("/did", read_did(hub).await.err()),
    ] {
        if let Some(e) = read {
            eprintln!("agent-fleet hub: {what} cannot be read: {e:#}");
        }
    }
}

/// The space retires and sweeps freed (#1715). The first answer reads every record of the log
/// that can carry a size, off the runtime; each later one only what was appended since.
async fn get_disk(AxState(hub): AxState<Shared>, headers: HeaderMap) -> Response {
    match read_freed(hub).await {
        Ok(v) => zipped_json(&headers, &v),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn read_freed(hub: Shared) -> anyhow::Result<crate::freed::Report> {
    let kept = hub.lock().unwrap().freed.clone();
    let mut kept = kept.lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let (tally, read) = &mut *kept;
        let db = hub.lock().unwrap().db.clone();
        let types = crate::freed::TYPES;
        let new_of = |s: &Store| s.of_types(&types, *read, "", usize::MAX);
        let new = match db {
            Some(db) => new_of(&Store::open_readonly(&db)?)?,
            None => new_of(&hub.lock().unwrap().store)?,
        };
        hub.lock().unwrap().tally_reads += new.len() as u64;
        for (seq, e) in new {
            tally.add(&e);
            *read = seq;
        }
        Ok::<_, anyhow::Error>(tally.report(chrono::Utc::now()))
    })
    .await?
}

/// How many events `/did` decodes before it folds them and reads on: every tell of the log is
/// among them.
const DID_PAGE: usize = 20_000;

/// What the fleet did (#2008). Like `/disk`: the first answer reads the event types it counts,
/// by the type index and off the runtime, each later one only what was appended since.
async fn get_did(AxState(hub): AxState<Shared>, headers: HeaderMap) -> Response {
    match read_did(hub).await {
        Ok(v) => zipped_json(&headers, &v),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn read_did(hub: Shared) -> anyhow::Result<crate::did::Report> {
    read_tally(hub, |tally, hub| {
        // Only what it needs is taken under the lock; the counting is done without it.
        let held = {
            let hub = hub.lock().unwrap();
            crate::did::kinds::Held::of(&hub.state, hub.book.get())
        };
        let now = chrono::Utc::now();
        crate::did::Report {
            kinds: Some(tally.kinds(&held, now)),
            ..tally.report(now)
        }
    })
    .await
}

/// `GET /did/field?days=<n>`: the rows the Stats page draws (#2573), off the same tally as
/// `/did` and the state. It carries what only the Inbox shows, so it is open to who reads that,
/// and the page stores none of it.
async fn get_field(
    AxState(hub): AxState<Shared>,
    headers: HeaderMap,
    Query(q): Query<OfDays>,
) -> Response {
    let days = q.days.unwrap_or(crate::did::field::DAYS);
    let answer = read_tally(hub, move |tally, hub| {
        let hub = hub.lock().unwrap();
        tally.field(&hub.state, &hub.prices, chrono::Utc::now(), days)
    });
    match answer.await {
        Ok(v) => zipped_json(&headers, &v),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Deserialize)]
struct OfNames {
    days: Option<u64>,
    list: Option<crate::did::names::List>,
}

/// The logged event of an id, read beside the hub: only one kept in memory needs its lock.
fn logged(hub: &Shared) -> anyhow::Result<impl Fn(&str) -> anyhow::Result<Option<event::Event>>> {
    let db = hub.lock().unwrap().db.clone();
    let own = db.as_deref().map(Store::open_readonly).transpose()?;
    let hub = hub.clone();
    Ok(move |id: &str| {
        if let Some(own) = &own
            && let Some(e) = own.event(id)?
        {
            return Ok(Some(e));
        }
        hub.lock().unwrap().store.event(id)
    })
}

/// `GET /did/names?days=<n>&list=<list>`: what the fleet did, by name (#2725). As open as
/// `/did/field`, and stored by no page either.
async fn get_names(
    AxState(hub): AxState<Shared>,
    headers: HeaderMap,
    Query(q): Query<OfNames>,
) -> Response {
    use crate::did::names::Held;
    let answer = read_tally(hub, move |tally, hub| {
        // The lists are sorted, and their words read, without the lock.
        let held = {
            let hub = hub.lock().unwrap();
            Held::of(&hub.state, hub.book.get(), &hub.prices)
        };
        let mut names = tally.names(held, chrono::Utc::now(), q.days, q.list);
        names.titles(&hub.lock().unwrap().state);
        names.fill(logged(hub)?)?;
        anyhow::Ok(names)
    });
    match answer.await.and_then(|v| v) {
        Ok(v) => zipped_json(&headers, &v),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Deserialize)]
struct OfChange {
    repo: String,
    pr: u64,
}

/// `GET /did/sent-back?repo=<owner/repo>&pr=<n>`: why that change was sent back, each `CHANGES`
/// whole.
async fn get_sent_back(
    AxState(hub): AxState<Shared>,
    headers: HeaderMap,
    Query(q): Query<OfChange>,
) -> Response {
    let answer = read_tally(hub, move |tally, hub| {
        crate::did::names::sent_back(&tally.sent_back_by(&q.repo, q.pr), logged(hub)?)
    });
    match answer.await.and_then(|v| v) {
        Ok(v) => zipped_json(&headers, &v),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// Reads what the log got since the last reader into the tally, and answers `of` it.
async fn read_tally<T: Send + 'static>(
    hub: Shared,
    of: impl FnOnce(&crate::did::Tally, &Shared) -> T + Send + 'static,
) -> anyhow::Result<T> {
    let kept = hub.lock().unwrap().did.clone();
    let mut kept = kept.lock_owned().await;
    tokio::task::spawn_blocking(move || {
        let (tally, read) = &mut *kept;
        let db = hub.lock().unwrap().db.clone();
        let own = db.as_deref().map(Store::open_readonly).transpose()?;
        loop {
            let types = crate::did::TYPES;
            let page = |s: &Store| s.of_types(&types, *read, "", DID_PAGE);
            let new = match &own {
                Some(s) => page(s)?,
                None => page(&hub.lock().unwrap().store)?,
            };
            let last = new.len() < DID_PAGE;
            hub.lock().unwrap().tally_reads += new.len() as u64;
            for (seq, e) in new {
                tally.add(&e);
                *read = seq;
            }
            if last {
                break;
            }
        }
        Ok::<_, anyhow::Error>(of(tally, &hub))
    })
    .await?
}

/// A kept path, and what the hub knows of who had it (#2918).
#[derive(Serialize)]
struct KeptOf<'a> {
    #[serde(flatten)]
    item: &'a crate::state::KeptItem,
    /// The agent that last had the tree, under the name it has now.
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<&'a str>,
    /// The name it had the tree under, where that is another.
    #[serde(skip_serializing_if = "Option::is_none")]
    was: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<KeptGoal<'a>>,
}

#[derive(Serialize)]
struct KeptGoal<'a> {
    id: &'a str,
    text: &'a str,
}

/// `GET /kept`: what disk sweeps kept (#1716). A route of its own, so `/board` does not carry it
/// to every tab.
async fn get_kept(AxState(hub): AxState<Shared>) -> Response {
    let hub = hub.lock().unwrap();
    let state = &hub.state;
    // Once, not once a path: every writer waits for this lock.
    let trees = crate::state::HadTrees::of(state);
    let kept: Vec<KeptOf> = (state.sweep_kept.iter())
        .map(|item| {
            let had = trees.last_in_tree(&item.host, &item.path);
            let agent = had.map(|a| state.current(a));
            KeptOf {
                item,
                agent,
                was: had.filter(|a| agent != Some(*a)),
                goal: agent
                    .and_then(|a| trees.last_goal_of(a))
                    .map(|(id, text)| KeptGoal { id, text }),
            }
        })
        .collect();
    Json(kept).into_response()
}

#[derive(Deserialize)]
struct OfDays {
    days: Option<u64>,
}

/// `GET /tokens?days=<n>`: the Stats card, `null` when nothing is counted in those days.
async fn get_tokens(
    AxState(hub): AxState<Shared>,
    headers: HeaderMap,
    Query(q): Query<OfDays>,
) -> Response {
    let days = q.days.unwrap_or(crate::state::TOKEN_DAYS as u64);
    let today = chrono::Utc::now().date_naive();
    let card = {
        let hub = hub.lock().unwrap();
        crate::tokens::report::card(&hub.state, today, days, &hub.prices)
    };
    zipped_json(&headers, &card)
}

/// `GET /flow`: per project, READY→merged lead time, PRs waiting for review, idle seat time.
/// Folds the log on a blocking thread, like `/stats`, so it never sits inside the hub lock.
async fn get_flow(AxState(hub): AxState<Shared>) -> Response {
    let gate = hub.lock().unwrap().flow_gate.clone();
    // One fold at a time: callers that arrive while it runs wait here and take its answer.
    let last = gate.lock_owned().await;
    if let Some((at, _, v)) = &*last
        && at.elapsed() < FLOW_FRESH
    {
        return Json((**v).clone()).into_response();
    }
    let r = tokio::task::spawn_blocking(move || {
        let mut last = last;
        let now = chrono::Utc::now();
        let (db, state) = {
            let h = hub.lock().unwrap();
            (h.db.clone(), h.state.clone())
        };
        let min = flow::window_start_id(now);
        let read = |s: &Store| s.of_types(&flow::TYPES, 0, &min, usize::MAX);
        let events = match db {
            Some(db) => read(&Store::open_readonly(&db)?)?,
            None => read(&hub.lock().unwrap().store)?,
        };
        let events: Vec<_> = events.into_iter().map(|(_, e)| e).collect();
        let v = Arc::new(json!(flow::compute(&events, &state, now)));
        *last = Some((Instant::now(), 0, v.clone()));
        Ok::<_, anyhow::Error>(v)
    })
    .await;
    match r {
        Ok(Ok(v)) => Json((*v).clone()).into_response(),
        Ok(Err(e)) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[derive(Deserialize)]
struct OfRepo {
    repo: Option<String>,
}

/// The finished tasks of the whole log, as `assess` reads them; with `repo`, only that
/// repository's, so that no other's titles leave with them.
async fn get_assess(AxState(hub): AxState<Shared>, Query(q): Query<OfRepo>) -> Response {
    let gate = hub.lock().unwrap().assess_gate.clone();
    let mut last = gate.clone().lock_owned().await;
    let records = match last.as_mut() {
        // A spawn waits a second for this and a cold read takes longer: old records are served
        // at once and read again behind the answer.
        Some((at, records)) => {
            if at.elapsed() >= ASSESS_FRESH {
                *at = Instant::now();
                tokio::spawn(async move {
                    if let Ok(records) = read_assess(hub).await {
                        *gate.lock().await = Some((Instant::now(), records));
                    }
                });
            }
            Ok(records.clone())
        }
        // The first read keeps the gate to its end, also when its asker has gone.
        None => tokio::spawn(async move {
            let records = read_assess(hub).await?;
            *last = Some((Instant::now(), records.clone()));
            Ok::<_, anyhow::Error>(records)
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r),
    };
    match records {
        Ok(records) => {
            let repo = q.repo.map(|r| r.to_lowercase());
            let of: Vec<_> = records
                .iter()
                .filter(|r| repo.as_ref().is_none_or(|x| &r.scope == x))
                .collect();
            Json(of).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn read_assess(hub: Shared) -> anyhow::Result<Arc<Vec<crate::assess::Record>>> {
    tokio::task::spawn_blocking(move || {
        let db = hub.lock().unwrap().db.clone();
        let read = |s: &Store| s.of_types(&crate::assess::TYPES, 0, "", usize::MAX);
        let events = match db {
            Some(db) => read(&Store::open_readonly(&db)?)?,
            None => read(&hub.lock().unwrap().store)?,
        };
        let events: Vec<_> = events.into_iter().map(|(_, e)| e).collect();
        Ok(Arc::new(crate::assess::records(&events)))
    })
    .await?
}

/// The backlog after the cursor, then live events. Subscribing and reading the backlog happen
/// under the hub lock, so nothing is missed or sent twice between the two.
async fn stream(AxState(hub): AxState<Shared>, Query(q): Query<Cursor>) -> Response {
    let (backlog, rx) = {
        let hub = hub.lock().unwrap();
        let rx = hub.tx.subscribe();
        match hub.store.after(q.after.as_deref(), usize::MAX >> 1) {
            Ok(mut backlog) => {
                // Committed and not yet sent: it comes live, and must not come twice.
                let unsent = hub.store.waiting_ids();
                backlog.retain(|e| !unsent.contains(&e.id));
                (backlog, rx)
            }
            Err(e) => return read_error(e),
        }
    };
    let backlog = backlog
        .into_iter()
        .map(|e| (e.id.clone(), serde_json::to_string(&e).unwrap_or_default()));
    // A lagging subscriber ends its stream instead of skipping events; it reconnects with its cursor.
    let live = BroadcastStream::new(rx)
        .take_while(|r| std::future::ready(r.is_ok()))
        .filter_map(|r| std::future::ready(r.ok()));
    let events = tokio_stream::iter(backlog)
        .chain(live)
        .map(|(id, json)| Ok::<_, Infallible>(SseEvent::default().id(id).data(json)));
    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Built from `web/` and committed, so `cargo build` needs no Node; CI fails while it is stale.
const BOARD: &str = include_str!(concat!(env!("AGENT_FLEET_PAGE_DIR"), "/board-next.html"));

#[cfg(test)]
mod tests {
    #[test]
    fn the_pages_policy_file_is_one_line_with_no_newline() {
        assert!(!super::BOARD_CSP.is_empty());
        assert!(
            !super::BOARD_CSP.contains(['\r', '\n']),
            "src/board-csp.txt is sent as a header value: take the newline out"
        );
    }

    use crate::follow::{Follow, FollowEvent, Now};
    #[tokio::test]
    async fn a_file_replaced_again_while_it_was_being_checked_is_checked_again_before_the_exec() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agent-fleet");
        std::fs::write(&exe, "old").unwrap();
        std::fs::hard_link(&exe, dir.path().join("held")).unwrap();
        let (changed, asked) = (
            std::sync::Arc::new(AtomicBool::new(false)),
            std::sync::Arc::new(AtomicUsize::new(0)),
        );
        let (flag, count, path) = (changed.clone(), asked.clone(), exe.clone());
        let dir_path = dir.path().to_path_buf();
        let task = tokio::spawn(follow_binary(
            exe.clone(),
            file_id(&exe),
            Duration::from_millis(10),
            Duration::from_millis(10),
            move || {
                let n = count.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // A second rename lands while the first is being checked.
                    let again = dir_path.join(".again");
                    std::fs::write(&again, "again").unwrap();
                    std::fs::rename(&again, &path).unwrap();
                }
                async { Ok(()) }
            },
            move || flag.store(true, Ordering::SeqCst),
        ));
        let first = dir.path().join(".first");
        std::fs::write(&first, "first").unwrap();
        std::fs::rename(&first, &exe).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("followed the one that was in place after the checks")
            .unwrap();
        assert!(changed.load(Ordering::SeqCst));
        assert_eq!(
            asked.load(Ordering::SeqCst),
            2,
            "checked twice: once per file"
        );
    }

    #[test]
    fn the_check_reads_the_token_table_this_binary_would_start_with() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        drop(Store::open(&db).unwrap());
        let table = dir.path().join("hub-tokens");
        assert_eq!(check(&db, &table).unwrap(), 0, "no table is an empty one");
        std::fs::write(&table, "# tokens\nhost:mac s3cret\n").unwrap();
        assert_eq!(check(&db, &table).unwrap(), 0);
        std::fs::write(&table, "bogus:scope tok\n").unwrap();
        let e = check(&db, &table).unwrap_err();
        assert!(format!("{e:#}").contains("bogus"), "{e:#}");
    }

    /// A clone with two commits and a fake binary: `--version` says `says`; anything else is the
    /// check, which records its arguments and exits `code` (after `sleep` seconds).
    struct FollowFx {
        _dir: tempfile::TempDir,
        clone: PathBuf,
        exe: PathBuf,
        argv: PathBuf,
        old: String,
        new: String,
    }

    fn follow_fx() -> FollowFx {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone");
        std::fs::create_dir(&clone).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&clone)
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let old = git(&["rev-parse", "HEAD"]);
        git(&["commit", "-q", "--allow-empty", "-m", "two"]);
        let new = git(&["rev-parse", "HEAD"]);
        let (exe, argv) = (dir.path().join("agent-fleet"), dir.path().join("argv"));
        FollowFx {
            _dir: dir,
            clone,
            exe,
            argv,
            old,
            new,
        }
    }

    fn script(f: &FollowFx, says: &str, code: i32, sleep: u32) {
        let body = format!(
            "#!/bin/sh\ncase \"$1\" in --version) echo 'agent-fleet 0.1.0 {says}'; exit 0;; esac\n\
             echo \"$@\" > {}\nsleep {sleep}\necho boom >&2\nexit {code}\n",
            f.argv.display()
        );
        crate::write_script(&f.exe, &body);
    }

    /// #2003: an older build is followed only when it is the very commit the machine holds, and
    /// the number it prints (`0.1.5+main`) proves nothing.
    #[tokio::test]
    async fn an_older_build_is_followed_only_when_it_is_the_held_commit() {
        let f = follow_fx();
        let limit = Duration::from_secs(5);
        script(&f, &f.old, 0, 0);
        let follows = |held: Option<String>| {
            let f = &f;
            async move {
                followable_with(&f.exe, Some(&f.clone), Some(&f.new), held.as_deref(), limit).await
            }
        };
        follows(Some(f.old.clone())).await.unwrap();
        for held in [None, Some(f.new.clone()), Some(f.old[..7].to_string())] {
            let e = follows(held.clone()).await.unwrap_err();
            assert!(matches!(e, Refusal::Definite(_)), "{held:?}: {}", e.why());
        }
        // The check still stands in the way of a held build that cannot run this log.
        script(&f, &f.old, 1, 0);
        let e = follows(Some(f.old.clone())).await.unwrap_err();
        assert!(e.why().contains("cannot run this hub's log"), "{}", e.why());
    }

    #[tokio::test]
    async fn the_new_binary_must_pass_the_check_with_the_hubs_own_arguments_to_be_followed() {
        let f = follow_fx();
        let limit = Duration::from_secs(5);
        script(&f, &f.new, 0, 0);
        followable_with(&f.exe, Some(&f.clone), Some(&f.old), None, limit)
            .await
            .unwrap();
        let said = std::fs::read_to_string(&f.argv).unwrap();
        assert!(
            said.trim_end().ends_with("--check"),
            "ran the check: {said:?}"
        );
        // The check fails: definite, and it says why.
        script(&f, &f.new, 1, 0);
        let e = followable_with(&f.exe, Some(&f.clone), Some(&f.old), None, limit)
            .await
            .unwrap_err();
        assert!(
            matches!(&e, Refusal::Definite(w) if w.contains("cannot run this hub's log") && w.contains("boom")),
            "{e:?}"
        );
        // It does not finish in time: nothing proved, ask again.
        script(&f, &f.new, 0, 30);
        let e = followable_with(
            &f.exe,
            Some(&f.clone),
            Some(&f.old),
            None,
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&e, Refusal::Retry(w) if w.contains("hub --check")),
            "{e:?}"
        );
    }

    #[tokio::test]
    async fn an_older_build_is_refused_before_it_is_ever_asked_to_check_the_log() {
        let f = follow_fx();
        script(&f, &f.old, 0, 0);
        let e = followable_with(
            &f.exe,
            Some(&f.clone),
            Some(&f.new),
            None,
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(matches!(e, Refusal::Definite(_)), "{e:?}");
        assert!(!f.argv.exists(), "the check was not run");
    }

    #[tokio::test]
    async fn a_check_that_proved_nothing_is_asked_again_and_a_definite_refusal_is_not() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agent-fleet");
        std::fs::write(&exe, "old").unwrap();
        std::fs::hard_link(&exe, dir.path().join("held")).unwrap();
        let (changed, asked) = (
            std::sync::Arc::new(AtomicBool::new(false)),
            std::sync::Arc::new(AtomicUsize::new(0)),
        );
        let (flag, count) = (changed.clone(), asked.clone());
        let task = tokio::spawn(follow_binary(
            exe.clone(),
            file_id(&exe),
            Duration::from_millis(10),
            Duration::from_millis(50),
            move || {
                let n = count.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n < 2 {
                        Err(Refusal::Retry("git timed out".into()))
                    } else {
                        Ok(())
                    }
                }
            },
            move || flag.store(true, Ordering::SeqCst),
        ));
        let new = dir.path().join(".new");
        std::fs::write(&new, "new").unwrap();
        std::fs::rename(&new, &exe).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("retried until it could tell")
            .unwrap();
        assert!(changed.load(Ordering::SeqCst));
        assert_eq!(
            asked.load(Ordering::SeqCst),
            3,
            "twice nothing proved, then yes"
        );
    }

    #[test]
    fn a_replacement_counts_only_once_the_same_new_file_stays_for_two_polls() {
        let (a, b) = ((1, 2), (1, 3));
        let at = tokio::time::Instant::now();
        let poll = |now: Now| FollowEvent::Poll { now, at };
        let step = |s: &Follow, now: Now| s.next(&poll(now)).unwrap_or_else(|| s.clone());
        let s = Follow::Quiet;
        assert_eq!(s.next(&poll(Now::Same)), None);
        let s = step(&s, Now::Other(a));
        assert_eq!(s, Follow::Settling(a), "first sight of a new file");
        let s = step(&s, Now::Other(b));
        assert_eq!(
            s,
            Follow::Settling(b),
            "it changed again: still being written"
        );
        let s = step(&s, Now::Other(b));
        assert_eq!(s, Follow::Checking { id: b, said: None });
        // Missing or back to the old one in between: start over.
        let s = Follow::Settling(a);
        assert_eq!(step(&s, Now::Same), Follow::Quiet);
        let s = Follow::Settling(a);
        assert_eq!(step(&s, Now::Same), Follow::Quiet);
    }

    #[test]
    fn the_follow_table() {
        let (a, b) = ((1, 2), (1, 3));
        let at = tokio::time::Instant::now();
        let later = at + Duration::from_secs(60);
        let poll = |now: Now, at| FollowEvent::Poll { now, at };
        let checked = |verdict: Result<(), String>, definite, now, at| FollowEvent::Checked {
            verdict,
            definite,
            now,
            at,
            retry: RETRY,
        };
        // A settle and a pass while the file stands: exec.
        let s = Follow::Checking { id: a, said: None };
        assert_eq!(
            s.next(&checked(Ok(()), false, Now::Other(a), at)),
            Some(Follow::Exec(a))
        );
        // A pass on a file that moved again meanwhile: settle the new one.
        let s = Follow::Checking { id: a, said: None };
        assert_eq!(
            s.next(&checked(Ok(()), false, Now::Other(b), at)),
            Some(Follow::Settling(b))
        );
        // A definite refusal keeps the file out: the same id never checks again, a revert and
        // return does not ask either, and a different file settles.
        let s = Follow::Checking { id: a, said: None };
        let r = s
            .next(&checked(Err("no".into()), true, Now::Other(a), at))
            .unwrap();
        assert_eq!(
            r,
            Follow::Refused {
                id: a,
                why: "no".into()
            }
        );
        assert_eq!(r.next(&poll(Now::Other(a), later)), None, "kept out");
        // A revert keeps the refusal, so its return is not asked either.
        assert_eq!(r.next(&poll(Now::Same, at)), None);
        assert_eq!(r.next(&poll(Now::Other(a), later)), None);
        assert_eq!(
            r.next(&poll(Now::Other(b), at)),
            Some(Follow::Settling(b)),
            "a different file settles"
        );
        // An inconclusive check is asked again at `at`, not before.
        let s = Follow::Checking {
            id: a,
            said: Some("t/o".into()),
        };
        let r = s
            .next(&checked(Err("t/o".into()), false, Now::Other(a), at))
            .unwrap();
        let at_next = at + RETRY;
        assert_eq!(
            r,
            Follow::Retry {
                id: a,
                why: "t/o".into(),
                at: at_next
            }
        );
        assert_eq!(
            r.next(&poll(Now::Other(a), at)),
            None,
            "not before its retry"
        );
        assert_eq!(
            r.next(&poll(Now::Other(a), at_next)),
            Some(Follow::Checking {
                id: a,
                said: Some("t/o".into())
            })
        );
        // A verdict for no running check is refused, as is a poll while one runs.
        let s = Follow::Quiet;
        assert_eq!(s.next(&checked(Ok(()), false, Now::Other(a), at)), None);
        let s = Follow::Checking { id: a, said: None };
        assert_eq!(s.next(&poll(Now::Other(b), at)), None);
        // Exec is terminal.
        assert_eq!(Follow::Exec(a).next(&poll(Now::Other(b), at)), None);
    }

    #[tokio::test]
    async fn a_replacement_that_is_refused_is_kept_out_once_and_a_later_good_one_is_followed() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agent-fleet");
        std::fs::write(&exe, "old").unwrap();
        std::fs::hard_link(&exe, dir.path().join("held")).unwrap();
        let (changed, asked) = (
            std::sync::Arc::new(AtomicBool::new(false)),
            std::sync::Arc::new(AtomicUsize::new(0)),
        );
        let (flag, count) = (changed.clone(), asked.clone());
        let task = tokio::spawn(follow_binary(
            exe.clone(),
            file_id(&exe),
            Duration::from_millis(10),
            Duration::from_millis(10),
            move || {
                let n = count.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        Err(crate::follow::Refusal::Definite("half written".to_string()))
                    } else {
                        Ok(())
                    }
                }
            },
            move || flag.store(true, Ordering::SeqCst),
        ));
        let put = |name: &str, body: &str| {
            let new = dir.path().join(name);
            std::fs::write(&new, body).unwrap();
            std::fs::rename(&new, &exe).unwrap();
        };
        put(".a", "a");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!changed.load(Ordering::SeqCst), "refused: keeps running");
        assert_eq!(
            asked.load(Ordering::SeqCst),
            1,
            "asked once, not every poll"
        );
        std::fs::hard_link(&exe, dir.path().join("held-a")).unwrap();
        put(".b", "b");
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("followed the next one")
            .unwrap();
        assert!(changed.load(Ordering::SeqCst));
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_hub_restarts_as_the_same_command() {
        let c = restart_command(Path::new("/opt/agent-fleet"));
        assert_eq!(c.get_program(), "/opt/agent-fleet");
        let args: Vec<_> = c.get_args().collect();
        let mine: Vec<_> = std::env::args_os().skip(1).collect();
        assert_eq!(args, mine.iter().map(|a| a.as_os_str()).collect::<Vec<_>>());
    }

    #[test]
    fn a_handed_spec_is_parsed() {
        let a: SocketAddr = "127.0.0.1:7710".parse().unwrap();
        let b: SocketAddr = "[::1]:7711".parse().unwrap();
        assert_eq!(
            handed("127.0.0.1:7710=3,[::1]:7711=4"),
            HashMap::from([(a, 3), (b, 4)])
        );
        // A malformed entry is skipped, never guessed.
        assert_eq!(handed("x=3,127.0.0.1:1=y,,"), HashMap::new());
    }

    /// #793: the spec names every bound listener, and only the exec'd child gets them: the live fd
    /// stays close-on-exec, so a child forked earlier never inherits one.
    #[cfg(target_os = "linux")]
    #[test]
    fn handing_over_names_each_listener_and_only_the_exec_inherits_it() {
        use std::os::fd::AsRawFd;
        let ls: Vec<_> = (0..2)
            .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
            .collect();
        let socks: Vec<(SocketAddr, RawFd)> = ls
            .iter()
            .map(|l| (l.local_addr().unwrap(), l.as_raw_fd()))
            .collect();
        let spec = handed_spec(&socks);
        assert_eq!(handed(&spec), socks.iter().copied().collect());
        let seen = |c: &mut std::process::Command, fd: RawFd| {
            let out = c
                .args(["-c", &format!("test -e /proc/self/fd/{fd} && echo yes")])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).contains("yes")
        };
        let mut earlier = std::process::Command::new("sh");
        assert!(!seen(&mut earlier, socks[0].1));
        let mut exec = std::process::Command::new("sh");
        hand_over(&mut exec, &socks);
        assert!(seen(&mut exec, socks[1].1));
        // The hub's own fd is untouched by the hand-over.
        let f = unsafe { libc::fcntl(socks[0].1, libc::F_GETFD) };
        assert!(f & libc::FD_CLOEXEC != 0);
    }

    /// #789: a restarted hub takes the socket its predecessor handed over instead of binding the
    /// address again, so a connection made while the log loads waits instead of being refused.
    #[tokio::test]
    async fn a_restarted_hub_serves_on_the_socket_it_was_handed() {
        use std::os::fd::IntoRawFd;
        let old = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = old.local_addr().unwrap();
        // Before the new hub takes it, a client connects: the kernel queues it.
        let early = std::net::TcpStream::connect(a).unwrap();
        let fd = old.into_raw_fd();
        let mut from = HashMap::from([(a, fd)]);
        // The address is still held by the handed socket, so a fresh bind would fail.
        let l = listener(a, &mut from).await.unwrap();
        assert_eq!(l.local_addr().unwrap(), a);
        assert!(from.is_empty());
        let (_, peer) = l.accept().await.unwrap();
        assert_eq!(peer, early.local_addr().unwrap());
    }

    #[tokio::test]
    async fn a_handed_socket_that_is_not_listening_is_not_taken() {
        use std::os::fd::AsRawFd;
        // A UDP port whose TCP twin is free is only free for the moment: the probe is dropped and
        // another test can take the port before `listener` binds it (#1121). Retry the setup.
        let (udp, l) = 'setup: {
            for _ in 0..50 {
                let u = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
                let a = u.local_addr().unwrap();
                if std::net::TcpListener::bind(a).is_err() {
                    continue;
                }
                let mut from = HashMap::from([(a, u.as_raw_fd())]);
                // TCP and UDP ports are separate, so the fresh TCP bind on the same address succeeds.
                match listener(a, &mut from).await {
                    Ok(l) => break 'setup (u, l),
                    Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                    Err(e) => panic!("{e}"),
                }
            }
            panic!("no UDP port with a free TCP twin in 50 tries");
        };
        assert_eq!(l.local_addr().unwrap(), udp.local_addr().unwrap());
        assert!(udp.local_addr().is_ok(), "the UDP socket is left open");
    }

    #[tokio::test]
    async fn a_handed_socket_on_another_address_is_not_taken() {
        use std::os::fd::AsRawFd;
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let want: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let mut from = HashMap::from([(want, other.as_raw_fd())]);
        let l = listener(want, &mut from).await.unwrap();
        assert_ne!(l.local_addr().unwrap(), other.local_addr().unwrap());
        // `other` still owns its fd: nothing closed it.
        assert!(other.local_addr().is_ok());
    }

    #[tokio::test]
    async fn the_hub_follows_its_binary_and_ignores_a_file_that_is_briefly_missing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agent-fleet");
        std::fs::write(&exe, "old").unwrap();
        // Keep the old file's inode taken, as the running hub does: a filesystem reuses a freed
        // one for the next file.
        std::fs::hard_link(&exe, dir.path().join("held")).unwrap();
        let changed = std::sync::Arc::new(AtomicBool::new(false));
        let flag = changed.clone();
        let task = tokio::spawn(follow_binary(
            exe.clone(),
            file_id(&exe),
            Duration::from_millis(10),
            Duration::from_millis(10),
            || async { Ok(()) },
            move || flag.store(true, Ordering::SeqCst),
        ));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!changed.load(Ordering::SeqCst), "untouched: no change");
        std::fs::remove_file(&exe).unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!changed.load(Ordering::SeqCst), "missing is not replaced");
        // A self-update writes the new binary beside it and renames it over.
        let new = dir.path().join(".new");
        std::fs::write(&new, "new").unwrap();
        std::fs::rename(&new, &exe).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("noticed")
            .unwrap();
        assert!(changed.load(Ordering::SeqCst));
    }

    use super::*;
    use crate::event::*;

    fn hub() -> Hub {
        Hub::new(Store::memory().unwrap()).unwrap()
    }

    /// #2507: the hub of a machine whose host runs a newer program says so after an hour.
    #[tokio::test]
    async fn a_hub_older_than_the_host_of_its_machine_is_a_finding_after_an_hour() {
        let tmp = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(["-c", "commit.gpgsign=false", "-c", "user.name=t"])
                .args(["-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        let commit = |m| {
            git(&["commit", "-q", "--allow-empty", "-m", m]);
            git(&["rev-parse", "HEAD"])
        };
        let old = commit("one");
        // A clone that has not fetched what the host runs yet.
        let behind = tempfile::tempdir().unwrap();
        let behind = behind.path().to_str().unwrap();
        git(&["clone", "-q", ".", behind]);
        let new = commit("two");
        let mut h = hub();
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:a".into(),
        };
        let health = serde_json::from_value(json!({
            "host": "a", "disk_free": 1, "disk_total": 1, "agents": 1, "commit": new }))
        .unwrap();
        let health = Envelope::new(host, "p", Known::HostHealth(health));
        h.submit(&serde_json::to_value(health).unwrap()).unwrap();
        let shared: Shared = Arc::new(Mutex::new(h));
        let now = chrono::Utc::now();
        let found = |at| {
            let runs = shared.lock().unwrap().runs.clone();
            runs.and_then(|r| crate::doctor::hub_finding(&r, at))
        };
        let hour = chrono::Duration::hours(1);

        let mut proved = None;
        let look = async |name, ours: &str, clone, proved: &mut Option<String>| {
            look_at_own_host(&shared, name, Some(ours), clone, now, proved).await
        };

        // Another name and the same commit say nothing, and ask git nothing.
        look("b", &old, tmp.path(), &mut proved).await;
        look("a", &new, tmp.path(), &mut proved).await;
        assert!(found(now + hour).is_none() && proved.is_none());

        // A hub newer than its host says nothing, and that proof is kept: with no clone to ask,
        // a second look would otherwise say "another".
        let newest = commit("three");
        look("a", &newest, tmp.path(), &mut proved).await;
        look("a", &newest, Path::new("/nonexistent"), &mut proved).await;
        assert!(found(now + hour).is_none());

        proved = None;
        look("a", &old, tmp.path(), &mut proved).await;
        assert!(found(now).is_none(), "not yet an hour");
        let said = found(now + hour).unwrap().detail;
        assert!(said.contains("an older program"), "{said}");

        // A commit the clone does not have proves nothing, and is asked about again.
        proved = None;
        shared.lock().unwrap().runs = None;
        look("a", &old, Path::new(behind), &mut proved).await;
        assert!(proved.is_none());
        let said = found(now + hour).unwrap().detail;
        assert!(said.contains("another program"), "{said}");
        git(&["-C", behind, "fetch", "-q"]);
        look("a", &old, Path::new(behind), &mut proved).await;
        let said = found(now + hour).unwrap().detail;
        assert!(said.contains("an older program"), "{said}");
    }

    impl Hub {
        /// Posted with the shared token and no host holding its own.
        fn submit(&mut self, raw: &Value) -> Result<Accepted, Reject> {
            self.submit_as(raw, &Scope::Shared(Arc::default()))
        }
    }

    #[test]
    fn nothing_is_posted_to_or_as_another_hub_yet() {
        let mut h = hub();
        let tell = |kind, id: &str, to: &str| {
            let actor = Actor {
                kind,
                id: id.into(),
            };
            let body = Known::MsgSent(event::MsgSent {
                to: to.into(),
                kind: "ASK".into(),
                reference: "r".into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            serde_json::to_value(Envelope::new(actor, "p", body)).unwrap()
        };
        let refused = h.submit(&tell(ActorKind::Agent, "agent:h/s/a", "peer:b/lead"));
        assert!(matches!(refused, Err(Reject::BadRequest(_))), "{refused:?}");
        for kind in [ActorKind::Hub, ActorKind::Agent, ActorKind::Human] {
            let forged = h.submit(&tell(kind, "peer:b/lead", "coordinator"));
            // Its id matches no kind a token posts, and `hub` writes no `msg.sent`.
            assert!(forged.is_err(), "{kind:?}: {forged:?}");
        }
        assert!(h.state.peer_tells.is_empty());
    }

    #[test]
    fn a_pull_request_that_ends_takes_the_goals_waits_on_it_along() {
        let mut h = hub();
        let root = "agent:h/s/root";
        let post = |h: &mut Hub, body: Known| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: root.into(),
            };
            let e = serde_json::to_value(Envelope::new(actor, "p", body)).unwrap();
            h.submit(&e).map(|_| ())
        };
        let role = Known::AgentRole(event::AgentRole {
            agent: root.into(),
            level: Some(event::Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        post(&mut h, role).unwrap();
        let made = Known::GoalCreated(event::GoalCreated {
            goal: "goal:a".into(),
            project: "p".into(),
            text: "A".into(),
            known: None,
            proposed: false,
        });
        post(&mut h, made).unwrap();
        let wait = |pr: &str| {
            Known::GoalWaitAdded(event::GoalWaitAdded {
                goal: "goal:a".into(),
                what: "w".into(),
                on: "operator".into(),
                pr: Some(pr.into()),
                since: None,
            })
        };
        let pr = |n: u64, state: event::PrPhase| {
            Known::PrState(event::PrState {
                repo: "o/r".into(),
                pr: n,
                state,
                head: None,
                checks: None,
                review: None,
                mergeable: None,
                ci: None,
                title: None,
            })
        };
        assert!(post(&mut h, wait("#1")).is_err());
        for p in ["O/R#1", "o/r#2", "o/r#3"] {
            post(&mut h, wait(p)).unwrap();
        }
        let open = |h: &Hub| h.state.goals["goal:a"].waits.len();
        post(&mut h, pr(1, event::PrPhase::Merged)).unwrap();
        assert_eq!(open(&h), 2);
        post(&mut h, pr(2, event::PrPhase::Closed)).unwrap();
        assert_eq!(open(&h), 1);
        let events = h.events;
        post(&mut h, pr(2, event::PrPhase::Closed)).unwrap();
        assert_eq!(h.events, events + 1, "no second goal.wait_ended");
        assert_eq!(open(&h), 1);
        assert!(post(&mut h, wait("o/r#1")).is_err());
    }

    /// The root `agent:a/s/coordinator`, up, whose host last reported `ago` ago.
    fn root_on_host_a(h: &mut Hub, ago: chrono::Duration) {
        let root = "agent:a/s/coordinator";
        presence(h, root, Some(AgentState::Idle));
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:a".into(),
        };
        let health = serde_json::from_value(json!({
            "host": "a", "disk_free": 1, "disk_total": 1, "agents": 1 }))
        .unwrap();
        let mut health = Envelope::new(host, "p", Known::HostHealth(health));
        health.ts -= ago;
        h.submit(&serde_json::to_value(health).unwrap()).unwrap();
    }

    /// A root coordinator asked for as `agent:<host>/s/<name>`.
    fn root_asked(h: &mut Hub, host: &str, name: &str) -> Result<Accepted, Reject> {
        let request = SpawnRequested {
            name: name.into(),
            agent: format!("agent:{host}/s/{name}"),
            host: host.into(),
            level: Some(Level::RootCoordinator),
            ..spawn_request()
        };
        let e = Envelope::new(
            agent("agent:a/s/me"),
            "p",
            Known::SpawnRequested(Box::new(request)),
        );
        h.submit(&serde_json::to_value(e).unwrap())
    }

    /// The root role said by `agent:<host>/s/<name>` itself.
    fn root_said(h: &mut Hub, host: &str, name: &str) -> Result<Accepted, Reject> {
        let who = format!("agent:{host}/s/{name}");
        let e = declares(&who, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(e).unwrap())
    }

    /// #2494: a second root coordinator on another host is not started, asked for or said.
    #[test]
    fn a_second_root_on_another_host_is_refused() {
        let mut h = hub();
        h.instance = Some("work".into());
        root_on_host_a(&mut h, chrono::Duration::zero());
        for got in [
            root_asked(&mut h, "b", "coordinator"),
            root_said(&mut h, "b", "coordinator"),
        ] {
            let Err(Reject::Conflict(why)) = got else {
                panic!("not refused");
            };
            for part in [
                "stop here and do nothing",
                "agent:a/s/coordinator, on the computer a",
                "type /exit in the old one's window",
                "`agent-fleet --instance work ps` no longer lists it",
                "`agent-fleet --instance work role agent:a/s/coordinator --clear --as agent:a/s/coordinator`",
                "3 minutes after its last report",
            ] {
                assert!(why.contains(part), "no {part:?} in: {why}");
            }
        }
    }

    /// The rotation, the return after a restart and the move into a chat stay on one host.
    #[test]
    fn a_root_on_the_same_host_is_left_to_that_host() {
        let mut h = hub();
        root_on_host_a(&mut h, chrono::Duration::zero());
        // The same agent again, then another id on its host while the old one is still listed.
        assert!(root_said(&mut h, "a", "coordinator").is_ok());
        assert!(root_asked(&mut h, "a", "coordinator-2").is_ok());
        assert!(root_said(&mut h, "a", "chat-coordinator").is_ok());
    }

    /// The old root's host is silent: a root elsewhere starts. The old one comes back: it still
    /// holds its role and says so, but a new start on its host is refused.
    #[test]
    fn a_root_whose_host_is_silent_does_not_block_and_is_not_ended() {
        let mut h = hub();
        root_on_host_a(&mut h, chrono::Duration::minutes(4));
        assert!(root_asked(&mut h, "b", "coordinator").is_ok());
        presence(&mut h, "agent:b/s/coordinator", Some(AgentState::Idle));
        assert!(root_said(&mut h, "b", "coordinator").is_ok());
        assert!(root_said(&mut h, "a", "coordinator").is_ok());
        assert!(root_asked(&mut h, "a", "coordinator").is_err());
        assert!(h.state.agents.contains_key("agent:b/s/coordinator"));
    }

    /// One asked for and not yet up counts too.
    #[test]
    fn two_roots_asked_for_at_once_on_two_hosts_are_one_too_many() {
        let mut h = hub();
        assert!(root_asked(&mut h, "a", "coordinator").is_ok());
        assert!(root_asked(&mut h, "b", "coordinator").is_err());
    }

    /// A write kept while the hub was away arrives late and is refused: it is that one write,
    /// and what comes after it is taken.
    #[test]
    fn a_refused_late_root_does_not_block_what_follows() {
        let mut h = hub();
        root_on_host_a(&mut h, chrono::Duration::zero());
        assert!(root_said(&mut h, "b", "coordinator").is_err());
        let e = declares("agent:b/s/coordinator", Level::Implementer, None);
        assert!(h.submit(&serde_json::to_value(e).unwrap()).is_ok());
    }

    #[test]
    fn a_goal_is_the_persons_own_only_over_a_text_they_sent() {
        let mut h = hub();
        let agent = |id: &str| Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        };
        let root = "agent:h/s/root";
        let role = |level| {
            Known::AgentRole(event::AgentRole {
                agent: root.into(),
                level: Some(level),
                lead: None,
                domain: None,
            })
        };
        let up = serde_json::to_value(Envelope::new(
            agent(root),
            "p",
            role(event::Level::RootCoordinator),
        ));
        h.submit(&up.unwrap()).unwrap();
        let tell = |from: Actor| {
            let body = Known::MsgSent(event::MsgSent {
                to: root.into(),
                kind: "TASK".into(),
                reference: "press:1".into(),
                text: "make it so".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            Envelope::new(from, "p", body).into_event()
        };
        let persons = tell(board_operator());
        let own = tell(agent(root));
        for e in [&persons, &own] {
            h.append(e.clone()).unwrap();
        }
        let goal = |name: &str, re: &str| {
            let body = Known::GoalCreated(event::GoalCreated {
                goal: format!("goal:{name}"),
                project: "p".into(),
                text: "make it".into(),
                known: None,
                proposed: false,
            });
            serde_json::to_value(Envelope::new(agent(root), "p", body).re(re)).unwrap()
        };
        assert!(h.submit(&goal("a", "01ARZ3NDEKTSV4RRFFQ69G5FAV")).is_err());
        assert!(h.submit(&goal("b", &own.id)).is_err());
        h.submit(&goal("c", &persons.id)).unwrap();
        let mut broken = goal("lines", &persons.id);
        broken["data"]["text"] = "make\n  it".into();
        h.submit(&broken).unwrap();
        // Only words that stand in their text.
        for (at, words) in [("text", "make it fast"), ("known", "tests pass")] {
            let mut other = goal("w", &persons.id);
            other["data"][at] = words.into();
            assert!(h.submit(&other).is_err(), "{at}");
        }
        // Dropped from the state, it is still found in the log.
        h.state.mail.clear();
        h.submit(&goal("d", &persons.id)).unwrap();

        // What the board tells of a goal press is not a text of theirs.
        let other = |kind: &str, to: &str| {
            let body = Known::MsgSent(event::MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: "press:2".into(),
                text: "the operator, on goal:c: accepted it".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            Envelope::new(board_operator(), "p", body).into_event()
        };
        let pressed = other("FYI", root);
        h.append(pressed.clone()).unwrap();
        assert!(h.submit(&goal("e", &pressed.id)).is_err());
        h.state.mail.clear();
        assert!(h.submit(&goal("f", &pressed.id)).is_err());
        // A Start new text that went to another agent is not a lead's to write down.
        let lead = "agent:h/s/lead";
        let up = Known::AgentRole(event::AgentRole {
            agent: lead.into(),
            level: Some(event::Level::DomainLead),
            lead: None,
            domain: None,
        });
        h.append(Envelope::new(agent(root), "p", up).into_event())
            .unwrap();
        let theirs = other("TASK", root);
        h.append(theirs.clone()).unwrap();
        let body = Known::GoalCreated(event::GoalCreated {
            goal: "goal:g".into(),
            project: "p".into(),
            text: "make it".into(),
            known: None,
            proposed: false,
        });
        let by_lead = Envelope::new(agent(lead), "p", body).re(&theirs.id);
        assert!(h.submit(&serde_json::to_value(by_lead).unwrap()).is_err());
    }

    /// #254: an agent's own `wait` is a blocker on no task and no owner; nothing else goes
    /// without a task.
    #[test]
    fn only_an_agents_ownerless_blocker_may_have_no_task() {
        let blocker = |kind: ActorKind, owner: Option<&str>| {
            let e = Envelope::new(
                Actor {
                    kind,
                    id: "agent:h/s/a".into(),
                },
                "p",
                Known::BlockerRaised(BlockerRaised {
                    agent: None,
                    what: "the review".into(),
                    owner: owner.map(Into::into),
                    unblocks_when: None,
                    pid: None,
                    started: None,
                    wake_at: None,
                }),
            );
            serde_json::to_value(e).unwrap()
        };
        let mut h = hub();
        h.submit(&blocker(ActorKind::Agent, None)).unwrap();
        assert!(
            h.submit(&blocker(ActorKind::Agent, Some("agent:h/s/b")))
                .is_err()
        );
        assert!(h.submit(&blocker(ActorKind::Host, None)).is_err());
    }

    #[tokio::test]
    async fn a_clients_at_head_claim_is_replaced_by_the_hubs_observation() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        crate::write_script(&gh, "#!/bin/sh\necho abc123\n");
        let gh = gh.to_str().unwrap();
        let claim = |sha: &str| {
            json!({"type": "review.verdict",
                "data": {"repo": "o/r", "pr": 7, "sha": sha, "at_head": true}})
        };
        let mut stale = claim("def456");
        stamp_at_head(gh, &mut stale).await.unwrap();
        assert_eq!(stale["data"]["at_head"], false);
        let mut live = claim("abc123");
        stamp_at_head(gh, &mut live).await.unwrap();
        assert_eq!(live["data"]["at_head"], true);
    }

    #[tokio::test]
    async fn a_verdict_the_hub_cannot_rank_is_refused_with_the_cause() {
        let shared: Shared = Arc::new(std::sync::Mutex::new(hub()));
        let scope = Scope::Shared(Arc::default());
        let mut raw = note("agent:h/s/lead");
        raw["type"] = "review.verdict".into();
        raw["data"] = json!({"repo": "o/r", "pr": 7, "sha": "abc1234", "verdict": "ready"});
        let Err(Reject::Conflict(why)) =
            take(&shared, "/nonexistent/gh", raw.clone(), &scope).await
        else {
            panic!("accepted or refused otherwise")
        };
        assert!(why.starts_with("hub could not read the PR head: "), "{why}");
        // Already in the log: its replay is acknowledged, gh or no gh.
        shared.lock().unwrap().submit(&raw).unwrap();
        let again = take(&shared, "/nonexistent/gh", raw, &scope).await;
        assert!(again.is_ok_and(|a| a.duplicate));
    }

    /// A note from `actor` (`host:<h>` or `agent:<h>/…`): both kinds may write `msg.sent`.
    fn note(actor: &str) -> Value {
        let kind = if actor.starts_with("host:") {
            ActorKind::Host
        } else {
            ActorKind::Agent
        };
        let e = Envelope::new(
            Actor {
                kind,
                id: actor.into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "coordinator".into(),
                kind: "NOTE".into(),
                reference: "r".into(),
                text: "hi".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        serde_json::to_value(e).unwrap()
    }

    /// #742: a host's IDLE ring or rule-made retire ask decided before `agent.down` folded is
    /// refused at the hub; a re-upped incarnation that is idle is still rung.
    #[test]
    fn a_ring_for_an_agent_that_went_down_since_is_refused_and_a_reup_is_rung() {
        let mut h = hub();
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let (a, lead) = ("agent:h/s/a", "agent:h/s/lead");
        let at = |m: u32, e: Envelope<Known>| {
            let mut v = serde_json::to_value(e).unwrap();
            v["ts"] = json!(format!("2026-11-22T10:{m:02}:00Z"));
            v
        };
        let up = |who: &str| {
            Envelope::new(
                host.clone(),
                "p",
                Known::AgentUp(AgentUp {
                    agent: who.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
        };
        let ring = |re: &str| {
            Envelope::new(
                host.clone(),
                "p",
                Known::MsgSent(MsgSent {
                    to: lead.into(),
                    kind: "IDLE".into(),
                    reference: a.into(),
                    text: "a idle".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
            .re(re)
        };
        let retire = |re: &str| {
            Envelope::new(
                host.clone(),
                "p",
                Known::RetireRequested(crate::event::RetireRequested {
                    agent: a.into(),
                    host: "h".into(),
                    decide: None,
                    rule: Some(crate::state::TASK_ENDED_RULE.into()),
                    replace_lead: None,
                }),
            )
            .re(re)
        };
        h.submit(&at(0, up(lead))).unwrap();
        h.submit(&at(1, up(a))).unwrap();
        let first = "2026-11-22T10:01:00+00:00";
        h.submit(&at(
            2,
            Envelope::new(
                host.clone(),
                "p",
                Known::AgentDown(crate::event::AgentDown {
                    agent: a.into(),
                    reason: None,
                    session: None,
                }),
            ),
        ))
        .unwrap();
        // decided for the first incarnation, written after its down folded
        for e in [ring(first), retire(first)] {
            let got = h.submit(&at(3, e));
            assert!(matches!(&got, Err(Reject::Conflict(_))), "{got:?}");
        }
        h.submit(&at(4, up(a))).unwrap();
        // still the first incarnation's ring: refused; the new one's: rung
        let got = h.submit(&at(5, ring(first)));
        assert!(matches!(&got, Err(Reject::Conflict(_))), "{got:?}");
        let second = "2026-11-22T10:04:00+00:00";
        h.submit(&at(5, ring(second))).unwrap();
        h.submit(&at(6, retire(second))).unwrap();
    }

    /// #456: a tell to an agent the log never knew is refused at send time, and a second
    /// `msg.read` of a read tell is acknowledged without a log entry.
    #[test]
    fn a_tell_to_an_unknown_agent_is_refused_and_a_second_read_is_not_logged() {
        let mut h = hub();
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let me = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/b".into(),
        };
        let tell = |to: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                Known::MsgSent(MsgSent {
                    to: to.into(),
                    kind: "NOTE".into(),
                    reference: "r".into(),
                    text: "hi".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
        };
        let got = h.submit(&serde_json::to_value(tell("agent:h/s/b")).unwrap());
        assert!(
            matches!(&got, Err(Reject::BadRequest(why)) if why.contains(r#"no agent "agent:h/s/b""#)),
            "{got:?}"
        );
        // An agent the fold pruned but the log still holds: its tell dead-letters as before.
        let gone = Envelope::new(
            host.clone(),
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/c".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }),
        );
        h.store.append(&gone.into_event()).unwrap();
        assert!(!h.state.knows_agent("agent:h/s/c", chrono::Utc::now()));
        h.submit(&serde_json::to_value(tell("agent:h/s/c")).unwrap())
            .unwrap();
        let up = Envelope::new(
            host,
            "p",
            Known::AgentUp(AgentUp {
                agent: me.id.clone(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }),
        );
        h.submit(&serde_json::to_value(up).unwrap()).unwrap();
        let sent = h
            .submit(&serde_json::to_value(tell("agent:h/s/b")).unwrap())
            .unwrap();
        let read = || Envelope::new(me.clone(), "p", Known::MsgRead(MsgRead {})).re(&sent.id);
        let first = h.submit(&serde_json::to_value(read()).unwrap()).unwrap();
        assert!(!first.duplicate);
        let n = h.store.len().unwrap();
        let second = h.submit(&serde_json::to_value(read()).unwrap()).unwrap();
        assert!(second.duplicate, "{second:?}");
        assert_eq!(h.store.len().unwrap(), n, "the second read is not logged");
    }

    /// #574: a scoped token cannot manufacture the lifecycle or role facts that grant writes.
    #[test]
    fn a_scoped_token_cannot_assert_root_or_end_a_foreign_agent() {
        let mut h = hub();
        let a = Scope::Host("a".into());
        let post = |h: &mut Hub, actor: &str, kind, body: Known| {
            let actor = event::Actor {
                kind,
                id: actor.into(),
            };
            let raw = serde_json::to_value(Envelope::new(actor, "p", body)).unwrap();
            h.submit_as(&raw, &a)
        };
        let root = |agent: &str| {
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(event::Level::RootCoordinator),
                lead: None,
                domain: None,
            })
        };
        let down = |agent: &str| {
            Known::AgentDown(event::AgentDown {
                agent: agent.into(),
                reason: None,
                session: Some("up1".into()),
            })
        };
        let me = "agent:a/s/me";
        assert!(matches!(
            post(&mut h, me, ActorKind::Agent, root(me)),
            Err(Reject::Forbidden(_))
        ));
        assert!(matches!(
            post(&mut h, "host:a", ActorKind::Host, down("agent:b/s/x")),
            Err(Reject::Forbidden(m)) if m.contains("not on a")
        ));
        let ok = post(&mut h, "host:a", ActorKind::Host, down("agent:a/s/x"));
        assert!(ok.is_ok(), "{ok:?}");
    }

    /// #574: a scoped token's `agent.down` must name the session it ends; with one it folds.
    #[test]
    fn a_scoped_down_must_name_its_session() {
        let mut h = hub();
        let a = Scope::Host("a".into());
        let post = |h: &mut Hub, body: Known| {
            let actor = event::Actor {
                kind: ActorKind::Host,
                id: "host:a".into(),
            };
            let raw = serde_json::to_value(Envelope::new(actor, "p", body)).unwrap();
            h.submit_as(&raw, &a)
        };
        let up = Envelope::new(
            event::Actor {
                kind: ActorKind::Host,
                id: "host:a".into(),
            },
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:a/s/x".into(),
                host: "a".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }),
        );
        let up_id = h
            .submit_as(&serde_json::to_value(up).unwrap(), &a)
            .unwrap()
            .id;
        let down = |session: Option<String>| {
            Known::AgentDown(event::AgentDown {
                agent: "agent:a/s/x".into(),
                reason: None,
                session,
            })
        };
        let got = post(&mut h, down(None));
        assert!(
            matches!(&got, Err(Reject::Forbidden(m)) if m.contains("names no session")),
            "{got:?}"
        );
        assert!(h.state.agents.contains_key("agent:a/s/x"), "still up");
        let got = post(&mut h, down(Some(up_id)));
        assert!(got.is_ok(), "{got:?}");
        assert!(!h.state.agents.contains_key("agent:a/s/x"), "folded");
    }

    #[test]
    fn a_token_posts_only_the_actors_its_scope_names() {
        let mut h = hub();
        let host_a = Scope::Host("a".into());
        let agents_a = Scope::Agents("a".into());
        let shared = Scope::Shared(Arc::new(BTreeSet::from(["a".to_string()])));
        for (scope, actor, ok) in [
            (&host_a, "host:a", true),
            (&host_a, "agent:a/s/x", true),
            (&host_a, "host:b", false),
            (&host_a, "host:ab", false),
            (&host_a, "agent:b/s/x", false),
            (&agents_a, "agent:a/s/x", true),
            (&agents_a, "host:a", false),
            (&agents_a, "agent:b/s/x", false),
            // The shared token keeps every host that has no token of its own.
            (&shared, "host:b", true),
            (&shared, "agent:a/s/x", true),
            (&shared, "host:a", false),
        ] {
            let got = h.submit_as(&note(actor), scope);
            assert_eq!(got.is_ok(), ok, "{scope:?} posting as {actor}: {got:?}");
            if !ok {
                assert!(matches!(got, Err(Reject::Forbidden(_))), "{got:?}");
            }
        }
    }

    #[test]
    fn a_bad_token_table_is_refused_without_echoing_it() {
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("hub-tokens");
        for bad in [
            "host:a",
            "human:x s3cret",
            "host: s3cret",
            "host:a/b s3cret",
            "host:a s3cret x",
        ] {
            std::fs::write(&table, bad).unwrap();
            let err = format!("{:#}", Tokens::load("t".into(), &table).err().unwrap());
            assert!(!err.contains("s3cret"), "{err}");
        }
        assert!(Tokens::load("t".into(), &dir.path().join("none")).is_ok());
        assert!(mint(&table, "operator", &dir.path().join("x")).is_err());
        assert!(!dir.path().join("x").exists(), "no token for a bad scope");
    }

    #[tokio::test]
    async fn minted_tokens_bind_the_actor_over_http() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (table, host_a, agent_a) = (
            dir.path().join("hub-tokens"),
            dir.path().join("host-a"),
            dir.path().join("agent-a"),
        );
        mint(&table, "host:a", &host_a).unwrap();
        mint(&table, "agent:a", &agent_a).unwrap();
        assert!(mint(&table, "host:a", &host_a).is_err(), "never overwrites");
        for f in [&table, &host_a] {
            let mode = std::fs::metadata(f).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{}", f.display());
        }
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        let (host_a, agent_a) = (read(&host_a), read(&agent_a));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = scoped_router(hub(), Tokens::load("shared".into(), &table).unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let post = |token: &str, actor: &str| {
            http.post(format!("{base}/events"))
                .bearer_auth(token)
                .json(&note(actor))
                .send()
        };
        for (token, actor, status) in [
            (host_a.as_str(), "host:a", 200),
            (host_a.as_str(), "agent:a/s/x", 200),
            (host_a.as_str(), "host:b", 403),
            (agent_a.as_str(), "host:a", 403),
            (agent_a.as_str(), "agent:a/s/x", 200),
            ("shared", "host:a", 403),
            ("shared", "host:b", 200),
            ("shared", "agent:b/s/x", 200),
            ("wrong", "agent:a/s/x", 401),
        ] {
            let got = post(token, actor).await.unwrap().status();
            assert_eq!(got, status, "posting as {actor}");
        }
        // Reads stay open to every valid token; the board's human channel does not.
        let state = http.get(format!("{base}/state")).bearer_auth(&agent_a);
        assert_eq!(state.send().await.unwrap().status(), 200);
        let answer = http
            .post(format!("{base}/board/answer"))
            .bearer_auth(&host_a)
            .json(&json!({ "ask": "x", "answer": "y" }));
        assert_eq!(answer.send().await.unwrap().status(), 403);
    }

    #[tokio::test]
    async fn the_hubs_own_413_has_the_hubs_error_shape() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(hub(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let huge = format!("\"{}\"", "x".repeat(3 * 1024 * 1024));
        // The hub refuses on Content-Length without reading the body, so a client still writing
        // can see the connection reset before it reads the 413 (#828). That is the hub's
        // behaviour, not the shape under test: retry until an answer arrives.
        let http = reqwest::Client::new();
        let mut sent = None;
        for _ in 0..20 {
            let attempt = http
                .post(format!("{base}/events"))
                .bearer_auth("tok")
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(huge.clone())
                .send()
                .await;
            if let Ok(res) = attempt {
                sent = Some(res);
                break;
            }
        }
        let res = sent.expect("no answer from the hub in 20 tries");
        assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body: Value = res.json().await.unwrap();
        assert!(
            body["error"].is_string(),
            "the hub's own refusal must be distinguishable from a proxy's bare 413: {body}"
        );
    }

    fn assign(agent: &str) -> Value {
        let e = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: agent.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: agent.into(),
                lead: None,
            }),
        )
        .task("task:p/1");
        serde_json::to_value(e).unwrap()
    }

    /// #457, one implementer, one PR, the lead's call (qaf456): an implementer that sent a READY
    /// in this incarnation claims no other task and is given none by another agent; its lead
    /// chain and the root coordinator may still give it more. A task done or a tell sent
    /// without a READY binds nothing, a non-implementer is not bound, an owned task may be
    /// assigned again, and a new incarnation starts clean. The sequencer and the fold use the
    /// same table.
    #[test]
    fn an_implementer_that_delivered_gets_no_second_task_but_from_its_lead() {
        let ev = |kind, id: &str, body, task: Option<&str>| {
            let e = Envelope::new(
                Actor {
                    kind,
                    id: id.into(),
                },
                "p",
                body,
            );
            serde_json::to_value(match task {
                Some(t) => e.task(t),
                None => e,
            })
            .unwrap()
        };
        let up = |a: &str| {
            ev(
                ActorKind::Host,
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Working,
                    pane: None,
                }),
                None,
            )
        };
        let role = |a: &str, level, lead: Option<&str>| {
            ev(
                ActorKind::Agent,
                a,
                Known::AgentRole(AgentRole {
                    agent: a.into(),
                    level: Some(level),
                    lead: lead.map(str::to_string),
                    domain: None,
                }),
                None,
            )
        };
        // `by` assigns `task` to `to`.
        let assign = |by: &str, to: &str, task: &str| {
            ev(
                ActorKind::Agent,
                by,
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: to.into(),
                    lead: None,
                }),
                Some(task),
            )
        };
        let done = |a: &str, task: &str| {
            ev(
                ActorKind::Agent,
                a,
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
                Some(task),
            )
        };
        let tell = |from: &str, kind: &str| {
            ev(
                ActorKind::Agent,
                from,
                Known::MsgSent(MsgSent {
                    to: "agent:h/s/lead".into(),
                    kind: kind.into(),
                    reference: "o/r#12".into(),
                    text: "t".into(),
                    closes: vec![],
                    group: None,
                    answer_by: None,
                }),
                None,
            )
        };
        let (a, b, lead, root) = (
            "agent:h/s/a",
            "agent:h/s/b",
            "agent:h/s/lead",
            "agent:h/s/root",
        );
        let mut h = hub();
        let post = |h: &mut Hub, v: Value| h.submit(&v);
        let with_attempt = |h: &Hub, task: &str, mut e: Value| {
            e["re"] = h.state.tasks[task].attempt().unwrap().into();
            e
        };
        for v in [
            up(a),
            role(a, Level::Implementer, Some(lead)),
            up(b),
            role(b, Level::Implementer, None),
            up(lead),
            role(lead, Level::DomainLead, Some(root)),
            up(root),
            role(root, Level::RootCoordinator, None),
        ] {
            post(&mut h, v).unwrap();
        }
        post(&mut h, assign(a, a, "task:p/1")).unwrap();
        post(&mut h, assign(a, a, "task:p/2")).unwrap(); // an issue and its PR: before delivery
        // A task done, or a tell that is not a READY, delivers nothing.
        let finished = with_attempt(&h, "task:p/1", done(a, "task:p/1"));
        let close = finished["id"].clone();
        post(&mut h, finished).unwrap();
        post(&mut h, tell(a, "DONE")).unwrap();
        post(&mut h, assign(a, a, "task:p/3")).unwrap();
        // After a READY: reclaiming the task it finished is still its own work, but no claim of
        // a new one is its own to make, and another agent may not give it one either.
        post(&mut h, tell(a, "READY")).unwrap();
        let mut reopen = assign(a, a, "task:p/1");
        reopen["re"] = close;
        post(&mut h, reopen).unwrap();
        let refused = post(&mut h, assign(a, a, "task:p/4"));
        assert!(
            matches!(&refused, Err(Reject::Conflict(m)) if m.contains("one implementer, one PR") && m.contains("READY o/r#12")),
            "{refused:?}"
        );
        assert!(matches!(
            post(&mut h, assign(b, a, "task:p/4")),
            Err(Reject::Conflict(_))
        ));
        // Its lead chain decides: one PR or several is the lead's call.
        post(&mut h, assign(lead, a, "task:p/4")).unwrap();
        post(&mut h, assign(root, a, "task:p/5")).unwrap();
        // A pre-attempt log folds as it was written: the same self-claim, if an older hub
        // already accepted it, is not dropped retroactively. The sequencer above still refuses
        // its modern counterpart.
        let mut events = h.store.all().unwrap();
        events.push(serde_json::from_value(assign(a, a, "task:p/6")).unwrap());
        let folded = crate::state::State::fold(&events);
        assert_eq!(folded.owner_of("task:p/6"), Some(a));
        // The one-PR rule itself does not bind a task it already owns, nor one it owned last.
        assert!(h.state.refuses_assignment(a, "task:p/2", a).is_none());
        let release = ev(
            ActorKind::Agent,
            a,
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
            Some("task:p/2"),
        );
        let release = with_attempt(&h, "task:p/2", release);
        post(&mut h, release).unwrap();
        post(&mut h, assign(a, a, "task:p/2")).unwrap();
        // b has not delivered; a domain-lead that sent a READY is not bound.
        post(&mut h, assign(b, b, "task:p/7")).unwrap();
        // b has no lead, so no chain: after its READY the root coordinator may still assign it.
        post(&mut h, tell(b, "READY")).unwrap();
        assert!(matches!(
            post(&mut h, assign(lead, b, "task:p/10")),
            Err(Reject::Conflict(_))
        ));
        post(&mut h, assign(root, b, "task:p/10")).unwrap();
        post(&mut h, tell(lead, "READY")).unwrap();
        post(&mut h, assign(lead, lead, "task:p/8")).unwrap();
        // A new incarnation starts clean.
        let down = ev(
            ActorKind::Host,
            "host:h",
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: None,
                session: None,
            }),
            None,
        );
        post(&mut h, down).unwrap();
        post(&mut h, up(a)).unwrap();
        post(&mut h, assign(a, a, "task:p/9")).unwrap();
    }

    #[test]
    fn second_assignment_is_a_conflict() {
        let mut h = hub();
        assert!(!h.submit(&assign("agent:h/s/a")).unwrap().duplicate);
        let err = h.submit(&assign("agent:h/s/b")).unwrap_err();
        assert!(
            matches!(err, Reject::Conflict(ref m) if m.contains("agent:h/s/a")),
            "{err:?}"
        );
        assert!(
            matches!(h.submit(&assign("agent:h/s/a")), Err(Reject::Conflict(_))),
            "even for the owner"
        );
        assert_eq!(h.store.len().unwrap(), 1);
    }

    #[test]
    fn foreign_task_state_and_release_writes_are_conflicts() {
        let mut h = hub();
        let first = assign("agent:h/s/a");
        let attempt = first["id"].as_str().unwrap().to_string();
        h.submit(&first).unwrap();
        let write = |actor: &str, body: Known| {
            let e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: actor.into(),
                },
                "p",
                body,
            )
            .task("task:p/1");
            serde_json::to_value(e).unwrap()
        };
        let done = write(
            "agent:h/s/b",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        );
        let release = write(
            "agent:h/s/b",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        );
        let mut foreign_done = done;
        foreign_done["re"] = attempt.clone().into();
        let mut foreign_release = release;
        foreign_release["re"] = attempt.into();
        assert!(matches!(h.submit(&foreign_done), Err(Reject::Conflict(_))));
        assert!(matches!(
            h.submit(&foreign_release),
            Err(Reject::Conflict(_))
        ));
        assert_eq!(h.state.owner_of("task:p/1"), Some("agent:h/s/a"));
        assert_eq!(h.state.tasks["task:p/1"].state(), TaskState::Working);
    }

    #[test]
    fn stale_and_unknown_task_writes_are_conflicts() {
        let mut h = hub();
        let owner = "agent:h/s/a";
        let first = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: owner.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: owner.into(),
                lead: None,
            }),
        )
        .task("task:p/1");
        let first_id = first.id.clone();
        h.submit(&serde_json::to_value(first).unwrap()).unwrap();
        let write = |actor: &str, task: &str, body: Known, re: Option<&str>| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: actor.into(),
                },
                "p",
                body,
            )
            .task(task);
            if let Some(re) = re {
                e = e.re(re);
            }
            serde_json::to_value(e).unwrap()
        };
        for (body, what) in [
            (
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
                "state",
            ),
            (
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
                "release",
            ),
        ] {
            let e = write(owner, "task:p/1", body, None);
            assert!(
                matches!(h.submit(&e), Err(Reject::Conflict(ref m)) if m.contains("must name the current assignment")),
                "a {what} without its assignment attempt is refused"
            );
        }
        assert_eq!(h.state.tasks["task:p/1"].state(), TaskState::Working);
        h.submit(&write(
            owner,
            "task:p/1",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
            Some(&first_id),
        ))
        .unwrap();
        h.submit(&assign(owner)).unwrap();
        let stale_state = write(
            owner,
            "task:p/1",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
            Some(&first_id),
        );
        let stale_release = write(
            owner,
            "task:p/1",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
            Some(&first_id),
        );
        for (e, what) in [(stale_state, "state"), (stale_release, "release")] {
            assert!(
                matches!(h.submit(&e), Err(Reject::Conflict(ref m)) if m.contains("names an older assignment")),
                "stale {what}"
            );
        }
        for body in [
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
            Known::DepAdded(Dep {
                on: "task:p/0".into(),
            }),
            Known::DepRemoved(Dep {
                on: "task:p/0".into(),
            }),
            Known::Handoff(Handoff {
                to: "agent:h/s/b".into(),
                next: "continue".into(),
                done: None,
                evidence: Vec::new(),
                learned: None,
            }),
        ] {
            let e = write(owner, "task:p/never-created", body, None);
            assert!(
                matches!(h.submit(&e), Err(Reject::Conflict(ref m)) if m.contains("no task task:p/never-created"))
            );
        }
    }

    /// #1634: a renamed agent's `TMPDIR` is the dir of its spawn-time name. A new agent under
    /// that name would share it, and its pane close would delete it.
    #[test]
    fn a_spawn_under_the_old_name_of_a_running_agent_is_refused() {
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        let mut h = hub();
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            serde_json::from_value::<Known>(json!({ "type": "agent.up", "data": {
                "agent": new, "host": "h", "state": "idle", "pane": "w1:p1" } }))
            .unwrap(),
        );
        h.submit(&serde_json::to_value(up).unwrap()).unwrap();
        h.state.renamed.insert(old.into(), new.into());
        let spawn = || {
            let mut req = spawn_request();
            (req.name, req.agent) = ("old".into(), old.into());
            let e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/lead".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(req)),
            );
            serde_json::to_value(e).unwrap()
        };
        let refused = h.submit(&spawn());
        assert!(
            matches!(&refused, Err(Reject::Conflict(why)) if why.contains("scratch dir")),
            "{refused:?}"
        );
        // Gone for good: nothing runs from the dir, and the name is free.
        h.state.agents.remove(new);
        h.submit(&spawn()).unwrap();
    }

    /// #474: a handoff's replacement takes the replaced agent's task over: its host may assign
    /// it to the new agent while the old one still owns it. Nobody else may, and not for an
    /// agent whose spawn replaces someone else.
    #[test]
    fn a_handoffs_host_moves_the_replaced_agents_task_to_the_new_agent() {
        let mut h = hub();
        let first = assign("agent:h/s/a");
        let first_id = first["id"].as_str().unwrap().to_string();
        h.submit(&first).unwrap();
        let spawn = |agent: &str, replaces: &str| {
            let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": "x", "agent": agent, "host": "h", "session": "s", "repo": "o/r",
                "branch": "b", "profile": "p", "brief": "x", "why": "t", "replaces": replaces
            }))
            .unwrap();
            let e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/lead".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(req)),
            );
            serde_json::to_value(e).unwrap()
        };
        // The replaced agents were spawned by the fleet: a handoff names their spawn.
        for old in ["agent:h/s/a", "agent:h/s/c"] {
            let mut e = spawn(old, old);
            e["data"].as_object_mut().unwrap().remove("replaces");
            h.submit(&e).unwrap();
        }
        let a2_spawn = spawn("agent:h/s/a-2", "agent:h/s/a");
        let a2_spawn_id = a2_spawn["id"].as_str().unwrap().to_string();
        h.submit(&a2_spawn).unwrap();
        let result = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/a-2".into(),
                ok: true,
                pane: None,
                worktree: None,
                error: None,
                model: None,
            }),
        )
        .re(&a2_spawn_id);
        h.submit(&serde_json::to_value(result).unwrap()).unwrap();
        h.submit(&spawn("agent:h/s/c-2", "agent:h/s/c")).unwrap();
        let by = |actor: &str, kind, to: &str| {
            let e = Envelope::new(
                Actor {
                    kind,
                    id: actor.into(),
                },
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: to.into(),
                    lead: None,
                }),
            )
            .task("task:p/1");
            serde_json::to_value(e).unwrap()
        };
        for (actor, kind, to) in [
            ("host:h2", ActorKind::Host, "agent:h/s/a-2"),
            ("agent:h/s/lead", ActorKind::Agent, "agent:h/s/a-2"),
            ("host:h", ActorKind::Host, "agent:h/s/c-2"),
            ("host:h", ActorKind::Host, "agent:h/s/b"),
        ] {
            assert!(
                matches!(h.submit(&by(actor, kind, to)), Err(Reject::Conflict(_))),
                "{actor} → {to}"
            );
        }
        assert!(
            matches!(
                h.submit(&by("host:h", ActorKind::Host, "agent:h/s/a-2")),
                Err(Reject::Conflict(ref m)) if m.contains("takeover must name")
            ),
            "a new takeover without its assignment attempt is refused"
        );
        let mut takeover = by("host:h", ActorKind::Host, "agent:h/s/a-2");
        takeover["re"] = first_id.into();
        let takeover_id = takeover["id"].as_str().unwrap().to_string();
        h.submit(&takeover).unwrap();
        assert_eq!(h.state.owner_of("task:p/1"), Some("agent:h/s/a-2"));
        // The replaced agent's down leaves the task with the new one.
        let down = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentDown(crate::event::AgentDown {
                agent: "agent:h/s/a".into(),
                reason: None,
                session: None,
            }),
        );
        h.submit(&serde_json::to_value(down).unwrap()).unwrap();
        assert_eq!(h.state.owner_of("task:p/1"), Some("agent:h/s/a-2"));
        // #477: a takeover never reopens a finished task, however late its view was.
        let done = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a-2".into(),
            },
            "p",
            Known::TaskState(crate::event::TaskStateChanged {
                state: crate::event::TaskState::Completed,
                reason: None,
            }),
        )
        .task("task:p/1");
        let mut done = serde_json::to_value(done).unwrap();
        done["re"] = takeover_id.into();
        h.submit(&done).unwrap();
        assert!(matches!(
            h.submit(&by("host:h", ActorKind::Host, "agent:h/s/a-2")),
            Err(Reject::Conflict(_))
        ));
        let mut reopen = by("agent:h/s/lead", ActorKind::Agent, "agent:h/s/a-2");
        reopen["re"] = done["id"].clone();
        h.submit(&reopen).unwrap();
        assert_eq!(
            h.state.owner_of("task:p/1"),
            Some("agent:h/s/a-2"),
            "the lead may still reopen it"
        );
    }

    #[test]
    fn replaying_an_accepted_assignment_is_not_a_conflict() {
        let mut h = hub();
        let a = assign("agent:h/s/a");
        h.submit(&a).unwrap();
        assert!(h.submit(&a).unwrap().duplicate);
        assert_eq!(h.store.len().unwrap(), 1);
    }

    #[test]
    fn released_or_finished_tasks_can_be_assigned_again() {
        let mut h = hub();
        let first = assign("agent:h/s/a");
        let attempt = first["id"].as_str().unwrap().to_string();
        h.submit(&first).unwrap();
        let release = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task("task:p/1")
        .re(attempt);
        h.submit(&serde_json::to_value(release).unwrap()).unwrap();
        h.submit(&assign("agent:h/s/b")).unwrap();
        assert_eq!(h.state.owner_of("task:p/1"), Some("agent:h/s/b"));
    }

    #[test]
    fn a_reclaimed_finished_task_is_exclusive_again() {
        let mut h = hub();
        let first = assign("agent:h/s/a");
        let attempt = first["id"].as_str().unwrap().to_string();
        h.submit(&first).unwrap();
        let done = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .task("task:p/1")
        .re(attempt);
        let done = serde_json::to_value(done).unwrap();
        let close = done["id"].as_str().unwrap().to_string();
        h.submit(&done).unwrap();
        let mut reopen = assign("agent:h/s/b");
        reopen["re"] = close.into();
        h.submit(&reopen).unwrap();
        assert!(matches!(
            h.submit(&assign("agent:h/s/c")),
            Err(Reject::Conflict(_))
        ));
    }

    #[test]
    fn a_known_id_is_a_duplicate_before_any_validation() {
        let mut h = hub();
        let mut a = assign("agent:h/s/a");
        h.submit(&a).unwrap();
        a["v"] = 2.into(); // would now be a 400
        assert!(h.submit(&a).unwrap().duplicate);
    }

    #[test]
    fn refuses_to_start_on_a_log_it_cannot_read() {
        let store = Store::memory().unwrap();
        let mut v = assign("agent:h/s/a");
        v["type"] = "task.assigned.v9".into();
        store.append(&serde_json::from_value(v).unwrap()).unwrap();
        let err = Hub::new(store).err().unwrap();
        assert!(err.to_string().contains("cannot read"), "{err}");
    }

    /// #1534: the page is small on the wire, and a browser that has it downloads it once.
    #[tokio::test]
    async fn the_board_page_is_compressed_and_downloaded_once() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let app = router(hub(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let mut tags = Vec::new();
        for encoding in ["gzip", "identity"] {
            let get = || http.get(&base).header(header::ACCEPT_ENCODING, encoding);
            let first = get().send().await.unwrap();
            assert_eq!(first.status(), 200);
            let headers = first.headers().clone();
            let etag = headers[header::ETAG].to_str().unwrap().to_string();
            assert!(etag.starts_with('"'), "strong: {etag}");
            let body = first.bytes().await.unwrap();
            if encoding == "gzip" {
                assert_eq!(headers[header::CONTENT_ENCODING], "gzip");
                // About 47 000: the styles and one short script. The code is in files of its own,
                // held by `the_pages_files_are_served_under_the_builds_hash_and_no_other` (#2090).
                assert!(body.len() < 55_000, "{} bytes on the wire", body.len());
                let mut plain = String::new();
                std::io::Read::read_to_string(
                    &mut flate2::read::GzDecoder::new(&body[..]),
                    &mut plain,
                )
                .unwrap();
                assert_eq!(plain, super::PAGE.plain);
            } else {
                assert!(!headers.contains_key(header::CONTENT_ENCODING));
                assert_eq!(body, super::PAGE.plain.as_bytes());
            }
            let again = get()
                .header(header::IF_NONE_MATCH, &etag)
                .send()
                .await
                .unwrap();
            assert_eq!(again.status(), 304);
            for name in [
                header::ETAG,
                header::CACHE_CONTROL,
                header::VARY,
                header::CONTENT_SECURITY_POLICY,
            ] {
                assert_eq!(again.headers()[&name], headers[&name], "{encoding} {name}");
            }
            assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
            assert!(again.bytes().await.unwrap().is_empty());
            let other = get()
                .header(header::IF_NONE_MATCH, "\"another-page\"")
                .send()
                .await
                .unwrap();
            assert_eq!(other.status(), 200);
            tags.push(etag);
        }
        assert_ne!(tags[0], tags[1], "one strong tag per encoding");
    }

    /// #2090: the page's files are under the build's hash, kept by the browser; another is not.
    #[tokio::test]
    async fn the_pages_files_are_served_under_the_builds_hash_and_no_other() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(hub(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let page = http.get(format!("{base}/")).send().await.unwrap();
        let page = page.text().await.unwrap();
        let at = page.find("src=\"/board/app/").unwrap() + "src=\"".len();
        let entry = &page[at..at + page[at..].find('"').unwrap()];
        assert!(!page.contains("__BOARD_APP__"));
        let got = http.get(format!("{base}{entry}")).send().await.unwrap();
        assert_eq!(got.status(), 200);
        assert_eq!(
            got.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        // What the first drawing waits for, as the hub sends it: about 425 000 (#2090).
        let wire = http
            .get(format!("{base}{entry}"))
            .header(header::ACCEPT_ENCODING, "gzip");
        let wire = wire.send().await.unwrap();
        assert_eq!(wire.headers()[header::CONTENT_ENCODING], "gzip");
        let size = wire.bytes().await.unwrap().len();
        assert!(size < 440_000, "main.js: {size} bytes on the wire");
        let other = format!("{base}/board/app/0000000000000000/main.js");
        assert_eq!(http.get(other).send().await.unwrap().status(), 404);
        for old in ["/board/late.js", "/board/term.js"] {
            let got = http.get(format!("{base}{old}")).send().await.unwrap();
            assert_eq!(got.status(), 404, "{old}");
        }
    }

    /// #1963: the page says which it is, and every `/board` answer which the hub serves.
    #[tokio::test]
    async fn the_page_carries_the_name_the_board_answers_with() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(hub(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let page = http.get(format!("{base}/")).send().await.unwrap();
        let page = page.text().await.unwrap();
        let get = || http.get(format!("{base}/board")).bearer_auth("tok");
        let board = get().send().await.unwrap();
        let name = board.headers()["board-page"].to_str().unwrap().to_string();
        assert_eq!(name.len(), 16);
        let meta = format!("<meta name=\"board-page\" content=\"{name}\"");
        assert!(page.contains(&meta), "the page names itself");
        assert!(!page.contains("__BOARD_PAGE__"));
        // The built file holds the place for it, once.
        assert_eq!(super::BOARD.matches("__BOARD_PAGE__").count(), 1);
        let tag = board.headers()[header::ETAG].clone();
        let same = get()
            .header(header::IF_NONE_MATCH, tag)
            .send()
            .await
            .unwrap();
        assert_eq!(same.status(), 304);
        assert_eq!(same.headers()["board-page"], name.as_str());
    }

    #[tokio::test]
    async fn the_board_page_is_open_and_its_data_is_not() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(hub(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let page = http.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert_eq!(page.text().await.unwrap(), super::PAGE.plain);
        for before in ["/?old", "/?new"] {
            let old = http.get(format!("{base}{before}")).send().await.unwrap();
            assert_eq!(old.text().await.unwrap(), super::PAGE.plain, "{before}");
        }
        let next = http.get(format!("{base}/?next")).send().await.unwrap();
        let csp = next.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.contains("font-src 'self';"), "{csp}");
        assert_eq!(next.text().await.unwrap(), super::PAGE.plain);
        let anon = http.get(format!("{base}/board")).send().await.unwrap();
        assert_eq!(anon.status(), 401);
        let board: Value = http
            .get(format!("{base}/board"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(board["state"]["agents"].is_object() && board["findings"].is_array());
        assert!(board["running_on"].is_object());
    }

    /// One more line in the log: a task write on the same task, so a long log does not mean a
    /// big state.
    fn task_event(n: u32) -> Event {
        Envelope::new(
            agent("agent:h/s/a"),
            "p",
            Known::TaskRenamed(TaskRenamed {
                to: None,
                title: Some(format!("t{n}")),
            }),
        )
        .task("task:p/1")
        .into_event()
    }

    /// #2198: `/assess?repo=` sends that repository's titles and no other's.
    #[tokio::test]
    async fn assess_gives_one_repository_its_own_tasks_alone() {
        let store = Store::memory().unwrap();
        let mut events = vec![];
        for (task, project) in [("task:p/1", "o/a"), ("task:p/2", "o/b")] {
            let title = format!("a title of {project}");
            let created = TaskCreated { title, url: None };
            let assigned = TaskAssigned {
                agent: "agent:h/s/a".into(),
                lead: None,
                expect: None,
            };
            let done = TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            };
            for body in [
                Known::TaskCreated(created),
                Known::TaskAssigned(assigned),
                Known::TaskState(done),
            ] {
                let e = Envelope::new(agent("agent:h/s/a"), project, body).task(task);
                events.push(e.into_event());
            }
        }
        store.bulk(&events).unwrap();
        let shared: Shared = Arc::new(Mutex::new(Hub::new(store).unwrap()));
        let gate = shared.lock().unwrap().assess_gate.clone();
        let app = router_shared(shared, Tokens::new("tok".into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let get = |query: &'static str| {
            let url = format!("{base}/assess{query}");
            async move {
                let r = reqwest::Client::new().get(url).bearer_auth("tok").send();
                r.await.unwrap().text().await.unwrap()
            }
        };
        let one = get("?repo=O/A").await;
        assert!(
            one.contains("a title of o/a") && !one.contains("o/b"),
            "{one}"
        );
        assert!(get("").await.contains("a title of o/b"));

        // Old records are answered at once, and read again behind the answer.
        let old = Instant::now().checked_sub(ASSESS_FRESH).unwrap();
        *gate.lock().await = Some((old, Arc::default()));
        assert_eq!(get("").await, "[]");
        let mut answer = get("").await;
        for _ in 0..500 {
            if answer != "[]" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            answer = get("").await;
        }
        assert!(answer.contains("a title of o/b"), "{answer}");
    }

    /// #2339: `/stats` parses what arrived since the window (and the margin before it), not the
    /// whole log.
    #[test]
    fn stats_reads_the_window_and_not_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let store = Store::open(&db).unwrap();
        store
            .bulk(&(0..3).map(task_event).collect::<Vec<_>>())
            .unwrap();
        let shared: Shared = Arc::new(Mutex::new(Hub::new(store).unwrap()));
        let now = chrono::Utc::now();
        let ago = |s: i64| now.timestamp_millis() - s * 1000;
        let raw = rusqlite::Connection::open(&db).unwrap();
        // An old row no reader of this window may parse; then one that a clock 2 minutes ahead
        // stamped inside the window though it arrived before it.
        raw.execute(
            "UPDATE events SET at = ?1, json = 'no json' WHERE seq = 1",
            [ago(7200)],
        )
        .unwrap();
        let mut early = task_event(1);
        early.ts = now - chrono::Duration::seconds(3500);
        raw.execute(
            "UPDATE events SET at = ?1, json = ?2 WHERE seq = 2",
            rusqlite::params![ago(3720), serde_json::to_string(&early).unwrap()],
        )
        .unwrap();
        let mut late = task_event(2);
        late.ts = now;
        raw.execute(
            "UPDATE events SET json = ?1 WHERE seq = 3",
            [serde_json::to_string(&late).unwrap()],
        )
        .unwrap();
        let log = log_fold(&shared, chrono::Duration::seconds(3600)).unwrap();
        assert_eq!(log["events"], 2, "{log}");
    }

    /// #774: `/stats` folds the whole log; on a fleet's log that is seconds, all of it spent
    /// holding the hub lock if the fold reads the live store. A board poll must not wait on it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_board_poll_does_not_wait_for_the_stats_fold() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        store
            .bulk(&(0..300).map(task_event).collect::<Vec<_>>())
            .unwrap();
        let shared: Shared = Arc::new(Mutex::new(Hub::new(store).unwrap()));
        let hold = shared.lock().unwrap().stats_hold.clone();
        let held = hold.lock.lock().await;
        let app = router_shared(shared.clone(), Tokens::new("tok".into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let get = |path: &str| {
            let get = http.get(format!("{base}{path}")).bearer_auth("tok");
            async move { get.timeout(Duration::from_secs(10)).send().await }
        };
        let stats = tokio::spawn(get("/stats?since=86400"));
        // Not asked of the hub: a fold that holds the hub's lock would stop this test there.
        let t = Instant::now();
        while hold.reading.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "the stats fold never started"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let board = get("/board").await;
        let board = board.expect("the board waited on the stats fold");
        assert!(board.status().is_success());
        assert!(!stats.is_finished(), "the fold was not held");
        drop(held);
        assert!(stats.await.unwrap().unwrap().status().is_success());
    }

    /// #774: two `/stats` calls in flight share one fold; a whole-log read each was the waste
    /// the gate exists to stop.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_stats_calls_in_flight_run_one_fold() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        store
            .bulk(&(0..300).map(task_event).collect::<Vec<_>>())
            .unwrap();
        let shared: Shared = Arc::new(Mutex::new(Hub::new(store).unwrap()));
        let (gate, hold) = {
            let h = shared.lock().unwrap();
            (h.stats_gate.clone(), h.stats_hold.clone())
        };
        let held = hold.lock.lock().await;
        let app = router_shared(shared.clone(), Tokens::new("tok".into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let get = |base: &str| {
            let (http, base) = (http.clone(), base.to_string());
            async move {
                http.get(format!("{base}/stats?since=86400"))
                    .bearer_auth("tok")
                    .send()
                    .await
                    .unwrap()
            }
        };
        let folds = || hold.reading.load(std::sync::atomic::Ordering::SeqCst);
        let until = async |what: &str, so: &dyn Fn() -> bool| {
            let t = Instant::now();
            while !so() {
                assert!(t.elapsed() < Duration::from_secs(10), "{what}");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let a = tokio::spawn(get(&base));
        until("the stats fold never started", &|| folds() == 1).await;
        // The fold ends only once B is in flight too: B then has a handle on the gate beside
        // the hub's, this test's and the one A's fold holds, or it runs a fold of its own.
        let b = tokio::spawn(get(&base));
        until("the second call never came", &|| {
            Arc::strong_count(&gate) > 3 || folds() > 1
        })
        .await;
        drop(held);
        let (a, b) = tokio::join!(a, b);
        for r in [a.unwrap(), b.unwrap()] {
            assert!(r.status().is_success());
        }
        let folds = shared.lock().unwrap().stats_folds;
        assert_eq!(folds, 1, "two callers in flight must run one fold");
    }

    /// #1722: `types` narrows the read, and its cursor works on an event of any type.
    #[tokio::test]
    async fn events_of_reads_only_the_asked_types_after_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let ev = |n: u32, ty: &str, data: Value| -> Event {
            serde_json::from_value(json!({
                "id": format!("01J0000000000000000000000{n}"), "v": 1,
                "ts": "2026-03-02T10:00:00Z", "actor": {"kind": "host", "id": "host:h"},
                "project": "p", "type": ty, "data": data
            }))
            .unwrap()
        };
        let down = || json!({"agent": "agent:h/s/a"});
        let read = || json!({});
        for (n, ty, data) in [
            (1, "agent.down", down()),
            (2, "msg.read", read()),
            (3, "agent.down", down()),
        ] {
            store.append(&ev(n, ty, data)).unwrap();
        }
        let app = router(Hub::new(store).unwrap(), "tok".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = crate::client::Client::new(&base, "tok".into(), dir.path().join("spool"));
        let ids = |v: Vec<Event>| -> Vec<String> {
            v.into_iter().map(|e| e.id[25..].to_string()).collect()
        };
        let got = client.events_of(&["agent.down"], None).await.unwrap();
        assert_eq!(ids(got), ["1", "3"]);
        let after = ev(2, "msg.read", read()).id;
        let got = client.events_of(&["agent.down"], Some(&after)).await;
        assert_eq!(ids(got.unwrap()), ["3"]);
    }

    /// #1715: `/disk` keeps its tally: a record appended after an answer is added to the next,
    /// and no record counts twice.
    #[tokio::test]
    async fn disk_adds_what_the_log_got_since_its_last_answer() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let shared: Shared = Arc::new(Mutex::new(Hub::new(store).unwrap()));
        let app = router_shared(shared.clone(), Tokens::new("tok".into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let retired = |n: u32| {
            let e = serde_json::from_value(json!({
                "id": format!("01J0000000000000000000000{n}"), "v": 1,
                "ts": "2026-03-02T10:00:00Z",
                "actor": {"kind": "host", "id": "host:h"}, "project": "p",
                "type": "retire.result",
                "data": {"agent": "agent:h/s/a", "ok": true,
                         "text": "retired /w/a (freed 2.0 GB unshared)"}
            }))
            .unwrap();
            shared.lock().unwrap().store.append(&e).unwrap();
        };
        let disk = async || {
            http.get(format!("{base}/disk"))
                .bearer_auth("tok")
                .send()
                .await
                .unwrap()
                .json::<crate::freed::Report>()
                .await
                .unwrap()
        };
        assert_eq!(disk().await.total, 0);
        retired(1);
        assert_eq!(disk().await.total, 2_000_000_000);
        retired(2);
        let got = disk().await;
        assert_eq!((got.total, got.cleanups), (4_000_000_000, 2));
        assert_eq!(disk().await.total, 4_000_000_000);
    }

    /// #2008: `/did` keeps its tally too: a merge appended after an answer is in the next one.
    #[tokio::test]
    async fn did_adds_what_the_log_got_since_its_last_answer() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let shared: Shared = Arc::new(Mutex::new(Hub::new(store).unwrap()));
        let app = router_shared(shared.clone(), Tokens::new("tok".into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let merged = |n: u32| {
            let e = serde_json::from_value(json!({
                "id": format!("01J0000000000000000000000{n}"), "v": 1,
                "ts": "2026-03-02T10:00:00Z",
                "actor": {"kind": "host", "id": "host:h"}, "project": "p",
                "type": "pr.state", "data": {"repo": "o/r", "pr": n, "state": "merged"}
            }))
            .unwrap();
            shared.lock().unwrap().store.append(&e).unwrap();
        };
        let did = async || {
            http.get(format!("{base}/did"))
                .bearer_auth("tok")
                .send()
                .await
                .unwrap()
                .json::<crate::did::Report>()
                .await
                .unwrap()
                .prs
                .len()
        };
        assert_eq!(did().await, 0);
        merged(1);
        assert_eq!(did().await, 1);
        merged(2);
        assert_eq!(did().await, 2);
    }

    /// #2572: what the hub read at its start, no page reads again; and it goes out gzipped.
    #[tokio::test]
    async fn an_opening_after_the_start_reading_reads_no_events() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let shared: Shared = Arc::new(Mutex::new(Hub::new(store).unwrap()));
        let merged = serde_json::from_value(json!({
            "id": "01J00000000000000000000001", "v": 1, "ts": "2026-03-02T10:00:00Z",
            "actor": {"kind": "host", "id": "host:h"}, "project": "p",
            "type": "pr.state", "data": {"repo": "o/r", "pr": 1, "state": "merged"}
        }))
        .unwrap();
        shared.lock().unwrap().store.append(&merged).unwrap();
        read_tallies(shared.clone()).await;
        let read = shared.lock().unwrap().tally_reads;
        assert_eq!(read, 1, "/did counts `pr.state`, /disk does not");
        let app = router_shared(shared.clone(), Tokens::new("tok".into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for path in ["/did", "/did/field", "/disk", "/tokens"] {
            let got = reqwest::Client::new()
                .get(format!("{base}{path}"))
                .bearer_auth("tok")
                .header(header::ACCEPT_ENCODING, "gzip")
                .send()
                .await
                .unwrap();
            assert_eq!(got.headers()[header::CONTENT_ENCODING], "gzip", "{path}");
        }
        assert_eq!(shared.lock().unwrap().tally_reads, read);
    }

    /// #2725: the words of the lists come from the log, for a hub on a file and one in memory.
    #[tokio::test]
    async fn names_and_why_a_change_was_sent_back_are_read_from_the_log() {
        let dir = tempfile::tempdir().unwrap();
        for store in [
            Store::open(&dir.path().join("hub.db")).unwrap(),
            Store::memory().unwrap(),
        ] {
            let ago = |min: i64| chrono::Utc::now() - chrono::Duration::minutes(min);
            let agent = |id: &str| json!({"kind": "agent", "id": id});
            for (i, (by, ty, re, data)) in [
                ("agent:h/s/w", "ask.raised", None, json!({"question": "Which?", "options": [], "addressee": "agent:h/s/l"})),
                ("agent:h/s/l", "ask.answered", Some("01J00000000000000000000000"), json!({"answer": "This.", "msg": "01J"})),
                ("agent:h/s/l", "msg.sent", None, json!({"to": "agent:h/s/w", "kind": "CHANGES", "ref": "o/r#7", "text": "Too slow."})),
            ]
            .into_iter()
            .enumerate()
            {
                let mut v = json!({"id": format!("01J{i:023}"), "v": 1, "ts": ago(9 - i as i64),
                    "actor": agent(by), "project": "p", "type": ty, "data": data});
                if let Some(re) = re {
                    v["re"] = re.into();
                }
                store.append(&serde_json::from_value(v).unwrap()).unwrap();
            }
            let app = router(Hub::new(store).unwrap(), "tok".into());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let get = async |path: &str| {
                let got = reqwest::Client::new().get(format!("{base}{path}"));
                got.bearer_auth("tok").send().await.unwrap()
            };
            for path in ["/did/names?days=7", "/did/names?list=settled"] {
                let names: Value = get(path).await.json().await.unwrap();
                let row = &names["lists"]["settled"]["rows"][0];
                assert_eq!(
                    (&row["text"], &row["said"]),
                    (&json!("Which?"), &json!("This.")),
                    "{path}"
                );
            }
            let why: Value = get("/did/sent-back?repo=o/r&pr=7")
                .await
                .json()
                .await
                .unwrap();
            assert_eq!(
                (&why[0]["by"], &why[0]["text"]),
                (&json!("l"), &json!("Too slow."))
            );
            assert_eq!(get("/did/names?list=made_up").await.status(), 400);
        }
    }

    /// #1716: `/kept` answers what the state holds of sweeps' kept items.
    #[tokio::test]
    async fn kept_is_what_the_state_holds() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let mut hub = Hub::new(store).unwrap();
        hub.state.apply(
            &serde_json::from_value(json!({
                "id": "01J00000000000000000000001", "v": 1, "ts": "2026-03-02T10:00:00Z",
                "actor": {"kind": "host", "id": "host:h"}, "project": "p",
                "type": "sweep.kept",
                "data": {"host": "h", "path": "/w/a", "reason": "dirty", "bytes": 7}
            }))
            .unwrap(),
        );
        let app = router(hub, "tok".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let kept: Value = reqwest::Client::new()
            .get(format!("{base}/kept"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            (kept[0]["path"].as_str(), kept[0]["bytes"].as_u64()),
            (Some("/w/a"), Some(7))
        );
    }

    #[tokio::test]
    async fn kept_names_who_had_the_tree_under_the_name_it_has_now() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let mut hub = Hub::new(store).unwrap();
        let by_host = |ty: &str, data: Value| {
            let host = event::Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let body = serde_json::from_value::<Known>(json!({"type": ty, "data": data})).unwrap();
            Envelope::new(host, "p", body).into_event()
        };
        for e in [
            by_host(
                "agent.up",
                json!({"agent": "agent:h/s/up", "host": "h", "state": "working"}),
            ),
            by_host(
                "agent.usage",
                json!({"agent": "agent:h/s/up", "cwd": "/w/a"}),
            ),
            by_host(
                "sweep.kept",
                json!({"host": "h", "path": "/w/a", "reason": "dirty"}),
            ),
            by_host(
                "sweep.kept",
                json!({"host": "h", "path": "/w/b", "reason": "dirty"}),
            ),
            by_host(
                "sweep.kept",
                json!({"host": "h", "path": "/w/c", "reason": "dirty"}),
            ),
        ] {
            hub.state.apply(&e);
        }
        hub.state.worktrees.insert(
            crate::state::worktree_key("h", "/w/a"),
            serde_json::from_value(json!({"since": "2026-03-02T10:00:00Z", "state": {
                "host": "h", "path": "/w/a", "repo": "/w", "head": "a", "unpushed": 0,
                "dirty": 0, "files": [], "last_commit": "2026-03-02T10:00:00Z"}}))
            .unwrap(),
        );
        // One that was started into a tree and has since taken another name.
        let mut asked = spawn_request();
        (asked.agent, asked.host) = ("agent:h/s/old".into(), "h".into());
        asked.worktree = Some("/w/b".into());
        let spawn =
            crate::state::Spawn::requested(asked, "you".into(), "p".into(), chrono::Utc::now());
        hub.state.spawns.insert("s1".into(), spawn);
        // An older start into a tree that somebody works in since: the later one had it.
        let mut asked = spawn_request();
        (asked.agent, asked.host) = ("agent:h/s/before".into(), "h".into());
        asked.worktree = Some("/w/a".into());
        let day_ago = chrono::Utc::now() - chrono::Duration::days(1);
        let spawn = crate::state::Spawn::requested(asked, "you".into(), "p".into(), day_ago);
        hub.state.spawns.insert("s0".into(), spawn);
        // One task under a goal each, the second held under the name it had then.
        let by_you = |n: u8, task: Option<&str>, ty: &str, data: Value| {
            serde_json::from_value(json!({"id": format!("01J0000000000000000000001{n}"),
                "v": 1, "ts": "2026-03-02T10:00:00Z",
                "actor": {"kind": "human", "id": crate::event::BOARD_ACTOR},
                "project": "p", "task": task, "type": ty, "data": data}))
            .unwrap()
        };
        let mut n = 0;
        for (goal, task, agent) in [
            ("goal:one", "task:t1", "agent:h/s/up"),
            ("goal:two", "task:t2", "agent:h/s/old"),
        ] {
            for (task, ty, data) in [
                (
                    None,
                    "goal.created",
                    json!({"goal": goal, "project": "p", "text": goal}),
                ),
                (Some(task), "task.created", json!({"title": "a task"})),
                (Some(task), "task.assigned", json!({"agent": agent})),
                (Some(task), "task.goal", json!({"goal": goal})),
            ] {
                n += 1;
                hub.state.apply(&by_you(n, task, ty, data));
            }
        }
        hub.state
            .renamed
            .insert("agent:h/s/old".into(), "agent:h/s/new".into());
        let app = router(hub, "tok".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let kept: Value = reqwest::Client::new()
            .get(format!("{base}/kept"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let of = |path: &str| {
            (kept.as_array().unwrap().iter())
                .find(|k| k["path"] == path)
                .unwrap()
                .clone()
        };
        let had = |path: &str| {
            let k = of(path);
            (
                k["agent"].as_str().map(str::to_string),
                k["was"].as_str().map(str::to_string),
            )
        };
        assert_eq!(had("/w/a"), (Some("agent:h/s/up".into()), None));
        assert_eq!(
            had("/w/b"),
            (Some("agent:h/s/new".into()), Some("agent:h/s/old".into()))
        );
        assert!(of("/w/c").get("agent").is_none(), "no record, no field");
        assert_eq!(
            of("/w/a")["goal"],
            json!({"id": "goal:one", "text": "goal:one"})
        );
        assert_eq!(
            of("/w/b")["goal"],
            json!({"id": "goal:two", "text": "goal:two"})
        );
        assert!(of("/w/c").get("goal").is_none());
    }

    /// #774: `/board` carries the first paint; a write must still show on the very next read.
    #[tokio::test]
    async fn a_write_is_on_the_board_one_poll_later() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let app = router(Hub::new(store).unwrap(), "tok".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let board = |base: &str| {
            let (http, base) = (http.clone(), base.to_string());
            async move {
                http.get(format!("{base}/board"))
                    .bearer_auth("tok")
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            }
        };
        assert!(
            board(&base).await["state"]["tasks"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        let e = Envelope::new(
            agent("agent:h/s/a"),
            "p",
            Known::TaskCreated(TaskCreated {
                title: "t".into(),
                url: None,
            }),
        )
        .task("task:p/9")
        .into_event();
        let r = http
            .post(format!("{base}/events"))
            .bearer_auth("tok")
            .json(&serde_json::to_value(&e).unwrap())
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
        let board = board(&base).await;
        assert!(
            board["state"]["tasks"]
                .as_object()
                .unwrap()
                .contains_key("task:p/9"),
            "the write did not reach the next board: {}",
            board["state"]["tasks"]
        );
    }

    /// #774's tripwire: `/board` alone carries the first paint — state, findings, Inbox — and
    /// on a fleet-sized state it answers inside the budget.
    #[tokio::test]
    async fn the_board_answers_inside_the_paint_budget() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        for n in 0..600 {
            let e = Envelope::new(
                agent("agent:h/s/a"),
                "p",
                Known::TaskCreated(TaskCreated {
                    title: format!("task {n}"),
                    url: None,
                }),
            )
            .task(format!("task:p/{n}"));
            store.append(&e.into_event()).unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(Hub::new(store).unwrap(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        for round in 0..2 {
            let t = Instant::now();
            let r = http
                .get(format!("{base}/board"))
                .bearer_auth("tok")
                .send()
                .await
                .unwrap();
            assert!(r.status().is_success());
            let body = r.bytes().await.unwrap();
            assert!(
                body.len() < 300_000,
                "the first snapshot grew: {} bytes",
                body.len()
            );
            let board: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(board["state"]["tasks"].as_object().unwrap().len(), 600);
            assert!(
                t.elapsed() < Duration::from_secs(2),
                "round {round}: {:?}",
                t.elapsed()
            );
        }
    }

    pub(super) fn write_task(h: &mut Hub, task: &str, terminal_age: Option<chrono::Duration>) {
        let now = chrono::Utc::now();
        let mut created = Envelope::new(
            agent("agent:h/s/a"),
            "p",
            Known::TaskCreated(TaskCreated {
                title: task.into(),
                url: None,
            }),
        )
        .task(task);
        created.ts =
            now - terminal_age.unwrap_or_else(chrono::Duration::zero) - chrono::Duration::hours(1);
        h.submit(&serde_json::to_value(created).unwrap()).unwrap();
        if let Some(age) = terminal_age {
            let mut done = Envelope::new(
                agent("agent:h/s/a"),
                "p",
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
            )
            .task(task);
            done.ts = now - age;
            h.submit(&serde_json::to_value(done).unwrap()).unwrap();
        }
    }

    fn spawn_request() -> SpawnRequested {
        SpawnRequested {
            class: None,
            estimate: None,
            role: None,
            name: "a".into(),
            agent: "agent:h/s/a".into(),
            host: "h".into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: None,
            branch: "b".into(),
            profile: "p".into(),
            brief: "brief".into(),
            level: None,
            lead: None,
            worktree: None,
            in_place: false,
            replaces: None,
            handoff: None,
            takes_name: None,
            expect: None,
            mcp: Vec::new(),
            why: "why".into(),
        }
    }

    fn mail(h: &mut Hub, id: &str, read: bool) {
        let now = chrono::Utc::now();
        let mut m = crate::tell::Mail::sent(crate::state::Msg {
            from: "agent:h/s/a".into(),
            to: "agent:h/s/b".into(),
            kind: "INFO".into(),
            reference: "r".into(),
            text: "hello".into(),
            since: now,
        });
        if read {
            assert!(m.apply(crate::tell::MailEvent::Read {
                by: "agent:h/s/b",
                at: now,
            }));
        }
        h.state.mail.insert(id.into(), m);
    }

    async fn board_server(h: Hub) -> (String, reqwest::Client) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(h, "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, reqwest::Client::new())
    }

    /// #2093: the page reads the setting off `/board`, and an unset one is not sent.
    #[tokio::test]
    async fn the_board_says_when_the_fleet_sets_the_pane_message_field() {
        for set in [false, true] {
            let mut h = hub();
            h.pane_message_field = set;
            let (base, http) = board_server(h).await;
            let board = http.get(format!("{base}/board")).bearer_auth("tok");
            let body: Value = board.send().await.unwrap().json().await.unwrap();
            assert_eq!(body.get("pane_message_field"), set.then_some(&json!(true)));
        }
    }

    /// #2655: a page that gets no `goals` says the hub is older than goals.
    #[tokio::test]
    async fn the_board_of_a_fleet_with_no_goal_still_sends_goals() {
        let (base, http) = board_server(hub()).await;
        let board = http.get(format!("{base}/board")).bearer_auth("tok");
        let body: Value = board.send().await.unwrap().json().await.unwrap();
        assert_eq!(body["goals"]["rows"], json!([]));
        assert_eq!(body["goals"]["counts"]["goals"], 0);
    }

    #[tokio::test]
    async fn the_board_ships_only_the_views_state_and_all_tasks_on_demand() {
        let mut h = hub();
        write_task(&mut h, "task:p/open", None);
        write_task(&mut h, "task:p/recent", Some(chrono::Duration::days(2)));
        write_task(&mut h, "task:p/old", Some(chrono::Duration::days(8)));
        write_task(&mut h, "task:p/today", Some(chrono::Duration::hours(23)));
        // A card or a finding that names a task finished days ago keeps it in the one-day window.
        let named = BTreeSet::from(["task:p/recent", "task:p/old"]);
        let kept = h.state.board_window(chrono::Utc::now(), Ended::Day, &named);
        assert!(kept.tasks.contains_key("task:p/recent"));
        assert!(!kept.tasks.contains_key("task:p/old"));
        mail(&mut h, "sent", false);
        mail(&mut h, "read", true);
        h.state.spawns.insert(
            "spawn".into(),
            crate::state::Spawn::requested(
                spawn_request(),
                "agent:h/s/a".into(),
                "p".into(),
                chrono::Utc::now(),
            ),
        );
        h.state.rotations.insert(
            "agent:h/s/a".into(),
            crate::state::Rotation::Fresh {
                session: "session".into(),
                last_attempt: 0,
            },
        );
        for (who, level) in [
            ("agent:h/s/up", Level::Implementer),
            ("agent:h/s/gone", Level::Implementer),
        ] {
            let role = Envelope::new(
                agent(who),
                "p",
                Known::AgentRole(AgentRole {
                    agent: who.into(),
                    level: Some(level),
                    lead: None,
                    domain: None,
                }),
            );
            h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        }
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/up".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Working,
                pane: None,
            }),
        );
        h.submit(&serde_json::to_value(up).unwrap()).unwrap();

        let (base, http) = board_server(h).await;
        let board: Value = http
            .get(format!("{base}/board"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let state = &board["state"];
        let tasks = state["tasks"].as_object().unwrap();
        assert!(tasks.contains_key("task:p/open"), "{tasks:?}");
        assert!(tasks.contains_key("task:p/recent"), "{tasks:?}");
        assert!(!tasks.contains_key("task:p/old"), "{tasks:?}");
        assert_eq!(board["task_window"]["total"], 4);
        assert_eq!(board["task_window"]["shipped"], 3);
        assert_eq!(board["task_window"]["all"], false);
        assert!(board["task_window"].get("ended_days").is_none());
        assert!(state["mail"].get("sent").is_some(), "{}", state["mail"]);
        assert!(state["mail"].get("read").is_none(), "{}", state["mail"]);
        assert_eq!(state["spawns"], json!({}));
        // No page reads it (#2405).
        assert!(state.get("rotations").is_none());
        assert!(state["roles"].get("agent:h/s/up").is_some());
        assert!(state["roles"].get("agent:h/s/gone").is_none());

        let all: Value = http
            .get(format!("{base}/board?all=1"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tasks = all["state"]["tasks"].as_object().unwrap();
        assert_eq!(tasks.len(), 4, "{tasks:?}");
        assert!(tasks.contains_key("task:p/old"));
        assert_eq!(all["task_window"]["shipped"], 4);
        assert_eq!(all["task_window"]["all"], true);

        let day: Value = http
            .get(format!("{base}/board?ended=1d"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tasks = day["state"]["tasks"].as_object().unwrap();
        assert_eq!(
            tasks.keys().collect::<Vec<_>>(),
            ["task:p/open", "task:p/today"]
        );
        assert_eq!(day["task_window"]["ended_days"], 1);
        assert_eq!(day["task_window"]["total"], 4);
    }

    #[tokio::test]
    async fn an_unchanged_board_is_304_until_an_event_or_picture_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = hub().with_images(dir.path().join("ask-images"));
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::RootCoordinator);
        let (base, http) = board_server(h).await;
        let get = |etag: Option<&str>| {
            let (http, base, etag) = (http.clone(), base.clone(), etag.map(str::to_string));
            async move {
                let mut r = http.get(format!("{base}/board")).bearer_auth("tok");
                if let Some(etag) = etag {
                    r = r.header(header::IF_NONE_MATCH, etag);
                }
                r.send().await.unwrap()
            }
        };
        let first = get(None).await;
        assert_eq!(first.status(), StatusCode::OK);
        let etag = first.headers()[header::ETAG].to_str().unwrap().to_string();
        assert!(!first.bytes().await.unwrap().is_empty());

        let unchanged = get(Some(&etag)).await;
        assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(unchanged.headers()[header::ETAG].to_str().unwrap(), etag);
        assert_eq!(unchanged.headers()[header::VARY], "accept-encoding");
        assert!(unchanged.bytes().await.unwrap().is_empty());

        let client = crate::client::Client::new(&base, "tok".into(), dir.path().join("spool"));
        client.attach_image(&ask, PNG.to_vec()).await.unwrap();
        let pictured = get(Some(&etag)).await;
        assert_eq!(pictured.status(), StatusCode::OK);
        let pictured_etag = pictured.headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(pictured_etag, etag);

        let e = Envelope::new(
            agent("agent:h/s/a"),
            "p",
            Known::TaskCreated(TaskCreated {
                title: "t".into(),
                url: None,
            }),
        )
        .task("task:p/etag");
        let posted = http
            .post(format!("{base}/events"))
            .bearer_auth("tok")
            .json(&serde_json::to_value(e).unwrap())
            .send()
            .await
            .unwrap();
        assert!(posted.status().is_success());
        let changed = get(Some(&pictured_etag)).await;
        assert_eq!(changed.status(), StatusCode::OK);
        assert_ne!(
            changed.headers()[header::ETAG].to_str().unwrap(),
            pictured_etag
        );
    }

    /// A board server whose hub the test can still write to.
    pub(super) async fn kept_board_server() -> (Shared, String) {
        let shared: Shared = Arc::new(Mutex::new(hub()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router_shared(shared.clone(), Tokens::new("tok".into()));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (shared, base)
    }

    fn ask_board(
        base: &str,
        etag: Option<&str>,
        wait: Option<u64>,
    ) -> tokio::task::JoinHandle<reqwest::Response> {
        let wait = wait.map(|s| format!("?wait={s}")).unwrap_or_default();
        let mut r = reqwest::Client::new()
            .get(format!("{base}/board{wait}"))
            .bearer_auth("tok");
        if let Some(etag) = etag {
            r = r.header(header::IF_NONE_MATCH, etag);
        }
        tokio::spawn(async move { r.send().await.unwrap() })
    }

    async fn soon(asked: tokio::task::JoinHandle<reqwest::Response>) -> reqwest::Response {
        tokio::time::timeout(Duration::from_secs(10), asked)
            .await
            .expect("answered well before the wait is over")
            .unwrap()
    }

    fn etag_of(r: &reqwest::Response) -> String {
        r.headers()[header::ETAG].to_str().unwrap().to_string()
    }

    /// An event that changes nothing the board shows.
    fn say_nothing_new(shared: &Shared) {
        let mut hub = shared.lock().unwrap();
        hub.events += 1;
        hub.waiters.changed();
    }

    /// #1534: a request that has the board is kept until there is another, and only then.
    #[tokio::test]
    async fn a_waiting_board_is_answered_by_the_next_change_to_it() {
        let (shared, base) = kept_board_server().await;
        let first = soon(ask_board(&base, None, None)).await;
        assert_eq!(first.headers()["board-wait"], "20");
        let etag = etag_of(&first);

        say_nothing_new(&shared);
        let plain = soon(ask_board(&base, Some(&etag), None)).await;
        assert_eq!(plain.status(), StatusCode::NOT_MODIFIED, "the same body");

        let asked = ask_board(&base, Some(&etag), Some(20));
        tokio::time::sleep(Duration::from_millis(300)).await;
        say_nothing_new(&shared);
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert!(!asked.is_finished(), "nothing on the board changed");
        write_task(&mut shared.lock().unwrap(), "task:p/waited", None);
        let changed = soon(asked).await;
        assert_eq!(changed.status(), StatusCode::OK);
        assert_ne!(etag_of(&changed), etag);
        let board: Value = changed.json().await.unwrap();
        assert!(board["state"]["tasks"]["task:p/waited"].is_object());
    }

    /// A change just before the request is not slept through, and kept requests build the board
    /// at most once a second.
    #[tokio::test]
    async fn a_change_right_after_a_build_is_sent_when_the_next_one_is_due() {
        let (shared, base) = kept_board_server().await;
        let built = Instant::now();
        let etag = etag_of(&soon(ask_board(&base, None, None)).await);
        write_task(&mut shared.lock().unwrap(), "task:p/quick", None);
        let changed = soon(ask_board(&base, Some(&etag), Some(20))).await;
        assert_eq!(changed.status(), StatusCode::OK);
        assert!(
            built.elapsed() >= wait::BUILD_EVERY,
            "{:?}",
            built.elapsed()
        );
    }

    #[tokio::test]
    async fn a_wait_ends_on_time_on_a_replacement_and_is_refused_past_the_cap() {
        let (shared, base) = kept_board_server().await;
        let etag = etag_of(&soon(ask_board(&base, None, None)).await);
        let began = Instant::now();
        let over = soon(ask_board(&base, Some(&etag), Some(1))).await;
        assert_eq!(over.status(), StatusCode::NOT_MODIFIED);
        assert!(began.elapsed() >= Duration::from_secs(1));
        assert_eq!(over.headers()["board-wait"], "20");

        let places: Vec<_> = std::iter::from_fn(|| shared.lock().unwrap().waiters.keep()).collect();
        let refused = soon(ask_board(&base, Some(&etag), Some(20))).await;
        assert_eq!(refused.status(), StatusCode::NOT_MODIFIED);
        assert!(!refused.headers().contains_key("board-wait"), "so it polls");
        drop(places);

        let asked = ask_board(&base, Some(&etag), Some(20));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!asked.is_finished());
        shared.lock().unwrap().waiters.release();
        assert_eq!(soon(asked).await.status(), StatusCode::NOT_MODIFIED);
        let after = soon(ask_board(&base, Some(&etag), Some(20))).await;
        assert!(!after.headers().contains_key("board-wait"), "none is kept");
    }

    #[tokio::test]
    async fn the_board_compresses_only_when_the_client_accepts_gzip() {
        let mut h = hub();
        for n in 0..120 {
            write_task(&mut h, &format!("task:p/{n}"), None);
        }
        let (base, http) = board_server(h).await;
        let plain = http
            .get(format!("{base}/board"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap();
        assert_eq!(plain.status(), StatusCode::OK);
        assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
        let plain_len = plain.bytes().await.unwrap().len();

        let zipped = http
            .get(format!("{base}/board"))
            .bearer_auth("tok")
            .header(header::ACCEPT_ENCODING, "gzip")
            .send()
            .await
            .unwrap();
        assert_eq!(zipped.status(), StatusCode::OK);
        assert_eq!(zipped.headers()[header::CONTENT_ENCODING], "gzip");
        let zipped = zipped.bytes().await.unwrap();
        assert_eq!(&zipped[..2], &[0x1f, 0x8b]);
        assert!(
            zipped.len() * 3 < plain_len,
            "gzip {} versus plain {plain_len}",
            zipped.len()
        );
    }

    /// #1388: the hub counts from when its log took the request, whatever the asker's clock says,
    /// and both the state and the board it answers with name the merge nobody took up.
    #[tokio::test]
    async fn a_merge_no_host_takes_up_is_said_by_the_hubs_clock() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let store = Store::open(&db).unwrap();
        let asker = event::Actor {
            kind: ActorKind::Agent,
            id: "agent:mac/s/me".into(),
        };
        let request = event::MergeRequested {
            repo: "o/r".into(),
            pr: 7,
            sha: "abcdef1".into(),
            host: "box".into(),
            allow_pin_rewind: None,
            skip_review: None,
        };
        let mut e = event::Envelope::new(asker, "p", Known::MergeRequested(request));
        // The asker's clock is an hour behind.
        e.ts = chrono::Utc::now() - chrono::Duration::hours(1);
        let id = e.id.clone();
        store.bulk(&[e.into_event()]).unwrap();
        let (base, http) = board_server(Hub::new(store).unwrap()).await;
        let get = async |path: &str| {
            let r = http.get(format!("{base}{path}")).bearer_auth("tok");
            r.send().await.unwrap().json::<Value>().await.unwrap()
        };
        assert!(get("/state").await["untaken"].is_null(), "asked just now");

        let before = (chrono::Utc::now() - chrono::Duration::minutes(6)).timestamp_millis();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute("UPDATE events SET at = ?1 WHERE id = ?2", (before, &id))
            .unwrap();
        let untaken = get("/state").await["untaken"][&id].clone();
        assert!(untaken["asked_s"].as_i64().unwrap() >= 360, "{untaken}");
        assert!(
            untaken["heard_s"].is_null(),
            "no host of that name: {untaken}"
        );
        let board = get("/board").await;
        let named = (board["findings"].as_array().unwrap().iter())
            .filter(|f| f["kind"] == "untaken-merge" && f["subject"] == "o/r#7")
            .count();
        assert_eq!(named, 1, "{}", board["findings"]);
    }

    /// #1664: `/state` compresses for a client that asks, and is the same state.
    #[tokio::test]
    async fn the_state_compresses_only_when_the_client_accepts_gzip() {
        let mut h = hub();
        for n in 0..120 {
            write_task(&mut h, &format!("task:p/{n}"), None);
        }
        let (base, http) = board_server(h).await;
        let get = || http.get(format!("{base}/state")).bearer_auth("tok");
        let plain = get().send().await.unwrap();
        assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
        let plain = plain.bytes().await.unwrap();

        let get = get().header(header::ACCEPT_ENCODING, "gzip");
        let zipped = get.send().await.unwrap();
        assert_eq!(zipped.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(zipped.headers()[header::CONTENT_TYPE], "application/json");
        let zipped = zipped.bytes().await.unwrap();
        assert!(zipped.len() * 3 < plain.len(), "{}", zipped.len());
        let read: Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(&zipped[..])).unwrap();
        assert_eq!(read, serde_json::from_slice::<Value>(&plain).unwrap());
    }

    /// #849: gzip and plain share one validator, so it is weak; `If-None-Match` still uses
    /// the weak comparison a conditional GET spells.
    #[test]
    fn board_etags_are_weak_and_compare_weakly() {
        let etag = content_etag(b"{}");
        assert!(etag.starts_with("W/\""), "{etag}");
        let strong = etag.strip_prefix("W/").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&etag).unwrap());
        assert!(if_none_match(&headers, &etag));
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(strong).unwrap(),
        );
        assert!(if_none_match(&headers, &etag));
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(if_none_match(&headers, &etag));
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("W/\"other\""),
        );
        assert!(!if_none_match(&headers, &etag));
    }

    /// #849: without separators, `ab` + `c` and `a` + `bc` hash to one picture listing.
    #[test]
    fn board_picture_hashes_separate_the_ask_from_its_names() {
        let one = BTreeMap::from([("ab".to_string(), vec!["c.png".to_string()])]);
        let other = BTreeMap::from([("a".to_string(), vec!["bc.png".to_string()])]);
        assert_ne!(
            board_key(7, Ended::Week, "start", 8, 9, &one),
            board_key(7, Ended::Week, "start", 8, 9, &other)
        );
    }

    /// Run JavaScript in Node. GitHub's runners carry Node; a contributor's machine may not,
    /// so only CI treats its absence as a failure.
    fn run_board_js(script: &str) -> Option<String> {
        let out = match std::process::Command::new("node")
            .arg("-e")
            .arg(script)
            .output()
        {
            Ok(out) => out,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                assert!(
                    std::env::var_os("CI").is_none(),
                    "the board behaviour test needs node on CI"
                );
                eprintln!("skipping the board behaviour test: node is not installed");
                return None;
            }
            Err(e) => panic!("run node: {e}"),
        };
        assert!(
            out.status.success(),
            "node failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(String::from_utf8(out.stdout).unwrap())
    }

    /// #1239 item 2: every finding kind `doctor` emits has a row in `FINDING_PLAIN`; only what a
    /// person must act on now is red (a busy host, `host`, and a shared file, `duplicate`, are
    /// not); an unknown kind promises nothing.
    #[test]
    fn every_finding_kind_says_who_handles_it_and_only_a_persons_job_is_red() {
        // The kinds, read from where they are made: `finding("<kind>"` and `kind: "<kind>"`,
        // in every file of src/, so a new maker is read too (#2823).
        let mut kinds = std::collections::BTreeSet::new();
        let mut dirs = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut sources = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|x| x == "rs") && !path.ends_with("tests.rs")
                {
                    let src = std::fs::read_to_string(path).unwrap();
                    let code = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
                    sources.push(code.to_string());
                }
            }
        }
        for src in &sources {
            for (at, _) in src.match_indices("finding(") {
                let rest = src[at + "finding(".len()..].trim_start();
                if let Some(r) = rest.strip_prefix('"') {
                    kinds.insert(r.split('"').next().unwrap().to_string());
                }
            }
            for (at, _) in src.match_indices("Finding {") {
                let r = src[at + "Finding {".len()..].trim_start();
                if let Some(r) = r.strip_prefix("kind: \"") {
                    kinds.insert(r.split('"').next().unwrap().to_string());
                }
            }
        }
        kinds.insert("bug".into());
        kinds.retain(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '-'));
        assert!(
            kinds.len() > 30 && kinds.contains("host") && kinds.contains("orphan-pr"),
            "{kinds:?}"
        );
        let kinds: Vec<&String> = kinds.iter().collect();
        let page = include_str!("../web/src/findings.ts");
        let table = &page[page.find("export const FINDING_PLAIN").unwrap()..];
        let table = &table[table.find(" = {").unwrap()..table.find("\n};\n").unwrap() + 3];
        let only_you = serde_json::to_string(&crate::doctor::ONLY_YOU).unwrap();
        let harness = format!(
            r#"
const assert = (ok, name) => {{ if (!ok) throw new Error(name); }};
const missing = {kinds:?}.filter(k => !FINDING_PLAIN[k]);
assert(!missing.length, "no plain words for: " + missing.join(", "));
const extra = Object.keys(FINDING_PLAIN).filter(k => !{kinds:?}.includes(k));
assert(!extra.length, "rows for kinds doctor never emits: " + extra.join(", "));
const you = k => !!FINDING_PLAIN[k][2], next = k => FINDING_PLAIN[k][1];
assert(!you("host") && /spawns go to other hosts/.test(next("host")), "a busy host is the fleet's");
assert(!you("duplicate") && !you("hung") && !you("hog"), "the fleet's own");
assert(/restarts nothing/.test(next("hung")), "hung: the host restarts nothing");
assert(/only when every member is a proven orphan/.test(next("hog")), "hog: only proven orphans");
assert(you("bug") && you("rotate"), "these need a person");
const rows = Object.keys(FINDING_PLAIN).filter(you).map(k => [k, next(k)]);
const same = JSON.stringify(rows.sort()) === JSON.stringify({only_you}.sort());
assert(same, "the kinds only a person can fix, or their words, differ from doctor::ONLY_YOU");
console.log("ok");
"#
        );
        let script = format!("const FINDING_PLAIN{table}\n{harness}");
        if let Some(stdout) = run_board_js(&script) {
            assert_eq!(stdout.trim(), "ok");
        }
    }

    /// #842: the projection is a data test, not a source grep: every state field the board page
    /// reads keeps the row the views render, while only the documented filters apply.
    #[test]
    fn the_board_projection_keeps_every_field_the_page_reads() {
        let now = chrono::Utc::now();
        let mut h = hub();
        h.state.agents.insert(
            "agent:h/s/up".into(),
            crate::state::Agent {
                bg_job: false,
                host: "h".into(),
                kind: Some("claude".into()),
                pane: Some("1".into()),
                state: AgentState::Working,
                since: now,
                worked: Some(now),
                finished: None,
                usage: None,
                session: "up".into(),
                life: "up".into(),
            },
        );
        h.state.agents.insert_away("agent:h/s/down".into(), now);
        h.state.hosts.insert(
            "h".into(),
            crate::state::Host {
                session: String::new(),
                with_cleanup: Vec::new(),
                rotate_refused: Vec::new(),
                disk_free: 1,
                disk_total: 2,
                agents: 1,
                machine: None,
                disk: None,
                repos: vec!["o/r".into()],
                mux_down: None,
                away: None,
                no_check: None,
                claude_untrusted: None,
                commit: Some("abc".into()),
                behind_since: None,
                held: None,
                renames: true,
                succeeds: true,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: Some(now),
                programs: Vec::new(),
            },
        );
        let role = |level| crate::state::Role {
            level,
            lead: None,
            domain: None,
            by: "agent:h/s/up".into(),
            since: now,
        };
        h.state
            .roles
            .insert("agent:h/s/up".into(), role(Level::Implementer));
        h.state
            .roles
            .insert("agent:h/s/a".into(), role(Level::Implementer));
        h.state
            .roles
            .insert("agent:h/s/invisible".into(), role(Level::Implementer));
        h.state.quotas.insert(
            "h:claude".into(),
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "5h".into(),
                    used_pct: 25.0,
                    resets_at: Some(now),
                }],
                plan: Some("plan".into()),
                exhausted: false,
                read_at: now,
                ts: now,
                exhausted_since: None,
            },
        );
        write_task(&mut h, "task:p/open", None);
        write_task(&mut h, "task:p/recent", Some(chrono::Duration::days(2)));
        write_task(&mut h, "task:p/old", Some(chrono::Duration::days(8)));
        let assigned = Envelope::new(
            agent("agent:h/s/a"),
            "p",
            Known::TaskAssigned(TaskAssigned {
                agent: "agent:h/s/a".into(),
                lead: None,
                expect: None,
            }),
        )
        .task("task:p/open");
        h.submit(&serde_json::to_value(assigned).unwrap()).unwrap();
        h.state.blockers.insert(
            "blocker".into(),
            crate::state::Blocker {
                agent: None,
                task: Some("task:p/open".into()),
                what: "wait".into(),
                owner: Some("agent:h/s/up".into()),
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
                by: "agent:h/s/up".into(),
                since: now,
                woken: None,
            },
        );
        h.state.asks.insert(
            "ask".into(),
            crate::state::AskState::Open(crate::state::Ask {
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                project: "p".into(),
                task: Some("task:p/open".into()),
                by: "agent:h/s/up".into(),
                question: "proceed?".into(),
                options: vec!["yes".into()],
                recommendation: None,
                context: None,
                cause: None,
                reminder: Default::default(),
                since: now,
            }),
        );
        mail(&mut h, "sent", false);
        mail(&mut h, "read", true);
        let tree = WorktreeState {
            host: "h".into(),
            path: "/wt".into(),
            repo: "o/r".into(),
            branch: Some("b".into()),
            head: "abc".into(),
            unpushed: 1,
            dirty: 2,
            dirty_submodules: 0,
            files: vec!["f".into()],
            last_commit: now,
            in_main: false,
            herdr: true,
        };
        h.state.worktrees.insert(
            "h:/wt".into(),
            crate::state::Worktree {
                state: tree.clone(),
                since: now,
                orphaned: None,
            },
        );
        h.state.worktree_procs.insert(
            "h:/wt".into(),
            crate::state::Procs {
                procs: WorktreeProcs {
                    host: "h".into(),
                    path: "/wt".into(),
                    procs: 1,
                    rss_kb: 2,
                    cpu_pct: 3,
                    names: vec!["server".into()],
                    pids: vec![4],
                    orphaned: false,
                    read_at: Some(now),
                },
                ts: now,
            },
        );
        h.state.resources.insert(
            "h:sim".into(),
            crate::state::Resource {
                host: "h".into(),
                resource: "sim".into(),
                holder: Some(crate::state::Hold {
                    agent: None,
                    pid: 4,
                    started: Some(now),
                    cwd: Some("/wt".into()),
                    scope: Some("agent:h/s/up".into()),
                    since: now,
                }),
                waiting: Vec::new(),
            },
        );
        h.state.limits.insert(
            "h:sims".into(),
            ResourceLimit {
                host: "h".into(),
                name: "sims".into(),
                resources: vec!["sim".into()],
                max: 1,
                until: None,
            },
        );
        let request = SpawnQueued {
            target: "o/r#1".into(),
            args: vec!["o/r#1".into()],
            host: "h".into(),
            dir: "/repo".into(),
            reason: "busy".into(),
        };
        h.state.queued.insert(
            "queued-open".into(),
            crate::queued::Queued {
                request: request.clone(),
                by: "agent:h/s/up".into(),
                project: "p".into(),
                since: now,
                phase: crate::queued::Phase::Waiting { tries: 0 },
                tell_sent: false,
            },
        );
        h.state.queued.insert(
            "queued-left".into(),
            crate::queued::Queued {
                request,
                by: "agent:h/s/up".into(),
                project: "p".into(),
                since: now,
                phase: crate::queued::Phase::Left {
                    outcome: Unqueued::Started,
                    spawn: Some("spawn".into()),
                    detail: String::new(),
                    told: true,
                    at: now,
                },
                tell_sent: true,
            },
        );
        h.state.episodes.insert(
            "agent:h/s/up".into(),
            crate::state::Stop {
                cause: crate::state::EpisodeCause::Waiting,
                detail: "idle".into(),
                program: None,
                recorded: true,
                since: now,
                session: "up".into(),
            },
        );
        h.state.episodes.insert(
            "agent:h/s/down".into(),
            crate::state::Stop {
                cause: crate::state::EpisodeCause::Waiting,
                detail: "gone".into(),
                program: None,
                recorded: true,
                since: now,
                session: "down".into(),
            },
        );

        let p = h.state.board_projection(now, false);
        assert_eq!(p.hosts, h.state.hosts);
        assert!(p.agents.contains_key("agent:h/s/up"));
        assert!(!p.agents.contains_key("agent:h/s/down"));
        assert!(p.roles.contains_key("agent:h/s/up"));
        assert!(p.roles.contains_key("agent:h/s/a"));
        assert!(!p.roles.contains_key("agent:h/s/invisible"));
        assert_eq!(p.quotas, h.state.quotas);
        assert!(p.tasks.contains_key("task:p/open"));
        assert!(p.tasks.contains_key("task:p/recent"));
        assert!(!p.tasks.contains_key("task:p/old"));
        assert_eq!(p.blockers, h.state.blockers);
        assert!(p.asks.contains_key("ask"));
        assert!(p.mail.contains_key("sent"));
        assert!(!p.mail.contains_key("read"));
        assert_eq!(p.worktrees, h.state.worktrees);
        assert_eq!(p.worktree_procs, h.state.worktree_procs);
        assert_eq!(p.resources, h.state.resources);
        assert_eq!(p.limits, h.state.limits);
        assert!(p.queued.contains_key("queued-open"));
        assert!(!p.queued.contains_key("queued-left"));
        assert!(p.episodes.contains_key("agent:h/s/up"));
        assert!(!p.episodes.contains_key("agent:h/s/down"));

        let board = super::board_json(&h, Ended::Week, now).ok().unwrap();
        let board: Value = serde_json::from_slice(&board).unwrap();
        super::board_fields::tests::all_listed(&board);
    }

    fn agent(id: &str) -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        }
    }

    /// Declares `who` at `level`, then has it raise a 3-option ask; returns the ask's id.
    fn lead_asks(h: &mut Hub, who: &str, level: Level) -> String {
        let role = Envelope::new(
            agent(who),
            "p",
            Known::AgentRole(AgentRole {
                agent: who.into(),
                level: Some(level),
                lead: None,
                domain: None,
            }),
        );
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        let ask = Envelope::new(
            agent(who),
            "p",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "which one?".into(),
                options: vec!["a".into(), "b".into(), "c".into()],
                recommendation: None,
                context: None,
                cause: None,
            }),
        )
        .task("task:p/1");
        let id = ask.id.clone();
        h.submit(&serde_json::to_value(ask).unwrap()).unwrap();
        id
    }

    /// A host's escalation of a stall, as the host writes it.
    fn host_escalates(h: &mut Hub) -> String {
        let actor = event::Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let ask = Envelope::new(
            actor,
            "p",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                question: "who signs in?".into(),
                options: vec!["done".into()],
                recommendation: None,
                context: None,
                cause: Some("quota:x@h".into()),
            }),
        );
        let id = ask.id.clone();
        h.submit(&serde_json::to_value(ask).unwrap()).unwrap();
        id
    }

    /// (to, kind, text) of the tells about `ask`, oldest first.
    fn told(h: &Hub, ask: &str) -> Vec<(String, String, String)> {
        let msgs = h.state.msgs();
        let mut m: Vec<_> = msgs.iter().filter(|(_, m)| m.reference == ask).collect();
        m.sort_by_key(|(id, _)| (*id).clone());
        m.into_iter()
            .map(|(_, m)| (m.to.clone(), m.kind.clone(), m.text.clone()))
            .collect()
    }

    /// #1758: an answer to a host's escalation posted on the board goes to the coordinator,
    /// with the host and the question; with none up it is kept, shown and not refused.
    #[tokio::test]
    async fn a_hosts_escalation_is_answered_to_the_coordinator() {
        let shared: Shared = Arc::new(Mutex::new(hub()));
        let ask = host_escalates(&mut shared.lock().unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router_shared(shared.clone(), Tokens::new("shared".into()));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let to = |path: &str, body: Value| {
            reqwest::Client::new()
                .post(format!("{base}/board/{path}"))
                .bearer_auth("shared")
                .json(&body)
                .send()
        };
        let post = |body: Value| to("answer", body);
        // Held, taken back: nothing is told.
        let body = json!({ "ask": ask, "answer": "done", "hold": true, "press": "p1" });
        let res = post(body).await.unwrap();
        assert_eq!(res.status(), 200);
        let kept: Value = res.json().await.unwrap();
        let body = json!({ "ask": ask, "held": kept["held"] });
        assert_eq!(to("undo", body).await.unwrap().status(), 200);
        assert!(told(&shared.lock().unwrap(), &ask).is_empty());
        let res = post(json!({ "ask": ask, "answer": "done" })).await.unwrap();
        assert_eq!(res.status(), 200, "{:?}", res.text().await);
        let res = post(json!({ "ask": ask, "answer": "no, wait", "replaces": "done" }))
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "a change");

        let mut h = shared.lock().unwrap();
        let tells = told(&h, &ask);
        assert_eq!(tells.len(), 2);
        for (to, kind, text) in &tells {
            assert_eq!((to.as_str(), kind.as_str()), ("coordinator", "ANSWER"));
            assert!(
                text.contains("host h;") && text.contains("who signs in?"),
                "{text}"
            );
        }
        assert!(
            tells[1].2.starts_with("no, wait (replaces: done)"),
            "{tells:?}"
        );
        let card = h.state.inbox().into_iter().find(|i| i.id == ask).unwrap();
        assert_eq!(
            card.answer.unwrap().acked,
            None,
            "no coordinator is up: shown"
        );
        assert_eq!(card.holder.as_deref(), Some("coordinator"));
        // Nobody stands above the coordinator, so it is not handed on, up or not.
        let _ = lead_asks(&mut h, "agent:h/s/root", Level::RootCoordinator);
        h.hand_on(chrono::Utc::now() + chrono::Duration::minutes(10));
        assert_eq!(told(&h, &ask).len(), 2);
    }

    /// #3260: what a person types on the card of a refused coordinator is its next message.
    #[test]
    fn words_on_the_card_of_a_refusal_are_told_to_the_coordinator() {
        let mut h = hub();
        let ask = host_escalates(&mut h);
        h.answer(&ask, "try again", false, None).unwrap();
        let tells = told(&h, &ask);
        assert_eq!(tells.len(), 1);
        let (to, kind, text) = &tells[0];
        assert_eq!((to.as_str(), kind.as_str()), ("coordinator", "ANSWER"));
        assert!(text.starts_with("try again ["), "{text}");
        assert_eq!(h.state.pending_for(event::COORDINATOR).0, 1);
    }

    /// #2968: a person who types "Delete" on the one card about the old worktrees is told that
    /// nothing went. The tell is written with the answer, once, and waits for a coordinator.
    #[test]
    fn own_words_on_the_old_worktrees_card_wait_for_the_coordinator_and_say_nothing_went() {
        use crate::old_trees::{Tree, options};
        let mut h = hub();
        let tree = Tree {
            path: "/w/shop-login".into(),
            real: "/w/shop-login".into(),
            repo: "/co".into(),
            made: chrono::Utc::now(),
            tip: "a".into(),
            script: None,
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let card = Known::AskRaised(crate::leftovers::old::card(
            &crate::old_trees::About::Start,
            "h",
            &[tree],
        ));
        let card = Envelope::new(host, "p", card);
        let ask = card.id.clone();
        let raw = serde_json::to_value(&card).unwrap();
        h.submit(&raw).unwrap();
        h.answer(&ask, "Delete", false, None).unwrap();
        let tells = told(&h, &ask);
        assert_eq!(tells.len(), 1);
        let (to, _, text) = &tells[0];
        assert_eq!(to, "coordinator");
        assert!(text.starts_with("Delete ["), "{text}");
        assert!(
            text.contains("NOTHING WAS DELETED") && text.contains("/w/shop-login"),
            "{text}"
        );
        // Nobody is up yet: it waits, and is there for the one who comes.
        let waits = |h: &Hub| h.state.pending_for(event::COORDINATOR).0;
        assert_eq!(waits(&h), 1);
        let _ = lead_asks(&mut h, "agent:h/s/root", Level::RootCoordinator);
        assert_eq!(waits(&h), 1);
        // The same answer again is the same; the option itself, by Change, is the yes.
        assert!(h.answer(&ask, "Delete", false, None).unwrap().duplicate);
        assert_eq!(told(&h, &ask).len(), 1);
        let [_, delete] = options(1);
        h.answer(&ask, &delete, false, Some("Delete")).unwrap();
        assert!(told(&h, &ask)[1].2.contains("those still to be looked at"));
        // Keep, and then own words: some may have gone by the Delete before.
        let [keep, _] = options(1);
        h.answer(&ask, &keep, false, Some(&delete)).unwrap();
        h.answer(&ask, "stop it", false, Some(&keep)).unwrap();
        for (_, _, text) in &told(&h, &ask)[2..] {
            assert!(
                text.contains("what an earlier Delete removed is gone")
                    && !text.contains("NOTHING WAS DELETED"),
                "{text}"
            );
        }
        assert_eq!(told(&h, &ask).len(), 4);
    }

    /// #1758: a held answer to a host's escalation can be taken back, and is sent otherwise.
    #[test]
    fn a_held_answer_to_a_hosts_escalation_is_undone_or_sent() {
        let (mut h, t0) = (hub(), chrono::Utc::now());
        let ask = host_escalates(&mut h);
        let id = held(&h.hold(&ask, "done", false, None, "p1", t0).unwrap());
        h.undo(&ask, &id, t0).unwrap();
        assert!(h.state.asks[&ask].open().is_some());
        assert!(told(&h, &ask).is_empty());
        h.hold(&ask, "done", true, None, "p2", t0).unwrap();
        assert!(h.send_due(t0 + secs(5)));
        let tells = told(&h, &ask);
        assert_eq!(tells.len(), 1);
        assert_eq!(
            (tells[0].0.as_str(), tells[0].1.as_str()),
            ("coordinator", "APPROVED")
        );
    }

    #[test]
    fn a_board_answer_reaches_the_lead_and_the_ack_flips_it() {
        let mut h = hub();
        let lead = "agent:h/s/lead";
        let ask = lead_asks(&mut h, lead, Level::DomainLead);
        assert_eq!(h.state.inbox().len(), 1);

        h.answer(&ask, "b", false, None).unwrap();
        assert!(h.state.asks[&ask].open().is_none());
        let msgs = h.state.msgs();
        let (mid, m) = msgs.iter().next().expect("a doorbell is queued");
        assert_eq!(
            (m.to.as_str(), m.kind.as_str(), m.text.as_str()),
            (lead, "ANSWER", "b")
        );
        assert_eq!(m.reference, ask);
        let answered = h.state.asks[&ask].answered().unwrap();
        assert_eq!(answered.msg, *mid);
        assert_eq!(answered.acked, None, "sent");

        let ack = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::MsgDelivered(MsgDelivered {
                to: lead.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: None,
                ack: false,
                session: None,
                taken: false,
            }),
        )
        .re(mid.clone());
        h.submit(&serde_json::to_value(ack).unwrap()).unwrap();
        assert!(
            h.state.asks[&ask].answered().unwrap().acked.is_some(),
            "acked"
        );
        // Both board events are in the log, with a human actor on the answer.
        let log = h.store.after(None, 100).unwrap();
        assert!(log.iter().any(|e| e.actor.kind == ActorKind::Human
            && matches!(&e.body, Body::Known(Known::AskAnswered(_)))));
    }

    #[test]
    fn answering_again_replaces_the_answer_and_says_so_in_the_tell() {
        let mut h = hub();
        let lead = "agent:h/s/lead";
        let ask = lead_asks(&mut h, lead, Level::DomainLead);
        h.answer(&ask, "b", false, None).unwrap();
        h.answer(&ask, "c", false, Some("b")).unwrap();
        let a = h.state.asks[&ask].answered().unwrap();
        assert_eq!((a.answer.as_str(), a.acked), ("c", None));
        let msgs = h.state.msgs();
        assert_eq!(msgs.len(), 2, "one tell per answer");
        let m = msgs[&a.msg];
        assert_eq!(
            (m.to.as_str(), m.kind.as_str(), m.text.as_str()),
            (lead, "ANSWER", "c (replaces: b)")
        );
        assert_eq!(m.reference, ask);
    }

    #[test]
    fn posting_the_held_answer_again_is_a_duplicate_and_sends_no_tell() {
        let mut h = hub();
        let lead = "agent:h/s/lead";
        let ask = lead_asks(&mut h, lead, Level::DomainLead);
        h.answer(&ask, "b", false, None).unwrap();
        let first = h.state.asks[&ask].answered().unwrap();
        let (msg, at) = (first.msg.clone(), first.at);
        let dup = h.answer(&ask, "b", false, Some("b")).unwrap();
        assert!(dup.duplicate);
        assert_eq!(dup.id, msg, "the held tell's id");
        let a = h.state.asks[&ask].answered().unwrap();
        assert_eq!((a.msg.as_str(), a.at), (msg.as_str(), at), "nothing moved");
        assert_eq!(h.state.msgs().len(), 1, "no second tell");
        // The same answer with the approval bit flipped is a replacement, not a duplicate.
        assert!(matches!(
            h.answer(&ask, "b", true, Some("b")),
            Ok(Accepted {
                duplicate: false,
                ..
            })
        ));
    }

    #[test]
    fn a_re_answer_must_name_the_answer_the_card_held() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        h.answer(&ask, "b", false, None).unwrap();
        for replaces in [None, Some("a")] {
            assert!(
                matches!(
                    h.answer(&ask, "c", false, replaces),
                    Err(Reject::Conflict(_))
                ),
                "{replaces:?}"
            );
            assert_eq!(h.state.asks[&ask].answered().unwrap().answer, "b");
            assert_eq!(h.state.msgs().len(), 1);
        }
        h.answer(&ask, "c", false, Some("b")).unwrap();
        assert_eq!(h.state.asks[&ask].answered().unwrap().answer, "c");
    }

    #[test]
    fn a_withdrawn_ask_refuses_an_answer() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        withdraw(&mut h, "agent:h/s/lead", &ask).unwrap();
        assert!(matches!(
            h.answer(&ask, "a", false, None),
            Err(Reject::BadRequest(_))
        ));
        assert!(h.state.msgs().is_empty());
    }

    #[test]
    fn a_plain_re_answer_drops_the_approval() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        h.answer(&ask, "yes", true, None).unwrap();
        h.answer(&ask, "reconsidered", false, Some("yes")).unwrap();
        let a = h.state.asks[&ask].answered().unwrap();
        assert_eq!((a.approve, a.approves.as_deref()), (false, None));
        let m = &h.state.msgs()[&a.msg];
        assert_eq!(m.kind, "ANSWER");
    }

    #[test]
    fn approve_is_explicit_and_records_what_it_applies_to() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::RootCoordinator);
        h.answer(&ask, "yes", true, None).unwrap();
        let a = h.state.asks[&ask].answered().unwrap();
        assert!(a.approve);
        assert_eq!(a.approves.as_deref(), Some("which one?"));
        let msgs = h.state.msgs();
        let m = msgs.values().next().unwrap();
        assert_eq!(m.kind, "APPROVED");
    }

    #[test]
    fn the_operator_answers_an_implementer_once_and_its_lead_is_told() {
        let mut h = hub();
        let lead = "agent:h/s/lead";
        let ask = lead_asks(&mut h, "agent:h/s/impl", Level::Implementer);
        // The role as `lead_asks` declared it has no lead; give it one.
        let role = Envelope::new(
            agent("agent:h/s/impl"),
            "p",
            Known::AgentRole(AgentRole {
                agent: "agent:h/s/impl".into(),
                level: Some(Level::Implementer),
                lead: Some(lead.into()),
                domain: None,
            }),
        );
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        assert_eq!(h.state.inbox().len(), 1);
        h.answer(&ask, "a", false, None).unwrap();
        let sent: Vec<_> = h
            .state
            .msgs()
            .values()
            .map(|m| (m.to.clone(), m.kind.clone()))
            .collect();
        assert!(
            sent.contains(&("agent:h/s/impl".into(), "ANSWER".into())),
            "{sent:?}"
        );
        assert!(sent.contains(&(lead.into(), "FYI".into())), "{sent:?}");
        // A repeat is a duplicate; a different second answer is refused, even naming the held one.
        assert!(h.answer(&ask, "a", false, None).unwrap().duplicate);
        assert!(matches!(
            h.answer(&ask, "b", false, Some("a")),
            Err(Reject::Conflict(_))
        ));
        assert_eq!(h.state.msgs().len(), 2);

        // No declared role: still its lead's.
        let ghost = Envelope::new(
            agent("agent:h/s/ghost"),
            "p",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "q".into(),
                options: vec![],
                recommendation: None,
                context: None,
                cause: None,
            }),
        )
        .task("task:p/2");
        let gid = ghost.id.clone();
        h.submit(&serde_json::to_value(ghost).unwrap()).unwrap();
        // No coordinator is up: its question is the person's, and they may answer it (#2714).
        h.answer(&gid, "a", false, None).unwrap();
    }

    #[test]
    fn a_leads_ask_still_takes_a_re_answer() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::ImplementationLead);
        assert!(matches!(
            h.answer(&ask, "  ", false, None),
            Err(Reject::BadRequest(_))
        ));
        assert!(matches!(
            h.answer("nope", "a", false, None),
            Err(Reject::BadRequest(_))
        ));
        h.answer(&ask, "a", false, None).unwrap();
        // A second answer is a re-answer, not a conflict — when it names the held one.
        h.answer(&ask, "b", false, Some("a")).unwrap();
        assert_eq!(h.state.asks[&ask].answered().unwrap().answer, "b");
    }

    /// #1750: the hub takes an agent's `ask.answered` only for a question that is for it: never
    /// one for the operator, and never a card that passes a question on.
    #[test]
    fn an_agent_never_answers_for_the_operator() {
        let mut h = hub();
        let (lead, worker) = ("agent:h/s/lead", "agent:h/s/worker");
        let post = |h: &mut Hub, who: &str, body: Known, re: Option<&str>| {
            let mut e = Envelope::new(agent(who), "p", body).task("task:p/1");
            e.re = re.map(Into::into);
            let id = e.id.clone();
            h.submit(&serde_json::to_value(e).unwrap()).map(|_| id)
        };
        let ask = |to: Option<&str>, passes: Vec<String>| {
            Known::AskRaised(AskRaised {
                passes,
                merge_yes: None,
                builds: None,
                addressee: to.map(Into::into),
                ..serde_json::from_value(serde_json::json!({ "question": "q" })).unwrap()
            })
        };
        let answer = || {
            Known::AskAnswered(event::AskAnswered {
                said: None,
                rule: None,
                why: None,
                avoidable: None,
                answer: "a".into(),
                approve: false,
                approves: None,
                msg: ulid::Ulid::new().to_string(),
            })
        };
        let for_operator = post(&mut h, worker, ask(None, vec![]), None).unwrap();
        let for_lead = post(&mut h, worker, ask(Some(lead), vec![]), None).unwrap();
        for who in [lead, worker] {
            assert!(matches!(
                post(&mut h, who, answer(), Some(&for_operator)),
                Err(Reject::Forbidden(_))
            ));
        }
        assert!(matches!(
            post(&mut h, worker, answer(), Some(&for_lead)),
            Err(Reject::Forbidden(_))
        ));
        let card = post(&mut h, lead, ask(None, vec![for_lead.clone()]), None).unwrap();
        assert!(matches!(
            post(&mut h, lead, answer(), Some(&card)),
            Err(Reject::Forbidden(_))
        ));
        assert!(matches!(
            post(&mut h, lead, answer(), Some(&for_lead)),
            Err(Reject::Conflict(_))
        ));
        // One card for each question.
        assert!(matches!(
            post(&mut h, lead, ask(None, vec![for_lead.clone()]), None),
            Err(Reject::Conflict(_))
        ));
        let other = post(&mut h, worker, ask(Some(lead), vec![]), None).unwrap();
        post(&mut h, lead, answer(), Some(&other)).unwrap();
        assert_eq!(
            h.state.asks[&other].answered().unwrap().by.as_deref(),
            Some(lead)
        );
    }

    /// #1750: an implementer's question, a lead's card that passes it on, and what reaches the
    /// implementer: the operator's answer in the card's transaction, across a hub restart, a
    /// changed answer, and an answer given in chat.
    #[test]
    fn a_cards_answer_reaches_the_questions_it_passes_on() {
        let (lead, worker) = ("agent:h/s/lead", "agent:h/s/worker");
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let open = || Hub::new(Store::open(&db).unwrap()).unwrap();
        let mut h = open();
        let post = |h: &mut Hub, who: &str, body: Known, re: Option<&str>| {
            let mut e = Envelope::new(agent(who), "p", body).task("task:p/1");
            e.re = re.map(Into::into);
            let id = e.id.clone();
            h.submit(&serde_json::to_value(e).unwrap()).map(|_| id)
        };
        let ask = |to: Option<&str>, passes: Vec<String>| {
            Known::AskRaised(AskRaised {
                passes,
                merge_yes: None,
                builds: None,
                addressee: to.map(Into::into),
                ..serde_json::from_value(serde_json::json!({ "question": "q" })).unwrap()
            })
        };
        post(
            &mut h,
            lead,
            Known::AgentRole(AgentRole {
                agent: lead.into(),
                level: Some(Level::DomainLead),
                lead: None,
                domain: None,
            }),
            None,
        )
        .unwrap();
        let q = post(&mut h, worker, ask(Some(lead), vec![]), None).unwrap();
        let card = post(&mut h, lead, ask(None, vec![q.clone()]), None).unwrap();
        let told = |h: &Hub, q: &str| {
            let mut tells: Vec<_> = h
                .state
                .mail
                .values()
                .filter(|m| m.msg.to == worker && m.msg.reference == q)
                .map(|m| (m.msg.since, m.msg.text.clone()))
                .collect();
            tells.sort();
            tells.into_iter().map(|t| t.1).collect::<Vec<_>>()
        };
        let now = chrono::Utc::now();
        h.hold(&card, "a", false, None, "press", now).unwrap();
        drop(h);
        let mut h = open();
        h.send_due(now + HOLD);
        assert_eq!(h.state.asks[&q].answered().unwrap().answer, "a");
        assert_eq!(told(&h, &q).len(), 1);
        h.answer(&card, "b", false, Some("a")).unwrap();
        assert_eq!(h.state.asks[&q].answered().unwrap().answer, "b");
        assert!(told(&h, &q).iter().any(|t| t.contains("(replaces: a)")));

        let q = post(&mut h, worker, ask(Some(lead), vec![]), None).unwrap();
        let card = post(&mut h, lead, ask(None, vec![q.clone()]), None).unwrap();
        let chat = Known::AskWithdrawn(AskWithdrawn {
            answer: Some("do it".into()),
            reason: "answered in chat".into(),
            standing: None,
            quoted: None,
        });
        post(&mut h, lead, chat, Some(&card)).unwrap();
        assert_eq!(
            h.state.asks[&q].withdrawal().unwrap().answer.as_deref(),
            Some("do it")
        );
        assert!(told(&h, &q)[0].contains("do it"));

        // The lead's own answer reaches the asker as the lead's.
        let q = post(&mut h, worker, ask(Some(lead), vec![]), None).unwrap();
        let answer = Known::AskAnswered(event::AskAnswered {
            said: None,
            rule: None,
            why: None,
            avoidable: None,
            answer: "yes".into(),
            approve: false,
            approves: None,
            msg: ulid::Ulid::new().to_string(),
        });
        post(&mut h, lead, answer, Some(&q)).unwrap();
        assert!(told(&h, &q)[0].contains("(your lead, not the operator)"));
    }

    /// #2173: a chat answer somebody else wrote down reaches the agent that raised the card.
    #[test]
    fn whoever_raised_a_card_hears_the_chat_answer_another_writes_down() {
        let (root, lead) = ("agent:h/s/root", "agent:h/s/lead");
        let mut h = hub();
        for (who, level, under) in [
            (root, Level::RootCoordinator, None),
            (lead, Level::DomainLead, Some(root)),
        ] {
            let role = Known::AgentRole(AgentRole {
                agent: who.into(),
                level: Some(level),
                lead: under.map(Into::into),
                domain: None,
            });
            h.submit(&serde_json::to_value(Envelope::new(agent(who), "p", role)).unwrap())
                .unwrap();
        }
        let raise = |h: &mut Hub, question: &str| {
            let body = Known::AskRaised(
                serde_json::from_value(
                    serde_json::json!({ "question": question, "rule": "product choice" }),
                )
                .unwrap(),
            );
            let e = Envelope::new(agent(lead), "p", body).task("task:p/1");
            h.submit(&serde_json::to_value(e).unwrap()).unwrap().id
        };
        let close = |h: &mut Hub, who: &str, card: &str, answer: Option<&str>| {
            let body = Known::AskWithdrawn(AskWithdrawn {
                answer: answer.map(Into::into),
                reason: "r".into(),
                standing: None,
                quoted: None,
            });
            let e = Envelope::new(agent(who), "p", body).re(card);
            h.submit(&serde_json::to_value(e).unwrap()).unwrap();
        };
        let told = |h: &Hub, card: &str| {
            let tells = h.state.mail.values().filter(|m| m.msg.reference == card);
            tells
                .map(|m| (m.msg.to.clone(), m.msg.kind.clone(), m.msg.text.clone()))
                .collect::<Vec<_>>()
        };
        let card = raise(&mut h, "merge it?");
        close(&mut h, root, &card, Some("yes, merge"));
        let text = format!(
            "the operator answered your card \"merge it?\" in chat, as {root} reports it: yes, merge"
        );
        assert_eq!(told(&h, &card), [(lead.into(), "ANSWER".into(), text)]);
        assert!(h.state.asks[&card].withdrawal().is_some());

        // Its own card, and a withdrawal with no answer, tell nobody.
        let own = raise(&mut h, "own?");
        close(&mut h, lead, &own, Some("no"));
        assert!(told(&h, &own).is_empty());
        let stale = raise(&mut h, "stale?");
        close(&mut h, root, &stale, None);
        assert!(told(&h, &stale).is_empty());
    }

    /// #2173: only a host says that a card waits.
    #[test]
    fn a_card_tell_from_an_agent_is_refused() {
        let mut h = hub();
        for kind in ["CARD", "card"] {
            let body = Known::MsgSent(event::MsgSent {
                to: COORDINATOR.into(),
                kind: kind.into(),
                reference: "x".into(),
                text: "press it".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let e = Envelope::new(agent("agent:h/s/a"), "p", body);
            let got = h.submit(&serde_json::to_value(e).unwrap());
            assert!(matches!(got, Err(Reject::Forbidden(_))), "{kind}");
        }
    }

    /// #2173: a chat answer the coordinator writes down closes no card that needs a press.
    #[test]
    fn a_chat_answer_closes_no_other_agents_card_that_needs_a_press() {
        let (root, lead) = ("agent:h/s/root", "agent:h/s/lead");
        let mut h = hub();
        for (who, level, under) in [
            (root, Level::RootCoordinator, None),
            (lead, Level::DomainLead, Some(root)),
        ] {
            let role = Known::AgentRole(AgentRole {
                agent: who.into(),
                level: Some(level),
                lead: under.map(Into::into),
                domain: None,
            });
            h.submit(&serde_json::to_value(Envelope::new(agent(who), "p", role)).unwrap())
                .unwrap();
        }
        let raise = |h: &mut Hub, who: &str, card: serde_json::Value| {
            let body = Known::AskRaised(serde_json::from_value(card).unwrap());
            let e = Envelope::new(agent(who), "p", body).task("task:p/1");
            h.submit(&serde_json::to_value(e).unwrap()).unwrap().id
        };
        let close = |h: &mut Hub, who: &str, id: &str, answer: Option<&str>| {
            let body = Known::AskWithdrawn(AskWithdrawn {
                answer: answer.map(Into::into),
                reason: "r".into(),
                standing: None,
                quoted: None,
            });
            let e = Envelope::new(agent(who), "p", body).re(id);
            h.submit(&serde_json::to_value(e).unwrap())
        };
        let card = |rule: Option<&str>, context: Option<&str>| serde_json::json!({ "question": "q", "rule": rule, "context": context });
        for waits in [
            card(Some("merge approval"), None),
            card(Some("deploy or shared environment"), None),
            card(Some("money"), None),
            card(Some("deleting or irreversible"), None),
            card(Some("sending or publishing outside"), None),
            card(Some("access or login"), None),
            card(Some("personal or customer data"), None),
            card(Some("fleet settings or guards"), None),
            card(Some("a rule of my own"), None),
            card(None, None),
            card(Some("product choice"), Some("facts\n$ h: rm x")),
        ] {
            let id = raise(&mut h, lead, waits.clone());
            let Err(Reject::Forbidden(why)) = close(&mut h, root, &id, Some("yes")) else {
                panic!("closed: {waits}");
            };
            assert!(why.contains("waits for a press on the board"), "{why}");
            // A stale one is still withdrawn, with no answer.
            close(&mut h, root, &id, None).unwrap();
        }
        // A card under another rule, an agent's own, and a question that waits on an agent.
        let id = raise(&mut h, lead, card(Some("product choice"), None));
        close(&mut h, root, &id, Some("yes")).unwrap();
        let own = raise(&mut h, lead, card(Some("money"), None));
        close(&mut h, lead, &own, Some("yes")).unwrap();
        let worker = "agent:h/s/worker";
        let q = serde_json::json!({ "question": "q", "addressee": root });
        let id = raise(&mut h, worker, q);
        let up = Known::AgentUp(event::AgentUp {
            agent: root.into(),
            host: "h".into(),
            kind: None,
            state: event::AgentState::Idle,
            pane: None,
        });
        assert!(h.state.needs_press(root, &id), "nobody up: the operator's");
        let host = || event::Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let up = Envelope::new(host(), "p", up);
        h.submit(&serde_json::to_value(up).unwrap()).unwrap();
        close(&mut h, root, &id, Some("yes")).unwrap();
        // A question passed on is judged by the card that carries it.
        let q = serde_json::json!({ "question": "q", "addressee": lead });
        let q = raise(&mut h, worker, q);
        let carries = serde_json::json!({ "question": "q", "rule": "money", "passes": [&q] });
        raise(&mut h, lead, carries);
        assert!(matches!(
            close(&mut h, root, &q, Some("yes")),
            Err(Reject::Forbidden(_))
        ));
        // A host's card, whatever it names.
        let e = Envelope::new(
            host(),
            "p",
            Known::AskRaised(serde_json::from_value(card(Some("product choice"), None)).unwrap()),
        )
        .task("task:p/1");
        let id = h.submit(&serde_json::to_value(e).unwrap()).unwrap().id;
        assert!(matches!(
            close(&mut h, root, &id, Some("yes")),
            Err(Reject::Forbidden(_))
        ));
    }

    /// #2173: a renamed agent's own card stays its own.
    #[test]
    fn a_renamed_agent_still_closes_its_own_card_with_an_answer() {
        let (old, new) = ("agent:h/s/w1", "agent:h/s/lead2");
        let mut h = hub();
        let host = || event::Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let up = Known::AgentUp(event::AgentUp {
            agent: old.into(),
            host: "h".into(),
            kind: None,
            state: event::AgentState::Idle,
            pane: Some("p".into()),
        });
        h.submit(&serde_json::to_value(Envelope::new(host(), "p", up)).unwrap())
            .unwrap();
        let body = Known::AskRaised(
            serde_json::from_value(serde_json::json!({ "question": "q", "rule": "money" }))
                .unwrap(),
        );
        let card = Envelope::new(agent(old), "p", body).task("task:p/1");
        let card = h.submit(&serde_json::to_value(card).unwrap()).unwrap().id;
        let renamed = Known::AgentRenamed(event::AgentRenamed {
            agent: new.into(),
            pane: "p".into(),
            from: Some(old.into()),
            rule: "rename".into(),
            prev: None,
        });
        h.state.follows_renames("h");
        let renamed = Envelope::new(agent(old), "p", renamed);
        h.submit(&serde_json::to_value(renamed).unwrap()).unwrap();
        assert_eq!(h.state.current(old), new, "renamed");
        assert!(!h.state.needs_press(new, &card));
        assert!(!h.state.needs_press(old, &card));
        assert!(h.state.needs_press("agent:h/s/other", &card));
        let body = Known::AskWithdrawn(AskWithdrawn {
            answer: Some("yes".into()),
            reason: "r".into(),
            standing: None,
            quoted: None,
        });
        let e = Envelope::new(agent(new), "p", body).re(&card);
        h.submit(&serde_json::to_value(e).unwrap()).unwrap();
        assert!(h.state.mail.values().all(|m| m.msg.reference != card));
    }

    /// An `ask.withdrawn` of `ask` written by `actor`.
    fn withdraw(h: &mut Hub, actor: &str, ask: &str) -> Result<Accepted, Reject> {
        let e = Envelope::new(
            agent(actor),
            "p",
            Known::AskWithdrawn(AskWithdrawn {
                answer: None,
                reason: "stale".into(),
                standing: None,
                quoted: None,
            }),
        )
        .re(ask);
        h.submit(&serde_json::to_value(e).unwrap())
    }

    /// #2923: a rename the state cannot fold is refused with the reason, never taken and
    /// without effect; `rename` and `succeed` alike.
    #[test]
    fn a_rename_the_state_cannot_fold_is_refused_with_the_reason() {
        use crate::state::succession_tests::{Fleet, NAME, NEXT, succeed};
        let refused = |h: &mut Hub, e: Envelope<Known>| {
            let before = h.state.current(NEXT).to_string();
            let got = h.submit(&serde_json::to_value(e).unwrap());
            let Err(Reject::Conflict(why)) = got else {
                panic!("taken or refused otherwise");
            };
            assert!(why.contains("does not read back"), "{why}");
            assert_eq!(h.state.current(NEXT), before);
        };
        let (mut f, _) = Fleet::lead();
        f.due("w1");
        let prev = f.s.prev_id(NAME).unwrap();
        let mut h = hub();
        h.state = f.s;
        h.state.follows_renames("h");
        h.state.hosts.get_mut("h").unwrap().succeeds = true;
        h.state.make_unreadable();
        let renamed = Known::AgentRenamed(event::AgentRenamed {
            agent: "agent:h/s/other".into(),
            pane: "w1".into(),
            from: Some(NEXT.into()),
            rule: "rename".into(),
            prev: None,
        });
        refused(&mut h, Envelope::new(agent(NEXT), "p", renamed));
        let taken = succeed(NAME, NEXT, &prev, "w1");
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        refused(&mut h, Envelope::new(host, "p", taken));
    }

    #[test]
    fn with_the_switch_off_no_event_of_a_goals_stages_is_logged() {
        let mut h = hub();
        h.state.stages_off = true;
        let data = [
            ("goal.workflow", r#"{"goal":"goal:a","mode":"interview"}"#),
            (
                "goal.round_asked",
                r#"{"goal":"goal:a","round":1,"questions":[]}"#,
            ),
            (
                "goal.round_answered",
                r#"{"goal":"goal:a","rest_as_recommended":true,"via":"board"}"#,
            ),
            (
                "goal.summed_up",
                r#"{"goal":"goal:a","means":"m","reached_when":"r","form":"f","not_wanted":"n","risks":"k"}"#,
            ),
            ("goal.understood", r#"{"goal":"goal:a"}"#),
            ("goal.stage", r#"{"goal":"goal:a","stage":"design"}"#),
            ("goal.paused", r#"{"goal":"goal:a","why":"w","ends":"e"}"#),
            ("goal.resumed", r#"{"goal":"goal:a"}"#),
            ("goal.no_questions", r#"{"start":"x"}"#),
        ];
        for (name, data) in data {
            let data: Value = serde_json::from_str(data).unwrap();
            let k: Known =
                serde_json::from_value(serde_json::json!({"type": name, "data": data})).unwrap();
            let e = Envelope::new(agent("agent:h/s/x"), "p", k).re("y");
            let raw = serde_json::to_value(&e).unwrap();
            let why = h.state.refuses_stages(&e.into_event()).unwrap_or_default();
            // A resume and the yes only end a hold: the table judges them, not the switch.
            let by_table = matches!(name, "goal.resumed" | "goal.understood");
            assert_eq!(!why.contains("does not write"), by_table, "{name}: {why}");
            // And through the door every writer comes by, unless the writer's kind stops it
            // first.
            let got = h.submit_as(&raw, &Scope::Shared(Arc::default()));
            assert!(got.is_err(), "{name}");
        }
    }

    #[test]
    fn with_the_switch_off_every_order_of_projects_is_taken() {
        let h = hub();
        let body = Known::ProjectOrdered(event::ProjectOrdered {
            said: None,
            project: "shop".into(),
            before: None,
        });
        // No coordinator writes it here, so with the switch on the hub refuses it.
        let e = Envelope::new(agent("agent:h/s/x"), "p", body).into_event();
        assert!(h.refuses_order(true, &e).is_some());
        assert_eq!(h.refuses_order(false, &e), None);
    }

    #[test]
    fn a_withdrawal_decides_nothing_but_not_anyones_to_write() {
        let mut h = hub();
        let worker = "agent:h/s/worker";
        let role = |who: &str, level: Level, lead: Option<&str>| {
            Envelope::new(
                agent(who),
                "p",
                Known::AgentRole(AgentRole {
                    agent: who.into(),
                    level: Some(level),
                    lead: lead.map(str::to_string),
                    domain: None,
                }),
            )
        };
        h.submit(
            &serde_json::to_value(role("agent:h/s/root", Level::RootCoordinator, None)).unwrap(),
        )
        .unwrap();
        h.submit(
            &serde_json::to_value(role(
                "agent:h/s/lead",
                Level::DomainLead,
                Some("agent:h/s/root"),
            ))
            .unwrap(),
        )
        .unwrap();
        h.submit(
            &serde_json::to_value(role(worker, Level::Implementer, Some("agent:h/s/lead")))
                .unwrap(),
        )
        .unwrap();
        let ask = Envelope::new(
            agent(worker),
            "p",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "which one?".into(),
                options: vec![],
                recommendation: None,
                context: None,
                cause: None,
            }),
        )
        .task("task:p/1");
        let aid = ask.id.clone();
        h.submit(&serde_json::to_value(ask).unwrap()).unwrap();

        // A stranger is refused; the ask stays open.
        assert!(matches!(
            withdraw(&mut h, "agent:h/s/other", &aid),
            Err(Reject::Forbidden(_))
        ));
        assert!(h.state.asks[&aid].open().is_some());
        assert!(matches!(
            withdraw(&mut h, "agent:h/s/other", "nope"),
            Err(Reject::BadRequest(_))
        ));

        // The asker, its lead chain and the root coordinator may.
        for actor in [worker, "agent:h/s/lead", "agent:h/s/root"] {
            let mut h2 = hub();
            for e in [
                role("agent:h/s/root", Level::RootCoordinator, None),
                role("agent:h/s/lead", Level::DomainLead, Some("agent:h/s/root")),
                role(worker, Level::Implementer, Some("agent:h/s/lead")),
                Envelope::new(
                    agent(worker),
                    "p",
                    Known::AskRaised(AskRaised {
                        goal_yes: None,
                        addressee: None,
                        passes: vec![],
                        merge_yes: None,
                        builds: None,
                        note_options: vec![],
                        not_urgent: false,
                        rule: None,
                        why: None,
                        lead: None,
                        reference: None,
                        question: "which one?".into(),
                        options: vec![],
                        recommendation: None,
                        context: None,
                        cause: None,
                    }),
                )
                .task("task:p/1"),
            ] {
                h2.submit(&serde_json::to_value(e).unwrap()).unwrap();
            }
            let aid2 = h2.state.asks.keys().next().unwrap().clone();
            withdraw(&mut h2, actor, &aid2).unwrap_or_else(|e| panic!("{actor}: {e:?}"));
            assert!(h2.state.asks[&aid2].open().is_none());
            assert!(h2.state.asks[&aid2].withdrawal().unwrap().by == actor);
        }

        // The lead withdraws the original ask; a second withdrawal is a conflict.
        withdraw(&mut h, "agent:h/s/lead", &aid).unwrap();
        assert!(matches!(
            withdraw(&mut h, worker, &aid),
            Err(Reject::Conflict(_))
        ));
        assert_eq!(h.state.asks[&aid].withdrawal().unwrap().reason, "stale");
    }

    #[test]
    fn an_answered_ask_cannot_be_withdrawn() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        h.answer(&ask, "a", false, None).unwrap();
        assert!(matches!(
            withdraw(&mut h, "agent:h/s/lead", &ask),
            Err(Reject::Conflict(_))
        ));
        assert!(h.state.asks[&ask].answered().is_some());
    }

    fn declares(who: &str, level: Level, lead: Option<&str>) -> Envelope<Known> {
        Envelope::new(
            agent(who),
            "p",
            Known::AgentRole(AgentRole {
                agent: who.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            }),
        )
    }

    /// An implementer under a lead under the root, all up, and its ask answered (#1350).
    fn answered_under_a_lead(h: &mut Hub) -> String {
        let (root, lead, worker) = ("agent:h/s/root", "agent:h/s/lead", "agent:h/s/a");
        for e in [
            declares(root, Level::RootCoordinator, None),
            declares(lead, Level::DomainLead, Some(root)),
            declares(worker, Level::Implementer, Some(lead)),
        ] {
            h.submit(&serde_json::to_value(e).unwrap()).unwrap();
        }
        for id in [root, lead, worker] {
            presence(h, id, Some(event::AgentState::Idle));
        }
        let ask = Envelope::new(
            agent(worker),
            "p",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "which one?".into(),
                options: vec![],
                recommendation: None,
                context: None,
                cause: None,
            }),
        )
        .task("task:p/1");
        let id = h.submit(&serde_json::to_value(ask).unwrap()).unwrap().id;
        h.answer(&id, "b", false, None).unwrap();
        id
    }

    /// #3114: an answered card that is long over leaves `/board`. Time alone does it: no event,
    /// and the next build, a kept request's too, has another body and another `ETag`.
    #[test]
    fn a_long_over_card_leaves_the_board_with_time_alone() {
        let mut h = hub();
        let id = answered_under_a_lead(&mut h);
        let answered = h.state.asks[&id].answered().unwrap();
        let ack = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/a".into(),
                observed: AgentState::Working,
                rung: None,
                attempts: None,
                ack: false,
                session: None,
                taken: false,
            }),
        )
        .re(answered.msg.clone());
        h.submit(&serde_json::to_value(ack).unwrap()).unwrap();
        assert!(h.state.asks[&id].answered().unwrap().acked.is_some());
        let events = h.events;
        let shared: Shared = Arc::new(Mutex::new(h));
        let board = |later: i64| {
            let now = chrono::Utc::now() + chrono::Duration::minutes(later);
            let built = current_board(&shared, Ended::Week, None, now).ok().unwrap();
            let body: Value = serde_json::from_slice(&built.body).unwrap();
            (built.etag, body["inbox"].clone())
        };
        let (etag, inbox) = board(0);
        assert_eq!(inbox[0]["id"], id.as_str());
        // The question is there once, on the item.
        assert!(inbox[0]["ask"]["question"].is_string());
        assert_eq!(inbox[0]["answer"]["answer"], "b");
        assert!(inbox[0]["answer"].get("ask").is_none());
        let (later, inbox) = board(11);
        assert_eq!(inbox, json!([]));
        assert_ne!(later, etag);
        assert_eq!(shared.lock().unwrap().events, events);
    }

    /// Its host's word on `id`: up in `state`, or with `None` gone.
    fn presence(h: &mut Hub, id: &str, state: Option<event::AgentState>) {
        let body = match state {
            Some(state) => Known::AgentUp(event::AgentUp {
                agent: id.into(),
                host: "h".into(),
                kind: None,
                state,
                pane: None,
            }),
            None => Known::AgentDown(event::AgentDown {
                agent: id.into(),
                reason: None,
                session: None,
            }),
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let e = Envelope::new(host, "p", body);
        h.submit(&serde_json::to_value(e).unwrap()).unwrap();
    }

    /// Who the answer was sent to, in order, with each tell's id and text.
    fn sent_to(h: &Hub, ask: &str) -> Vec<(String, String, String)> {
        let AskState::Answered(a) = &h.state.asks[ask] else {
            panic!("not answered");
        };
        h.state
            .answer_tells(ask, a)
            .into_iter()
            .map(|(id, m)| (m.to.clone(), id.clone(), m.text.clone()))
            .collect()
    }

    fn reads(h: &mut Hub, who: &str, tell: &str) {
        let e = Envelope::new(agent(who), "p", Known::MsgRead(event::MsgRead {})).re(tell);
        h.submit(&serde_json::to_value(e).unwrap()).unwrap();
    }

    #[test]
    fn an_answer_nobody_takes_goes_up_whatever_became_of_the_asker_and_any_taker_acks_it() {
        let (root, lead, worker) = ("agent:h/s/root", "agent:h/s/lead", "agent:h/s/a");
        let min = chrono::Duration::minutes;
        for asker in ["up", "idle", "retired", "rotated"] {
            for taker in [worker, lead, root] {
                let case = format!("asker {asker}, taken by {taker}");
                let mut h = hub();
                let ask = answered_under_a_lead(&mut h);
                let t = chrono::Utc::now();
                match asker {
                    "up" => presence(&mut h, worker, Some(event::AgentState::Working)),
                    "idle" => {}
                    "retired" => presence(&mut h, worker, None),
                    _ => {
                        presence(&mut h, worker, None);
                        presence(&mut h, "agent:h/s/a-2", Some(event::AgentState::Working));
                    }
                }
                h.hand_on(t + min(2));
                assert_eq!(sent_to(&h, &ask).len(), 1, "{case}: not yet");
                if taker != worker {
                    h.hand_on(t + min(3));
                }
                if taker == root {
                    h.hand_on(t + min(6));
                }
                let tells = sent_to(&h, &ask);
                let (to, tell, text) = tells.last().unwrap();
                assert_eq!(to, taker, "{case}");
                if taker != worker {
                    assert!(
                        text.starts_with(&format!(
                            "[the operator's answer, relayed from {worker}, who did not take it"
                        )) && text.ends_with("] b"),
                        "{case}: {text}"
                    );
                }
                assert_eq!(h.state.inbox()[0].holder.as_deref(), Some(taker), "{case}");
                reads(&mut h, taker, tell);
                let acked = h.state.asks[&ask].answered().unwrap().acked;
                assert!(acked.is_some(), "{case}");
                // The asker reading late changes nothing, and nothing more is handed on.
                reads(&mut h, worker, &tells[0].1);
                h.hand_on(t + min(60));
                assert_eq!(
                    h.state.asks[&ask].answered().unwrap().acked,
                    acked,
                    "{case}"
                );
                assert_eq!(sent_to(&h, &ask).len(), tells.len(), "{case}");
            }
        }
    }

    #[test]
    fn a_hub_restarted_between_two_hand_ons_sends_no_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("log.db");
        let open = || Hub::new(Store::open(&db).unwrap()).unwrap();
        let min = chrono::Duration::minutes;
        let mut h = open();
        let ask = answered_under_a_lead(&mut h);
        let t = chrono::Utc::now();
        h.hand_on(t + min(3));
        drop(h);
        let mut h = open();
        // The same moment again, a clock that runs behind, and one a little ahead.
        for at in [t + min(3), t, t + min(4)] {
            h.hand_on(at);
        }
        let to = |h: &Hub| {
            sent_to(h, &ask)
                .into_iter()
                .map(|t| t.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(to(&h), ["agent:h/s/a", "agent:h/s/lead"]);
        h.hand_on(t + min(6));
        drop(h);
        let mut h = open();
        h.hand_on(t + min(60));
        assert_eq!(to(&h), ["agent:h/s/a", "agent:h/s/lead", "agent:h/s/root"]);
    }

    fn secs(n: i64) -> chrono::Duration {
        chrono::Duration::seconds(n)
    }

    /// The id of what `hold` saved.
    fn held(h: &Held) -> String {
        h.hold.as_ref().unwrap().held.clone()
    }

    #[test]
    fn a_held_answer_is_sent_at_its_deadline_and_not_before() {
        let (mut h, lead, t0) = (hub(), "agent:h/s/lead", chrono::Utc::now());
        let ask = lead_asks(&mut h, lead, Level::DomainLead);
        let first = h.hold(&ask, " b ", true, None, "p1", t0).unwrap();
        assert_eq!(first.hold.as_ref().unwrap().until, t0 + secs(5));
        assert!(h.send_due(t0 + secs(4)));
        assert!(h.state.msgs().is_empty(), "the asker is told nothing yet");
        assert!(h.state.asks[&ask].open().is_some(), "it still waits");
        assert!(h.send_due(t0 + secs(5)));
        let a = h.state.asks[&ask].answered().unwrap().clone();
        assert_eq!((a.answer.as_str(), a.approve), ("b", true));
        assert_eq!(a.approves.as_deref(), Some("which one?"));
        let m = h.state.msgs()[&a.msg].clone();
        assert_eq!(
            (m.to.as_str(), m.kind.as_str(), m.text.as_str()),
            (lead, "APPROVED", "b (approves: which one?)")
        );
        h.send_due(t0 + secs(20));
        assert_eq!(h.state.msgs().len(), 1, "sent once");
    }

    /// #2898: what is approved stays with its own press through a hold, an Undo and a change,
    /// from an approval to a no and back.
    #[test]
    fn an_approval_and_a_no_do_not_mix_through_undo_and_change() {
        let (mut h, t0) = (hub(), chrono::Utc::now());
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let (yes, no) = ("Yes, merge", "No — the phone page first");
        let pending = |h: &Hub| h.state.asks[&ask].pending().map(|p| p.approve);
        let stands = |h: &Hub| {
            let a = h.state.asks[&ask].answered().unwrap();
            (a.answer.clone(), a.approve, a.approves.is_some())
        };
        let first = h.hold(&ask, yes, true, None, "p1", t0).unwrap();
        assert_eq!(pending(&h), Some(true));
        h.undo(&ask, &held(&first), t0 + secs(1)).unwrap();
        h.hold(&ask, no, false, None, "p2", t0 + secs(2)).unwrap();
        assert_eq!(pending(&h), Some(false));
        h.send_due(t0 + secs(7));
        assert_eq!(stands(&h), (no.into(), false, false));

        let back = h
            .hold(&ask, yes, true, Some(no), "p3", t0 + secs(10))
            .unwrap();
        h.undo(&ask, &held(&back), t0 + secs(11)).unwrap();
        assert_eq!(stands(&h), (no.into(), false, false), "the no stands again");
        h.hold(&ask, yes, true, Some(no), "p4", t0 + secs(12))
            .unwrap();
        h.send_due(t0 + secs(17));
        assert_eq!(stands(&h), (yes.into(), true, true));

        h.hold(&ask, no, false, Some(yes), "p5", t0 + secs(20))
            .unwrap();
        h.send_due(t0 + secs(25));
        assert_eq!(stands(&h), (no.into(), false, false));
    }

    /// #2898: on a card whose asker marked the yes, that option alone approves, whatever the post
    /// says: each option, bare and with a note, sent at once, held and sent, undone and changed.
    #[test]
    fn only_the_marked_option_approves_a_merge() {
        let lead = "agent:h/s/lead";
        let head = "0123456789".repeat(4);
        let yes = "Yes, merge";
        let options = [
            yes,
            "Yes, merge \u{2014} after the release",
            "Only the first",
            "No",
        ];
        let raise = |h: &mut Hub, change: serde_json::Value| {
            let mut card = json!({"question": "Merge o/r#7?", "reference": "o/r#7",
                "rule": "merge approval", "options": options,
                "merge_yes": {"option": yes, "merges": [{"repo": "o/r", "pr": 7, "head": head}]}});
            for (k, v) in change.as_object().unwrap() {
                card[k.as_str()] = v.clone();
            }
            let body = Known::AskRaised(serde_json::from_value(card).unwrap());
            let e = Envelope::new(agent(lead), "p", body).task("task:p/1");
            h.submit(&serde_json::to_value(e).unwrap()).map(|a| a.id)
        };
        let mut h = hub();
        lead_asks(&mut h, lead, Level::DomainLead);
        // A mark that does not fit is refused at raising, with the reason: no card is made.
        let before = h.state.asks.len();
        match raise(&mut h, json!({ "options": ["No"] })) {
            Err(Reject::BadRequest(why)) => assert!(why.contains("not exactly one"), "{why}"),
            r => panic!("taken: {r:?}"),
        }
        assert_eq!(h.state.asks.len(), before);

        let mut answers: Vec<(String, bool)> = Vec::new();
        for option in options {
            answers.push((option.into(), option == yes));
            answers.push((format!("{option} \u{2014} fix the title first"), false));
            answers.push((option.to_lowercase(), false));
        }
        answers.push(("yes".into(), false));
        answers.push((format!("  {yes}\n"), true)); // the hub trims every answer
        let t0 = chrono::Utc::now();
        let stands = |h: &Hub, ask: &str| {
            let a = h.state.asks[ask].answered().unwrap();
            (a.approve, a.approves.is_some())
        };
        for (answer, approves) in &answers {
            for post in [true, false] {
                let at = format!("{answer:?}, the post says {post}");
                let ask = raise(&mut h, json!({})).unwrap();
                h.answer(&ask, answer, post, None).unwrap();
                assert_eq!(stands(&h, &ask), (*approves, *approves), "{at}");
                // The same answer again is a repeat, whatever the post says.
                let again = h.answer(&ask, answer, !post, None).unwrap();
                assert!(again.duplicate, "{at}");
                let msg = &h.state.asks[&ask].answered().unwrap().msg;
                let tell = &h.state.mail[msg].msg;
                let named = format!("(approves: o/r#7 at {head})");
                assert_eq!(tell.text.contains(&named), *approves, "{at}: {}", tell.text);
                let noted = answer.starts_with(&format!("{yes} \u{2014} "));
                assert_eq!(
                    tell.text.contains("a yes with a note approves no merge"),
                    noted,
                    "{at}"
                );

                let ask = raise(&mut h, json!({})).unwrap();
                let first = h.hold(&ask, answer, post, None, "p1", t0).unwrap();
                assert_eq!(
                    h.state.asks[&ask].pending().unwrap().approve,
                    *approves,
                    "{at}"
                );
                h.undo(&ask, &held(&first), t0 + secs(1)).unwrap();
                assert!(h.state.asks[&ask].open().is_some(), "{at}");
                h.hold(&ask, answer, post, None, "p2", t0 + secs(2))
                    .unwrap();
                h.send_due(t0 + secs(7));
                assert_eq!(stands(&h, &ask), (*approves, *approves), "{at}");
                // Changed to the other word, undone, and changed for good.
                let other = if *approves { "No" } else { yes };
                let held_answer = answer.trim();
                let change = h
                    .hold(&ask, other, post, Some(held_answer), "p3", t0 + secs(8))
                    .unwrap();
                h.undo(&ask, &held(&change), t0 + secs(9)).unwrap();
                assert_eq!(stands(&h, &ask).0, *approves, "{at}");
                h.hold(&ask, other, post, Some(held_answer), "p4", t0 + secs(10))
                    .unwrap();
                h.send_due(t0 + secs(15));
                assert_eq!(stands(&h, &ask).0, !*approves, "{at}, changed");
            }
        }
        // Sent back it is no yes, and a chat's words are none.
        let ask = raise(&mut h, json!({})).unwrap();
        let back = Said {
            approve: true,
            avoidable: Some(true),
        };
        h.answer(&ask, SENT_BACK, back, None).unwrap();
        assert_eq!(stands(&h, &ask), (false, false));
        // An agent answers none, with the very words.
        let ask = raise(&mut h, json!({})).unwrap();
        let body = json!({"answer": yes, "approve": true, "msg": "m"});
        let body = Known::AskAnswered(serde_json::from_value(body).unwrap());
        let e = Envelope::new(agent(lead), "p", body).re(&ask);
        assert!(h.submit(&serde_json::to_value(e).unwrap()).is_err());
        assert!(h.state.asks[&ask].open().is_some());
    }

    /// #1741: a tick already held in the log goes out with the answer at its deadline.
    #[test]
    fn a_held_tick_is_sent_with_its_answer() {
        let (mut h, t0) = (hub(), chrono::Utc::now());
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let open = h.state.asks[&ask].open().unwrap().clone();
        let held = Known::AnswerHeld(AnswerHeld {
            answer: "b".into(),
            approve: false,
            replaces: None,
            press: "p1".into(),
            until: t0 + secs(5),
            avoidable: Some(false),
        });
        h.append(checked(board_event(&open, t0, held).re(&ask)).unwrap())
            .unwrap();
        assert!(h.send_due(t0 + secs(5)));
        assert_eq!(
            h.state.asks[&ask].answered().unwrap().avoidable,
            Some(false)
        );
    }

    /// #1741: an equal answer with another tick is a change, and one with no tick shown repeats
    /// the answer held.
    #[test]
    fn another_tick_is_another_answer() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let tick = |avoidable: Option<bool>| Said {
            approve: false,
            avoidable,
        };
        let kept = |h: &Hub| h.state.asks[&ask].answered().unwrap().avoidable;
        h.answer(&ask, "b", tick(Some(true)), None).unwrap();
        assert_eq!(kept(&h), Some(true));
        assert!(h.answer(&ask, "b", false, Some("b")).unwrap().duplicate);
        let same = h.answer(&ask, "b", tick(Some(true)), Some("b")).unwrap();
        assert!(same.duplicate);
        let flipped = h.answer(&ask, "b", tick(Some(false)), Some("b")).unwrap();
        assert!(!flipped.duplicate);
        assert_eq!(kept(&h), Some(false));
    }

    /// #1741: a host's escalation is no asker's question: a tick sent with it is not written.
    #[test]
    fn a_hosts_escalation_takes_no_tick() {
        let mut h = hub();
        // Makes `who` the root, so the escalation is in the Inbox like any.
        let other = lead_asks(&mut h, "agent:h/s/root", Level::RootCoordinator);
        let mut open = h.state.asks[&other].open().unwrap().clone();
        open.by = "host:h".into();
        let id = ulid::Ulid::new().to_string();
        h.state.asks.insert(id.clone(), AskState::Open(open));
        let said = Said {
            approve: false,
            avoidable: Some(true),
        };
        let answerable = h.answerable(&id, "done", said, None).unwrap();
        let Answerable::New { said, .. } = answerable else {
            panic!("a new answer");
        };
        assert_eq!(said.avoidable, None);
    }

    fn agent_up(h: &mut Hub, agent: &str) {
        let host = event::Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let up = Known::AgentUp(event::AgentUp {
            agent: agent.into(),
            host: "h".into(),
            kind: None,
            state: event::AgentState::Idle,
            pane: Some("p".into()),
        });
        h.state.apply(&Envelope::new(host, "p", up).into_event());
    }

    /// #2881: a card sent back approves nothing, whatever the post says, and its asker is told
    /// what to do without getting past what stays the operator's.
    #[test]
    fn a_card_sent_back_is_no_yes() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let said = Said {
            approve: true,
            avoidable: Some(true),
        };
        h.answer(&ask, SENT_BACK, said, None).unwrap();
        let a = h.state.asks[&ask].answered().unwrap().clone();
        assert_eq!((a.approve, a.approves.as_deref()), (false, None));
        let m = h.state.msgs()[&a.msg].clone();
        assert_eq!(m.kind, "ANSWER");
        assert!(
            m.text
                .starts_with("Decide this yourself [the operator sent this back:")
        );
        let stays = "what those rules keep for the operator stays the operator's";
        assert!(m.text.contains(stays), "{}", m.text);
    }

    /// #2881: an implementer's card sent back is its lead's to decide, and both are told so; a
    /// question the card passes on is not for its asker to decide either.
    #[test]
    fn a_card_sent_back_names_who_decides() {
        let mut h = hub();
        let (lead, worker) = ("agent:h/s/lead", "agent:h/s/worker");
        let passed = lead_asks(&mut h, worker, Level::Implementer);
        let card = lead_asks(&mut h, lead, Level::DomainLead);
        let own = lead_asks(&mut h, "agent:h/s/impl", Level::Implementer);
        h.state.roles.get_mut("agent:h/s/impl").unwrap().lead = Some(lead.into());
        for agent in [lead, worker, "agent:h/s/impl"] {
            agent_up(&mut h, agent);
        }
        match h.state.asks.get_mut(&card) {
            Some(AskState::Open(a)) => a.passes = vec![passed.clone()],
            _ => panic!("open"),
        }
        let asked = h.state.asks[&passed].open().unwrap().clone();
        let held = AskState::Passed(crate::state::Passed {
            ask: asked,
            card: card.clone(),
        });
        h.state.asks.insert(passed, held);
        let said = Said {
            approve: false,
            avoidable: Some(true),
        };
        let told = |h: &Hub, to: &str| {
            let mail = h.state.msgs();
            let texts = mail.values().filter(|m| m.to == to).map(|m| m.text.clone());
            texts.collect::<Vec<_>>().join("\n")
        };
        h.answer(&card, SENT_BACK, said, None).unwrap();
        let worker_told = told(&h, worker);
        let waits = format!("{lead} decides and tells you; do not decide it yourself");
        assert!(worker_told.contains(&waits), "{worker_told}");
        assert!(!worker_told.contains(SENT_BACK), "{worker_told}");
        assert!(told(&h, lead).contains(&format!("{worker} wait for your answer")));
        let words = format!("{SENT_BACK} — keep it cheap");
        h.answer(&own, &words, said, None).unwrap();
        let impl_told = told(&h, "agent:h/s/impl");
        assert!(
            impl_told.contains(&format!("your lead {lead} decides, wait")),
            "{impl_told}"
        );
        let lead_told = told(&h, lead);
        assert!(
            lead_told.contains("it is yours to decide now"),
            "{lead_told}"
        );
        assert!(lead_told.contains("keep it cheap"), "{lead_told}");
    }

    /// #2881: who decides is who holds the lead's place now; with nobody there, the next one
    /// up. The button and the tells name the same one.
    #[test]
    fn a_sent_back_card_goes_to_who_runs_in_the_leads_place() {
        let (old, new) = ("agent:h/s/lead", "agent:h/s/lead-2");
        let (worker, root) = ("agent:h/s/impl", "agent:h/s/root");
        for handed_over in [true, false] {
            let mut h = hub();
            let ask = lead_asks(&mut h, worker, Level::Implementer);
            lead_asks(&mut h, root, Level::RootCoordinator);
            h.state.roles.get_mut(worker).unwrap().lead = Some(old.into());
            agent_up(&mut h, worker);
            agent_up(&mut h, root);
            if handed_over {
                agent_up(&mut h, new);
                h.state.successors.insert(old.into(), new.into());
            }
            let decider = if handed_over { new } else { root };
            match h.state.asks.get_mut(&ask) {
                Some(AskState::Open(a)) => a.rule = Some("product choice".into()),
                _ => panic!("open"),
            }
            let shown = h.state.inbox().into_iter().find(|i| i.id == ask);
            assert_eq!(shown.unwrap().send_back.as_deref(), Some(decider));
            let said = Said {
                approve: false,
                avoidable: Some(true),
            };
            h.answer(&ask, SENT_BACK, said, None).unwrap();
            let mail = h.state.msgs();
            let told = |to: &str| {
                mail.values()
                    .any(|m| m.to == to && m.text.contains(decider))
            };
            assert!(told(worker), "{mail:?}");
            let theirs = mail
                .values()
                .any(|m| m.to == decider && m.text.contains("yours to decide now"));
            assert!(theirs, "{mail:?}");
        }
    }

    /// A card of `lead` under a rule that may be sent back, passing on a question of `worker`.
    fn card_passing_on(h: &mut Hub, lead: &str, worker: &str) -> (String, String) {
        let passed = lead_asks(h, worker, Level::Implementer);
        let card = lead_asks(h, lead, Level::DomainLead);
        match h.state.asks.get_mut(&card) {
            Some(AskState::Open(a)) => {
                a.passes = vec![passed.clone()];
                a.rule = Some("product choice".into());
            }
            _ => panic!("open"),
        }
        let ask = h.state.asks[&passed].open().unwrap().clone();
        let card_id = card.clone();
        let held = AskState::Passed(crate::state::Passed { ask, card: card_id });
        h.state.asks.insert(passed.clone(), held);
        (card, passed)
    }

    fn send_back(h: &mut Hub, card: &str) {
        let said = Said {
            approve: false,
            avoidable: Some(true),
        };
        h.answer(card, SENT_BACK, said, None).unwrap();
    }

    fn told_to(h: &Hub, to: &str) -> Vec<(String, String)> {
        let mail = h.state.msgs();
        let theirs = mail.values().filter(|m| m.to == to);
        theirs.map(|m| (m.kind.clone(), m.text.clone())).collect()
    }

    /// #2881: with the asker gone, the one who decides hears who waits, and is at no time told
    /// to wait for itself.
    #[test]
    fn a_decider_is_never_told_to_wait_for_itself() {
        let (lead, worker) = ("agent:h/s/lead", "agent:h/s/worker");
        let root = "agent:h/s/root";
        for asker_up in [false, true] {
            let mut h = hub();
            let (card, _) = card_passing_on(&mut h, lead, worker);
            lead_asks(&mut h, root, Level::RootCoordinator);
            agent_up(&mut h, worker);
            agent_up(&mut h, root);
            // Up, but it takes no tell: what it was told is handed on.
            if asker_up {
                agent_up(&mut h, lead);
                h.state.roles.get_mut(lead).unwrap().level = Level::Implementer;
                h.state.roles.get_mut(lead).unwrap().lead = Some(root.into());
            }
            send_back(&mut h, &card);
            h.hand_on(chrono::Utc::now() + HAND_ON + secs(1));
            let heard = told_to(&h, root);
            assert!(!heard.is_empty());
            for (_, text) in &heard {
                assert!(text.contains("yours to decide now"), "{text}");
                assert!(text.contains(&format!("{worker} wait for your")), "{text}");
                assert!(!text.contains(&format!("{root} decides, wait")), "{text}");
            }
        }
    }

    /// #2881: an asker replaced by a handoff: the button and the tell name its successor, with
    /// the old spawn record there and with it pruned.
    #[test]
    fn a_sent_back_card_of_a_replaced_asker_reaches_its_successor() {
        let (old, new) = ("agent:h/s/lead", "agent:h/s/lead-2");
        for pruned in [false, true] {
            let mut h = hub();
            let ask = lead_asks(&mut h, old, Level::DomainLead);
            match h.state.asks.get_mut(&ask) {
                Some(AskState::Open(a)) => a.rule = Some("product choice".into()),
                _ => panic!("open"),
            }
            let mut request = spawn_request();
            request.agent = old.into();
            let body = Known::SpawnRequested(Box::new(request));
            h.state
                .apply(&Envelope::new(agent(old), "p", body).into_event());
            if pruned {
                h.state.spawns.clear();
            }
            h.state.successors.insert(old.into(), new.into());
            agent_up(&mut h, new);
            let shown = h.state.inbox().into_iter().find(|i| i.id == ask);
            assert_eq!(shown.unwrap().send_back.as_deref(), Some(new));
            send_back(&mut h, &ask);
            assert!(told_to(&h, old).is_empty());
            let heard = told_to(&h, new);
            assert!(heard[0].1.contains("decide it yourself"), "{heard:?}");
        }
    }

    /// #2881: a passed-on question records who decides, not words that tell its asker to; a
    /// changed answer still reaches it.
    #[test]
    fn a_passed_on_question_records_who_decides() {
        let (lead, worker) = ("agent:h/s/lead", "agent:h/s/worker");
        let mut h = hub();
        let (card, passed) = card_passing_on(&mut h, lead, worker);
        agent_up(&mut h, lead);
        agent_up(&mut h, worker);
        send_back(&mut h, &card);
        let record = h.state.asks[&passed].answered().unwrap();
        assert_eq!(record.answer, "Sent back: lead decides");
        assert_eq!((record.approve, record.avoidable), (false, Some(true)));
        h.answer(&card, "b", false, Some(SENT_BACK)).unwrap();
        let record = h.state.asks[&passed].answered().unwrap();
        assert_eq!((record.answer.as_str(), record.avoidable), ("b", None));
        // The same beginning typed by a person is an answer like any other: it is handed on.
        let typed = "Sent back: by courier";
        h.answer(&card, typed, false, Some("b")).unwrap();
        let root = "agent:h/s/root";
        lead_asks(&mut h, root, Level::RootCoordinator);
        agent_up(&mut h, root);
        h.hand_on(chrono::Utc::now() + HAND_ON + secs(1));
        let handed = told_to(&h, root);
        let relayed = handed.iter().filter(|(_, t)| t.contains("passed on by"));
        assert_eq!(relayed.count(), 1, "{handed:?}");
    }

    /// #2881: the order to decide is acted on and handed on, and reading it acks no card.
    #[test]
    fn the_order_to_decide_is_a_kind_that_acts() {
        let (lead, worker) = ("agent:h/s/lead", "agent:h/s/worker");
        let mut h = hub();
        let ask = lead_asks(&mut h, worker, Level::Implementer);
        match h.state.asks.get_mut(&ask) {
            Some(AskState::Open(a)) => a.rule = Some("product choice".into()),
            _ => panic!("open"),
        }
        h.state.roles.get_mut(worker).unwrap().lead = Some(lead.into());
        agent_up(&mut h, lead);
        agent_up(&mut h, worker);
        send_back(&mut h, &ask);
        let heard = told_to(&h, lead);
        assert_eq!(heard.len(), 1, "{heard:?}");
        assert_eq!(heard[0].0, "DECIDE");
        let mail = h.state.msgs();
        let order = mail.values().find(|m| m.to == lead).unwrap();
        assert!(!order.carries_answer() && !order.silent());
    }

    #[test]
    fn an_undo_after_the_send_is_refused_and_the_answer_stands() {
        let (mut h, t0) = (hub(), chrono::Utc::now());
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let id = held(&h.hold(&ask, "b", false, None, "p1", t0).unwrap());
        // At the deadline itself, before the loop came round: it is sent, then refused.
        assert!(matches!(
            h.undo(&ask, &id, t0 + secs(5)),
            Err(Reject::Conflict(_))
        ));
        assert_eq!(h.state.asks[&ask].answered().unwrap().answer, "b");
        assert_eq!(h.state.msgs().len(), 1);
    }

    #[test]
    fn an_undo_in_time_opens_the_ask_and_nothing_is_sent() {
        let (mut h, t0) = (hub(), chrono::Utc::now());
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let id = held(&h.hold(&ask, "b", false, None, "p1", t0).unwrap());
        assert!(matches!(
            h.undo(&ask, "another", t0),
            Err(Reject::Conflict(_))
        ));
        h.undo(&ask, &id, t0 + secs(4)).unwrap();
        h.send_due(t0 + secs(60));
        assert!(matches!(h.state.asks[&ask], AskState::Open(_)));
        assert!(h.state.msgs().is_empty());
        // The id of the undone press does not undo the next one.
        h.hold(&ask, "c", false, None, "p2", t0 + secs(61)).unwrap();
        assert!(matches!(
            h.undo(&ask, &id, t0 + secs(62)),
            Err(Reject::Conflict(_))
        ));
    }

    #[test]
    fn the_same_press_twice_is_one_also_after_the_send() {
        let (mut h, t0) = (hub(), chrono::Utc::now());
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let first = h.hold(&ask, "b", false, None, "p1", t0).unwrap();
        assert!(!first.duplicate);
        let events = h.events;
        for at in [1, 4] {
            let again = h.hold(&ask, "b", false, None, "p1", t0 + secs(at)).unwrap();
            assert!(again.duplicate);
            assert_eq!(again.hold, first.hold);
        }
        assert_eq!(h.events, events, "nothing more is written");
        let late = h.hold(&ask, "b", false, None, "p1", t0 + secs(6)).unwrap();
        assert_eq!((late.duplicate, &late.hold), (true, &first.hold));
        assert_eq!(h.state.msgs().len(), 1);
        for press in ["", &"x".repeat(65)] {
            assert!(matches!(
                h.hold(&ask, "c", false, Some("b"), press, t0 + secs(12)),
                Err(Reject::BadRequest(_))
            ));
        }
        h.hold(&ask, "c", false, Some("b"), &"x".repeat(64), t0 + secs(12))
            .unwrap();
    }

    #[test]
    fn a_held_change_names_the_answer_at_the_click_and_an_undo_restores_it() {
        let (mut h, t0) = (hub(), chrono::Utc::now());
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        h.answer(&ask, "a", false, None).unwrap();
        let before = h.state.asks[&ask].clone();
        for stale in [None, Some("b")] {
            assert!(matches!(
                h.hold(&ask, "c", false, stale, "p1", t0),
                Err(Reject::Conflict(_))
            ));
        }
        assert_eq!(h.state.asks[&ask], before);
        let id = held(&h.hold(&ask, "c", false, Some("a"), "p1", t0).unwrap());
        let item = h.state.inbox().remove(0);
        assert_eq!(item.answer.unwrap().answer, "a");
        assert_eq!(item.pending.unwrap().answer, "c");
        h.undo(&ask, &id, t0 + secs(1)).unwrap();
        assert_eq!(h.state.asks[&ask], before);
        h.hold(&ask, "c", false, Some("a"), "p2", t0).unwrap();
        h.send_due(t0 + secs(5));
        let a = h.state.asks[&ask].answered().unwrap();
        assert_eq!(h.state.msgs()[&a.msg].text, "c (replaces: a)");
    }

    #[test]
    fn a_withdrawal_ends_a_held_answer_and_nothing_is_sent() {
        let (mut h, t0) = (hub(), chrono::Utc::now());
        let lead = "agent:h/s/lead";
        let ask = lead_asks(&mut h, lead, Level::DomainLead);
        h.hold(&ask, "b", false, None, "p1", t0).unwrap();
        assert!(matches!(
            withdraw(&mut h, "agent:h/s/other", &ask),
            Err(Reject::Forbidden(_))
        ));
        // The hub takes none without words now (#2898); a log that has one folds as it did.
        assert!(matches!(
            withdraw(&mut h, lead, &ask),
            Err(Reject::Conflict(_))
        ));
        let gone = serde_json::from_value(json!({ "reason": "stale" })).unwrap();
        let gone = Envelope::new(agent(lead), "p", Known::AskWithdrawn(gone)).re(&ask);
        h.append(gone.into_event()).unwrap();
        h.send_due(t0 + secs(5));
        assert!(h.state.asks[&ask].withdrawal().is_some());
        assert!(h.state.msgs().is_empty());
    }

    #[test]
    fn a_hub_restart_keeps_the_deadline_and_sends_overdue_answers_once_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let open = || Hub::new(Store::open(&db).unwrap()).unwrap();
        let t0 = chrono::Utc::now();
        let (one, two) = {
            let mut h = open();
            let one = lead_asks(&mut h, "agent:h/s/one", Level::DomainLead);
            let two = lead_asks(&mut h, "agent:h/s/two", Level::DomainLead);
            h.hold(&two, "a", false, None, "p2", t0).unwrap();
            h.hold(&one, "b", false, None, "p1", t0 + secs(1)).unwrap();
            (one, two)
        };
        {
            let mut h = open();
            assert_eq!(
                h.state.asks[&two].pending().unwrap().hold.until,
                t0 + secs(5)
            );
            h.send_due(t0 + secs(4));
            assert!(h.state.msgs().is_empty(), "not before the deadline");
        }
        for _ in 0..2 {
            let mut h = open();
            h.send_due(t0 + secs(60));
            let sent: Vec<String> = h
                .store
                .after(None, 100)
                .unwrap()
                .into_iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::AskAnswered(_))))
                .filter_map(|e| e.re)
                .collect();
            assert_eq!(sent, [two.clone(), one.clone()]);
            assert_eq!(h.state.msgs().len(), 2);
        }
    }

    #[test]
    fn only_the_board_writes_a_held_or_an_undone_answer() {
        let mut h = hub();
        let lead = "agent:h/s/lead";
        let ask = lead_asks(&mut h, lead, Level::DomainLead);
        let human = Actor {
            kind: ActorKind::Human,
            id: "human:board".into(),
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        for who in [agent(lead), host, human] {
            for body in [
                Known::AnswerHeld(AnswerHeld {
                    avoidable: None,
                    answer: "b".into(),
                    approve: false,
                    replaces: None,
                    press: "p".into(),
                    until: chrono::Utc::now(),
                }),
                Known::AnswerUndone(AnswerUndone { held: "x".into() }),
            ] {
                let e = Envelope::new(who.clone(), "p", body).re(&ask);
                assert!(matches!(
                    h.submit(&serde_json::to_value(e).unwrap()),
                    Err(Reject::Forbidden(_))
                ));
            }
        }
        assert!(matches!(h.state.asks[&ask], AskState::Open(_)));
    }

    /// #1269 over HTTP: the Bearer token alone, a reload right after the press, a second device,
    /// an Undo, a late one, and the loop that sends.
    #[tokio::test]
    async fn a_press_survives_a_reload_and_the_first_device_wins() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let shared: Shared = Arc::new(Mutex::new(h));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("tokens");
        std::fs::write(&table, "host:h hosttok\nagent:h agenttok\n").unwrap();
        let app = router_shared(shared.clone(), Tokens::load("tok".into(), &table).unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let post = async |path: &str, token: &str, body: Value| {
            let r = http
                .post(format!("{base}{path}"))
                .bearer_auth(token)
                .json(&body)
                .send()
                .await
                .unwrap();
            let status = r.status().as_u16();
            (status, r.json::<Value>().await.unwrap())
        };
        let board = async || {
            let r = http.get(format!("{base}/board")).bearer_auth("tok").send();
            r.await.unwrap().json::<Value>().await.unwrap()
        };
        let time = |v: &Value| {
            v.as_str()
                .unwrap()
                .parse::<chrono::DateTime<chrono::Utc>>()
                .unwrap()
        };
        let press = |id: &str, answer: &str| json!({ "ask": ask, "answer": answer, "hold": true, "press": id });

        // Bearer only: no token in the URL or a cookie, and not a host's or an agent's.
        for path in ["/board/answer", "/board/undo"] {
            let r = http
                .post(format!("{base}{path}?token=tok"))
                .header(header::COOKIE, "token=tok")
                .json(&press("p1", "b"))
                .send();
            assert_eq!(r.await.unwrap().status(), 401);
            for t in ["hosttok", "agenttok"] {
                let body =
                    json!({ "ask": ask, "answer": "b", "hold": true, "press": "p1", "held": "x" });
                assert_eq!(post(path, t, body).await.0, 403);
            }
        }

        // The board is read and cached first; the press shows on the very next read.
        assert!(board().await["inbox"][0]["pending"].is_null());
        let (status, first) = post("/board/answer", "tok", press("p1", "b")).await;
        assert_eq!(status, 200);
        assert_eq!(time(&first["until"]) - time(&first["now"]), secs(5));
        let b = board().await;
        let pending = b["inbox"][0]["pending"].clone();
        assert_eq!(pending["answer"], "b");
        assert_eq!(pending["held"], first["held"]);
        assert_eq!(pending["until"], first["until"]);
        assert!(b["inbox"][0]["answer"].is_null());
        // A cached body still carries this read's clock.
        let events = shared.lock().unwrap().events;
        assert!(time(&board().await["now"]) > time(&b["now"]));
        assert_eq!(shared.lock().unwrap().events, events);

        let (status, again) = post("/board/answer", "tok", press("p1", "b")).await;
        assert_eq!((status, &again["held"]), (200, &first["held"]));
        assert_eq!(again["until"], first["until"]);
        assert!(again["now"].is_string());

        // The second device hears what stands, with a hold or without.
        for body in [press("p2", "c"), json!({ "ask": ask, "answer": "c" })] {
            let (status, no) = post("/board/answer", "tok", body).await;
            assert_eq!((status, &no["pending"]), (409, &pending));
            assert!(no["error"].is_string() && no["now"].is_string());
        }

        let undo = json!({ "ask": ask, "held": first["held"] });
        let (status, ok) = post("/board/undo", "tok", undo.clone()).await;
        assert_eq!((status, &ok["undone"]), (200, &json!(true)));
        assert!(ok["now"].is_string());
        assert!(board().await["inbox"][0]["pending"].is_null());

        // Pressed 10 s ago by the hub's clock: the loop sends it, and the Undo is too late.
        let old = shared
            .lock()
            .unwrap()
            .hold(&ask, "c", false, None, "p3", chrono::Utc::now() - secs(5))
            .unwrap();
        let sender = tokio::spawn(send_due_forever(shared.clone()));
        tokio::time::timeout(Duration::from_secs(5), async {
            while board().await["inbox"][0]["answer"].is_null() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the loop sends it");
        sender.abort();
        let (status, late) = post(
            "/board/undo",
            "tok",
            json!({ "ask": ask, "held": held(&old) }),
        )
        .await;
        assert_eq!((status, &late["answer"]), (409, &json!("c")));
        assert!(late["at"].is_string() && late["now"].is_string());
    }

    /// #2898: over HTTP: a card in its Undo time, of a first press or of a change, is not
    /// withdrawn without words; after the Undo it is, and after the send it is answered.
    #[tokio::test]
    async fn an_answer_in_its_undo_time_is_not_withdrawn_away() {
        let lead = "agent:h/s/lead";
        for (changes, undone) in [(false, true), (false, false), (true, true), (true, false)] {
            let at = format!("a change: {changes}, undone: {undone}");
            let shared: Shared = Arc::new(Mutex::new(hub()));
            let ask = lead_asks(&mut shared.lock().unwrap(), lead, Level::DomainLead);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let app = router_shared(shared.clone(), Tokens::new("tok".into()));
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let http = reqwest::Client::new();
            let post = async |path: &str, body: Value| {
                let sent = http.post(format!("{base}{path}")).bearer_auth("tok");
                let r = sent.json(&body).send().await.unwrap();
                (r.status().as_u16(), r.json::<Value>().await.unwrap())
            };
            let withdraw = async || {
                let data = json!({ "reason": "stale" });
                let body = Known::AskWithdrawn(serde_json::from_value(data).unwrap());
                let e = Envelope::new(agent(lead), "p", body).re(&ask);
                let (status, said) = post("/events", serde_json::to_value(e).unwrap()).await;
                (
                    status,
                    said["error"].as_str().unwrap_or_default().to_string(),
                )
            };
            let card = || shared.lock().unwrap().state.asks[&ask].clone();
            if changes {
                let first = json!({ "ask": ask, "answer": "a" });
                assert_eq!(post("/board/answer", first).await.0, 200, "{at}");
            }
            let mut press = json!({ "ask": ask, "answer": "b", "hold": true, "press": "p1" });
            if changes {
                press["replaces"] = "a".into();
            }
            let (status, first) = post("/board/answer", press).await;
            assert_eq!(status, 200, "{at}: {first}");
            let before = card();
            assert_eq!(before.pending().unwrap().prior.is_some(), changes, "{at}");
            let being = format!("{ask} {}", crate::state::BEING_ANSWERED);
            assert_eq!(withdraw().await, (409, being), "{at}");
            assert_eq!(card(), before, "{at}: the card is as it was");
            let answered = (409, format!("{ask} is already answered"));
            if undone {
                let undo = json!({ "ask": ask, "held": first["held"] });
                assert_eq!(post("/board/undo", undo).await.0, 200, "{at}");
                match changes {
                    true => assert_eq!(withdraw().await, answered, "{at}"),
                    false => assert_eq!(withdraw().await.0, 200, "{at}"),
                }
            } else {
                let late = chrono::Utc::now() + secs(6);
                assert!(shared.lock().unwrap().send_due(late));
                assert_eq!(withdraw().await, answered, "{at}");
            }
        }
    }

    /// #3035: "Start without questions" goes in with the text; refused while goals are not asked about.
    #[tokio::test]
    async fn a_task_sent_without_questions_is_remembered() {
        let shared: Shared = Arc::new(Mutex::new(hub()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let tokens = Tokens::load("tok".into(), std::path::Path::new("/nonexistent")).unwrap();
        let app = router_shared(shared.clone(), tokens);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        {
            let mut h = shared.lock().unwrap();
            let role = declares("agent:h/s/root", Level::RootCoordinator, None);
            h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        }
        presence(
            &mut shared.lock().unwrap(),
            "agent:h/s/root",
            Some(AgentState::Idle),
        );
        let post = async |press: &str| {
            reqwest::Client::new()
                .post(format!("{base}/board/task"))
                .bearer_auth("tok")
                .json(&json!({ "text": "Gifts", "press": press, "without_questions": true }))
                .send()
                .await
                .unwrap()
        };
        shared.lock().unwrap().state.stages_off = true;
        assert_eq!(post("p1").await.status(), StatusCode::CONFLICT);
        assert!(shared.lock().unwrap().state.no_questions.is_empty());
        shared.lock().unwrap().state.stages_off = false;
        let said: Value = post("p1").await.json().await.unwrap();
        let id = said["id"].as_str().unwrap().to_string();
        assert!(
            shared.lock().unwrap().state.no_questions.contains(&id),
            "{said}"
        );
        assert_eq!(post("p1").await.status(), StatusCode::OK);
        let log = shared.lock().unwrap().store.all().unwrap();
        let written = log
            .iter()
            .filter(|e| serde_json::to_value(e).unwrap()["type"] == "goal.no_questions");
        assert_eq!(written.count(), 1, "the same press again writes nothing");
    }

    /// #1496: the board's task field over HTTP: who gets it, one press once, what it refuses,
    /// and what the board says became of it.
    #[tokio::test]
    async fn a_task_from_the_board_reaches_the_coordinator_once() {
        let root = "agent:h/s/root";
        let shared: Shared = Arc::new(Mutex::new(hub()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("tokens");
        std::fs::write(&table, "host:h hosttok\nagent:h agenttok\n").unwrap();
        let app = router_shared(shared.clone(), Tokens::load("tok".into(), &table).unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let post = async |token: &str, text: &str, press: &str| {
            let r = http
                .post(format!("{base}/board/task"))
                .bearer_auth(token)
                .json(&json!({ "text": text, "press": press }))
                .send()
                .await
                .unwrap();
            let status = r.status().as_u16();
            (status, r.json::<Value>().await.unwrap())
        };
        let given = async || {
            let r = http.get(format!("{base}/board")).bearer_auth("tok").send();
            r.await.unwrap().json::<Value>().await.unwrap()["given"].clone()
        };
        let events = || shared.lock().unwrap().events;

        assert_eq!(post("wrong", "do it", "p0").await.0, 401);
        for t in ["hosttok", "agenttok"] {
            assert_eq!(post(t, "do it", "p0").await.0, 403);
        }
        // No coordinator, also when one holds the role but is not up.
        let (status, no) = post("tok", "do it", "p0").await;
        assert_eq!(status, 409);
        assert!(
            no["error"]
                .as_str()
                .unwrap()
                .contains("agent-fleet coordinator")
        );
        {
            let mut h = shared.lock().unwrap();
            let role = declares(root, Level::RootCoordinator, None);
            h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        }
        assert_eq!(post("tok", "do it", "p0").await.0, 409);
        assert!(given().await["coordinator"].is_null());
        presence(&mut shared.lock().unwrap(), root, Some(AgentState::Idle));
        assert_eq!(given().await["coordinator"], root);

        let before = events();
        for (text, why) in [("  \n ", "empty"), (&"x".repeat(MAX_EVENT_BYTES), "limit")] {
            let (status, no) = post("tok", text, "p1").await;
            assert_eq!(status, 400);
            assert!(no["error"].as_str().unwrap().contains(why), "{no}");
        }
        assert_eq!(post("tok", "do it", "").await.0, 400);
        assert_eq!(events(), before);

        let (status, first) = post("tok", " fix the login\nand test it ", "p1").await;
        assert_eq!((status, &first["duplicate"]), (200, &json!(false)));
        let (status, again) = post("tok", "fix the login\nand test it", "p1").await;
        assert_eq!(
            (status, &again["id"], &again["duplicate"]),
            (200, &first["id"], &json!(true))
        );
        assert_eq!(events(), before + 1);
        let id = first["id"].as_str().unwrap();
        {
            let h = shared.lock().unwrap();
            let msg = &h.state.mail[id].msg;
            assert_eq!(
                (msg.from.as_str(), msg.kind.as_str(), msg.text.as_str()),
                (event::BOARD_ACTOR, "TASK", "fix the login\nand test it")
            );
            assert_eq!(h.state.recipient(&msg.to), Some(root));
        }
        let sent = given().await["sent"][0].clone();
        assert_eq!(
            (&sent["id"], &sent["press"], &sent["state"]),
            (&first["id"], &json!("p1"), &json!("sent"))
        );
        let move_to = |body: Known, actor: Actor| {
            let e = Envelope::new(actor, "p", body).re(id);
            let mut h = shared.lock().unwrap();
            h.submit(&serde_json::to_value(e).unwrap()).unwrap();
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        move_to(
            Known::MsgDelivered(MsgDelivered {
                to: root.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: None,
                ack: true,
                session: None,
                taken: false,
            }),
            host,
        );
        assert_eq!(given().await["sent"][0]["state"], "delivered");
        move_to(Known::MsgRead(event::MsgRead {}), agent(root));
        assert_eq!(given().await["sent"][0]["state"], "read");
        assert_eq!(given().await["sent"][0]["outcome"], "unlinked");

        // The coordinator passes it on: the agent shows under the task (#1535).
        let worker = "agent:h/s/worker";
        presence(
            &mut shared.lock().unwrap(),
            worker,
            Some(AgentState::Working),
        );
        let go = Envelope::new(
            agent(root),
            "p",
            Known::MsgSent(event::MsgSent {
                to: worker.into(),
                kind: "GO".into(),
                reference: id.into(),
                text: "fix it".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        {
            let mut h = shared.lock().unwrap();
            h.submit(&serde_json::to_value(go).unwrap()).unwrap();
        }
        let sent = given().await["sent"][0].clone();
        assert_eq!(sent["outcome"], "working");
        assert_eq!(
            sent["agents"],
            json!([{"id": worker, "by": root, "host": "h", "state": "working", "tasks": []}])
        );
        shared.lock().unwrap().state.mail.remove(id);
        let kept = given().await["sent"][0].clone();
        assert_eq!(
            (&kept["text"], &kept["state"]),
            (&json!("fix the login\nand test it"), &json!("read")),
            "listed while its work is unfinished"
        );

        // #1971: done, it leaves after a while; the operator clears a line at once.
        let listed = |h: &Hub, after| {
            h.given(chrono::Utc::now() + after)["sent"]
                .as_array()
                .unwrap()
                .len()
        };
        {
            let mut h = shared.lock().unwrap();
            let now = chrono::Utc::now();
            h.state.given_work.get_mut(id).unwrap().finished_at = Some(now);
            assert_eq!(listed(&h, chrono::Duration::minutes(9)), 1);
            assert_eq!(listed(&h, DONE_SHOWN), 0);
            assert!(h.dismiss("nothing", now).is_err(), "only a listed one");
        }
        let dismiss = async |token: &str, id: &str| {
            let r = http
                .post(format!("{base}/board/dismiss"))
                .bearer_auth(token)
                .json(&json!({ "id": id }))
                .send();
            r.await.unwrap().status().as_u16()
        };
        assert_eq!(dismiss("hosttok", id).await, 403);
        assert_eq!(given().await["sent"].as_array().unwrap().len(), 1);
        let before = events();
        // The board that was just read is cached: the next read shows it gone all the same.
        assert_eq!(dismiss("tok", id).await, 200);
        assert_eq!(given().await["sent"], json!([]));
        assert_eq!(dismiss("tok", id).await, 200, "again is fine");
        assert_eq!(events(), before, "nothing about the work changes");
        assert!(shared.lock().unwrap().state.given_work.contains_key(id));

        // The fold drops an ended tell after a day: the log still refuses a second one.
        shared.lock().unwrap().state.mail.clear();
        let before = events();
        let (status, late) = post("tok", "fix the login", "p1").await;
        assert_eq!((status, &late["duplicate"]), (200, &json!(true)));
        assert_eq!(events(), before);
    }

    /// #2192: tasks from chats take none of the board's three lines.
    #[test]
    fn a_chat_s_tasks_are_not_in_the_board_s_list() {
        let mut h = hub();
        let root = "agent:h/s/root";
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        let now = chrono::Utc::now();
        for i in 1..=3 {
            h.give("mine", &format!("p{i}"), now).unwrap();
        }
        for i in 1..=3 {
            let chat = format!("agent:h/chat/{i}");
            let task = Known::MsgSent(event::MsgSent {
                to: event::COORDINATOR.into(),
                kind: BOARD_TASK.into(),
                reference: format!("chat:{i}"),
                text: "theirs".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let task = Envelope::new(agent(&chat), "p", task);
            h.submit(&serde_json::to_value(task).unwrap()).unwrap();
        }
        assert_eq!(h.state.given_work.len(), 6);
        let given = h.given(chrono::Utc::now());
        let texts: Vec<&Value> = given["sent"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| &t["text"])
            .collect();
        assert_eq!(texts, ["mine", "mine", "mine"]);
    }

    /// #2823: the person's answer to one lead's question to another reaches both, and whom its
    /// reminders had reached above the other.
    #[test]
    fn an_answer_between_the_leads_tells_the_one_it_waited_on() {
        use crate::state::Reminder;
        let (root, asker, other) = ("agent:h/s/root", "agent:h/s/a", "agent:h/s/b");
        let project = "agent:h/s/pl";
        let rung = chrono::Utc::now();
        let cases = [
            (Reminder::default(), vec![other]),
            (
                Reminder::Raised {
                    tell: "t".into(),
                    at: rung,
                },
                vec![other, project],
            ),
            (
                Reminder::Escalated {
                    tell: None,
                    at: None,
                },
                vec![other, root, project],
            ),
        ];
        // The project lead: somebody else, the one asked, the one who asks.
        let leads = [project, other, asker];
        for ((reminder, mut hear), leads) in
            (cases.into_iter()).flat_map(|c| leads.map(|l| (c.clone(), l)))
        {
            if leads != project {
                hear.retain(|who| *who != project);
            }
            let mut h = hub();
            for (who, level) in [
                (root, Level::RootCoordinator),
                (asker, Level::DomainLead),
                (other, Level::DomainLead),
                (project, Level::DomainLead),
            ] {
                let role = declares(who, level, None);
                h.submit(&serde_json::to_value(role).unwrap()).unwrap();
                presence(&mut h, who, Some(AgentState::Idle));
            }
            h.state.project_leads.insert("p".into(), leads.into());
            let q = serde_json::json!({ "question": "keep it?", "addressee": other });
            let body = Known::AskRaised(serde_json::from_value(q).unwrap());
            let e = Envelope::new(agent(asker), "p", body).task("task:p/1");
            let ask = h.submit(&serde_json::to_value(e).unwrap()).unwrap().id;
            let Some(AskState::Open(open)) = h.state.asks.get_mut(&ask) else {
                panic!("open");
            };
            open.reminder = reminder.clone();
            h.answer(&ask, "keep it", false, None).unwrap();
            let mail = h.state.mail.values();
            let mut told: Vec<_> = mail
                .filter(|m| m.msg.reference == ask && m.msg.from == event::BOARD_ACTOR)
                .map(|m| (m.msg.to.as_str(), m.msg.kind.as_str()))
                .collect();
            told.sort();
            let mut expected: Vec<_> = hear.iter().map(|who| (*who, "FYI")).collect();
            expected.push((asker, "ANSWER"));
            expected.sort();
            assert_eq!(told, expected, "{reminder:?}, project lead {leads}");
        }
    }

    /// #2192: the chat that handed a task in closes a question of it with the person's words; the
    /// list of what it may close, one field at a time.
    #[test]
    fn a_chat_closes_only_an_allowed_question_of_its_own_task() {
        let mut h = hub();
        let (root, lead) = ("agent:h/s/root", "agent:h/s/lead");
        let (chat, other) = ("agent:h/chat/abc", "agent:h/chat/xyz");
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        let role = declares(lead, Level::DomainLead, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        let tell = |h: &mut Hub, from: &str, to: &str, kind: &str, reference: &str| {
            let body = Known::MsgSent(event::MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: reference.into(),
                text: "work".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let e = Envelope::new(agent(from), "p", body);
            h.submit(&serde_json::to_value(e).unwrap()).unwrap().id
        };
        let task = tell(&mut h, chat, event::COORDINATOR, BOARD_TASK, "chat:abc");
        tell(&mut h, other, event::COORDINATOR, BOARD_TASK, "chat:xyz");
        presence(&mut h, lead, Some(AgentState::Idle));
        tell(&mut h, root, lead, "GO", &task);
        let card = |extra: serde_json::Value| {
            let mut card = serde_json::json!({ "question": "which?", "rule": "product choice" });
            for (k, v) in extra.as_object().unwrap() {
                card[k] = v.clone();
            }
            card
        };
        let close = |h: &mut Hub, by: &str, ask: &str, answer: Option<&str>| {
            let body = Known::AskWithdrawn(AskWithdrawn {
                answer: answer.map(str::to_string),
                reason: "r".into(),
                standing: None,
                quoted: None,
            });
            let e = Envelope::new(agent(by), "p", body).re(ask);
            h.submit(&serde_json::to_value(e).unwrap())
        };
        let raise = |h: &mut Hub, who: &str, card: serde_json::Value| {
            let body = Known::AskRaised(serde_json::from_value(card).unwrap());
            let e = Envelope::new(agent(who), "p", body).task("task:p/1");
            h.submit(&serde_json::to_value(e).unwrap()).unwrap().id
        };
        let refused = |result: Result<Accepted, Reject>| match result {
            Err(Reject::Forbidden(why)) => why,
            r => panic!("not refused: {:?}", r.map(|a| a.id)),
        };
        for (extra, why) in [
            (serde_json::json!({ "rule": "merge approval" }), "rule"),
            (serde_json::json!({ "rule": "money" }), "rule"),
            (
                serde_json::json!({ "rule": "deleting or irreversible" }),
                "rule",
            ),
            (serde_json::json!({ "rule": "deploy or release" }), "rule"),
            (serde_json::json!({ "rule": "a rule of my own" }), "rule"),
            (serde_json::json!({ "rule": null }), "rule"),
            (
                serde_json::json!({ "context": "- x\n$ h: rm x" }),
                "command",
            ),
            (
                serde_json::json!({ "note_options": ["yes"], "options": ["yes"] }),
                "note",
            ),
        ] {
            let id = raise(&mut h, lead, card(extra.clone()));
            let said = refused(close(&mut h, chat, &id, Some("blue")));
            assert!(
                said.contains(WAITS_FOR_PRESS) && said.contains(why),
                "{extra}: {said}"
            );
            // Without the words it is not withdrawn by a chat either.
            refused(close(&mut h, chat, &id, None));
        }
        let id = raise(&mut h, lead, card(serde_json::json!({})));
        for blank in [None, Some(""), Some("  \n")] {
            assert!(refused(close(&mut h, chat, &id, blank)).contains("words"));
        }
        assert!(refused(close(&mut h, other, &id, Some("blue"))).contains("not a question of"));
        // Another agent's question is not of this task.
        let stranger = raise(&mut h, "agent:h/s/other", card(serde_json::json!({})));
        refused(close(&mut h, chat, &stranger, Some("blue")));
        // One that waits on an agent is that agent's.
        let asked = raise(&mut h, lead, card(serde_json::json!({ "addressee": root })));
        assert!(refused(close(&mut h, chat, &asked, Some("blue"))).contains("an agent"));

        // A card about a pull request, however the repository is written.
        h.state.prs.insert("o/r#7".into(), Default::default());
        let about = raise(
            &mut h,
            lead,
            card(serde_json::json!({ "reference": "O/R#7" })),
        );
        assert!(refused(close(&mut h, chat, &about, Some("blue"))).contains("pull request"));
        // A host's card, about work of this task.
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let body = Known::AskRaised(serde_json::from_value(card(serde_json::json!({}))).unwrap());
        let e = Envelope::new(host, "p", body).task("task:p/1");
        let of_host = h.submit(&serde_json::to_value(e).unwrap()).unwrap().id;
        refused(close(&mut h, chat, &of_host, Some("blue")));
        assert!(
            h.state
                .refuses_chat_answer(chat, &of_host, Some("x"))
                .is_some()
        );

        // A question passed on is read for its rule and its pull request as the card is.
        let worker = "agent:h/s/worker";
        for (extra, why) in [
            (serde_json::json!({ "rule": "merge approval" }), "rule"),
            (serde_json::json!({ "reference": "o/r#7" }), "pull request"),
        ] {
            let mut question = serde_json::json!({ "question": "may I?", "addressee": lead });
            for (k, v) in extra.as_object().unwrap() {
                question[k] = v.clone();
            }
            let question = raise(&mut h, worker, question);
            let passing = raise(
                &mut h,
                lead,
                card(serde_json::json!({ "passes": [question] })),
            );
            let said = refused(close(&mut h, chat, &passing, Some("blue")));
            assert!(said.contains(why), "{extra}: {said}");
        }

        close(&mut h, chat, &id, Some("blue, \"like\" $HOME")).unwrap();
        let Some(crate::state::AskState::Withdrawn(w)) = h.state.asks.get(&id) else {
            panic!("open");
        };
        assert_eq!(
            (w.by.as_str(), w.answer.as_deref()),
            (chat, Some("blue, \"like\" $HOME"))
        );
        let heard: Vec<_> = h
            .state
            .mail
            .values()
            .filter(|m| m.msg.reference == id)
            .collect();
        let [heard] = heard.as_slice() else {
            panic!("{} tells", heard.len());
        };
        assert_eq!(
            (heard.msg.to.as_str(), heard.msg.kind.as_str()),
            (lead, "ANSWER")
        );
        let text = &heard.msg.text;
        assert!(
            text.contains("answered from the chat agent:h/chat/abc"),
            "{text}"
        );
        assert!(
            text.ends_with("blue, \"like\" $HOME") && !text.contains("operator"),
            "{text}"
        );
        let Err(Reject::Conflict(why)) = close(&mut h, chat, &id, Some("green")) else {
            panic!("answered twice");
        };
        assert!(
            why.contains("already answered in chat") && why.contains("blue"),
            "{why}"
        );
        // The card says it was the chat, and so does the command before it asks the hub.
        let card = crate::ui::Card::of(&h.state, &id, chrono::Utc::now()).unwrap();
        assert!(
            card.text()
                .contains(&format!("answered from the chat {chat}:"))
        );
        assert!(h.state.closed_how(&id).unwrap().contains("blue"));
    }

    /// #2151: setup's test leaves the list of chats once its report names a card, and stays
    /// out once the card is answered; a report that names none is listed.
    #[test]
    fn a_setup_test_told_as_a_card_is_not_listed_too() {
        let mut h = hub();
        let (root, chat) = ("agent:h/s/root", "agent:h/chat/setuptestab");
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        let now = chrono::Utc::now();
        let tell = |h: &mut Hub, from: &str, to: &str, kind: &str, reference: &str, text: &str| {
            let body = Known::MsgSent(event::MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: reference.into(),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let e = Envelope::new(agent(from), "p", body);
            h.submit(&serde_json::to_value(e).unwrap()).unwrap().id
        };
        let listed = |h: &Hub| {
            let chats = h.given(chrono::Utc::now());
            chats["chats"]["tasks"].as_array().map_or(0, Vec::len)
        };
        let text = crate::state::chat_task_text("o/r", "read it", None);
        let to = event::COORDINATOR;
        let task = tell(&mut h, chat, to, BOARD_TASK, "chat:setuptestab", &text);
        assert_eq!(listed(&h), 1);
        let body = json!({ "question": "Right?", "rule": "setup's test" });
        let body = Known::AskRaised(serde_json::from_value(body).unwrap());
        let e = Envelope::new(agent(root), "p", body).task("task:p/1");
        let card = h.submit(&serde_json::to_value(e).unwrap()).unwrap().id;
        tell(&mut h, root, event::BOARD_ACTOR, "DONE", &task, &card);
        assert!(h.given(now).get("chats").is_none(), "the card alone");
        let other = tell(&mut h, chat, to, BOARD_TASK, "chat:setuptestab", &text);
        tell(
            &mut h,
            root,
            event::BOARD_ACTOR,
            "DONE",
            &other,
            "it failed",
        );
        assert_eq!(listed(&h), 1);
    }

    /// #2192: the board's list of chats, and "This was not me".
    #[test]
    fn the_person_takes_back_an_answer_a_chat_gave() {
        let mut h = hub();
        let (root, lead, chat) = ("agent:h/s/root", "agent:h/s/lead", "agent:h/chat/abc");
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        for asker in [lead, "agent:h/s/gone"] {
            let role = declares(asker, Level::DomainLead, None);
            h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        }
        presence(&mut h, root, Some(AgentState::Idle));
        let now = chrono::Utc::now();
        assert!(h.given(now).get("chats").is_none(), "nothing of a chat");
        let tell = |h: &mut Hub, from: &str, to: &str, kind: &str, reference: &str, text: &str| {
            let body = Known::MsgSent(event::MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: reference.into(),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let e = Envelope::new(agent(from), "p", body);
            h.submit(&serde_json::to_value(e).unwrap()).unwrap().id
        };
        let text = crate::state::chat_task_text("o/shop", "dark mode\nplease", Some("n"));
        let task = tell(
            &mut h,
            chat,
            event::COORDINATOR,
            BOARD_TASK,
            "chat:abc",
            &text,
        );
        let listed = h.given(now)["chats"]["tasks"][0].clone();
        assert_eq!(
            (listed["words"].as_str(), listed["repo"].as_str()),
            (Some("dark mode"), Some("o/shop"))
        );
        presence(&mut h, lead, Some(AgentState::Idle));
        tell(&mut h, root, lead, "GO", &task, "go");
        // The asker was never up: its card goes to the coordinator.
        let gone = "agent:h/s/gone";
        let body = Known::AskRaised(
            serde_json::from_value(
                serde_json::json!({ "question": "which?", "rule": "product choice" }),
            )
            .unwrap(),
        );
        for asker in [lead, gone] {
            let e = Envelope::new(agent(asker), "p", body.clone()).task("task:p/1");
            let card = h.submit(&serde_json::to_value(e).unwrap()).unwrap().id;
            if asker == gone {
                tell(&mut h, root, gone, "GO", &task, "go");
            }
            let words = Known::AskWithdrawn(AskWithdrawn {
                answer: Some("blue".into()),
                reason: "r".into(),
                standing: None,
                quoted: None,
            });
            let e = Envelope::new(agent(chat), "p", words).re(&card);
            h.submit(&serde_json::to_value(e).unwrap()).unwrap();
            let of = |h: &Hub| {
                h.given(chrono::Utc::now())["chats"]["answered"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|a| a["ask"] == card.as_str())
                    .unwrap()
                    .clone()
            };
            assert_eq!(of(&h)["again"], false);
            h.retake(&card, chrono::Utc::now()).unwrap();
            assert_eq!(of(&h)["again"], true);
            let mail = h.state.mail.len();
            h.retake(&card, chrono::Utc::now()).unwrap();
            assert_eq!(h.state.mail.len(), mail, "a second press writes nothing");
            let line = "- Asked again: you said the answer from the chat was not yours.";
            let owner = if asker == gone { root } else { lead };
            let new: Vec<_> = h
                .state
                .asks
                .iter()
                .filter_map(|(id, a)| match a {
                    crate::state::AskState::Open(a)
                        if a.by == owner
                            && a.context.as_deref().is_some_and(|c| c.ends_with(line)) =>
                    {
                        Some((id.clone(), a.clone()))
                    }
                    _ => None,
                })
                .collect();
            let [(id, again)] = new.as_slice() else {
                panic!("{} cards", new.len());
            };
            assert_eq!(again.rule, None);
            assert!(
                h.state.needs_press("agent:h/s/other", id),
                "waits for the person"
            );
            assert!(
                h.state.refuses_chat_answer(chat, id, Some("x")).is_some(),
                "nor may the chat close it again"
            );
            let heard = h
                .state
                .mail
                .values()
                .filter(|m| m.msg.reference == card && m.msg.from == event::BOARD_ACTOR);
            let heard: Vec<_> = heard.map(|m| (&m.msg.kind, &m.msg.text)).collect();
            assert!(!heard.is_empty() && heard.iter().all(|(k, _)| *k == "CHANGES"));
            assert!(heard[0].1.contains("stop acting on it"), "{}", heard[0].1);
        }
        h.dismiss(&task, now).unwrap();
        assert_eq!(h.given(now)["chats"]["tasks"], serde_json::json!([]));
    }

    /// #1902: the board's offer for a repository follows the press, then the agent `repo sample`
    /// would find, however many tasks came after, and comes back when that agent is gone.
    #[test]
    fn a_repository_on_the_board_names_its_scripts_agent() {
        let mut h = hub();
        let root = "agent:h/s/root";
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let health = serde_json::from_value(json!({
            "host": "h", "disk_free": 1, "disk_total": 1, "agents": 1, "repos": ["o/shop"] }))
        .unwrap();
        let health = Envelope::new(host, "p", Known::HostHealth(health));
        h.submit(&serde_json::to_value(health).unwrap()).unwrap();
        let t0 = chrono::Utc::now();
        let row = |h: &Hub| h.given(chrono::Utc::now())["repos"][0].clone();
        assert_eq!(row(&h)["hosts"], json!(["h"]));
        // The host's session is the project of its report (#1902).
        let refused = |s| crate::spawn::session_refused(&h.state, "h", s);
        assert_eq!(refused("p"), None);
        assert!(refused("s").unwrap().contains("runs herdr session `p`"));
        assert_eq!(crate::spawn::session_refused(&h.state, "other", "s"), None);
        assert_eq!(row(&h)["has"], false);
        assert_eq!(
            (&row(&h)["agent"], &row(&h)["waits"]),
            (&Value::Null, &Value::Null)
        );
        let text = "Set up o/shop for the fleet on h: start one agent";
        h.give(text, "p1", t0).unwrap();
        // A second browser's press while the first is open.
        let again = h.give(text, "q1", t0 + secs(1));
        assert!(matches!(again, Err(Reject::Conflict(_))), "{again:?}");
        for n in 2..6 {
            h.give("other work", &format!("p{n}"), t0 + secs(n))
                .unwrap();
        }
        assert_eq!(row(&h)["waits"], "p1");

        let name = crate::repo_scripts::sample_name("o/shop");
        let worker = format!("agent:h/s/{name}");
        let request = serde_json::from_value(json!({
            "host": "h", "repo": "o/shop", "issue": null, "agent": worker, "name": name,
            "session": "s", "branch": name, "profile": "p", "brief": "b", "why": "",
        }))
        .unwrap();
        let spawn = Envelope::new(agent(root), "p", Known::SpawnRequested(Box::new(request)));
        h.submit(&serde_json::to_value(spawn).unwrap()).unwrap();
        presence(&mut h, &worker, Some(AgentState::Working));
        assert_eq!(row(&h)["agent"], json!(worker));
        assert_eq!(row(&h)["waits"], Value::Null);
        let again = h.give(text, "q2", chrono::Utc::now());
        assert!(matches!(again, Err(Reject::Conflict(_))), "{again:?}");

        // A host that looked says so; a later report that did not look keeps the answer.
        for (found, has) in [
            (Some(vec!["o/shop"]), true),
            (None, true),
            (Some(vec![]), false),
        ] {
            let report = serde_json::from_value(json!({ "host": "h", "disk_free": 1,
                "disk_total": 1, "agents": 1, "repos": ["o/shop"], "with_cleanup": found }))
            .unwrap();
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let report = Envelope::new(actor, "p", Known::HostHealth(report));
            h.submit(&serde_json::to_value(report).unwrap()).unwrap();
            assert_eq!(row(&h)["has"], has, "{found:?}");
        }

        // A host that does not serve the repository has no say, nor has one gone quiet.
        let other = serde_json::from_value(json!({ "host": "far", "disk_free": 1,
            "disk_total": 1, "agents": 0, "repos": ["o/other"], "with_cleanup": ["o/shop"] }))
        .unwrap();
        let actor = Actor {
            kind: ActorKind::Host,
            id: "host:far".into(),
        };
        let other = Envelope::new(actor, "p", Known::HostHealth(other));
        h.submit(&serde_json::to_value(other).unwrap()).unwrap();
        let shop = |h: &Hub, at| {
            let repos = h.given(at)["repos"].clone();
            let rows = repos.as_array().unwrap().iter();
            rows.filter(|r| r["repo"] == "o/shop")
                .map(|r| r["has"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(shop(&h, chrono::Utc::now()), [json!(false)]);

        presence(&mut h, &worker, None);
        let gone = chrono::Utc::now() + chrono::Duration::hours(1);
        let after = h.given(gone)["repos"][0].clone();
        assert_eq!(
            (&after["agent"], &after["waits"]),
            (&Value::Null, &Value::Null)
        );
        // With that agent gone, the ask can be made again.
        h.give(text, "q3", gone).unwrap();
    }

    /// #1902: the coordinator answers a task that needs no work; the first answer stands.
    #[test]
    fn the_coordinator_answers_a_board_task_once() {
        let mut h = hub();
        let root = "agent:h/s/root";
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        let t0 = chrono::Utc::now();
        let asked = t0 - chrono::Duration::hours(2);
        h.give("set it up", "p1", asked).unwrap();
        let tell = |h: &mut Hub, from: &str, kind: &str, reference: &str, text: &str| {
            let e = Envelope::new(
                agent(from),
                "s",
                Known::MsgSent(event::MsgSent {
                    to: event::BOARD_ACTOR.into(),
                    kind: kind.into(),
                    reference: reference.into(),
                    text: text.into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            );
            h.submit(&serde_json::to_value(e).unwrap())
        };
        let long = "x".repeat(crate::state::MAX_REPORT + 1);
        for (from, kind, reference, text) in [
            ("agent:h/s/a", "DONE", "press:p1", "no"),
            (root, "INFO", "press:p1", "no"),
            (root, "DONE", "press:p9", "no"),
            (root, "DONE", "press:p1", " "),
            (root, "DONE", "press:p1", long.as_str()),
        ] {
            let got = tell(&mut h, from, kind, reference, text);
            assert!(got.is_err(), "{from} {kind} {reference}: {got:?}");
        }
        let mail = h.state.mail.len();
        tell(&mut h, root, "DONE", "press:p1", "Already there.").unwrap();
        // Nobody is rung for it, and the line says it, as old as the answer.
        assert_eq!(h.state.mail.len(), mail);
        let line = h.given(chrono::Utc::now())["sent"][0].clone();
        assert_eq!(
            (&line["outcome"], &line["answer"]),
            (&json!("answered"), &json!("Already there."))
        );
        let since = line["since"].as_str().unwrap();
        assert!(since.parse::<chrono::DateTime<chrono::Utc>>().unwrap() >= t0);
        let again = tell(&mut h, root, "DONE", "press:p1", "Or not.");
        assert!(matches!(again, Err(Reject::Conflict(_))), "{again:?}");
        let at = |after| h.given(chrono::Utc::now() + after)["sent"].clone();
        assert_eq!(at(DONE_SHOWN)[0]["answer"], json!("Already there."));
        assert_eq!(at(ANSWER_SHOWN), json!([]));
    }

    /// #2884: a chat's early report turns Failed with its own task, and with no later one.
    #[test]
    fn a_reported_chat_line_follows_its_own_tasks_alone() {
        for own_fails in [true, false] {
            let mut h = hub();
            let root = "agent:h/s/root";
            let a = "agent:h/s/a";
            let chat = "agent:h/chat/1a2b";
            let role = declares(root, Level::RootCoordinator, None);
            h.submit(&serde_json::to_value(role).unwrap()).unwrap();
            presence(&mut h, root, Some(AgentState::Idle));
            presence(&mut h, a, Some(AgentState::Idle));
            let tell = |h: &mut Hub, from: &str, to: &str, kind: &str, reference: &str| {
                let body = Known::MsgSent(event::MsgSent {
                    to: to.into(),
                    kind: kind.into(),
                    reference: reference.into(),
                    text: "do it".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                });
                let e = Envelope::new(agent(from), "s", body);
                let id = e.id.clone();
                h.submit(&serde_json::to_value(e).unwrap()).unwrap();
                id
            };
            let assign = |h: &mut Hub, task: &str| {
                let body = Known::TaskAssigned(event::TaskAssigned {
                    agent: a.into(),
                    lead: None,
                    expect: None,
                });
                let e = Envelope::new(agent(a), "s", body).task(task);
                let id = e.id.clone();
                h.submit(&serde_json::to_value(e).unwrap()).unwrap();
                id
            };
            let end = |h: &mut Hub, task: &str, attempt: &str, state| {
                let body = Known::TaskState(event::TaskStateChanged {
                    state,
                    reason: None,
                });
                let e = Envelope::new(agent(a), "s", body).task(task).re(attempt);
                h.submit(&serde_json::to_value(e).unwrap()).unwrap();
            };
            let task = tell(&mut h, chat, event::COORDINATOR, BOARD_TASK, "chat:1a2b");
            tell(&mut h, root, a, "GO", &task);
            let own = assign(&mut h, "task:o/r#1");
            tell(&mut h, root, event::BOARD_ACTOR, "DONE", &task);
            let later = assign(&mut h, "task:o/r#2");
            let word =
                |h: &Hub| h.given(chrono::Utc::now())["chats"]["tasks"][0]["outcome"].clone();
            assert_eq!(word(&h), "answered");
            let (own_end, later_end) = match own_fails {
                true => (event::TaskState::Failed, event::TaskState::Completed),
                false => (event::TaskState::Completed, event::TaskState::Failed),
            };
            end(&mut h, "task:o/r#1", &own, own_end);
            end(&mut h, "task:o/r#2", &later, later_end);
            assert_eq!(word(&h), if own_fails { "failed" } else { "answered" });
        }
    }

    /// #2884: the coordinator passes a board task on, the work ends, and it reports the result.
    #[test]
    fn a_board_task_takes_a_report_after_its_work_ended() {
        let mut h = hub();
        let root = "agent:h/s/root";
        let a = "agent:h/s/a";
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        presence(&mut h, a, Some(AgentState::Idle));
        h.give("do it", "p1", chrono::Utc::now()).unwrap();
        let tell = |to: &str, kind: &str, text: &str| {
            let body = Known::MsgSent(event::MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: "press:p1".into(),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            serde_json::to_value(Envelope::new(agent(root), "s", body)).unwrap()
        };
        h.submit(&tell(a, "GO", "do it")).unwrap();
        let assigned = Known::TaskAssigned(event::TaskAssigned {
            agent: a.into(),
            lead: None,
            expect: None,
        });
        let assigned = Envelope::new(agent(a), "s", assigned).task("task:o/r#1");
        let attempt = assigned.id.clone();
        h.submit(&serde_json::to_value(assigned).unwrap()).unwrap();
        let done = Known::TaskState(event::TaskStateChanged {
            state: event::TaskState::Completed,
            reason: None,
        });
        let done = Envelope::new(agent(a), "s", done)
            .task("task:o/r#1")
            .re(&attempt);
        h.submit(&serde_json::to_value(done).unwrap()).unwrap();
        assert_eq!(h.given(chrono::Utc::now())["sent"][0]["outcome"], "done");
        // An hour later the line has left; the report brings it back for its day.
        let at = |h: &Hub, after| h.given(chrono::Utc::now() + after)["sent"].clone();
        let id = h.state.given_work.keys().next().unwrap().clone();
        let an_hour = chrono::Duration::hours(1);
        h.state.given_work.get_mut(&id).unwrap().finished_at =
            Some(chrono::Utc::now() - an_hour * 48);
        assert_eq!(at(&h, chrono::Duration::zero()), json!([]));
        h.submit(&tell(event::BOARD_ACTOR, "DONE", "Done, as asked."))
            .unwrap();
        let line = at(&h, ANSWER_SHOWN - an_hour)[0].clone();
        assert_eq!(
            (&line["outcome"], &line["answer"]),
            (&json!("done"), &json!("Done, as asked."))
        );
        assert_eq!(at(&h, ANSWER_SHOWN), json!([]));
    }

    /// #1902: an answered ask waits no more: the row offers again, and a second ask is taken.
    #[test]
    fn an_answered_cleanup_ask_can_be_made_again() {
        let mut h = hub();
        let root = "agent:h/s/root";
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let health = serde_json::from_value(json!({
            "host": "h", "disk_free": 1, "disk_total": 1, "agents": 1, "repos": ["o/shop"] }))
        .unwrap();
        let health = Envelope::new(host, "s", Known::HostHealth(health));
        h.submit(&serde_json::to_value(health).unwrap()).unwrap();
        let text = "Set up cleanup for o/shop on h: start one agent";
        let t0 = chrono::Utc::now();
        h.give(text, "p1", t0).unwrap();
        let waits = |h: &Hub| h.given(chrono::Utc::now())["repos"][0]["waits"].clone();
        assert_eq!(waits(&h), "p1");
        assert!(matches!(h.give(text, "p2", t0), Err(Reject::Conflict(_))));
        let done = Envelope::new(
            agent(root),
            "s",
            Known::MsgSent(event::MsgSent {
                to: event::BOARD_ACTOR.into(),
                kind: "DONE".into(),
                reference: "press:p1".into(),
                text: "Already there.".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        h.submit(&serde_json::to_value(done).unwrap()).unwrap();
        assert_eq!(waits(&h), Value::Null);
        h.give(text, "p2", chrono::Utc::now()).unwrap();
        assert_eq!(waits(&h), "p2");
    }

    /// Serves `shared` with the token `tok`; returns the base URL.
    async fn serve_on(shared: Shared) -> String {
        let app = router_shared(shared, Tokens::new("tok".into()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    /// #2363: a press from the page is looked up outside the lock, the hub's own store never
    /// reads the whole log for it, and it is still taken once: after a restart, once the fold
    /// pruned its tell, and when it is appended between the search and the lock.
    #[tokio::test]
    async fn a_press_is_taken_once_without_reading_the_log_under_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let root = "agent:h/s/root";
        let open = || Hub::new(Store::open(&db).unwrap()).unwrap();
        let mut h = open();
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));

        let shared: Shared = Arc::new(Mutex::new(h));
        let base = serve_on(shared.clone()).await;
        let press = |base: String| async move {
            reqwest::Client::new()
                .post(format!("{base}/board/task"))
                .bearer_auth("tok")
                .json(&json!({ "text": "do it", "press": "p1" }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        };
        assert_eq!(press(base.clone()).await["duplicate"], false);
        assert_eq!(press(base).await["duplicate"], true);
        assert_eq!(
            shared.lock().unwrap().store.scans.get(),
            1,
            "the count at the open"
        );

        // A restarted hub whose fold no longer holds the tell finds it in the log.
        let mut h = open();
        h.state.mail.clear();
        let shared: Shared = Arc::new(Mutex::new(h));
        let base = serve_on(shared.clone()).await;
        assert_eq!(press(base).await["duplicate"], true);
        assert_eq!(
            shared.lock().unwrap().store.scans.get(),
            1,
            "the count at the open"
        );

        // Appended after the search: the rows since are read under the lock.
        let seen = Searched::in_log(&db, format!("{PRESS_REF}p2"), Some(PRESS_TYPE)).unwrap();
        let mut h = shared.lock().unwrap();
        let first = h.give("do it", "p2", chrono::Utc::now()).unwrap();
        assert!(!first.duplicate);
        h.state.mail.clear();
        let again = h.give_after("do it", "p2", chrono::Utc::now(), Some(&seen));
        assert!(again.unwrap().duplicate);
    }

    /// #2363: a posted tell to an agent the fold does not know is answered as before, and
    /// the hub's own store never reads the whole log for it.
    #[tokio::test]
    async fn a_tell_to_an_unknown_agent_does_not_read_the_log_under_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        // An agent only the log still names: nothing of it is in the fold.
        let old = "agent:h/s/old";
        let mut named = task_event(0);
        named.actor.id = old.into();
        store.append(&named).unwrap();
        let mut h = Hub::new(store).unwrap();
        h.state = State::default();
        let shared: Shared = Arc::new(Mutex::new(h));
        let base = serve_on(shared.clone()).await;
        let tell = |to: &str| {
            let e = Envelope::new(
                agent("agent:h/s/a"),
                "p",
                Known::MsgSent(event::MsgSent {
                    to: to.into(),
                    kind: "INFO".into(),
                    reference: "x".into(),
                    text: "t".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            );
            let post = reqwest::Client::new()
                .post(format!("{base}/events"))
                .bearer_auth("tok")
                .json(&e);
            async move { post.send().await.unwrap().status().as_u16() }
        };
        assert_eq!(tell("agent:h/s/nobody").await, 400);
        assert_eq!(tell(old).await, 200);
        assert_eq!(
            shared.lock().unwrap().store.scans.get(),
            1,
            "the count at the open"
        );
    }

    /// #2363: the vitals name the log's size as a count of it would, without counting.
    #[test]
    fn the_vitals_count_the_log_without_reading_it() {
        let mut h = hub();
        let root = "agent:h/s/root";
        let role = serde_json::to_value(declares(root, Level::RootCoordinator, None)).unwrap();
        h.submit(&role).unwrap();
        // A replay is not another event.
        h.submit(&role).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        let scans = h.store.scans.get();
        let said = h.stats_hub().unwrap()["events"].clone();
        assert_eq!(h.store.scans.get(), scans);
        assert_eq!(said, json!(h.store.len().unwrap()));
    }

    /// A task nothing rang for as long as `doctor` waits is said to be late.
    #[test]
    fn an_old_undelivered_task_is_late_on_the_board() {
        let mut h = hub();
        let root = "agent:h/s/root";
        let role = declares(root, Level::RootCoordinator, None);
        h.submit(&serde_json::to_value(role).unwrap()).unwrap();
        presence(&mut h, root, Some(AgentState::Idle));
        let t0 = chrono::Utc::now();
        h.give("do it", "p1", t0).unwrap();
        let at = |h: &Hub, after| h.given(t0 + after)["sent"][0]["state"].clone();
        let line = crate::doctor::UNDELIVERED;
        assert_eq!(at(&h, line - secs(1)), "sent");
        assert_eq!(at(&h, line), "late");
    }

    /// #1252: each `/board` inbox item carries `lead: {agent, title, url, reference}`; an old
    /// ask's item has no `lead`.
    #[test]
    fn a_board_inbox_item_names_the_lead_of_its_work() {
        let mut h = hub();
        let old = lead_asks(&mut h, "agent:h/s/root", Level::RootCoordinator);
        let created = Envelope::new(
            agent("agent:h/s/root"),
            "r",
            Known::TaskCreated(crate::event::TaskCreated {
                title: "Fix the login".into(),
                url: Some("https://github.com/o/r/issues/7".into()),
            }),
        )
        .task("task:r/7");
        h.submit(&serde_json::to_value(created).unwrap()).unwrap();
        let mut ask = serde_json::to_value(
            Envelope::new(
                agent("agent:h/s/root"),
                "r",
                Known::AskRaised(serde_json::from_value(json!({ "question": "q" })).unwrap()),
            )
            .task("task:r/7"),
        )
        .unwrap();
        ask["data"]["lead"] = "agent:h/s/lead".into();
        ask["data"]["reference"] = "o/r#7".into();
        h.submit(&ask).unwrap();
        let b = super::board_json(&h, Ended::Week, chrono::Utc::now());
        let b: Value = serde_json::from_slice(&b.ok().unwrap()).unwrap();
        let item = |id: &Value| {
            let all = b["inbox"].as_array().unwrap();
            all.iter().find(|i| i["id"] == *id).unwrap().clone()
        };
        assert_eq!(
            item(&ask["id"])["lead"],
            json!({
                "agent": "agent:h/s/lead", "title": "Fix the login",
                "url": "https://github.com/o/r/issues/7", "reference": "o/r#7"
            })
        );
        assert!(item(&json!(old)).get("lead").is_none());
        // #1269: a pending card names the same lead, for a first answer and for a change.
        let (named, id) = (
            item(&ask["id"])["lead"].clone(),
            ask["id"].as_str().unwrap(),
        );
        let pending = |h: &Hub| {
            let all = serde_json::to_value(h.state.inbox()).unwrap();
            let all = all.as_array().unwrap().clone();
            all.into_iter().find(|i| i["id"] == ask["id"]).unwrap()
        };
        let t0 = chrono::Utc::now();
        h.hold(id, "a", false, None, "p1", t0).unwrap();
        let first = pending(&h);
        assert_eq!(
            (&first["pending"]["answer"], &first["lead"]),
            (&json!("a"), &named)
        );
        h.hold(id, "b", false, Some("a"), "p2", t0 + secs(5))
            .unwrap();
        let change = pending(&h);
        assert_eq!(
            (&change["pending"]["answer"], &change["lead"]),
            (&json!("b"), &named)
        );
    }

    #[tokio::test]
    async fn answering_needs_the_token_and_the_board_shows_the_inbox() {
        let mut h = hub();
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(h, "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let body = json!({ "ask": ask, "answer": "c" });
        let anon = http
            .post(format!("{base}/board/answer"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(anon.status(), 401);
        let board =
            |http: &reqwest::Client| http.get(format!("{base}/board")).bearer_auth("tok").send();
        let b: Value = board(&http).await.unwrap().json().await.unwrap();
        assert_eq!(b["inbox"][0]["ask"]["options"], json!(["a", "b", "c"]));
        let ok = http
            .post(format!("{base}/board/answer"))
            .bearer_auth("tok")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
        let b: Value = board(&http).await.unwrap().json().await.unwrap();
        assert_eq!(b["inbox"][0]["answer"]["answer"], "c");
        // Posting the held answer again is a duplicate: the held tell's id, nothing appended.
        let dup = http
            .post(format!("{base}/board/answer"))
            .bearer_auth("tok")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(dup.status(), 200);
        assert_eq!(dup.json::<Value>().await.unwrap()["duplicate"], true);
        let b: Value = board(&http).await.unwrap().json().await.unwrap();
        assert_eq!(b["inbox"][0]["answer"]["answer"], "c");
        // A different answer must name the held one; a stale card's guess is a conflict.
        let stale = http
            .post(format!("{base}/board/answer"))
            .bearer_auth("tok")
            .json(&json!({ "ask": ask, "answer": "a" }))
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), 409);
        let again = http
            .post(format!("{base}/board/answer"))
            .bearer_auth("tok")
            .json(&json!({ "ask": ask, "answer": "a", "replaces": "c" }))
            .send()
            .await
            .unwrap();
        assert_eq!(again.status(), 200);
        let b: Value = board(&http).await.unwrap().json().await.unwrap();
        assert_eq!(b["inbox"][0]["answer"]["answer"], "a");
    }

    #[test]
    fn token_check() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"", b"abc"));
    }

    #[test]
    fn after_a_rename_the_old_id_reaches_the_agent_and_a_duplicate_is_refused() {
        let ev = |actor: &str, body: Value| {
            let kind = if actor.starts_with("host:") {
                "host"
            } else {
                "agent"
            };
            let mut v = body;
            v["id"] = ulid::Ulid::new().to_string().into();
            v["v"] = 1.into();
            v["ts"] = json!(chrono::Utc::now());
            v["actor"] = json!({ "kind": kind, "id": actor });
            v["project"] = "p".into();
            v
        };
        let up = |a: &str, pane: &str| {
            ev(
                "host:h",
                json!({ "type": "agent.up", "data": {
                "agent": a, "host": "h", "state": "idle", "pane": pane } }),
            )
        };
        let rename = |to: &str| {
            ev(
                "agent:h/s/old",
                json!({ "type": "agent.renamed", "data": {
                "agent": to, "pane": "w1:p1", "from": "agent:h/s/old", "rule": "rename" } }),
            )
        };
        let mut h = hub();
        h.submit(&ev(
            "host:h",
            json!({ "type": "host.health", "data": {
            "host": "h", "disk_free": 1, "disk_total": 1, "agents": 1, "renames": true } }),
        ))
        .unwrap();
        h.submit(&up("agent:h/s/old", "w1:p1")).unwrap();
        h.submit(&up("agent:h/s/taken", "w2:p1")).unwrap();
        assert!(matches!(
            h.submit(&rename("agent:h/s/taken")),
            Err(Reject::Conflict(m)) if m.contains("already up")
        ));
        h.submit(&rename("agent:h/s/new")).unwrap();
        let tell = ev(
            "agent:h/s/taken",
            json!({ "type": "msg.sent", "data": {
            "to": "agent:h/s/old", "kind": "NOTE", "ref": "r", "text": "hi" } }),
        );
        h.submit(&tell).unwrap();
        let to: Vec<&str> = h.state.mail.values().map(|m| m.msg.to.as_str()).collect();
        assert_eq!(to, ["agent:h/s/new"]);
    }

    #[test]
    fn human_actor_is_forbidden() {
        let mut h = hub();
        let mut v = assign("agent:h/s/a");
        v["actor"] = json!({ "kind": "human", "id": "human:x" });
        assert!(matches!(h.submit(&v), Err(Reject::Forbidden(_))));
        v["actor"]["kind"] = "hub".into();
        assert!(matches!(h.submit(&v), Err(Reject::Forbidden(_))));
        assert_eq!(h.store.len().unwrap(), 0);
    }

    #[test]
    fn hub_state_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        Hub::new(Store::open(&db).unwrap())
            .unwrap()
            .submit(&assign("agent:h/s/a"))
            .unwrap();
        let mut h = Hub::new(Store::open(&db).unwrap()).unwrap();
        assert!(matches!(
            h.submit(&assign("agent:h/s/b")),
            Err(Reject::Conflict(_))
        ));
    }

    /// #3126: a [`serve`] of a test, with a folder and a runtime of its own. `abort` on its task
    /// reaches neither what it spawned nor its threads, and one that opened the log while the
    /// folder went left a file in it. So the end is that of the runtime, and then of all that has
    /// the log open.
    struct OwnHub {
        task: Option<tokio::task::JoinHandle<Result<()>>>,
        runtime: Option<tokio::runtime::Runtime>,
        dir: tempfile::TempDir,
    }

    impl OwnHub {
        /// `hub_file`: whether it writes `hub` in its folder.
        fn start(
            dir: tempfile::TempDir,
            listen: Vec<SocketAddr>,
            hub_file: bool,
            token: String,
            phones: Option<crate::fleet_config::PhonesConfig>,
        ) -> OwnHub {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let (db, file) = (dir.path().join("h.db"), dir.path().join("hub"));
            let task = runtime.spawn(async move {
                serve(
                    &listen,
                    &db,
                    hub_file.then_some(file.as_path()),
                    Tokens::new(token),
                    Default::default(),
                    "h".into(),
                    "i".into(),
                    phones,
                )
                .await
            });
            OwnHub {
                task: Some(task),
                runtime: Some(runtime),
                dir,
            }
        }

        /// What it returned, when it has ended.
        async fn ended(&mut self) -> Option<String> {
            let task = self.task.take_if(|t| t.is_finished())?;
            Some(format!("{:?}", task.await))
        }
    }

    impl Drop for OwnHub {
        fn drop(&mut self) {
            if let Some(runtime) = self.runtime.take() {
                runtime.shutdown_background();
            }
            // SQLite takes a log out of WAL only when no other connection has it open.
            let log = rusqlite::Connection::open(self.dir.path().join("h.db")).unwrap();
            let alone = || {
                log.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get::<_, String>(0))
                    .is_ok_and(|mode| mode == "delete")
            };
            log.busy_timeout(Duration::ZERO).unwrap();
            let since = std::time::Instant::now();
            while !alone() {
                if since.elapsed() > Duration::from_secs(20) {
                    // A panic in a panic would hide the first.
                    assert!(
                        std::thread::panicking(),
                        "the hub ended and keeps its log open"
                    );
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[tokio::test]
    async fn an_unbindable_address_beside_loopback_does_not_stop_the_hub() {
        let dir = tempfile::tempdir().unwrap();
        let hub_file = dir.path().join("hub");
        // 192.0.2.1 is TEST-NET-1: never assigned to this host, so its bind fails.
        let addrs: Vec<SocketAddr> = ["127.0.0.1:0", "192.0.2.1:7710"]
            .iter()
            .map(|a| a.parse().unwrap())
            .collect();
        let mut hub = OwnHub::start(dir, addrs, true, "t".into(), None);
        for _ in 0..100 {
            if std::fs::read_to_string(&hub_file).is_ok_and(|s| s.ends_with('\n')) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let url = std::fs::read_to_string(&hub_file).unwrap();
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        assert_eq!(hub.ended().await, None, "hub exited");
    }

    /// #2780: who has the file open while a hub starts reads the old address whole: the new one
    /// comes as another file, with the mode of the old.
    #[tokio::test]
    async fn a_hub_that_starts_never_leaves_a_reader_half_a_hub_file() {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hub");
        let old = "http://127.0.0.1:1\n";
        std::fs::write(&file, old).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        // What a hub that crashed between the two steps left.
        std::fs::write(dir.path().join("hub.tmp"), "http://127.0.0.1:2 and more\n").unwrap();
        let mut reader = std::fs::File::open(&file).unwrap();

        let listen = vec!["127.0.0.1:0".parse().unwrap()];
        let mut hub = OwnHub::start(dir, listen, true, "t".into(), None);
        let now = || std::fs::read_to_string(&file).unwrap();
        for _ in 0..500 {
            if now() != old && now().ends_with('\n') {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let new = now();
        assert_eq!(hub.ended().await, None, "hub exited");
        assert!(new != old && new.starts_with("http://127.0.0.1:"), "{new}");
        assert_eq!(new.lines().count(), 1, "{new}");
        let mut read = String::new();
        reader.read_to_string(&mut read).unwrap();
        assert_eq!(read, old, "the open file was written over");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert!(!hub.dir.path().join("hub.tmp").exists());
    }

    #[test]
    fn a_hub_file_that_cannot_be_put_leaves_no_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hub");
        // A folder in its place: the rename fails.
        std::fs::create_dir(&file).unwrap();
        assert!(write_hub_file(&file, "http://127.0.0.1:1\n").is_err());
        assert!(!dir.path().join("hub.tmp").exists());
    }

    /// #809: only the instance's own db (however spelled) repoints the instance's clients.
    #[test]
    fn only_the_instances_own_db_gets_the_hub_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::client::Paths {
            dir: dir.path().to_path_buf(),
        };
        let own = Some(paths.hub_file());
        assert_eq!(hub_file_for(None, &paths), own);
        assert_eq!(hub_file_for(Some(&paths.hub_db()), &paths), own);
        std::fs::write(paths.hub_db(), "").unwrap();
        let dotted = dir.path().join(".").join("hub.db");
        assert_eq!(hub_file_for(Some(&dotted), &paths), own);
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            hub_file_for(Some(&other.path().join("hub.db")), &paths),
            None
        );
    }

    #[test]
    fn hub_file_names_the_loopback_address() {
        let tail: SocketAddr = "100.94.83.110:7710".parse().unwrap();
        let lo: SocketAddr = "127.0.0.1:7710".parse().unwrap();
        assert_eq!(hub_file_addr(&[tail, lo]).unwrap(), lo);
        assert_eq!(hub_file_addr(&[tail]).unwrap(), tail);
        assert!(hub_file_addr(&[]).is_err());
    }

    /// A code is the right to type into this machine's terminals: the operator's three take the
    /// shared token only.
    #[tokio::test]
    async fn pairing_and_the_device_list_take_the_shared_token_only() {
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("tokens");
        std::fs::write(&table, "host:h scoped\n").unwrap();
        let tokens = Tokens::load("shared".into(), &table).unwrap();
        let hub = Arc::new(Mutex::new(Hub::new(Store::memory().unwrap()).unwrap()));
        let app = router_shared(hub.clone(), tokens);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/phones", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        let ask = async |path: &str, token: Option<&str>| {
            let url = format!("{base}/{path}");
            let req = match path {
                "devices" => client.get(url),
                _ => client.post(url).json(&json!({ "name": "pocket" })),
            };
            let req = match token {
                Some(t) => req.bearer_auth(t),
                None => req,
            };
            let res = req.send().await.unwrap();
            let status = res.status().as_u16();
            (status, res.json::<Value>().await.unwrap_or_default())
        };
        // A hub that listens for no phones says so.
        for path in ["pair", "devices", "remove"] {
            assert_eq!(ask(path, Some("shared")).await.0, 409, "{path}");
        }
        let (_peer, phones) = phones::test_peer(dir.path());
        hub.lock().unwrap().phones = Some(phones::test_door(phones));
        for path in ["pair", "devices", "remove"] {
            assert_eq!(ask(path, None).await.0, 401, "{path}");
            assert_eq!(ask(path, Some("scoped")).await.0, 403, "{path}");
        }
        let (status, made) = ask("pair", Some("shared")).await;
        assert_eq!(status, 200, "{made}");
        let link = made["link"].as_str().unwrap();
        assert!(
            link.starts_with("agentfleet://pair?v=1&a=hub.example:7443&k="),
            "{link}"
        );
        assert!(link.ends_with("&name=desk"), "{link}");
        // The squares the page draws (#3175): a square of them, with a finder in its first corner.
        let qr: Vec<&str> = made["qr"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap())
            .collect();
        assert!(
            qr.len() >= 21 && qr.iter().all(|r| r.len() == qr.len()),
            "{qr:?}"
        );
        assert!(
            qr[0].starts_with("11111110") && qr[0].ends_with("01111111"),
            "{qr:?}"
        );
        let (_, listed) = ask("devices", Some("shared")).await;
        assert_eq!(listed["devices"][0]["name"], "pocket", "{listed}");
        assert!(listed["devices"][0].get("key").is_none(), "{listed}");
        assert_eq!(ask("remove", Some("shared")).await.1["removed"], true);
        assert_eq!(ask("remove", Some("shared")).await.1["removed"], false);
        let door = hub.lock().unwrap().phones.clone().unwrap();
        phones::test_pause(door.phones());
        let (status, said) = ask("pair", Some("shared")).await;
        assert_eq!(status, 409, "{said}");
        assert!(said["error"].as_str().unwrap().contains("paused"), "{said}");
    }

    /// Whether a hub with this `hub_file` and `[phones]` opened the phones' port, which makes
    /// its key before anything else is served.
    async fn phones_opened(own_db: bool, listen_for_phones: bool) -> bool {
        // A free port is let go here and bound by the hub later: another test can take it in
        // between (#2333), so a hub that ends early is said and started again on another.
        for attempt in 1..=5 {
            match phones_opened_once(own_db, listen_for_phones).await {
                Ok(opened) => return opened,
                Err(e) => eprintln!("hub ended early, attempt {attempt}: {e}"),
            }
        }
        panic!("the hub ended early 5 times");
    }

    /// `Err`: what `serve` returned before it answered.
    async fn phones_opened_once(own_db: bool, listen_for_phones: bool) -> Result<bool, String> {
        let dir = tempfile::tempdir().unwrap();
        let free = || {
            std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
        };
        let board = free();
        let phones = listen_for_phones.then(|| crate::fleet_config::PhonesConfig {
            listen: free(),
            address: None,
            name: None,
        });
        // This hub's own, so that no other test's hub on the port is taken for it.
        let token = dir.path().display().to_string();
        let mut hub = OwnHub::start(dir, vec![board], own_db, token.clone(), phones);
        let state = reqwest::Client::new()
            .get(format!("http://{board}/state"))
            .bearer_auth(token);
        for _ in 0..500 {
            if let Some(why) = hub.ended().await {
                return Err(why);
            }
            let ours = state.try_clone().unwrap().send().await;
            if ours.is_ok_and(|r| r.status().is_success()) {
                return Ok(hub.dir.path().join("phone-key").exists());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the hub runs and does not answer");
    }

    #[tokio::test]
    async fn only_the_instances_own_hub_with_a_phones_section_listens_for_phones() {
        assert!(phones_opened(true, true).await);
        assert!(!phones_opened(false, true).await);
        assert!(!phones_opened(true, false).await);
    }

    #[tokio::test]
    async fn refuses_unspecified_listen_address() {
        let dir = tempfile::tempdir().unwrap();
        for addrs in [
            vec!["0.0.0.0:7710"],
            vec!["[::]:7710"],
            vec!["127.0.0.1:0", "0.0.0.0:7711"],
        ] {
            let addrs: Vec<SocketAddr> = addrs.iter().map(|a| a.parse().unwrap()).collect();
            let err = serve(
                &addrs,
                &dir.path().join("h.db"),
                Some(&dir.path().join("hub")),
                Tokens::new("t".into()),
                Default::default(),
                "h".into(),
                "i".into(),
                None,
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("refusing"), "{err}");
        }
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest of the picture";

    /// #761: a picture attaches only to an open ask, only from a token that may post as its
    /// asker, only as a PNG, JPEG, GIF or WebP, and at most `MAX_ASK_IMAGES` of them. The hub
    /// serves back only the names it stored, so no path reaches outside the ask's directory.
    #[test]
    fn a_closed_asks_pictures_go_after_a_week() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = hub().with_images(dir.path().join("ask-images"));
        let own = Scope::Host("h".into());
        let open = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let answered = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let withdrawn = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        for a in [&open, &answered, &withdrawn] {
            h.attach_image(a, PNG, &own).unwrap();
        }
        h.answer(&answered, "a", false, None).unwrap();
        withdraw(&mut h, "agent:h/s/lead", &withdrawn).unwrap();
        // A directory of an ask the log does not know is not proven unused.
        let stray = dir.path().join("ask-images/01STRAY");
        std::fs::create_dir_all(&stray).unwrap();
        let now = chrono::Utc::now();
        let shared: Shared = Arc::new(Mutex::new(h));
        assert_eq!(prune_images(&shared, now), 0);
        assert_eq!(
            prune_images(&shared, now + IMAGES_KEEP + chrono::Duration::hours(1)),
            2
        );
        let h = shared.lock().unwrap();
        assert!(h.images_of(&answered).is_empty() && h.images_of(&withdrawn).is_empty());
        assert_eq!(h.images_of(&open), ["1.png"]);
        assert!(stray.is_dir());
    }

    #[test]
    fn a_picture_attaches_to_an_open_ask_from_its_askers_token_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = hub().with_images(dir.path().join("ask-images"));
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let own = Scope::Host("h".into());
        let other = Scope::Agents("other".into());
        assert!(matches!(
            h.attach_image(&ask, PNG, &other),
            Err(Reject::Forbidden(_))
        ));
        assert!(matches!(
            h.attach_image(&ask, b"<svg onload=alert(1)>", &own),
            Err(Reject::BadRequest(_))
        ));
        let big = [PNG, &vec![0; MAX_IMAGE_BYTES]].concat();
        assert!(matches!(
            h.attach_image(&ask, &big, &own),
            Err(Reject::BadRequest(_))
        ));
        for bad in ["nope", "../x", ""] {
            assert!(
                matches!(h.attach_image(bad, PNG, &own), Err(Reject::BadRequest(_))),
                "{bad:?}"
            );
        }
        assert!(h.images_of(&ask).is_empty());

        assert_eq!(h.attach_image(&ask, PNG, &own).unwrap(), "1.png");
        assert_eq!(
            h.attach_image(
                &ask,
                b"\xff\xd8\xff\xe0jpeg",
                &Scope::Shared(Arc::default())
            )
            .unwrap(),
            "2.jpg"
        );
        assert_eq!(h.images_of(&ask), ["1.png", "2.jpg"]);
        assert_eq!(h.image(&ask, "1.png").unwrap(), (PNG.to_vec(), "image/png"));
        for bad in ["../../hub.db", "3.png", "1.png/..", ".."] {
            assert!(h.image(&ask, bad).is_err(), "{bad}");
        }
        assert!(h.image("../ask-images", "1.png").is_err());
        for _ in 2..MAX_ASK_IMAGES {
            h.attach_image(&ask, PNG, &own).unwrap();
        }
        assert!(matches!(
            h.attach_image(&ask, PNG, &own),
            Err(Reject::Conflict(_))
        ));
        assert_eq!(h.images_of(&ask).len(), MAX_ASK_IMAGES);
        assert_eq!(
            h.images_of(&ask).last().unwrap(),
            "8.png",
            "in attach order"
        );

        // An answered ask takes no more pictures, and keeps the ones it has.
        let answered = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        h.attach_image(&answered, PNG, &own).unwrap();
        h.answer(&answered, "a", false, None).unwrap();
        assert!(matches!(
            h.attach_image(&answered, PNG, &own),
            Err(Reject::Conflict(_))
        ));
        assert_eq!(h.images_of(&answered), ["1.png"]);

        // An id that differs only in case is another ask in the log but the same directory on a
        // case-insensitive disk: only the canonical ULID spelling gets a directory.
        let mut twin: Value = serde_json::from_str(
            &serde_json::to_string(
                &h.store
                    .after(None, 100)
                    .unwrap()
                    .into_iter()
                    .find(|e| e.id == ask)
                    .unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        twin["id"] = ask.to_lowercase().into();
        // The hub refuses the twin at the door (#766), so it never reaches the log.
        assert!(matches!(h.submit(&twin), Err(Reject::BadRequest(_))));
        let lower = ask.to_lowercase();
        assert!(!h.state.asks.contains_key(&lower));
        assert!(matches!(
            h.attach_image(&lower, PNG, &own),
            Err(Reject::BadRequest(_))
        ));
        assert!(h.images_of(&lower).is_empty() && h.image(&lower, "1.png").is_err());

        // A host's escalation: the asker is a host, so the host's own token attaches and the
        // shared token, which may no longer post as that host, does not.
        let raised = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "disk full?".into(),
                options: vec![],
                recommendation: None,
                context: None,
                cause: Some("disk@h".into()),
            }),
        );
        let by_host = raised.id.clone();
        h.submit(&serde_json::to_value(raised).unwrap()).unwrap();
        let shared_without_h = Scope::Shared(Arc::new(["h".to_string()].into()));
        assert!(matches!(
            h.attach_image(&by_host, PNG, &shared_without_h),
            Err(Reject::Forbidden(_))
        ));
        assert_eq!(h.attach_image(&by_host, PNG, &own).unwrap(), "1.png");

        // An ask outside the Inbox takes none: one of an agent with no role, while a coordinator
        // is up to answer it (#2714).
        lead_asks(&mut h, "agent:h/s/rc", Level::RootCoordinator);
        let up = json!({"id": crate::event::new_id(), "v": 1, "ts": chrono::Utc::now(),
            "actor": {"kind": "host", "id": "host:h"}, "project": "p", "type": "agent.up",
            "data": {"agent": "agent:h/s/rc", "host": "h", "state": "idle"}});
        h.submit(&up).unwrap();
        let ghost = Envelope::new(
            agent("agent:h/s/ghost"),
            "p",
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: "q".into(),
                options: vec![],
                recommendation: None,
                context: None,
                cause: None,
            }),
        )
        .task("task:p/2");
        let ghost_id = ghost.id.clone();
        h.submit(&serde_json::to_value(ghost).unwrap()).unwrap();
        assert!(matches!(
            h.attach_image(&ghost_id, PNG, &own),
            Err(Reject::Forbidden(_))
        ));
        assert!(h.images_of(&ghost_id).is_empty());

        // A file the hub did not write is never listed or served, whatever its name says.
        let dir = dir.path().join("ask-images").join(&by_host);
        for planted in [
            "<img src=x onerror=alert(1)>.png",
            "1.png.html",
            "+2.png",
            "x.png",
        ] {
            std::fs::write(dir.join(planted), PNG).unwrap();
            assert!(h.image(&by_host, planted).is_err(), "{planted}");
        }
        assert_eq!(h.images_of(&by_host), ["1.png"]);

        // Past the total for every ask together, the next picture is refused.
        let filler = std::fs::File::create(dir.join("filler")).unwrap();
        filler.set_len(MAX_IMAGES_TOTAL).unwrap();
        assert!(matches!(
            h.attach_image(&by_host, PNG, &own),
            Err(Reject::Conflict(m)) if m.contains("MiB")
        ));

        // A hub with nowhere to keep pictures says so.
        let mut bare = hub();
        let ask = lead_asks(&mut bare, "agent:h/s/lead", Level::DomainLead);
        assert!(matches!(
            bare.attach_image(&ask, PNG, &own),
            Err(Reject::Internal(_))
        ));
        assert!(bare.images_of(&ask).is_empty());
    }

    /// Two uploads of the same name at once each write their own part file, and a part file
    /// that is there already is never written through.
    #[test]
    fn every_upload_writes_its_own_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (
            part_path(dir.path(), "1.png"),
            part_path(dir.path(), "1.png"),
        );
        assert_ne!(a, b);
        let ask = dir.path().join("ask");
        std::fs::create_dir(&ask).unwrap();
        // Many at once: every one is a whole picture or a clean refusal, and no part file stays.
        let pictures: Vec<Vec<u8>> = (0..16u8)
            .map(|i| [PNG, &vec![i; 64 << 10]].concat())
            .collect();
        std::thread::scope(|s| {
            for p in &pictures {
                let ask = &ask;
                s.spawn(move || store_image(ask, "a", p));
            }
        });
        for name in list_images(&ask) {
            let got = std::fs::read(ask.join(&name)).unwrap();
            assert!(pictures.contains(&got), "{name} is a whole picture");
        }
        let left: Vec<_> = std::fs::read_dir(&ask)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_picture_is_known_by_its_first_bytes_never_by_its_name() {
        for (bytes, kind) in [
            (PNG, Some("png")),
            (&b"\xff\xd8\xff\xdb"[..], Some("jpg")),
            (b"GIF89a....", Some("gif")),
            (b"GIF87a....", Some("gif")),
            (b"RIFF\0\0\0\0WEBPVP8 ", Some("webp")),
            (b"RIFF\0\0\0\0WAVEfmt ", None),
            (b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", None),
            (b"<html>", None),
            (b"", None),
        ] {
            assert_eq!(image_kind(bytes), kind, "{bytes:?}");
        }
    }

    /// #761: the hub announces an ask that lands in the Inbox, and only that.
    #[test]
    fn only_an_inbox_ask_is_announced() {
        let mut h = hub();
        let lead = lead_asks(&mut h, "agent:h/s/lead", Level::DomainLead);
        let implementer = lead_asks(&mut h, "agent:h/s/impl", Level::Implementer);
        let raised = |id: &str| json!({"id": id, "type": "ask.raised"}).to_string();
        assert!(board_ask(&h.state, &lead, &raised(&lead)));
        // An implementer's ask is in the Inbox too (#1181) but never announced.
        assert_eq!(h.state.inbox().len(), 2);
        assert!(!board_ask(&h.state, &implementer, &raised(&implementer)));
        assert!(
            !h.state
                .inbox()
                .iter()
                .filter(|i| is_announced(i))
                .any(|i| i.id == implementer)
        );
        let other = json!({"id": lead, "type": "msg.sent"}).to_string();
        assert!(!board_ask(&h.state, &lead, &other));
        h.answer(&lead, "a", false, None).unwrap();
        assert!(
            !board_ask(&h.state, &lead, &raised(&lead)),
            "no longer open"
        );
    }

    /// #761 over HTTP: the asker's client uploads, the board lists the names, and a picture is
    /// served with its own type, `nosniff`, and only to a token.
    #[tokio::test]
    async fn the_board_lists_an_asks_pictures_and_serves_them_behind_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = hub().with_images(dir.path().join("ask-images"));
        let ask = lead_asks(&mut h, "agent:h/s/lead", Level::RootCoordinator);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(h, "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = crate::client::Client::new(&base, "tok".into(), dir.path().join("spool"));
        assert_eq!(
            client.attach_image(&ask, PNG.to_vec()).await.unwrap(),
            "1.png"
        );
        let err = client
            .attach_image(&ask, b"not a picture".to_vec())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("400"), "{err:#}");
        let err = client
            .attach_image(&ask, [PNG, &vec![0; MAX_IMAGE_BYTES]].concat())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("413"), "{err:#}");

        let http = reqwest::Client::new();
        let anon = http
            .post(format!("{base}/asks/{ask}/images"))
            .body(PNG.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(anon.status(), 401);
        let page = http.get(format!("{base}/")).send().await.unwrap();
        let csp = page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
        let board: Value = http
            .get(format!("{base}/board"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(board["images"][&ask], json!(["1.png"]));
        let url = format!("{base}/asks/{ask}/images/1.png");
        assert_eq!(http.get(&url).send().await.unwrap().status(), 401);
        let got = http.get(&url).bearer_auth("tok").send().await.unwrap();
        assert_eq!(got.status(), 200);
        assert_eq!(got.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(got.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(got.bytes().await.unwrap().as_ref(), PNG);
        let missing = http
            .get(format!("{base}/asks/{ask}/images/2.png"))
            .bearer_auth("tok")
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);
    }

    /// #2656: the hub rings a due task once, also after a restart over the same log, and its tell
    /// marks no question as rung. A journal line changes nothing a ring or a wake reads.
    #[test]
    fn a_due_task_is_rung_once_also_after_a_restart_and_marks_no_ask_rung() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let mut h = Hub::new(Store::open(&db).unwrap()).unwrap();
        let actor = |id: &str| Actor {
            kind: match id.starts_with("host:") {
                true => ActorKind::Host,
                false => ActorKind::Agent,
            },
            id: id.into(),
        };
        let post = |h: &mut Hub, id: &str, task: Option<&str>, data: Value| {
            let body: Known = serde_json::from_value(data).unwrap();
            let mut e = Envelope::new(actor(id), "p", body);
            e.task = task.map(str::to_string);
            h.submit(&serde_json::to_value(e).unwrap()).unwrap();
        };
        let (root, lead) = ("agent:h/s/root", "agent:h/s/lead");
        for agent in [root, lead] {
            let up = json!({"type": "agent.up",
                "data": {"agent": agent, "host": "h", "state": "idle"}});
            post(&mut h, "host:h", None, up);
        }
        let role = json!({"type": "agent.role",
            "data": {"agent": root, "level": "root-coordinator"}});
        post(&mut h, root, None, role);
        let task = Some("task:p/1");
        let title = json!({"type": "task.created", "data": {"title": "renew"}});
        post(&mut h, root, task, title);
        let ask = json!({"type": "ask.raised", "data": {"question": "which?"}});
        post(&mut h, lead, task, ask);
        let before = h.state.clone();
        let line = json!({"type": "journal.noted", "data": {"text": "a line"}});
        post(&mut h, lead, task, line);
        assert!(h.state.asks == before.asks && h.state.msgs() == before.msgs());
        assert!(h.state.tasks == before.tasks);
        let now = chrono::Utc::now();
        let ago = (now - chrono::Duration::days(3)).to_rfc3339();
        post(
            &mut h,
            root,
            task,
            json!({"type": "task.due", "data": {"due": ago}}),
        );
        let asks = h.state.asks.clone();
        let events = h.events;
        h.ring_due(now);
        h.ring_due(now);
        assert_eq!(h.events, events + 1);
        assert_eq!(h.state.asks, asks, "no ask is taken as rung");
        let tells: Vec<_> = h.state.msgs().into_values().cloned().collect();
        assert!(
            tells
                .iter()
                .any(|m| m.to == root && m.reference == "task:p/1"),
            "{tells:?}"
        );
        drop(h);
        let mut h = Hub::new(Store::open(&db).unwrap()).unwrap();
        // A clock that stepped back asks for a ring the log has.
        h.ring_due(now - chrono::Duration::minutes(30));
        assert_eq!(h.events, events + 1);
        h.ring_due(now + chrono::Duration::days(1));
        assert_eq!(h.events, events + 2);
    }
}
