//! The reducer's batch merges (#2006): `State.batches`, one entry per `merge.batch` `started`.
//! Which step moves a batch where is `batch::Batch::apply`.

use super::State;
use crate::batch::Batch;
use crate::event::{BatchStep, Event, Known};

/// The ended batches a repository keeps: the log has all of them.
const KEPT_ENDED: usize = 10;

impl State {
    pub(super) fn fold_batches(&mut self, e: &Event, k: &Known) {
        match k {
            Known::MergeBatch(BatchStep::Started { repo, members }) => {
                let Some(new) = Batch::new(repo, members, &e.actor.id, &e.project, e.ts) else {
                    return;
                };
                self.batches.insert(e.id.clone(), new);
                self.prune_batches(repo);
            }
            Known::MergeBatch(step) => {
                let Some(id) = &e.re else { return };
                if let Some(batch) = self.batches.get_mut(id) {
                    batch.apply(&e.actor.id, step, e.ts);
                    let repo = batch.repo.clone();
                    self.prune_batches(&repo);
                }
            }
            _ => {}
        }
    }

    /// Drops the oldest ended batches of `repo` over `KEPT_ENDED`; an open one stays.
    fn prune_batches(&mut self, repo: &str) {
        let ended: Vec<String> = self
            .batches
            .iter()
            .filter(|(_, b)| b.ended() && b.repo.eq_ignore_ascii_case(repo))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ended[..ended.len().saturating_sub(KEPT_ENDED)] {
            self.batches.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{BatchPhase, MemberState};
    use crate::event::BatchMember;
    use crate::state::tests::from;

    const ME: &str = "agent:h/s/lead";

    fn started(s: &mut State) -> String {
        let step = BatchStep::Started {
            repo: "o/r".into(),
            members: vec![BatchMember {
                pr: 7,
                sha: "a".repeat(40),
            }],
        };
        let e = from(ME, Known::MergeBatch(step)).into_event();
        s.apply(&e);
        e.id
    }

    fn step(s: &mut State, id: &str, step: BatchStep) {
        s.apply(&from(ME, Known::MergeBatch(step)).re(id).into_event());
    }

    #[test]
    fn a_batch_folds_from_started_to_done() {
        let mut s = State::default();
        let id = started(&mut s);
        let prs = vec![7];
        let tree = "t".into();
        step(
            &mut s,
            &id,
            BatchStep::Checking {
                round: 1,
                prs,
                tree,
            },
        );
        step(&mut s, &id, BatchStep::Checked { round: 1, ok: true });
        step(
            &mut s,
            &id,
            BatchStep::Merged {
                pr: 7,
                commit: Some("m".into()),
            },
        );
        step(&mut s, &id, BatchStep::Done {});
        let b = &s.batches[&id];
        assert_eq!(b.phase, BatchPhase::Done);
        assert!(matches!(b.members[0].state, MemberState::Merged { .. }));
        let read: State = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(read.batches, s.batches);
    }

    #[test]
    fn a_state_without_batches_reads_and_writes_as_before() {
        let old = serde_json::to_value(State::default()).unwrap();
        assert!(old.get("batches").is_none());
        let read: State = serde_json::from_value(old).unwrap();
        assert!(read.batches.is_empty());
    }

    #[test]
    fn a_repository_keeps_its_last_ended_batches_and_every_open_one() {
        let mut s = State::default();
        let open = started(&mut s);
        let ended: Vec<String> = (0..KEPT_ENDED + 2)
            .map(|_| {
                let id = started(&mut s);
                step(&mut s, &id, BatchStep::Stopped { why: "w".into() });
                id
            })
            .collect();
        assert_eq!(s.batches.len(), KEPT_ENDED + 1);
        assert!(s.batches.contains_key(&open));
        assert!(!s.batches.contains_key(&ended[0]));
        assert!(s.batches.contains_key(ended.last().unwrap()));
    }

    #[test]
    fn every_step_but_the_first_needs_its_batch() {
        let raw = |re: Option<&str>, step: BatchStep| {
            let mut e = from(ME, Known::MergeBatch(step));
            e.re = re.map(Into::into);
            crate::event::parse_strict(&serde_json::to_value(e.into_event()).unwrap())
        };
        assert!(raw(None, BatchStep::Done {}).is_err());
        assert!(raw(Some("id"), BatchStep::Done {}).is_ok());
        let started = BatchStep::Started {
            repo: "o/r".into(),
            members: vec![],
        };
        assert!(raw(None, started).is_ok());
    }
}
