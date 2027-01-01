//! Talking to the hub: writes with a local spool for when it is unreachable, reads, and the SSE feed.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::{Envelope, Event, Known};
use crate::state::State;
use crate::store::{Standing, Store};

/// Where this machine keeps one instance's files. `AGENT_FLEET_HOME` names the directory outright;
/// otherwise the platform data directory holds the default instance, and `instances/<name>`
/// every other one.
pub struct Paths {
    pub dir: PathBuf,
}

pub const DEFAULT_INSTANCE: &str = "default";

/// `text` with every command in it naming the fleet `instance`: typed as printed, one without the
/// name acts on another fleet (#2180). The default fleet's commands stay as they are.
pub(crate) fn in_fleet(text: &str, instance: &str) -> String {
    if instance == DEFAULT_INSTANCE {
        return text.to_string();
    }
    // What stands before a command in the texts; prose says "the agent-fleet repository".
    ["`", ": ", "; ", "TMUX "]
        .iter()
        .fold(text.to_string(), |out, before| {
            let named = format!("{before}agent-fleet --instance {instance} ");
            // A command that names a fleet already keeps that name alone.
            out.replace(&format!("{before}agent-fleet "), &named)
                .replace(
                    &format!("{named}--instance "),
                    &format!("{before}agent-fleet --instance "),
                )
        })
}

pub(crate) fn valid_instance_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether the fleet with these folders exists: its config folder holds a `fleet.toml`, or its
/// data folder a hub file. The data folder alone is no sign: a command with a mistyped name makes
/// one too.
pub fn is_known(data: &Path, config: Option<&Path>) -> bool {
    Paths { dir: data.into() }.hub_file().is_file()
        || config.is_some_and(|c| c.join("fleet.toml").is_file())
}

/// The instance a herdr session's panes use when none is named: the one named after the session,
/// where that fleet is known (`is_known`), with a hub yet or not (#3016). Any other session stays
/// on the default, and so does one the default fleet's own `fleet.toml` names (`default_session`)
/// while the other fleet has no hub file: its agents are the default fleet's, and a setup of the
/// other one that was never finished must not stop them. `config` is the folder above the config
/// folders of all instances.
pub fn session_instance(
    base: &Path,
    config: Option<&Path>,
    session: &str,
    default_session: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let of = |above: &Path| instance_dir(above, session);
    (valid_instance_name(session)
        && session != DEFAULT_INSTANCE
        && is_known(&of(base), config.map(of).as_deref())
        && (is_known(&of(base), None) || default_session().as_deref() != Some(session)))
    .then(|| session.to_string())
}

/// The fleets known under these two folders, the default one first.
pub fn known_instances(base: &Path, config: Option<&Path>) -> Vec<String> {
    let known = |name: &str| {
        let of = |above: &Path| instance_dir(above, name);
        is_known(&of(base), config.map(of).as_deref())
    };
    let named: std::collections::BTreeSet<String> = [Some(base), config]
        .into_iter()
        .flatten()
        .filter_map(|dir| std::fs::read_dir(dir.join("instances")).ok())
        .flat_map(|dir| dir.flatten())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| valid_instance_name(name) && name != DEFAULT_INSTANCE && known(name))
        .collect();
    known(DEFAULT_INSTANCE)
        .then(|| DEFAULT_INSTANCE.to_string())
        .into_iter()
        .chain(named)
        .collect()
}

/// Why a command of the fleet `name` stops where no hub's address is known (#3016). A name that is
/// no fleet's (`known`: the names that are) is not told that `setup` starts it: that would make a
/// second fleet of a typo.
pub fn no_hub(name: &str, known: Result<(), Vec<String>>) -> String {
    match known {
        Ok(()) => format!(
            "no hub of the fleet `{name}` has started yet: `agent-fleet --instance {name} setup` \
             starts it, or give the address of one on another machine with --hub"
        ),
        Err(others) => {
            let others: Vec<String> = others.iter().map(|n| format!("`{n}`")).collect();
            let others = match others.is_empty() {
                true => String::new(),
                false => format!("; known: {}", others.join(", ")),
            };
            format!(
                "no fleet `{name}` is known on this computer{others}. To make a new one of that \
                 name: `agent-fleet --instance {name} setup`; if its hub is on another machine, \
                 give the address with --hub"
            )
        }
    }
}

/// `base` for the default instance, `base/instances/<name>` for any other: the layout of both
/// the data dirs and the config dirs.
pub fn instance_dir(base: &Path, instance: &str) -> PathBuf {
    match instance {
        DEFAULT_INSTANCE => base.to_path_buf(),
        name => base.join("instances").join(name),
    }
}
const DEFAULT_HUB: &str = "http://127.0.0.1:7710";

impl Paths {
    pub fn from_env(instance: &str) -> Result<Self> {
        if !valid_instance_name(instance) {
            bail!("instance names are letters, digits, - and _: {instance:?}");
        }
        let paths = Self::resolve(instance)?;
        std::fs::create_dir_all(&paths.dir)?;
        Ok(paths)
    }

    /// `from_env` without creating the directory: for naming a file in it.
    pub fn resolve(instance: &str) -> Result<Self> {
        let dir = match std::env::var_os("AGENT_FLEET_HOME") {
            Some(d) => PathBuf::from(d),
            None => instance_dir(&Self::base()?, instance),
        };
        Ok(Self { dir })
    }

    pub fn base() -> Result<PathBuf> {
        Ok(directories::ProjectDirs::from("", "", "agent-fleet")
            .ok_or_else(|| anyhow!("no home directory; set AGENT_FLEET_HOME"))?
            .data_dir()
            .to_path_buf())
    }

    /// The instances on this machine, by name, with the hub each one points at.
    pub fn instances() -> Result<Vec<(String, String)>> {
        Ok(Self::instances_in(&Self::base()?))
    }

    /// Every registered instance's (name, data dir) with resolved paths — what
    /// `agent-fleet instances` lists under the caller's platform data dir plus where each
    /// keeps its files — `None` when the data root is unknown or the instances dir cannot
    /// be listed whole. `AGENT_FLEET_HOME` never re-roots this list; a caller-relative
    /// `XDG_DATA_HOME` still can (as `base()` reads it), which is why absence from the
    /// list is never evidence — presence protects, the disposable-dir grounds prove.
    /// A caller that distinguishes test daemons fails closed on `None`.
    pub fn instance_dirs() -> Option<Vec<(String, String)>> {
        Self::instance_dirs_in(&Self::base().ok()?)
    }

    /// `instance_dirs` under a given base: strict — an `instances/` that exists but cannot
    /// be listed whole proves nothing.
    pub fn instance_dirs_in(base: &Path) -> Option<Vec<(String, String)>> {
        let named = base.join("instances");
        let mut out = vec![(
            DEFAULT_INSTANCE.to_string(),
            crate::scan::real(&base.to_string_lossy()),
        )];
        if named.is_dir() {
            let mut named_only: Vec<(String, String)> = std::fs::read_dir(&named)
                .ok()?
                .map(|e| {
                    let e = e.ok()?;
                    let name = e.file_name().to_str()?.to_string();
                    (valid_instance_name(&name) && name != DEFAULT_INSTANCE && e.path().is_dir())
                        .then(|| {
                            (
                                name.clone(),
                                crate::scan::real(&instance_dir(base, &name).to_string_lossy()),
                            )
                        })
                })
                .collect::<Option<Vec<_>>>()?;
            named_only.sort();
            out.extend(named_only);
        }
        Some(out)
    }

    /// The instances whose data dirs are under `base`, but for those with no hub's address.
    pub fn instances_in(base: &Path) -> Vec<(String, String)> {
        let base = base.to_path_buf();
        let mut out = vec![(
            DEFAULT_INSTANCE.to_string(),
            Self { dir: base.clone() }
                .hub_url(DEFAULT_INSTANCE)
                .unwrap_or_default(),
        )];
        if let Ok(dir) = std::fs::read_dir(base.join("instances")) {
            let mut named: Vec<(String, String)> = dir
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    // Not a stray file (`.DS_Store`), a name `--instance` refuses, or a second
                    // `default`: that one is `base` itself.
                    (valid_instance_name(&name) && name != DEFAULT_INSTANCE && e.path().is_dir())
                        .then(|| Self { dir: e.path() }.hub_url(&name).map(|hub| (name, hub)))?
                })
                .collect();
            named.sort();
            out.extend(named);
        }
        out
    }

    /// The hub this instance uses, one URL or a list (`Client::new`): what `agent-fleet hub` last
    /// wrote here. With no such file only the default instance has an address, the local default:
    /// for another one it would be the default fleet's hub (#3016), also where `AGENT_FLEET_HOME`
    /// names this directory. So the name is asked for.
    pub fn hub_url(&self, instance: &str) -> Option<String> {
        std::fs::read_to_string(self.hub_file())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| (instance == DEFAULT_INSTANCE).then(|| DEFAULT_HUB.into()))
    }

    /// Every pane's mailbox (`mailbox`), under this instance's data dir.
    pub fn mail_root(&self) -> PathBuf {
        self.dir.join("mail")
    }

    /// The mailbox of agent `name` in herdr pane `pane`: doorbells the host leaves for it while it
    /// is busy and cannot take typed input, which `hook mail` hands it at its next tool call. Keyed
    /// by the agent too, so the pane's next agent never gets them.
    pub fn mailbox(&self, pane: &str, name: &str) -> PathBuf {
        let safe = |s: &str| -> String {
            s.chars()
                .map(|c| match c {
                    'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => c,
                    _ => '_',
                })
                .collect()
        };
        self.mail_root().join(safe(pane)).join(safe(name))
    }

    pub fn hub_file(&self) -> PathBuf {
        self.dir.join("hub")
    }
    pub fn hub_db(&self) -> PathBuf {
        self.dir.join("hub.db")
    }
    pub fn replica(&self) -> PathBuf {
        self.dir.join("replica.db")
    }
    pub fn spool(&self) -> PathBuf {
        self.dir.join("spool.jsonl")
    }
    pub fn token(&self) -> PathBuf {
        self.dir.join("token")
    }
    /// The hub's table of scoped tokens (`agent-fleet mint-token`).
    pub fn hub_tokens(&self) -> PathBuf {
        self.dir.join("hub-tokens")
    }
}

pub fn read_token(path: &Path) -> Result<String> {
    let t = std::fs::read_to_string(path).with_context(|| {
        format!(
            "read token {} (start the hub here, or copy its token file)",
            path.display()
        )
    })?;
    let t = t.trim();
    if t.is_empty() {
        bail!("token file {} is empty", path.display());
    }
    Ok(t.to_string())
}

/// The hub's token file, created with 32 random bytes and mode 0600 on first start.
pub fn read_or_create_token(path: &Path) -> Result<String> {
    if !path.exists() {
        write_new_token(path)?;
        eprintln!("agent-fleet hub: wrote a new token to {}", path.display());
    }
    read_token(path)
}

/// 32 random bytes as hex, in a new file of mode 0600; never overwrites one.
pub fn write_new_token(path: &Path) -> Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?
        .write_all(hex.as_bytes())?;
    Ok(hex)
}

/// Appends `line` and syncs it.
fn append_line(path: &Path, line: &str) -> Result<()> {
    write_line(path, line)?.sync_data()?;
    Ok(())
}

/// Appends `line` without syncing it, and returns the file: the caller syncs it before it says
/// the line is kept, and after it lets go of the spool lock (#2611). A writer killed mid-line
/// leaves a tail with no newline; start on a fresh line so this one is not glued onto it.
fn write_line(path: &Path, line: &str) -> Result<File> {
    let mut f = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    // A spool holds what a person typed (#2509): one made before is closed to others too.
    if f.metadata()?.permissions().mode() & 0o077 != 0 {
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    let mut out = String::new();
    let len = f.metadata()?.len();
    if len > 0 {
        let mut last = [0u8; 1];
        f.read_exact_at(&mut last, len - 1)?;
        if last[0] != b'\n' {
            out.push('\n');
        }
    }
    out.push_str(line);
    out.push('\n');
    f.write_all(out.as_bytes())?;
    Ok(f)
}

/// How many sent lines the spool may hold in front of the unsent ones before it is rewritten
/// without them, while writers keep the replay from catching up.
const SENT_KEPT: usize = if cfg!(test) { 3 } else { 500 };

/// The most lines of a replay in one request (`POST /events/batch`), and the most bytes of them:
/// the hub takes no body over 2 MB.
const BATCH_LINES: usize = 100;
const BATCH_BYTES: usize = 1_000_000;

/// How long ordinary writes spool without asking the hub after a post got no answer.
const COOLDOWN: Duration = Duration::from_secs(60);

/// How much later each next URL of a list is tried: an address that takes packets and never
/// answers costs a command this, not a connect timeout.
const NEXT_HUB_AFTER: Duration = Duration::from_millis(250);

/// How long a post waits for the hub's answer before the event goes to the spool.
const POST_TIMEOUT: Duration = Duration::from_secs(10);
// A test that sits this wait out shortens it, for its own thread only: every other test waits
// as the product does, so a slow machine misses no answer (#1563).
#[cfg(test)]
thread_local!(pub(crate) static SHORT_POST: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) });
fn post_timeout() -> Duration {
    #[cfg(test)]
    if let Some(short) = SHORT_POST.get() {
        return short;
    }
    POST_TIMEOUT
}

/// How long a URL of a list has to answer a probe, which costs a hub next to nothing. One that
/// connects and stays silent is a hub that hangs, or one still reading its log.
///
/// It ends clearly after `CONNECT_LIMIT`: were the two equal, the probe's own limit would end one
/// to an address that drops packets, which would then pass for a silent hub (#1480).
const PROBE_LIMIT: Duration = Duration::from_secs(4);

/// How long connecting may take.
const CONNECT_LIMIT: Duration = Duration::from_secs(3);

/// The hub's URLs, in the order to try them (#1427): one hub at several addresses.
struct Hubs {
    urls: Vec<String>,
    pick: std::sync::Mutex<Pick>,
}

#[derive(Default)]
struct Pick {
    /// The URL in use, kept until a request to it fails.
    now: Option<usize>,
    /// The URL last said to be in use. Until one is said, that is the first.
    said: usize,
}

impl Hubs {
    /// A comma-separated list, or one URL. Never empty: an empty one fails at the first request.
    fn parse(list: &str) -> Self {
        let mut urls: Vec<String> = list
            .split(',')
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty())
            .collect();
        if urls.is_empty() {
            urls.push(String::new());
        }
        Self {
            urls,
            pick: Default::default(),
        }
    }

    /// Uses URL `i` from now on. Returns what to log when that is a change.
    fn picked(&self, i: usize) -> Option<String> {
        let mut pick = self.pick.lock().unwrap();
        pick.now = Some(i);
        let before = std::mem::replace(&mut pick.said, i);
        (before != i).then(|| format!("now using hub {} (was {})", self.urls[i], self.urls[before]))
    }

    /// A request to URL `i` failed: the next one looks for a hub again. A late failure of a URL
    /// already left changes nothing.
    fn failed(&self, i: usize) {
        let mut pick = self.pick.lock().unwrap();
        if pick.now == Some(i) {
            pick.now = None;
        }
    }
}

/// The hubs of a command and the one it uses, for every client it makes: one that stays open
/// (`agent-fleet tui`) neither asks a dead address at each read nor says the same change again.
#[derive(Default)]
pub(crate) struct KeptHubs(std::sync::Mutex<Option<(String, std::sync::Arc<Hubs>)>>);

impl KeptHubs {
    /// Those of `list`, chosen anew once the list is another one.
    fn of(&self, list: &str) -> std::sync::Arc<Hubs> {
        let mut kept = self.0.lock().unwrap();
        match &*kept {
            Some((of, hubs)) if of == list => hubs.clone(),
            _ => {
                let hubs = std::sync::Arc::new(Hubs::parse(list));
                *kept = Some((list.to_string(), hubs.clone()));
                hubs
            }
        }
    }
}

/// A hub writes its log at least this often: each host reports every minute.
const LOG_FRESH: Duration = Duration::from_secs(10 * 60);

/// Whether a hub runs on the log `db`: the file, or its write-ahead log, changed within
/// `LOG_FRESH`. A hub that moved to another machine leaves its log behind.
fn hub_runs_on(db: &Path) -> bool {
    [db.to_path_buf(), db.with_extension("db-wal")]
        .iter()
        .filter_map(|f| std::fs::metadata(f).ok()?.modified().ok())
        // A time ahead of the clock is a write just now.
        .any(|t| t.elapsed().is_ok_and(|age| age < LOG_FRESH) || t.elapsed().is_err())
}

/// Whether a hub's URL is written as this machine's: `localhost`, `127.0.0.0/8` or `::1`. The
/// near end of a tunnel is too (`hub_runs_on` tells them apart).
fn on_this_machine(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    url.host_str().is_some_and(|h| {
        let ip = h.trim_start_matches('[').trim_end_matches(']').parse();
        h == "localhost" || ip.is_ok_and(|ip: std::net::IpAddr| ip.is_loopback())
    })
}

/// The URL a request goes to.
struct Target {
    i: usize,
    /// It took the token, now or when it was picked. Otherwise it is only the likeliest one, and
    /// looking again at once finds nothing better.
    ours: bool,
    /// Every URL of the list refused the token.
    all_refused: bool,
}

/// Whether `r` is an answer a hub gives, not a web server's that has its address now: a hub
/// speaks JSON and event streams to a client.
fn from_hub(r: &reqwest::Response) -> bool {
    r.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("application/json") || t.starts_with("text/event-stream"))
}

#[derive(Clone)]
pub struct Client {
    hubs: std::sync::Arc<Hubs>,
    token: String,
    http: reqwest::Client,
    spool: PathBuf,
    /// When a post last got no answer: ordinary writes spool at once until the cooldown ends, so
    /// a hung hub costs one timeout, not one per write (#665).
    cooling_until: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    post_timeout: Duration,
    /// Lets the ordering test pause both the current locked append and the former separate append.
    #[cfg(test)]
    before_spool_append: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// A test ends the replay here, as a killed flusher would.
    #[cfg(test)]
    dies_at: Option<&'static str>,
}

/// What a batch came to.
enum Batch {
    /// What became of each line the hub took, from the first; it may have stopped early.
    Judged(Vec<Post>),
    /// No line was judged, and each is to be sent by itself.
    ByLine,
    Transient(String),
}

/// A status that is a verdict on what was sent.
fn refuses(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::FORBIDDEN
            | StatusCode::CONFLICT
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNSUPPORTED_MEDIA_TYPE
            | StatusCode::UNPROCESSABLE_ENTITY
    )
}

/// What a hub says of one event, by the status and the body it gives it.
fn judged(status: StatusCode, body: &Value) -> Post {
    match body["error"].as_str() {
        _ if status.is_success() => Post::Ok {
            duplicate: body["duplicate"].as_bool().unwrap_or(false),
            id: body["id"].as_str().map(str::to_string),
        },
        // A verdict needs the hub's own error body: a bare 403 or 413 from a proxy is not one.
        Some(why) if refuses(status) => Post::Refused(Refused {
            status,
            message: why.to_string(),
        }),
        why => Post::Transient(format!("{status} {}", why.unwrap_or(""))),
    }
}

/// The first of `lines` and those after it that go with it: at most `most`, `BATCH_BYTES`
/// together, and up to one that is not JSON. `Err`: the first is not.
fn readable(lines: &[String], most: usize) -> serde_json::Result<Vec<Value>> {
    let mut chunk = vec![serde_json::from_str(&lines[0])?];
    let mut bytes = lines[0].len();
    for line in lines.iter().take(most).skip(1) {
        bytes += line.len();
        let Ok(event) = serde_json::from_str(line) else {
            break;
        };
        if bytes > BATCH_BYTES {
            break;
        }
        chunk.push(event);
    }
    Ok(chunk)
}

#[derive(Debug, PartialEq)]
pub enum Sent {
    Accepted {
        duplicate: bool,
    },
    /// Kept in the local spool; the string says why it was not sent.
    Spooled(String),
}

#[derive(Debug, Default, PartialEq)]
pub struct Flushed {
    pub sent: usize,
    pub rejected: usize,
    pub left: usize,
    /// Replay stopped after the caller's per-pass limit, with lines still waiting.
    pub capped: bool,
    /// Why replay stopped with events left, so callers can say it instead of guessing.
    pub stuck: Option<String>,
}

/// What a spool may leave in a data folder: its two locks, and the files that hold lines.
const SPOOL_LOCKS: [&str; 2] = ["spool.lock", "spool.flush"];
const SPOOL_LINES: [&str; 4] = [
    "spool.jsonl",
    "spool.tmp",
    "spool.rejected.jsonl",
    "spool.verdicts.jsonl",
];

/// The folders of an instance's folder that hold its agents' notes: the context snapshots
/// (`context_snapshot::context_file`), and the read cursors and turn marks of `signal`.
const AGENT_NOTES: [&str; 2] = ["claude-context", "said"];

/// Whether `dir` holds nothing but a spool with no line in it: what a CLI leaves in the folder of
/// an instance that never was one, or is over (#2623). A line that waits, or was refused, means
/// somebody wrote there for real; so does anything else, or a folder that cannot be listed.
pub(crate) fn only_a_drained_spool(dir: &Path) -> bool {
    drained_spool_and(dir, &[])
}

/// [`only_a_drained_spool`], but for the `folders` named: a file or a link of such a name is not
/// one of them.
fn drained_spool_and(dir: &Path, folders: &[&str]) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.into_iter().all(|e| {
        let Ok(e) = e else { return false };
        let name = e.file_name();
        let is = |names: &[&str]| names.iter().any(|n| name == *n);
        is(&SPOOL_LOCKS)
            || is(&SPOOL_LINES) && e.metadata().is_ok_and(|m| m.is_file() && m.len() == 0)
            || is(folders) && e.file_type().is_ok_and(|t| t.is_dir())
    })
}

/// Removes the folder of a released instance that holds nothing but a drained spool and its
/// agents' notes (#1290): under the spool's lock, and not while a replay runs. No link is
/// followed, `dir` included. Whether it is gone.
pub(crate) fn remove_released_instance(dir: &Path) -> bool {
    let may_go = || {
        std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
            && drained_spool_and(dir, &AGENT_NOTES)
    };
    // Asked first: the locks are not made in a folder that stays.
    if !may_go() {
        return false;
    }
    let held = crate::lock::lock_blocking(&dir.join(SPOOL_LOCKS[0]));
    let flusher = crate::lock::try_lock(&dir.join(SPOOL_LOCKS[1]));
    let (Ok(_held), Ok(Some(_flusher))) = (held, flusher) else {
        return false;
    };
    if !may_go() {
        return false;
    }
    for name in AGENT_NOTES {
        let _ = std::fs::remove_dir_all(dir.join(name));
    }
    for name in SPOOL_LINES.iter().chain(&SPOOL_LOCKS) {
        let _ = std::fs::remove_file(dir.join(name));
    }
    std::fs::remove_dir(dir).is_ok()
}

/// How long a replay may go without sending a line before the program that holds it is named
/// (#2618). One line takes at most `POST_TIMEOUT`.
const REPLAY_STILL: Duration = Duration::from_secs(60);

/// The replay lock while this process replays. Its file says who holds it, and its time of
/// change when that one last moved; it is emptied again on release, so that a holder that
/// writes nothing there (an older binary) is not taken for this one.
struct Replaying(crate::lock::Held);

impl Replaying {
    fn start(held: crate::lock::Held) -> Self {
        // Naming the holder is help for a reader: a write that fails stops no replay.
        let _ = held.note(&holder_note(std::process::id()));
        let _ = held.touch();
        Replaying(held)
    }

    fn moved(&self) {
        let _ = self.0.touch();
    }
}

impl Drop for Replaying {
    fn drop(&mut self) {
        let _ = self.0.note("");
    }
}

/// `pid`, when it started, and the command it runs, as the replay lock's file holds them.
fn holder_note(pid: u32) -> String {
    let started = crate::platform::started(pid).map_or(0, |t| t.timestamp());
    let command = command_of(std::env::args().skip(1));
    format!(
        "{pid} {started} agent-fleet {}",
        command.unwrap_or_default()
    )
}

/// The command among this program's arguments. Every flag that stands before it takes a value,
/// which may be an address or an agent's name: neither is the command.
fn command_of(mut words: impl Iterator<Item = String>) -> Option<String> {
    while let Some(word) = words.next() {
        if !word.starts_with("--") {
            return Some(word);
        }
        if !word.contains('=') {
            words.next();
        }
    }
    None
}

/// The process the note names, when it is the one that wrote it: a pid can be taken again.
fn noted_holder(note: &str) -> Option<String> {
    let mut words = note.splitn(3, ' ');
    let pid: u32 = words.next()?.parse().ok()?;
    let started = DateTime::from_timestamp(words.next()?.parse().ok()?, 0)?;
    let command = words.next()?.trim_end();
    crate::proof::same_start(started, crate::platform::started(pid))
        .then(|| format!("pid {pid} ({command})"))
}

/// What to say of the replay of `spool` when a proved holder of it has not moved for
/// `REPLAY_STILL`; with none proved, nothing. The caller knows that the lock is held. Nothing
/// here ends anybody.
fn still_replay(spool: &Path) -> Option<String> {
    let lock = spool.with_extension("flush");
    let moved = std::fs::metadata(&lock).ok()?.modified().ok()?;
    if moved.elapsed().ok()? < REPLAY_STILL {
        return None;
    }
    let who = noted_holder(&std::fs::read_to_string(&lock).ok()?)?;
    Some(format!(
        "{who} holds the replay and has not moved since {}; look at that program",
        DateTime::<Utc>::from(moved).format("%Y-%m-%dT%H:%M:%SZ")
    ))
}

/// For `doctor`: lines wait in `spool`, and who replays it stands still.
pub(crate) fn stalled_replay(spool: &Path) -> Option<String> {
    let waits = std::fs::metadata(spool).is_ok_and(|m| m.len() > 0);
    // Asked in this order: the lock is probed only when its file looks stale.
    let said = still_replay(spool).filter(|_| waits)?;
    crate::lock::is_held(&spool.with_extension("flush")).then_some(said)
}

/// What a look for one event in the hub's log came to (`Client::find_event`).
#[derive(Debug)]
pub enum Found {
    Event(Box<Event>),
    Not,
}

/// The hub's verdict on one replayed event, as `spool.verdicts.jsonl` keeps it.
#[derive(Debug, Serialize, Deserialize)]
pub struct Verdict {
    pub id: String,
    pub status: u16,
    pub why: String,
}

/// `Client::verdicts` of the spool at `spool`, for a program that never asks the hub.
pub(crate) fn verdicts_of(spool: &Path) -> Result<Vec<Verdict>> {
    let path = spool.with_extension("verdicts.jsonl");
    match std::fs::read(&path) {
        Ok(t) => Ok(t
            .split(|&b| b == b'\n')
            .filter_map(|l| serde_json::from_slice(l).ok())
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// What a hub's address gave ([`Client::hub_says`]).
pub(crate) enum HubSays {
    State(Box<State>),
    /// Nothing answers.
    Down,
    /// Something that is not this instance's hub: it refuses the token or is no hub.
    Foreign,
    /// A hub that answers with an error, or a state this binary cannot read.
    Error(String),
}

/// `POST /board/undo` came after the answer that stands, named here, was sent.
#[derive(Debug)]
pub struct Late(pub String);

impl std::fmt::Display for Late {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "too late to undo: the answer \"{}\" was sent", self.0)
    }
}

impl std::error::Error for Late {}

/// A reply that lacks what the hub says: a web server at the hub's old address, say. Nothing is
/// known of the request, so it is no [`Refused`].
fn unconfirmed(status: StatusCode) -> anyhow::Error {
    anyhow::anyhow!("{status}, but not from a hub")
}

/// The hub's words for a press it did not take.
fn refused(status: StatusCode, body: &Value) -> anyhow::Error {
    let message = body["error"].as_str().unwrap_or("").to_string();
    Refused { status, message }.into()
}

/// One answer pressed on an Inbox card.
#[derive(Debug, Clone, PartialEq)]
pub struct Press {
    /// Made once per press and sent again on a retry, so the hub takes it once.
    pub id: String,
    pub text: String,
    pub approve: bool,
    /// The card sent back (#2881): "the asker should have answered this".
    pub avoidable: bool,
}

/// An answer the hub holds: what an Undo names, and how long it may still be taken back.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    pub held: String,
    pub left: Duration,
}

/// A non-success answer from the hub. On POST it is a verdict on the event (400, 403, 409, 413,
/// 415, 422 with an error body) and is not retried; on GET it is any non-2xx status.
#[derive(Clone, Debug)]
pub struct Refused {
    pub status: StatusCode,
    pub message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "hub refused ({}): {}", self.status, self.message)
    }
}

impl std::error::Error for Refused {}

/// Reads the hub's state each `poll` until `pick` takes an answer from it, for `limit`. A hub that
/// refuses the read ends the wait. One that does not answer is asked again, and why is said once
/// per reason. `Err` inside is the time limit: the hub's last error for the caller's message, or
/// nothing when the hub answered to the end.
pub(crate) async fn follow<T, Fut>(
    fetch: impl Fn() -> Fut,
    what: &str,
    poll: Duration,
    limit: Duration,
    mut pick: impl FnMut(State) -> Option<T>,
) -> Result<std::result::Result<T, String>>
where
    Fut: Future<Output = Result<State>>,
{
    let deadline = tokio::time::Instant::now() + limit;
    let mut last: Option<String> = None;
    loop {
        match fetch().await {
            Ok(s) => {
                if let Some(answer) = pick(s) {
                    return Ok(Ok(answer));
                }
                last = None;
            }
            Err(e) if e.downcast_ref::<Refused>().is_some() => {
                bail!("waiting for the {what}: {e:#}");
            }
            Err(e) => {
                let e = format!("{e:#}");
                if last.as_deref() != Some(e.as_str()) {
                    eprintln!("waiting for the {what}: the hub did not answer: {e}");
                }
                last = Some(e);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(Err(last
                .map(|e| format!("; the hub's last error: {e}"))
                .unwrap_or_default()));
        }
        tokio::time::sleep(poll).await;
    }
}

#[derive(Clone)]
enum Post {
    Ok {
        duplicate: bool,
        /// The hub's id for it: where a retry stands for an older event, that one's.
        id: Option<String>,
    },
    Refused(Refused),
    /// Unreachable, timed out, or any answer that says nothing about the event (401, 404, 429,
    /// 5xx…): kept and retried, never dropped.
    Transient(String),
}

/// The hub's `/state`. A hub that has not the mend of #2923 writes `since` twice for an agent
/// past a prompt, which no derived reader takes: read through a map, where the later one stands.
fn read_state(body: &[u8]) -> serde_json::Result<State> {
    serde_json::from_slice(body).or_else(|e| {
        serde_json::from_slice::<Value>(body)
            .and_then(serde_json::from_value)
            .map_err(|_| e)
    })
}

impl Client {
    /// `base` is the hub's URL, or a comma-separated list of them (`Hubs`).
    pub fn new(base: &str, token: String, spool: PathBuf) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_LIMIT)
            .build()
            .expect("http client");
        Self {
            hubs: std::sync::Arc::new(Hubs::parse(base)),
            token,
            http,
            spool,
            cooling_until: Default::default(),
            post_timeout: post_timeout(),
            #[cfg(test)]
            before_spool_append: None,
            #[cfg(test)]
            dies_at: None,
        }
    }

    /// `new`, with the hub in use taken from `kept` and left there.
    pub(crate) fn keeping(kept: &KeptHubs, base: &str, token: String, spool: PathBuf) -> Self {
        Self {
            hubs: kept.of(base),
            ..Self::new(base, token, spool)
        }
    }

    /// The hub URL requests go to now; the first when none answers.
    pub(crate) async fn hub_url(&self) -> &str {
        &self.hubs.urls[self.hub().await.map_or(0, |t| t.i)]
    }

    /// The URL in use, else the first of the list that answers with this token. With none, the
    /// likeliest: one that connects and stays silent, else one that answered otherwise; the
    /// caller's own request then says what is wrong. `Err` when none could be connected to.
    async fn hub(&self) -> reqwest::Result<Target> {
        let target = |i, ours, all_refused| Target {
            i,
            ours,
            all_refused,
        };
        // Nothing to choose between, so nothing to look for after a failure either.
        if self.hubs.urls.len() == 1 {
            return Ok(target(0, false, false));
        }
        let now = self.hubs.pick.lock().unwrap().now;
        if let Some(i) = now {
            return Ok(target(i, true, false));
        }
        let mut probes: futures_util::stream::FuturesUnordered<_> =
            (0..self.hubs.urls.len()).map(|i| self.probe(i)).collect();
        // The first URL, in the list's order, of each kind of failure.
        let first = |seen: Option<usize>, i: usize| Some(seen.map_or(i, |s| s.min(i)));
        let (mut silent, mut answered, mut refused) = (None, None, 0);
        let mut dead: Option<(usize, reqwest::Error)> = None;
        while let Some((i, res)) = probes.next().await {
            // `None`: the probe's limit ran out, the address connected or not yet given up on.
            let Some(res) = res else {
                silent = first(silent, i);
                continue;
            };
            match res {
                Ok(r) if r.status().is_success() && from_hub(&r) => {
                    if let Some(line) = self.hubs.picked(i) {
                        eprintln!("agent-fleet: {line}");
                    }
                    return Ok(target(i, true, false));
                }
                Ok(r) => {
                    answered = first(answered, i);
                    refused += usize::from(r.status() == StatusCode::UNAUTHORIZED);
                }
                Err(e) if e.is_connect() => {
                    if dead.as_ref().is_none_or(|(d, _)| i < *d) {
                        dead = Some((i, e));
                    }
                }
                Err(_) => silent = first(silent, i),
            }
        }
        match (silent.or(answered), dead) {
            (None, Some((_, e))) => Err(e),
            (i, _) => Ok(target(
                i.unwrap_or(0),
                false,
                refused == self.hubs.urls.len(),
            )),
        }
    }

    /// Asks URL `i` for `/schema`: every hub has it, behind the token, and answers it without its
    /// log's lock.
    ///
    /// The limit is ours, not the request's: `timeout` looks at the request before its own clock,
    /// reqwest at its deadline first. So a machine that stood still past both limits still hears
    /// that it could not connect, and a dead address does not pass for a silent one (#2144).
    async fn probe(&self, i: usize) -> (usize, Option<reqwest::Result<reqwest::Response>>) {
        tokio::time::sleep(NEXT_HUB_AFTER * i as u32).await;
        let res = self
            .http
            .get(format!("{}/schema", self.hubs.urls[i]))
            .bearer_auth(&self.token)
            .send();
        let res = tokio::time::timeout(PROBE_LIMIT, res).await.ok();
        (i, res)
    }

    /// Sends the request `build` makes for a hub URL. With a list, a failure, a `401` (a hub is
    /// there, but another one) or an answer no hub gives leaves that URL. A request no hub took,
    /// refused so or never connected, goes to the next URL that takes the token.
    async fn send(
        &self,
        build: impl Fn(&str) -> reqwest::RequestBuilder,
    ) -> reqwest::Result<reqwest::Response> {
        let to = |i: usize| build(&self.hubs.urls[i]).bearer_auth(&self.token).send();
        let target = self.hub().await?;
        let mut res = to(target.i).await;
        let untaken = match &res {
            Ok(r) if r.status() == StatusCode::UNAUTHORIZED => true,
            Ok(r) if from_hub(r) => return res,
            // It may have reached the hub through a proxy: not sent twice.
            Ok(_) => false,
            Err(e) => e.is_connect(),
        };
        self.hubs.failed(target.i);
        let mut all_refused = target.all_refused;
        if untaken
            && target.ours
            && let Ok(next) = self.hub().await
        {
            all_refused = next.all_refused;
            if next.ours {
                res = to(next.i).await;
                if res.is_err() {
                    self.hubs.failed(next.i);
                }
            }
        }
        match res {
            Ok(r) if all_refused && r.status() == StatusCode::UNAUTHORIZED => Ok(every_refused(&r)),
            res => res,
        }
    }

    async fn post(&self, event: &Value) -> Post {
        let res = self
            .send(|hub| {
                self.http
                    .post(format!("{hub}/events"))
                    .timeout(self.post_timeout)
                    .json(event)
            })
            .await;
        let res = match res {
            Ok(r) => {
                *self.cooling_until.lock().unwrap() = None;
                r
            }
            Err(e) => {
                *self.cooling_until.lock().unwrap() = Some(std::time::Instant::now() + COOLDOWN);
                return Post::Transient(e.to_string());
            }
        };
        let status = res.status();
        if status.is_success() && !from_hub(&res) {
            // Taken for a yes, it would lose the event.
            return Post::Transient(format!("{status}, but not from a hub"));
        }
        judged(status, &res.json().await.unwrap_or_default())
    }

    /// Many spooled lines in one request (#2676).
    async fn post_batch(&self, events: &[Value]) -> Batch {
        let body = serde_json::json!({ "events": events });
        let res = self
            .send(|hub| {
                self.http
                    .post(format!("{hub}/events/batch"))
                    .timeout(self.post_timeout)
                    .json(&body)
            })
            .await;
        let res = match res {
            Ok(r) => {
                *self.cooling_until.lock().unwrap() = None;
                r
            }
            Err(e) => {
                *self.cooling_until.lock().unwrap() = Some(std::time::Instant::now() + COOLDOWN);
                // Too slow as one request: each line may still be in time by itself.
                return if e.is_timeout() && !e.is_connect() {
                    Batch::ByLine
                } else {
                    Batch::Transient(e.to_string())
                };
            }
        };
        let status = res.status();
        // Said of the request, not of a line. A hub from before has no such route and answers
        // 404 with no body, so who answered is not asked.
        if matches!(status.as_u16(), 404 | 405) || refuses(status) {
            return Batch::ByLine;
        }
        if !status.is_success() || !from_hub(&res) {
            let body: Value = res.json().await.unwrap_or_default();
            let why = body["error"].as_str().unwrap_or("");
            return Batch::Transient(format!("{status} {why}"));
        }
        let body: Value = res.json().await.unwrap_or_default();
        let Some(results) = body["results"].as_array() else {
            return Batch::ByLine;
        };
        if results.is_empty() {
            return Batch::Transient("the hub took no line of a batch".into());
        }
        // Each result is its line's: the id that was sent, or, for a retry that stands for an
        // older event, that one's.
        let theirs = results.len() <= events.len()
            && results
                .iter()
                .zip(events)
                .all(|(r, e)| r["id"] == e["id"] || r["duplicate"] == true);
        if !theirs {
            return Batch::ByLine;
        }
        let post = |r: &Value| {
            let status = r["status"].as_u64().and_then(|s| u16::try_from(s).ok());
            match status.and_then(|s| StatusCode::from_u16(s).ok()) {
                Some(status) => judged(status, r),
                None => Post::Transient("a result with no status".into()),
            }
        };
        Batch::Judged(results.iter().map(post).collect())
    }

    /// An ordinary write: sent if the hub is reachable, otherwise spooled for a later replay.
    /// Spooled events go first, so the hub sees writes in the order they were made.
    /// The event is checked here first, so nothing the hub would refuse is ever spooled.
    pub async fn write(&self, e: &Envelope<Known>) -> Result<Sent> {
        let raw = self.check(e)?;
        match e.body {
            Known::TaskAssigned(_) => {
                bail!("task.assigned is exclusive: use write_exclusive, it is never spooled");
            }
            Known::TaskUnassigned(_) | Known::TaskState(_) => bail!(
                "{} is exclusive: use write_unspooled, it is never spooled",
                e.body.type_name()
            ),
            _ => {}
        }
        // After a failed post the hub is not asked again until the cooldown ends; the spool keeps
        // the order, and the periodic replay is the probe.
        let cooling = self
            .cooling_until
            .lock()
            .unwrap()
            .is_some_and(|t| std::time::Instant::now() < t);
        if cooling {
            self.spool_append(&raw)?;
            return Ok(Sent::Spooled("hub did not answer; retrying shortly".into()));
        }
        let (f, own_post) = self.flush_spool_or_append(Some(&raw), None).await?;
        if let Some(post) = own_post {
            return match post {
                Post::Ok { duplicate, .. } => Ok(Sent::Accepted { duplicate }),
                Post::Refused(r) => Err(r.into()),
                Post::Transient(why) => Ok(Sent::Spooled(why)),
            };
        }
        if f.left > 0 {
            let why = f.stuck.unwrap_or_else(|| self.replaying());
            return Ok(Sent::Spooled(format!(
                "{} earlier writes still spooled: {why}",
                f.left
            )));
        }
        match self.post(&raw).await {
            Post::Ok { duplicate, .. } => Ok(Sent::Accepted { duplicate }),
            Post::Refused(r) => Err(r.into()),
            Post::Transient(why) => {
                self.spool_append(&raw)?;
                Ok(Sent::Spooled(why))
            }
        }
    }

    /// Attaches a picture to the open ask `ask` (#761); never spooled. Returns its name on the hub.
    pub async fn attach_image(&self, ask: &str, bytes: Vec<u8>) -> Result<String> {
        let bytes = axum::body::Bytes::from(bytes);
        let res = self
            .send(|hub| {
                self.http
                    .post(format!("{hub}/asks/{ask}/images"))
                    .timeout(Duration::from_secs(60))
                    .body(bytes.clone())
            })
            .await
            .context("hub unreachable")?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        let body: Value = serde_json::from_str(&text).unwrap_or_default();
        match (body["name"].as_str(), body["error"].as_str()) {
            (Some(name), _) if status.is_success() => Ok(name.to_string()),
            (_, Some(why)) => bail!("{status}: {why}"),
            _ if status == StatusCode::NOT_FOUND => {
                bail!("{status}: this hub takes no pictures (it is older than this client)")
            }
            _ => bail!("{status}: {}", text.chars().take(200).collect::<String>()),
        }
    }

    /// A write whose decision depends on the hub's current state: sent or refused, never spooled.
    /// It still waits for earlier spooled writes, so it cannot overtake them.
    pub async fn write_unspooled(&self, e: &Envelope<Known>) -> Result<()> {
        let raw = self.check(e)?;
        if let Known::TaskAssigned(_) = e.body {
            bail!("task.assigned is exclusive: use write_exclusive, it is never spooled");
        }
        let f = self.flush_spool().await?;
        if f.left > 0 {
            bail!(
                "{} earlier writes are still spooled ({}); {} waits for them",
                f.left,
                f.stuck.unwrap_or_else(|| self.replaying()),
                e.body.type_name()
            );
        }
        match self.post(&raw).await {
            Post::Ok { .. } => Ok(()),
            Post::Refused(r) => Err(r.into()),
            Post::Transient(why) => bail!(
                "hub unreachable ({why}); {} is refused, not spooled",
                e.body.type_name()
            ),
        }
    }

    /// Puts `e` in the spool without sending anything: for a writer on a budget — the event
    /// is safe before any network wait, and `flush_spool` sends it when the hub answers.
    pub fn queue(&self, e: &Envelope<Known>) -> Result<()> {
        let raw = self.check(e)?;
        match e.body {
            Known::TaskAssigned(_) => {
                bail!("task.assigned is exclusive: use write_exclusive, it is never spooled");
            }
            Known::TaskUnassigned(_) | Known::TaskState(_) => bail!(
                "{} is exclusive: use write_unspooled, it is never spooled",
                e.body.type_name()
            ),
            _ => {}
        }
        self.spool_append(&raw)
    }

    /// An exclusive write needs the sequencer: with the hub unreachable it fails instead of spooling.
    /// It also waits for the spool: overtaking a spooled release would earn a false 409.
    pub async fn write_exclusive(&self, e: &Envelope<Known>) -> Result<bool> {
        Ok(self.write_exclusive_id(e).await?.0)
    }

    /// `write_exclusive`, with the id the hub answered.
    pub async fn write_exclusive_id(&self, e: &Envelope<Known>) -> Result<(bool, String)> {
        let raw = self.check(e)?;
        let f = self.flush_spool().await?;
        if f.left > 0 {
            bail!(
                "{} earlier writes are still spooled ({}); {} waits for them",
                f.left,
                f.stuck.unwrap_or_else(|| self.replaying()),
                e.body.type_name()
            );
        }
        match self.post(&raw).await {
            Post::Ok { duplicate, id } => Ok((duplicate, id.unwrap_or_else(|| e.id.clone()))),
            Post::Refused(r) => Err(r.into()),
            Post::Transient(why) => {
                bail!(
                    "hub unreachable ({why}); {} is exclusive, so it is refused, not spooled",
                    e.body.type_name()
                )
            }
        }
    }

    /// The hub's own write rules, applied locally.
    pub(crate) fn check(&self, e: &Envelope<Known>) -> Result<Value> {
        let raw = serde_json::to_value(e)?;
        if let Err(r) = crate::event::parse_strict(&raw) {
            bail!("invalid event, not sent: {r:?}");
        }
        // A background session that is no agent's inherited its name (#2619).
        if e.actor.kind == crate::event::ActorKind::Agent
            && let Some(why) = crate::whose::refusal()
        {
            bail!(why);
        }
        Ok(raw)
    }

    /// Runs `f` holding the spool lock. Held only for local file work, never across a request,
    /// and never across a sync but that of a rewrite that leaves lines unsent (#2611): a sync
    /// waits seconds for a busy disk, and every writer waits for this lock.
    fn locked<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let lock = self.spool.with_extension("lock");
        let _held = crate::lock::lock_blocking_read_only_too(&lock)?;
        f()
    }

    fn spool_lines(&self) -> Result<Vec<String>> {
        match std::fs::read_to_string(&self.spool) {
            Ok(t) => Ok(t
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_string)
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn spool_append(&self, raw: &Value) -> Result<()> {
        let line = serde_json::to_string(raw)?;
        // Keep the hook on the legacy separate-append path too:
        // the ordering test proves that shape red.
        #[cfg(test)]
        if let Some(hook) = &self.before_spool_append {
            hook();
        }
        // Synced outside the lock. A replay that rewrote the spool meanwhile synced the line in
        // the new file; one that emptied it had sent the line.
        self.locked(|| write_line(&self.spool, &line))?
            .sync_data()?;
        Ok(())
    }

    fn reject(&self, line: &str, why: &str) -> Result<()> {
        // `why` holds no quoted value. The rejected file keeps the line alone; a hub's refusal
        // has its id, status and reason in the verdicts file, an unreadable line nowhere else.
        eprintln!("agent-fleet: moving a spooled event to the rejected file: {why}");
        let mut rej = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.spool.with_extension("rejected.jsonl"))?;
        writeln!(rej, "{line}")?;
        Ok(())
    }

    /// Every refusal recorded so far. A line torn by a full disk or a kill is skipped: its event
    /// was still spooled, so a later replay recorded it again on a fresh line.
    pub fn verdicts(&self) -> Result<Vec<Verdict>> {
        verdicts_of(&self.spool)
    }

    /// Marks every refused event in `replica`, whichever process replayed it. Returns the ones
    /// that changed.
    pub fn apply_verdicts(&self, replica: &Store) -> Result<Vec<Verdict>> {
        let mut changed = Vec::new();
        for v in self.verdicts()? {
            let to = Standing::Refused {
                status: v.status,
                why: v.why.clone(),
            };
            if replica.advance(&v.id, to)? {
                changed.push(v);
            }
        }
        Ok(changed)
    }

    /// Why a writer that found the replay taken leaves its line waiting.
    pub(crate) fn replaying(&self) -> String {
        still_replay(&self.spool).unwrap_or_else(|| "another process is replaying".into())
    }

    /// Replays the spool in order. Stops at the first transient failure and keeps the rest.
    /// Replay is safe to repeat: the hub ignores ids it already has.
    pub async fn flush_spool(&self) -> Result<Flushed> {
        Ok(self.flush_spool_or_append(None, None).await?.0)
    }

    /// Replays at most `limit` lines, leaving the rest for the next host sync pass.
    pub(crate) async fn flush_spool_limited(&self, limit: usize) -> Result<Flushed> {
        if limit == 0 {
            bail!("spool replay limit must be positive");
        }
        Ok(self.flush_spool_or_append(None, Some(limit)).await?.0)
    }

    /// An ordinary writer supplies its event so a busy flusher's spool decision and the append
    /// happen under the same lock. Without that, replay can finish between the decision and the
    /// append, allowing a later direct write to overtake it.
    async fn flush_spool_or_append(
        &self,
        raw: Option<&Value>,
        limit: Option<usize>,
    ) -> Result<(Flushed, Option<Post>)> {
        let line = raw.map(serde_json::to_string).transpose()?;
        let own_id = raw.and_then(|r| r["id"].as_str());
        let (pending, flusher, written) = self.locked(|| {
            let pending = self.spool_lines()?.len();
            if pending == 0 {
                return Ok((0, None, None));
            }
            // The line goes to the spool either way: this flush sends it, or the one that runs.
            let flusher = crate::lock::try_lock(&self.spool.with_extension("flush"))?;
            let mut written = None;
            if let Some(line) = &line {
                #[cfg(test)]
                if let Some(hook) = &self.before_spool_append
                    && flusher.is_none()
                {
                    hook();
                }
                written = Some(write_line(&self.spool, line)?);
            }
            Ok((pending, flusher, written))
        })?;
        // Before the sync below, which may wait for seconds under the holder's name.
        let mut flusher = flusher.map(Replaying::start);
        if let Some(f) = written {
            f.sync_data()?;
        }
        if pending == 0 {
            return Ok((Flushed::default(), None));
        }
        if flusher.is_none() {
            return Ok((
                Flushed {
                    left: pending,
                    ..Flushed::default()
                },
                None,
            ));
        }
        let mut out = Flushed::default();
        let mut own_post = None;
        // Lines at the head of the spool that are judged and still in it. Only the holder of the
        // replay lock takes lines out, so they stay at the head.
        let mut sent = 0;
        // A hub that took no batch once is not asked again in this replay.
        let mut by_line = false;
        loop {
            // Release the replay lock while still holding the spool lock when empty. A writer
            // then either queued before this check, or sees an empty spool and can post directly.
            let lines = self.locked(|| {
                let lines = self.spool_lines()?;
                // Fewer lines than were sent: not the file they were in, so read it whole.
                if lines.len() < sent {
                    sent = 0;
                }
                if lines.len() == sent {
                    self.drop_head(&mut sent)?;
                    flusher.take();
                    return Ok(None);
                }
                Ok(Some(lines))
            })?;
            let Some(lines) = lines else {
                out.left = 0;
                return Ok((out, own_post));
            };

            // Recorded only as the lines leave the spool: a replay cut short judges them again.
            let mut refused = Vec::new();
            let rejected_before = out.rejected;
            let mut at = sent;
            while at < lines.len() {
                let room = limit.map_or(usize::MAX, |max| {
                    max.saturating_sub(out.sent + out.rejected)
                });
                if room == 0 {
                    break;
                }
                let most = if by_line { 1 } else { room.min(BATCH_LINES) };
                let chunk = match readable(&lines[at..], most) {
                    Ok(chunk) => chunk,
                    Err(e) => {
                        let e = crate::cmdline::without_quoted(&e.to_string());
                        self.reject(&lines[at], &format!("unreadable line: {e}"))?;
                        out.rejected += 1;
                        at += 1;
                        continue;
                    }
                };
                // One line alone goes as it always did: nothing to share a commit with.
                let posts = if let [raw] = chunk.as_slice() {
                    vec![self.post(raw).await]
                } else {
                    match self.post_batch(&chunk).await {
                        Batch::Judged(posts) => posts,
                        Batch::ByLine => {
                            by_line = true;
                            continue;
                        }
                        Batch::Transient(why) => vec![Post::Transient(why)],
                    }
                };
                for (raw, post) in chunk.iter().zip(posts) {
                    if own_id.is_some_and(|id| raw["id"] == id) {
                        own_post = Some(post.clone());
                    }
                    if let Some(replaying) = &flusher {
                        replaying.moved();
                    }
                    match post {
                        Post::Ok { .. } => out.sent += 1,
                        Post::Refused(r) => {
                            if let Some(id) = raw["id"].as_str() {
                                refused.push(serde_json::to_string(&Verdict {
                                    id: id.into(),
                                    status: r.status.as_u16(),
                                    why: r.message.clone(),
                                })?);
                            }
                            let why = format!(
                                "{} refused ({}): {}; see {}",
                                raw["id"].as_str().unwrap_or("an event without an id"),
                                r.status,
                                crate::cmdline::without_quoted(&r.message),
                                self.spool.with_extension("verdicts.jsonl").display()
                            );
                            self.reject(&lines[at], &why)?;
                            out.rejected += 1;
                        }
                        Post::Transient(why) => {
                            out.stuck = Some(why);
                            break;
                        }
                    }
                    at += 1;
                }
                if out.stuck.is_some() {
                    break;
                }
            }
            sent = at;
            self.step("sent")?;
            // On disk before their lines leave the spool.
            let verdicts = self.spool.with_extension("verdicts.jsonl");
            for v in &refused {
                append_line(&verdicts, v)
                    .with_context(|| format!("write {}", verdicts.display()))?;
            }
            self.step("judged")?;
            // While writers keep adding lines the sent ones stay in the file, and it is emptied
            // once the replay catches up. It is rewritten only when this replay ends with lines
            // unsent, when a line was refused (it must not be judged a second time), or when the
            // sent ones pile up.
            let full = limit.is_some_and(|max| out.sent + out.rejected >= max);
            let ends = out.stuck.is_some() || full;
            if ends || out.rejected > rejected_before || sent >= SENT_KEPT {
                out.left = self.locked(|| self.drop_head(&mut sent))?;
                if out.stuck.is_some() {
                    return Ok((out, own_post));
                }
                if full && out.left > 0 {
                    out.capped = true;
                    return Ok((out, own_post));
                }
            }
        }
    }

    /// Takes the first `sent` lines out of the spool and returns how many stay. Called under the
    /// spool lock by the holder of the replay lock. With none left the file is emptied in place,
    /// with no sync: a power cut can only bring back lines the hub knows by their id.
    fn drop_head(&self, sent: &mut usize) -> Result<usize> {
        let lines = self.spool_lines()?;
        if *sent == 0 {
            return Ok(lines.len());
        }
        let left = &lines[(*sent).min(lines.len())..];
        if left.is_empty() {
            OpenOptions::new()
                .write(true)
                .open(&self.spool)?
                .set_len(0)?;
        } else {
            // Write, then rename: a crash leaves a whole spool, and replaying it again is
            // harmless.
            let tmp = self.spool.with_extension("tmp");
            let mut f = File::create(&tmp)?;
            for entry in left {
                writeln!(f, "{entry}")?;
            }
            f.sync_all()?;
            self.step("written")?;
            std::fs::rename(&tmp, &self.spool)?;
        }
        *sent = 0;
        Ok(left.len())
    }

    /// Where a test ends a replay, as a killed flusher would.
    fn step(&self, _at: &str) -> Result<()> {
        #[cfg(test)]
        if self.dies_at == Some(_at) {
            bail!("died at {_at}");
        }
        Ok(())
    }

    async fn get(&self, path: &str) -> Result<reqwest::Response> {
        self.get_within(path, Duration::from_secs(10)).await
    }

    async fn get_within(&self, path: &str, limit: Duration) -> Result<reqwest::Response> {
        self.get_with(path, limit, |_, r| r).await
    }

    /// `more` adds to the request, given the URL of the hub it goes to.
    async fn get_with(
        &self,
        path: &str,
        limit: Duration,
        more: impl Fn(&str, reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let res = self
            .send(|hub| more(hub, self.http.get(format!("{hub}{path}")).timeout(limit)))
            .await?;
        if !res.status().is_success() {
            let status = res.status();
            let body: Value = res.json().await.unwrap_or_default();
            return Err(Refused {
                status,
                message: body["error"].as_str().unwrap_or("").to_string(),
            }
            .into());
        }
        Ok(res)
    }

    /// One uploaded file's bytes (#1713).
    pub async fn file(&self, file: &str) -> Result<Vec<u8>> {
        let path = format!("/files/{file}");
        let res = self.get_within(&path, Duration::from_secs(60)).await?;
        Ok(res.bytes().await?.into())
    }

    /// Says `host` brings uploaded files to its agents.
    pub async fn brings_files(&self, host: &str) -> Result<()> {
        self.get_with("/files", Duration::from_secs(10), |_, r| {
            r.query(&[("host", host)])
        })
        .await
        .map(drop)
    }

    /// [`Client::state`], with what kept it from one told apart, for `setup`.
    pub(crate) async fn hub_says(&self, limit: Duration) -> HubSays {
        let why = match self.state_within(limit).await {
            Ok(s) => return HubSays::State(Box::new(s)),
            Err(e) => e,
        };
        if let Some(e) = why.downcast_ref::<reqwest::Error>()
            && (e.is_connect() || e.is_timeout())
        {
            return HubSays::Down;
        }
        match why.downcast_ref::<Refused>() {
            Some(r) if r.status == StatusCode::UNAUTHORIZED => HubSays::Foreign,
            // A hub says what is wrong in `error`; another program's 404 says nothing there.
            Some(r) if r.message.is_empty() => HubSays::Foreign,
            Some(r) => HubSays::Error(r.to_string()),
            // A state this binary cannot read, or a page that is no hub's.
            None => match self.get_within("/state", limit).await {
                Ok(r) if from_hub(&r) => HubSays::Error(format!("{why:#}")),
                _ => HubSays::Foreign,
            },
        }
    }

    /// The hub's build; `None` from a hub that does not say it.
    pub(crate) async fn hub_build(&self) -> Result<Option<String>> {
        let res = self.get("/state").await?;
        let build = res.headers().get("x-agent-fleet-build");
        Ok(build.and_then(|b| b.to_str().ok()).map(String::from))
    }

    /// `GET /decisions` (#2509): the decisions that hold and match. An error from a hub that
    /// has no such route, or while it reads its book.
    pub async fn decisions(
        &self,
        sought: &crate::state::decisions::search::Sought<'_>,
    ) -> Result<Vec<crate::state::decisions::search::Found>> {
        let mut query = vec![("q", sought.words.to_string())];
        query.extend(sought.task.map(|t| ("task", t.to_string())));
        query.extend(sought.asker.map(|a| ("asker", a.to_string())));
        query.extend(sought.all.then(|| ("all", "true".to_string())));
        let limit = Duration::from_secs(10);
        let res = self
            .get_with("/decisions", limit, |_, r| r.query(&query))
            .await?;
        Ok(res.json().await?)
    }

    /// `GET /said` (#2509): the records, each `{event, text}`.
    pub async fn said(&self, which: &[(&str, &str)]) -> Result<Vec<Value>> {
        let limit = Duration::from_secs(30);
        let res = self.get_with("/said", limit, |_, r| r.query(which)).await?;
        Ok(res.json().await?)
    }

    pub async fn state(&self) -> Result<State> {
        self.state_within(Duration::from_secs(10)).await
    }

    /// `state`, for a caller that would rather wait for a slow hub than do without it.
    pub(crate) async fn state_within(&self, limit: Duration) -> Result<State> {
        // Megabytes: gzip pays over a network and only costs time on this machine (#1664). A hub
        // that does not know it answers plain. The spool lies beside this instance's hub log.
        let log = self.spool.with_file_name("hub.db");
        let zipped = |hub: &str, r: reqwest::RequestBuilder| match on_this_machine(hub)
            && hub_runs_on(&log)
        {
            true => r,
            false => r.header(ACCEPT_ENCODING, "gzip"),
        };
        let res = self.get_with("/state", limit, zipped).await?;
        let gzip = res
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|e| e == "gzip");
        let body = res.bytes().await?;
        let mut state = if gzip {
            let mut plain = Vec::new();
            flate2::read::GzDecoder::new(&body[..])
                .read_to_end(&mut plain)
                .context("unpack the hub's state")?;
            read_state(&plain)?
        } else {
            read_state(&body)?
        };
        state.read_starts();
        Ok(state)
    }

    /// Answers an Inbox ask as the board does (`POST /board/answer`, the shared token only): the
    /// hub saves it and sends it after its Undo time. `None`: it is sent, by a hub that holds
    /// none or because the answer in force already says this.
    pub async fn answer(&self, ask: &str, press: &Press) -> Result<Option<Held>> {
        let mut body = serde_json::json!({ "ask": ask, "answer": press.text,
            "approve": press.approve, "hold": true, "press": press.id });
        if press.avoidable {
            body["avoidable"] = true.into();
        }
        let (status, body) = self.board_post("/board/answer", &body).await?;
        // `id` from a hub that holds none, `held` (null for one already sent) from the others.
        if body.get("held").is_none() && !body["id"].is_string() {
            return Err(unconfirmed(status));
        }
        let held = body["held"].as_str();
        let time = |k: &str| {
            body[k]
                .as_str()?
                .parse::<chrono::DateTime<chrono::Utc>>()
                .ok()
        };
        // By the hub's clock alone.
        let left = time("until")
            .zip(time("now"))
            .and_then(|(u, n)| (u - n).to_std().ok());
        Ok(held.zip(left).map(|(held, left)| Held {
            held: held.to_string(),
            left,
        }))
    }

    /// Takes back a held answer (`POST /board/undo`). Also `Ok` where no answer stands any
    /// more, as when another device took it back: nothing of it was sent.
    pub async fn undo(&self, ask: &str, held: &str) -> Result<()> {
        let body = serde_json::json!({ "ask": ask, "held": held });
        let (status, body) = self.board_reply("/board/undo", &body).await?;
        match status {
            _ if status.is_success() && body["undone"] == true => Ok(()),
            _ if status.is_success() => Err(unconfirmed(status)),
            // Too late, or none stands: the hub's 409 says which in `answer`. A 409 without
            // that field is a stranger's, and says neither.
            StatusCode::CONFLICT => match body.get("answer") {
                Some(Value::Null) => Ok(()),
                Some(Value::String(answer)) => Err(Late(answer.clone()).into()),
                _ => Err(unconfirmed(status)),
            },
            _ => Err(refused(status, &body)),
        }
    }

    async fn board_post(&self, path: &str, body: &Value) -> Result<(StatusCode, Value)> {
        let (status, body) = self.board_reply(path, body).await?;
        match status.is_success() {
            true => Ok((status, body)),
            false => Err(refused(status, &body)),
        }
    }

    async fn board_reply(&self, path: &str, body: &Value) -> Result<(StatusCode, Value)> {
        let res = self
            .send(|hub| {
                self.http
                    .post(format!("{hub}{path}"))
                    .timeout(Duration::from_secs(10))
                    .json(body)
            })
            .await?;
        let status = res.status();
        let ours = from_hub(&res);
        if !ours && (status.is_success() || status == StatusCode::CONFLICT) {
            return Err(unconfirmed(status));
        }
        let body = res.json().await.unwrap_or_default();
        Ok((status, if ours { body } else { Value::Null }))
    }

    /// Who the board's "Send it back" names on the card of `ask`. `None`: the board has no such
    /// button there, as on every card of a hub older than the button.
    pub async fn send_back(&self, ask: &str) -> Result<Option<String>> {
        let limit = Duration::from_secs(10);
        let res = self.get_within("/board", limit).await?;
        let (status, ours) = (res.status(), from_hub(&res));
        let board: Value = res.json().await.unwrap_or_default();
        let Some(cards) = board["inbox"].as_array().filter(|_| ours) else {
            return Err(unconfirmed(status));
        };
        let card = cards.iter().find(|c| c["id"] == ask);
        Ok(card.and_then(|c| c["send_back"].as_str()).map(String::from))
    }

    pub async fn stats(&self, since_s: i64) -> Result<Value> {
        Ok(self
            .get(&format!("/stats?since={since_s}"))
            .await?
            .json()
            .await?)
    }

    /// `GET /flow`: per project, lead time, PRs waiting for review and idle seat time.
    pub async fn flow(&self) -> Result<Value> {
        Ok(self.get("/flow").await?.json().await?)
    }

    /// `GET /board/goals/rules?project=`. The hub may fetch the repository first.
    pub async fn rules(&self, project: &str) -> Result<Value> {
        let within = Duration::from_secs(30);
        let got = self.get_with("/board/goals/rules", within, |_, r| {
            r.query(&[("project", project)])
        });
        Ok(got.await?.json().await?)
    }

    /// `GET /assess` (#2198): the finished tasks as the log has them, of `repo` or of all.
    pub async fn assess(&self, repo: Option<&str>) -> Result<Vec<crate::assess::Record>> {
        let query = repo.map_or_else(String::new, |r| format!("?repo={r}"));
        Ok(self.get(&format!("/assess{query}")).await?.json().await?)
    }

    pub async fn disk(&self) -> Result<crate::freed::Report> {
        Ok(self.get("/disk").await?.json().await?)
    }

    /// `GET /did` (#2008).
    pub async fn did(&self) -> Result<crate::did::Report> {
        Ok(self.get("/did").await?.json().await?)
    }

    /// `GET /peers` (#2570): each link's side and state, for the shared token.
    pub(crate) async fn peers(&self) -> Result<Vec<crate::peers::LinkState>> {
        Ok(self.get("/peers").await?.json().await?)
    }

    /// `GET /phones/devices` (#1853).
    pub async fn phones(&self) -> Result<Value> {
        Ok(self.get("/phones/devices").await?.json().await?)
    }

    /// A request of the operator's that is no event: sent once, never spooled.
    pub async fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let limit = Duration::from_secs(30);
        let res = self
            .send(|hub| {
                self.http
                    .post(format!("{hub}{path}"))
                    .timeout(limit)
                    .json(body)
            })
            .await?;
        if !res.status().is_success() {
            let status = res.status();
            let body: Value = res.json().await.unwrap_or_default();
            return Err(Refused {
                status,
                message: body["error"].as_str().unwrap_or("").to_string(),
            }
            .into());
        }
        Ok(res.json().await?)
    }

    /// The schema of the hub's events and state: what that hub knows.
    pub async fn schema(&self) -> Result<Value> {
        Ok(self.get("/schema").await?.json().await?)
    }

    pub async fn events_after(&self, after: Option<&str>) -> Result<Vec<Event>> {
        let path = match after {
            Some(id) => format!("/events?after={id}"),
            None => "/events".into(),
        };
        Ok(self.get(&path).await?.json().await?)
    }

    /// The whole log, oldest first: `GET /events` pages (1000 at a time), so keep asking after the
    /// last id until a page comes back empty.
    pub async fn all_events(&self) -> Result<Vec<Event>> {
        self.events_from(None).await
    }

    /// The log after the event `after`, oldest first; the whole log with `None`.
    pub async fn events_from(&self, after: Option<&str>) -> Result<Vec<Event>> {
        let mut all: Vec<Event> = Vec::new();
        loop {
            let page = self
                .events_after(all.last().map_or(after, |e| Some(e.id.as_str())))
                .await?;
            if page.is_empty() {
                return Ok(all);
            }
            all.extend(page);
        }
    }

    /// The events of `types` after the event `after`, oldest first; a hub that does not filter
    /// sends every type, and they are dropped here.
    pub async fn events_of(&self, types: &[&str], after: Option<&str>) -> Result<Vec<Event>> {
        let query = format!("/events?types={}", types.join(","));
        let mut all: Vec<Event> = Vec::new();
        let mut cursor = after.map(str::to_string);
        loop {
            let path = match &cursor {
                Some(id) => format!("{query}&after={id}"),
                None => query.clone(),
            };
            let page: Vec<Event> = self.get(&path).await?.json().await?;
            let Some(last) = page.last() else {
                return Ok(all);
            };
            cursor = Some(last.id.clone());
            all.extend(page.into_iter().filter(|e| {
                matches!(&e.body, crate::event::Body::Known(k) if types.contains(&k.type_name()))
            }));
        }
    }

    /// Looks for the event `id` of type `ty` after the event `after`, in at most `pages` pages.
    /// A hub that does not know `after` does not have it either; one that gives no answer is an
    /// error.
    pub async fn find_event(&self, id: &str, ty: &str, after: &str, pages: usize) -> Result<Found> {
        let mut cursor = after.to_string();
        for _ in 0..pages {
            let path = format!("/events?types={ty}&after={cursor}");
            let page: Vec<Event> = match self.get(&path).await {
                Ok(res) => res.json().await?,
                Err(err)
                    if err
                        .downcast_ref::<Refused>()
                        .is_some_and(|r| r.status == StatusCode::GONE) =>
                {
                    return Ok(Found::Not);
                }
                Err(err) => return Err(err),
            };
            let Some(last) = page.last() else {
                return Ok(Found::Not);
            };
            cursor = last.id.clone();
            if let Some(e) = page.into_iter().find(|e| e.id == id) {
                return Ok(Found::Event(Box::new(e)));
            }
        }
        Ok(Found::Not)
    }

    /// Follows `GET /events/stream` from `after`, calling `f` for each event until the stream ends.
    pub async fn follow(
        &self,
        after: Option<&str>,
        mut f: impl FnMut(Event) -> Result<()>,
    ) -> Result<()> {
        let res = self
            .send(|hub| {
                let req = self.http.get(format!("{hub}/events/stream"));
                match after {
                    Some(id) => req.query(&[("after", id)]),
                    None => req,
                }
            })
            .await?
            .error_for_status()?;
        let mut bytes = res.bytes_stream();
        let mut buf = Vec::new();
        while let Some(chunk) = bytes.next().await {
            buf.extend_from_slice(&chunk?);
            for data in take_frames(&mut buf)? {
                f(serde_json::from_str(&data)?)?;
            }
        }
        Ok(())
    }
}

/// The hub's `401`, `r`, saying that no URL of the list took the token.
fn every_refused(r: &reqwest::Response) -> reqwest::Response {
    use reqwest::ResponseBuilderExt;
    axum::http::Response::builder()
        .status(r.status())
        .url(r.url().clone())
        .body(serde_json::json!({ "error": "every hub refused our token" }).to_string())
        .expect("a status and a body")
        .into()
}

/// Removes every complete SSE frame from `buf` and returns its `data`. Works on bytes, so a
/// UTF-8 character split across network chunks is decoded whole.
fn take_frames(buf: &mut Vec<u8>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    while let Some(end) = buf.windows(2).position(|w| w == b"\n\n") {
        let frame: Vec<u8> = buf.drain(..end + 2).collect();
        let data: Vec<&str> = std::str::from_utf8(&frame)?
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(str::trim_start)
            .collect();
        if !data.is_empty() {
            out.push(data.join("\n"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    /// #2923: the `/state` of a hub without the mend holds `since` twice for an agent past a
    /// prompt. It is read, and any other fault is still the error.
    #[test]
    fn a_state_with_two_since_keys_is_read() {
        use crate::state::{PromptPhase, State, prompts_tests};
        let (mut s, _) = prompts_tests::case();
        let working = prompts_tests::state(70, crate::event::AgentState::Working);
        s.apply(&working);
        let id = prompts_tests::A;
        let phase = s.prompts[id].phase;
        assert!(matches!(phase, PromptPhase::Working { .. }), "{phase:?}");
        let old = serde_json::to_string(&s)
            .unwrap()
            .replace("\"working_since\":", "\"since\":");
        assert!(serde_json::from_str::<State>(&old).is_err());
        let back = super::read_state(old.as_bytes()).unwrap();
        assert!(matches!(
            back.prompts[id].phase,
            PromptPhase::Working { prompted: true, .. }
        ));
        assert_eq!(back.agents, s.agents);
        let bad = super::read_state(b"{\"hosts\":3}").unwrap_err();
        assert!(bad.to_string().contains("integer `3`"), "{bad}");
    }

    use super::*;
    use crate::event::*;
    use crate::hub::{Hub, router};
    use axum::response::IntoResponse;

    /// #1899: `setup` calls only a refused token or a page that is no hub's "something else";
    /// this instance's own hub in trouble is never one to stop.
    #[tokio::test]
    async fn a_hub_in_trouble_is_told_apart_from_something_else() {
        async fn says(status: u16, kind: &'static str, body: &'static str) -> HubSays {
            let answer = move || async move {
                (
                    StatusCode::from_u16(status).unwrap(),
                    [(reqwest::header::CONTENT_TYPE.as_str(), kind)],
                    body,
                )
            };
            let app = axum::Router::new().fallback(answer);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let dir = tempfile::tempdir().unwrap();
            let client = Client::new(&url, "t".into(), dir.path().join("spool"));
            let said = client.hub_says(Duration::from_secs(5)).await;
            server.abort();
            said
        }
        let json = "application/json";
        let failed = says(500, json, r#"{"error":"disk full"}"#).await;
        assert!(matches!(failed, HubSays::Error(w) if w.contains("disk full")));
        // A state of another build.
        let other = says(200, json, r#"{"hosts":7}"#).await;
        assert!(matches!(other, HubSays::Error(_)));
        let refused = says(401, json, r#"{"error":"no"}"#).await;
        assert!(matches!(refused, HubSays::Foreign));
        let page = says(200, "text/html", "<html>").await;
        assert!(matches!(page, HubSays::Foreign));
        let lost = says(404, "text/plain", "not found").await;
        assert!(matches!(lost, HubSays::Foreign));
        let gone = Client::new("http://127.0.0.1:1", "t".into(), "spool".into());
        let down = gone.hub_says(Duration::from_secs(5)).await;
        assert!(matches!(down, HubSays::Down));
    }

    /// One wait for every command that follows a request: found, refused, and out of time with
    /// and without a hub that answers.
    #[tokio::test(start_paused = true)]
    async fn a_followed_answer_is_taken_refused_or_out_of_time() {
        let asked = std::cell::Cell::new(0);
        let sec = Duration::from_secs(1);
        let run = |answers: fn(u32) -> Result<State>, found: u32| {
            asked.set(0);
            let asked = &asked;
            let fetch = move || {
                asked.set(asked.get() + 1);
                std::future::ready(answers(asked.get()))
            };
            async move {
                let pick = |_: State| (asked.get() == found).then_some(found);
                follow(fetch, "test result", sec, 5 * sec, pick).await
            }
        };
        let up = |_| Ok(State::default());
        // A hub that restarts is asked again.
        let back = |n| {
            if n < 3 {
                Err(anyhow!("down"))
            } else {
                Ok(State::default())
            }
        };
        assert_eq!(run(back, 4).await.unwrap(), Ok(4));
        assert_eq!(run(up, 99).await.unwrap(), Err(String::new()));
        assert_eq!(
            asked.get(),
            6,
            "asked once more at the limit, then no longer"
        );
        let down = |_| Err(anyhow!("down"));
        let silent = run(down, 99).await.unwrap().unwrap_err();
        assert_eq!(silent, "; the hub's last error: down");
        // An error the hub got over is not why the answer is missing.
        assert_eq!(run(back, 99).await.unwrap(), Err(String::new()));
        let refused = |_| {
            Err(anyhow!(Refused {
                status: StatusCode::UNAUTHORIZED,
                message: "no token".into(),
            }))
        };
        let why = run(refused, 1).await.unwrap_err().to_string();
        assert!(
            why.starts_with("waiting for the test result: hub refused"),
            "{why}"
        );
        assert_eq!(asked.get(), 1, "a refusal is not asked again");
    }

    #[test]
    fn named_instances_live_under_instances() {
        let base = Path::new("/base");
        assert_eq!(instance_dir(base, DEFAULT_INSTANCE), base);
        assert_eq!(instance_dir(base, "web"), base.join("instances/web"));
    }

    /// #840: an `instances/` dir that cannot be listed whole proves no registry — a
    /// truncated list must not let a real daemon read as a test one.
    #[test]
    #[cfg(unix)]
    fn an_unreadable_instances_dir_proves_no_registry() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("agent-fleet");
        let named = base.join("instances");
        std::fs::create_dir_all(named.join("web")).unwrap();
        let dirs = Paths::instance_dirs_in(&base).unwrap();
        assert_eq!(
            dirs.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["default", "web"]
        );
        std::fs::set_permissions(&named, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(Paths::instance_dirs_in(&base), None);
        std::fs::set_permissions(&named, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn a_session_picks_the_instance_named_after_it_where_that_fleet_is_known() {
        let dir = tempfile::tempdir().unwrap();
        let (base, config) = (&dir.path().join("data"), &dir.path().join("config"));
        let of = |session: &str| session_instance(base, Some(config), session, || None);
        assert_eq!(of("web"), None, "no instance dir");
        // As a command with a mistyped name leaves it.
        std::fs::create_dir_all(base.join("instances/web")).unwrap();
        assert_eq!(of("web"), None, "an instance dir alone");
        std::fs::write(base.join("instances/web/hub"), "http://127.0.0.1:7711\n").unwrap();
        assert_eq!(of("web").as_deref(), Some("web"));
        // #3016: known by its fleet.toml, with no hub yet and no data folder either.
        std::fs::create_dir_all(config.join("instances/new")).unwrap();
        assert_eq!(of("new"), None, "a config dir alone");
        std::fs::write(config.join("instances/new/fleet.toml"), "").unwrap();
        assert_eq!(of("new").as_deref(), Some("new"));
        assert_eq!(session_instance(base, None, "new", || None), None);
        assert_eq!(of("other"), None);
        std::fs::create_dir_all(base.join("instances/default")).unwrap();
        std::fs::write(base.join("instances/default/hub"), "x").unwrap();
        assert_eq!(of(DEFAULT_INSTANCE), None);
        assert_eq!(of("../instances/web"), None);
        assert_eq!(of(""), None);

        // The default fleet's own session: another fleet takes it only with a hub file.
        let ours = |session: &str| {
            session_instance(base, Some(config), session, || Some(session.to_string()))
        };
        assert_eq!(ours("new"), None);
        assert_eq!(ours("web").as_deref(), Some("web"));

        assert_eq!(known_instances(base, Some(config)), ["new", "web"]);
        std::fs::write(config.join("fleet.toml"), "").unwrap();
        assert_eq!(
            known_instances(base, Some(config)),
            ["default", "new", "web"]
        );
    }

    /// #3016: the default address is the default fleet's alone.
    #[test]
    fn a_named_fleet_with_no_hub_file_has_no_address() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let web = base.join("instances/web");
        std::fs::create_dir_all(&web).unwrap();
        let of = |dir: &Path, name: &str| Paths { dir: dir.into() }.hub_url(name);
        assert_eq!(of(base, DEFAULT_INSTANCE).as_deref(), Some(DEFAULT_HUB));
        // `AGENT_FLEET_HOME` can name any folder: the name decides, not the folder.
        assert_eq!(of(base, "web"), None);
        assert_eq!(of(&web, "web"), None);
        assert_eq!(
            Paths::instances_in(base),
            [("default".into(), DEFAULT_HUB.into())]
        );
        std::fs::write(web.join("hub"), "\n").unwrap();
        assert_eq!(of(&web, "web"), None, "an empty file");
        std::fs::write(web.join("hub"), "http://h:1\n").unwrap();
        assert_eq!(of(&web, "web").as_deref(), Some("http://h:1"));
        assert_eq!(
            Paths::instances_in(base)[1],
            ("web".into(), "http://h:1".into())
        );
    }

    /// #1664: the state comes gzipped from a hub reached over a network or a tunnel, plain from one
    /// on this machine and from a hub that does not know gzip.
    #[tokio::test]
    async fn the_state_is_asked_for_gzipped_only_from_another_machine() {
        type Seen = std::sync::Arc<std::sync::Mutex<Vec<(bool, bool)>>>;
        // `written`: how many minutes ago the hub's log in this data dir was written, if there is one.
        for (name, old, written, want) in [
            ("hub.example", false, None, (true, true)),
            ("hub.example", false, Some(0), (true, true)),
            ("hub.example", true, None, (true, false)),
            ("127.0.0.1", false, Some(0), (false, false)),
            ("localhost", false, Some(5), (false, false)),
            // A tunnel; the last one on a machine the hub has moved away from.
            ("127.0.0.1", false, None, (true, true)),
            ("localhost", false, Some(60), (true, true)),
        ] {
            let data = tempfile::tempdir().unwrap();
            if let Some(min) = written {
                let f = std::fs::File::create(data.path().join("hub.db")).unwrap();
                let at = std::time::SystemTime::now() - Duration::from_secs(min * 60);
                f.set_modified(at).unwrap();
            }
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let seen = Seen::default();
            let log = seen.clone();
            let db = data.path().join("other.db");
            let hub = Hub::new(Store::open(&db).unwrap()).unwrap();
            let app = router(hub, "tok".into()).layer(axum::middleware::from_fn(
                move |mut req: axum::extract::Request, next: axum::middleware::Next| {
                    let log = log.clone();
                    async move {
                        let asked = req.headers().contains_key(ACCEPT_ENCODING);
                        if old {
                            req.headers_mut().remove(ACCEPT_ENCODING);
                        }
                        let res = next.run(req).await;
                        let zipped = res.headers().contains_key(CONTENT_ENCODING);
                        log.lock().unwrap().push((asked, zipped));
                        res
                    }
                },
            ));
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let url = format!("http://{name}:{}", addr.port());
            let mut c = Client::new(&url, "tok".into(), data.path().join("spool.jsonl"));
            c.http = reqwest::Client::builder()
                .resolve(name, addr)
                .build()
                .unwrap();
            let got = c.state().await.unwrap();
            assert!(got.agents.is_empty());
            assert_eq!(
                *seen.lock().unwrap(),
                [want],
                "{name}, old {old}, {written:?}"
            );
            server.abort();
        }
    }

    /// A running hub writes to the write-ahead log first; the file itself can be hours old.
    #[test]
    fn a_fresh_write_ahead_log_is_a_running_hub() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        let write = |f: &str, min: u64| {
            let at = std::time::SystemTime::now() - Duration::from_secs(min * 60);
            let f = std::fs::File::create(dir.path().join(f)).unwrap();
            f.set_modified(at).unwrap();
        };
        assert!(!hub_runs_on(&db), "no log");
        write("hub.db", 180);
        assert!(!hub_runs_on(&db), "left behind");
        write("hub.db-wal", 1);
        assert!(hub_runs_on(&db));
        write("hub.db-wal", 180);
        assert!(!hub_runs_on(&db), "a hub that was killed leaves both");
    }

    #[test]
    fn only_an_address_written_as_loopback_is_this_machine() {
        for url in [
            "http://127.0.0.1:7710",
            "http://127.0.1.1",
            "http://localhost:1",
            "http://[::1]:7710",
        ] {
            assert!(on_this_machine(url), "{url}");
        }
        for url in [
            "http://192.0.2.7:7710",
            "http://hub.example",
            "http://127.example",
            "http://[2001:db8::1]:1",
            "nonsense",
            "",
        ] {
            assert!(!on_this_machine(url), "{url}");
        }
    }

    async fn start_hub(
        listener: tokio::net::TcpListener,
        db: &Path,
    ) -> tokio::task::JoinHandle<()> {
        let app = router(Hub::new(Store::open(db).unwrap()).unwrap(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() })
    }

    fn block(n: u32) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::BlockerRaised(BlockerRaised {
                agent: None,
                what: format!("b{n}"),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }),
        )
        .task("task:p/1")
    }

    async fn paused_post(
        first_id: String,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
        tokio::task::JoinHandle<()>,
    ) {
        use std::sync::{Arc, Mutex};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let received = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post({
                let received = received.clone();
                let started = started.clone();
                let release = release.clone();
                let paused = paused.clone();
                move |axum::Json(raw): axum::Json<Value>| {
                    let received = received.clone();
                    let started = started.clone();
                    let release = release.clone();
                    let first_id = first_id.clone();
                    let paused = paused.clone();
                    async move {
                        let id = raw["id"].as_str().unwrap().to_string();
                        received.lock().unwrap().push(id.clone());
                        if id == first_id && !paused.swap(true, std::sync::atomic::Ordering::SeqCst)
                        {
                            started.notify_one();
                            release.notified().await;
                        }
                        axum::Json(serde_json::json!({ "duplicate": false }))
                    }
                }
            }),
        );
        let hub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, received, started, release, hub)
    }

    /// Accepts the first event, then answers every later post with `status`.
    async fn first_ok_then(status: StatusCode) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let posts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post({
                let posts = posts.clone();
                move |axum::Json(_raw): axum::Json<Value>| {
                    let posts = posts.clone();
                    async move {
                        let n = posts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if n == 0 {
                            (
                                StatusCode::OK,
                                axum::Json(serde_json::json!({ "duplicate": false })),
                            )
                        } else {
                            (
                                status,
                                axum::Json(serde_json::json!({ "error": "not now" })),
                            )
                        }
                    }
                }
            }),
        );
        let hub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, hub)
    }

    #[test]
    fn a_hub_list_is_split_and_a_change_is_said_once() {
        let one = Hubs::parse("http://a:1/");
        assert_eq!(one.urls, ["http://a:1"]);
        let two = Hubs::parse(" http://a:1/, http://b:2 ,");
        assert_eq!(two.urls, ["http://a:1", "http://b:2"]);
        assert_eq!(Hubs::parse(",").urls, [""], "always one to name");

        assert_eq!(two.picked(0), None, "the first is what a reader expects");
        two.failed(0);
        let line = two.picked(1).unwrap();
        assert_eq!(line, "now using hub http://b:2 (was http://a:1)");
        two.failed(1);
        assert_eq!(two.picked(1), None, "the same one again is no change");
        two.failed(0);
        assert_eq!(
            two.pick.lock().unwrap().now,
            Some(1),
            "a late failure of a URL already left"
        );
        assert!(two.picked(0).is_some(), "back to the first is a change");
    }

    /// #1427: the first URL refuses the connection and the second is another instance's hub,
    /// which refuses the token: the third is used, and kept.
    #[tokio::test]
    async fn a_hub_list_uses_the_first_that_answers_with_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let foreign = format!("http://{}", other.local_addr().unwrap());
        let app = router(
            Hub::new(Store::open(&dir.path().join("other.db")).unwrap()).unwrap(),
            "another".into(),
        );
        let other = tokio::spawn(async move { axum::serve(other, app).await.unwrap() });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;

        let down = "http://127.0.0.1:1";
        let list = format!("{down},{foreign},{base}");
        let c = Client::new(&list, "tok".into(), dir.path().join("spool.jsonl"));
        assert_eq!(
            c.write(&block(1)).await.unwrap(),
            Sent::Accepted { duplicate: false }
        );
        assert_eq!(c.events_after(None).await.unwrap().len(), 1);
        assert_eq!(c.hub_url().await, base);
        assert_eq!(c.hubs.pick.lock().unwrap().said, 2, "the change was said");

        // The one in use goes away: the write that finds out is sent, not spooled.
        let c = Client::new(
            &format!("{down},{base}"),
            "tok".into(),
            dir.path().join("spool.jsonl"),
        );
        c.hubs.picked(0);
        assert_eq!(
            c.write(&block(2)).await.unwrap(),
            Sent::Accepted { duplicate: false }
        );
        assert_eq!(c.hub_url().await, base);

        // The address in use is another hub's by now: the request that finds out moves on.
        let c = Client::new(
            &format!("{foreign},{base}"),
            "tok".into(),
            dir.path().join("spool.jsonl"),
        );
        c.hubs.picked(0);
        assert_eq!(c.events_after(None).await.unwrap().len(), 2);
        assert_eq!(c.hub_url().await, base);
        c.hubs.picked(0);
        assert_eq!(
            c.write(&block(3)).await.unwrap(),
            Sent::Accepted { duplicate: false },
            "a write moves on too"
        );

        // Only a hub that refuses the token answers: its 401 is the error, not the dead URL's.
        let c = Client::new(
            &format!("{down},{foreign}"),
            "tok".into(),
            dir.path().join("spool.jsonl"),
        );
        let err = c.events_after(None).await.unwrap_err();
        let refused = err.downcast_ref::<Refused>().unwrap();
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        assert_eq!(refused.message, "missing or wrong bearer token");

        // Every one refuses it: the first is kept, and the error says so. A write is not lost.
        let spool = dir.path().join("refused.jsonl");
        let c = Client::new(&format!("{base},{foreign}"), "wrong".into(), spool.clone());
        let err = c.events_after(None).await.unwrap_err();
        let refused = err.downcast_ref::<Refused>().unwrap();
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        assert_eq!(refused.message, "every hub refused our token");
        assert_eq!(c.hub_url().await, base);
        match c.write(&block(4)).await.unwrap() {
            Sent::Spooled(why) => assert!(why.contains("every hub refused our token"), "{why}"),
            sent => panic!("{sent:?}"),
        }
        assert!(spool.exists());
        hub.abort();
        other.abort();
    }

    /// #2494: a second root said while the hub was away arrives late and is refused. It is
    /// dropped with the reason, and what was kept behind it goes on.
    #[tokio::test]
    async fn a_refused_late_root_does_not_block_the_writes_kept_behind_it() {
        use crate::event::{AgentRole, AgentUp, Level};
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let spool = dir.path().join("spool.jsonl");
        let c = Client::new(&base, "tok".into(), spool.clone());
        let as_agent = |id: &str, body: Known| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: id.into(),
            };
            Envelope::new(actor, "p", body)
        };
        let root = |id: &str| {
            let role = AgentRole {
                agent: id.into(),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            };
            as_agent(id, Known::AgentRole(role))
        };
        let first = "agent:a/s/coordinator";
        let up = AgentUp {
            agent: first.into(),
            host: "a".into(),
            kind: None,
            state: crate::event::AgentState::Idle,
            pane: None,
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:a".into(),
        };
        c.write(&Envelope::new(host, "p", Known::AgentUp(up)))
            .await
            .unwrap();
        c.write(&root(first)).await.unwrap();
        for kept in [root("agent:b/s/coordinator"), block(1)] {
            c.spool_append(&serde_json::to_value(&kept).unwrap())
                .unwrap();
        }
        let f = c.flush_spool().await.unwrap();
        assert_eq!((f.sent, f.rejected, f.left), (1, 1, 0), "{f:?}");
        let why = std::fs::read_to_string(spool.with_extension("verdicts.jsonl")).unwrap();
        assert!(why.contains("another coordinator is up"), "{why}");
        hub.abort();
    }

    /// A stand-in hub that answers while `up`, and otherwise drops the connection. Counts what
    /// it was asked.
    async fn switched_hub(
        up: bool,
    ) -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::Ordering::SeqCst;
        let up = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(up));
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (is_up, count) = (up.clone(), asked.clone());
        let app = axum::Router::new().fallback(move || {
            let (is_up, count) = (is_up.clone(), count.clone());
            async move {
                count.fetch_add(1, SeqCst);
                assert!(is_up.load(SeqCst), "down: drops the connection");
                axum::Json(serde_json::json!([]))
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, up, asked)
    }

    /// #1480: the hub's old address is a web server's now, which answers everything, or nothing it
    /// knows. Neither is taken for the hub, and a client that was using it leaves it.
    #[tokio::test]
    async fn a_hub_list_leaves_an_address_that_is_no_hub() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let page = axum::Router::new().fallback(|| async { "welcome" });
        for (n, app) in [page, axum::Router::new()].into_iter().enumerate() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let web = format!("http://{}", listener.local_addr().unwrap());
            let web_server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let spool = dir.path().join(format!("spool{n}.jsonl"));
            let c = Client::new(&format!("{web},{base}"), "tok".into(), spool);
            assert_eq!(c.hub_url().await, base);
            c.hubs.picked(0);
            assert!(c.events_after(None).await.is_err(), "not sent twice");
            c.events_after(None).await.unwrap();
            assert_eq!(c.hub_url().await, base);
            // Its 200 to a write is no hub's yes: the event is kept, and the hub gets it.
            c.hubs.picked(0);
            let sent = c.write(&block(n as u32)).await.unwrap();
            assert!(matches!(sent, Sent::Spooled(_)), "{sent:?}");
            assert_eq!(c.flush_spool().await.unwrap().sent, 1);
            web_server.abort();
        }
        hub.abort();
    }

    /// #1480: with no hub to find, a call looks once, and asks only a URL that took a connection.
    #[tokio::test]
    async fn a_hub_list_with_no_hub_up_is_looked_through_once() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = tempfile::tempdir().unwrap();
        let (down, down2) = ("http://127.0.0.1:1", "http://127.0.0.1:2");
        let (flaky, _, asked) = switched_hub(false).await;
        let list = format!("{down},{flaky}");
        let c = Client::new(&list, "tok".into(), dir.path().join("spool.jsonl"));
        assert!(c.events_after(None).await.is_err());
        assert_eq!(asked.load(SeqCst), 2, "one probe and the request itself");

        // Callers tell an unreachable hub by its error's kind.
        let list = format!("{down},{down2}");
        let c = Client::new(&list, "tok".into(), dir.path().join("spool.jsonl"));
        let err = c.events_after(None).await.unwrap_err();
        let err = err.downcast_ref::<reqwest::Error>().unwrap();
        assert!(err.is_connect(), "{err:?}");
        assert!(err.url().unwrap().as_str().starts_with(down), "{err}");
        assert_eq!(c.hub_url().await, down);
    }

    /// An address that drops packets: a listener whose queue is full, so it takes no connection
    /// while what is returned with its URL is held.
    async fn dropping_address() -> (
        String,
        (tokio::net::TcpListener, Vec<tokio::net::TcpStream>),
    ) {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(1).unwrap();
        let at = listener.local_addr().unwrap();
        let mut held = Vec::new();
        for _ in 0..64 {
            let connect = tokio::net::TcpStream::connect(at);
            match tokio::time::timeout(Duration::from_secs(1), connect).await {
                Ok(stream) => held.push(stream.unwrap()),
                Err(_) => return (format!("http://{at}"), (listener, held)),
            }
        }
        panic!("the queue of {at} never filled");
    }

    /// #1563: the shipped wait for a post.
    #[test]
    fn a_post_waits_ten_seconds_for_the_hubs_answer() {
        assert_eq!(POST_TIMEOUT, Duration::from_secs(10));
    }

    /// #1480: an address that drops packets is a dead one, not a hub that hangs: with nothing
    /// else no request follows the probes, and it does not hide what another URL answered.
    #[tokio::test]
    async fn an_address_that_drops_packets_is_dead_not_silent() {
        assert!(
            PROBE_LIMIT >= CONNECT_LIMIT + Duration::from_secs(1),
            "connecting must end first"
        );
        let dir = tempfile::tempdir().unwrap();
        let ((one, _held1), (two, _held2)) = tokio::join!(dropping_address(), dropping_address());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let foreign = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let client = |list: String, token: &str, spool: &str| {
            Client::new(&list, token.into(), dir.path().join(spool))
        };
        let dead = client(format!("{one},{two}"), "tok", "dead.jsonl");
        let refused = client(format!("{one},{foreign}"), "wrong", "refused.jsonl");
        let (dead, refused) = tokio::join!(dead.events_after(None), refused.events_after(None));

        let err = dead.unwrap_err();
        let err = err.downcast_ref::<reqwest::Error>().unwrap();
        assert!(err.is_connect(), "{err:?}");
        let asked = err.url().unwrap().path();
        assert_eq!(asked, "/schema", "the probe's error, no request after it");
        let err = refused.unwrap_err();
        let err = err.downcast_ref::<Refused>().expect("the hub's own 401");
        assert_eq!(err.status, StatusCode::UNAUTHORIZED);
        hub.abort();
    }

    /// #2144: a machine that stands still while the probes are out, past both their limits, as a
    /// loaded runner does: what could not be connected to is still dead, and nothing asks it again.
    #[tokio::test]
    async fn a_machine_that_stood_still_still_finds_a_dead_address_dead() {
        let dir = tempfile::tempdir().unwrap();
        let ((one, _held1), (two, _held2)) = tokio::join!(dropping_address(), dropping_address());
        let c = Client::new(
            &format!("{one},{two}"),
            "tok".into(),
            dir.path().join("spool.jsonl"),
        );
        // The test's one thread sleeps through both limits.
        tokio::spawn(async {
            tokio::time::sleep(CONNECT_LIMIT - Duration::from_millis(500)).await;
            std::thread::sleep(PROBE_LIMIT - CONNECT_LIMIT + Duration::from_secs(1));
        });
        let err = c.events_after(None).await.unwrap_err();
        let err = err.downcast_ref::<reqwest::Error>().unwrap();
        assert!(err.is_connect(), "{err:?}");
        assert_eq!(err.url().unwrap().path(), "/schema");
    }

    /// #1427: the first URL coming back does not take a client off the one that works.
    #[tokio::test]
    async fn a_hub_list_keeps_the_working_url_until_it_fails() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = tempfile::tempdir().unwrap();
        let (first, first_up, first_asked) = switched_hub(false).await;
        let (second, second_up, _) = switched_hub(true).await;
        let list = format!("{first},{second}");
        let c = Client::new(&list, "tok".into(), dir.path().join("spool.jsonl"));
        c.events_after(None).await.unwrap();
        assert_eq!(c.hub_url().await, second);

        first_up.store(true, SeqCst);
        let before = first_asked.load(SeqCst);
        for _ in 0..3 {
            c.events_after(None).await.unwrap();
        }
        assert_eq!(c.hub_url().await, second);
        assert_eq!(first_asked.load(SeqCst), before, "the first is not asked");

        second_up.store(false, SeqCst);
        assert!(
            c.events_after(None).await.is_err(),
            "it had the request: not sent twice"
        );
        c.events_after(None).await.unwrap();
        assert_eq!(c.hub_url().await, first);
    }

    /// One URL is asked for what the caller wants and nothing else.
    #[tokio::test]
    async fn a_single_hub_url_is_never_probed() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = tempfile::tempdir().unwrap();
        let (base, up, asked) = switched_hub(true).await;
        let c = Client::new(&base, "tok".into(), dir.path().join("spool.jsonl"));
        c.events_after(None).await.unwrap();
        assert_eq!(asked.load(SeqCst), 1);
        up.store(false, SeqCst);
        assert!(c.events_after(None).await.is_err());
        up.store(true, SeqCst);
        c.events_after(None).await.unwrap();
        assert_eq!(c.hub_url().await, base);
    }

    #[tokio::test]
    async fn stats_count_outcomes_and_render() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        start_hub(listener, &dir.path().join("hub.db")).await;
        let c = Client::new(&base, "tok".into(), dir.path().join("spool.jsonl"));
        let e = block(1);
        c.write(&e).await.unwrap();
        c.write(&e).await.unwrap();
        let v = c.stats(3600).await.unwrap();
        assert_eq!(
            v["hub"]["outcomes"],
            serde_json::json!({ "accepted": 1, "duplicate": 1 })
        );
        assert_eq!(v["hub"]["post_us"]["n"], 2);
        assert_eq!(v["log"]["by_type"]["blocker.raised"], 1);
        let lag = &v["log"]["ingest_lag_ms"];
        assert_eq!(lag["n"], 1, "the hub stamps arrival: {lag}");
        let text = crate::ui::stats(&v).unwrap();
        assert!(text.contains("blocker.raised 1"), "{text}");
        assert!(text.contains("accepted 1, duplicate 1"), "{text}");
    }

    #[test]
    fn sse_frames_survive_a_utf8_split_across_chunks() {
        let frame = "id: 1\ndata: {\"text\":\"a→б\"}\n\n".as_bytes();
        let cut = frame.iter().position(|&b| b == 0xE2).unwrap() + 1; // inside '→'
        let mut buf = frame[..cut].to_vec();
        assert!(take_frames(&mut buf).unwrap().is_empty());
        buf.extend_from_slice(&frame[cut..]);
        assert_eq!(take_frames(&mut buf).unwrap(), vec!["{\"text\":\"a→б\"}"]);
        assert!(buf.is_empty());
    }

    #[tokio::test]
    async fn spool_keeps_events_the_hub_did_not_judge_and_skips_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let spool = dir.path().join("spool.jsonl");

        // A wrong token is a 401: not a verdict on the event, so it is spooled, not dropped.
        let wrong = Client::new(&base, "wrong".into(), spool.clone());
        let b1 = block(1);
        assert!(
            matches!(wrong.write(&b1).await.unwrap(), Sent::Spooled(why) if why.contains("401"))
        );
        let f = wrong.flush_spool().await.unwrap();
        assert_eq!((f.sent, f.rejected, f.left), (0, 0, 1));
        assert!(f.stuck.unwrap().contains("401"), "the reason is kept");

        // A torn tail (a writer killed mid-line, no newline) goes to the rejected file on its
        // own; the next append starts a fresh line instead of being glued onto it.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&spool)
            .unwrap()
            .write_all(b"{\"id\":")
            .unwrap();
        let mut human = block(2);
        human.actor.kind = ActorKind::Human;
        wrong
            .spool_append(&serde_json::to_value(&human).unwrap())
            .unwrap();
        let c = Client::new(&base, "tok".into(), spool.clone());
        let f = c.flush_spool().await.unwrap();
        assert_eq!((f.sent, f.rejected, f.left), (1, 2, 0));
        let rejected = std::fs::read_to_string(spool.with_extension("rejected.jsonl")).unwrap();
        assert_eq!(
            rejected.lines().count(),
            2,
            "the torn line and the 403 are kept for a human"
        );
        let ids: Vec<_> = c
            .events_after(None)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(ids, vec![b1.id]);
        hub.abort();
    }

    #[tokio::test]
    async fn a_spooled_tell_drained_by_anyone_keeps_its_sender_and_time_and_expires() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let mut tell = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/batch".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "coordinator".into(),
                kind: "REPORT".into(),
                reference: "x".into(),
                text: "old news".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        tell.ts -= chrono::Duration::days(6);
        let down = Client::new("http://127.0.0.1:1", "tok".into(), spool.clone());
        assert!(matches!(down.write(&tell).await.unwrap(), Sent::Spooled(_)));

        // Days later another agent's call on the same machine drains the shared spool.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let c = Client::new(&base, "tok".into(), spool);
        let mut other = block(1);
        other.actor.id = "agent:h/s/o-3196".into();
        c.write(&other).await.unwrap();
        let events = c.events_after(None).await.unwrap();
        let got = events.iter().find(|e| e.id == tell.id).expect("replayed");
        assert_eq!(
            got.actor.id, "agent:h/s/batch",
            "never relabelled as the drainer"
        );
        assert_eq!(got.ts, tell.ts, "the original time");
        let s = crate::state::State::fold(&events);
        assert!(
            s.msgs()[&tell.id].expired(chrono::Utc::now()),
            "never rung: a dead letter"
        );
        hub.abort();
    }

    /// By hand, for the numbers of #2611: `cargo test spool_bench -- --ignored --nocapture`,
    /// with `TMPDIR` on the disk of the real spool, while a build runs. 20 writers, each on a
    /// client of its own as separate programs are, queue and replay as a hook does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 24)]
    #[ignore = "measures the disk"]
    async fn spool_bench() {
        let dir = tempfile::tempdir_in(std::env::var_os("TMPDIR").unwrap()).unwrap();
        let spool = dir.path().join("spool.jsonl");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Asks for the spool lock now and then: how long anyone waits for it.
        let probe = std::thread::spawn({
            let (lock, done) = (spool.with_extension("lock"), done.clone());
            move || {
                let mut waits = Vec::new();
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let t = std::time::Instant::now();
                    drop(crate::lock::lock_blocking(&lock).unwrap());
                    waits.push(t.elapsed());
                    std::thread::sleep(Duration::from_millis(20));
                }
                waits
            }
        });
        let writers: Vec<_> = (0..20)
            .map(|_| {
                let c = Client::new(&base, "tok".into(), spool.clone());
                tokio::spawn(async move {
                    let mut waits = Vec::new();
                    for n in 0..25 {
                        let t = std::time::Instant::now();
                        c.queue(&block(n)).unwrap();
                        waits.push(t.elapsed());
                        c.flush_spool().await.unwrap();
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    waits
                })
            })
            .collect();
        let mut queued = Vec::new();
        for w in writers {
            queued.extend(w.await.unwrap());
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        let c = Client::new(&base, "tok".into(), spool);
        c.flush_spool().await.unwrap();
        assert!(c.spool_lines().unwrap().is_empty());
        let said = |name: &str, mut v: Vec<Duration>| {
            v.sort();
            let at = |q: usize| v[(v.len() - 1) * q / 100];
            eprintln!(
                "{name}: n={} median={:?} p95={:?} longest={:?}",
                v.len(),
                at(50),
                at(95),
                at(100)
            );
        };
        said("a writer keeps its line", queued);
        said("a wait for spool.lock", probe.join().unwrap());
        hub.abort();
    }

    #[tokio::test]
    async fn spool_replays_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        // Hub down: a port nothing listens on (binding it needs root), not a freed ephemeral
        // port that another test could take before the hub binds it again.
        let c = Client::new("http://127.0.0.1:1", "tok".into(), spool.clone());

        let err = c.write_unspooled(&block(0)).await.unwrap_err();
        assert!(err.to_string().contains("refused, not spooled"), "{err}");
        assert!(!spool.exists(), "nothing goes into the spool");

        let (b1, b2) = (block(1), block(2));
        assert!(matches!(c.write(&b1).await.unwrap(), Sent::Spooled(_)));
        assert!(matches!(c.write(&b2).await.unwrap(), Sent::Spooled(_)));
        let assign = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/a".into(),
                lead: None,
            }),
        )
        .task("task:p/1");
        let err = c.write_exclusive(&assign).await.unwrap_err();
        assert!(err.to_string().contains("still spooled"), "{err}");
        assert!(
            c.write(&assign).await.is_err(),
            "task.assigned never goes to the spool"
        );
        for body in [
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        ] {
            let ownership = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/a".into(),
                },
                "p",
                body,
            )
            .task("task:p/1");
            assert!(
                c.write(&ownership).await.is_err(),
                "{} never goes to the spool",
                ownership.body.type_name()
            );
            assert!(
                c.queue(&ownership).is_err(),
                "{} is never queued",
                ownership.body.type_name()
            );
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let c = Client::new(&base, "tok".into(), spool);
        let f = c.flush_spool().await.unwrap();
        assert_eq!((f.sent, f.rejected, f.left), (2, 0, 0));
        assert_eq!(
            c.flush_spool().await.unwrap(),
            Flushed::default(),
            "spool is empty after replay"
        );

        // A second replay of the same lines (e.g. a crash before truncating) adds nothing.
        c.spool_append(&serde_json::to_value(&b1).unwrap()).unwrap();
        assert_eq!(c.flush_spool().await.unwrap().sent, 1);

        let events = c.events_after(None).await.unwrap();
        let ids: Vec<_> = events.iter().map(|e| e.id.clone()).collect();
        assert_eq!(
            ids,
            vec![b1.id.clone(), b2.id.clone()],
            "each spooled event exactly once, in order"
        );
        assert_eq!(c.state().await.unwrap().blockers.len(), 2);
        hub.abort();
    }

    #[tokio::test]
    async fn a_write_during_replay_is_sent_before_replay_returns() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let first = block(1);
        let second = block(2);
        let (base, received, started, release, hub) = paused_post(first.id.clone()).await;
        let writer = Client::new(&base, "tok".into(), spool.clone());
        writer.queue(&first).unwrap();

        let replayer = writer.clone();
        let replay = tokio::spawn(async move { replayer.flush_spool().await.unwrap() });
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        assert!(matches!(
            writer.write(&second).await.unwrap(),
            Sent::Spooled(_)
        ));
        release.notify_one();

        let result = replay.await.unwrap();
        assert_eq!((result.sent, result.rejected, result.left), (2, 0, 0));
        assert!(writer.spool_lines().unwrap().is_empty());
        assert_eq!(*received.lock().unwrap(), vec![first.id, second.id]);
        hub.abort();
    }

    #[tokio::test]
    async fn a_replaying_writer_puts_its_own_event_on_disk_before_posting() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let (first, own) = (block(1), block(2));
        let (base, received, started, release, hub) = paused_post(first.id.clone()).await;
        let client = Client::new(&base, "tok".into(), spool);
        client.queue(&first).unwrap();
        let writing = {
            let client = client.clone();
            let own = own.clone();
            tokio::spawn(async move { client.write(&own).await })
        };
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();

        let lines = client.spool_lines().unwrap();
        assert_eq!(
            lines.len(),
            2,
            "the writer's event is durable before replay waits"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&lines[1]).unwrap()["id"],
            own.id
        );

        writing.abort();
        assert!(writing.await.unwrap_err().is_cancelled());
        release.notify_one();
        assert_eq!(client.flush_spool().await.unwrap().left, 0);
        assert!(received.lock().unwrap().contains(&own.id));
        hub.abort();
    }

    #[tokio::test]
    async fn a_limited_replay_leaves_the_tail_for_the_next_pass() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let client = Client::new(&base, "tok".into(), spool);
        let events = [block(1), block(2), block(3)];
        for event in &events {
            client.queue(event).unwrap();
        }

        let first = client.flush_spool_limited(2).await.unwrap();
        assert_eq!((first.sent, first.rejected, first.left), (2, 0, 1));
        assert!(first.capped);
        let received: Vec<_> = client
            .events_after(None)
            .await
            .unwrap()
            .into_iter()
            .map(|event| event.id)
            .collect();
        assert_eq!(received, vec![events[0].id.clone(), events[1].id.clone()]);

        let second = client.flush_spool_limited(2).await.unwrap();
        assert_eq!((second.sent, second.rejected, second.left), (1, 0, 0));
        assert!(!second.capped);
        assert!(client.spool_lines().unwrap().is_empty());
        hub.abort();
    }

    #[tokio::test]
    async fn a_replaying_writer_spools_its_own_event_on_a_transient_answer() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let (base, hub) = first_ok_then(StatusCode::INTERNAL_SERVER_ERROR).await;
        let client = Client::new(&base, "tok".into(), spool);
        let (first, own) = (block(1), block(2));
        client.queue(&first).unwrap();

        let sent = client.write(&own).await.unwrap();

        assert!(matches!(sent, Sent::Spooled(why) if why.contains("500")));
        let lines = client.spool_lines().unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&lines[0]).unwrap()["id"],
            own.id
        );
        assert!(client.verdicts().unwrap().is_empty());
        hub.abort();
    }

    #[tokio::test]
    async fn a_replaying_writer_gets_the_verdict_on_its_own_event() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let (base, hub) = first_ok_then(StatusCode::CONFLICT).await;
        let client = Client::new(&base, "tok".into(), spool.clone());
        let (first, own) = (block(1), block(2));
        client.queue(&first).unwrap();

        let err = client.write(&own).await.unwrap_err();

        let refused = err.downcast::<Refused>().unwrap();
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert!(client.spool_lines().unwrap().is_empty());
        let verdicts: Vec<_> = client
            .verdicts()
            .unwrap()
            .into_iter()
            .map(|v| v.id)
            .collect();
        assert_eq!(verdicts, vec![own.id.clone()]);
        let rejected = std::fs::read_to_string(spool.with_extension("rejected.jsonl")).unwrap();
        assert!(rejected.contains(&own.id), "{rejected}");
        hub.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_spooled_write_arrives_before_a_later_direct_write() {
        use std::sync::{Arc, Mutex};

        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let (first, go, hold) = (block(1), block(2), block(3));
        let go_id = go.id.clone();
        let hold_id = hold.id.clone();
        let (base, received, started, release, hub) = paused_post(first.id.clone()).await;
        let replayer = Client::new(&base, "tok".into(), spool.clone());
        replayer.queue(&first).unwrap();
        let mut replay = {
            let replayer = replayer.clone();
            tokio::spawn(async move { replayer.flush_spool().await.unwrap() })
        };
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();

        // Pause GO at the append boundary. The spool lock is held here when replay is busy;
        // on the old separate-append path it was not, so replay can finish before GO is queued.
        let entered = Arc::new(tokio::sync::Notify::new());
        let (resume, resumed) = std::sync::mpsc::channel();
        let mut go_writer = Client::new(&base, "tok".into(), spool.clone());
        go_writer.before_spool_append = Some(Arc::new({
            let entered = entered.clone();
            let resumed = Mutex::new(resumed);
            move || {
                entered.notify_one();
                resumed
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(20))
                    .unwrap();
            }
        }));
        let writing_go = tokio::spawn(async move { go_writer.write(&go).await.unwrap() });
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();

        // Check the lock while the first POST is still paused: on the old path GO has not
        // locked it yet, while the fixed path holds it through the append. No timing guess.
        let probe = crate::lock::try_lock(&spool.with_extension("lock")).unwrap();
        let replay_can_finish_before_go = probe.is_some();
        drop(probe);
        release.notify_one();
        if replay_can_finish_before_go {
            assert_eq!((&mut replay).await.unwrap().left, 0);
        }
        let hold_writer = Client::new(&base, "tok".into(), spool.clone());
        let mut writing_hold = Some(tokio::spawn(async move {
            hold_writer.write(&hold).await.unwrap()
        }));
        if replay_can_finish_before_go {
            assert_eq!(
                writing_hold.take().unwrap().await.unwrap(),
                Sent::Accepted { duplicate: false }
            );
        }
        resume.send(()).unwrap();
        assert!(matches!(writing_go.await.unwrap(), Sent::Spooled(_)));
        if !replay_can_finish_before_go {
            assert_eq!(replay.await.unwrap().left, 0);
        }
        if let Some(hold) = writing_hold {
            assert!(matches!(
                hold.await.unwrap(),
                Sent::Spooled(_) | Sent::Accepted { .. }
            ));
        }
        assert_eq!(replayer.flush_spool().await.unwrap().left, 0);
        assert!(replayer.spool_lines().unwrap().is_empty());
        assert_eq!(*received.lock().unwrap(), vec![first.id, go_id, hold_id]);
        hub.abort();
    }

    #[tokio::test]
    async fn a_writer_replaying_new_lines_posts_its_own_event_once() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let first = block(1);
        let queued_during_replay = block(2);
        let writer_event = block(3);
        let writer_id = writer_event.id.clone();
        let (base, received, started, release, hub) = paused_post(first.id.clone()).await;
        let writer = Client::new(&base, "tok".into(), spool.clone());
        writer.queue(&first).unwrap();

        let writing = {
            let writer = writer.clone();
            tokio::spawn(async move { writer.write(&writer_event).await.unwrap() })
        };
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        writer.queue(&queued_during_replay).unwrap();
        release.notify_one();

        assert_eq!(writing.await.unwrap(), Sent::Accepted { duplicate: false });
        assert!(writer.spool_lines().unwrap().is_empty());
        assert_eq!(
            *received.lock().unwrap(),
            vec![first.id, writer_id, queued_during_replay.id]
        );
        hub.abort();
    }

    /// #765: a 413 is a verdict only with the hub's error body; a proxy's bare one is transient.
    async fn hub_answering_413(body: Option<&'static str>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post(move || async move {
                match body {
                    Some(m) => (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        axum::Json(serde_json::json!({ "error": m })),
                    )
                        .into_response(),
                    None => (StatusCode::PAYLOAD_TOO_LARGE, "too large").into_response(),
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    #[tokio::test]
    async fn a_413_with_the_hubs_error_body_is_a_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let c = Client::new(
            &hub_answering_413(Some("event too large")).await,
            "tok".into(),
            dir.path().join("spool.jsonl"),
        );
        c.queue(&block(1)).unwrap();
        let f = c.flush_spool().await.unwrap();
        assert_eq!((f.rejected, f.left), (1, 0), "{f:?}");
    }

    #[tokio::test]
    async fn a_bare_413_from_a_proxy_stays_in_the_spool() {
        let dir = tempfile::tempdir().unwrap();
        let c = Client::new(
            &hub_answering_413(None).await,
            "tok".into(),
            dir.path().join("spool.jsonl"),
        );
        c.queue(&block(1)).unwrap();
        let f = c.flush_spool().await.unwrap();
        assert_eq!((f.rejected, f.left), (0, 1), "{f:?}");
        assert!(f.stuck.is_some());
    }

    /// A hub that answers the first post with a 409, then hangs once, then accepts.
    async fn flaky_judge() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let posts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post(move || async move {
                let n = posts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n == 1 {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
                let status = if n == 0 { 409 } else { 200 };
                (
                    StatusCode::from_u16(status).unwrap(),
                    axum::Json(serde_json::json!({ "error": "not yet" })),
                )
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    /// #2611: a replay that dies at any step loses no line, and each lands once, in order.
    #[tokio::test]
    async fn a_replay_that_dies_at_any_step_lands_each_line_once() {
        for step in ["sent", "judged", "written"] {
            let dir = tempfile::tempdir().unwrap();
            let spool = dir.path().join("spool.jsonl");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let hub = start_hub(listener, &dir.path().join("hub.db")).await;
            let mut dies = Client::new(&base, "tok".into(), spool.clone());
            dies.dies_at = Some(step);
            let events = [block(1), block(2), block(3)];
            for e in &events {
                dies.queue(e).unwrap();
            }
            // A limit of two: a rewrite with one line unsent, so every step is passed.
            let cut = dies.flush_spool_limited(2).await.unwrap_err();
            assert_eq!(cut.to_string(), format!("died at {step}"));

            let next = Client::new(&base, "tok".into(), spool);
            assert_eq!(next.spool_lines().unwrap().len(), 3, "{step}");
            let last = block(4);
            next.queue(&last).unwrap();
            assert_eq!(next.flush_spool().await.unwrap().sent, 4, "{step}");
            assert!(next.spool_lines().unwrap().is_empty(), "{step}");
            let ids: Vec<_> = next
                .events_after(None)
                .await
                .unwrap()
                .into_iter()
                .map(|e| e.id)
                .collect();
            let want: Vec<_> = events.iter().chain([&last]).map(|e| e.id.clone()).collect();
            assert_eq!(ids, want, "{step}");
            hub.abort();
        }
    }

    /// #2611: writers that keep the replay from catching up do not grow the file for ever:
    /// past `SENT_KEPT` sent lines it is rewritten without them, and each lands once, in order.
    #[tokio::test]
    async fn sent_lines_that_pile_up_leave_the_spool_while_writers_go_on() {
        use std::sync::{Arc, Mutex};
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let writer = Arc::new(Client::new(&base, "tok".into(), spool));
        let events: Arc<Vec<_>> = Arc::new((0..12).map(block).collect());
        // The ids posted, and the most lines the file held at a post.
        let seen = Arc::new(Mutex::new((Vec::new(), 0)));
        // Each post finds one more line appended, until all are in.
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post({
                let (writer, events, seen) = (writer.clone(), events.clone(), seen.clone());
                move |axum::Json(raw): axum::Json<Value>| async move {
                    let mut seen = seen.lock().unwrap();
                    seen.0.push(raw["id"].as_str().unwrap().to_string());
                    if let Some(next) = events.get(seen.0.len()) {
                        writer.queue(next).unwrap();
                    }
                    seen.1 = seen.1.max(writer.spool_lines().unwrap().len());
                    axum::Json(serde_json::json!({}))
                }
            }),
        );
        let hub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        writer.queue(&events[0]).unwrap();
        let f = writer.flush_spool().await.unwrap();
        assert_eq!((f.sent, f.left), (12, 0));
        assert!(writer.spool_lines().unwrap().is_empty());
        let (ids, most) = seen.lock().unwrap().clone();
        assert_eq!(ids, events.iter().map(|e| e.id.clone()).collect::<Vec<_>>());
        assert!(most <= SENT_KEPT + 1, "{most} lines");
        hub.abort();
    }

    /// Sets back when the holder of `spool`'s replay last moved.
    fn stand_still(spool: &Path, secs: u64) {
        let then = std::time::SystemTime::now() - Duration::from_secs(secs);
        let lock = spool.with_extension("flush");
        let file = OpenOptions::new().write(true).open(lock).unwrap();
        file.set_modified(then).unwrap();
    }

    #[test]
    fn the_command_is_not_the_value_of_a_flag_before_it() {
        for (line, command) in [
            ("--as x tell", "tell"),
            ("--hub=u host", "host"),
            ("tell", "tell"),
            ("--hub u --as x tell y", "tell"),
        ] {
            let words = line.split(' ').map(str::to_string);
            assert_eq!(command_of(words).as_deref(), Some(command), "{line}");
        }
        // None among them: the note still names its process.
        let pid = std::process::id();
        let started = crate::platform::started(pid).unwrap().timestamp();
        let noted = noted_holder(&format!("{pid} {started} agent-fleet "));
        assert_eq!(noted, Some(format!("pid {pid} (agent-fleet)")));
    }

    /// #2618: a holder that stands still is named past the bound, to a writer and to
    /// `doctor`, and not before.
    #[tokio::test]
    async fn a_holder_that_stands_still_is_named_past_the_bound() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let c = Client::new("http://127.0.0.1:1", "tok".into(), spool.clone());
        c.queue(&block(1)).unwrap();
        let lock = spool.with_extension("flush");
        let held = Replaying::start(crate::lock::try_lock(&lock).unwrap().unwrap());
        let said = async |n| match c.write(&block(n)).await.unwrap() {
            Sent::Spooled(why) => why,
            sent => panic!("{sent:?}"),
        };
        stand_still(&spool, 30);
        assert!(said(2).await.ends_with("another process is replaying"));
        assert_eq!(stalled_replay(&spool), None);
        stand_still(&spool, 90);
        // With no command among the arguments, as when the binary is run without a filter,
        // nothing stands after the name.
        let me = format!("pid {} (agent-fleet", std::process::id());
        let why = said(3).await;
        assert!(
            why.contains(&me) && why.contains("has not moved since"),
            "{why}"
        );
        assert!(stalled_replay(&spool).unwrap().contains(&me));
        // Let go, the file names nobody, and `doctor` has nothing to say.
        drop(held);
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), "");
        stand_still(&spool, 90);
        assert_eq!(stalled_replay(&spool), None);
    }

    /// An older binary writes nothing: what stands in the file is from somebody before.
    #[test]
    fn an_old_note_of_a_dead_or_another_process_names_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        std::fs::write(&spool, "{}\n").unwrap();
        let lock = spool.with_extension("flush");
        let held = crate::lock::try_lock(&lock).unwrap().unwrap();
        let reused = format!("{} 1 agent-fleet tell", std::process::id());
        for note in ["", "4294967000 1 agent-fleet host", reused.as_str()] {
            held.note(note).unwrap();
            stand_still(&spool, 90);
            assert_eq!(stalled_replay(&spool), None, "{note}");
        }
    }

    /// A replay that is slow but moves: each line it sends marks it, so it is never named.
    #[tokio::test]
    async fn a_replay_that_moves_is_not_named_however_long_it_takes() {
        use std::sync::{Arc, Mutex};
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        // What a `doctor` would say as each line arrives; then the clock is set back.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = axum::Router::new().route(
            "/events",
            axum::routing::post({
                let (seen, spool) = (seen.clone(), spool.clone());
                move || async move {
                    seen.lock().unwrap().push(stalled_replay(&spool));
                    stand_still(&spool, 90);
                    axum::Json(serde_json::json!({}))
                }
            }),
        );
        let hub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let c = Client::new(&base, "tok".into(), spool);
        for n in 1..=3 {
            c.queue(&block(n)).unwrap();
        }
        assert_eq!(c.flush_spool().await.unwrap().sent, 3);
        assert_eq!(*seen.lock().unwrap(), [None, None, None]);
        hub.abort();
    }

    /// #2611: the file is emptied under the lock, so a line appended at any time is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn lines_appended_while_a_replay_empties_the_spool_all_land_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let writers: Vec<_> = (0..4)
            .map(|_| {
                let c = Client::new(&base, "tok".into(), spool.clone());
                tokio::spawn(async move {
                    let mut ids = Vec::new();
                    for n in 0..25 {
                        let e = block(n);
                        c.queue(&e).unwrap();
                        ids.push(e.id);
                        c.flush_spool().await.unwrap();
                    }
                    ids
                })
            })
            .collect();
        let mut wrote = Vec::new();
        for w in writers {
            wrote.push(w.await.unwrap());
        }
        let c = Client::new(&base, "tok".into(), spool);
        c.flush_spool().await.unwrap();
        assert!(c.spool_lines().unwrap().is_empty());
        let landed: Vec<_> = c
            .events_after(None)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(landed.len(), 100);
        for ids in wrote {
            let in_hub: Vec<_> = landed.iter().filter(|i| ids.contains(i)).collect();
            assert_eq!(in_hub, ids.iter().collect::<Vec<_>>());
        }
        hub.abort();
    }

    /// A refusal counts only once its line leaves the spool: a replay cut short judges the
    /// line again, and that answer may differ.
    #[tokio::test]
    async fn a_replay_cut_short_records_no_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let c = Client::new(&flaky_judge().await, "tok".into(), spool);
        c.queue(&block(1)).unwrap();
        c.queue(&block(2)).unwrap();
        let cut = tokio::time::timeout(Duration::from_secs(1), c.flush_spool()).await;
        assert!(cut.is_err(), "cancelled mid-replay");
        assert!(c.verdicts().unwrap().is_empty());
        assert_eq!(c.flush_spool().await.unwrap().sent, 2);
        assert!(c.verdicts().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_torn_verdict_line_does_not_swallow_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        // Torn inside a multi-byte character, as a full disk would leave it.
        std::fs::write(
            spool.with_extension("verdicts.jsonl"),
            b"{\"id\":\"x\",\"why\":\"\xd0",
        )
        .unwrap();
        let c = Client::new(&flaky_judge().await, "tok".into(), spool);
        let e = block(1);
        c.queue(&e).unwrap();
        assert_eq!(c.flush_spool().await.unwrap().rejected, 1);
        let ids: Vec<_> = c.verdicts().unwrap().into_iter().map(|v| v.id).collect();
        assert_eq!(ids, vec![e.id]);
    }

    /// #665: a hub that accepts and never answers costs one timeout; later writes spool at once
    /// and replay in order.
    #[tokio::test]
    async fn a_hung_hub_costs_one_timeout_then_writes_spool_in_order() {
        let dir = tempfile::tempdir().unwrap();
        // Nothing accepts until the writes are done: the kernel completes each connection and
        // queues it, so the hub never answers and the queue counts the client's attempts.
        let hung = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", hung.local_addr().unwrap());
        let mut c = Client::new(&base, "tok".into(), dir.path().join("spool.jsonl"));
        c.post_timeout = Duration::from_millis(300);
        let events: Vec<_> = (1..5).map(block).collect();
        assert!(matches!(
            c.write(&events[0]).await.unwrap(),
            Sent::Spooled(_)
        ));
        for e in &events[1..] {
            assert!(matches!(c.write(e).await.unwrap(), Sent::Spooled(_)));
        }
        hung.set_nonblocking(true).unwrap();
        let connections = std::iter::from_fn(|| hung.accept().ok()).count();
        assert_eq!(connections, 1, "no more timeouts");
        let ids: Vec<_> = c
            .spool_lines()
            .unwrap()
            .iter()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["id"].clone())
            .collect();
        let want: Vec<_> = events.iter().map(|e| Value::from(e.id.clone())).collect();
        assert_eq!(ids, want);
    }

    /// What a fake hub was sent: the path, and the ids, in order.
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<(&'static str, Vec<String>)>>>;

    /// What a test hub says to one batch of lines.
    type BatchAnswer = fn(&[Value]) -> (StatusCode, Value);

    /// A hub that takes every line it is posted, and answers a batch as `batch` says. `None`: it
    /// has no such route, as a hub from before.
    async fn batch_hub(batch: Option<BatchAnswer>) -> (String, Seen, tokio::task::JoinHandle<()>) {
        use axum::routing::post;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen: Seen = Default::default();
        let id = |e: &Value| e["id"].as_str().unwrap().to_string();
        let mut app = axum::Router::new().route(
            "/events",
            post({
                let seen = seen.clone();
                move |axum::Json(raw): axum::Json<Value>| async move {
                    seen.lock().unwrap().push(("one", vec![id(&raw)]));
                    axum::Json(serde_json::json!({ "id": raw["id"], "duplicate": false }))
                }
            }),
        );
        if let Some(batch) = batch {
            let seen = seen.clone();
            app = app.route(
                "/events/batch",
                post(move |axum::Json(body): axum::Json<Value>| async move {
                    let events = body["events"].as_array().unwrap();
                    let ids = events.iter().map(id).collect();
                    seen.lock().unwrap().push(("batch", ids));
                    let (status, answer) = batch(events);
                    (status, axum::Json(answer))
                }),
            );
        }
        // The layer also sees a request for a route there is none of.
        let app = app.layer(axum::middleware::from_fn({
            let seen = seen.clone();
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let seen = seen.clone();
                async move {
                    if batch.is_none() && req.uri().path() == "/events/batch" {
                        seen.lock().unwrap().push(("batch", Vec::new()));
                    }
                    next.run(req).await
                }
            }
        }));
        let hub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen, hub)
    }

    /// The first `n` lines taken.
    fn taken(events: &[Value], n: usize) -> (StatusCode, Value) {
        let results: Vec<_> = events
            .iter()
            .take(n)
            .map(|e| serde_json::json!({ "status": 200, "id": e["id"], "duplicate": false }))
            .collect();
        (StatusCode::OK, serde_json::json!({ "results": results }))
    }

    /// Queues `n` lines into a new spool of a client of `base`.
    fn queued(base: &str, dir: &Path, n: u32) -> (Client, Vec<String>) {
        let c = Client::new(base, "tok".into(), dir.join("spool.jsonl"));
        let ids = (0..n)
            .map(|n| {
                let e = block(n);
                c.queue(&e).unwrap();
                e.id
            })
            .collect();
        (c, ids)
    }

    /// The ids posted one by one.
    fn singles(seen: &Seen) -> Vec<String> {
        let seen = seen.lock().unwrap();
        let one = seen.iter().filter(|(path, _)| *path == "one");
        one.flat_map(|(_, ids)| ids.clone()).collect()
    }

    fn shape(seen: &Seen) -> Vec<(&'static str, usize)> {
        let seen = seen.lock().unwrap();
        seen.iter().map(|(path, ids)| (*path, ids.len())).collect()
    }

    /// #2676: a hub from before answers 404 with no body. The replay goes line by line, asks
    /// once, and loses nothing.
    #[tokio::test]
    async fn an_older_hub_without_the_batch_route_gets_the_replay_line_by_line() {
        let dir = tempfile::tempdir().unwrap();
        let (base, seen, hub) = batch_hub(None).await;
        // More than `SENT_KEPT`, so the loop goes round again after the rewrite.
        let (c, ids) = queued(&base, dir.path(), 5);
        let f = c.flush_spool().await.unwrap();
        assert_eq!((f.sent, f.rejected, f.left, f.stuck), (5, 0, 0, None));
        assert_eq!(singles(&seen), ids);
        assert_eq!(shape(&seen)[0], ("batch", 0));
        assert_eq!(seen.lock().unwrap().len(), 6, "asked once");
        assert!(c.verdicts().unwrap().is_empty());
        hub.abort();
    }

    #[tokio::test]
    async fn a_batch_the_hub_answers_short_is_followed_by_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let (base, seen, hub) = batch_hub(Some(|e| taken(e, 2))).await;
        let (c, ids) = queued(&base, dir.path(), 5);
        let f = c.flush_spool().await.unwrap();
        assert_eq!((f.sent, f.rejected, f.left), (5, 0, 0));
        assert_eq!(shape(&seen), [("batch", 5), ("batch", 3), ("one", 1)]);
        assert_eq!(seen.lock().unwrap()[1].1, ids[2..]);
        hub.abort();
    }

    /// An answer that judges no line rejects none, whatever it says of the request.
    #[tokio::test]
    async fn a_batch_that_judges_no_line_is_sent_line_by_line() {
        let answers: [BatchAnswer; 7] = [
            |_| {
                (
                    StatusCode::BAD_REQUEST,
                    serde_json::json!({ "error": "no" }),
                )
            },
            |_| (StatusCode::FORBIDDEN, serde_json::json!({ "error": "no" })),
            |_| (StatusCode::CONFLICT, serde_json::json!({ "error": "no" })),
            |_| {
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    serde_json::json!({ "error": "no" }),
                )
            },
            |_| (StatusCode::OK, serde_json::json!({})),
            // Another line's id.
            |e| {
                let other = [e[1].clone(), e[0].clone()];
                taken(&other, 2)
            },
            // More results than lines.
            |e| taken(&[e, e].concat(), 2 * e.len()),
        ];
        for (n, answer) in answers.into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let (base, seen, hub) = batch_hub(Some(answer)).await;
            let (c, ids) = queued(&base, dir.path(), 3);
            let f = c.flush_spool().await.unwrap();
            assert_eq!((f.sent, f.rejected, f.left), (3, 0, 0), "{n}");
            assert_eq!(singles(&seen), ids, "{n}");
            assert_eq!(seen.lock().unwrap().len(), 4, "{n}");
            hub.abort();
        }
    }

    #[tokio::test]
    async fn a_batch_that_gets_no_verdict_keeps_every_line() {
        let answers: [BatchAnswer; 4] = [
            |e| taken(e, 0),
            |_| {
                let status = StatusCode::INTERNAL_SERVER_ERROR;
                (status, serde_json::json!({ "error": "disk" }))
            },
            |_| {
                (
                    StatusCode::UNAUTHORIZED,
                    serde_json::json!({ "error": "no" }),
                )
            },
            |_| (StatusCode::TOO_MANY_REQUESTS, serde_json::json!({})),
        ];
        for (n, answer) in answers.into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let (base, seen, hub) = batch_hub(Some(answer)).await;
            let (c, _) = queued(&base, dir.path(), 3);
            let f = c.flush_spool().await.unwrap();
            assert_eq!((f.sent, f.rejected, f.left), (0, 0, 3), "{n}");
            assert!(f.stuck.is_some(), "{n}");
            assert_eq!(shape(&seen), [("batch", 3)], "{n}");
            hub.abort();
        }
    }

    #[tokio::test]
    async fn a_batch_that_times_out_leaves_the_replay_line_by_line() {
        let dir = tempfile::tempdir().unwrap();
        let (base, seen, hub) = batch_hub(Some(|e| {
            std::thread::sleep(Duration::from_millis(600));
            taken(e, e.len())
        }))
        .await;
        let (mut c, ids) = queued(&base, dir.path(), 3);
        c.post_timeout = Duration::from_millis(300);
        let f = c.flush_spool().await.unwrap();
        assert_eq!((f.sent, f.left), (3, 0));
        assert_eq!(singles(&seen), ids);
        assert_eq!(shape(&seen)[0], ("batch", 3));
        assert_eq!(seen.lock().unwrap().len(), 4);
        hub.abort();
    }

    #[tokio::test]
    async fn a_batch_ends_before_an_unreadable_line_its_limit_and_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let (base, seen, hub) = batch_hub(Some(|e| taken(e, e.len()))).await;
        let (c, _) = queued(&base, dir.path(), 2);
        append_line(&c.spool, "{\"id\":").unwrap();
        for n in 2..5 {
            c.queue(&block(n)).unwrap();
        }
        let first = c.flush_spool_limited(5).await.unwrap();
        assert_eq!((first.sent, first.rejected, first.left), (4, 1, 1));
        assert!(first.capped);
        assert_eq!(shape(&seen), [("batch", 2), ("batch", 2)]);
        // Over `BATCH_BYTES` in two lines: each goes alone.
        c.flush_spool().await.unwrap();
        seen.lock().unwrap().clear();
        for n in 0..2 {
            let big = serde_json::json!({ "id": format!("{n}"), "x": "x".repeat(600_000) });
            append_line(&c.spool, &big.to_string()).unwrap();
        }
        assert_eq!(c.flush_spool().await.unwrap().sent, 2);
        assert_eq!(shape(&seen), [("one", 1), ("one", 1)]);
        hub.abort();
    }

    /// Against a real hub: a refused line in the middle stops nothing, the writer hears the
    /// verdict on its own line, and a replay cut short after the answer and before the lines
    /// leave the spool lands each line once.
    #[tokio::test]
    async fn a_batched_replay_cut_short_lands_each_line_once_and_keeps_one_verdict() {
        for step in ["sent", "judged", "written"] {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let hub = start_hub(listener, &dir.path().join("hub.db")).await;
            let spool = dir.path().join("spool.jsonl");
            let mut dies = Client::new(&base, "tok".into(), spool.clone());
            dies.dies_at = Some(step);
            let events = [block(1), block(2), block(3)];
            let mut human = block(9);
            human.actor.kind = ActorKind::Human;
            dies.queue(&events[0]).unwrap();
            dies.spool_append(&serde_json::to_value(&human).unwrap())
                .unwrap();
            dies.queue(&events[1]).unwrap();
            dies.queue(&events[2]).unwrap();
            // A limit of three: one line stays, so the file is written anew.
            let cut = dies.flush_spool_limited(3).await.unwrap_err();
            assert_eq!(cut.to_string(), format!("died at {step}"));

            let next = Client::new(&base, "tok".into(), spool);
            assert_eq!(next.spool_lines().unwrap().len(), 4, "{step}");
            let f = next.flush_spool().await.unwrap();
            assert_eq!((f.sent, f.rejected, f.left), (3, 1, 0), "{step}");
            let ids: Vec<_> = next
                .events_after(None)
                .await
                .unwrap()
                .into_iter()
                .map(|e| e.id)
                .collect();
            let want: Vec<_> = events.iter().map(|e| e.id.clone()).collect();
            assert_eq!(ids, want, "{step}");
            let mut judged: Vec<_> = next
                .verdicts()
                .unwrap()
                .into_iter()
                .map(|v| (v.id, v.status))
                .collect();
            judged.dedup();
            assert_eq!(judged, [(human.id.clone(), 403)], "{step}");
            hub.abort();
        }
    }

    #[tokio::test]
    async fn a_writer_whose_line_goes_in_a_batch_hears_its_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let (c, _) = queued(&base, dir.path(), 2);
        let own = block(7);
        assert_eq!(
            c.write(&own).await.unwrap(),
            Sent::Accepted { duplicate: false }
        );
        assert_eq!(c.events_after(None).await.unwrap().len(), 3);
        hub.abort();
    }

    /// The replay probe is a post: its first good answer ends the cooldown at once.
    #[tokio::test]
    async fn a_good_post_ends_the_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let c = Client::new(&base, "tok".into(), dir.path().join("spool.jsonl"));
        *c.cooling_until.lock().unwrap() = Some(std::time::Instant::now() + COOLDOWN);
        c.queue(&block(1)).unwrap();
        assert_eq!(c.flush_spool().await.unwrap().sent, 1);
        assert!(matches!(
            c.write(&block(2)).await.unwrap(),
            Sent::Accepted { .. }
        ));
    }

    #[tokio::test]
    async fn all_events_reads_past_the_first_page() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let c = Client::new(&base, "tok".into(), dir.path().join("spool"));
        for i in 0..1003 {
            c.write(&block(i)).await.unwrap();
        }
        assert_eq!(c.events_after(None).await.unwrap().len(), 1000);
        assert_eq!(c.all_events().await.unwrap().len(), 1003);
    }

    #[tokio::test]
    async fn http_status_codes() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hub = start_hub(listener, &dir.path().join("hub.db")).await;
        let c = Client::new(&base, "tok".into(), dir.path().join("spool.jsonl"));
        let status = |r: Result<bool>| r.unwrap_err().downcast::<Refused>().unwrap().status;

        let assign = |who: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: who.into(),
                },
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: who.into(),
                    lead: None,
                }),
            )
            .task("task:p/1")
        };
        assert!(!c.write_exclusive(&assign("agent:h/s/a")).await.unwrap());
        assert_eq!(
            status(c.write_exclusive(&assign("agent:h/s/b")).await),
            StatusCode::CONFLICT
        );

        // Invalid events are refused locally, never sent or spooled.
        let mut human = block(1);
        human.actor.kind = ActorKind::Human;
        let err = c.write(&human).await.unwrap_err().to_string();
        assert!(err.contains("Forbidden"), "{err}");
        let mut big = block(4);
        if let Known::BlockerRaised(b) = &mut big.body {
            b.what = "x".repeat(MAX_EVENT_BYTES);
        }
        assert!(c.write(&big).await.is_err());
        assert!(
            !dir.path().join("spool.jsonl").exists(),
            "nothing was spooled"
        );

        let bad = Client::new(&base, "wrong".into(), dir.path().join("spool2.jsonl"));
        let err = bad
            .write_exclusive(&block(2))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("401"), "{err}");

        // The feed: backlog first, then live. The live write waits until the backlog event has
        // arrived, so the stream is subscribed and the event must come from the broadcast.
        let mut seen = Vec::new();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut tx = Some(tx);
        let follow = c.follow(None, |e| {
            seen.push(e.id);
            if let Some(tx) = tx.take() {
                let _ = tx.send(());
            }
            if seen.len() == 2 {
                Err(anyhow!("enough"))
            } else {
                Ok(())
            }
        });
        let live = block(3);
        let (r, _) = tokio::join!(follow, async {
            rx.await.unwrap();
            c.write(&live).await.unwrap()
        });
        assert!(r.is_err());
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1], live.id);
        hub.abort();
    }
}
