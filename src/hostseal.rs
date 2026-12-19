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

/// The key's description in the session keyring.
const DESC: &str = "agent-fleet-host-token";
/// Where `host-install` puts the root-owned token the launcher reads.
pub const SEALED: &str = "/etc/agent-fleet/host.token";

static HELD: OnceLock<String> = OnceLock::new();

/// The token the host took from its keyring at start; None when it reads its file.
pub fn held() -> Option<&'static str> {
    HELD.get().map(String::as_str)
}

/// Host start: take the sealed token, if the launcher left one, and stop others reading this
/// process. No key means the unit is not sealed: nothing changes.
pub fn adopt() {
    if let Some(t) = imp::take() {
        let _ = HELD.set(t);
        imp::undumpable();
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::DESC;
    use std::ffi::CString;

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

/// `agent-fleet host-launch`: run as root by the system unit. Reads the root-owned token,
/// seals it in a new keyring, drops to `user`, and execs this binary with `args` (`host …`).
pub fn launch(user: Option<&str>, sealed: &Path, args: &[String]) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let root = unsafe { libc::geteuid() } == 0;
    if root && user.is_none() {
        bail!("host-launch run as root needs --user: the host never runs as root");
    }
    let token =
        std::fs::read_to_string(sealed).with_context(|| format!("read {}", sealed.display()))?;
    let token = token.trim();
    if token.is_empty() {
        bail!("{} is empty", sealed.display());
    }
    imp::seal(token).context("seal the token in a session keyring")?;
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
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
        cmd.env("HOME", home).env("USER", u).env("LOGNAME", u);
    }
    Err(cmd.exec()).context("exec the host")
}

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
    let home = unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) }
        .to_string_lossy()
        .into_owned();
    Ok((pw.pw_uid, pw.pw_gid, home))
}

/// One systemd argument, quoted when it needs it.
fn quote(a: &str) -> String {
    if !a.is_empty()
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/-_.=:@,+".contains(c))
    {
        a.to_string()
    } else {
        format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// The system unit: root starts the launcher, which hands the host to `user`.
pub fn unit_text(exe: &str, user: &str, home: &str, host_args: &[String]) -> String {
    let mut line = format!(
        "{} host-launch --user {} --sealed {} -- host",
        quote(exe),
        quote(user),
        SEALED
    );
    for a in host_args {
        line.push(' ');
        line.push_str(&quote(a));
    }
    format!(
        "[Unit]\nDescription=agent-fleet host (sealed token)\nAfter=network-online.target\n\n\
         [Service]\nExecStart={line}\n\
         Environment=PATH={home}/.cargo/bin:/usr/local/bin:/usr/bin:/bin\n\
         Restart=on-failure\nRestartSec=2\n\n[Install]\nWantedBy=multi-user.target\n"
    )
}

/// `agent-fleet host-install`, run as root once per Linux host: copies the token to a
/// root-owned 0600 file and writes the system unit. It starts nothing.
pub fn install(user: &str, token_file: &Path, host_args: &[String]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if unsafe { libc::geteuid() } != 0 {
        bail!("host-install writes root-owned files: run it with sudo");
    }
    let (_, _, home) = lookup(user)?;
    let token = crate::client::read_token(token_file)?;
    let sealed = Path::new(SEALED);
    std::fs::create_dir_all(sealed.parent().unwrap())?;
    let _ = std::fs::remove_file(sealed);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(sealed)?;
    std::io::Write::write_all(&mut f, token.as_bytes())?;
    drop(f);
    std::fs::set_permissions(sealed, std::fs::Permissions::from_mode(0o600))?;
    let exe = std::env::current_exe()?;
    let unit = unit_text(&exe.display().to_string(), user, &home, host_args);
    std::fs::write("/etc/systemd/system/agent-fleet-host.service", unit)?;
    println!(
        "wrote {SEALED} (0600, root) and /etc/systemd/system/agent-fleet-host.service.\n\
         Now stop the user unit, delete the token file the host used, and run:\n  \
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
    fn the_unit_starts_the_launcher_and_quotes_arguments() {
        let u = unit_text(
            "/h/.cargo/bin/agent-fleet",
            "me",
            "/h",
            &["--session".into(), "a b".into()],
        );
        assert!(u.contains(
            "ExecStart=/h/.cargo/bin/agent-fleet host-launch --user me --sealed \
             /etc/agent-fleet/host.token -- host --session \"a b\"\n"
        ));
        assert!(
            !u.contains("User="),
            "the launcher drops privileges, not systemd"
        );
    }
}
