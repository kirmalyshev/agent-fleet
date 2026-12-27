//! The forced handover of a lead (#2506), off unless the machine's `[coordinator]
//! force_lead_handover` says so: a lead that read the ask to hand itself over, did not, and sits
//! at rest is handed over by its host. What the log says is `rotate::force_refusal`; what only
//! this machine knows is asked here. Anything that cannot be proven refuses.

use std::path::Path;

use chrono::{DateTime, Duration, Utc};

use super::Host;
use crate::state::State;

/// A person's words to a lead hold its forced handover this long.
const PERSON: Duration = Duration::hours(1);

/// Why what was typed in `id`'s pane forbids it. The turn-end hook of a program that can tell a
/// person's words apart writes `said/<id>` at every turn end, and `said/<id>.heard` when a
/// person typed. `asked`: when the lead read the ask.
fn typed_refusal(
    data: &Path,
    id: &str,
    kind: &str,
    asked: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    if crate::program::Program::of(kind)
        .and_then(|p| p.typed)
        .is_none()
    {
        return Some("its program cannot tell whether a person spoke to it");
    }
    let written = |file: &Path| -> Option<DateTime<Utc>> {
        Some(std::fs::metadata(file).ok()?.modified().ok()?.into())
    };
    let cursor = data.join("said").join(crate::signal::file_part(id));
    if written(&cursor).is_none_or(|at| at < asked) {
        return Some("no turn of it since it read the ask was read for a person's words");
    }
    written(&crate::signal::heard_file(&cursor))
        .is_some_and(|at| now - at < PERSON)
        .then_some("a person spoke to it within the hour")
}

impl Host {
    /// Why this host does not hand lead `id` over now.
    pub(super) async fn force_refused(
        &self,
        state: &State,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), &'static str> {
        let asked = crate::rotate::force_refusal(state, id, now)?;
        let Some(a) = state.agents.get(id) else {
            return Err("it is not up");
        };
        let kind = a.kind.as_deref().unwrap_or_default();
        if let Some(why) = typed_refusal(&self.cfg.data_dir, id, kind, asked, now) {
            return Err(why);
        }
        if state
            .detached
            .values()
            .any(|d| d.host == self.cfg.host && d.agent == id && crate::scan::alive(d.pid))
        {
            return Err("a background job of it still runs");
        }
        let Some(pane) = a.pane.as_deref() else {
            return Err("it has no pane");
        };
        crate::retire::pane_quiet(&self.cfg.mux, a, pane).await
    }

    /// One pass: at most one lead of this host is handed over.
    pub(super) async fn force_handovers(&self) {
        let on = self.cfg.config_dir.as_deref().is_some_and(|d| {
            crate::fleet_config::coordinator_config(d).is_ok_and(|c| c.force_lead_handover)
        });
        if !on {
            return;
        }
        let Ok(view) = self.view() else { return };
        let state = &view.state;
        if crate::rotate::lead_handover_open(state) {
            return;
        }
        let Some(dir) = self.cfg.config_dir.as_deref() else {
            return;
        };
        let Ok(machine) = crate::fleet_config::lead_rotate_at_tokens(dir) else {
            return;
        };
        let now = Utc::now();
        let sizes = crate::rotate::context_sizes(state, &self.cfg.host, &self.cfg.data_dir, now);
        let checkouts = self.cfg.checkouts_now().unwrap_or_default();
        let limit = |id: &str| crate::rotate::lead_limit(state, id, machine, &checkouts);
        for id in crate::rotate::leads_worn(state, &sizes, &self.cfg.host, &limit) {
            if let Err(why) = self.force_refused(state, &id, now).await {
                if self.force_said.lock().unwrap().insert((id.clone(), why)) {
                    eprintln!("agent-fleet host: {id}: not handed over by force: {why}");
                }
                continue;
            }
            let Some((old_spawn, sp)) = state.spawn_entry_of(&id) else {
                continue;
            };
            let note = "it read the ask to hand itself over, did not, and was at rest: its host \
                        handed it over. It wrote no handover: read its task list and its tells";
            match crate::handoff::hand_off(
                self,
                state,
                old_spawn,
                sp,
                &sp.request.profile,
                note,
                crate::handoff::Why::Worn,
            )
            .await
            {
                Ok(()) => eprintln!("agent-fleet host: {id}: handed over by force"),
                Err(e) => eprintln!("agent-fleet host: {id}: forced handover: {e:#}"),
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_proof_that_no_person_spoke_nothing_is_forced() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let now = Utc::now();
        let asked = now - Duration::minutes(5);
        let id = "agent:h/s/lead";
        let refusal = |kind: &str| typed_refusal(data, id, kind, asked, now);
        assert!(refusal("grok").is_some_and(|w| w.contains("cannot tell")));
        assert!(refusal("claude").is_some_and(|w| w.contains("no turn")));
        std::fs::create_dir_all(data.join("said")).unwrap();
        let cursor = data.join("said").join(crate::signal::file_part(id));
        std::fs::write(&cursor, "").unwrap();
        assert_eq!(refusal("claude"), None);
        std::fs::write(crate::signal::heard_file(&cursor), "").unwrap();
        assert!(refusal("claude").is_some_and(|w| w.contains("a person spoke")));
        let later = now + Duration::hours(2);
        assert_eq!(typed_refusal(data, id, "claude", asked, later), None);
    }
}
