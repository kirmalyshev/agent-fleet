//! Claude Code's per-directory leftovers under `[retire] transcripts = "delete"` (#443): the
//! transcript folder `<config dir>/projects/<enc>` and the scratch dir `<scratch>/<enc>`,
//! where `<enc>` is the directory's canonical path with `/` and `.` turned into `-`.
//! The encoding loses which `-` was a separator: `-x-a-b` is `/x/a/b`, `/x/a-b` and `/x/a.b`
//! alike — so a folder goes only when no decoding still exists, which is proved by matching
//! each level's real directory entries by their own encoding, never by guessing.

use std::path::{Path, PathBuf};

/// The folder name for `path` under `<config dir>/projects/` and the scratch root: every `/`
/// and `.` a `-`.
pub fn encode(path: &str) -> String {
    path.replace(['/', '.'], "-")
}

/// The claude config dir the agent ran with: `CLAUDE_CONFIG_DIR` from the pane's environment
/// unless the profile unsets it, else the default `~/.claude`.
pub fn config_dir(
    unset_env: &[String],
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> PathBuf {
    env("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty() && !unset_env.iter().any(|u| u == "CLAUDE_CONFIG_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"))
}

/// The per-uid scratch root claude names its per-directory scratch dirs under:
/// `/tmp/claude-<uid>`.
pub fn scratch_root() -> PathBuf {
    // SAFETY: getuid only reads the process's real user id.
    PathBuf::from(format!("/tmp/claude-{}", unsafe { libc::getuid() }))
}

/// Whether any directory entry under `dir` encodes to `rest`, recursing a level whenever an
/// entry's own encoding is a `-`-terminated prefix of `rest`. An unreadable directory answers
/// "found": a removal that cannot prove a decoding absent keeps the folder.
fn decodes_in(dir: &Path, rest: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return true;
    };
    rd.flatten().any(|e| {
        let enc = encode(&e.file_name().to_string_lossy());
        if enc == rest {
            return true;
        }
        e.path().is_dir()
            && rest.len() > enc.len()
            && rest.starts_with(&enc)
            && rest.as_bytes()[enc.len()] == b'-'
            && decodes_in(&e.path(), &rest[enc.len() + 1..])
    })
}

/// Whether some existing path encodes to `name`: the leading `-` is `/`, then each `-` may be
/// a separator, a `.` or a real dash — the directory listing settles which.
pub fn exists(name: &str) -> bool {
    name.strip_prefix('-')
        .is_some_and(|rest| !rest.is_empty() && decodes_in(Path::new("/"), rest))
}

/// The folder `dir` — an exact `<root>/<enc>` — removed, returning the bytes it held; `None`
/// when it is absent or a path the name encodes still exists (a main checkout, a dash-named
/// sibling, a live agent's tree).
pub fn remove_dead(dir: &Path) -> Option<u64> {
    let name = dir.file_name()?.to_string_lossy().into_owned();
    if !dir.is_dir() || exists(&name) {
        return None;
    }
    let bytes = crate::tmpdir::size(dir);
    std::fs::remove_dir_all(dir).ok().map(|_| bytes)
}

/// The leftovers a retire of `wt` takes under `[retire] transcripts = "delete"`: the exact
/// projects folder and scratch dir for `wt`'s canonical path. Empty for `keep`, a profile
/// the config does not name, or a non-claude kind.
pub fn for_agent(
    cfg: &crate::spawn::FleetConfig,
    profile: Option<&str>,
    wt: &str,
    home: &Path,
    scratch: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    if !cfg.transcripts_delete() {
        return Vec::new();
    }
    let Some(prof) = profile.and_then(|p| cfg.profiles.get(p)) else {
        return Vec::new();
    };
    if prof.kind != "claude" {
        return Vec::new();
    }
    let name = encode(&crate::scan::real(wt));
    vec![
        config_dir(&prof.unset_env, home, env)
            .join("projects")
            .join(&name),
        scratch.join(&name),
    ]
}

/// The operator's home dir and the real scratch root in a live run; the per-test scratch in
/// tests so nothing real is touched.
fn live_dirs() -> (Option<PathBuf>, PathBuf) {
    if cfg!(test) {
        let t = crate::tmpdir::base();
        return (t.clone(), t.unwrap_or_else(|| PathBuf::from("/tmp")));
    }
    (
        directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()),
        scratch_root(),
    )
}

/// `for_agent` with this process's resolution inputs (`live_dirs`) and environment, the
/// latter scrubbed under `cfg!(test)` as the spawn does.
pub fn for_agent_here(
    cfg: &crate::spawn::FleetConfig,
    profile: Option<&str>,
    wt: &str,
) -> Vec<PathBuf> {
    let (home, scratch) = live_dirs();
    let Some(home) = home else {
        return Vec::new();
    };
    for_agent(cfg, profile, wt, &home, &scratch, |v| {
        std::env::var_os(v).filter(|_| !cfg!(test))
    })
}

/// Every claude `projects` dir a sweep on this host scans: the default config dir's, plus
/// the one each claude-kind profile of each checkout's effective fleet.toml resolves to. A
/// checkout whose fleet.toml does not load contributes nothing — its folders are the next
/// sweep's business.
pub fn project_dirs<'a>(
    checkouts: impl IntoIterator<Item = &'a PathBuf>,
    machine: Option<&Path>,
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    let mut dirs = std::collections::BTreeSet::from([home.join(".claude")]);
    for c in checkouts {
        let Ok((cfg, _)) = crate::spawn::load_in(c, machine) else {
            continue;
        };
        for p in cfg.profiles.values().filter(|p| p.kind == "claude") {
            dirs.insert(config_dir(&p.unset_env, home, &env));
        }
    }
    dirs.into_iter().map(|d| d.join("projects")).collect()
}

/// `project_dirs` with this process's home and environment (`live_dirs`, scrubbed in tests).
pub fn project_dirs_here<'a>(
    checkouts: impl IntoIterator<Item = &'a PathBuf>,
    machine: Option<&Path>,
) -> Vec<PathBuf> {
    let (home, _) = live_dirs();
    let Some(home) = home else {
        return Vec::new();
    };
    project_dirs(checkouts, machine, &home, |v| {
        std::env::var_os(v).filter(|_| !cfg!(test))
    })
}

/// What a transcript sweep removed: folder count and bytes freed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub count: usize,
    pub bytes: u64,
}

/// The leftover pass of the disk sweep: each `dirs` entry is a claude `projects` dir to scan.
/// A folder goes when its name encodes a path under one of `roots` (the fleet tree roots:
/// `/tmp`, the temp dir, the cache root, the claude scratch root) whose decoding is gone,
/// `claimed` holds no live agent's encoded path for it, and `exists` proves no decoding
/// anywhere still lives.
pub fn sweep(
    dirs: &[PathBuf],
    roots: &[PathBuf],
    claimed: &std::collections::HashSet<String>,
) -> Swept {
    let mut out = Swept::default();
    let mut seen = std::collections::HashSet::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else {
            continue;
        };
        for e in rd.flatten() {
            let path = e.path();
            if !seen.insert(path.clone()) || !path.is_dir() {
                continue;
            }
            let Some(name) = e.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if claimed.contains(&name) {
                continue;
            }
            // Fleet business only: the name encodes a relative path under a root, and that
            // decoding is gone. A folder decode-able only outside the roots stays.
            let dead = roots.iter().any(|r| {
                let enc = encode(&r.to_string_lossy());
                name.strip_prefix(&format!("{enc}-"))
                    .is_some_and(|rest| !rest.is_empty() && !decodes_in(r, rest))
            });
            if !dead {
                continue;
            }
            if let Some(b) = remove_dead(&path) {
                out.count += 1;
                out.bytes += b;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// `p` with the symlinks of its deepest existing ancestor resolved, the rest rejoined —
    /// the path a canonical worktree's path is spelled, for a `p` that may not exist.
    fn canon(p: &Path) -> PathBuf {
        let mut at = p.to_path_buf();
        let mut tail = Vec::new();
        while let (false, Some(parent)) = (at.exists(), at.parent().map(Path::to_path_buf)) {
            tail.push(at.file_name().unwrap().to_owned());
            at = parent;
        }
        let mut out = std::fs::canonicalize(&at).unwrap();
        for c in tail.iter().rev() {
            out.push(c);
        }
        out
    }

    /// A fleet config with a claude profile, a codex profile and the `[retire]` table `src`
    /// carries — `None` for a fleet file without one.
    fn cfg(src: Option<&str>) -> crate::spawn::FleetConfig {
        let mut f = r#"session = "s"
brief = "b.md"
[profiles.sonnet]
kind = "claude"
[profiles.x]
kind = "codex"
[[rules]]
profile = "sonnet"
"#
        .to_string();
        if let Some(t) = src {
            f.push_str(t);
        }
        crate::spawn::FleetConfig::parse(&f).unwrap()
    }

    #[test]
    fn for_agent_attaches_only_on_delete_and_a_claude_profile() {
        let keep = cfg(None); // the "keep" default: nothing is ever attached
        let del = cfg(Some("[retire]\ntranscripts = \"delete\"\n"));
        let t = tempdir().unwrap();
        let wt = canon(&t.path().join("w")).to_string_lossy().into_owned();
        for c in [&keep, &del] {
            // None and a codex-profile agent have no claude leftovers to take.
            assert!(
                for_agent(c, None, &wt, t.path(), t.path(), |v| {
                    std::env::var_os(v)
                })
                .is_empty()
            );
            assert!(
                for_agent(c, Some("x"), &wt, t.path(), t.path(), |v| {
                    std::env::var_os(v)
                })
                .is_empty()
            );
        }
        assert!(
            for_agent(&keep, Some("sonnet"), &wt, t.path(), t.path(), |v| {
                std::env::var_os(v)
            })
            .is_empty()
        );
        let got = for_agent(&del, Some("sonnet"), &wt, t.path(), t.path(), |v| {
            std::env::var_os(v)
        });
        let name = encode(&wt);
        assert_eq!(
            got,
            vec![
                t.path().join(".claude/projects").join(&name),
                t.path().join(&name)
            ]
        );
    }

    /// The encoded name `p`'s transcripts would use.
    fn enc(p: &Path) -> String {
        encode(&canon(p).to_string_lossy())
    }

    #[test]
    fn encode_turns_slashes_and_dots_into_dashes() {
        assert_eq!(encode("/a/b.c/d-e"), "-a-b-c-d-e");
        assert_eq!(encode("/x"), "-x");
        assert_eq!(encode("a/b"), "a-b");
    }

    #[test]
    fn the_config_dir_is_the_env_unless_the_profile_unsets_it() {
        let home = Path::new("/home/x");
        let env = |v: &str| (v == "CLAUDE_CONFIG_DIR").then(|| "/cc".into());
        assert_eq!(config_dir(&[], home, env), PathBuf::from("/cc"));
        let unset = vec!["CLAUDE_CONFIG_DIR".to_string()];
        assert_eq!(
            config_dir(&unset, home, env),
            PathBuf::from("/home/x/.claude")
        );
        assert_eq!(
            config_dir(&[], home, |_| None),
            PathBuf::from("/home/x/.claude")
        );
    }

    #[test]
    fn a_name_decodes_when_any_path_it_encodes_exists() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        for p in ["a-b", "c.d", "e/f", "g h"] {
            std::fs::create_dir_all(root.join(p)).unwrap();
        }
        // `-…-a-b` decodes to `<root>/a-b` (a real dash), though `<root>/a/b` is absent.
        assert!(exists(&enc(&root.join("a-b"))));
        assert!(exists(&enc(&root.join("c.d"))));
        assert!(exists(&enc(&root.join("e/f"))));
        // Spaces and case survive the encoding untouched.
        assert!(exists(&enc(&root.join("g h"))));
        assert!(!exists(&enc(&root.join("gone"))));
        // A name with no leading dash is no absolute path's encoding.
        assert!(!exists("a-b"));
        assert!(!exists("-"));
    }

    #[test]
    fn remove_dead_takes_the_folder_only_when_every_decoding_is_gone() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        let projects = root.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        let wt = root.join("a/b");
        std::fs::create_dir_all(&wt).unwrap();
        let folder = projects.join(enc(&wt));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("session.jsonl"), "x".repeat(100)).unwrap();
        // While the worktree itself lives, its transcripts stay.
        assert_eq!(remove_dead(&folder), None);
        assert!(folder.is_dir());
        // A dash-named sibling the same name encodes keeps it too.
        std::fs::remove_dir_all(&wt).unwrap();
        std::fs::create_dir_all(root.join("a-b")).unwrap();
        assert_eq!(remove_dead(&folder), None);
        std::fs::remove_dir_all(root.join("a-b")).unwrap();
        // Now every decoding is gone: the folder goes and its bytes are reported.
        assert_eq!(remove_dead(&folder), Some(100));
        assert!(!folder.exists());
        // Absent is a no-op.
        assert_eq!(remove_dead(&folder), None);
    }

    #[test]
    fn remove_dead_never_follows_a_name_prefix() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        let projects = root.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        // Retiring `<root>/a` must never take the folder of `<root>/a-b` or `<root>/a/b`.
        for p in ["a", "a-b", "a/b"] {
            std::fs::create_dir_all(projects.join(enc(&root.join(p)))).unwrap();
        }
        let gone = projects.join(enc(&root.join("a")));
        assert_eq!(remove_dead(&gone), Some(0));
        assert!(projects.join(enc(&root.join("a-b"))).is_dir());
        assert!(projects.join(enc(&root.join("a/b"))).is_dir());
    }

    #[test]
    fn sweep_takes_dead_folders_under_roots_and_keeps_the_rest() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        let fleet_root = root.join("scratch");
        let projects = root.join("cfg/projects");
        std::fs::create_dir_all(&fleet_root).unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        let put = |p: &Path, bytes: usize| {
            let f = projects.join(enc(p));
            std::fs::create_dir_all(&f).unwrap();
            std::fs::write(f.join("s.jsonl"), "x".repeat(bytes)).unwrap();
        };
        // Dead fleet tree under the root: removed.
        put(&fleet_root.join("dead-a"), 10);
        // Dead deeper path: removed.
        put(&fleet_root.join("dead/b"), 20);
        // Live tree under the root: kept.
        std::fs::create_dir_all(fleet_root.join("live")).unwrap();
        put(&fleet_root.join("live"), 30);
        // Dead, but no fleet root: kept (someone else's checkout).
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        put(&root.join("elsewhere/dead"), 40);
        // A folder that is a file, not a dir: left alone, counted nowhere.
        std::fs::write(projects.join(encode("/tmp/a-file")), "x").unwrap();
        let got = sweep(
            std::slice::from_ref(&projects),
            std::slice::from_ref(&fleet_root),
            &std::collections::HashSet::new(),
        );
        assert_eq!(
            got,
            Swept {
                count: 2,
                bytes: 30
            }
        );
        assert!(!projects.join(enc(&fleet_root.join("dead-a"))).exists());
        assert!(!projects.join(enc(&fleet_root.join("dead/b"))).exists());
        assert!(projects.join(enc(&fleet_root.join("live"))).is_dir());
        assert!(projects.join(enc(&root.join("elsewhere/dead"))).is_dir());
    }

    #[test]
    fn sweep_keeps_a_claimed_name_and_a_decoding_outside_the_roots() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        let fleet_root = root.join("scratch");
        let projects = root.join("cfg/projects");
        std::fs::create_dir_all(&fleet_root).unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        // The tree is gone, but a live agent still claims the path: kept.
        let dead = fleet_root.join("respawning");
        let folder = projects.join(enc(&dead));
        std::fs::create_dir_all(&folder).unwrap();
        let claimed: std::collections::HashSet<String> = [enc(&dead)].into_iter().collect();
        assert_eq!(
            sweep(
                std::slice::from_ref(&projects),
                std::slice::from_ref(&fleet_root),
                &claimed
            ),
            Swept::default()
        );
        // Dead under the root, alive elsewhere under another decoding: kept.
        let amb = fleet_root.join("dash/one");
        std::fs::create_dir_all(&amb).unwrap();
        let f2 = projects.join(enc(&amb));
        std::fs::create_dir_all(&f2).unwrap();
        std::fs::remove_dir_all(&amb).unwrap();
        std::fs::create_dir_all(root.join("scratch-dash-one")).unwrap();
        // `<fleet_root>/dash/one` and `<root>/scratch-dash-one` share the encoded name.
        assert_eq!(
            sweep(
                std::slice::from_ref(&projects),
                std::slice::from_ref(&fleet_root),
                &claimed
            ),
            Swept::default()
        );
        assert!(f2.is_dir());
    }
}
