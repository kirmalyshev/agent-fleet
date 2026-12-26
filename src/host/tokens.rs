//! The host's part of the token counts (#1721): reads what is new in this machine's claude
//! transcripts and Codex rollout files and reports the totals that changed (`tokens.used`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;

use super::Host;
use crate::event::{Actor, ActorKind, Envelope, Known};
use crate::store::Store;
use crate::tokens::{Ledger, Report};

const EVERY: Duration = Duration::from_secs(60);
/// The bytes one pass reads: the first run takes what is there over hours, not at once.
const BYTES: u64 = 32 << 20;
/// The reports one pass sends, so that history does not arrive as one burst.
const REPORTS: usize = 20;

impl Host {
    pub(super) async fn tokens_loop(self: Arc<Self>) {
        // A scratch host is no place to count this machine's sessions from.
        if self.cfg.scratch.is_some() {
            return std::future::pending().await;
        }
        let data_dir = self.cfg.data_dir.clone();
        crate::transcripts::before_remove(move |folder| {
            crate::tokens::count_before_delete(&data_dir, folder)
        });
        let mut tick = tokio::time::interval(EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Until every file has been read once, nothing is sent: history goes out once, whole.
        let mut caught_up = false;
        loop {
            tick.tick().await;
            match self.clone().tokens_pass(caught_up).await {
                Ok(c) => caught_up = c,
                Err(e) => eprintln!("agent-fleet host: tokens: {e:#}"),
            }
        }
    }

    async fn tokens_pass(self: Arc<Self>, mut caught_up: bool) -> Result<bool> {
        let view = self.view()?;
        let checkouts: Vec<PathBuf> = self
            .cfg
            .checkouts_now()?
            .values()
            .cloned()
            .chain(self.cfg.repos.iter().map(PathBuf::from))
            .collect();
        let projects =
            crate::transcripts::project_dirs_here(&checkouts, self.cfg.config_dir.as_deref());
        let host = self.clone();
        let (ledger, due, caught_up) = tokio::task::spawn_blocking(move || -> Result<_> {
            let cfg = &host.cfg;
            let mut ledger = Ledger::open(&cfg.data_dir)?;
            ledger.rollouts = crate::tokens::rollout_dirs();
            let now = Utc::now();
            ledger.follow(&Store::open_readonly(&cfg.replica)?, &cfg.host)?;
            caught_up |= ledger.read(&projects, now, BYTES)?;
            ledger.prune(now)?;
            let due = if caught_up {
                ledger.due(&view.state, &cfg.host, now, REPORTS)?
            } else {
                Vec::new()
            };
            Ok((ledger, due, caught_up))
        })
        .await??;
        let mut written: Vec<Report> = Vec::new();
        for report in due {
            let actor = Actor {
                kind: ActorKind::Host,
                id: format!("host:{}", self.cfg.host),
            };
            let body = Known::TokensUsed(report.used.clone());
            let mut e = Envelope::new(actor, report.project.clone(), body);
            e.task = report.task.clone();
            if self.publish(e).await {
                written.push(report);
            }
        }
        let mut ledger = ledger;
        for report in written {
            ledger.sent(&report, Utc::now())?;
        }
        Ok(caught_up)
    }
}

#[cfg(test)]
mod tests {
    use crate::event::{Body, Known};
    use crate::host::tests::fake_host;

    /// The whole pass on a fake host: the log names the session, the transcript holds its
    /// answer, the report lands in the fold, and the next pass sends nothing.
    #[tokio::test]
    async fn a_pass_reports_what_the_transcripts_hold_once() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake, _) = fake_host(dir.path(), "working", "claude", ("", false)).await;
        // The test's own stand-in for the home directory.
        let project = crate::tmpdir::base().unwrap().join(".claude/projects/p");
        std::fs::create_dir_all(&project).unwrap();
        let at = chrono::Utc::now() - chrono::Duration::hours(1);
        let line = serde_json::json!({ "type": "assistant", "timestamp": at.to_rfc3339(),
            "message": { "id": "m1", "model": "claude-x", "usage": { "output_tokens": 7 } } });
        std::fs::write(project.join("s1.jsonl"), format!("{line}\n")).unwrap();
        let usage = serde_json::json!({ "agent": "agent:h/s/a", "context_session": "s1" });
        let usage = Known::AgentUsage(serde_json::from_value(usage).unwrap());
        assert!(host.publish(host.presence(usage)).await);

        assert!(host.clone().tokens_pass(false).await.unwrap());
        let reported = || {
            let all = host.replica.lock().unwrap().all().unwrap();
            all.into_iter()
                .filter_map(|e| match e.body {
                    Body::Known(Known::TokensUsed(t)) => Some(t),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let sent = reported();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].agent, "agent:h/s/a");
        assert_eq!(sent[0].models[0].output, Some(7));
        let state = host.view().unwrap().state.clone();
        assert_eq!(state.tokens.days.values().flatten().count(), 1);

        host.clone().tokens_pass(true).await.unwrap();
        assert_eq!(reported().len(), 1);
        std::fs::remove_dir_all(crate::tmpdir::base().unwrap().join(".claude")).unwrap();
    }
}
