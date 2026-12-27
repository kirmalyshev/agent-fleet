//! A **scratch host** (#1559): an `agent-fleet host` whose data dir is disposable space, so a
//! test run. Its hub knows none of the machine's agents and trees, so it takes no multiplexer
//! it was not given and does nothing that reaches past what is disposable too.
//!
//! Not the rule of `kill::test_daemon`, on purpose (#1589): that one asks whose a process is,
//! so a bare temp root must not count there and a worktree does. Here `/tmp` counts and a
//! worktree does not: the question is only whether the data dir is thrown away.

use std::path::{Path, PathBuf};

use crate::fleet_config::MuxKind;

/// Where disposable space is: the temp roots, and the fleet's per-agent scratch base of this
/// process's `HOME` and of the user's own (a test run moves `HOME`). `$TMPDIR` is not read.
fn roots() -> Vec<PathBuf> {
    ["/tmp", "/var/tmp", "/var/folders"]
        .into_iter()
        .map(PathBuf::from)
        .chain(crate::tmpdir::cache_base())
        .chain(users_home().map(|h| {
            h.join(crate::platform::FACTS.caches)
                .join("agent-fleet")
                .join("tmp")
        }))
        .collect()
}

/// The home the system's user database names, whatever `HOME` says.
fn users_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a zeroed passwd is a valid out-parameter.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0u8; 16384];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: getuid only reads; the buffers outlive the call and the read of `pw_dir`.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut out,
        )
    };
    if rc != 0 || out.is_null() || pw.pw_dir.is_null() {
        return None;
    }
    // SAFETY: `pw_dir` is a NUL-terminated string in `buf`.
    let dir = unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

/// The disposable root `dir` lies in, both canonical. `None`, also for a path that does not
/// resolve: not proven disposable.
fn root_in(dir: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let dir = dir.canonicalize().ok()?;
    roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .find(|r| dir.starts_with(r))
}

/// `Some(root)` when `dir` is disposable.
pub fn disposable(dir: &Path) -> Option<PathBuf> {
    root_in(dir, &roots())
}

/// Whether `dir` is a disposable directory of its own. `/tmp` itself is none: it is also where
/// tmux keeps the sockets of the live server.
pub(crate) fn disposable_of_its_own(dir: &Path) -> bool {
    disposable(dir).is_some_and(|root| dir.canonicalize().is_ok_and(|dir| dir != root))
}

/// Why a scratch host may not start on this multiplexer. `socket_flag`: `--herdr-socket` was on
/// the command line, not taken from `HERDR_SOCKET_PATH`.
pub fn refuse_mux(
    kind: MuxKind,
    socket_flag: bool,
    tmux_tmpdir: Option<&Path>,
    config_dir: Option<&Path>,
) -> Option<String> {
    let why = match kind {
        MuxKind::Herdr if !socket_flag => {
            "the herdr socket comes from HERDR_SOCKET_PATH, which may be the live one: unset it, \
             or name the socket with --herdr-socket"
        }
        // A tmux server of its own: the server's name comes from the instance alone.
        MuxKind::Tmux if !tmux_tmpdir.is_some_and(disposable_of_its_own) => {
            "TMUX_TMPDIR names no disposable directory of its own, so the tmux server may be the \
             live one: set TMUX_TMPDIR=$(mktemp -d); no flag allows it"
        }
        MuxKind::Orca => "this machine has one Orca, the live one: no flag allows it",
        MuxKind::T3Code if config_dir.and_then(disposable).is_none() => {
            "AGENT_FLEET_CONFIG_DIR is not disposable, so its [t3code] may name the live one: no \
             flag allows it"
        }
        MuxKind::HerdrApp if config_dir.and_then(disposable).is_none() => {
            "AGENT_FLEET_CONFIG_DIR is not disposable, so its core_socket may name the live Core: \
             no flag allows it"
        }
        _ => return None,
    };
    Some(why.to_string())
}

/// The one line a scratch host prints at start.
pub fn notice(data_dir: &Path, root: &Path) -> String {
    format!(
        "agent-fleet host: SCRATCH host, its data dir {} is inside {}: no disk sweep, \
         self-update, stopping of orphans, release of dead locks, quota probe, coordinator \
         rotation or orphan-PR close, and no connected repo outside disposable space",
        data_dir.display(),
        root.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The live host is never taken for a scratch one.
    #[test]
    fn only_a_data_dir_inside_a_root_is_disposable() {
        let t = tempfile::tempdir().unwrap();
        let at = |p: &str| {
            let p = t.path().join(p);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let roots = [at("tmp"), at("home/u/.cache/agent-fleet/tmp")];
        let linux = at("home/u/.local/share/agent-fleet");
        let mac = at("Users/u/Library/Application Support/agent-fleet");
        let named = at("home/u/.local/share/agent-fleet/instances/x");
        // A link under a temp root to the real data dir is judged by where it leads.
        let link = t.path().join("tmp/link");
        std::os::unix::fs::symlink(&linux, &link).unwrap();
        // A sibling of a root by name, and the scratch base a TMPDIR may point into.
        let beside = at("tmp-beside/agent-fleet");
        at("home/u/.cache/agent-fleet/tmp/s/a");
        let gone = t.path().join("tmp/not-there");
        for dir in [&linux, &mac, &named, &link, &beside, &gone] {
            assert_eq!(root_in(dir, &roots), None, "{}", dir.display());
        }
        for dir in ["tmp/x", "home/u/.cache/agent-fleet/tmp/s/a/h"] {
            assert!(root_in(&at(dir), &roots).is_some(), "{dir}");
        }
    }

    #[test]
    fn this_machines_real_data_dir_is_not_disposable() {
        let home = users_home().unwrap();
        assert!(!roots().iter().any(|r| home.starts_with(r)) || home.starts_with("/tmp"));
        if let Ok(p) = crate::client::Paths::base()
            && p.starts_with(&home)
            && p.exists()
            && !home.starts_with("/tmp")
        {
            assert_eq!(disposable(&p), None);
        }
    }

    #[test]
    fn a_scratch_host_takes_no_multiplexer_it_was_not_given() {
        let t = tempfile::tempdir().unwrap();
        let own = t.path().join("tmux");
        std::fs::create_dir(&own).unwrap();
        let tmp = Path::new("/tmp");
        let real = Path::new("/");
        for (kind, flag, tmux, config, refused) in [
            (MuxKind::Herdr, false, None, None, true),
            (MuxKind::Herdr, true, None, None, false),
            (MuxKind::Tmux, true, None, None, true),
            (MuxKind::Tmux, false, Some(tmp), None, true),
            (MuxKind::Tmux, false, Some(real), None, true),
            (MuxKind::Tmux, false, Some(own.as_path()), None, false),
            (MuxKind::Orca, true, Some(own.as_path()), None, true),
            (MuxKind::T3Code, true, None, Some(real), true),
            (MuxKind::T3Code, false, None, Some(own.as_path()), false),
            (MuxKind::HerdrApp, true, None, None, true),
            (MuxKind::HerdrApp, true, None, Some(real), true),
            (MuxKind::HerdrApp, false, None, Some(own.as_path()), false),
        ] {
            assert_eq!(
                refuse_mux(kind, flag, tmux, config).is_some(),
                refused,
                "{kind:?} {flag} {tmux:?} {config:?}"
            );
        }
    }
}
