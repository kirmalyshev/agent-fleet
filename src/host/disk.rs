//! The host's disk breakdown: the roots it measures (worktrees and declared caches, never the
//! rest of home), `dust` over them within one budget, and the split of cache use into each
//! agent's own dirs.

use super::*;

/// The expensive disk-use breakdown (`dust`, never du) is refreshed at most this often.
pub(super) const DUST_EVERY: Duration = Duration::from_secs(30 * 60);

/// One whole breakdown's budget (#248): roots it has not reached when this runs out keep the
/// size they last measured, and are tried first next time.
const DUST_TIMEOUT: Duration = Duration::from_secs(10);

/// The build and download caches every toolchain fills, relative to home (#248). With herdr's
/// worktrees and `IOS_CACHE_ROOTS` these are everything the breakdown measures: no other path
/// in home is ever opened, so no TCC folder or network volume can make macOS ask the user for
/// access.
const CACHE_ROOTS: [&str; 5] = [
    ".cache",
    ".npm",
    ".bun/install/cache",
    ".cargo/registry",
    "Library/Caches/agent-fleet",
];

/// The caches the `ios` check preset adds (`[checks] ios = true`, #255): Xcode's builds and
/// simulators, Maestro, Playwright's browsers and agents' headless Chrome profiles.
const IOS_CACHE_ROOTS: [&str; 5] = [
    ".maestro",
    "Library/Caches/ms-playwright",
    "Library/Developer/Xcode/DerivedData",
    "Library/Developer/CoreSimulator/Devices",
    "Library/Application Support/Google/Chrome-headless",
];

/// What one breakdown measures: each `<repo>/<name>` worktree under `worktrees` (or a worktree
/// made straight in it, which has its own `.git`), each served checkout's `.claude/worktrees`
/// (Claude Code's subagent worktrees), and the
/// `CACHE_ROOTS` present under `home`, with `IOS_CACHE_ROOTS` when `ios`. A symlink is never a
/// root (dust follows one handed to it), and nothing on a mount home is not on is (#240).
fn disk_roots(
    home: &Path,
    worktrees: &Path,
    checkouts: &[PathBuf],
    mounts: &HashSet<PathBuf>,
    ios: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let real_dir = |p: &Path| {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) && !foreign(p, home, mounts)
    };
    let dirs = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| real_dir(p))
            .collect()
    };
    let mut trees: Vec<PathBuf> = if real_dir(worktrees) {
        dirs(worktrees)
            .into_iter()
            .flat_map(|r| {
                if r.join(".git").exists() {
                    vec![r]
                } else {
                    dirs(&r)
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    trees.extend(
        checkouts
            .iter()
            .map(|c| c.join(".claude").join("worktrees"))
            .filter(|p| real_dir(p)),
    );
    trees.sort();
    let ios_roots: &[&str] = if ios { &IOS_CACHE_ROOTS } else { &[] };
    let mut caches: Vec<PathBuf> = CACHE_ROOTS
        .iter()
        .chain(ios_roots)
        .map(|c| home.join(c))
        .filter(|p| real_dir(p))
        .collect();
    caches.sort();
    (trees, caches)
}

/// `p` sits on a mount that `home` is not on: a network volume such as ~/OrbStack's NFS, or
/// any other disk. Decided from the mount table alone — a `stat` of the mount would itself be
/// the access macOS asks the user about (#240).
fn foreign(p: &Path, home: &Path, mounts: &HashSet<PathBuf>) -> bool {
    mounts
        .iter()
        .any(|m| p.starts_with(m) && !home.starts_with(m))
}

/// Every mount point on this machine. Read from the table the kernel keeps
/// (`getmntinfo(MNT_NOWAIT)` asks no filesystem anything); empty if it cannot be read.
fn mount_points() -> HashSet<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut buf: *mut libc::statfs = std::ptr::null_mut();
        // SAFETY: on success `buf` points at `n` statfs records in libc's own buffer, valid
        // until the next getmntinfo call; they are copied out before this returns.
        let n = unsafe { libc::getmntinfo(&mut buf, libc::MNT_NOWAIT) };
        if n <= 0 || buf.is_null() {
            return HashSet::new();
        }
        let all = unsafe { std::slice::from_raw_parts(buf, n as usize) };
        all.iter()
            .map(|m| {
                // SAFETY: f_mntonname is a NUL-terminated C string the kernel filled.
                let c = unsafe { std::ffi::CStr::from_ptr(m.f_mntonname.as_ptr()) };
                PathBuf::from(std::ffi::OsStr::from_bytes(c.to_bytes()))
            })
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string("/proc/self/mounts")
            .map(|s| parse_mounts(&s))
            .unwrap_or_default()
    }
}

/// The mount points in a `/proc/self/mounts` table; `\040`-style octal escapes decoded.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_mounts(table: &str) -> HashSet<PathBuf> {
    table
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter(|p| *p != "/")
        .map(|p| {
            let b = p.as_bytes();
            let mut out = Vec::with_capacity(b.len());
            let mut i = 0;
            while i < b.len() {
                let oct = b
                    .get(i + 1..i + 4)
                    .filter(|o| o.iter().all(|c| (b'0'..=b'7').contains(c)));
                match oct {
                    Some(o) if b[i] == b'\\' => {
                        out.push(
                            o.iter()
                                .fold(0u8, |a, c| a.wrapping_mul(8).wrapping_add(c - b'0')),
                        );
                        i += 4;
                    }
                    _ => {
                        out.push(b[i]);
                        i += 1;
                    }
                }
            }
            PathBuf::from(String::from_utf8_lossy(&out).into_owned())
        })
        .collect()
}

/// The `dust` argv for one scan: a JSON byte report of each root at `depth`, capped at `lines`
/// entries. No path ever appears in a filter — only `disk_roots`' do.
/// Roots go as `OsString`s: a non-UTF-8 name survives to dust unmangled.
fn dust_args(roots: &[PathBuf], lines: usize, depth: usize) -> Vec<std::ffi::OsString> {
    // `-x`: a mount nested deeper inside a root is never descended (#240).
    let mut args: Vec<std::ffi::OsString> = ["-j", "-x", "-o", "b", "-P", "-d"]
        .map(std::ffi::OsString::from)
        .into();
    args.push(depth.to_string().into());
    args.push("-n".into());
    args.push(lines.to_string().into());
    args.extend(roots.iter().map(|r| r.as_os_str().to_os_string()));
    args
}

/// One `dust` run's stdout, niced and bounded at `limit`; `None` when it cannot run or fails.
async fn dust_output(
    roots: &[PathBuf],
    lines: usize,
    depth: usize,
    limit: Duration,
) -> Option<String> {
    if roots.is_empty() {
        return None;
    }
    let mut run = tokio::process::Command::new("nice");
    run.args(["-n", "10", "dust"])
        .args(dust_args(roots, lines, depth));
    let out = crate::kill::limited(run, limit).await.ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn dust_scan(
    roots: &[PathBuf],
    label: &str,
    lines: usize,
    limit: Duration,
) -> Vec<DiskEntry> {
    let Some(s) = dust_output(roots, lines, 0, limit).await else {
        return Vec::new();
    };
    let mut entries = crate::stats::parse_dust_json(label, &s);
    if entries.is_empty() && roots.len() == 1 {
        // One root at depth 0: dust drops the "(total)" wrapper; the top node is the root.
        entries = crate::stats::parse_dust_self(label, &s);
    }
    entries
}

/// A cache root measured one directory deep, split into provably agent-owned directories and
/// the rest. Direct children only: attribution is by the directory's name, never by guessing at
/// what a nested path belongs to.
async fn cache_dust_scan(
    root: &Path,
    agents: &BTreeMap<String, Option<String>>,
    limit: Duration,
) -> Vec<DiskEntry> {
    let roots = [root.to_path_buf()];
    let Some(s) = dust_output(&roots, 4096, 1, limit).await else {
        return Vec::new();
    };
    split_cache_dust(root, &s, agents)
}

/// `measured` plus the swap files' size and `other`: whatever of `used` nothing measured
/// accounts for. Neither is a walk. Zero lines are left out; clones counted twice can make
/// `measured` exceed `used`, and then there is no `other`.
fn with_swap_and_other(mut measured: Vec<DiskEntry>, swap: u64, used: u64) -> Vec<DiskEntry> {
    let sum: u64 = measured.iter().map(|e| e.bytes).sum::<u64>() + swap;
    for (name, bytes) in [("swap", swap), ("other", used.saturating_sub(sum))] {
        if bytes > 0 {
            measured.push(DiskEntry {
                root: name.into(),
                path: name.into(),
                bytes,
                agent: None,
            });
        }
    }
    measured
}

/// Split one `.cache` depth-1 dust report into the agent-owned direct children it can prove
/// through spawn records, plus the unowned remainder as the root's entry. Attributed bytes are
/// subtracted once, so the breakdown never double-counts them.
fn split_cache_dust(
    root: &Path,
    json: &str,
    agents: &BTreeMap<String, Option<String>>,
) -> Vec<DiskEntry> {
    let Some(total) = crate::stats::parse_dust_self("cache", json).pop() else {
        return Vec::new();
    };
    let mut owned = Vec::new();
    let mut owned_bytes = 0u64;
    for mut e in crate::stats::parse_dust_json("cache", json) {
        let Some(dir) = Path::new(&e.path).file_name().map(|n| n.to_string_lossy()) else {
            continue;
        };
        let Some(name) = crate::cache::owner_name(&dir, agents.keys().map(String::as_str)) else {
            continue;
        };
        let Some(agent) = agents[name].clone() else {
            continue;
        };
        owned_bytes = owned_bytes.saturating_add(e.bytes);
        e.agent = Some(agent);
        owned.push(e);
    }
    let mut out = Vec::new();
    let rest = total.bytes.saturating_sub(owned_bytes);
    if rest > 0 {
        out.push(DiskEntry {
            root: "cache".into(),
            path: root.to_string_lossy().into_owned(),
            bytes: rest,
            agent: None,
        });
    }
    out.extend(owned);
    out
}

/// What the breakdown knows of one root, kept between breakdowns so a root this one's budget
/// did not reach still reports the size it last measured.
#[derive(Default)]
pub(super) struct RootSize {
    entries: Vec<DiskEntry>,
    /// When `entries` was measured.
    at: Option<Instant>,
    /// It ran out of time with the whole budget to itself: too big to measure in one.
    gave_up: bool,
}

pub(super) type Sizes = HashMap<PathBuf, RootSize>;

/// The order one breakdown measures `roots` in: never measured first, then least recently
/// measured, and a root that gave up last — it can never starve the rest. A root cut off by
/// leftover time stays at the front, so next time it gets the whole budget.
fn scan_order(
    mut roots: Vec<(PathBuf, &'static str)>,
    sizes: &Sizes,
) -> Vec<(PathBuf, &'static str)> {
    roots.sort_by_key(|(p, _)| sizes.get(p).map_or((false, None), |k| (k.gave_up, k.at)));
    roots
}

/// The cached answer to "what uses the disk" on `volume`: each herdr worktree, the subagent
/// worktrees in `checkouts`, the declared caches, swap, and `other`. Roots are measured one at a
/// time — parallel walks only fight over the same kernel metadata work — until `DUST_TIMEOUT`.
/// Empty when `dust` is absent or nothing was ever measured; free space itself is statvfs and
/// does not depend on this.
pub(super) async fn dust_breakdown(
    volume: PathBuf,
    checkouts: Vec<PathBuf>,
    ios: bool,
    cache_agents: &BTreeMap<String, Option<String>>,
    sizes: &mut Sizes,
) -> Vec<DiskEntry> {
    if !on_path("dust") {
        return Vec::new();
    }
    let Some(base) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    let home = base.home_dir();
    let worktrees =
        crate::scan::herdr_worktrees().unwrap_or_else(|| home.join(".herdr").join("worktrees"));
    let (trees, caches) = disk_roots(home, &worktrees, &checkouts, &mount_points(), ios);
    let roots: Vec<(PathBuf, &str)> = trees
        .into_iter()
        .map(|p| (p, "worktrees"))
        .chain(caches.into_iter().map(|p| (p, "cache")))
        .collect();
    sizes.retain(|p, _| roots.iter().any(|(r, _)| r == p));
    let deadline = Instant::now() + DUST_TIMEOUT;
    for (i, (root, label)) in scan_order(roots, sizes).into_iter().enumerate() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let got = if label == "cache" && root.file_name().is_some_and(|n| n == ".cache") {
            cache_dust_scan(&root, cache_agents, left).await
        } else {
            dust_scan(std::slice::from_ref(&root), label, 1, left).await
        };
        let known = sizes.entry(root).or_default();
        if got.is_empty() {
            // The first root had the whole budget.
            known.gave_up |= i == 0;
        } else {
            *known = RootSize {
                entries: got,
                at: Some(Instant::now()),
                gave_up: false,
            }
        }
    }
    let out: Vec<DiskEntry> = sizes.values().flat_map(|k| k.entries.clone()).collect();
    if out.is_empty() {
        return Vec::new();
    }
    let used = rustix::fs::statvfs(&volume)
        .map(|s| (s.f_blocks - s.f_bavail) * s.f_frsize)
        .unwrap_or(0);
    let swap = crate::stats::machine_usage().swap_total;
    crate::stats::fit_disk_entries(with_swap_and_other(out, swap, used), 6 * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_breakdown_opens_only_worktrees_and_declared_caches() {
        // #248: walking home made macOS ask for TCC folders (#235) and network volumes (#240).
        // Only herdr's worktrees and the declared caches are ever handed to dust.
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let mk = |p: &str| std::fs::create_dir_all(home.join(p)).unwrap();
        for d in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Movies",
            "Music",
            "Library/Mail",
            "Library/Containers",
            "OrbStack",
            "code",
            ".cache",
            ".npm",
            "Library/Developer/Xcode/DerivedData",
            ".herdr/worktrees/repo/w1",
            ".herdr/worktrees/repo/w2",
            ".herdr/worktrees/flat/src",
            "Library/Application Support/Google/Chrome-headless",
            "Library/Application Support/AddressBook",
            "code/app/.claude/worktrees/sub",
            "code/bare",
            "code/linked/.claude",
        ] {
            mk(d);
        }
        let wt = home.join(".herdr/worktrees");
        std::fs::write(wt.join("loose.txt"), b"x").unwrap();
        std::fs::write(wt.join("repo/stray.txt"), b"x").unwrap();
        // A worktree made straight in the worktrees dir is one root, not one per folder.
        std::fs::write(wt.join("flat/.git"), b"gitdir: x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(home.join("Music"), wt.join("repo/tunes")).unwrap();
            std::os::unix::fs::symlink(home.join("Documents"), home.join(".maestro")).unwrap();
        }
        // ~/.npm sits on a mount home is not on: never scanned, like ~/OrbStack.
        let mounts: HashSet<PathBuf> = [home.join("OrbStack"), home.join(".npm")].into();
        // The checkouts the host serves: Claude Code's subagent worktrees inside each are
        // measured; a checkout without them, or with them behind a symlink, adds nothing.
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            home.join("code/app/.claude/worktrees"),
            home.join("code/linked/.claude/worktrees"),
        )
        .unwrap();
        let checkouts = ["app", "bare", "linked", "gone"].map(|c| home.join("code").join(c));

        // The `ios` preset off (the default): only the generic caches are measured.
        let (_, caches) = disk_roots(home, &wt, &checkouts, &mounts, false);
        assert_eq!(caches, vec![home.join(".cache")]);
        let (trees, caches) = disk_roots(home, &wt, &checkouts, &mounts, true);
        assert_eq!(
            trees,
            vec![
                wt.join("flat"),
                wt.join("repo/w1"),
                wt.join("repo/w2"),
                home.join("code/app/.claude/worktrees"),
            ]
        );
        assert_eq!(
            caches,
            vec![
                home.join(".cache"),
                home.join("Library/Application Support/Google/Chrome-headless"),
                home.join("Library/Developer/Xcode/DerivedData")
            ]
        );
        // The generic list names no iOS cache; the preset adds exactly today's five.
        assert_eq!(
            CACHE_ROOTS,
            [
                ".cache",
                ".npm",
                ".bun/install/cache",
                ".cargo/registry",
                "Library/Caches/agent-fleet"
            ]
        );
        assert_eq!(IOS_CACHE_ROOTS.len(), 5);
        // The declared lists themselves name no TCC folder.
        for c in CACHE_ROOTS.iter().chain(&IOS_CACHE_ROOTS) {
            assert!(
                [
                    "Desktop",
                    "Documents",
                    "Downloads",
                    "Pictures",
                    "Movies",
                    "Music"
                ]
                .iter()
                .all(|d| !Path::new(c).starts_with(d)),
                "{c}"
            );
            assert!(
                !c.starts_with("Library/")
                    || c.starts_with("Library/Caches/")
                    || c.starts_with("Library/Developer/")
                    || c.starts_with("Library/Application Support/Google/"),
                "{c}"
            );
        }
        // A worktrees dir on a mount home is not on is not scanned at all.
        let off: HashSet<PathBuf> = [wt.clone()].into();
        assert!(disk_roots(home, &wt, &[], &off, true).0.is_empty());
        // A mount that holds home itself (the root fs, a data volume) is not foreign.
        let up: HashSet<PathBuf> = [home.parent().unwrap().to_path_buf()].into();
        assert_eq!(disk_roots(home, &wt, &[], &up, true).0.len(), 3);
        // No home at all: nothing.
        let gone = home.join("gone");
        assert_eq!(
            disk_roots(&gone, &gone.join("wt"), &[], &HashSet::new(), true),
            (vec![], vec![])
        );
        // dust never crosses into a mount nested deeper in a root, and takes no path filter.
        let args = dust_args(&trees, 12, 0);
        assert!(args.contains(&"-x".into()));
        assert!(!args.contains(&"-X".into()));

        assert_eq!(
            parse_mounts(
                "auto_home /System/Volumes/Data/home autofs rw 0 0\nOrbStack:/OrbStack /home/k/Orb\\040Stack nfs rw 0 0\n/dev/sda1 / ext4 rw 0 0\n"
            ),
            HashSet::from([
                PathBuf::from("/System/Volumes/Data/home"),
                PathBuf::from("/home/k/Orb Stack")
            ])
        );
    }

    /// This machine's real breakdown and its time (#248: under 10 s on the Mac). Ignored: it
    /// reads the live worktrees and caches. `CHECKOUTS=a:b cargo test real_breakdown -- --ignored
    /// --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn real_breakdown_meets_its_budget() {
        let checkouts: Vec<PathBuf> = std::env::var_os("CHECKOUTS")
            .map(|v| std::env::split_paths(&v).collect())
            .unwrap_or_default();
        // Three breakdowns sharing one memory, as three of the host's 30-minute runs would.
        let mut sizes = Sizes::new();
        for run in 1..=3 {
            let t = Instant::now();
            let entries = dust_breakdown(
                std::env::temp_dir(),
                checkouts.clone(),
                true,
                &BTreeMap::new(),
                &mut sizes,
            )
            .await;
            let took = t.elapsed();
            if run == 3 {
                for e in &entries {
                    println!("{:>9} {:>6.1} GB  {}", e.root, e.bytes as f64 / 1e9, e.path);
                }
            }
            println!("run {run}: {} entries in {took:.1?}", entries.len());
            assert!(took < DUST_TIMEOUT + Duration::from_secs(1), "{took:?}");
        }
    }

    #[test]
    fn a_breakdown_measures_the_never_measured_first_and_a_hopeless_root_last() {
        let [a, b, c, d] = ["/a", "/b", "/c", "/d"].map(PathBuf::from);
        let t = Instant::now();
        let at = |s| RootSize {
            at: Some(t + Duration::from_secs(s)),
            ..RootSize::default()
        };
        // /a measured last, /b before it; /c timed out on leftover time and was never measured;
        // /d timed out with the whole budget to itself, so it goes behind everything.
        let gave_up = RootSize {
            gave_up: true,
            ..RootSize::default()
        };
        let sizes: Sizes = [
            (a.clone(), at(2)),
            (b.clone(), at(1)),
            (c.clone(), RootSize::default()),
            (d.clone(), gave_up),
        ]
        .into();
        let roots = [&d, &a, &b, &c].map(|p| (p.clone(), "cache")).to_vec();
        let order: Vec<PathBuf> = scan_order(roots, &sizes).into_iter().map(|r| r.0).collect();
        assert_eq!(order, vec![c, b, a, d]);
    }

    #[test]
    fn cache_dust_is_split_into_agent_owned_dirs_and_the_unowned_remainder() {
        let agents = BTreeMap::from([("dv-1".to_string(), Some("agent:h/s/dv-1".to_string()))]);
        let json = r#"{"size":"100B","name":"/h/.cache","children":[
            {"size":"40B","name":"/h/.cache/dv-1-shots","children":[]},
            {"size":"30B","name":"/h/.cache/other","children":[]},
            {"size":"10B","name":"/h/.cache/dv-10","children":[]}
        ]}"#;
        let got = split_cache_dust(Path::new("/h/.cache"), json, &agents);
        let owned = got
            .iter()
            .find(|e| e.path == "/h/.cache/dv-1-shots")
            .expect("attributed dir");
        assert_eq!(owned.bytes, 40);
        assert_eq!(owned.agent.as_deref(), Some("agent:h/s/dv-1"));
        let rest = got
            .iter()
            .find(|e| e.path == "/h/.cache")
            .expect("unowned remainder");
        assert_eq!(rest.bytes, 60, "the owned child leaves the total");
        assert_eq!(rest.agent, None);
        assert!(!got.iter().any(|e| e.path == "/h/.cache/dv-10"));
    }

    #[test]
    fn swap_and_other_complete_the_breakdown() {
        let e = |root: &str, path: &str, bytes| DiskEntry {
            root: root.into(),
            path: path.into(),
            bytes,
            agent: None,
        };
        let measured = vec![e("worktrees", "/w/a", 100), e("cache", "/c", 50)];
        assert_eq!(
            with_swap_and_other(measured.clone(), 30, 1000),
            vec![
                e("worktrees", "/w/a", 100),
                e("cache", "/c", 50),
                e("swap", "swap", 30),
                e("other", "other", 820),
            ]
        );
        // No swap is no line; what was measured past `used` (APFS clones) leaves no "other".
        assert_eq!(with_swap_and_other(measured.clone(), 0, 120), measured,);
    }
}
