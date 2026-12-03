//! Agent-named cache directories left outside the fleet's scratch dir.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::state::State;

/// The legacy per-user cache root agents wrote beside their fleet scratch: `~/.cache` on
/// Linux and macOS alike (the issue this cleans predates per-agent XDG cache homes).
pub fn root() -> Option<PathBuf> {
    if cfg!(test) {
        // A test's retire or doctor never scans — much less removes — the real user cache.
        let t = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
        return Some(
            std::env::temp_dir().join(format!("agent-fleet-cache-test-{}-{t}", std::process::id())),
        );
    }
    directories::BaseDirs::new().map(|b| b.home_dir().join(".cache"))
}

/// One cache directory attributed to a fleet-spawned agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    /// The full agent id its spawn record carries.
    pub agent: String,
    pub path: PathBuf,
}

/// An owned cache directory with its recursive byte size (files only, symlinks not followed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub agent: String,
    pub path: PathBuf,
    pub bytes: u64,
}

/// The agent name part of `agent:<host>/<session>/<name>`; `None` for a malformed id or one
/// whose last parts would escape a directory.
pub fn name_of(agent: &str) -> Option<&str> {
    let mut it = agent.rsplit('/');
    let (name, session) = (it.next()?, it.next()?);
    it.next()?;
    let ok = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains('/');
    (ok(name) && ok(session)).then_some(name)
}

/// The one agent name a cache directory is attributed to among `names`. Two matching claimants —
/// possible when one agent's name is another's prefix (`dv-1` and `dv-1-shots` both match
/// `dv-1-shots`) — make the directory unowned: a removal must never guess which agent made it.
pub fn owner_name<'a>(dir_name: &str, names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut matching = names.into_iter().filter(|name| matches(dir_name, name));
    let one = matching.next()?;
    (matching.next().is_none()).then_some(one)
}

/// Whether a direct cache-dir name belongs to agent `name`: exact, or the name followed by
/// `-` or `.` (`dv-1`, `dv-1-shots`, `dv-1.old`; never `dv-10` or `dv-1x`).
pub fn matches(dir_name: &str, name: &str) -> bool {
    dir_name == name
        || dir_name
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
}

fn direct_dirs(root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir()))
        .collect();
    out.sort();
    out
}

/// Remove one cache directory when no live process has it or anything under it open.
/// `Ok(Some(bytes))` is a removal (0 for one already gone), `Ok(None)` a busy directory left
/// alone. A symlink is never removed: attribution only ever names real direct directories.
pub async fn remove_unused(dir: &Path) -> Result<Option<u64>, String> {
    remove_unused_with(dir, crate::scan::open_in(dir)).await
}

async fn remove_unused_with(
    dir: &Path,
    probe: impl std::future::Future<Output = Result<Vec<u32>, String>>,
) -> Result<Option<u64>, String> {
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Some(0)),
        Err(e) => return Err(format!("stat {}: {e}", dir.display())),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!("{} is not a real directory", dir.display()));
    }
    // lsof escapes non-ASCII and control bytes in the names it prints: such a path could never
    // match its table, so "nobody has it open" would be unproven.
    if !dir
        .to_str()
        .is_some_and(|p| p.chars().all(|c| c.is_ascii() && !c.is_ascii_control()))
    {
        return Err(format!("{} is not plain ASCII", dir.display()));
    }
    let bytes = crate::tmpdir::size(dir);
    if !probe.await?.is_empty() {
        return Ok(None);
    }
    std::fs::remove_dir_all(dir)
        .map(|()| Some(bytes))
        .map_err(|e| format!("remove {}: {e}", dir.display()))
}

/// Every short cache-dir name an agent on this host claims, mapped to the one agent id it is
/// attributed to, or None when it cannot be. Claimants are successful spawns (the record, or
/// the compact `spawned` proof that outlives it), spawns still in flight and live agents; only
/// a name exactly one claimant holds, and a successful spawn proves, is attributed. An
/// unattributed name still claims: a dir it matches is never pinned on an overlapping name.
/// Short herdr ids never collide inside one session, so a same-name clash is cross-session.
/// A name without a `-` claims nothing: `go`, `uv` or `node` would otherwise own the shared
/// `go-build`, `uv` or `node-gyp` tool caches.
pub fn spawn_names(s: &State, host: &str) -> BTreeMap<String, Option<String>> {
    let mut claims: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut proven: BTreeSet<&str> = BTreeSet::new();
    let on_host = |id: &str| crate::state::agent_host(id) == Some(host);
    for sp in s.spawns.values().filter(|sp| sp.request.host == host) {
        match &sp.result {
            Some(r) if !r.ok => continue,
            Some(_) => {
                proven.insert(&sp.request.agent);
            }
            None => {}
        }
        claims_of(&mut claims, &sp.request.agent);
    }
    for id in s.spawned.iter().filter(|id| on_host(id)) {
        proven.insert(id);
        claims_of(&mut claims, id);
    }
    for id in s.agents.keys().filter(|id| on_host(id)) {
        claims_of(&mut claims, id);
    }
    claims
        .into_iter()
        .map(|(name, ids)| {
            let one = ids
                .iter()
                .next()
                .filter(|id| ids.len() == 1 && proven.contains(*id));
            (name.to_string(), one.map(|id| id.to_string()))
        })
        .collect()
}

fn claims_of<'a>(claims: &mut BTreeMap<&'a str, BTreeSet<&'a str>>, id: &'a str) {
    if let Some(name) = name_of(id).filter(|n| n.contains('-')) {
        claims.entry(name).or_default().insert(id);
    }
}

/// The cache dirs under `root` that `agent` alone is proven to own (`owned_in`): what a
/// retire takes. A dir another spawned agent's name also matches stays, and so does every dir
/// of an agent no spawn proves.
pub fn owned_by(s: &State, host: &str, root: &Path, agent: &str) -> Vec<PathBuf> {
    owned_in(s, host, root)
        .into_iter()
        .filter(|o| o.agent == agent)
        .map(|o| o.path)
        .collect()
}

/// The fleet-spawned agents' cache dirs directly under `root`, attributed through successful
/// spawn records on `host`. A short name two sessions share is ambiguous and attributed to
/// neither: a cache removal must never guess which agent made it.
pub fn owned_in(s: &State, host: &str, root: &Path) -> Vec<Owned> {
    let names = spawn_names(s, host);
    // The fleet's own scratch base (`~/.cache/agent-fleet/tmp` on Linux) holds every live
    // agent's TMPDIR: no name ever owns the dir above it.
    let base = crate::tmpdir::base();
    direct_dirs(root)
        .into_iter()
        .filter(|path| !base.as_deref().is_some_and(|b| b.starts_with(path)))
        .filter_map(|path| {
            let dir = path.file_name()?.to_string_lossy();
            let name = owner_name(&dir, names.keys().map(String::as_str))?;
            Some(Owned {
                agent: names[name].clone()?,
                path: path.clone(),
            })
        })
        .collect()
}
/// Every owned cache directory under `root`, with its recursive file-byte size measured. An
/// empty one is still a leftover directory: doctor can name it and `--apply` reap it.
pub fn entries_in(s: &State, host: &str, root: &Path) -> Vec<Entry> {
    owned_in(s, host, root)
        .into_iter()
        .map(|o| {
            let bytes = crate::tmpdir::size(&o.path);
            Entry {
                agent: o.agent,
                path: o.path,
                bytes,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{SpawnRequested, SpawnResult};
    use crate::state::{Spawn, State};
    use chrono::Utc;
    use std::path::Path;

    fn spawn(agent: &str, host: &str, ok: bool) -> Spawn {
        let name = agent.rsplit('/').next().unwrap().to_string();
        let session = agent.rsplit('/').nth(1).unwrap().to_string();
        Spawn {
            request: SpawnRequested {
                name,
                agent: agent.into(),
                host: host.into(),
                session,
                repo: "owner/repo".into(),
                issue: Some(1),
                branch: "branch".into(),
                profile: "devin".into(),
                brief: "brief".into(),
                level: None,
                lead: None,
                worktree: None,
                in_place: false,
                replaces: None,
                expect: None,
                why: "test".into(),
            },
            by: "agent:h/s/coord".into(),
            project: "default".into(),
            result: Some(SpawnResult {
                agent: agent.into(),
                ok,
                pane: Some("1:1".into()),
                worktree: Some("/w".into()),
                error: None,
            }),
            since: Utc::now(),
            answered: Some(Utc::now()),
        }
    }

    #[test]
    fn an_agent_cache_name_is_exact_or_dashed_or_dotted_after_the_name() {
        for (dir, agent, want) in [
            ("dv-1", "dv-1", true),
            ("dv-1-shots", "dv-1", true),
            ("dv-1-shots.2", "dv-1", true),
            ("dv-1.old", "dv-1", true),
            ("dv-10", "dv-1", false),
            ("dv-1x", "dv-1", false),
            ("other-dv-1", "dv-1", false),
            ("dv-1", "dv-10", false),
        ] {
            assert_eq!(matches(dir, agent), want, "{dir} vs {agent}");
        }
    }

    #[test]
    fn owned_dirs_are_proven_by_a_successful_spawn_record_on_this_host() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for dir in [
            "dv-1-shots",
            "dv-1-shots.2",
            "dv-10",
            "dv-2-book",
            "dv-3-book",
            "google-chrome-headless",
        ] {
            std::fs::create_dir(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("dv-1-flat"), "a file is not a cache dir").unwrap();
        std::os::unix::fs::symlink(root.join("dv-1-shots"), root.join("dv-1-link")).unwrap();

        let mut s = State::default();
        s.spawns
            .insert("a".into(), spawn("agent:h/s/dv-1", "h", true));
        s.spawns
            .insert("b".into(), spawn("agent:h/s/dv-2", "h", false));
        s.spawns
            .insert("c".into(), spawn("agent:h/s/dv-3", "other-host", true));

        let got: Vec<(String, String)> = owned_in(&s, "h", root)
            .into_iter()
            .map(|o| {
                (
                    o.agent,
                    o.path.file_name().unwrap().to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("agent:h/s/dv-1".to_string(), "dv-1-shots".to_string()),
                ("agent:h/s/dv-1".to_string(), "dv-1-shots.2".to_string()),
            ]
        );
    }

    #[test]
    fn overlapping_agent_names_make_a_cache_name_ambiguous() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("dv-1-shots")).unwrap();
        let mut s = State::default();
        s.spawns
            .insert("a".into(), spawn("agent:h/s/dv-1", "h", true));
        s.spawns
            .insert("b".into(), spawn("agent:h/s/dv-1-shots", "h", true));
        assert!(
            owned_in(&s, "h", d.path()).is_empty(),
            "dv-1-shots can be dv-1's `-shots` cache or dv-1-shots' own: never guess"
        );
    }

    #[test]
    fn the_compact_spawned_proof_attributes_a_cache_after_the_record_prunes() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("dv-1-shots")).unwrap();
        let mut s = State::default();
        s.spawned.insert("agent:h/s/dv-1".into());
        let got = owned_in(&s, "h", d.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].agent, "agent:h/s/dv-1");
    }

    #[test]
    fn a_short_name_shared_by_two_sessions_is_not_attributed() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("dv-1-shots")).unwrap();
        let mut s = State::default();
        s.spawns
            .insert("a".into(), spawn("agent:h/one/dv-1", "h", true));
        s.spawns
            .insert("b".into(), spawn("agent:h/two/dv-1", "h", true));
        assert!(owned_in(&s, "h", d.path()).is_empty());
    }

    #[test]
    fn entries_include_an_empty_owned_dir_so_apply_can_reap_it() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("dv-1-shots")).unwrap();
        let mut s = State::default();
        s.spawns
            .insert("a".into(), spawn("agent:h/s/dv-1", "h", true));
        let got = entries_in(&s, "h", d.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].bytes, 0);
    }

    #[tokio::test]
    async fn remove_unused_removes_a_cache_dir_and_reports_its_bytes() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("dv-1-shots");
        std::fs::create_dir_all(cache.join("deep")).unwrap();
        std::fs::write(cache.join("deep/x"), vec![0u8; 17]).unwrap();
        assert_eq!(remove_unused(&cache).await, Ok(Some(17)));
        assert!(!cache.exists());
        assert_eq!(
            remove_unused(&cache).await,
            Ok(Some(0)),
            "already gone is fine"
        );
    }

    #[tokio::test]
    async fn remove_unused_leaves_a_dir_a_process_has_open() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("dv-1-shots");
        std::fs::create_dir(&cache).unwrap();
        let file = cache.join("x");
        std::fs::write(&file, "x").unwrap();
        // The reader leaves by itself; the removal check runs while its input file is open.
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("sleep 2 < '{}'", file.display()))
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(remove_unused(&cache).await, Ok(None), "{cache:?}");
        assert!(cache.exists(), "a busy cache is left alone");
        child.wait().unwrap();
    }

    #[tokio::test]
    async fn remove_unused_never_removes_what_the_process_probe_could_not_prove_unused() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("dv-1-shots");
        std::fs::create_dir(&cache).unwrap();
        let err = remove_unused_with(&cache, async { Err("probe timed out".to_string()) })
            .await
            .expect_err("an unknown process table is not permission to remove");
        assert!(err.contains("probe timed out"), "{err}");
        assert!(cache.exists(), "an unproven cache is left alone");
    }

    #[test]
    fn owned_by_takes_only_what_the_agent_alone_is_proven_to_own() {
        let d = tempfile::tempdir().unwrap();
        for dir in ["dv-1", "dv-1-a", "dv-1.a", "dv-10", "dv-1-shots"] {
            std::fs::create_dir(d.path().join(dir)).unwrap();
        }
        let mut s = State::default();
        s.spawns
            .insert("a".into(), spawn("agent:h/s/dv-1", "h", true));
        s.spawns
            .insert("b".into(), spawn("agent:h/s/dv-1-shots", "h", true));
        let names = |v: Vec<PathBuf>| -> Vec<String> {
            v.into_iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(
            names(owned_by(&s, "h", d.path(), "agent:h/s/dv-1")),
            vec!["dv-1", "dv-1-a", "dv-1.a"],
            "dv-1-shots may be the live dv-1-shots' own cache: never taken by dv-1's retire"
        );
        assert!(
            owned_by(&s, "h", d.path(), "agent:h/s/dv-9").is_empty(),
            "no spawn proof, nothing to take"
        );
        s.spawns
            .insert("c".into(), spawn("agent:h/two/dv-1", "h", true));
        assert!(
            owned_by(&s, "h", d.path(), "agent:h/s/dv-1").is_empty(),
            "a short name two sessions share is attributed to neither"
        );
        assert!(owned_by(&s, "h", Path::new("/definitely/missing"), "agent:h/s/dv-1").is_empty());
    }

    #[test]
    fn a_live_unspawned_agent_or_a_spawn_in_flight_makes_a_name_ambiguous() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("dv-1-shots")).unwrap();
        let mut s = State::default();
        s.spawned.insert("agent:h/one/dv-1".into());
        assert_eq!(owned_in(&s, "h", d.path()).len(), 1);
        // An adopted agent (no spawn proof) with the same short name, in another session.
        s.agents.insert(
            "agent:h/two/dv-1".into(),
            crate::state::Agent {
                host: "h".into(),
                kind: None,
                pane: None,
                state: crate::event::AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                usage: None,
            },
        );
        assert!(owned_in(&s, "h", d.path()).is_empty(), "live claimant");
        s.agents.clear();
        // A spawn of an overlapping name, not yet answered.
        let mut sp = spawn("agent:h/one/dv-1-shots", "h", true);
        sp.result = None;
        s.spawns.insert("p".into(), sp);
        assert!(owned_in(&s, "h", d.path()).is_empty(), "in-flight claimant");
    }

    #[test]
    fn a_name_without_a_dash_claims_no_shared_tool_cache() {
        let d = tempfile::tempdir().unwrap();
        for dir in ["go-build", "uv", "node-gyp"] {
            std::fs::create_dir(d.path().join(dir)).unwrap();
        }
        let mut s = State::default();
        for (k, a) in [
            ("a", "agent:h/s/go"),
            ("b", "agent:h/s/uv"),
            ("c", "agent:h/s/node"),
        ] {
            s.spawns.insert(k.into(), spawn(a, "h", true));
        }
        assert!(owned_in(&s, "h", d.path()).is_empty());
    }

    #[tokio::test]
    async fn remove_unused_refuses_a_path_the_probe_cannot_match_byte_for_byte() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("dv-1-sh\u{e9}ts");
        std::fs::create_dir(&cache).unwrap();
        let err = remove_unused_with(&cache, async { Ok(Vec::new()) })
            .await
            .expect_err("lsof escapes non-ASCII bytes: a match could never be proven");
        assert!(err.contains("not plain ASCII"), "{err}");
        assert!(cache.exists());
    }

    #[tokio::test]
    async fn remove_unused_refuses_a_symlink_or_a_file() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("x"), "x").unwrap();
        let link = d.path().join("dv-1-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let file = d.path().join("dv-1-file");
        std::fs::write(&file, "x").unwrap();
        for p in [&link, &file] {
            assert!(
                remove_unused_with(p, async { Ok(Vec::new()) })
                    .await
                    .is_err()
            );
            assert!(p.exists());
        }
        assert!(real.join("x").exists());
    }
}
