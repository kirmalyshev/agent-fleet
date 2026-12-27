//! Who may connect as a phone (#1853): the hub's key, the paired devices and the one pairing
//! that may be open. Only the hub process writes these files; both are mode 0600. The pairing
//! code is held in memory alone, as a hash: a restart drops it.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use blake2::{Blake2s256, Digest};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

use super::PATTERN;

const KEY_FILE: &str = "phone-key";
const DEVICES_FILE: &str = "phones.json";

/// A pairing code: 128 random bits.
pub const CODE_LEN: usize = 16;
/// How long a code is good for.
pub(in crate::hub) const CODE_LIFE: Duration = Duration::from_secs(10 * 60);
/// Wrong codes before pairing pauses, and for how long.
const MAX_WRONG: u8 = 5;
const PAUSE: Duration = Duration::from_secs(10 * 60);
/// A device's name, in characters.
const MAX_NAME: usize = 64;
/// `last_seen` is written to disk at most this often.
const SEEN_EVERY: chrono::TimeDelta = chrono::TimeDelta::minutes(1);

pub type PublicKey = [u8; 32];
pub(in crate::hub) type CodeHash = [u8; 32];

/// A moment on both clocks. A deadline has passed when either says so: the monotonic one stands
/// still while the machine sleeps, the wall one can be set back.
#[derive(Clone, Copy)]
pub struct Moment {
    mono: Instant,
    wall: SystemTime,
}

impl Moment {
    pub fn now() -> Self {
        Self {
            mono: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    pub fn after(self, d: Duration) -> Self {
        Self {
            mono: self.mono + d,
            wall: self.wall + d,
        }
    }

    pub(in crate::hub) fn reached(self, deadline: Moment) -> bool {
        self.mono >= deadline.mono || self.wall >= deadline.wall
    }
}

/// The pairing that may be open. `wrong` counts the codes refused while one was open, since
/// the last success or pause.
#[derive(Clone, Copy)]
enum Pairing {
    Closed {
        wrong: u8,
    },
    Open {
        wrong: u8,
        hash: CodeHash,
        until: Moment,
    },
    Paused {
        until: Moment,
    },
}

#[derive(Clone, Copy)]
enum Input {
    /// The operator made a code.
    Offer(CodeHash),
    /// A phone showed one.
    Present(CodeHash),
}

/// What asking for a code gives.
pub enum Offered {
    /// Shown once: only its hash stays.
    Code([u8; CODE_LEN]),
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Move {
    Offered,
    Paired,
    Refused,
}

impl Pairing {
    /// The transition table.
    fn next(self, input: Input, now: Moment) -> (Pairing, Move) {
        // A pause that is over, and a code past its time, are no longer there.
        let (at, wrong) = match self {
            Pairing::Paused { until } if !now.reached(until) => return (self, Move::Refused),
            Pairing::Paused { .. } => (Pairing::Closed { wrong: 0 }, 0),
            Pairing::Open { wrong, until, .. } if now.reached(until) => {
                (Pairing::Closed { wrong }, wrong)
            }
            Pairing::Open { wrong, .. } | Pairing::Closed { wrong } => (self, wrong),
        };
        match input {
            Input::Offer(hash) => {
                let until = now.after(CODE_LIFE);
                (Pairing::Open { wrong, hash, until }, Move::Offered)
            }
            Input::Present(shown) => {
                // With no code open there is nothing to guess: it counts for nothing, so who
                // only knows the hub's key cannot pause pairing ahead of the next code.
                let Pairing::Open { hash, until, .. } = at else {
                    return (at, Move::Refused);
                };
                if bool::from(hash.ct_eq(&shown)) {
                    return (Pairing::Closed { wrong: 0 }, Move::Paired);
                }
                let wrong = wrong + 1;
                let next = if wrong >= MAX_WRONG {
                    Pairing::Paused {
                        until: now.after(PAUSE),
                    }
                } else {
                    Pairing::Open { wrong, hash, until }
                };
                (next, Move::Refused)
            }
        }
    }
}

/// One paired phone, as the file holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    /// The phone's public key, in hex.
    key: String,
    pub paired_at: DateTime<Utc>,
    #[serde(default)]
    pub last_seen: Option<DateTime<Utc>>,
}

#[derive(Default, Serialize, Deserialize)]
struct Devices {
    #[serde(default)]
    devices: Vec<Device>,
}

struct Inner {
    devices: Vec<Device>,
    pairing: Pairing,
    /// Names removed whose removal is not on disk yet, so asking again says it was one.
    unwritten: HashSet<String>,
}

pub struct Phones {
    dir: PathBuf,
    private: [u8; 32],
    public: PublicKey,
    /// Held while the device file is written, so never taken for a frame.
    inner: Mutex<Inner>,
    /// The paired keys, which every frame asks for: never held across the disk.
    paired: RwLock<HashSet<PublicKey>>,
    /// Bumped when a device is removed: its open connections look again.
    removed: watch::Sender<u64>,
}

impl Phones {
    /// The keys and devices kept in `dir`, the key made on first use. A file that does not read
    /// is an error and is left as it is: nothing is trusted and nothing is overwritten.
    pub fn open(dir: &Path) -> Result<Arc<Self>> {
        let (private, public) = keys(&dir.join(KEY_FILE))?;
        let path = dir.join(DEVICES_FILE);
        let devices = match read_private(&path)? {
            Some(text) => {
                serde_json::from_str::<Devices>(&text)
                    .with_context(|| format!("parse {}", path.display()))?
                    .devices
            }
            None => Vec::new(),
        };
        let paired = keys_of(&devices).with_context(|| format!("parse {}", path.display()))?;
        Ok(Arc::new(Self {
            dir: dir.to_path_buf(),
            private,
            public,
            inner: Mutex::new(Inner {
                devices,
                pairing: Pairing::Closed { wrong: 0 },
                unwritten: HashSet::new(),
            }),
            paired: RwLock::new(paired),
            removed: watch::Sender::new(0),
        }))
    }

    pub(super) fn private_key(&self) -> &[u8; 32] {
        &self.private
    }

    /// What the app reads from a QR code: where the hub is, the key it must hold to be heard,
    /// the code, and what to call the hub.
    pub(super) fn link(&self, address: &str, name: &str, code: &[u8; CODE_LEN]) -> String {
        let mut link = format!(
            "agentfleet://pair?v=1&a={address}&k={}&c={}",
            hex(&self.public),
            hex(code)
        );
        if !name.is_empty() {
            link += "&name=";
            link += name;
        }
        link
    }

    /// What a phone must know before it can say anything to this hub.
    #[cfg(test)]
    pub fn public_key(&self) -> PublicKey {
        self.public
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new code, which replaces any earlier one.
    pub fn offer(&self, now: Moment) -> Result<Offered> {
        let code = new_code()?;
        let mut inner = self.inner();
        let (next, moved) = inner.pairing.next(Input::Offer(hash(&code)), now);
        inner.pairing = next;
        Ok(match moved {
            Move::Offered => Offered::Code(code),
            Move::Paired | Move::Refused => Offered::Paused,
        })
    }

    /// Whether the phone that proved it holds `key` may stay. `payload` is what it sent with its
    /// key: nothing, or a code and the name to pair under. A paired key needs no code and uses
    /// none up. The code is taken and the device stored under one lock: one code, one device.
    pub(super) fn admit(&self, key: PublicKey, payload: &[u8], now: Moment) -> bool {
        let hex = hex(&key);
        let at = Utc::now();
        let mut inner = self.inner();
        if let Some(i) = inner.devices.iter().position(|d| d.key == hex) {
            let stale = inner.devices[i]
                .last_seen
                .is_none_or(|seen| at - seen >= SEEN_EVERY);
            if stale {
                inner.devices[i].last_seen = Some(at);
                // Only `last_seen` is at stake: a disk that refuses does not lock a phone out.
                let _ = self.save(&inner.devices);
            }
            return true;
        }
        let Some((code, name)) = payload.split_at_checked(CODE_LEN) else {
            return false;
        };
        let (next, moved) = inner.pairing.next(Input::Present(hash(code)), now);
        inner.pairing = next;
        if moved != Move::Paired {
            return false;
        }
        let device = Device {
            name: free_name(&String::from_utf8_lossy(name), &inner.devices),
            key: hex,
            paired_at: at,
            last_seen: Some(at),
        };
        inner.devices.push(device);
        match self.save(&inner.devices) {
            // Once the file names the device it is admitted: a refusal here would leave a
            // refused phone stored.
            Ok(unsynced) => {
                if let Some(e) = unsynced {
                    eprintln!("agent-fleet hub: phones: a power loss may unpair the device: {e:#}");
                }
                self.paired_mut().insert(key);
                true
            }
            Err(e) => {
                inner.devices.pop();
                eprintln!("agent-fleet hub: phones: cannot store the device: {e:#}");
                false
            }
        }
    }

    fn paired_mut(&self) -> std::sync::RwLockWriteGuard<'_, HashSet<PublicKey>> {
        self.paired.write().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn is_paired(&self, key: &PublicKey) -> bool {
        let paired = self.paired.read().unwrap_or_else(|e| e.into_inner());
        paired.contains(key)
    }

    /// A removal whose notice never comes: what each frame's own look is for.
    #[cfg(test)]
    pub(super) fn forget_unannounced(&self, key: &PublicKey) {
        self.paired_mut().remove(key);
    }

    pub fn devices(&self) -> Vec<Device> {
        self.inner().devices.clone()
    }

    /// Forgets the device called `name` and ends its connections; `false` when there is none.
    /// The device is out at once. An error says the removal is not safely on disk: asking
    /// again writes it, and answers `true`.
    pub fn remove(&self, name: &str) -> Result<bool> {
        let mut inner = self.inner();
        let before = inner.devices.len();
        inner.devices.retain(|d| d.name != name);
        let found = inner.devices.len() != before;
        if found {
            *self.paired_mut() = keys_of(&inner.devices)?;
            self.removed.send_modify(|n| *n += 1);
        }
        let pending = inner.unwritten.contains(name);
        if !found && !pending {
            return Ok(false);
        }
        let failed = match self.save(&inner.devices) {
            Ok(unsynced) => unsynced,
            Err(e) => Some(e),
        };
        if let Some(e) = failed {
            inner.unwritten.insert(name.to_owned());
            return Err(e.context(
                "the phone is removed and cut off, but that is not safely on disk, so a restart \
                 of the hub could bring it back: run this again",
            ));
        }
        inner.unwritten.remove(name);
        Ok(true)
    }

    pub(super) fn removals(&self) -> watch::Receiver<u64> {
        self.removed.subscribe()
    }

    /// `Err`: the file is as it was. `Ok(Some(why))`: it is replaced, but a power loss could
    /// bring the old one back.
    fn save(&self, devices: &[Device]) -> Result<Option<anyhow::Error>> {
        let all = Devices {
            devices: devices.to_vec(),
        };
        let path = self.dir.join(DEVICES_FILE);
        let tmp = staged(&self.dir, &serde_json::to_vec_pretty(&all)?)?;
        tmp.persist(&path)
            .with_context(|| format!("write {}", path.display()))?;
        Ok(sync_dir(&self.dir).err())
    }
}

/// The names in `dir` on disk: without it a power loss can bring the old file back.
fn sync_dir(dir: &Path) -> Result<()> {
    fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("sync {}", dir.display()))
}

fn keys_of(devices: &[Device]) -> Result<HashSet<PublicKey>> {
    devices
        .iter()
        .map(|d| unhex(&d.key).context("a device's key is not a key"))
        .collect()
}

/// `bytes` in a new file of mode 0600 beside where it will stand, on disk.
fn staged(dir: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("write in {}", dir.display()))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

/// A file of secrets, `None` when there is none; one others can read is closed first.
fn read_private(path: &Path) -> Result<Option<String>> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    if meta.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 600 {}", path.display()))?;
        // The path only: whether to replace what may have been copied is the operator's call.
        eprintln!(
            "agent-fleet hub: phones: {} was readable by others; it is 0600 now. Remove it and \
             pair the phones again if someone may have copied it",
            path.display()
        );
    }
    fs::read_to_string(path)
        .map(Some)
        .with_context(|| format!("read {}", path.display()))
}

/// The hub's static keys: the private one and the public one, a line of hex each.
fn keys(path: &Path) -> Result<([u8; 32], PublicKey)> {
    if let Some(text) = read_private(path)? {
        let mut lines = text.lines().map(unhex);
        let (Some(Some(private)), Some(Some(public))) = (lines.next(), lines.next()) else {
            // Nothing of the file goes into the message: it is the key.
            bail!("{} is not a key file", path.display());
        };
        return Ok((private, public));
    }
    let pair = snow::Builder::new(PATTERN.parse()?).generate_keypair()?;
    let private: [u8; 32] = pair.private.as_slice().try_into()?;
    let public: PublicKey = pair.public.as_slice().try_into()?;
    let dir = path.parent().context("a key file has a directory")?;
    let text = format!("{}\n{}\n", hex(&private), hex(&public));
    staged(dir, text.as_bytes())?
        .persist_noclobber(path)
        .with_context(|| format!("write {}", path.display()))?;
    sync_dir(dir)?;
    Ok((private, public))
}

/// A one-time code: a phone's pairing, and a browser's sign-in (`hub/link.rs`).
pub(in crate::hub) fn new_code() -> Result<[u8; CODE_LEN]> {
    let mut code = [0; CODE_LEN];
    getrandom::fill(&mut code).map_err(|e| anyhow::anyhow!("no random bytes: {e}"))?;
    Ok(code)
}

pub(in crate::hub) fn hash(code: &[u8]) -> CodeHash {
    Blake2s256::digest(code).into()
}

pub(in crate::hub) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Shows as nothing, or changes how its neighbours show: a name holding one could not be typed
/// as it is listed, and words holding one do not read as they are.
pub(in crate::hub) fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// The phone's own name for itself, fit for a terminal, typed as it is listed and unlike any
/// other device's.
fn free_name(given: &str, devices: &[Device]) -> String {
    let seen: String = given.chars().filter(|&c| !invisible(c)).collect();
    // Every kind of space is the one a keyboard types.
    let words = seen.split_whitespace().collect::<Vec<_>>().join(" ");
    // A leading `-` would read as an option of `devices remove`.
    let clean = match words.trim_start_matches(['-', ' ']) {
        "" => "phone".to_owned(),
        words => crate::files::clean_name(words),
    };
    let clean: String = clean.chars().take(MAX_NAME).collect();
    // The cut can end on a space, which nobody would type.
    let clean = clean.trim_end();
    let mut name = clean.to_owned();
    let mut n = 1;
    while devices.iter().any(|d| d.name == name) {
        n += 1;
        name = format!("{clean} {n}");
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: PublicKey = [7; 32];

    fn offer(phones: &Phones, now: Moment) -> Option<[u8; CODE_LEN]> {
        match phones.offer(now).unwrap() {
            Offered::Code(code) => Some(code),
            Offered::Paused => None,
        }
    }

    fn payload(code: &[u8], name: &str) -> Vec<u8> {
        [code, name.as_bytes()].concat()
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_code_pairs_one_device_and_no_second() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let code = offer(&phones, now).unwrap();
        assert!(phones.admit(KEY, &payload(&code, "pocket"), now));
        assert!(!phones.admit([8; 32], &payload(&code, "thief"), now));
        // The paired one needs no code.
        assert!(phones.admit(KEY, &[], now));
        assert_eq!(phones.devices().len(), 1);
    }

    #[test]
    fn a_code_is_refused_from_its_tenth_minute_on() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let made = Moment::now();
        let code = offer(&phones, made).unwrap();
        let late = made.after(CODE_LIFE);
        assert!(!phones.admit(KEY, &payload(&code, "pocket"), late));
        // And it does not come back.
        assert!(!phones.admit(KEY, &payload(&code, "pocket"), made));
    }

    #[test]
    fn a_new_code_replaces_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let old = offer(&phones, now).unwrap();
        let new = offer(&phones, now).unwrap();
        assert!(!phones.admit(KEY, &payload(&old, "pocket"), now));
        assert!(phones.admit(KEY, &payload(&new, "pocket"), now));
    }

    #[test]
    fn wrong_codes_pause_pairing_and_leave_paired_phones_alone() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let first = offer(&phones, now).unwrap();
        assert!(phones.admit(KEY, &payload(&first, "pocket"), now));
        let code = offer(&phones, now).unwrap();
        for _ in 0..MAX_WRONG {
            assert!(!phones.admit([8; 32], &payload(&[0; CODE_LEN], "x"), now));
        }
        // The right code is refused too, and no new one is made.
        assert!(!phones.admit([8; 32], &payload(&code, "x"), now));
        assert!(offer(&phones, now).is_none());
        assert!(phones.admit(KEY, &[], now));
        // After the pause a new code works; the old one is gone.
        let later = now.after(PAUSE);
        assert!(!phones.admit([8; 32], &payload(&code, "x"), later));
        let next = offer(&phones, later).unwrap();
        assert!(phones.admit([8; 32], &payload(&next, "x"), later));
    }

    #[test]
    fn codes_shown_while_none_is_open_pause_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let wrong = payload(&[0; CODE_LEN], "x");
        for _ in 0..4 * MAX_WRONG {
            assert!(!phones.admit(KEY, &wrong, now));
        }
        // Nor after a code's time is up.
        offer(&phones, now).unwrap();
        for _ in 0..4 * MAX_WRONG {
            assert!(!phones.admit(KEY, &wrong, now.after(CODE_LIFE)));
        }
        let code = offer(&phones, now).unwrap();
        assert!(phones.admit(KEY, &payload(&code, "pocket"), now));
    }

    #[test]
    fn a_new_code_does_not_reset_the_count_of_wrong_ones() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        for _ in 0..MAX_WRONG {
            offer(&phones, now).unwrap();
            assert!(!phones.admit(KEY, &payload(&[0; CODE_LEN], "x"), now));
        }
        assert!(offer(&phones, now).is_none());
    }

    #[test]
    fn a_payload_shorter_than_a_code_pairs_nothing_and_counts_no_try() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let code = offer(&phones, now).unwrap();
        for _ in 0..=MAX_WRONG {
            assert!(!phones.admit(KEY, &code[..CODE_LEN - 1], now));
            assert!(!phones.admit(KEY, &[], now));
        }
        assert!(phones.admit(KEY, &payload(&code, ""), now));
        assert_eq!(phones.devices()[0].name, "phone");
    }

    #[test]
    fn devices_outlive_a_restart_and_the_code_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let now = Moment::now();
        let phones = Phones::open(dir.path()).unwrap();
        let code = offer(&phones, now).unwrap();
        assert!(phones.admit(KEY, &payload(&code, "pocket"), now));
        let unused = offer(&phones, now).unwrap();
        let again = Phones::open(dir.path()).unwrap();
        assert_eq!(again.public_key(), phones.public_key());
        assert!(again.admit(KEY, &[], now));
        assert!(!again.admit([8; 32], &payload(&unused, "x"), now));
    }

    #[test]
    fn a_removed_device_is_refused_also_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let now = Moment::now();
        let phones = Phones::open(dir.path()).unwrap();
        let code = offer(&phones, now).unwrap();
        assert!(phones.admit(KEY, &payload(&code, "pocket"), now));
        assert!(!phones.remove("other").unwrap());
        assert!(phones.remove("pocket").unwrap());
        assert!(!phones.admit(KEY, &[], now));
        assert!(!Phones::open(dir.path()).unwrap().admit(KEY, &[], now));
    }

    #[test]
    fn names_are_fit_for_a_terminal_and_differ() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let long = "n".repeat(500);
        let given = ["a\u{1b}[2J\n\u{202e}b", "same", "same", long.as_str()];
        for (i, name) in given.into_iter().enumerate() {
            let code = offer(&phones, now).unwrap();
            assert!(phones.admit([i as u8; 32], &payload(&code, name), now));
        }
        let names: Vec<String> = phones.devices().into_iter().map(|d| d.name).collect();
        assert_eq!(names[..3], ["a_2Jb", "same", "same 2"]);
        assert!(names[3].len() <= MAX_NAME);
    }

    #[test]
    fn a_link_carries_the_hubs_name_when_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let link = |name| phones.link("hub:1", name, &[0; CODE_LEN]);
        assert!(link("desk-1.lan_x").ends_with("&name=desk-1.lan_x"));
        assert!(!link("").contains("name="));
    }

    #[test]
    fn a_listed_name_is_one_that_can_be_typed() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let cut_at_a_space = format!("{} x", "n".repeat(MAX_NAME - 1));
        let given = [
            cut_at_a_space.as_str(),
            "po\u{ad}ck\u{61c}et",
            "a\u{a0}\u{3000}b",
            "\u{200b}\u{e0041}",
            "- --x\u{1bca0}",
        ];
        for (i, name) in given.into_iter().enumerate() {
            let code = offer(&phones, now).unwrap();
            assert!(phones.admit([i as u8; 32], &payload(&code, name), now));
        }
        let names: Vec<String> = phones.devices().into_iter().map(|d| d.name).collect();
        let cut = "n".repeat(MAX_NAME - 1);
        assert_eq!(names, [cut.as_str(), "pocket", "a b", "phone", "x"]);
    }

    /// A directory that takes files and cannot be opened: the rename works, its sync does not.
    #[test]
    fn a_failed_directory_sync_refuses_no_stored_phone_and_a_retry_says_removed() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let code = offer(&phones, now).unwrap();
        let may = |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
        may(0o300);
        // Root opens it all the same: then there is nothing to see here.
        if fs::File::open(dir.path()).is_ok() {
            may(0o700);
            return;
        }
        assert!(phones.admit(KEY, &payload(&code, "pocket"), now));
        let e = phones.remove("pocket").unwrap_err();
        assert!(format!("{e:#}").contains("removed and cut off"), "{e:#}");
        assert!(!phones.admit(KEY, &[], now));
        may(0o700);
        assert!(phones.remove("pocket").unwrap());
        assert!(!phones.remove("pocket").unwrap());
    }

    #[test]
    fn a_failed_write_admits_nobody_and_keeps_a_removal_pending() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let may = |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
        let code = offer(&phones, now).unwrap();
        assert!(phones.admit(KEY, &payload(&code, "pocket"), now));
        let code = offer(&phones, now).unwrap();
        may(0o500);
        if tempfile::NamedTempFile::new_in(dir.path()).is_ok() {
            may(0o700);
            return;
        }
        assert!(!phones.admit([8; 32], &payload(&code, "second"), now));
        assert!(phones.remove("pocket").is_err());
        may(0o700);
        assert!(phones.remove("pocket").unwrap());
        assert!(Phones::open(dir.path()).unwrap().devices().is_empty());
    }

    #[test]
    fn the_files_are_the_owners_alone_and_hold_no_code() {
        let dir = tempfile::tempdir().unwrap();
        let phones = Phones::open(dir.path()).unwrap();
        let now = Moment::now();
        let code = offer(&phones, now).unwrap();
        assert!(phones.admit(KEY, &payload(&code, "pocket"), now));
        for file in [KEY_FILE, DEVICES_FILE] {
            assert_eq!(mode(&dir.path().join(file)), 0o600, "{file}");
        }
        let kept = fs::read_to_string(dir.path().join(DEVICES_FILE)).unwrap();
        assert!(!kept.contains(&hex(&code)) && !kept.contains(&hex(&hash(&code))));
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn a_key_file_others_can_read_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        Phones::open(dir.path()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        Phones::open(dir.path()).unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn a_broken_file_is_an_error_that_says_nothing_of_it_and_stays() {
        for file in [KEY_FILE, DEVICES_FILE] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(file), "hunter2").unwrap();
            let e = Phones::open(dir.path()).err().unwrap();
            assert!(!format!("{e:#}").contains("hunter2"), "{e:#}");
            assert_eq!(
                fs::read_to_string(dir.path().join(file)).unwrap(),
                "hunter2"
            );
        }
    }
}
