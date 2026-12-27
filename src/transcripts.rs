//! Claude Code's per-directory leftovers under `[retire] transcripts = "delete"` (#443): the
//! transcript folder `<config dir>/projects/<enc>` and the scratch dir `<scratch>/<enc>`,
//! where `<enc>` is the directory's canonical path with every character that is not an ASCII
//! letter or digit turned into `-` (so `_` and ` ` are `-` too, not only `/` and `.`).
//! The encoding loses which `-` was a separator: `-x-a-b` is `/x/a/b`, `/x/a-b`, `/x/a.b`,
//! `/x/a_b` and `/x/a b` alike — so a folder goes only when no decoding still exists, which is
//! proved by matching each level's real directory entries by their own encoding, never by
//! guessing.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::program::account::{Sessions, sessions_of};

/// Claude's truncation length: at it the folder name picks up a hash we cannot decode.
const MAX_NAME: usize = 200;

/// Whether an agent of `profile` leaves what this file reads.
fn claudes(profile: &crate::fleet_config::Profile) -> bool {
    sessions_of(&profile.kind) == Sessions::Claude
}

/// The folder name for `path` under `<config dir>/projects/` and the scratch root: every char
/// that is not an ASCII letter or digit a `-`.
pub fn encode(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The claude config dir the agent ran with: the profile's own `env`, else the inherited
/// `CLAUDE_CONFIG_DIR` unless the profile unsets it, else the default `~/.claude`.
pub fn config_dir(
    unset_env: &[String],
    profile_env: &std::collections::BTreeMap<String, String>,
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> PathBuf {
    crate::fleet_config::profile_env_value(profile_env, unset_env, home, "CLAUDE_CONFIG_DIR", env)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"))
}

/// The per-uid scratch root claude names its per-directory scratch dirs under:
/// `/tmp/claude-<uid>`, or `AGENT_FLEET_SCRATCH_ROOT` when set: a throwaway host must not
/// sweep the real one.
pub fn scratch_root() -> PathBuf {
    scratch_root_from(std::env::var_os("AGENT_FLEET_SCRATCH_ROOT"))
}

fn scratch_root_from(env: Option<std::ffi::OsString>) -> PathBuf {
    if let Some(r) = env.filter(|r| !r.is_empty()) {
        return PathBuf::from(r);
    }
    if cfg!(test) {
        // A test's sweep never reads, much less removes, the real scratchpads.
        return std::env::temp_dir()
            .join(format!("agent-fleet-scratch-test-{}", std::process::id()));
    }
    // SAFETY: getuid only reads the process's real user id.
    PathBuf::from(format!("/tmp/claude-{}", unsafe { libc::getuid() }))
}

/// Which of the scratch dirs `ids` a live session of `configs` (its `sessions/<pid>.json` names
/// a running pid and a session id) owns (#1402). Claude keeps no process-visible link to its
/// scratchpad, so the transcript (`projects/*/<session id>.jsonl`) is the only one. A session's
/// transcript records its own `scratchpadDirectory`; one that records none owns whatever id it
/// mentions. `Err` when a session or its transcript could not be read or found: nothing is
/// proven ended.
pub fn live_owners(configs: &[PathBuf], ids: &[String]) -> Result<HashSet<String>, String> {
    if configs.is_empty() {
        return Err("no Claude config dir to ask".into());
    }
    let ls = |d: &Path| -> Result<Vec<PathBuf>, String> {
        let err = |e: std::io::Error| format!("{}: {e}", d.display());
        match std::fs::read_dir(d) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(err(e)),
            Ok(rd) => rd.map(|e| e.map(|e| e.path()).map_err(err)).collect(),
        }
    };
    let mut owned = HashSet::new();
    for config in configs {
        let projects = ls(&config.join("projects"))?;
        for file in ls(&config.join("sessions"))? {
            if file.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let unread = |e: String| format!("{}: {e}", file.display());
            let v: serde_json::Value = match std::fs::read(&file) {
                // Gone since the listing: that session ended.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                r => serde_json::from_slice(&r.map_err(|e| unread(e.to_string()))?)
                    .map_err(|e| unread(e.to_string()))?,
            };
            let (Some(pid), Some(sid)) = (
                v.get("pid")
                    .and_then(|p| p.as_u64())
                    .and_then(|p| i32::try_from(p).ok()),
                v.get("sessionId").and_then(|s| s.as_str()),
            ) else {
                return Err(unread("no pid or session id".into()));
            };
            // SAFETY: signal 0 only probes the pid.
            // lint-allow(proof): a probe of pid 0 sends nothing, it only asks if the pid exists.
            let up = unsafe { libc::kill(pid, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            if !up {
                continue;
            }
            let mut found = false;
            for t in projects.iter().map(|p| p.join(format!("{sid}.jsonl"))) {
                let text = match std::fs::File::open(&t) {
                    // `NotADirectory`: a file beside the project dirs, such as macOS's
                    // `.DS_Store` (#1402).
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        continue;
                    }
                    r => r.map_err(|e| format!("{}: {e}", t.display()))?,
                };
                found = true;
                named_in(std::io::BufReader::new(text), ids, &mut owned)
                    .map_err(|e| format!("{}: {e}", t.display()))?;
            }
            if !found {
                return Err(unread(format!("live session {sid} has no transcript")));
            }
        }
    }
    Ok(owned)
}

/// Adds the `ids` a transcript claims: those of the scratchpads it records, or, when it records
/// none, those it mentions. Read a line at a time: a transcript can be hundreds of MB (#2030).
fn named_in(
    mut transcript: impl std::io::BufRead,
    ids: &[String],
    owned: &mut HashSet<String>,
) -> std::io::Result<()> {
    const KEY: &str = "\"scratchpadDirectory\":\"";
    let mut recorded = false;
    let mut mentioned = HashSet::new();
    let mut line = Vec::new();
    while transcript.read_until(b'\n', &mut line)? > 0 {
        let text = String::from_utf8_lossy(&line);
        for rest in text.split(KEY).skip(1) {
            recorded = true;
            let path = Path::new(rest.split('"').next().unwrap_or_default());
            let id = path.parent().and_then(|p| p.file_name());
            owned.extend(
                ids.iter()
                    .filter(|i| id.is_some_and(|d| d == i.as_str()))
                    .cloned(),
            );
        }
        if !recorded {
            for i in ids {
                if !mentioned.contains(i) && text.contains(i.as_str()) {
                    mentioned.insert(i);
                }
            }
        }
        line.clear();
    }
    if !recorded {
        owned.extend(mentioned.into_iter().cloned());
    }
    Ok(())
}

/// The herdr session an agent last ran: `agent_session.value`, and its program.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Session {
    pub(crate) id: String,
    pub(crate) kind: String,
}

/// Where the host keeps, in its data folder, the session each of its agents last ran.
pub(crate) const SESSIONS: &str = "sessions.json";

/// What `save_sessions` wrote, for a reader that must change nothing: a file that cannot be
/// read is said and stays where it is.
pub(crate) fn read_sessions(dir: &Path) -> Result<BTreeMap<String, Session>, String> {
    let file = dir.join(SESSIONS);
    let said = |e: &dyn std::fmt::Display| format!("{} cannot be read: {e}", file.display());
    match std::fs::read(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(said(&e)),
        Ok(b) => serde_json::from_slice(&b).map_err(|e| said(&e)),
    }
}

/// The session process `pid` says it runs, by its `sessions/<pid>.json` in its own config
/// folder; `None` when it wrote none. `Err`: its environment or the record cannot be read.
pub fn session_held(pid: u32) -> Result<Option<String>, String> {
    let env = crate::platform::environ(pid).ok_or("its environment cannot be read")?;
    let var = |key: &str| {
        env.split(|&b| b == 0)
            .filter_map(|e| std::str::from_utf8(e).ok())
            .find_map(|e| e.strip_prefix(key)?.strip_prefix('='))
            .filter(|v| !v.is_empty())
    };
    let config = match (var("CLAUDE_CONFIG_DIR"), var("HOME")) {
        (Some(set), _) => PathBuf::from(set),
        (None, Some(home)) => Path::new(home).join(".claude"),
        (None, None) => return Err("its environment names no home".into()),
    };
    let file = config.join(format!("sessions/{pid}.json"));
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("its session record cannot be read: {e}")),
    };
    let record: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("its session record cannot be read: {e}"))?;
    match record["sessionId"].as_str() {
        Some(id) => Ok(Some(id.to_string())),
        None => Err("its session record names no session".into()),
    }
}

/// The scratchpads the session running as process `pid` records (#2033): its
/// `sessions/<pid>.json` under one of `configs` names it, and its transcript records each
/// `scratchpadDirectory`. Empty when any of that cannot be read: nothing is proven.
pub fn scratchpads_of(configs: &[PathBuf], pid: u32) -> Vec<PathBuf> {
    const KEY: &str = "\"scratchpadDirectory\":\"";
    let mut out = std::collections::BTreeSet::new();
    for config in configs {
        let session = std::fs::read(config.join(format!("sessions/{pid}.json")));
        let Some(sid) = session
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| Some(v.get("sessionId")?.as_str()?.to_string()))
        else {
            continue;
        };
        let Ok(projects) = std::fs::read_dir(config.join("projects")) else {
            continue;
        };
        for project in projects.flatten() {
            let Ok(file) = std::fs::File::open(project.path().join(format!("{sid}.jsonl"))) else {
                continue;
            };
            let mut lines = std::io::BufReader::new(file);
            let mut line = Vec::new();
            // A line at a time: a transcript can be hundreds of MB (#2030).
            while std::io::BufRead::read_until(&mut lines, b'\n', &mut line).is_ok_and(|n| n > 0) {
                let text = String::from_utf8_lossy(&line);
                for rest in text.split(KEY).skip(1) {
                    out.extend(rest.split('"').next().map(PathBuf::from));
                }
                line.clear();
            }
        }
    }
    out.into_iter().collect()
}

/// The encodings a directory entry named `name` could have produced: the per-char one claude
/// documents, and for a non-ASCII name also the per-UTF-8-byte one — an accented byte-pair
/// gives `--`, so both spellings must be tried before a decoding is called absent.
fn encodings(name: &str) -> Vec<String> {
    if name.is_ascii() {
        return vec![encode(name)];
    }
    let per_byte: String = name
        .as_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_alphanumeric() {
                b as char
            } else {
                '-'
            }
        })
        .collect();
    vec![encode(name), per_byte]
}

/// Whether any directory entry under `dir` encodes to `rest`, recursing a level whenever an
/// entry's encoding is a `-`-terminated prefix of `rest`. An unreadable directory answers
/// "found", and so does a non-UTF-8 entry name — its spelling cannot be disproved: a removal
/// that cannot prove a decoding absent keeps the folder.
fn decodes_in(dir: &Path, rest: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return true;
    };
    rd.flatten().any(|e| {
        let name = e.file_name();
        let Some(name) = name.to_str() else {
            return true;
        };
        let dir = e.path();
        encodings(name).iter().any(|enc| {
            enc == rest
                || (dir.is_dir()
                    && rest.len() > enc.len()
                    && rest.starts_with(enc.as_str())
                    && rest.as_bytes()[enc.len()] == b'-'
                    && decodes_in(&dir, &rest[enc.len() + 1..]))
        })
    })
}

/// Whether some existing path encodes to `name`: the leading `-` is `/`, then each `-` may be
/// a separator, a `.`, or a real dash or underscore — the directory listing settles which. A
/// name claude could not have written plainly — non-ASCII, or at the truncation length where a
/// hash joins — is unprovable and so counts as live: the folder stays.
pub fn exists(name: &str) -> bool {
    if !name.is_ascii() || name.len() >= MAX_NAME {
        return true;
    }
    name.strip_prefix('-')
        .is_some_and(|rest| !rest.is_empty() && decodes_in(Path::new("/"), rest))
}

type BeforeRemove = Box<dyn Fn(&Path) + Send + Sync>;

static BEFORE_REMOVE: std::sync::OnceLock<BeforeRemove> = std::sync::OnceLock::new();

/// What runs on a folder `remove_dead` is about to take, set once by the host: the count of
/// its transcripts' tokens (#1721). It stops no removal.
pub fn before_remove(f: impl Fn(&Path) + Send + Sync + 'static) {
    let _ = BEFORE_REMOVE.set(Box::new(f));
}

/// The folder `dir` — an exact `<root>/<enc>` — removed, returning the bytes it held; `None`
/// when it is absent or a path the name encodes still exists (a main checkout, a dash-named
/// sibling, a live agent's tree).
pub fn remove_dead(dir: &Path) -> Option<crate::tmpdir::Sizes> {
    let name = dir.file_name()?.to_string_lossy().into_owned();
    if !dir.is_dir() || exists(&name) {
        return None;
    }
    if let Some(f) = BEFORE_REMOVE.get() {
        f(dir);
    }
    let sizes = crate::tmpdir::sizes(dir);
    // lint-allow(proof): the same removal under the same proof as before; only its answer changed.
    std::fs::remove_dir_all(dir).ok().map(|_| sizes)
}

/// The leftovers a retire of `wt` takes under `[retire] transcripts = "delete"`: the exact
/// projects folder and scratch dir for `wt`'s canonical path. Empty for `keep`, a profile
/// the config does not name, or a non-claude kind.
pub fn for_agent(
    cfg: &crate::fleet_config::FleetConfig,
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
    if !claudes(prof) {
        return Vec::new();
    }
    let name = encode(&crate::scan::real(wt));
    vec![
        config_dir(&prof.unset_env, &prof.env, home, env)
            .join("projects")
            .join(&name),
        scratch.join(&name),
    ]
}

/// The operator's home dir and the real scratch root in a live run; the per-test scratch in
/// tests so nothing real is touched.
pub(crate) fn live_dirs() -> (Option<PathBuf>, PathBuf) {
    if cfg!(test) {
        let t = crate::tmpdir::base();
        return (t.clone(), t.unwrap_or_else(|| PathBuf::from("/tmp")));
    }
    (crate::tmpdir::home(), scratch_root())
}

/// `for_agent` with this process's resolution inputs (`live_dirs`) and environment, the
/// latter scrubbed under `cfg!(test)` as the spawn does.
pub fn for_agent_here(
    cfg: &crate::fleet_config::FleetConfig,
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
        let Ok((cfg, _)) = crate::fleet_config::load_in(c, machine) else {
            continue;
        };
        for p in cfg.profiles.values().filter(|p| claudes(p)) {
            dirs.insert(config_dir(&p.unset_env, &p.env, home, &env));
        }
    }
    dirs.into_iter().map(|d| d.join("projects")).collect()
}

/// Every config dir a live Claude session may be registered in: the default, the host's
/// `CLAUDE_CONFIG_DIR` and each claude profile's. Unlike `project_dirs`, which only finds
/// folders to clean, this is the proof that nobody owns a scratchpad (#1402): a checkout list
/// or a fleet.toml that does not load is `Err`, never skipped.
pub fn config_dirs(
    checkouts: Result<Vec<PathBuf>, String>,
    machine: Option<&Path>,
    home: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<Vec<PathBuf>, String> {
    let mut dirs = std::collections::BTreeSet::from([home.join(".claude")]);
    dirs.extend(
        env("CLAUDE_CONFIG_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from),
    );
    // The machine's own directory stands in for a checkout, so its profiles count with none.
    let mut checkouts = checkouts?;
    checkouts.extend(machine.map(Path::to_path_buf));
    for c in checkouts {
        // The file `load_in` reads: the checkout's own, else the machine's.
        let mut file = None;
        for f in std::iter::once(c.join(".agent-fleet/fleet.toml"))
            .chain(machine.map(|m| m.join("fleet.toml")))
        {
            if f.try_exists()
                .map_err(|e| format!("{}: {e}", f.display()))?
            {
                file = Some(f);
                break;
            }
        }
        let Some(file) = file else {
            continue;
        };
        let unread = |e: String| format!("{}: {e}", file.display());
        let table: toml::Table = std::fs::read_to_string(&file)
            .map_err(|e| unread(e.to_string()))?
            .parse()
            .map_err(|e: toml::de::Error| unread(e.to_string()))?;
        // One with host settings only names no profile, and is no `FleetConfig` to load.
        if !table.contains_key("profiles") {
            continue;
        }
        let (cfg, _) = crate::fleet_config::load_in(&c, machine).map_err(|e| format!("{e:#}"))?;
        for p in cfg.profiles.values().filter(|p| claudes(p)) {
            dirs.insert(config_dir(&p.unset_env, &p.env, home, &env));
        }
    }
    Ok(dirs.into_iter().collect())
}

/// `config_dirs` with this process's home and environment (`live_dirs`, scrubbed in tests).
pub fn config_dirs_here(
    checkouts: Result<Vec<PathBuf>, String>,
    machine: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    // No home: no dir to ask, so `live_owners` proves nothing ended.
    let Some(home) = live_dirs().0 else {
        return Ok(Vec::new());
    };
    config_dirs(checkouts, machine, &home, |v| {
        std::env::var_os(v).filter(|_| !cfg!(test))
    })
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
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Swept {
    pub count: usize,
    pub bytes: u64,
    /// Of `bytes`, what `Sizes::measured` vouches for.
    pub measured: u64,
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
                out.bytes += b.disk;
                out.measured += b.measured();
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2033: a session's scratchpads are read from its own record, and no other's.
    #[test]
    fn a_sessions_scratchpads_are_those_its_transcript_records() {
        let d = tempfile::tempdir().unwrap();
        let c = d.path();
        std::fs::create_dir_all(c.join("sessions")).unwrap();
        std::fs::create_dir_all(c.join("projects/p")).unwrap();
        std::fs::write(c.join("sessions/7.json"), r#"{"pid":7,"sessionId":"a"}"#).unwrap();
        let record = r#"{"scratchpadDirectory":"/t/a/scratchpad"}"#;
        let quoted = r#"{"out":"{\"scratchpadDirectory\":\"/t/b/scratchpad\"}"}"#;
        std::fs::write(
            c.join("projects/p/a.jsonl"),
            format!("{record}\n{quoted}\n"),
        )
        .unwrap();
        let configs = [c.to_path_buf()];
        assert_eq!(
            scratchpads_of(&configs, 7),
            [PathBuf::from("/t/a/scratchpad")]
        );
        assert!(scratchpads_of(&configs, 8).is_empty(), "no such session");
    }

    #[test]
    fn the_scratch_root_can_be_moved() {
        assert_eq!(
            scratch_root_from(Some("/x/scratch".into())),
            PathBuf::from("/x/scratch")
        );
        assert_eq!(scratch_root_from(Some("".into())), scratch_root_from(None));
    }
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
    fn cfg(src: Option<&str>) -> crate::fleet_config::FleetConfig {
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
        crate::fleet_config::FleetConfig::parse(&f).unwrap()
    }

    #[test]
    fn for_agent_attaches_only_on_delete_and_a_claude_profile() {
        let keep = cfg(None); // the "keep" default: nothing is ever attached
        let del = cfg(Some("[retire]\ntranscripts = \"delete\"\n"));
        let t = tempdir().unwrap();
        let wt = canon(&t.path().join("w")).to_string_lossy().into_owned();
        for c in [&keep, &del] {
            // None and a codex-profile agent have no claude leftovers to take.
            assert!(for_agent(c, None, &wt, t.path(), t.path(), |_| None).is_empty());
            assert!(for_agent(c, Some("x"), &wt, t.path(), t.path(), |_| None).is_empty());
        }
        assert!(for_agent(&keep, Some("sonnet"), &wt, t.path(), t.path(), |_| None).is_empty());
        let got = for_agent(&del, Some("sonnet"), &wt, t.path(), t.path(), |_| None);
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
    fn encode_turns_every_non_alphanumeric_into_a_dash() {
        assert_eq!(encode("/a/b.c/d-e"), "-a-b-c-d-e");
        assert_eq!(encode("/x"), "-x");
        assert_eq!(encode("a/b"), "a-b");
        // `/`, `.`, ` `, `_`, `:` — one `-` each, as claude writes them.
        assert_eq!(encode("/x/a b_c:d"), "-x-a-b-c-d");
    }

    #[test]
    fn the_config_dir_is_the_profile_env_then_the_inherited_env_unless_unset() {
        let home = Path::new("/home/x");
        let env = |v: &str| (v == "CLAUDE_CONFIG_DIR").then(|| "/cc".into());
        assert_eq!(
            config_dir(&[], &Default::default(), home, env),
            PathBuf::from("/cc")
        );
        let unset = vec!["CLAUDE_CONFIG_DIR".to_string()];
        assert_eq!(
            config_dir(&unset, &Default::default(), home, env),
            PathBuf::from("/home/x/.claude")
        );
        assert_eq!(
            config_dir(&[], &Default::default(), home, |_| None),
            PathBuf::from("/home/x/.claude")
        );
        let profile = [("CLAUDE_CONFIG_DIR".to_string(), "~/claude-work".to_string())]
            .into_iter()
            .collect();
        assert_eq!(
            config_dir(&[], &profile, home, env),
            PathBuf::from("/home/x/claude-work"),
            "the profile's own value wins over the inherited one"
        );
    }

    #[test]
    fn a_name_decodes_when_any_path_it_encodes_exists() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        for p in ["a-b", "c.d", "e/f", "g h", "i_j"] {
            std::fs::create_dir_all(root.join(p)).unwrap();
        }
        // `-…-a-b` decodes to `<root>/a-b` (a real dash), though `<root>/a/b` is absent.
        assert!(exists(&enc(&root.join("a-b"))));
        assert!(exists(&enc(&root.join("c.d"))));
        assert!(exists(&enc(&root.join("e/f"))));
        // A space or an underscore encodes to `-` like the separators do: the live `g h` and
        // `i_j` decode to their own names, `-…-g-h` and `-…-i-j`.
        assert!(exists(&enc(&root.join("g h"))));
        assert!(exists(&enc(&root.join("i_j"))));
        assert!(!exists(&enc(&root.join("gone"))));
        // A name with no leading dash is no absolute path's encoding.
        assert!(!exists("a-b"));
        assert!(!exists("-"));
        // A name too long for a plain decode (a hash joins at the limit), or one claude could
        // not have written in ASCII, counts as live.
        assert!(exists(&format!("-{}", "a".repeat(200))));
        assert!(exists(&format!("-{}-x", "a".repeat(199))));
        assert!(exists("-wé"));
    }

    #[test]
    fn a_live_underscore_or_space_path_keeps_the_shared_name() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        let projects = root.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        // `<root>/a-b`, `<root>/a b`, `<root>/a_b`, `<root>/a/b` and `<root>/a.b` all encode
        // to one name; while any of them lives the folder stays.
        let folder = projects.join(enc(&root.join("a-b")));
        std::fs::create_dir_all(&folder).unwrap();
        for live in ["a_b", "a b"] {
            std::fs::create_dir_all(root.join(live)).unwrap();
            assert_eq!(
                remove_dead(&folder).map(|s| s.freed),
                None,
                "{live} lives: kept"
            );
            std::fs::remove_dir_all(root.join(live)).unwrap();
        }
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        assert_eq!(remove_dead(&folder).map(|s| s.freed), None);
        std::fs::remove_dir_all(root.join("a")).unwrap();
        assert_eq!(
            remove_dead(&folder).map(|s| s.freed),
            Some(0),
            "every decoding gone"
        );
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
        assert_eq!(remove_dead(&folder).map(|s| s.freed), None);
        assert!(folder.is_dir());
        // A dash-named sibling the same name encodes keeps it too.
        std::fs::remove_dir_all(&wt).unwrap();
        std::fs::create_dir_all(root.join("a-b")).unwrap();
        assert_eq!(remove_dead(&folder).map(|s| s.freed), None);
        std::fs::remove_dir_all(root.join("a-b")).unwrap();
        // Now every decoding is gone: the folder goes and its bytes are reported.
        assert_eq!(remove_dead(&folder).map(|s| s.freed), Some(100));
        assert!(!folder.exists());
        // Absent is a no-op.
        assert_eq!(remove_dead(&folder).map(|s| s.freed), None);
    }

    #[test]
    fn remove_dead_never_follows_a_name_prefix() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        let projects = root.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        // Retiring `<root>/a` must never take the folder `<root>/a-b`, `<root>/a/b` and
        // `<root>/a.b` share under claude's encoding — one name, one folder.
        assert_eq!(enc(&root.join("a-b")), enc(&root.join("a/b")));
        assert_eq!(enc(&root.join("a-b")), enc(&root.join("a.b")));
        let gone = projects.join(enc(&root.join("a")));
        let shared = projects.join(enc(&root.join("a-b")));
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        assert_eq!(remove_dead(&gone).map(|s| s.freed), Some(0));
        assert!(shared.is_dir());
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
        // Two folders, counted in the disk blocks they held.
        assert_eq!(got.count, 2);
        assert!(got.bytes >= 30 && got.measured <= got.bytes, "{got:?}");
        assert!(!projects.join(enc(&fleet_root.join("dead-a"))).exists());
        assert!(!projects.join(enc(&fleet_root.join("dead/b"))).exists());
        assert!(projects.join(enc(&fleet_root.join("live"))).is_dir());
        assert!(projects.join(enc(&root.join("elsewhere/dead"))).is_dir());
    }

    #[test]
    fn a_root_ends_at_a_dash_boundary_never_a_prefix() {
        let d = tempdir().unwrap();
        let root = canon(d.path());
        let fleet_root = root.join("scratch");
        let projects = root.join("cfg/projects");
        std::fs::create_dir_all(&fleet_root).unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        // `<root>/scratchx` is outside root `<root>/scratch` though the names share a bare
        // prefix: only a `-` boundary decodes a path under the root.
        let inside = projects.join(enc(&fleet_root.join("dead")));
        let outside = projects.join(enc(&root.join("scratchx/dead")));
        // With a file in each: an empty folder holds no bytes on APFS.
        for f in [&inside, &outside] {
            std::fs::create_dir_all(f).unwrap();
            std::fs::write(f.join("t.jsonl"), "x").unwrap();
        }
        let got = sweep(
            std::slice::from_ref(&projects),
            std::slice::from_ref(&fleet_root),
            &std::collections::HashSet::new(),
        );
        assert_eq!((got.count, got.bytes > 0), (1, true));
        assert!(!inside.exists());
        assert!(outside.is_dir(), "outside the root's dash boundary: kept");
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
    #[test]
    fn a_live_session_whose_transcript_names_the_scratch_id_owns_it() {
        let d = tempfile::tempdir().unwrap();
        let (me, dead) = (std::process::id(), 2_000_000_000u32);
        std::fs::create_dir_all(d.path().join("sessions")).unwrap();
        std::fs::create_dir_all(d.path().join("projects/p")).unwrap();
        for (pid, sid) in [(me, "live"), (dead, "dead")] {
            std::fs::write(
                d.path().join(format!("sessions/{pid}.json")),
                format!(r#"{{"pid":{pid},"sessionId":"{sid}"}}"#),
            )
            .unwrap();
            std::fs::write(
                d.path().join(format!("projects/p/{sid}.jsonl")),
                "x /tmp/claude-1/s/777/scratchpad y",
            )
            .unwrap();
        }
        let ids = ["777".to_string(), "888".to_string()];
        let configs = [d.path().to_path_buf()];
        let owned = live_owners(&configs, &ids).unwrap();
        assert_eq!(owned, HashSet::from(["777".to_string()]));
        std::fs::write(d.path().join("projects/p/live.jsonl"), "quiet").unwrap();
        let owned = live_owners(&configs, &ids).unwrap();
        assert!(owned.is_empty(), "a dead session owns nothing");
    }

    /// #1402: macOS leaves a `.DS_Store` among the project dirs; it is not one, and reading
    /// through it proves nothing either way.
    #[test]
    fn a_file_among_the_project_dirs_leaves_ownership_proven() {
        let d = tempfile::tempdir().unwrap();
        let me = std::process::id();
        std::fs::create_dir_all(d.path().join("sessions")).unwrap();
        std::fs::create_dir_all(d.path().join("projects/p")).unwrap();
        for dir in ["sessions", "projects"] {
            std::fs::write(d.path().join(dir).join(".DS_Store"), "x").unwrap();
        }
        std::fs::write(
            d.path().join(format!("sessions/{me}.json")),
            format!(r#"{{"pid":{me},"sessionId":"live"}}"#),
        )
        .unwrap();
        std::fs::write(
            d.path().join("projects/p/live.jsonl"),
            r#"{"scratchpadDirectory":"/tmp/claude-1/s/777/scratchpad"}"#,
        )
        .unwrap();
        let ids = ["777".to_string(), "888".to_string()];
        let configs = [d.path().to_path_buf()];
        let owned = live_owners(&configs, &ids).unwrap();
        assert_eq!(owned, HashSet::from(["777".to_string()]));
    }

    #[test]
    fn a_recorded_scratchpad_on_a_later_line_outweighs_an_earlier_mention() {
        let ids = ["mine".to_string(), "other".to_string()];
        let claimed = |text: &str| {
            let mut owned = HashSet::new();
            named_in(text.as_bytes(), &ids, &mut owned).unwrap();
            owned
        };
        let record = r#"{"scratchpadDirectory":"/t/mine/scratchpad"}"#;
        assert_eq!(
            claimed(&format!("saw other\n{record}\n")),
            HashSet::from(["mine".to_string()])
        );
        assert_eq!(
            claimed("a\nsaw other\n"),
            HashSet::from(["other".to_string()])
        );
    }
}
