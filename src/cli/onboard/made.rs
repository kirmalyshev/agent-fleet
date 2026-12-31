//! What `setup` made on this machine, in `setup.json` of the data dir, and `setup --remove`, which
//! takes away only that (#1899). A pane is closed only when the process in it is proven to be the
//! one `setup` started, or its shell is the one `setup` got and runs nothing: by pid and start
//! time, never by a command line alone.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::fleet_config::MuxKind;
use crate::mux::{Mux, herdr_call};
use crate::platform;

/// A process as `setup` saw it start: a pid alone is handed out again.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Proven {
    pub pid: u32,
    pub started: DateTime<Utc>,
}

impl Proven {
    pub(crate) fn of(pid: u32) -> Option<Self> {
        let started = platform::started_exact(pid)?;
        Some(Self { pid, started })
    }

    /// Whether this very process still runs.
    pub(crate) fn alive(self) -> bool {
        Self::of(self.pid) == Some(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    Hub,
    Host,
    Coordinator,
}

impl Role {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Role::Hub => "hub",
            Role::Host => "host",
            Role::Coordinator => "coordinator",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MadePane {
    pub role: Role,
    pub pane: String,
    pub workspace: String,
    /// The pane's shell.
    #[serde(default)]
    pub shell: Option<Proven>,
    /// What `setup` started in it.
    #[serde(default)]
    pub program: Option<Proven>,
    /// `setup` typed its command into this pane itself; not so for a pane a host opened.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub typed: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Made {
    #[serde(default)]
    pub panes: Vec<MadePane>,
    /// The herdr server, when `setup` started it.
    #[serde(default)]
    pub server: Option<Proven>,
    /// The session the panes are in.
    #[serde(default)]
    pub session: String,
    /// The tmux server the panes are in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux: Option<Proven>,
    /// The multiplexer they are in: fleet.toml may say another by the time they are taken away.
    #[serde(default)]
    pub mux: Option<MuxKind>,
    /// The spawn request `setup` sent for its coordinator, when a host was to start it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("setup.json")
}

impl Made {
    pub(crate) fn load(data_dir: &Path) -> Result<Self> {
        let p = file(data_dir);
        match std::fs::read(&p) {
            Ok(b) => serde_json::from_slice(&b).with_context(|| p.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
        }
    }

    pub(crate) fn save(&self, data_dir: &Path) -> Result<()> {
        let p = file(data_dir);
        if self.panes.is_empty() && self.server.is_none() {
            return match std::fs::remove_file(&p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(e).with_context(|| format!("delete {}", p.display()))
                }
                _ => Ok(()),
            };
        }
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, &p).with_context(|| format!("replace {}", p.display()))
    }

    pub(crate) fn pane(&self, role: Role) -> Option<&MadePane> {
        self.panes.iter().find(|p| p.role == role)
    }

    pub(crate) fn put(&mut self, pane: MadePane) {
        self.panes.retain(|p| p.role != pane.role);
        self.panes.push(pane);
    }
}

/// What a recorded pane holds now.
#[derive(Debug, PartialEq)]
pub(crate) enum Stands {
    /// What `setup` started runs in it.
    Running,
    /// `setup`'s shell, with nothing in it.
    Idle,
    /// Anything else: not proven to be `setup`'s any more.
    Changed,
    /// No such pane.
    Gone,
}

/// A pane as read now: its shell, and every process under it.
#[derive(Debug, Default)]
pub(crate) struct Now {
    pub shell: Option<Proven>,
    /// The window the pane is in; only tmux says.
    pub window: Option<String>,
    pub under: Vec<Proven>,
    /// The shell waits at its prompt: no command has the pane, whatever its startup file left
    /// running behind it.
    pub at_prompt: bool,
}

/// Whether `setup` may type its command into `made`'s pane again. Typing closes nothing, so
/// after a restart, when the multiplexer brings its panes back with new shells, the pane that
/// still has `setup`'s label (`labelled`) is taken once more instead of a second one being made.
pub(crate) fn reusable(made: &MadePane, now: Option<&Now>, labelled: bool) -> bool {
    now.is_some_and(|n| {
        n.at_prompt && (labelled || (made.shell.is_some() && made.shell == n.shell))
    })
}

pub(crate) fn stands(made: &MadePane, now: Option<&Now>) -> Stands {
    let Some(now) = now else {
        return Stands::Gone;
    };
    // A pane a person moved into a window of their own is theirs.
    if now.window.as_ref().is_some_and(|w| *w != made.workspace) {
        return Stands::Changed;
    }
    if made.program.is_some_and(|p| now.under.contains(&p)) {
        Stands::Running
    } else if made.shell.is_some() && made.shell == now.shell && now.under.is_empty() {
        Stands::Idle
    } else {
        Stands::Changed
    }
}

/// `pane`'s shell and what runs under it; `None` when there is no such pane. A multiplexer that
/// cannot be asked is an error: nothing is proven then.
pub(crate) async fn read(mux: &Mux, pane: &str) -> Result<Option<Now>> {
    let got = match herdr_call(mux, "pane.process_info", json!({ "pane_id": pane })).await {
        Ok(got) => got,
        Err(e) if format!("{e:#}").contains("pane_not_found") => return Ok(None),
        Err(e) => return Err(e).context("read the pane"),
    };
    let Some(shell) = got["process_info"]["shell_pid"].as_u64() else {
        return Ok(Some(Now::default()));
    };
    let shell = shell as u32;
    let table = crate::scan::Procs::read();
    // With no table nothing would seem to run in the pane: that proves nothing.
    if !table.0.contains_key(&std::process::id()) {
        anyhow::bail!("cannot read the process table");
    }
    let under: Vec<Proven> = table
        .0
        .keys()
        .filter(|pid| **pid != shell && table.under_any(**pid, &[shell].into()))
        .filter_map(|pid| Proven::of(*pid))
        .collect();
    // herdr says which process group has the terminal; tmux does not, and then only an empty
    // shell counts.
    let at_prompt = match got["process_info"]["foreground_process_group_id"].as_u64() {
        Some(front) => front == u64::from(shell),
        None => under.is_empty(),
    };
    Ok(Some(Now {
        shell: Proven::of(shell),
        window: got["process_info"]["window_id"]
            .as_str()
            .map(str::to_string),
        under,
        at_prompt,
    }))
}

/// The tmux server `mux` reaches now.
pub(crate) async fn tmux_server(mux: &Mux) -> Option<Proven> {
    let got = herdr_call(mux, "server.pid", json!({})).await.ok()?;
    Proven::of(u32::try_from(got["pid"].as_u64()?).ok()?)
}

/// When `setup --remove` last proved this computer's host ended: a report no newer than that
/// is of a host that is gone.
const HOST_ENDED: &str = "host-ended";

pub(crate) fn note_host_ended(data_dir: &Path) -> Result<()> {
    crate::files::write_private(data_dir, HOST_ENDED, Utc::now().to_rfc3339().as_bytes())?;
    Ok(())
}

/// Whether a report of `ts` is of a host that `setup --remove` has ended since.
pub(crate) fn ended_since(data_dir: &Path, ts: DateTime<Utc>) -> bool {
    let noted = std::fs::read_to_string(data_dir.join(HOST_ENDED)).ok();
    noted
        .and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok())
        .is_some_and(|ended| ts <= ended)
}

/// Closes `made`'s pane, and waits for what ran in it to end; `slow` is told when that takes
/// long, so that a person does not watch a silent terminal.
pub(crate) async fn close(mux: &Mux, made: &MadePane, slow: impl FnOnce()) -> Result<()> {
    herdr_call(mux, "pane.close", json!({ "pane_id": made.pane })).await?;
    if !ends(made.program, SLOW).await {
        slow();
        if !ends(made.program, super::patience(END_WAIT) - SLOW).await {
            anyhow::bail!("the {} still runs after its pane closed", made.role.name())
        }
    }
    Ok(())
}

/// After this a wait is said.
pub(super) const SLOW: Duration = Duration::from_secs(5);

/// How long a program gets to end after its pane closed: a hub or a host of a busy machine
/// takes some seconds.
const END_WAIT: Duration = Duration::from_secs(60);

/// Whether `program` ends within `limit`.
async fn ends(program: Option<Proven>, limit: Duration) -> bool {
    let end = tokio::time::Instant::now() + limit;
    while program.is_some_and(Proven::alive) {
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, at: i64) -> Proven {
        Proven {
            pid,
            started: DateTime::from_timestamp(at, 0).unwrap(),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_takes_seconds_to_end_is_waited_for() {
        let mut child = std::process::Command::new("sleep")
            .arg("7")
            .spawn()
            .unwrap();
        let program = Proven::of(child.id());
        assert!(program.is_some());
        let reaped = std::thread::spawn(move || child.wait());
        assert!(!ends(program, Duration::from_millis(200)).await);
        assert!(ends(program, END_WAIT).await);
        reaped.join().unwrap().unwrap();
    }

    fn made() -> MadePane {
        MadePane {
            role: Role::Hub,
            pane: "w1:p1".into(),
            workspace: "w1".into(),
            shell: Some(p(10, 1)),
            program: Some(p(11, 2)),
            typed: false,
        }
    }

    #[test]
    fn a_pane_is_proven_by_pid_and_start_time() {
        let now = |shell, under: &[Proven]| Now {
            window: None,
            shell: Some(shell),
            under: under.to_vec(),
            at_prompt: under.is_empty(),
        };
        let at = |n: Now| stands(&made(), Some(&n));
        assert_eq!(at(now(p(10, 1), &[p(11, 2)])), Stands::Running);
        assert_eq!(at(now(p(10, 1), &[])), Stands::Idle);
        // The same pid, started again: another process.
        assert_eq!(at(now(p(10, 1), &[p(11, 9)])), Stands::Changed);
        // Something else runs in the shell that was setup's.
        assert_eq!(at(now(p(10, 1), &[p(12, 3)])), Stands::Changed);
        // Another shell under the same pane id: a multiplexer that started again.
        assert_eq!(at(now(p(10, 7), &[])), Stands::Changed);
        // What setup started, moved into another window: a person's now.
        let moved = Now {
            window: Some("@9".into()),
            ..now(p(10, 1), &[p(11, 2)])
        };
        assert_eq!(at(moved), Stands::Changed);
        assert_eq!(stands(&made(), None), Stands::Gone);
    }

    #[test]
    fn a_restored_pane_is_typed_into_again_but_never_closed() {
        let restored = Now {
            window: None,
            shell: Some(p(20, 9)),
            under: Vec::new(),
            at_prompt: true,
        };
        assert!(reusable(&made(), Some(&restored), true));
        assert!(!reusable(&made(), Some(&restored), false));
        assert_eq!(stands(&made(), Some(&restored)), Stands::Changed);
        let busy = Now {
            at_prompt: false,
            ..restored
        };
        assert!(!reusable(&made(), Some(&busy), true));
    }

    #[test]
    fn the_record_reads_back_and_goes_when_empty() {
        let d = tempfile::tempdir().unwrap();
        let mut m = Made::load(d.path()).unwrap();
        m.put(made());
        m.put(made());
        m.mux = Some(MuxKind::Tmux);
        m.save(d.path()).unwrap();
        let read = Made::load(d.path()).unwrap();
        assert_eq!((read.panes.len(), read.mux), (1, Some(MuxKind::Tmux)));
        // A field a later build adds, or an older one never wrote.
        std::fs::write(file(d.path()), r#"{"panes":[],"later":1}"#).unwrap();
        assert!(Made::load(d.path()).unwrap().server.is_none());
        Made::default().save(d.path()).unwrap();
        assert!(!file(d.path()).exists());
    }
}
