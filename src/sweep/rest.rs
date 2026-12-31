//! #3152: the rest of a `/tmp` removal that stopped half way. A name is no proof (#3132), so a
//! rest is taken only as a part of what was proven: the folder itself (device, inode, birth time,
//! `gone`'s `going` line) and every entry under it in the list written before the last proof, after
//! which `gone`'s `deleting` line says the delete began. Anything else in it keeps all of it.

use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Prober;

/// The lists, one file a removal under way, in the data dir.
const DIR: &str = "removing";

/// What one list and all of them may take. Over it no list is written, and a rest stays.
#[derive(Clone, Copy)]
pub(super) struct Bounds {
    entries: usize,
    bytes: usize,
    all: u64,
}

pub(super) const BOUNDS: Bounds = Bounds {
    entries: 200_000,
    bytes: 24_000_000,
    all: 64_000_000,
};

/// What tells a folder from every other that had or gets its name: an inode alone is used anew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Folder {
    dev: u64,
    ino: u64,
    /// Nanoseconds since 1970.
    born: u64,
}

impl Folder {
    /// `None` for what is no folder itself, and where the system gives no birth time.
    pub(super) fn at(path: &Path) -> Option<Folder> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        let born = meta.created().ok()?.duration_since(std::time::UNIX_EPOCH);
        meta.is_dir().then_some(Folder {
            dev: meta.dev(),
            ino: meta.ino(),
            born: born.ok()?.as_nanos().try_into().ok()?,
        })
    }
}

/// One entry as the list has it. A folder by its inode: deleting from it changes its times. All
/// else by inode and change time, so a file written, renamed or newly made under a used inode
/// differs.
fn line(at: &Path, meta: &std::fs::Metadata) -> Vec<u8> {
    let changed = match meta.is_dir() {
        true => "-".to_string(),
        false => format!("{}.{:09}", meta.ctime(), meta.ctime_nsec()),
    };
    let mut line = format!("{} {changed}\t", meta.ino()).into_bytes();
    line.extend_from_slice(at.as_os_str().as_bytes());
    line
}

/// Calls `each` with the line of every entry under `top`. No link is followed; an entry on another
/// device than `dev` is an error, as an inode says nothing there.
fn walk(
    top: &Path,
    dev: u64,
    each: &mut dyn FnMut(Vec<u8>) -> Result<(), String>,
) -> Result<(), String> {
    let mut dirs = vec![top.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let said = |e: std::io::Error| format!("{}: {e}", dir.display());
        for entry in std::fs::read_dir(&dir).map_err(said)? {
            let path = entry.map_err(said)?.path();
            let meta = std::fs::symlink_metadata(&path).map_err(said)?;
            let at = path.strip_prefix(top).map_err(|e| e.to_string())?;
            if meta.dev() != dev {
                return Err(format!("{} is on another device", at.display()));
            }
            each(line(at, &meta))?;
            if meta.is_dir() {
                dirs.push(path);
            }
        }
    }
    Ok(())
}

/// Whether every entry under `top` is in `list`. The one question before the delete and before
/// each retry of it.
fn covers(list: &HashSet<Vec<u8>>, top: &Path, dev: u64) -> Result<(), String> {
    walk(top, dev, &mut |line| match list.contains(&line) {
        true => Ok(()),
        false => {
            let at = line.splitn(2, |b| *b == b'\t').nth(1).unwrap_or_default();
            let at = String::from_utf8_lossy(at).into_owned();
            Err(format!("{at} was not there so when its removal began"))
        }
    })
}

fn header(id: &str, dev: u64, entries: usize) -> String {
    format!("agent-fleet removing 1 {id} {dev} {entries}\n")
}

/// Writes the list of `top`, the folder `folder` is, under `id`; on disk when it returns `Ok`.
pub(super) fn write(
    data_dir: &Path,
    id: &str,
    folder: Folder,
    top: &Path,
    bounds: Bounds,
) -> Result<(), String> {
    if Folder::at(top) != Some(folder) {
        return Err("the folder moved aside is not the one that was proven".into());
    }
    let mut body = Vec::new();
    let mut entries = 0;
    walk(top, folder.dev, &mut |line| {
        entries += 1;
        body.extend(line);
        body.push(0);
        if entries > bounds.entries || body.len() > bounds.bytes {
            return Err("it has more in it than a list holds".into());
        }
        Ok(())
    })?;
    let dir = data_dir.join(DIR);
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(failed(e)),
        _ => {}
    }
    let held: u64 = std::fs::read_dir(&dir)
        .map_err(failed)?
        .filter_map(|e| e.ok()?.metadata().ok())
        .map(|m| m.len())
        .sum();
    if held + body.len() as u64 > bounds.all {
        return Err("the lists take all they may".into());
    }
    let mut f = std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(id))
        .map_err(failed)?;
    f.write_all(header(id, folder.dev, entries).as_bytes())
        .and_then(|()| f.write_all(&body))
        .and_then(|()| f.sync_all())
        .and_then(|()| std::fs::File::open(&dir)?.sync_all())
        .and_then(|()| std::fs::File::open(data_dir)?.sync_all())
        .map_err(failed)
}

/// What the file at `path` holds, when it is a file of this user's that nobody else may write.
fn own(path: &Path) -> Option<Vec<u8>> {
    let mut f = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let meta = f.metadata().ok()?;
    // SAFETY: no arguments, never fails.
    let me = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != me || meta.mode() & 0o022 != 0 {
        return None;
    }
    let mut out = Vec::new();
    f.read_to_end(&mut out).ok()?;
    Some(out)
}

/// The list of `id` for a folder on `dev`, when it is whole.
fn read(data_dir: &Path, id: &str, dev: u64) -> Option<HashSet<Vec<u8>>> {
    let text = own(&data_dir.join(DIR).join(id))?;
    let end = text.iter().position(|b| *b == b'\n')? + 1;
    let (head, body) = text.split_at(end);
    let mut lines: Vec<&[u8]> = body.split(|b| *b == 0).collect();
    // A whole list ends with the end of its last line.
    if !lines.pop()?.is_empty() || head != header(id, dev, lines.len()).as_bytes() {
        return None;
    }
    Some(lines.into_iter().map(<[u8]>::to_vec).collect())
}

pub(super) fn drop_list(data_dir: &Path, id: &str) {
    let _ = std::fs::remove_file(data_dir.join(DIR).join(id));
}

/// A removal that began to delete and has no end.
#[derive(Debug)]
pub(super) struct Rest {
    pub(super) id: String,
    /// The name the folder had.
    pub(super) path: PathBuf,
    /// Where it lies now.
    pub(super) aside: PathBuf,
    folder: Folder,
}

/// The rests the file of `gone` proves. Read strictly: one line nobody can read, or a file others
/// may write, proves none; lines of one removal that do not fit together prove not that one.
pub(super) fn open(data_dir: &Path) -> Vec<Rest> {
    #[derive(Deserialize)]
    struct Line {
        id: String,
        path: PathBuf,
        state: String,
        aside: Option<PathBuf>,
        folder: Option<Folder>,
    }
    let Some(text) = own(&data_dir.join(super::gone::FILE)) else {
        return Vec::new();
    };
    let Some(text) = text.strip_suffix(b"\n") else {
        return Vec::new();
    };
    let mut removals: HashMap<String, Vec<Line>> = HashMap::new();
    for line in text.split(|b| *b == b'\n') {
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            return Vec::new();
        };
        removals.entry(line.id.clone()).or_default().push(line);
    }
    let rest = |(id, lines): (String, Vec<Line>)| {
        let [going, deleting, after @ ..] = lines.as_slice() else {
            return None;
        };
        let fits = going.state == "going"
            && deleting.state == "deleting"
            && after.iter().all(|l| l.state == "partly")
            && lines.iter().all(|l| l.path == going.path);
        let aside = going.aside.clone()?;
        (fits && Some(&aside) == crate::cache::aside(&going.path).as_ref()).then_some(Rest {
            id,
            path: going.path.clone(),
            aside,
            folder: going.folder?,
        })
    };
    removals.into_iter().filter_map(rest).collect()
}

impl Rest {
    /// Whether the folder under the aside name is the one that was being deleted.
    pub(super) fn is_there(&self) -> bool {
        Folder::at(&self.aside) == Some(self.folder)
    }

    /// The list of this rest, when the folder holds nothing beside it.
    fn listed(&self, data_dir: &Path) -> Result<(), String> {
        let list = read(data_dir, &self.id, self.folder.dev)
            .ok_or("the list of what was in it cannot be read")?;
        covers(&list, &self.aside, self.folder.dev)
    }

    /// Deletes the rest. `Ok(false)`: a process holds it.
    pub(super) async fn delete(&self, data_dir: &Path, probe: Prober) -> Result<bool, String> {
        self.listed(data_dir)?;
        if !probe(&self.aside).await?.holders.is_empty() {
            return Ok(false);
        }
        // Again: the probe takes time.
        if !self.is_there() {
            return Err("the folder was swapped while it was being looked at".into());
        }
        self.listed(data_dir)?;
        crate::tmpdir::remove(&self.aside)
            .map(|()| true)
            .map_err(|e| format!("remove {}: {e}", self.aside.display()))
    }
}

/// Whether the list `id` covers `top` now: asked before the `deleting` line is written.
pub(super) fn still_covered(data_dir: &Path, id: &str, folder: Folder, top: &Path) -> bool {
    Folder::at(top) == Some(folder)
        && read(data_dir, id, folder.dev).is_some_and(|l| covers(&l, top, folder.dev).is_ok())
}

/// Drops each list that no rest on disk needs.
pub(super) fn tidy(data_dir: &Path) {
    let needed: HashSet<String> = open(data_dir)
        .into_iter()
        .filter(Rest::is_there)
        .map(|r| r.id)
        .collect();
    for e in std::fs::read_dir(data_dir.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
    {
        if !e.file_name().to_str().is_some_and(|n| needed.contains(n)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder_of(files: usize) -> (tempfile::TempDir, PathBuf, PathBuf, Folder) {
        let tmp = tempfile::tempdir().unwrap();
        let (top, data) = (tmp.path().join("top"), tmp.path().join("data"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(top.join("d")).unwrap();
        for n in 0..files {
            std::fs::write(top.join(format!("d/{n}")), "").unwrap();
        }
        let folder = Folder::at(&top).unwrap();
        (tmp, top, data, folder)
    }

    #[test]
    fn an_entry_on_another_device_is_not_covered() {
        let (_tmp, top, data, folder) = folder_of(1);
        write(&data, "a", folder, &top, BOUNDS).unwrap();
        let list = read(&data, "a", folder.dev).unwrap();
        covers(&list, &top, folder.dev).unwrap();
        let e = covers(&list, &top, folder.dev + 1).unwrap_err();
        assert!(e.contains("another device"), "{e}");
        assert!(read(&data, "a", folder.dev + 1).is_none());
    }

    #[test]
    fn over_a_bound_no_list_is_written() {
        let (_tmp, top, data, folder) = folder_of(2);
        for (entries, bytes, all) in [(2, 1000, 1000), (3, 10, 1000), (3, 1000, 10)] {
            let bounds = Bounds {
                entries,
                bytes,
                all,
            };
            assert!(write(&data, "a", folder, &top, bounds).is_err());
            assert!(read(&data, "a", folder.dev).is_none());
        }
        write(&data, "a", folder, &top, BOUNDS).unwrap();
    }

    /// `cargo test -- --ignored a_list_of_100_000 --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn a_list_of_100_000_entries_costs() {
        let (_tmp, top, data, folder) = folder_of(100_000 - 1);
        let t = std::time::Instant::now();
        write(&data, "a", folder, &top, BOUNDS).unwrap();
        let wrote = t.elapsed();
        let t = std::time::Instant::now();
        let list = read(&data, "a", folder.dev).unwrap();
        covers(&list, &top, folder.dev).unwrap();
        let bytes = std::fs::metadata(data.join(DIR).join("a")).unwrap().len();
        eprintln!(
            "MEASURED write {wrote:?}, read and look {:?}, {bytes} bytes",
            t.elapsed()
        );
    }
}
