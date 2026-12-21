//! What disk sweeps kept, as the reducer holds it: one record per `sweep.kept` event, newest
//! `SWEEP_KEPT_CAP` of them.

use super::*;

/// How many kept items the state holds; older ones fall off the front. The log keeps all.
pub const SWEEP_KEPT_CAP: usize = 500;

/// One item a host's sweep kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct KeptItem {
    pub at: DateTime<Utc>,
    pub host: String,
    pub path: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regenerable: Option<u64>,
}

impl State {
    /// The fold of the events only sweeps' kept items read. `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_sweeps(&mut self, e: &Event, k: &Known) {
        match k {
            // Only the host it names may report what it kept.
            Known::SweepKept(d)
                if e.actor.kind != crate::event::ActorKind::Host
                    || e.actor.id != format!("host:{}", d.host) => {}
            Known::SweepKept(d) => {
                self.sweep_kept.push(KeptItem {
                    at: e.ts,
                    host: d.host.clone(),
                    path: d.path.clone(),
                    reason: d.reason.clone(),
                    bytes: d.bytes,
                    regenerable: d.regenerable,
                });
                let over = self.sweep_kept.len().saturating_sub(SWEEP_KEPT_CAP);
                self.sweep_kept.drain(..over);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, Envelope, SweepKept};

    fn kept(actor: &str, host: &str, path: &str) -> Event {
        let kind = if actor.starts_with("host:") {
            crate::event::ActorKind::Host
        } else {
            crate::event::ActorKind::Human
        };
        let a = Actor {
            kind,
            id: actor.into(),
        };
        Envelope::new(
            a,
            "p",
            Known::SweepKept(SweepKept {
                host: host.into(),
                path: path.into(),
                reason: "agent_up".into(),
                bytes: Some(10),
                regenerable: None,
            }),
        )
        .into_event()
    }

    #[test]
    fn only_the_named_host_reports_and_the_list_is_capped() {
        let mut s = State::default();
        s.apply(&kept("host:h", "other", "/a"));
        s.apply(&kept("someone", "h", "/a"));
        assert!(s.sweep_kept.is_empty());
        for i in 0..SWEEP_KEPT_CAP + 3 {
            s.apply(&kept("host:h", "h", &format!("/t{i}")));
        }
        assert_eq!(s.sweep_kept.len(), SWEEP_KEPT_CAP);
        assert_eq!(s.sweep_kept[0].path, "/t3");
    }

    #[test]
    fn an_event_without_the_optional_sizes_reads_and_an_empty_state_omits_the_field() {
        let mut ev = kept("host:h", "h", "/a");
        if let Body::Known(Known::SweepKept(d)) = &mut ev.body {
            d.bytes = None;
        }
        let line = serde_json::to_string(&ev).unwrap();
        assert!(!line.contains("bytes") && !line.contains("regenerable"));
        let e: Event = serde_json::from_str(&line).unwrap();
        let mut s = State::default();
        s.apply(&e);
        assert_eq!(s.sweep_kept[0].bytes, None);
        assert!(
            !serde_json::to_string(&State::default())
                .unwrap()
                .contains("sweep_kept")
        );
        let old: State =
            serde_json::from_str(&serde_json::to_string(&State::default()).unwrap()).unwrap();
        assert!(old.sweep_kept.is_empty());
    }
}
