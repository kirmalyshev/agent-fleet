//! The host's one card for a line of `since` nobody can read (#2968): in doubt the fleet cleans
//! up nothing, so the disk fills, and `agent-fleet setup` is the way out. One card a machine, not
//! one a start; it is taken back once the line can be read.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::Host;
use crate::event::{AskRaised, AskWithdrawn, Known};
use crate::since::{self, Line};
use crate::state::{AskState, State};

const PASS_EVERY: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Seen {
    at: Option<Instant>,
}

fn cause(host: &str) -> String {
    format!("since@{host}")
}

pub(crate) fn card(host: &str) -> AskRaised {
    AskRaised {
        goal_yes: None,
        question: format!(
            "The fleet on {host} cannot tell what was there before it, so it deletes no worktree \
             and stops no program. Run `agent-fleet setup` there."
        ),
        options: vec!["Done".into()],
        recommendation: None,
        context: None,
        cause: Some(cause(host)),
        note_options: vec![],
        not_urgent: false,
        lead: None,
        reference: None,
        rule: Some("only a person runs setup".into()),
        why: Some("The file that says since when there is a fleet cannot be read.".into()),
        addressee: None,
        passes: vec![],
        merge_yes: None,
        builds: None,
    }
}

/// The open cards about `host`'s line.
fn open(s: &State, host: &str) -> Vec<String> {
    let cause = cause(host);
    s.asks
        .iter()
        .filter(|(_, a)| matches!(a, AskState::Open(_) | AskState::Passed(_)))
        .filter(|(_, a)| a.ask().cause.as_ref() == Some(&cause))
        .map(|(id, _)| id.clone())
        .collect()
}

pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    if seen.at.is_some_and(|at| at.elapsed() < PASS_EVERY) {
        return;
    }
    seen.at = Some(Instant::now());
    let (name, dir) = (host.cfg.host.as_str(), &host.cfg.data_dir);
    if since::tell(dir) {
        if !host
            .publish(host.presence(Known::AskRaised(card(name))))
            .await
        {
            since::untell(dir);
        }
        return;
    }
    let cards = open(s, name);
    if cards.is_empty() || matches!(since::here(), Line::Unknown(_)) {
        return;
    }
    for id in cards {
        let done = Known::AskWithdrawn(AskWithdrawn {
            reason: "the fleet can tell again since when it is there".into(),
            answer: None,
            standing: None,
            quoted: None,
        });
        host.publish(host.presence(done).re(&id)).await;
    }
}
