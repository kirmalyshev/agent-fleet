//! Files the operator attaches to what they write to an agent (#1713): which bytes are taken,
//! the reference a tell's text carries, its swap for a path on the reader's own machine, and the
//! cleanup. The hub, the host and the CLI all ask here.
//!
//! In a text a file is `[file "<name>" af:<ulid>.<ext>]`, and `… af:<ulid>.<ext> at <path>]`
//! once swapped. The reference stays beside the path, so a tell that quotes it is swapped again
//! for its own receiver.

use std::io::{ErrorKind, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::client::{Client, DEFAULT_INSTANCE, Paths, Refused, instance_dir};
use crate::state::State;
use crate::sweep::FsReader;

pub const MAX_FILE_BYTES: usize = 10 << 20;
pub const MAX_FILES_PER_MESSAGE: usize = 8;
/// How long a file stays, on the hub and on a host that got a copy.
pub const KEEP: chrono::Duration = chrono::Duration::days(7);
/// The longest given name a text carries.
const MAX_NAME: usize = 80;
const EXTS: [&str; 5] = ["png", "jpg", "gif", "webp", "txt"];
const OPEN: &str = "[file \"";

/// A picture's file extension, read off its first bytes: PNG, JPEG, GIF or WebP, never SVG or
/// anything else a browser could run as a page.
pub fn image_kind(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if b.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("gif")
    } else if b.len() >= 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// The extension of a file the fleet takes, read off its bytes and never its name: a picture, or
/// `txt` for any UTF-8 text without a NUL. So an SVG or HTML page is kept and served as text.
pub fn kind(b: &[u8]) -> Option<&'static str> {
    image_kind(b).or_else(|| {
        (!b.is_empty() && !b.contains(&0) && std::str::from_utf8(b).is_ok()).then_some("txt")
    })
}

/// A new file's name, the only name it has on disk.
pub fn new_name(ext: &str) -> String {
    format!("{}.{ext}", ulid::Ulid::new())
}

/// When the file `name` was made, for a name in exactly the form `new_name` gives. Anything else
/// is `None`, and never becomes part of a path.
pub fn made(name: &str) -> Option<DateTime<Utc>> {
    let (id, ext) = name.split_once('.')?;
    let ulid = ulid::Ulid::from_string(id).ok()?;
    (ulid.to_string() == id && EXTS.contains(&ext)).then(|| ulid.datetime().into())
}

/// The given name as a text may carry it, into a prompt and a terminal: one line, no control or
/// direction characters, no quote or bracket, and short.
pub fn clean_name(given: &str) -> String {
    let name: String = given
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .map(|c| if matches!(c, '"' | '[' | ']') { '_' } else { c })
        .take(MAX_NAME)
        .collect();
    match name.trim() {
        "" => "file".into(),
        name => name.into(),
    }
}

pub fn marker(name: &str, file: &str) -> String {
    format!("{OPEN}{name}\" af:{file}]")
}

/// One file a text names.
#[derive(Debug, PartialEq)]
pub struct Found<'a> {
    pub span: Range<usize>,
    pub name: &'a str,
    pub file: &'a str,
}

/// The files `text` names; anything not in the exact form stays plain text.
pub fn found(text: &str) -> Vec<Found<'_>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(OPEN) {
        let start = from + at;
        from = start + OPEN.len();
        let rest = &text[from..];
        let Some((name, rest)) = rest.split_once("\" af:") else {
            break;
        };
        if name.contains(['[', ']', '"']) || name.chars().any(char::is_control) {
            continue;
        }
        let Some(end) = rest.find([' ', ']']) else {
            break;
        };
        let (file, tail) = rest.split_at(end);
        if made(file).is_none() {
            continue;
        }
        let close = if tail.starts_with(']') {
            Some(0)
        } else if tail.starts_with(" at ") {
            tail.find(']').filter(|i| !tail[..*i].contains('\n'))
        } else {
            None
        };
        let Some(close) = close else { continue };
        let end = text.len() - tail.len() + close + 1;
        out.push(Found {
            span: start..end,
            name,
            file,
        });
        from = end;
    }
    out
}

/// `text` with each file it names written as `as_` says.
pub fn swap(text: &str, as_: impl Fn(&Found) -> String) -> String {
    let (mut out, mut from) = (String::new(), 0);
    for f in found(text) {
        out.push_str(&text[from..f.span.start]);
        out.push_str(&as_(&f));
        from = f.span.end;
    }
    out.push_str(&text[from..]);
    out
}

/// Where this machine keeps the copies it got, under its data dir.
pub fn received(data_dir: &Path) -> PathBuf {
    data_dir.join("received")
}

/// `received` of the instance whose config dir is `cfg_dir`.
pub fn received_for(cfg_dir: &Path) -> Option<PathBuf> {
    let parent = cfg_dir.parent().and_then(Path::file_name);
    let instance = match cfg_dir.file_name().and_then(|n| n.to_str()) {
        Some(name) if parent.is_some_and(|p| p == "instances") => name,
        _ => DEFAULT_INSTANCE,
    };
    let base = Paths::base().ok()?;
    Some(received(&instance_dir(&base, instance)))
}

/// Whether `file` is here, whole: a copy is renamed into place only once written.
pub fn here(dir: &Path, file: &str) -> bool {
    made(file).is_some() && std::fs::symlink_metadata(dir.join(file)).is_ok_and(|m| m.is_file())
}

fn expired(file: &str, now: DateTime<Utc>) -> bool {
    made(file).is_some_and(|at| now - at > KEEP)
}

/// What a reader is told of the file `f`: its path here, that it did not arrive and why, or that
/// it is on its way. Never a path that does not exist.
pub fn said(dir: &Path, f: &Found, lost: Option<&str>, now: DateTime<Utc>) -> String {
    let Found { name, file, .. } = f;
    if here(dir, file) {
        let path = dir.join(file);
        return format!("{OPEN}{name}\" af:{file} at {}]", path.display());
    }
    let lost = lost.or_else(|| expired(file, now).then_some("files are removed after 7 days"));
    match lost {
        Some(why) => format!("{OPEN}{name}\" did not arrive: {why}]"),
        None => format!("{} (still on its way)", marker(name, file)),
    }
}

/// Why a file is not here yet.
#[derive(Debug, PartialEq)]
pub enum Miss {
    /// It will not come: trying again changes nothing.
    Gone(&'static str),
    Later(String),
}

/// Gets `file` from the hub into `dir`, if it is not there. The disk floor is this machine's.
pub async fn bring(
    client: &Client,
    dir: &Path,
    file: &str,
    fs: FsReader,
    now: DateTime<Utc>,
) -> Result<(), Miss> {
    if here(dir, file) {
        return Ok(());
    }
    if made(file).is_none() {
        return Err(Miss::Gone("that is not a file's name"));
    }
    if expired(file, now) {
        return Err(Miss::Gone("files are removed after 7 days"));
    }
    if short_of_disk(fs, dir, MAX_FILE_BYTES) {
        return Err(Miss::Later("this machine is under its disk floor".into()));
    }
    let bytes = client.file(file).await.map_err(|e| {
        match e.downcast_ref::<Refused>().map(|r| r.status.as_u16()) {
            Some(404) => Miss::Gone("the hub no longer has it"),
            Some(code) => Miss::Later(format!("the hub refused it ({code})")),
            None => Miss::Later("the hub did not answer".into()),
        }
    })?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(Miss::Gone("it is over the size limit"));
    }
    write_private(dir, file, &bytes)
        .map(drop)
        .map_err(|e| Miss::Later(format!("it could not be written: {}", e.kind())))
}

/// Whether writing `bytes` under `dir` would take its disk under the floor.
pub fn short_of_disk(fs: FsReader, dir: &Path, bytes: usize) -> bool {
    let floor = crate::state::Limits::default().min_disk_free;
    let there = dir.ancestors().find(|a| a.exists());
    there
        .and_then(fs)
        .is_some_and(|(_, free, _)| free < floor.saturating_add(bytes as u64))
}

/// `dir/file` for this user alone (0700, 0600), whole or not at all.
pub fn write_private(dir: &Path, file: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // Each write has a part of its own: `read` and the host bring the same file at once.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let part = dir.join(format!(
        "{file}.{}.{}.part",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let path = dir.join(file);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&part)
        .and_then(|mut f| f.write_all(bytes))
        .and_then(|()| std::fs::rename(&part, &path));
    if written.is_err()
        && let Err(e) = std::fs::remove_file(&part)
        && e.kind() != ErrorKind::NotFound
    {
        eprintln!("agent-fleet: remove {}: {e}", part.display());
    }
    written.map(|()| path)
}

/// The file a `write_private` part `<file>.<pid>.<n>.part` is of.
fn part_of(name: &str) -> Option<&str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut it = name.strip_suffix(".part")?.rsplitn(3, '.');
    let (n, pid, file) = (it.next()?, it.next()?, it.next()?);
    (digits(n) && digits(pid)).then_some(file)
}

/// Removes the files in `dir` older than `KEEP`, by the time in their names: only regular files
/// named as `new_name` names them (or a part of one), never a directory or a link (#902).
/// Returns how many.
pub fn prune(dir: &Path, now: DateTime<Utc>) -> usize {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            if e.kind() != ErrorKind::NotFound {
                eprintln!("agent-fleet: read {}: {e}", dir.display());
            }
            return 0;
        }
    };
    let old = entries.flatten().filter(|e| {
        let name = e.file_name();
        let name = name.to_str().unwrap_or_default();
        expired(part_of(name).unwrap_or(name), now) && e.file_type().is_ok_and(|t| t.is_file())
    });
    old.filter(|e| match std::fs::remove_file(e.path()) {
        Ok(()) => true,
        Err(err) => {
            eprintln!("agent-fleet: remove {}: {err}", e.path().display());
            false
        }
    })
    .count()
}

/// `path` as a terminal pastes a dropped file: a backslash before anything a shell or a coding
/// program would split or read.
pub fn dropped(path: &Path) -> String {
    let mut out = String::new();
    for c in path.to_string_lossy().chars() {
        if c.is_ascii() && !c.is_ascii_alphanumeric() && !"/._-".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// How long `read` and a brief wait for all of a text's files.
const NOW_LIMIT: Duration = Duration::from_secs(60);

/// `text` with its files brought to `dir` now and named there; `false` if one is still to come.
pub async fn localized(
    client: &Client,
    dir: &Path,
    text: &str,
    fs: FsReader,
    now: DateTime<Utc>,
) -> (String, bool) {
    let mut lost: Vec<(String, &'static str)> = Vec::new();
    let mut waits = false;
    for f in found(text) {
        let brought = tokio::time::timeout(NOW_LIMIT, bring(client, dir, f.file, fs, now)).await;
        match brought.unwrap_or_else(|_| Err(Miss::Later("the hub did not answer".into()))) {
            Ok(()) => {}
            Err(Miss::Gone(why)) => lost.push((f.file.into(), why)),
            Err(Miss::Later(why)) => {
                eprintln!("agent-fleet: {}: {why}", f.file);
                waits = true;
            }
        }
    }
    let text = swap(text, |f| {
        let why = lost.iter().find(|(file, _)| file == f.file).map(|l| l.1);
        said(dir, f, why, now)
    });
    (text, !waits)
}

/// `text` with the files it names said as they are on this machine, bringing nothing.
pub fn named(dir: &Path, text: &str, now: DateTime<Utc>) -> String {
    swap(text, |f| said(dir, f, None, now))
}

/// The unread tells of `me` that name a file, by id.
fn mail_with_files(state: &State, me: &str, now: DateTime<Utc>) -> Vec<(String, String)> {
    state
        .unread_for(me, now)
        .into_iter()
        .filter(|(_, m)| !found(&m.text).is_empty())
        .map(|(id, m)| (id.clone(), m.text.clone()))
        .collect()
}

/// As `localize_mail`, bringing nothing: the tells whose files are all here (or too old to come)
/// are named, and the ids of the others are returned.
pub fn name_mail(dir: &Path, state: &mut State, me: &str, now: DateTime<Utc>) -> Vec<String> {
    let mut waiting = Vec::new();
    for (id, text) in mail_with_files(state, me, now) {
        if found(&text)
            .iter()
            .any(|f| !here(dir, f.file) && !expired(f.file, now))
        {
            waiting.push(id);
        } else if let Some(mail) = state.mail.get_mut(&id) {
            mail.msg.text = swap(&text, |f| said(dir, f, None, now));
        }
    }
    waiting
}

/// `me`'s unread tells with their files named on this machine. Returns the ids of the tells whose
/// files are still to come: they are not to be marked read, so their ring brings the path.
pub async fn localize_mail(
    client: &Client,
    dir: &Path,
    state: &mut State,
    me: &str,
    fs: FsReader,
    now: DateTime<Utc>,
) -> Vec<String> {
    let mut waiting = Vec::new();
    for (id, text) in mail_with_files(state, me, now) {
        let (text, whole) = localized(client, dir, &text, fs, now).await;
        if let Some(mail) = state.mail.get_mut(&id) {
            mail.msg.text = text;
        }
        if !whole {
            waiting.push(id);
        }
    }
    waiting
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

    #[test]
    fn a_kind_is_read_off_the_bytes() {
        assert_eq!(kind(b"\x89PNG\r\n\x1a\n...."), Some("png"));
        assert_eq!(kind(b"<svg onload=x()>"), Some("txt"));
        assert_eq!(kind("é text\n".as_bytes()), Some("txt"));
        assert_eq!(kind(b"a\0b"), None);
        assert_eq!(kind(b"\xff\xfe\x00"), None);
        assert_eq!(kind(b""), None);
    }

    #[test]
    fn only_the_exact_form_is_a_file() {
        assert!(made(&format!("{ID}.png")).is_some());
        for bad in [
            format!("{ID}.svg"),
            format!("{}.png", ID.to_lowercase()),
            format!("../{ID}.png"),
            format!("{ID}.png.part"),
            "x.png".into(),
        ] {
            assert_eq!(made(&bad), None, "{bad}");
        }
        for plain in [
            "[file \"a\" af:../../etc/passwd]".to_string(),
            format!("[file \"a\" af:{ID}.sh]"),
            format!("[file \"a\"] af:{ID}.png]"),
            format!("[file \"a\" af:{ID}.png and more]"),
            format!("[file \"a\" af:{ID}.png at /x\n]"),
            "[file \"".into(),
        ] {
            assert_eq!(found(&plain), [], "{plain}");
        }
    }

    #[test]
    fn a_name_cannot_break_out_of_its_line() {
        assert_eq!(
            clean_name("a\"]\n[b\u{202e}.png"),
            "a__[b.png".replace('[', "_")
        );
        assert_eq!(clean_name("\n"), "file");
        assert_eq!(clean_name(&"x".repeat(500)).len(), MAX_NAME);
    }

    #[test]
    fn a_swapped_text_is_swapped_again_for_the_next_reader() {
        let file = format!("{ID}.png");
        let dir = tempfile::tempdir().unwrap();
        let now = made(&file).unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b b");
        write_private(&a, &file, b"x").unwrap();
        write_private(&b, &file, b"x").unwrap();
        let sent = format!("see {} now", marker("shot", &file));
        let on_a = swap(&sent, |f| said(&a, f, None, now));
        assert!(on_a.contains(&format!("af:{file} at {}", a.join(&file).display())));
        let quoted = format!("the operator says: {on_a}");
        let on_b = swap(&quoted, |f| said(&b, f, None, now));
        assert!(
            on_b.contains(&b.join(&file).display().to_string()),
            "{on_b}"
        );
        assert!(
            !on_b.contains(&a.join(&file).display().to_string()),
            "{on_b}"
        );
    }

    #[test]
    fn a_missing_file_is_never_given_a_path() {
        let file = format!("{ID}.png");
        let dir = tempfile::tempdir().unwrap();
        let text = marker("shot", &file);
        let now = made(&file).unwrap();
        let one = |at, lost| swap(&text, |f| said(dir.path(), f, lost, at));
        for said in [
            one(now, None),
            one(now, Some("the hub no longer has it")),
            one(now + KEEP + chrono::Duration::hours(1), None),
        ] {
            assert!(!said.contains(dir.path().to_str().unwrap()), "{said}");
        }
    }

    #[test]
    fn prune_takes_only_old_files_it_named() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("received");
        let old = format!("{ID}.png");
        let fresh = new_name("txt");
        write_private(&root, &old, b"x").unwrap();
        write_private(&root, &fresh, b"x").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&root), mode(&root.join(&old))), (0o700, 0o600));
        std::fs::write(root.join(format!("{ID}.txt.12.0.part")), "x").unwrap();
        std::fs::write(root.join(format!("{ID}.txt.mine.part")), "x").unwrap();
        std::fs::write(root.join("notes.txt"), "x").unwrap();
        std::fs::create_dir(root.join(format!("{ID}.jpg"))).unwrap();
        std::fs::write(dir.path().join("kept"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("kept"), root.join(format!("{ID}.gif")))
            .unwrap();
        assert_eq!(prune(&root, Utc::now()), 2);
        assert!(here(&root, &fresh) && root.join("notes.txt").exists());
        assert!(root.join(format!("{ID}.jpg")).is_dir() && dir.path().join("kept").exists());
        assert!(!root.join(&old).exists());
    }

    #[test]
    fn two_writes_of_one_file_leave_it_whole_and_no_part() {
        let dir = tempfile::tempdir().unwrap();
        let file = format!("{ID}.txt");
        let bytes = vec![b'a'; 1 << 20];
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| write_private(dir.path(), &file, &bytes).unwrap());
            }
        });
        assert_eq!(std::fs::read(dir.path().join(&file)).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_dropped_path_is_escaped() {
        assert_eq!(
            dropped(Path::new("/a/Application Support/x(1).png")),
            "/a/Application\\ Support/x\\(1\\).png"
        );
    }
}
