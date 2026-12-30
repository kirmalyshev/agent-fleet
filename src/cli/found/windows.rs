//! Which tmux pane or Orca terminal a process the scan found sits in (#2193). It only reads: no
//! text of a window is asked for.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::mux::Mux;

/// The most one `tmux` server may take to list its panes.
const TMUX_TIMEOUT: Duration = Duration::from_secs(5);

/// Where a window is, in words only its terminal program reads.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "in", rename_all = "lowercase")]
pub(crate) enum Window {
    /// A pane number alone repeats on every server.
    Tmux { socket: String, pane: String },
    /// Orca's `paneKey`: its terminal's address changes with a restart.
    Orca { pane_key: String },
}

#[derive(Clone, Debug)]
pub(crate) struct Placed {
    pub window: Window,
    pub title: Option<String>,
}

/// One window as its terminal program lists it: the shell in it, and for tmux its terminal.
#[derive(Debug)]
pub(crate) struct Shell {
    pid: u32,
    tty: Option<PathBuf>,
    window: Window,
    title: Option<String>,
}

/// The windows of `pids`, and why a terminal program that should know did not say.
pub(crate) async fn of(
    pids: &[u32],
    instance: &str,
) -> (BTreeMap<u32, Placed>, Vec<(&'static str, String)>) {
    let mut failed = Vec::new();
    let mut shells = Vec::new();
    if pids.is_empty() {
        return (BTreeMap::new(), failed);
    }
    for socket in tmux_sockets(pids) {
        match tmux_panes(&socket).await {
            Ok(panes) => shells.extend(panes),
            Err(why) => failed.push(("tmux", format!("{}: {why}", socket.display()))),
        }
    }
    // Orca is asked only when a process says it runs in one of its terminals.
    let marked = |&pid: &u32| crate::scan::env_value(pid, "ORCA_PANE_KEY").is_some();
    if pids.iter().any(marked) {
        match Mux::orca(crate::mux::ORCA_BIN, instance) {
            Mux::Orca(orca) => match orca.shells().await {
                Ok(found) => shells.extend(found.into_iter().map(|(pid, key, title)| Shell {
                    pid,
                    tty: None,
                    window: Window::Orca { pane_key: key },
                    title,
                })),
                Err(e) => failed.push(("orca", format!("{e:#}"))),
            },
            _ => unreachable!("Mux::orca is Orca"),
        }
    }
    let procs = crate::scan::Procs::read();
    let parents = procs.0.iter().map(|(&pid, p)| (pid, p.ppid)).collect();
    let placed = place(
        pids,
        &parents,
        &shells,
        |pid| crate::scan::env_value(pid, "ORCA_PANE_KEY"),
        crate::platform::terminal_of,
    );
    (placed, failed)
}

/// A process is in a window when the window's shell is the process or above it, and the window
/// is proven to be its own: tmux's by the terminal, Orca's by the `paneKey` it was given. Both
/// marks alone are inherited. The nearest such shell wins: a tmux inside an Orca terminal.
fn place(
    pids: &[u32],
    parents: &HashMap<u32, u32>,
    shells: &[Shell],
    pane_key: impl Fn(u32) -> Option<String>,
    terminal: impl Fn(u32) -> Option<PathBuf>,
) -> BTreeMap<u32, Placed> {
    let mut out = BTreeMap::new();
    for &pid in pids {
        let (key, tty) = (pane_key(pid), terminal(pid));
        let mut at = pid;
        let mut seen = BTreeSet::new();
        while at > 1 && seen.insert(at) {
            let own = shells.iter().find(|s| {
                s.pid == at
                    && match &s.window {
                        Window::Tmux { .. } => tty.is_some() && s.tty == tty,
                        Window::Orca { pane_key } => key.as_ref() == Some(pane_key),
                    }
            });
            if let Some(s) = own {
                out.insert(
                    pid,
                    Placed {
                        window: s.window.clone(),
                        title: s.title.clone(),
                    },
                );
                break;
            }
            let Some(&up) = parents.get(&at) else { break };
            at = up;
        }
    }
    out
}

/// Every tmux server of this user that can be found: the sockets in the usual folders, and the
/// ones the processes name (`-S`, or another `TMUX_TMPDIR`).
fn tmux_sockets(pids: &[u32]) -> BTreeSet<PathBuf> {
    // SAFETY: getuid takes nothing and cannot fail.
    let user = format!("tmux-{}", unsafe { libc::getuid() });
    let mut folders = vec![PathBuf::from("/tmp")];
    folders.extend(std::env::var_os("TMUX_TMPDIR").map(PathBuf::from));
    let listed = folders
        .iter()
        .filter_map(|d| std::fs::read_dir(d.join(&user)).ok())
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()));
    let named = pids.iter().filter_map(|&pid| {
        let tmux = crate::scan::env_value(pid, "TMUX")?;
        Some(PathBuf::from(tmux.split(',').next()?))
    });
    listed
        .chain(named)
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect()
}

/// The panes of the server at `socket`; none when no server is behind it any more.
async fn tmux_panes(socket: &Path) -> Result<Vec<Shell>, String> {
    let run = tokio::process::Command::new("tmux")
        // Else a title loses its letters under an empty `LANG` (#2246).
        .arg("-u")
        .arg("-S")
        .arg(socket)
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_pid} #{pane_tty} #{pane_id} #{host} #{host_short} #{pane_title}",
        ])
        .env_remove("TMUX")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(TMUX_TIMEOUT, run)
        .await
        .map_err(|_| format!("no answer in {TMUX_TIMEOUT:?}"))?
        .map_err(|e| format!("run tmux: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return match crate::mux::tmux_server_gone(&why) {
            true => Ok(Vec::new()),
            false => Err(why),
        };
    }
    let socket = socket.display().to_string();
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut f = line.splitn(6, ' ');
            let pid = f.next()?.parse().ok()?;
            let tty = Some(PathBuf::from(f.next()?));
            let pane = f.next()?.to_string();
            // tmux titles a pane with the machine's name until a program sets one.
            let (host, short) = (f.next()?, f.next()?);
            let title = f
                .next()
                .filter(|t| !t.is_empty() && *t != host && *t != short)
                .map(str::to_string);
            Some(Shell {
                pid,
                tty,
                window: Window::Tmux {
                    socket: socket.clone(),
                    pane,
                },
                title,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(pid: u32, window: Window, tty: &str) -> Shell {
        Shell {
            pid,
            tty: (!tty.is_empty()).then(|| tty.into()),
            window,
            title: Some(format!("of {pid}")),
        }
    }

    fn tmux(socket: &str) -> Window {
        Window::Tmux {
            socket: socket.into(),
            pane: "%0".into(),
        }
    }

    #[test]
    fn only_a_proven_window_takes_a_process() {
        // 10 and 20 are shells; 11 and 21 the agents in them; 30 left its terminal.
        let parents = HashMap::from([(10, 1), (11, 10), (20, 1), (21, 20), (30, 10)]);
        let orca = Window::Orca {
            pane_key: "tab:leaf".into(),
        };
        let shells = [
            shell(10, tmux("/a"), "/dev/pts/1"),
            shell(20, orca.clone(), ""),
        ];
        let tty = |pid| (pid != 30).then(|| PathBuf::from("/dev/pts/1"));
        // 11 has the key too, inherited: it is not under that terminal's shell.
        let key = |pid| (pid != 30).then(|| "tab:leaf".to_string());
        let got = place(&[11, 21, 30], &parents, &shells, key, tty);
        assert_eq!(got[&11].window, tmux("/a"));
        assert_eq!(got[&21].window, orca);
        assert!(
            !got.contains_key(&30),
            "under the shell, not on its terminal"
        );

        let none = place(&[21], &parents, &shells, |_| None, tty);
        assert!(none.is_empty(), "under Orca's shell without its key");
    }

    #[tokio::test]
    async fn a_server_that_ends_under_the_look_is_gone_not_failed() {
        if std::process::Command::new("tmux")
            .arg("-V")
            .output()
            .is_err()
        {
            assert!(
                std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
                "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
            );
            eprintln!("no tmux: skipped");
            return;
        }
        let d = crate::test_watch::short_dir();
        let socket = d.path().join("s");
        let server = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || drop(server.accept()));
        assert!(tmux_panes(&socket).await.unwrap().is_empty());
    }

    /// Two servers hand out `%0` each: the socket says which.
    #[tokio::test]
    async fn two_tmux_servers_with_the_same_pane_number() {
        if std::process::Command::new("tmux")
            .arg("-V")
            .output()
            .is_err()
        {
            assert!(
                std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
                "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
            );
            eprintln!("no tmux: skipped");
            return;
        }
        let d = crate::test_watch::short_dir();
        let run = |socket: &Path, args: &[&str]| {
            let ok = std::process::Command::new("tmux")
                .arg("-S")
                .arg(socket)
                .args(["-f", "/dev/null"])
                .args(args)
                .env_remove("TMUX")
                .status()
                .unwrap();
            assert!(ok.success(), "{args:?}");
        };
        let sockets = [d.path().join("a"), d.path().join("b")];
        let empty = d.path().join("c");
        let watch = crate::test_watch::Watch::new();
        for s in sockets.iter().chain([&empty]) {
            watch.tmux(s);
        }
        watch.folder(d.path());
        let mut shells = Vec::new();
        for s in &sockets {
            run(s, &["new-session", "-d", "sleep 30"]);
            shells.extend(tmux_panes(s).await.unwrap());
        }
        assert!(shells.iter().all(|s| s.title.is_none()), "{shells:?}");
        // tmux names a pane's process before that process has taken its terminal.
        let until = std::time::Instant::now() + Duration::from_secs(10);
        let taken = |s: &Shell| crate::platform::terminal_of(s.pid) == s.tty;
        while !shells.iter().all(taken) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let pids: Vec<u32> = shells.iter().map(|s| s.pid).collect();
        let got = place(
            &pids,
            &HashMap::new(),
            &shells,
            |_| None,
            crate::platform::terminal_of,
        );
        for s in &sockets {
            run(s, &["kill-server"]);
        }
        assert_eq!(got.len(), 2, "{shells:?}");
        for (pid, socket) in pids.iter().zip(&sockets) {
            let Window::Tmux { socket: at, pane } = &got[pid].window else {
                panic!("not tmux");
            };
            assert_eq!(at, &socket.display().to_string());
            assert_eq!(pane, "%0");
        }
        run(
            &empty,
            &["start-server", ";", "set", "-g", "exit-empty", "off"],
        );
        let none = tmux_panes(&empty).await;
        run(&empty, &["kill-server"]);
        assert!(none.unwrap().is_empty(), "a server with no session");
        // The socket file of a server that ended is not a source that failed.
        assert!(tmux_panes(&sockets[0]).await.unwrap().is_empty());
    }
}
