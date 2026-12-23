//! Jobs: long work a host detached from itself, `job.started` to `job.ended` (#1412), so a
//! restarted host finds what still runs.

use super::*;

/// How many jobs the state remembers. Over it, the oldest finished one goes first (the key is a
/// ULID); a running job is never dropped, or no host could adopt it.
pub const MAX_JOBS: usize = 64;

/// Where a job is. `Ended` and `Lost` are final.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobPhase {
    Running,
    /// The process ended and left its exit code.
    Ended {
        code: i32,
        at: DateTime<Utc>,
    },
    /// The process is gone and left none: it is never run again on its own.
    Lost {
        at: DateTime<Utc>,
    },
}

impl JobPhase {
    /// The transition table: a running job ends, with an exit code or lost; an ended or lost
    /// one moves no more. `None`: refused.
    pub fn next(&self, code: Option<i32>, at: DateTime<Utc>) -> Option<JobPhase> {
        match self {
            Self::Running => Some(match code {
                Some(code) => Self::Ended { code, at },
                None => Self::Lost { at },
            }),
            Self::Ended { .. } | Self::Lost { .. } => None,
        }
    }
}

/// A job, keyed in `State.jobs` by its `job.started` event id: one attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Job {
    /// What runs, e.g. `gate`.
    pub kind: String,
    /// What it runs for, e.g. `owner/repo#7@<sha>`.
    pub target: String,
    pub pid: u32,
    /// When `pid` started: a reused pid started later, so a pid alone proves nothing.
    pub started: DateTime<Utc>,
    /// The file on its host that takes its output.
    pub output: String,
    /// The host actor that started it, the only one that may end it.
    pub by: String,
    /// The request it serves, e.g. a `merge.requested` id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    pub since: DateTime<Utc>,
    pub phase: JobPhase,
}

impl State {
    /// The fold of `job.started` and `job.ended`. An end folds only from the actor that started
    /// the job `re` names, so one of an older attempt changes no other.
    pub(super) fn fold_jobs(&mut self, e: &Event, k: &Known) {
        match k {
            Known::JobStarted(d) => {
                self.jobs.entry(e.id.clone()).or_insert_with(|| Job {
                    kind: d.kind.clone(),
                    target: d.target.clone(),
                    pid: d.pid,
                    started: d.started,
                    output: d.output.clone(),
                    by: e.actor.id.clone(),
                    request: e.re.clone(),
                    since: e.ts,
                    phase: JobPhase::Running,
                });
                while self.jobs.len() > MAX_JOBS {
                    let done = self.jobs.iter().find(|(_, j)| j.phase != JobPhase::Running);
                    let Some(id) = done.map(|(id, _)| id.clone()) else {
                        break;
                    };
                    self.jobs.remove(&id);
                }
            }
            Known::JobEnded(d) => {
                let Some(job) = e.re.as_ref().and_then(|re| self.jobs.get_mut(re)) else {
                    return;
                };
                if job.by == e.actor.id
                    && let Some(next) = job.phase.next(d.code, e.ts)
                {
                    job.phase = next;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::from;

    fn started(s: &mut State) -> String {
        let e = from(
            "host:h",
            Known::JobStarted(JobStarted {
                kind: "gate".into(),
                target: "o/r#7@abc1234".into(),
                pid: 42,
                started: Utc::now(),
                output: "gate.log".into(),
            }),
        )
        .re("req")
        .into_event();
        s.apply(&e);
        e.id
    }

    fn end(s: &mut State, by: &str, re: &str, code: Option<i32>) {
        let e = from(by, Known::JobEnded(JobEnded { code }))
            .re(re)
            .into_event();
        s.apply(&e);
    }

    #[test]
    fn the_job_table_lists_every_legal_move_and_no_other() {
        let at = Utc::now();
        let states = [
            JobPhase::Running,
            JobPhase::Ended { code: 0, at },
            JobPhase::Lost { at },
        ];
        for state in &states {
            for code in [Some(1), None] {
                let to = match code {
                    Some(code) => JobPhase::Ended { code, at },
                    None => JobPhase::Lost { at },
                };
                let want = (*state == JobPhase::Running).then_some(to);
                assert_eq!(state.next(code, at), want, "{state:?} {code:?}");
            }
        }
    }

    #[test]
    fn a_job_ends_once_and_only_by_the_host_that_started_it() {
        let mut s = State::default();
        let first = started(&mut s);
        assert_eq!(s.jobs[&first].phase, JobPhase::Running);
        assert_eq!(s.jobs[&first].request.as_deref(), Some("req"));
        end(&mut s, "host:other", &first, Some(0));
        assert_eq!(s.jobs[&first].phase, JobPhase::Running);
        end(&mut s, "host:h", &first, None);
        assert!(matches!(s.jobs[&first].phase, JobPhase::Lost { .. }));
        end(&mut s, "host:h", &first, Some(0));
        assert!(
            matches!(s.jobs[&first].phase, JobPhase::Lost { .. }),
            "final"
        );
        // A late end of the older attempt leaves the newer one running.
        let second = started(&mut s);
        end(&mut s, "host:h", &first, Some(1));
        assert_eq!(s.jobs[&second].phase, JobPhase::Running);
    }

    #[test]
    fn the_cap_drops_the_oldest_finished_job_and_never_a_running_one() {
        let mut s = State::default();
        let running = started(&mut s);
        let mut ended = Vec::new();
        for _ in 0..MAX_JOBS {
            let id = started(&mut s);
            end(&mut s, "host:h", &id, Some(0));
            ended.push(id);
        }
        assert_eq!(s.jobs.len(), MAX_JOBS);
        assert_eq!(s.jobs[&running].phase, JobPhase::Running);
        let oldest = ended.iter().min().unwrap();
        assert!(!s.jobs.contains_key(oldest));
    }

    #[test]
    fn only_a_host_writes_job_events_and_an_end_names_its_job() {
        let parse = |e: Envelope<Known>| parse_strict(&serde_json::to_value(e).unwrap());
        let ended = || Known::JobEnded(JobEnded { code: Some(0) });
        let re = new_id();
        assert!(parse(from("host:h", ended()).re(&re)).is_ok());
        assert!(matches!(
            parse(from("host:h", ended())),
            Err(Reject::BadRequest(_))
        ));
        assert!(matches!(
            parse(from("agent:h/s/a", ended()).re(&re)),
            Err(Reject::Forbidden(_))
        ));
        let started = Known::JobStarted(JobStarted {
            kind: "gate".into(),
            target: "o/r#7".into(),
            pid: 42,
            started: Utc::now(),
            output: "gate.log".into(),
        });
        assert!(matches!(
            parse(from("agent:h/s/a", started)),
            Err(Reject::Forbidden(_))
        ));
    }

    #[test]
    fn a_state_from_before_jobs_loads() {
        let mut v = serde_json::to_value(State::default()).unwrap();
        assert!(v.get("jobs").is_none(), "none is not written");
        v.as_object_mut().unwrap().remove("jobs");
        assert!(serde_json::from_value::<State>(v).unwrap().jobs.is_empty());
    }
}
