//! The host's token kept out of its agents' reach (#547). The host runs as the agents' Unix
//! user, so a token file it can read, they can read. On Linux a root-run launcher
//! (`host-launch`) reads a root-owned file, puts the token in a new anonymous session keyring
//! as a possessor-only key, drops to the user and execs the host. The host takes the key once
//! at start (`adopt`), revokes it, and turns its process non-dumpable. A same-uid process
//! outside that session cannot read, search or list the key, and cannot read the host's memory.
//! Not Linux: no keyring; the host reads its token file as before.

use anyhow::{Context, Result, bail};
use std::path::Path;
use std::sync::OnceLock;

/// Where `host-install` puts the root-owned token the launcher reads.
pub const SEALED: &str = "/etc/agent-fleet/host.token";
/// The copy of this binary the unit runs as root, in a directory only root can write.
pub const LAUNCHER: &str = "/usr/local/libexec/agent-fleet/agent-fleet";

static HELD: OnceLock<String> = OnceLock::new();

/// The token the host took from its keyring at start; None when it reads its file.
pub fn held() -> Option<&'static str> {
    HELD.get().map(String::as_str)
}

/// Host start: stop others reading this process, then take the sealed token if the launcher
/// left one. No key means the unit is not sealed: the host keeps reading its token file.
pub fn adopt() {
    // First and always: the exec after setuid left the process dumpable.
    imp::undumpable();
    match imp::take() {
        Some(t) => {
            let _ = HELD.set(t);
        }
        None if cfg!(target_os = "linux") => eprintln!(
            "agent-fleet host: token read from a file its agents can read; see `host-install` (#547)"
        ),
        None => {}
    }
}

/// Stops others of this user reading this process or taking a descriptor of it (Linux). A program
/// it starts can be read again: that undoes it.
pub fn hide() {
    imp::undumpable();
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::CString;

    /// The key's description in the session keyring.
    const DESC: &str = "agent-fleet-host-token";

    const SESSION: libc::c_long = -3; // KEY_SPEC_SESSION_KEYRING
    const JOIN_SESSION: libc::c_long = 1;
    const REVOKE: libc::c_long = 3;
    const SETPERM: libc::c_long = 5;
    const SEARCH: libc::c_long = 10;
    const READ: libc::c_long = 11;
    /// Possessor: every right; user, group, other: none.
    const POSSESSOR_ONLY: libc::c_long = 0x3f00_0000;

    fn last() -> std::io::Error {
        std::io::Error::last_os_error()
    }

    /// Join a new anonymous session keyring and put `token` in it, possessor-only.
    pub fn seal(token: &str) -> std::io::Result<()> {
        unsafe {
            if libc::syscall(
                libc::SYS_keyctl,
                JOIN_SESSION,
                std::ptr::null::<libc::c_char>(),
            ) < 0
            {
                return Err(last());
            }
            let desc = CString::new(DESC).unwrap();
            let id = libc::syscall(
                libc::SYS_add_key,
                c"user".as_ptr(),
                desc.as_ptr(),
                token.as_ptr(),
                token.len(),
                SESSION,
            );
            if id < 0 {
                return Err(last());
            }
            if libc::syscall(libc::SYS_keyctl, SETPERM, id, POSSESSOR_ONLY) < 0 {
                return Err(last());
            }
        }
        Ok(())
    }

    /// Read the key from this session's keyring, then revoke it so a child cannot.
    pub fn take() -> Option<String> {
        unsafe {
            let desc = CString::new(DESC).unwrap();
            let id = libc::syscall(
                libc::SYS_keyctl,
                SEARCH,
                SESSION,
                c"user".as_ptr(),
                desc.as_ptr(),
                0,
            );
            if id < 0 {
                return None;
            }
            let mut buf = vec![0u8; 4096];
            let n = libc::syscall(libc::SYS_keyctl, READ, id, buf.as_mut_ptr(), buf.len());
            let _ = libc::syscall(libc::SYS_keyctl, REVOKE, id);
            if n < 0 || n as usize > buf.len() {
                return None;
            }
            buf.truncate(n as usize);
            String::from_utf8(buf).ok().filter(|t| !t.trim().is_empty())
        }
    }

    pub fn undumpable() {
        unsafe {
            libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    pub fn seal(_: &str) -> std::io::Result<()> {
        Err(std::io::Error::other("kernel keyrings are Linux only"))
    }
    pub fn take() -> Option<String> {
        None
    }
    pub fn undumpable() {}
}

/// `agent-fleet host-launch`: run as root by the system unit, from the root-owned copy of the
/// binary. Reads the root-owned token, seals it in a new keyring, drops to `user`, and only
/// then execs `exe` (the user's binary: never run as root) with `args`.
pub fn launch(user: Option<&str>, sealed: &Path, exe: &Path, args: &[String]) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;
    let root = unsafe { libc::geteuid() } == 0;
    if root && user.is_none() {
        bail!("host-launch run as root needs --user: the host never runs as root");
    }
    let m = std::fs::metadata(sealed).with_context(|| format!("read {}", sealed.display()))?;
    if root && (m.uid() != 0 || m.mode() & 0o077 != 0) {
        bail!("{} must be root-owned and mode 0600", sealed.display());
    }
    let token =
        std::fs::read_to_string(sealed).with_context(|| format!("read {}", sealed.display()))?;
    let token = token.trim();
    if token.is_empty() {
        bail!("{} is empty", sealed.display());
    }
    imp::seal(token).context("seal the token in a session keyring")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    if let (true, Some(u)) = (root, user) {
        let (uid, gid, home) = lookup(u)?;
        let name = std::ffi::CString::new(u)?;
        unsafe {
            if libc::initgroups(name.as_ptr(), gid as _) != 0
                || libc::setgid(gid) != 0
                || libc::setuid(uid) != 0
            {
                bail!("drop to {u}: {}", std::io::Error::last_os_error());
            }
        }
        cmd.env("HOME", home)
            .env("USER", u)
            .env("LOGNAME", u)
            .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"));
    }
    Err(cmd.exec()).context("exec the host")
}

/// A user's uid, gid and home. Never root: the host does not run as root.
fn lookup(user: &str) -> Result<(u32, u32, String)> {
    let c = std::ffi::CString::new(user)?;
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0u8; 16384];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwnam_r(
            c.as_ptr(),
            &mut pw,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut out,
        )
    };
    if rc != 0 || out.is_null() {
        bail!("no user {user}");
    }
    if pw.pw_uid == 0 {
        bail!("{user} is uid 0: the host never runs as root");
    }
    let home = unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) }
        .to_string_lossy()
        .into_owned();
    Ok((pw.pw_uid, pw.pw_gid, home))
}

/// One systemd word in double quotes: `\`, `"`, `%` and `$` escaped, a control character refused.
fn quote(a: &str) -> Result<String> {
    if a.chars().any(char::is_control) {
        bail!("{a:?} has a control character: it cannot go in a unit file");
    }
    Ok(format!(
        "\"{}\"",
        a.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
    ))
}

/// The system unit. Root runs `launcher`, a root-owned copy of this binary at a path only
/// root can write; the launcher hands `exe` (the user's binary) to `user` after dropping
/// privileges. `hub` is pinned: a sealed host never reads the hub's address from a data
/// directory its agents can write, or they could send the token to themselves.
pub fn unit_text(
    launcher: &str,
    exe: &str,
    user: &str,
    home: &str,
    hub: &str,
    host_args: &[String],
) -> Result<String> {
    let mut words = vec![
        quote(launcher)?,
        "host-launch".into(),
        "--user".into(),
        quote(user)?,
        "--sealed".into(),
        quote(SEALED)?,
        "--exe".into(),
        quote(exe)?,
        "--".into(),
        "--hub".into(),
        quote(hub)?,
        "host".into(),
    ];
    for a in host_args {
        words.push(quote(a)?);
    }
    // Homebrew's programs, this one among them, are under its own prefix.
    let brew = exe
        .strip_suffix("/opt/agent-fleet/bin/agent-fleet")
        .map_or_else(String::new, |prefix| format!("{prefix}/bin:"));
    let path = quote(&format!(
        "PATH={brew}{home}/.cargo/bin:/usr/local/bin:/usr/bin:/bin"
    ))?;
    // With tmux the host starts the tmux server, so that server is in the unit's control group.
    // By default systemd ends the whole group on a stop, failure or restart (self-update is one),
    // and every agent in tmux with it.
    Ok(format!(
        "[Unit]\nDescription=agent-fleet host (sealed token)\nAfter=network-online.target\n\n\
         [Service]\nExecStart={}\nEnvironment={path}\n\
         Restart=on-failure\nRestartSec=2\nKillMode=process\n\n[Install]\nWantedBy=multi-user.target\n",
        words.join(" ")
    ))
}

/// A directory only root can write, made if missing: it and every ancestor up to `/` must be
/// owned by root and not group- or other-writable, or whoever can write one could swap what
/// root later runs or reads from it.
fn root_dir(d: &Path) -> Result<()> {
    std::fs::create_dir_all(d)?;
    match writable_ancestor(d, 0, Path::new("/"))? {
        None => Ok(()),
        Some(bad) => bail!(
            "{} must be owned by root and not writable by group or others (it is on the path to {})",
            bad.display(),
            d.display()
        ),
    }
}

/// The first of `d` (symlinks resolved) and its ancestors, down from `top`, that is not
/// owned by `owner` or that group or others can write.
fn writable_ancestor(d: &Path, owner: u32, top: &Path) -> Result<Option<std::path::PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    for dir in std::fs::canonicalize(d)?.ancestors() {
        if !dir.starts_with(top) {
            break;
        }
        let m = std::fs::metadata(dir)?;
        if m.uid() != owner || m.mode() & 0o022 != 0 {
            return Ok(Some(dir.to_path_buf()));
        }
    }
    Ok(None)
}

/// The source token: a regular file the user owns, opened without following a symlink.
fn read_source(path: &Path, uid: u32) -> Result<String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open {} (a symlink is refused)", path.display()))?;
    let m = f.metadata()?;
    if !m.is_file() || m.uid() != uid {
        bail!(
            "{} must be a regular file owned by the host's user",
            path.display()
        );
    }
    let mut t = String::new();
    f.read_to_string(&mut t)?;
    let t = t.trim().to_string();
    if t.is_empty() {
        bail!("{} is empty", path.display());
    }
    Ok(t)
}

/// `agent-fleet host-install`, run as root once per Linux host. `token_file` is the host's
/// own minted `host:<name>` token (not the shared one), `hub` the hub's address. It copies
/// the token to a root-owned 0600 file, this binary to a root-owned path the unit runs as
/// root, and writes the system unit. It starts nothing.
pub fn install(user: &str, token_file: &Path, hub: &str, host_args: &[String]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if !cfg!(target_os = "linux") {
        bail!(
            "host-install is Linux only: there is no kernel keyring here (see docs/PROTOCOL.md, Who can post as a host)"
        );
    }
    if unsafe { libc::geteuid() } != 0 {
        bail!("host-install writes root-owned files: run it with sudo");
    }
    let (uid, _, home) = lookup(user)?;
    let token = read_source(token_file, uid)?;
    let exe = crate::cmdline::this_exe()?;
    let launcher = Path::new(LAUNCHER);
    let unit = unit_text(
        LAUNCHER,
        &exe.display().to_string(),
        user,
        &home,
        hub,
        host_args,
    )?;
    let sealed = Path::new(SEALED);
    root_dir(sealed.parent().unwrap())?;
    root_dir(launcher.parent().unwrap())?;
    let _ = std::fs::remove_file(sealed);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(sealed)?;
    std::io::Write::write_all(&mut f, token.as_bytes())?;
    drop(f);
    let tmp = launcher.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(&exe, &tmp)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, launcher)?;
    std::fs::write("/etc/systemd/system/agent-fleet-host.service", unit)?;
    println!(
        "wrote {SEALED} (0600, root), {LAUNCHER} (root's copy of this binary) and \
         /etc/systemd/system/agent-fleet-host.service.\nNow stop and disable the host's user unit, \
         delete the host token file you passed (only that file), and run:\n  \
         systemctl daemon-reload && systemctl enable --now agent-fleet-host"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_token_is_read_once_and_only_by_its_session() {
        // Keyring credentials belong to the calling thread (a child inherits them), so the
        // outside thread starts first and only looks after the host thread sealed.
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let outside = std::thread::spawn(move || wait.recv().ok().and_then(|_| imp::take()));
        let host = std::thread::spawn(move || {
            if imp::seal("sekrit").is_err() {
                return None; // keyctl refused (a sandbox): nothing to prove here
            }
            go.send(()).unwrap();
            Some((imp::take(), imp::take()))
        })
        .join()
        .unwrap();
        let outside = outside.join().unwrap();
        if let Some((first, second)) = host {
            assert_eq!(outside, None, "a thread outside the session sees no key");
            assert_eq!(first.as_deref(), Some("sekrit"));
            assert_eq!(second, None, "taking revokes it");
        }
    }

    #[test]
    fn a_launcher_path_is_refused_when_any_ancestor_is_writable_by_others() {
        use std::os::unix::fs::PermissionsExt;
        let me = unsafe { libc::geteuid() };
        let t = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(t.path()).unwrap();
        let (a, b) = (top.join("a"), top.join("a/b"));
        std::fs::create_dir_all(&b).unwrap();
        let mode = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m));
        for d in [&top, &a, &b] {
            mode(d, 0o755).unwrap();
        }
        assert_eq!(writable_ancestor(&b, me, &top).unwrap(), None);
        // An ancestor, not the leaf, is group-writable.
        mode(&a, 0o775).unwrap();
        assert_eq!(writable_ancestor(&b, me, &top).unwrap(), Some(a.clone()));
        mode(&a, 0o755).unwrap();
        // The topmost directory is other-writable.
        mode(&top, 0o757).unwrap();
        assert_eq!(writable_ancestor(&b, me, &top).unwrap(), Some(top.clone()));
        mode(&top, 0o755).unwrap();
        // Owned by someone else (root, unless this test runs as root).
        if me != 0 {
            assert_eq!(writable_ancestor(&b, 0, &top).unwrap(), Some(b.clone()));
        }
    }

    #[test]
    fn a_homebrew_units_path_holds_its_prefix() {
        let exe = "/b/opt/agent-fleet/bin/agent-fleet";
        let u = unit_text(LAUNCHER, exe, "me", "/h", "http://127.0.0.1:7777", &[]).unwrap();
        assert!(u.contains("PATH=/b/bin:/h/.cargo/bin:"), "{u}");
    }

    #[test]
    fn the_unit_runs_the_root_launcher_pins_the_hub_and_quotes() {
        let u = unit_text(
            LAUNCHER,
            "/h/.cargo/bin/agent-fleet",
            "me",
            "/h",
            "http://127.0.0.1:7777",
            &["--session".into(), "a b%$".into()],
        )
        .unwrap();
        assert!(u.contains(
            "ExecStart=\"/usr/local/libexec/agent-fleet/agent-fleet\" host-launch --user \"me\" \
             --sealed \"/etc/agent-fleet/host.token\" --exe \"/h/.cargo/bin/agent-fleet\" -- \
             --hub \"http://127.0.0.1:7777\" host \"--session\" \"a b%%$$\"\n"
        ), "{u}");
        assert!(
            !u.contains("User="),
            "the launcher drops privileges, not systemd"
        );
        assert!(quote("a\nb").is_err());
    }

    #[test]
    fn a_restart_of_the_sealed_unit_leaves_the_agents_in_tmux() {
        let u = unit_text(LAUNCHER, "/h/agent-fleet", "me", "/h", "http://h:1", &[]).unwrap();
        // The host starts the tmux server: under systemd's default it would end with the unit.
        let service = u.split("[Service]").nth(1).unwrap();
        assert!(service.contains("\nKillMode=process\n"), "{u}");
    }
}
