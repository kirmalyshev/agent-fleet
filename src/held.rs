//! #246: a run held by host load. The runner's admission hold is a waiting seat in a watched
//! lock (`<lock>.waiting/<unix seconds>.<pid>`, scope line `held load 97.0 > 60`, or `held
//! memory …`), so `ps` RESOURCE shows it with no new wire. After `AFTER` the doctor reports
//! `held` and the host tells the root coordinator once, naming the agents behind the load.

use chrono::{DateTime, Duration, Utc};

use crate::state::{Hold, State};

/// A hold this old is reported (`held`) and told.
pub const AFTER: Duration = Duration::minutes(5);

/// How many load contributors the tell names.
const TOP: usize = 5;

/// Whether a seat's scope is an admission hold (the runner writes `held <what> <value> > <ceiling>`).
pub fn is_held(h: &Hold) -> bool {
    h.scope.as_deref().is_some_and(|s| s.starts_with("held "))
}

/// The tell's text: who is held and why, then the busiest worktrees on the host, per agent.
pub fn text(s: &State, host: &str, resource: &str, h: &Hold, now: DateTime<Utc>) -> String {
    let mut busy: Vec<_> = s
        .worktree_procs
        .values()
        .filter(|p| p.procs.host == host && p.procs.cpu_pct > 0)
        .map(|p| &p.procs)
        .collect();
    busy.sort_by_key(|p| std::cmp::Reverse(p.cpu_pct));
    let who = |p: &crate::event::WorktreeProcs| {
        let agent = crate::broadcast::agent_at(s, host, &p.path).map_or("no agent", |a| a.as_str());
        format!(
            "{agent}: {} ({}% CPU, {})",
            p.path,
            p.cpu_pct,
            p.names.join(" ")
        )
    };
    let top: Vec<_> = busy.into_iter().take(TOP).map(who).collect();
    format!(
        "{resource} on {host}: a run in {} has been {} for {}. Top load: {}",
        h.cwd.as_deref().unwrap_or("?"),
        h.scope.as_deref().unwrap_or("held"),
        crate::ui::ago(now, h.since),
        if top.is_empty() {
            "none seen".into()
        } else {
            top.join("; ")
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold(scope: &str) -> Hold {
        Hold {
            agent: None,
            pid: 1,
            started: None,
            cwd: Some("/w/a".into()),
            scope: Some(scope.into()),
            since: "2026-12-02T21:26:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn only_a_held_scope_is_an_admission_hold() {
        assert!(is_held(&hold("held load 97.0 > 60")));
        assert!(!is_held(&hold("ios:prebuild")));
    }

    #[test]
    fn the_text_names_the_hold_and_says_when_nothing_is_busy() {
        let now = "2026-12-02T21:40:00Z".parse().unwrap();
        let t = text(
            &State::default(),
            "h",
            "sim",
            &hold("held load 97.0 > 60"),
            now,
        );
        assert!(
            t.contains("held load 97.0 > 60") && t.contains("none seen"),
            "{t}"
        );
    }
}
