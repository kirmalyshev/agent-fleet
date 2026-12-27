//! The host notes the coordinator's session while it sees it in its pane (#2409): a person may
//! send it to the background with no rotation or move, and the pane then tells no session.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::Host;
use crate::seat::{At, Read, Seat};

/// The longest one look takes; a failed one changes nothing in the list.
const LOOK_LIMIT: Duration = Duration::from_secs(10);
/// A look longer than this is said.
const SLOW: Duration = Duration::from_secs(1);

impl Host {
    /// Starts a look at the coordinator this host runs, unless one is under way. Nothing waits
    /// for it: the loop that asks goes on.
    pub(crate) fn note_coordinator(self: &Arc<Self>) {
        if self.noting.swap(true, Ordering::SeqCst) {
            return;
        }
        let noting = Noting(self.clone());
        tokio::spawn(async move {
            let began = Instant::now();
            if let Err(e) = look(noting, began + LOOK_LIMIT).await {
                eprintln!("agent-fleet host: note of the coordinator: {e:#}");
            }
            if began.elapsed() > SLOW {
                eprintln!(
                    "agent-fleet host: note of the coordinator took {} ms",
                    began.elapsed().as_millis()
                );
            }
        });
    }

    /// The pane of the root coordinator, where this host runs it and it sits at home: nothing of
    /// a coordinator in a chat is noted.
    pub(crate) fn coordinator_pane(&self) -> Option<String> {
        if !matches!(
            crate::seat::read(&self.cfg.data_dir),
            Read::Missing | Read::Seat(Seat { at: At::Home, .. })
        ) {
            return None;
        }
        let view = self.view().ok()?;
        let root = view.state.coordinator()?;
        self.pane_of(root)
    }
}

/// Held until a look's work has ended, however it ends: no two run at once.
struct Noting(Arc<Host>);

impl Drop for Noting {
    fn drop(&mut self) {
        self.0.noting.store(false, Ordering::SeqCst);
    }
}

async fn look(noting: Noting, until: Instant) -> Result<()> {
    let host = &noting.0;
    let Some(pane) = host.coordinator_pane() else {
        return Ok(());
    };
    let asked = crate::ended::shell_of(&host.cfg.mux, &pane);
    let Some(shell) = tokio::time::timeout_at(until.into(), asked).await?? else {
        return Ok(());
    };
    let data = host.cfg.data_dir.clone();
    // The process table and the program's records are read off the async threads.
    tokio::task::spawn_blocking(move || {
        let _noting = noting;
        let held = crate::ended::held_in(shell)?;
        crate::ended::unproved::seen(&data, held.as_ref(), until)
    })
    .await?
}
