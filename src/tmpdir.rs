//! Per-agent scratch dir, outside any checkout: `<cache dir>/agent-fleet/tmp/<session>/<name>`,
//! exported as TMPDIR/TMP/TEMP into the agent's pane at spawn. The host removes it when the pane
//! closes or the spawn fails; doctor sizes it.
//! Outside the worktree so a tool that walks the repository never meets the agent's mktemps.

pub mod repos;

use crate::scratch_files::Keeping;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use std::ffi::{CStr, CString, OsStr};
use std::io::Write as _;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Where every agent's scratch dir on this machine lives: the platform cache dir's
/// `agent-fleet/tmp` (`~/.cache/agent-fleet/tmp` on Linux). `None` without a home directory.
pub fn base() -> Option<PathBuf> {
    if cfg!(test) {
        // A test's spawn or retire never makes or removes a real agent's scratch.
        // Per test thread: parallel tests use the same agent ids.
        let t = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        let base =
            std::env::temp_dir().join(format!("agent-fleet-test-{}-{t}", std::process::id()));
        #[cfg(test)]
        remove_with_thread(&base);
        return Some(base);
    }
    KEPT.get().cloned().or_else(cache_base)
}

/// A test's `base` goes with its thread: at the end of the test, also after a failed assertion.
#[cfg(test)]
fn remove_with_thread(base: &Path) {
    struct Gone(PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            // No panic here: in a thread's last destructors it would abort the test binary.
            let _ = remove(&self.0);
        }
    }
    thread_local!(static BASE: std::cell::OnceCell<Gone> = const { std::cell::OnceCell::new() });
    BASE.with(|b| {
        b.get_or_init(|| Gone(base.to_path_buf()));
    });
}

static KEPT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// From now on this process's `base` is inside `data_dir` (a scratch host, #1559).
pub fn keep_inside(data_dir: &std::path::Path) {
    let _ = KEPT.set(data_dir.join("tmp"));
}

/// The home directory of the user this program runs as.
pub(crate) fn home() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
}

/// The user config folder of agent-fleet: `AGENT_FLEET_CONFIG_DIR` outright, else the platform's.
pub(crate) fn config_dir() -> Option<PathBuf> {
    match std::env::var_os("AGENT_FLEET_CONFIG_DIR") {
        Some(d) => Some(PathBuf::from(d)),
        None => directories::ProjectDirs::from("", "", "agent-fleet")
            .map(|p| p.config_dir().to_path_buf()),
    }
}

/// The folder above the config folders of all instances. `None` with `AGENT_FLEET_CONFIG_DIR`,
/// which is one instance's own and says nothing of any other.
pub(crate) fn config_base() -> Option<PathBuf> {
    match std::env::var_os("AGENT_FLEET_CONFIG_DIR") {
        Some(_) => None,
        None => config_dir(),
    }
}

/// `p` with a leading `~/` as the home directory; as it is without one.
pub(crate) fn expand(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), home()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

/// The real scratch root, also under `cfg(test)`.
pub fn cache_base() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|b| b.cache_dir().join("agent-fleet").join("tmp"))
}

/// The scratch dir of `agent` (`agent:<host>/<session>/<name>`) under `base`: `base/<session>/<name>`.
/// `None` for an id without all three parts, or a session or name that would leave `base`.
pub fn dir_in(base: &Path, agent: &str) -> Option<PathBuf> {
    let mut it = agent.rsplit('/');
    let (name, session) = (it.next()?, it.next()?);
    it.next()?;
    let ok = |s: &str| !s.is_empty() && s != "." && s != "..";
    (ok(name) && ok(session)).then(|| base.join(session).join(name))
}

/// `dir_in` under `base()`.
pub fn dir(agent: &str) -> Option<PathBuf> {
    dir_in(&base()?, agent)
}

/// The agent's own folder of links to programs, first on the `PATH` of its pane.
pub(crate) fn bin(agent: &str) -> Option<PathBuf> {
    Some(dir(agent)?.join("bin"))
}

/// Shell line for the agent's pane: make `dir` and point TMPDIR/TMP/TEMP at it.
pub fn export_line(dir: &Path) -> String {
    let q = format!("'{}'", dir.display().to_string().replace('\'', r"'\''"));
    format!("mkdir -p {q} && export TMPDIR={q} TMP={q} TEMP={q}")
}

/// Removes `dir` and everything in it; a missing one is already removed. A folder inside that
/// this user locked (a tool's sandbox does) is given its owner's rights back and goes too (#2288).
/// Nothing mounted is entered, `dir` itself included (#2567): what is mounted stays, the folders
/// around it too, and the error names it. It goes once it is unmounted. A link goes as a link.
pub fn remove(dir: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_symlink() => std::fs::remove_file(dir),
        // SAFETY: no arguments, never fails.
        Ok(_) => remove_as(dir, unsafe { libc::geteuid() }),
    }
}

/// `remove`, changing the rights of `owner`'s folders only. The error names the folder that
/// stopped it.
fn remove_as(dir: &Path, owner: u32) -> std::io::Result<()> {
    remove_by(dir, owner, &crate::platform::mount_id)
}

/// The mount id of an open folder, as `platform::mount_id` answers.
type MountOf<'a> = &'a dyn Fn(BorrowedFd<'_>) -> Option<u64>;

/// The device and, where the system says, the mount of an open folder.
type Place = (u64, Option<u64>);

fn place(fd: BorrowedFd<'_>, mount: MountOf<'_>) -> rustix::io::Result<(rustix::fs::Stat, Place)> {
    let stat = rustix::fs::fstat(fd)?;
    // The device's type differs between platforms.
    #[allow(clippy::unnecessary_cast)]
    let dev = stat.st_dev as u64;
    Ok((stat, (dev, mount(fd))))
}

/// Another device, or another mount where both are known.
fn mounted(above: Place, here: Place) -> bool {
    above.0 != here.0 || above.1.zip(here.1).is_some_and(|(a, h)| a != h)
}

fn remove_by(dir: &Path, owner: u32, mount: MountOf<'_>) -> std::io::Result<()> {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let parent = rustix::fs::open(parent, flags, Mode::empty())?;
    let (_, above) = place(parent.as_fd(), mount)?;
    let name = CString::new(name.as_bytes())?;
    clear(parent.as_fd(), &name, dir, above, owner, mount)
}

/// What went meanwhile needs no removing.
fn or_gone(done: rustix::io::Result<()>) -> rustix::io::Result<()> {
    match done {
        Err(rustix::io::Errno::NOENT) => Ok(()),
        r => r,
    }
}

/// Removes the folder `name` of the open folder `parent`, at `path`. Everything is done on open
/// folders and follows no link, so nothing outside is reached whatever is swapped meanwhile.
/// `above` is where the parent is: no mount is entered.
fn clear(
    parent: BorrowedFd<'_>,
    name: &CStr,
    path: &Path,
    above: Place,
    owner: u32,
    mount: MountOf<'_>,
) -> std::io::Result<()> {
    let at = |e: std::io::Error| std::io::Error::new(e.kind(), format!("{}: {e}", path.display()));
    let os = |e: rustix::io::Errno| at(e.into());
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let open = || rustix::fs::openat(parent, name, flags, Mode::empty());
    let fd = match open() {
        Err(rustix::io::Errno::ACCESS) => {
            crate::platform::open_to_owner(parent, name, owner).map_err(at)?;
            open()
        }
        r => r,
    };
    let fd = match fd {
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        r => r.map_err(os)?,
    };
    let (stat, here) = place(fd.as_fd(), mount).map_err(os)?;
    if mounted(above, here) {
        return Err(at(std::io::Error::other(
            "another filesystem is mounted here",
        )));
    }
    if stat.st_uid == owner && stat.st_mode & 0o700 != 0o700 {
        let mode = Mode::from_raw_mode(stat.st_mode & 0o7777 | 0o700);
        rustix::fs::fchmod(&fd, mode).map_err(os)?;
    }
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::read_from(&fd).map_err(os)? {
        let entry = entry.map_err(os)?;
        if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
            names.push(entry.file_name().to_owned());
        }
    }
    // What can go goes, past a folder that cannot.
    let mut done = Ok(());
    for n in names {
        let child = match rustix::fs::statat(&fd, &n, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(c) if FileType::from_raw_mode(c.st_mode).is_dir() => {
                let child = path.join(OsStr::from_bytes(n.to_bytes()));
                clear(fd.as_fd(), &n, &child, here, owner, mount)
            }
            Ok(_) => or_gone(rustix::fs::unlinkat(&fd, &n, AtFlags::empty())).map_err(os),
            Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(e) => Err(os(e)),
        };
        done = done.and(child);
    }
    done?;
    or_gone(rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR)).map_err(os)
}

/// Why a scratch folder stays whole, if it does: a person's `keep`, or what cannot be read,
/// which may hold one.
fn whole(keep: Keeping) -> Option<&'static str> {
    match keep {
        Keeping::There => Some("it holds a `keep`"),
        Keeping::NotKnown => Some("not all of it can be looked into for a `keep`"),
        Keeping::No => None,
    }
}

/// `remove`, a failure logged: the caller's step (a retire, a closed pane, a failed spawn) is
/// done regardless. A folder with a `keep` stays whole (#3235).
pub fn remove_logged(dir: &Path) {
    // A link or a missing folder holds none.
    if std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        // Below a locked folder nothing is seen.
        repos::open_all(dir);
        if let Some(why) = whole(crate::scratch_files::keep_of(dir)) {
            eprintln!(
                "agent-fleet: scratch dir {} kept whole: {why}",
                dir.display()
            );
            return;
        }
    }
    match repos::set_aside(
        dir,
        &repos::temp_roots(dir.ancestors().nth(2).unwrap_or(dir)),
    ) {
        Ok(None) => {
            if let Err(e) = remove(dir) {
                eprintln!("agent-fleet: scratch dir {}: {e}", dir.display());
            }
        }
        Ok(Some(held)) => eprintln!(
            "agent-fleet: scratch dir {} holds a repository: moved to {}",
            dir.display(),
            held.display()
        ),
        // Unmoved, it stays: the leftover list names it.
        Err(e) => eprintln!("agent-fleet: scratch dir {} kept: {e}", dir.display()),
    }
}

/// In a scratch dir: the tree a retire that closed the agent's pane still has to remove.
const HOLD: &str = ".retire-hold";

/// Written before a retire closes `agent`'s pane: the scratch outlives the close until that
/// retire removes `tree` (#1444). An error means the scratch is not held, so the caller closes
/// nothing (#1482). Renamed into place: a failed write leaves no part of a path behind.
/// Without a scratch dir there is nothing to hold.
pub fn hold(agent: &str, tree: &str) -> Result<(), String> {
    let Some(d) = dir(agent) else { return Ok(()) };
    let write = || {
        if !d.try_exists()? {
            return Ok(());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&d)?;
        tmp.write_all(tree.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(d.join(HOLD))?;
        std::fs::File::open(&d)?.sync_all()
    };
    write().map_err(|e: std::io::Error| format!("scratch dir {} not held: {e}", d.display()))
}

/// Whether a retire that did not finish keeps `dir`: its hold names a tree still on disk. A
/// hold that cannot be read, or reads back empty, keeps it too.
pub fn held(dir: &Path) -> bool {
    held_over(dir, std::iter::empty())
}

/// `held`, with the trees the log names for the dir's agent. An empty hold (a full disk left
/// one, #1482) says no tree: it keeps `dir` until every named one is gone, and for good when
/// none is named.
pub fn held_over<'a>(dir: &Path, named: impl Iterator<Item = &'a str>) -> bool {
    let there = |t: &str| Path::new(t).try_exists().unwrap_or(true);
    match std::fs::read_to_string(dir.join(HOLD)) {
        Ok(tree) if tree.is_empty() => {
            let named: Vec<_> = named.collect();
            named.is_empty() || named.into_iter().any(there)
        }
        Ok(tree) => there(&tree),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// A new agent under the name takes the dir: an older retire has no more say over it.
pub fn release(agent: &str) {
    if let Some(d) = dir(agent)
        && let Err(e) = std::fs::remove_file(d.join(HOLD))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!(
            "agent-fleet: scratch dir {}: hold not released: {e}",
            d.display()
        );
    }
}

/// Whether `agent`'s scratch is held for the removal of `tree`. Asked by the retire that
/// removed `agent`'s tree, so an empty hold is that tree's.
pub fn holds(agent: &str, tree: &str) -> bool {
    dir(agent).is_some_and(|d| {
        std::fs::read_to_string(d.join(HOLD)).is_ok_and(|t| t.is_empty() || t == tree)
    })
}

/// The retire that held `agent`'s scratch removed `tree`: the scratch goes now. Without that
/// hold (none written, or a newer spawn released it) nothing is touched.
pub fn retired_tree(agent: &str, tree: &str) {
    if holds(agent, tree)
        && let Some(d) = dir(agent)
    {
        remove_logged(&d);
    }
}

/// Bytes under `d` (files only, symlinks not followed); 0 when it is missing or unreadable.
pub fn size(d: &Path) -> u64 {
    size_known(d).0
}

/// `size`, and whether every directory and file under `d` was read: false means the bytes are a
/// lower bound (a missing `d` is read: 0 bytes).
pub fn size_known(d: &Path) -> (u64, bool) {
    let rd = match std::fs::read_dir(d) {
        Ok(rd) => rd,
        Err(e) => return (0, e.kind() == std::io::ErrorKind::NotFound),
    };
    rd.map(|e| {
        let Ok(e) = e else { return (0, false) };
        match e.file_type() {
            Ok(t) if t.is_dir() => size_known(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or((0, false), |m| (m.len(), true)),
            Ok(_) => (0, true),
            Err(_) => (0, false),
        }
    })
    .fold((0, true), |(b, ok), (x, k)| (b + x, ok && k))
}

/// The size of a tree that is about to be removed (#1343).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    /// As `size` counts it: every file's length, every link of it. What a kept tree holds.
    pub held: u64,
    /// File lengths that removing the tree frees: each file once, and none that a hard link
    /// outside the tree still holds (a package cache's).
    pub freed: u64,
    /// The same in disk blocks, directories and links included: `du`'s number less the shared.
    pub disk: u64,
    /// False when something under the tree could not be read: the numbers are lower bounds.
    pub exact: bool,
    /// `platform::frees_its_blocks` of the tree.
    pub own_blocks: bool,
    /// Of `freed` and `disk`, what is under a cargo target dir.
    pub built: Part,
    /// Of `freed` and `disk`, what is under a `node_modules` or a Python virtualenv.
    pub packages: Part,
}

/// A part of `Sizes`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Part {
    pub freed: u64,
    pub disk: u64,
}

#[derive(Clone, Copy)]
enum Within {
    Other,
    Built,
    Packages,
}

/// A file with more than one link: the links seen under the tree, all of them, and what it holds.
struct Linked {
    seen: u64,
    links: u64,
    len: u64,
    blocks: u64,
    at: Within,
}

impl Sizes {
    /// Of `disk`, what comes free for sure: all of it, or nothing (#2102).
    pub fn measured(&self) -> u64 {
        if self.exact && self.own_blocks {
            self.disk
        } else {
            0
        }
    }

    fn count(&mut self, within: Within, freed: u64, disk: u64) {
        self.freed += freed;
        self.disk += disk;
        let part = match within {
            Within::Other => return,
            Within::Built => &mut self.built,
            Within::Packages => &mut self.packages,
        };
        part.freed += freed;
        part.disk += disk;
    }
}

/// What a directory is by the mark its tool leaves; its name alone proves nothing for `target`.
fn within(dir: &Path) -> Within {
    match dir.file_name().and_then(|n| n.to_str()) {
        Some("node_modules") => Within::Packages,
        Some("target") if dir.join("CACHEDIR.TAG").is_file() => Within::Built,
        _ if dir.join("pyvenv.cfg").is_file() => Within::Packages,
        _ => Within::Other,
    }
}

/// `Sizes` of `d`, symlinks not followed; a missing `d` is read and holds nothing.
pub fn sizes(d: &Path) -> Sizes {
    let mut out = Sizes {
        exact: true,
        own_blocks: crate::platform::frees_its_blocks(d),
        ..Sizes::default()
    };
    // Files with more than one link: (links seen under `d`, all links, length, blocks, where).
    let mut linked: std::collections::HashMap<(u64, u64), Linked> = Default::default();
    let mut todo = vec![(d.to_path_buf(), Within::Other)];
    while let Some((p, mut at)) = todo.pop() {
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) => {
                out.exact &= p == d && e.kind() == std::io::ErrorKind::NotFound;
                continue;
            }
        };
        let blocks = meta.blocks() * 512;
        if meta.is_dir() {
            if matches!(at, Within::Other) {
                at = within(&p);
            }
            out.count(at, 0, blocks);
            match std::fs::read_dir(&p) {
                Ok(rd) => {
                    for e in rd {
                        match e {
                            Ok(e) => todo.push((e.path(), at)),
                            Err(_) => out.exact = false,
                        }
                    }
                }
                Err(_) => out.exact = false,
            }
            continue;
        }
        let len = if meta.is_file() { meta.len() } else { 0 };
        out.held += len;
        if meta.nlink() > 1 {
            linked
                .entry((meta.dev(), meta.ino()))
                .or_insert(Linked {
                    seen: 0,
                    links: meta.nlink(),
                    len,
                    blocks,
                    at,
                })
                .seen += 1;
        } else {
            out.count(at, len, blocks);
        }
    }
    for l in linked.into_values() {
        if l.seen >= l.links {
            out.count(l.at, l.len, l.blocks);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().mode() & 0o777
    }

    fn set(p: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A scratch dir with a folder of `mode` holding a file and a locked folder of its own.
    fn scratch_with_a_locked_folder(root: &Path, mode: u32) -> (PathBuf, PathBuf) {
        let dir = root.join("scratch");
        let locked = dir.join("a/locked");
        std::fs::create_dir_all(locked.join("deeper")).unwrap();
        std::fs::write(locked.join("file"), "x").unwrap();
        std::fs::write(locked.join("deeper/file"), "x").unwrap();
        set(&locked.join("deeper"), 0);
        set(&locked, mode);
        (dir, locked)
    }

    #[test]
    fn a_locked_folder_inside_goes_with_the_scratch_dir() {
        // No rights at all, and readable but not writable.
        for locked in [0o000, 0o500] {
            let t = tempfile::tempdir().unwrap();
            let (dir, _) = scratch_with_a_locked_folder(t.path(), locked);
            remove(&dir).unwrap();
            assert!(!dir.exists(), "{locked:o}");
        }
    }

    /// #2567: a mounted folder is not entered, whether it is inside or the dir itself. A test
    /// cannot mount, so the mount id is said for one folder.
    #[test]
    fn what_is_mounted_is_not_removed() {
        for root in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let dir = t.path().join("scratch");
            let mounted = if root { dir.clone() } else { dir.join("a/mnt") };
            std::fs::create_dir_all(&mounted).unwrap();
            std::fs::write(mounted.join("theirs"), "x").unwrap();
            std::fs::write(dir.join("a.txt"), "x").unwrap();
            let ino = std::fs::metadata(&mounted).unwrap().ino();
            let mount = |fd: BorrowedFd<'_>| {
                let here = rustix::fs::fstat(fd).ok()?.st_ino;
                Some(if here == ino { 2 } else { 1 })
            };
            let owner = std::fs::metadata(t.path()).unwrap().uid();
            let why = remove_by(&dir, owner, &mount).unwrap_err().to_string();
            assert!(why.contains("mounted here"), "{why}");
            assert!(why.contains(mounted.to_str().unwrap()), "{why}");
            assert!(mounted.join("theirs").exists(), "root: {root}");
        }
    }

    #[test]
    fn a_link_out_of_the_scratch_dir_goes_and_its_target_stays_as_it_is() {
        let t = tempfile::tempdir().unwrap();
        let (dir, _) = scratch_with_a_locked_folder(t.path(), 0);
        let outside = t.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("kept"), "x").unwrap();
        set(&outside, 0);
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("a/link")).unwrap();
        let done = remove(&dir);
        let kept_mode = mode(&outside);
        set(&outside, 0o700);
        done.unwrap();
        assert!(!dir.exists());
        assert_eq!(kept_mode, 0);
        assert_eq!(std::fs::read_to_string(outside.join("kept")).unwrap(), "x");
    }

    #[test]
    fn another_owners_folder_keeps_its_mode_and_is_named() {
        let t = tempfile::tempdir().unwrap();
        let (dir, locked) = scratch_with_a_locked_folder(t.path(), 0);
        // Every folder here is another's to someone who is not this user.
        let other = std::fs::metadata(t.path()).unwrap().uid() + 1;
        let why = remove_as(&dir, other).unwrap_err().to_string();
        let kept_mode = mode(&locked);
        set(&locked, 0o700);
        set(&locked.join("deeper"), 0o700);
        assert!(why.contains("a/locked"), "{why}");
        assert_eq!(kept_mode, 0);
    }

    /// #1343: a package cache's hard link keeps the file, so removing the tree frees none of it;
    /// a file linked twice inside the tree goes, and counts once.
    #[test]
    fn sizes_leaves_out_what_a_link_outside_the_tree_holds() {
        let root = tempfile::tempdir().unwrap();
        let (tree, cache) = (root.path().join("tree"), root.path().join("cache"));
        std::fs::create_dir_all(tree.join("venv")).unwrap();
        std::fs::create_dir(&cache).unwrap();
        std::fs::write(tree.join("own"), [1u8; 10_000]).unwrap();
        std::fs::hard_link(tree.join("own"), tree.join("venv/again")).unwrap();
        std::fs::write(cache.join("pkg"), [2u8; 70_000]).unwrap();
        std::fs::hard_link(cache.join("pkg"), tree.join("venv/pkg")).unwrap();
        let got = sizes(&tree);
        assert_eq!(got.held, size(&tree));
        assert_eq!(got.held, 90_000);
        assert_eq!(got.freed, 10_000);
        assert!(got.exact && (10_000..70_000).contains(&got.disk), "{got:?}");
        assert_eq!(
            sizes(&root.path().join("none")),
            Sizes {
                exact: true,
                ..Sizes::default()
            }
        );
    }
    use std::process::Command;

    #[test]
    fn sizes_names_what_is_build_output_and_what_is_packages() {
        let root = tempfile::tempdir().unwrap();
        let t = root.path();
        for (path, len) in [
            ("target/CACHEDIR.TAG", 1),
            ("target/debug/bin", 1_000),
            ("web/node_modules/a/i.js", 200),
            (".venv/pyvenv.cfg", 2),
            (".venv/lib/x.py", 30),
            // A directory only named like a build dir is the tree's own.
            ("src/target/mod.rs", 5_000),
        ] {
            let p = t.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![0u8; len]).unwrap();
        }
        let got = sizes(t);
        assert_eq!(got.built.freed, 1_001);
        assert_eq!(got.packages.freed, 232);
        assert_eq!(got.freed, 6_233);
        assert!(got.built.disk + got.packages.disk < got.disk, "{got:?}");
    }

    /// #1444: a held scratch is kept while its tree is there; a respawn under the name releases
    /// it, so the older retire's success leaves the new agent's scratch alone.
    #[test]
    fn a_hold_lasts_as_long_as_its_tree_and_a_respawn_releases_it() {
        let id = "agent:h/s/held";
        let scratch = dir(id).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let tree = tempfile::tempdir().unwrap();
        let wt = tree.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        let wt = wt.to_str().unwrap();
        assert!(!held(&scratch), "no retire: the close removes it");
        hold(id, wt).unwrap();
        assert!(held(&scratch));
        release(id);
        retired_tree(id, wt);
        assert!(scratch.exists(), "the new agent's scratch");
        hold(id, wt).unwrap();
        std::fs::remove_dir(wt).unwrap();
        assert!(!held(&scratch), "the tree is gone");
        retired_tree(id, wt);
        assert!(!scratch.exists());
    }

    /// #3235: a folder with a `keep`, also one below a locked folder, stays whole; a locked
    /// folder without one holds nothing back.
    #[test]
    fn a_keep_holds_the_whole_scratch_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let none = std::fs::Permissions::from_mode(0o0);
        let (kept, plain) = (
            dir("agent:h/s/keeps").unwrap(),
            dir("agent:h/s/none").unwrap(),
        );
        for d in [&kept, &plain] {
            std::fs::create_dir_all(d.join("claude-1/s/scratchpad")).unwrap();
            std::fs::write(d.join("f"), "x").unwrap();
        }
        std::fs::write(kept.join("claude-1/keep"), "").unwrap();
        std::fs::set_permissions(kept.join("claude-1"), none.clone()).unwrap();
        std::fs::create_dir(plain.join("shut")).unwrap();
        std::fs::set_permissions(plain.join("shut"), none).unwrap();
        remove_logged(&kept);
        remove_logged(&plain);
        assert!(kept.join("f").is_file() && kept.join("claude-1/keep").is_file());
        assert!(!plain.exists());
        remove(&kept).unwrap();
    }

    /// #3235: what cannot be read keeps the whole folder too.
    #[test]
    fn what_may_hold_a_keep_keeps_the_whole_folder() {
        assert!(whole(Keeping::There).is_some());
        assert!(whole(Keeping::NotKnown).is_some());
        assert_eq!(whole(Keeping::No), None);
    }

    /// #1482: an empty hold keeps the scratch until the trees the log names are gone, or the
    /// retire that removed the tree takes it.
    #[test]
    fn an_empty_hold_keeps_the_scratch() {
        let id = "agent:h/s/empty";
        let scratch = dir(id).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join(HOLD), "").unwrap();
        let tree = tempfile::tempdir().unwrap();
        let there = tree.path().to_str().unwrap();
        let gone = tree.path().join("gone");
        let gone = gone.to_str().unwrap();
        assert!(held(&scratch));
        assert!(held_over(&scratch, [gone, there].into_iter()));
        assert!(!held_over(&scratch, [gone].into_iter()));
        retired_tree(id, gone);
        assert!(!scratch.exists());
    }

    /// #1482: a hold that cannot be written is an error, and leaves nothing half written. A
    /// directory in the hold's place fails the rename.
    #[test]
    fn a_hold_that_cannot_be_written_says_so() {
        let id = "agent:h/s/unwritable";
        let scratch = dir(id).unwrap();
        std::fs::create_dir_all(scratch.join(HOLD)).unwrap();
        let e = hold(id, "/w").unwrap_err();
        assert!(e.contains("not held"), "{e}");
        assert!(held(&scratch));
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 1);
        remove(&scratch).unwrap();
        hold(id, "/w").unwrap();
        assert!(!scratch.exists(), "no scratch, nothing to hold");
    }

    fn git(d: &Path, a: &[&str]) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(d)
            .args(a)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap()
            .status
            .success()
    }

    #[test]
    fn an_unreadable_subdir_makes_the_size_a_lower_bound() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("a"), [0u8; 10]).unwrap();
        let sub = t.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("b"), [0u8; 5]).unwrap();
        assert_eq!(size_known(t.path()), (15, true));
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
        let got = size_known(t.path());
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        if std::fs::read_dir(&sub).is_err() {
            assert_eq!(got, (10, false));
        }
        assert_eq!(size_known(&t.path().join("missing")), (0, true));
    }

    #[test]
    fn the_dir_is_session_then_name_under_the_base_and_never_leaves_it() {
        let b = Path::new("/c/agent-fleet/tmp");
        assert_eq!(
            dir_in(b, "agent:h/proj/o-139"),
            Some(b.join("proj").join("o-139"))
        );
        for bad in [
            "o-139",
            "agent:h/o-139",
            "agent:h/s/",
            "agent:h/../x",
            "agent:h/s/..",
        ] {
            assert_eq!(dir_in(b, bad), None, "{bad}");
        }
    }

    #[test]
    fn the_base_is_the_cache_dir_not_a_checkout() {
        let b = cache_base().unwrap();
        assert!(b.ends_with("agent-fleet/tmp"), "{}", b.display());
        let home = directories::BaseDirs::new()
            .unwrap()
            .home_dir()
            .to_path_buf();
        assert!(b.starts_with(home), "{}", b.display());
    }

    #[test]
    fn export_line_points_all_three_vars_at_the_dir_and_quotes() {
        let l = export_line(Path::new("/c/it's/o-1"));
        for v in ["TMPDIR", "TMP", "TEMP"] {
            assert!(l.contains(&format!("{v}='/c/it'\\''s/o-1'")), "{l}");
        }
    }

    #[test]
    fn size_sums_nested_files_and_is_zero_when_missing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("a/b")).unwrap();
        std::fs::write(d.path().join("a/x"), [0u8; 10]).unwrap();
        std::fs::write(d.path().join("a/b/y"), [0u8; 5]).unwrap();
        assert_eq!(size(d.path()), 15);
        assert_eq!(size(&d.path().join("nope")), 0);
    }

    #[test]
    fn remove_takes_the_dir_and_its_files_and_a_missing_one_is_fine() {
        let d = tempfile::tempdir().unwrap();
        let s = d.path().join("s/o-1");
        std::fs::create_dir_all(s.join("deep")).unwrap();
        std::fs::write(s.join("deep/x"), "x").unwrap();
        remove(&s).unwrap();
        assert!(!s.exists());
        remove(&s).unwrap();
    }

    /// The agent's case end to end: a shell mktemp after the export line lands in the scratch
    /// dir, and the worktree it ran in shows nothing for git or a tree walk to see.
    #[test]
    fn the_export_line_makes_a_shell_mktemp_land_outside_the_worktree() {
        let d = tempfile::tempdir().unwrap();
        let wt = d.path().join("wt");
        std::fs::create_dir(&wt).unwrap();
        assert!(git(&wt, &["init", "-q"]));
        let scratch = dir_in(&d.path().join("cache"), "agent:h/s/o-1").unwrap();
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!(
                "{} && mktemp \"$TMPDIR/x.XXXXXX\"",
                export_line(&scratch)
            ))
            .current_dir(&wt)
            .env_remove("TMPDIR")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let made = String::from_utf8(out.stdout).unwrap();
        for p in made.lines() {
            assert!(Path::new(p).starts_with(&scratch), "{made}");
        }
        assert_eq!(
            std::fs::read_dir(&wt)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect::<Vec<_>>(),
            [".git"],
            "the worktree holds only its .git"
        );
    }
}
