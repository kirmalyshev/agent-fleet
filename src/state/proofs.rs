//! Process proofs as the reducer holds them: the queries and writers of orphan proofs, keeps
//! and service claims over `crate::proof`'s state machine.

use super::*;
use crate::proof::BootStart;

/// How long an `until`-less keep holds past its owner's `agent.down`: a little over two
/// host scans (`SCAN_EVERY`), so a restart or reboot gap cannot orphan what it covers.
pub const KEEP_DOWN_GRACE: chrono::Duration = chrono::Duration::minutes(11);

/// How long an `Unproved` proof tombstone is kept to refuse a late event of its attempt.
/// Bounding it keeps one record per cleared pid from accumulating forever; kill permission
/// still fails closed on the live process start after it prunes.
pub const PROOF_TOMBSTONE_KEPT: chrono::Duration = chrono::Duration::hours(24);

impl State {
    /// Whether `actor` may keep a process for `owner`, wherever either pane is.
    pub(super) fn may_keep(&self, actor: &str, owner: &str) -> bool {
        use crate::event::Level;
        self.agents.contains_key(actor)
            && self.agents.contains_key(owner)
            && (actor == owner
                || self.chain(owner).contains(&actor)
                || matches!(
                    self.roles.get(actor).map(|r| r.level),
                    Some(Level::DomainLead | Level::RootCoordinator)
                ))
    }

    /// Every process-attempt proof record. The map itself stays inside the reducer so the
    /// transition table is the only production writer.
    pub fn proof_records(&self) -> impl Iterator<Item = &ProcProof> {
        self.proofs.values()
    }

    /// The proof record of one `<host>:<pid>` process attempt.
    pub fn proof(&self, host: &str, pid: u32) -> Option<&ProcProof> {
        self.proofs.get(&format!("{host}:{pid}"))
    }

    /// The scan proof record of `<host>:<pid>`, whether killable or report-only.
    pub fn orphan(&self, host: &str, pid: u32) -> Option<&Orphan> {
        self.proof(host, pid).and_then(ProcProof::orphan)
    }

    /// The keep record of `<host>:<pid>`, when that is the proof state.
    pub fn keep(&self, host: &str, pid: u32) -> Option<&Kept> {
        self.proof(host, pid).and_then(ProcProof::kept)
    }

    /// The keep record of `<host>:<pid>` unless its own deadline passed: an expired record
    /// must not suppress the fresh positive report whose fold ends it (#784).
    pub fn keep_unexpired(&self, host: &str, pid: u32, now: DateTime<Utc>) -> Option<&Kept> {
        self.keep(host, pid)
            .filter(|k| !k.until.is_some_and(|u| u <= now))
    }

    /// The service record of `<host>:<pid>`, when that is the proof state.
    pub fn service(&self, host: &str, pid: u32) -> Option<&Service> {
        self.proof(host, pid).and_then(ProcProof::service)
    }

    /// Test fixtures may place a scan proof directly; production writes use `write_proof`.
    #[cfg(test)]
    pub(crate) fn insert_test_orphan(&mut self, orphan: Orphan) {
        let host = orphan.host.clone();
        let pid = orphan.pid;
        let at = orphan.since;
        self.proofs.insert(
            format!("{host}:{pid}"),
            ProcProof {
                host,
                pid,
                at,
                state: crate::proof::ProofState::Orphan(orphan),
            },
        );
    }

    /// Test fixtures may place a report-only scan proof directly.
    #[cfg(test)]
    pub(crate) fn insert_test_report_only_orphan(&mut self, orphan: Orphan) {
        let host = orphan.host.clone();
        let pid = orphan.pid;
        let at = orphan.since;
        self.proofs.insert(
            format!("{host}:{pid}"),
            ProcProof {
                host,
                pid,
                at,
                state: crate::proof::ProofState::ReportOnly(orphan),
            },
        );
    }

    /// Test fixtures may place a keep directly; production writes use `write_proof`.
    #[cfg(test)]
    pub(crate) fn insert_test_tombstone(
        &mut self,
        host: &str,
        pid: u32,
        last_started: Option<DateTime<Utc>>,
        at: DateTime<Utc>,
    ) {
        self.proofs.insert(
            format!("{host}:{pid}"),
            ProcProof {
                host: host.into(),
                pid,
                at,
                state: crate::proof::ProofState::Unproved { last_started },
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn insert_test_keep(&mut self, keep: Kept) {
        let host = keep.host.clone();
        let pid = keep.pid;
        let at = keep.since;
        self.proofs.insert(
            format!("{host}:{pid}"),
            ProcProof {
                host,
                pid,
                at,
                state: crate::proof::ProofState::Kept(keep),
            },
        );
    }

    /// Test fixtures may place a service directly; production writes use `write_proof`.
    #[cfg(test)]
    pub(crate) fn insert_test_service(&mut self, service: Service) {
        let host = service.host.clone();
        let pid = service.pid;
        let at = service.since;
        self.proofs.insert(
            format!("{host}:{pid}"),
            ProcProof {
                host,
                pid,
                at,
                state: crate::proof::ProofState::Service(service),
            },
        );
    }

    /// Remove a proof in a test fixture.
    #[cfg(test)]
    pub(crate) fn remove_test_proof(&mut self, host: &str, pid: u32) {
        self.proofs.remove(&format!("{host}:{pid}"));
    }

    /// Make a scan-proof fixture report-only, as a `LIVE_WHY` scan write does.
    #[cfg(test)]
    pub(crate) fn make_test_orphan_report_only(&mut self, host: &str, pid: u32) {
        if let Some(p) = self.proofs.get_mut(&format!("{host}:{pid}"))
            && let crate::proof::ProofState::Orphan(o) = std::mem::replace(
                &mut p.state,
                crate::proof::ProofState::Unproved { last_started: None },
            )
        {
            p.state = crate::proof::ProofState::ReportOnly(o);
        }
    }

    /// Mutable scan-proof access for test fixtures.
    #[cfg(test)]
    pub(crate) fn test_orphan_mut(&mut self, host: &str, pid: u32) -> Option<&mut Orphan> {
        self.proofs
            .get_mut(&format!("{host}:{pid}"))
            .and_then(ProcProof::orphan_mut)
    }

    /// Mutable keep access for test fixtures.
    #[cfg(test)]
    pub(crate) fn test_keep_mut(&mut self, host: &str, pid: u32) -> Option<&mut Kept> {
        self.proofs
            .get_mut(&format!("{host}:{pid}"))
            .and_then(ProcProof::kept_mut)
    }

    /// Every scan proof record, whether killable or report-only. Check the containing
    /// `ProcProof` before treating one as kill permission.
    pub fn orphans(&self) -> impl Iterator<Item = &Orphan> {
        self.proofs.values().filter_map(ProcProof::orphan)
    }

    /// Every scan proof and whether it is report-only, for views that print the distinction.
    pub fn orphan_proofs(&self) -> impl Iterator<Item = (&ProcProof, &Orphan)> {
        self.proofs
            .values()
            .filter_map(|p| p.orphan().map(|o| (p, o)))
    }

    /// Every live-declared keep record, active or lapsed; `keep_live` decides the clock half.
    pub fn kepts(&self) -> impl Iterator<Item = &Kept> {
        self.proofs.values().filter_map(ProcProof::kept)
    }

    /// Every service-ownership record.
    pub fn services(&self) -> impl Iterator<Item = &Service> {
        self.proofs.values().filter_map(ProcProof::service)
    }

    /// Write one process proof through the one transition table. A refused write changes
    /// nothing, which is how the event fold refuses events it cannot prove current.
    pub(super) fn write_proof(&mut self, host: &str, pid: u32, input: ProofWrite) {
        let key = format!("{host}:{pid}");
        if let Some(next) = proof::write(host, pid, self.proofs.get(&key), input) {
            self.proofs.insert(key, next);
        }
    }

    /// End the keep covering this pid when its own deadline passed, but only for a fresh
    /// positive report of the same attempt: that report is what the expired keep would
    /// otherwise block. An older-attempt, missing-start or stale report is refused by the
    /// table and must not clear the claim first. A keep lapsed only because its owner is down
    /// is not ended here: the owner may return, and the hog stop's rule vetoes it by the record.
    pub(super) fn end_expired_keep_for_proof(
        &mut self,
        host: &str,
        pid: u32,
        write_started: Option<DateTime<Utc>>,
        ts: DateTime<Utc>,
    ) {
        let lapsed = self.proof(host, pid).is_some_and(|p| {
            p.kept().is_some_and(|k| {
                k.until.is_some_and(|until| until <= ts)
                    && write_started == Some(k.started)
                    && ts >= p.at
            })
        });
        if lapsed {
            self.write_proof(
                host,
                pid,
                ProofWrite::EndKeep {
                    started: None,
                    at: ts,
                },
            );
        }
    }

    /// The live keep covering `pid` on `host`, only while `started` still matches the
    /// process it named (another start is not covered; `None` fails closed) and the keep itself
    /// holds (`keep_live`).
    pub fn keep_of(
        &self,
        host: &str,
        pid: u32,
        started: Option<DateTime<Utc>>,
        start: Option<&BootStart>,
        now: DateTime<Utc>,
    ) -> Option<&Kept> {
        self.proof(host, pid)
            .and_then(ProcProof::kept)
            .filter(|k| k.names(started, start) && self.keep_live(k, now))
    }

    /// Whether a keep still holds at `now`: a keep with an `until` holds to its deadline —
    /// even while the owning agent is down — and one without lasts while the owner is up,
    /// plus `KEEP_DOWN_GRACE` past its `agent.down` so a restart or reboot gap cannot
    /// orphan what it covers. The owner's retire drops the record itself.
    pub fn keep_live(&self, k: &Kept, now: DateTime<Utc>) -> bool {
        match k.until {
            Some(u) => u > now,
            None => {
                self.agents.contains_key(&k.agent)
                    || self
                        .agents
                        .away_since(&k.agent)
                        .is_some_and(|t| now - t <= KEEP_DOWN_GRACE)
            }
        }
    }

    /// `covering_keep` with the caller's liveness rule: normal coverage and the wider
    /// automatic-stop veto share the parentage and start-time proof.
    fn covering_keeps_if(
        &self,
        host: &str,
        pid: u32,
        started: Option<DateTime<Utc>>,
        start: Option<&BootStart>,
        under: impl Fn(&Kept) -> bool,
        live: impl Fn(&Kept) -> bool,
    ) -> Vec<&Kept> {
        let mut out: Vec<&Kept> = self
            .proof(host, pid)
            .and_then(ProcProof::kept)
            .filter(|k| k.names(started, start) && live(k))
            .into_iter()
            .collect();
        let Some(started) = started else {
            return out;
        };
        out.extend(self.kepts().filter(|k| {
            k.host == host && k.pid != pid && live(k) && under(k) && k.began_before(started, start)
        }));
        out
    }

    fn covering_keep_if(
        &self,
        host: &str,
        pid: u32,
        started: Option<DateTime<Utc>>,
        start: Option<&BootStart>,
        under: impl Fn(&Kept) -> bool,
        live: impl Fn(&Kept) -> bool,
    ) -> Option<&Kept> {
        self.covering_keeps_if(host, pid, started, start, under, live)
            .into_iter()
            .next()
    }

    /// Every keep covering `pid` under the automatic-stop liveness rule.
    pub fn covering_keeps_for_automation(
        &self,
        host: &str,
        pid: u32,
        started: Option<DateTime<Utc>>,
        start: Option<&BootStart>,
        under: impl Fn(&Kept) -> bool,
        now: DateTime<Utc>,
    ) -> Vec<&Kept> {
        self.covering_keeps_if(host, pid, started, start, under, |k| {
            k.until.is_none() || self.keep_live(k, now)
        })
    }

    /// The live keep covering `pid` on `host`: `keep_of` for the pid itself, or a keep on
    /// a process `under` reports it descended from, started at or after it (one-second
    /// start times make a child born in the same second indistinguishable). `under`
    /// answers "is `pid` under the kept process": the caller with the process table also
    /// proves the kept pid still runs the process the keep named — a reused keep pid
    /// covers nothing.
    pub fn covering_keep(
        &self,
        host: &str,
        pid: u32,
        started: Option<DateTime<Utc>>,
        start: Option<&BootStart>,
        under: impl Fn(&Kept) -> bool,
        now: DateTime<Utc>,
    ) -> Option<&Kept> {
        self.covering_keep_if(host, pid, started, start, under, |k| self.keep_live(k, now))
    }

    /// The service unit that owns `<host>:<pid>` when the record still names the live
    /// process: `started` is the process's own start and `None` fails closed, as in
    /// `keep_of`.
    pub fn service_of(&self, host: &str, pid: u32, started: Option<DateTime<Utc>>) -> Option<&str> {
        self.proof(host, pid)
            .and_then(ProcProof::service)
            .filter(|s| Some(s.started) == started)
            .map(|s| s.unit.as_str())
    }
}

impl State {
    /// The fold of the events only proofs read: service claims and keeps.
    /// Moved verbatim from `fold_one`, in the order it held them; `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_proofs(&mut self, e: &Event, k: &Known) {
        #[cfg(test)]
        let _p = crate::state::prof::Span::new("fold_proofs");
        let ts = e.ts;
        match k {
            // Only its own host may report or clear a service's ownership.
            Known::ProcessService(d)
                if e.actor.kind != crate::event::ActorKind::Host
                    || e.actor.id != format!("host:{}", d.host) => {}
            Known::ProcessService(d) => {
                if d.unit.is_some() {
                    self.end_expired_keep_for_proof(&d.host, d.pid, d.started, ts);
                }
                let record = match (&d.unit, d.started) {
                    (Some(unit), Some(started)) => {
                        let since = self
                            .proof(&d.host, d.pid)
                            .and_then(ProcProof::service)
                            .filter(|s| s.started == started)
                            .map_or(ts, |s| s.since);
                        Some(Service {
                            host: d.host.clone(),
                            pid: d.pid,
                            unit: unit.clone(),
                            started,
                            since,
                        })
                    }
                    (Some(_), None) => None,
                    (None, _) => None,
                };
                if d.unit.is_none() || record.is_some() {
                    self.write_proof(
                        &d.host,
                        d.pid,
                        ProofWrite::Service {
                            record,
                            clear_started: d.started,
                            at: ts,
                        },
                    );
                }
            }
            // Only its own host may end a keep from the process table: it proves the attempt
            // the keep named is gone or a zombie.
            Known::ProcessUnkept(d)
                if e.actor.kind != crate::event::ActorKind::Host
                    || e.actor.id != format!("host:{}", d.host) => {}
            Known::ProcessUnkept(d) => {
                self.write_proof(
                    &d.host,
                    d.pid,
                    ProofWrite::EndKeep {
                        started: Some(d.started),
                        at: ts,
                    },
                );
            }
            // A keep is written by an agent. Wherever the writer's pane is, the fold checks
            // the standing `keep_owner` asks because a host's token must not silence processes
            // in another agent's name: keeper and owner are up, and the writer is the owner, in
            // the owner's lead chain, or a domain-lead or the root-coordinator.
            Known::ProcessKept(d)
                if e.actor.kind != crate::event::ActorKind::Agent
                    || d.until.is_some_and(|until| until <= ts)
                    || !self.may_keep(&e.actor.id, &d.agent) => {}
            Known::ProcessKept(d) => {
                self.write_proof(
                    &d.host,
                    d.pid,
                    ProofWrite::Keep {
                        record: Kept {
                            host: d.host.clone(),
                            pid: d.pid,
                            agent: d.agent.clone(),
                            by: e.actor.id.clone(),
                            why: d.why.clone(),
                            until: d.until,
                            started: d.started,
                            start: d.start.clone(),
                            cwd: d.cwd.clone(),
                            since: ts,
                        },
                        at: ts,
                    },
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::{agent_ev, ev, up_ev};

    #[test]
    fn a_same_host_keep_needs_a_known_up_owner_and_standing_writer() {
        let t0 = Utc::now();
        let keep = |pid: u32, agent: &str, by: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: by.into(),
                },
                "p",
                Known::ProcessKept(ProcessKept {
                    start: None,
                    host: "h".into(),
                    pid,
                    agent: agent.into(),
                    why: "review server".into(),
                    until: None,
                    started: t0,
                    cwd: None,
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&up_ev("agent:h/s/a"));
        s.apply(&up_ev("agent:h/s/b"));
        s.apply(&keep(42, "agent:h/s/a", "agent:h/s/b"));
        assert!(
            s.keep("h", 42).is_none(),
            "the same host is no license to keep in another agent's name"
        );
        s.apply(&keep(43, "agent:h/s/ghost", "agent:h/s/a"));
        assert!(
            s.keep("h", 43).is_none(),
            "the owner must be an agent the hub knows up"
        );
        s.apply(&keep(44, "agent:h/s/a", "agent:h/s/ghost"));
        assert!(
            s.keep("h", 44).is_none(),
            "the keeper must be an agent the hub knows up"
        );
        s.apply(&keep(45, "agent:h/s/a", "agent:h/s/a"));
        assert!(s.keep("h", 45).is_some());
    }

    #[test]
    fn a_keep_folds_ends_at_the_owners_retire_and_expires() {
        let t0 = Utc::now();
        let keep = |pid: u32, agent: &str, by: &str, until| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: by.into(),
                },
                "p",
                Known::ProcessKept(ProcessKept {
                    start: None,
                    host: "h".into(),
                    pid,
                    agent: agent.into(),
                    why: "review server".into(),
                    until,
                    started: t0 - chrono::Duration::minutes(5),
                    cwd: None,
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        for id in [
            "agent:h/s/a",
            "agent:h/s/lead",
            "agent:h/s/b",
            "agent:h/s/impl",
            "agent:h/s/dl",
        ] {
            s.apply(&up_ev(id));
        }
        s.roles.insert(
            "agent:h/s/a".into(),
            Role {
                level: crate::event::Level::Implementer,
                lead: Some("agent:h/s/lead".into()),
                domain: None,
                by: "agent:h/s/a".into(),
                since: t0,
            },
        );
        s.roles.insert(
            "agent:h/s/dl".into(),
            Role {
                level: crate::event::Level::DomainLead,
                lead: None,
                domain: None,
                by: "agent:h/s/dl".into(),
                since: t0,
            },
        );
        // an agent keeps a pid for itself, a lead for its reportee
        s.apply(&keep(42, "agent:h/s/a", "agent:h/s/a", None));
        s.apply(&keep(43, "agent:h/s/a", "agent:h/s/lead", None));
        assert_eq!(
            (
                &s.keep("h", 42).unwrap().agent,
                &s.keep("h", 42).unwrap().by
            ),
            (&"agent:h/s/a".to_string(), &"agent:h/s/a".to_string())
        );
        assert_eq!(s.keep("h", 43).unwrap().by, "agent:h/s/lead");
        // an agent of the same instance whose pane is on another host keeps a pid here: a job
        // it started over ssh (#328), for itself, or as the root coordinator for another agent
        let up = |s: &mut State, id: &str| {
            s.agents.insert(
                id.into(),
                Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "x".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                    since: t0,
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        };
        for id in [
            "agent:x/s/a",
            "agent:x/s/b",
            "agent:x/s/root",
            "agent:x/s/peer",
        ] {
            up(&mut s, id);
        }
        s.roles.insert(
            "agent:x/s/root".into(),
            Role {
                level: crate::event::Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:x/s/root".into(),
                since: t0,
            },
        );
        s.apply(&keep(44, "agent:x/s/a", "agent:x/s/a", None));
        s.apply(&keep(45, "agent:x/s/b", "agent:x/s/root", None));
        assert_eq!(s.keep("h", 44).unwrap().agent, "agent:x/s/a");
        assert_eq!(s.keep("h", 45).unwrap().by, "agent:x/s/root");
        // but a foreign actor with no standing over the owner, or for an owner not up, folds
        // nothing: a host's token must not silence another host's processes
        s.apply(&keep(49, "agent:x/s/b", "agent:x/s/peer", None));
        s.apply(&keep(50, "agent:x/s/ghost", "agent:x/s/ghost", None));
        assert!(!s.keep("h", 49).is_some() && !s.keep("h", 50).is_some());
        for id in [
            "agent:x/s/a",
            "agent:x/s/b",
            "agent:x/s/root",
            "agent:x/s/peer",
        ] {
            s.agents.remove(id);
        }
        // a host actor is no keep writer either
        s.apply(
            &ev(
                ActorKind::Host,
                Known::ProcessKept(ProcessKept {
                    start: None,
                    host: "h".into(),
                    pid: 46,
                    agent: "agent:h/s/a".into(),
                    why: "x".into(),
                    until: None,
                    started: t0,
                    cwd: None,
                }),
            )
            .into_event(),
        );
        assert!(!s.keep("h", 46).is_some());
        // a re-keep replaces
        s.apply(&keep(
            42,
            "agent:h/s/a",
            "agent:h/s/a",
            Some(t0 + chrono::Duration::hours(2)),
        ));
        assert_eq!(
            s.keep("h", 42).unwrap().until,
            Some(t0 + chrono::Duration::hours(2))
        );
        // an expired keep is pruned by the next event
        s.apply(&keep(
            47,
            "agent:h/s/a",
            "agent:h/s/a",
            Some(t0 - chrono::Duration::minutes(1)),
        ));
        assert!(!s.keep("h", 47).is_some(), "already past its until");
        // the owner's retire ends its keeps
        let req = ev(
            ActorKind::Agent,
            Known::RetireRequested(RetireRequested {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        )
        .into_event();
        let re = req.id.clone();
        s.apply(&req);
        // another session's `expired` first; the retire that ran replaces it (#572)
        for (outcome, ok) in [(Some(RetireOutcome::Expired), false), (None, true)] {
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::RetireResult(RetireResult {
                        agent: "agent:h/s/a".into(),
                        ok,
                        outcome,
                        text: "done".into(),
                    }),
                )
                .re(re.clone())
                .into_event(),
            );
        }
        let mut left: Vec<String> = s.kepts().map(|k| format!("{}:{}", k.host, k.pid)).collect();
        left.sort();
        assert_eq!(
            left,
            ["h:44", "h:45"],
            "retire ended 42 and 43, not others' keeps"
        );
        s.proofs.retain(|_, p| p.kept().is_none());
        // a refused or failed retire ends nothing
        s.apply(&keep(48, "agent:h/s/b", "agent:h/s/b", None));
        let req = ev(
            ActorKind::Agent,
            Known::RetireRequested(RetireRequested {
                agent: "agent:h/s/b".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        )
        .into_event();
        let re = req.id.clone();
        s.apply(&req);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::RetireResult(RetireResult {
                    agent: "agent:h/s/b".into(),
                    ok: false,
                    outcome: None,
                    text: "uncommitted changes".into(),
                }),
            )
            .re(re)
            .into_event(),
        );
        assert!(s.keep("h", 48).is_some());
        // a keep for a pid no worktree owns folds the same: a domain-lead declares a review
        // server for a named agent; the watch skips it while it holds — an `until`-less
        // keep lasts while the owner is up
        s.apply(&keep(49, "agent:h/s/impl", "agent:h/s/dl", None));
        assert_eq!(
            (
                &s.keep("h", 49).unwrap().agent,
                &s.keep("h", 49).unwrap().by
            ),
            (&"agent:h/s/impl".to_string(), &"agent:h/s/dl".to_string())
        );
        s.agents.insert(
            "agent:h/s/impl".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: t0,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        assert!(
            s.keep_of(
                "h",
                49,
                Some(t0 - chrono::Duration::minutes(5)),
                None,
                Utc::now()
            )
            .is_some(),
            "the watch skips it"
        );
        // and it ends with the named owner's retire
        let req = ev(
            ActorKind::Agent,
            Known::RetireRequested(RetireRequested {
                agent: "agent:h/s/impl".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        )
        .into_event();
        let re = req.id.clone();
        s.apply(&req);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::RetireResult(RetireResult {
                    agent: "agent:h/s/impl".into(),
                    ok: true,
                    outcome: None,
                    text: "done".into(),
                }),
            )
            .re(re)
            .into_event(),
        );
        assert!(
            !s.keep("h", 49).is_some(),
            "the named owner's retire ends it"
        );
        assert!(s.keep("h", 48).is_some());
    }

    fn boot(id: &str, ticks: u64) -> BootStart {
        BootStart {
            boot_id: id.into(),
            ticks,
        }
    }

    /// A stepped wall clock moves a Linux `started`; the boot identity does not (#603).
    #[test]
    fn a_boot_identity_outlives_a_stepped_clock_and_never_matches_another_attempt() {
        let t0 = Utc::now();
        let now = t0 + chrono::Duration::minutes(10);
        let step = chrono::Duration::seconds(90);
        let mut s = State::default();
        s.insert_test_keep(Kept {
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "w".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started: t0,
            start: Some(boot("b1", 1000)),
            cwd: None,
            since: t0,
        });
        let kept = boot("b1", 1000);
        // Same ticks and boot, wall clock stepped: still the kept process.
        assert!(
            s.keep_of("h", 60, Some(t0 + step), Some(&kept), now)
                .is_some()
        );
        // Same wall-clock start, another attempt (reused pid): not covered.
        assert!(
            s.keep_of("h", 60, Some(t0), Some(&boot("b1", 2000)), now)
                .is_none()
        );
        assert!(
            s.keep_of("h", 60, Some(t0), Some(&boot("b2", 1000)), now)
                .is_none()
        );
        // One side without the identity falls back to the wall-clock start.
        assert!(s.keep_of("h", 60, Some(t0), None, now).is_some());
        assert!(s.keep_of("h", 60, Some(t0 + step), None, now).is_none());
        // A descendant started later in the same boot stays covered after a step; one
        // that started before the kept process is not.
        let under = |_: &Kept| true;
        let cover = |at, b: &BootStart| {
            s.covering_keep("h", 61, Some(at), Some(b), under, now)
                .is_some()
        };
        assert!(cover(t0 - step, &boot("b1", 1500)));
        assert!(!cover(t0 + step, &boot("b1", 500)));
    }

    #[test]
    fn a_kept_record_from_before_the_boot_identity_still_loads() {
        let old = r#"{"host":"h","pid":1,"agent":"a","by":"a","why":"w","started":"2026-01-01T00:00:00Z","since":"2026-01-01T00:00:00Z"}"#;
        let k: Kept = serde_json::from_str(old).unwrap();
        assert!(k.start.is_none());
        assert!(!serde_json::to_string(&k).unwrap().contains("start\""));
        let ev = r#"{"host":"h","pid":1,"agent":"a","why":"w","started":"2026-01-01T00:00:00Z"}"#;
        assert!(
            serde_json::from_str::<crate::event::ProcessKept>(ev)
                .unwrap()
                .start
                .is_none()
        );
    }

    #[test]
    fn keep_of_covers_only_the_same_process_until_its_end() {
        let t0 = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: t0,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.insert_test_keep(Kept {
            start: None,
            host: "h".into(),
            pid: 42,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "review server".into(),
            until: None,
            started: t0,
            cwd: None,
            since: t0,
        });
        let now = t0 + chrono::Duration::minutes(10);
        assert!(s.keep_of("h", 42, Some(t0), None, now).is_some());
        assert!(
            s.keep_of("h", 42, Some(t0 + chrono::Duration::minutes(1)), None, now)
                .is_none(),
            "a reused pid is another process"
        );
        assert!(
            s.keep_of("h", 42, None, None, now).is_none(),
            "an unreadable start cannot prove the same process"
        );
        assert!(s.keep_of("h", 99, Some(t0), None, now).is_none());
        s.test_keep_mut("h", 42).unwrap().until = Some(now - chrono::Duration::minutes(1));
        assert!(
            s.keep_of("h", 42, Some(t0), None, now).is_none(),
            "past until"
        );
        assert!(
            s.keep_of("h", 42, Some(t0), None, now - chrono::Duration::minutes(2))
                .is_some()
        );
        // with no `until` set the keep lapses while its owner is down, and holds again
        // when the owner comes back
        s.test_keep_mut("h", 42).unwrap().until = None;
        s.agents.remove("agent:h/s/a");
        assert!(
            s.keep_of("h", 42, Some(t0), None, now).is_none(),
            "a down owner without an `until` lapses the keep"
        );
    }

    #[test]
    fn a_live_keep_covers_its_whole_subtree() {
        let t0 = Utc::now();
        let now = t0 + chrono::Duration::minutes(10);
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: t0,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.insert_test_keep(Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "review server".into(),
            until: None,
            started: t0,
            cwd: Some("/repo".into()),
            since: t0,
        });
        let desc = |k: &Kept| k.pid == 60;
        // the kept pid itself
        assert!(
            s.covering_keep("h", 60, Some(t0), None, |_| false, now)
                .is_some()
        );
        // a descendant under the kept pid, started after it — a child born in the same
        // second counts too (start times are one-second)
        assert!(
            s.covering_keep(
                "h",
                61,
                Some(t0 + chrono::Duration::minutes(1)),
                None,
                desc,
                now
            )
            .is_some()
        );
        assert!(
            s.covering_keep("h", 61, Some(t0), None, desc, now)
                .is_some(),
            "a same-second child is covered"
        );
        // a reparented stray started after — the table says it is not under the kept pid,
        // so it still proves
        assert!(
            s.covering_keep(
                "h",
                70,
                Some(t0 + chrono::Duration::minutes(1)),
                None,
                |_| false,
                now
            )
            .is_none()
        );
        // a descendant started before the kept process is not covered
        assert!(
            s.covering_keep(
                "h",
                61,
                Some(t0 - chrono::Duration::minutes(1)),
                None,
                desc,
                now
            )
            .is_none()
        );
        // without a start, descent cannot be read off the record
        assert!(s.covering_keep("h", 61, None, None, desc, now).is_none());
        // an owner down inside the grace still covers — a restart or a reboot gap is no
        // proof
        let mut down = agent_ev(Known::AgentDown(AgentDown {
            agent: "agent:h/s/a".into(),
            reason: None,
            session: None,
        }))
        .into_event();
        down.ts = now - KEEP_DOWN_GRACE / 2;
        s.apply(&down);
        assert!(
            s.covering_keep("h", 60, Some(t0), None, |_| false, now)
                .is_some(),
            "a down inside the grace keeps the cover"
        );
        // back up inside the window and it holds again — down+up inside grace is no proof
        let mut up = agent_ev(Known::AgentUp(AgentUp {
            agent: "agent:h/s/a".into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Working,
            pane: None,
        }))
        .into_event();
        up.ts = now - KEEP_DOWN_GRACE / 4;
        s.apply(&up);
        assert!(
            s.covering_keep("h", 60, Some(t0), None, |_| false, now)
                .is_some()
        );
        // a keep lapsed with its owner down past the grace covers nothing
        s.agents.remove("agent:h/s/a");
        s.agents.insert_away(
            "agent:h/s/a".into(),
            now - KEEP_DOWN_GRACE - chrono::Duration::seconds(1),
        );
        assert!(
            s.covering_keep("h", 60, Some(t0), None, desc, now)
                .is_none()
        );
        assert!(
            !s.covering_keeps_for_automation("h", 60, Some(t0), None, desc, now)
                .is_empty(),
            "an automatic stop does not use the owner being down as license"
        );
        assert!(
            !s.covering_keeps_for_automation(
                "h",
                61,
                Some(t0 + chrono::Duration::minutes(1)),
                None,
                desc,
                now
            )
            .is_empty(),
            "the stop veto covers the same descendants"
        );
        s.test_keep_mut("h", 60).unwrap().until = Some(now - chrono::Duration::minutes(1));
        assert!(
            s.covering_keeps_for_automation("h", 60, Some(t0), None, desc, now)
                .is_empty(),
            "an expired deadline is no stop veto"
        );
    }

    #[test]
    fn an_orphan_proof_without_the_processs_start_is_refused() {
        let mut s = State::default();
        s.apply(
            &ev(
                ActorKind::Host,
                Known::ProcessOrphaned(ProcessOrphaned {
                    host: "h".into(),
                    pid: 42,
                    cwd: Some("/w".into()),
                    why: Some("worktree gone".into()),
                    since: None,
                    started: None,
                }),
            )
            .into_event(),
        );
        assert!(
            s.orphans().next().is_none(),
            "no process start, no proof: a reused pid must never inherit it"
        );
    }

    #[test]
    fn an_orphan_proof_folds_and_clears() {
        let mut s = State::default();
        let t0 = Utc::now();
        let seen = ev(
            ActorKind::Host,
            Known::ProcessOrphaned(ProcessOrphaned {
                host: "h".into(),
                pid: 27634,
                cwd: Some("/w/shard".into()),
                why: Some("sim lock owner dead".into()),
                since: None,
                started: Some(t0),
            }),
        )
        .into_event();
        s.apply(&seen);
        let o = &s.orphan("h", 27634).unwrap();
        assert_eq!(o.why, "sim lock owner dead");
        assert_eq!(o.since, seen.ts);
        assert_eq!(o.started, t0);
        let clear = ev(
            ActorKind::Host,
            Known::ProcessOrphaned(ProcessOrphaned {
                host: "h".into(),
                pid: 27634,
                cwd: None,
                why: None,
                since: None,
                started: None,
            }),
        )
        .into_event();
        s.apply(&clear);
        assert!(s.orphans().next().is_none());
    }

    #[test]
    fn process_proof_events_fold_as_one_attempt_state_machine() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |min| t0 + chrono::Duration::minutes(min);
        let mut s = State::default();
        let scan = |started, why: Option<&str>, ts| {
            let mut e = ev(
                ActorKind::Host,
                Known::ProcessOrphaned(ProcessOrphaned {
                    host: "h".into(),
                    pid: 42,
                    cwd: Some("/w".into()),
                    why: why.map(str::to_string),
                    since: None,
                    started,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        let keep = |started, ts| {
            let mut e = ev(
                ActorKind::Agent,
                Known::ProcessKept(ProcessKept {
                    start: None,
                    host: "h".into(),
                    pid: 42,
                    agent: "agent:h/s/a".into(),
                    why: "review server".into(),
                    until: None,
                    started,
                    cwd: None,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AgentUp(AgentUp {
                    agent: "agent:h/s/a".into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Working,
                    pane: None,
                }),
            )
            .into_event(),
        );
        s.apply(&scan(Some(at(0)), Some("worktree gone"), at(1)));
        assert!(s.orphan("h", 42).is_some());
        s.apply(&keep(at(0), at(2)));
        assert!(
            s.keep("h", 42).is_some(),
            "a same-attempt keep claims the proof"
        );
        s.apply(&scan(Some(at(0)), Some("worktree gone"), at(3)));
        assert!(
            s.keep("h", 42).is_some(),
            "a scan proof does not undo the live claim for that process"
        );
        s.apply(&scan(Some(at(4)), Some("worktree gone"), at(5)));
        assert!(
            s.keep("h", 42).is_some(),
            "another start on a kept pid does not end the keep: a stepped clock reads the \
             kept process so, and only the host seeing it gone ends the claim"
        );
        let mut unkept = ev(
            ActorKind::Host,
            Known::ProcessUnkept(ProcessUnkept {
                host: "h".into(),
                pid: 42,
                started: at(0),
            }),
        )
        .into_event();
        unkept.ts = at(5);
        s.apply(&unkept);
        s.apply(&scan(Some(at(4)), Some("worktree gone"), at(5)));
        assert_eq!(
            s.orphan("h", 42).map(|o| o.started),
            Some(at(4)),
            "the reused pid is a new process attempt, not the claimed one"
        );
        s.apply(&scan(Some(at(3)), Some("parent gone"), at(6)));
        assert_eq!(
            s.orphan("h", 42).map(|o| o.started),
            Some(at(4)),
            "a late proof of the older attempt is refused"
        );
        s.apply(&scan(Some(at(4)), None, at(7)));
        assert!(
            matches!(
                s.proof("h", 42).map(|p| &p.state),
                Some(crate::proof::ProofState::Unproved { .. })
            ),
            "the scan clear ends the proof state"
        );
        s.apply(&scan(Some(at(3)), Some("parent gone"), at(8)));
        assert!(
            s.orphan("h", 42).is_none(),
            "the tombstone refuses the ended attempt's late proof"
        );
    }

    #[test]
    fn a_lapsed_keep_does_not_block_the_same_attempts_service_claim() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |min| t0 + chrono::Duration::minutes(min);
        let mut s = State::default();
        s.apply(&up_ev("agent:h/s/a"));
        let mut keep = ev(
            ActorKind::Agent,
            Known::ProcessKept(ProcessKept {
                start: None,
                host: "h".into(),
                pid: 42,
                agent: "agent:h/s/a".into(),
                why: "review server".into(),
                until: Some(at(2)),
                started: at(0),
                cwd: None,
            }),
        )
        .into_event();
        keep.ts = at(1);
        s.apply(&keep);
        assert!(s.keep("h", 42).is_some());
        let mut service = ev(
            ActorKind::Host,
            Known::ProcessService(ProcessService {
                host: "h".into(),
                pid: 42,
                unit: Some("example.service".into()),
                started: Some(at(0)),
            }),
        )
        .into_event();
        service.ts = at(3);
        s.apply(&service);
        assert!(
            s.service("h", 42).is_some(),
            "a keep whose deadline passed ends before the service claim folds"
        );
    }

    #[test]
    fn a_lapsed_keep_does_not_block_the_same_attempts_scan_proof() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |min| t0 + chrono::Duration::minutes(min);
        let mut s = State::default();
        s.apply(&up_ev("agent:h/s/a"));
        let mut keep = ev(
            ActorKind::Agent,
            Known::ProcessKept(ProcessKept {
                start: None,
                host: "h".into(),
                pid: 42,
                agent: "agent:h/s/a".into(),
                why: "review server".into(),
                until: Some(at(2)),
                started: at(0),
                cwd: None,
            }),
        )
        .into_event();
        keep.ts = at(1);
        s.apply(&keep);
        assert!(s.keep("h", 42).is_some());
        let mut scan = ev(
            ActorKind::Host,
            Known::ProcessOrphaned(ProcessOrphaned {
                host: "h".into(),
                pid: 42,
                cwd: Some("/w".into()),
                why: Some("worktree gone".into()),
                since: None,
                started: Some(at(0)),
            }),
        )
        .into_event();
        scan.ts = at(3);
        s.apply(&scan);
        assert!(
            s.orphan("h", 42).is_some(),
            "a keep whose deadline passed ends before the same attempt's scan proof folds"
        );
    }

    #[test]
    fn a_host_unkeeps_only_the_process_attempt_it_names() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |min| t0 + chrono::Duration::minutes(min);
        let keep = |started, ts| {
            let mut e = ev(
                ActorKind::Agent,
                Known::ProcessKept(ProcessKept {
                    start: None,
                    host: "h".into(),
                    pid: 42,
                    agent: "agent:h/s/a".into(),
                    why: "review server".into(),
                    until: None,
                    started,
                    cwd: None,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        let unkept = |started, ts| {
            let mut e = ev(
                ActorKind::Host,
                Known::ProcessUnkept(ProcessUnkept {
                    host: "h".into(),
                    pid: 42,
                    started,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        let mut s = State::default();
        s.apply(&up_ev("agent:h/s/a"));
        s.apply(&keep(at(0), at(1)));
        s.apply(&unkept(at(1), at(2)));
        assert!(
            s.keep("h", 42).is_some(),
            "another attempt's end does not clear this one"
        );
        let mut agent_writer = unkept(at(0), at(3));
        agent_writer.actor.kind = ActorKind::Agent;
        s.apply(&agent_writer);
        assert!(
            s.keep("h", 42).is_some(),
            "only a host actor may end a keep from the process table"
        );
        let mut wrong_host = unkept(at(0), at(3));
        wrong_host.actor.id = "host:other".into();
        s.apply(&wrong_host);
        assert!(s.keep("h", 42).is_some(), "only the pid's own host ends it");
        s.apply(&unkept(at(0), at(4)));
        assert!(
            matches!(
                s.proof("h", 42).map(|p| &p.state),
                Some(crate::proof::ProofState::Unproved { .. })
            ),
            "the host's scan end clears the process attempt the keep named"
        );
    }

    #[test]
    fn a_down_lapsed_keep_is_not_ended_by_a_scan_proof() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |min| t0 + chrono::Duration::minutes(min);
        let started = at(0);
        let mut s = State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 42,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "review server".into(),
            until: None,
            started,
            cwd: None,
            since: at(1),
        });
        s.agents.insert_away(
            "agent:h/s/a".into(),
            at(1) - KEEP_DOWN_GRACE - chrono::Duration::seconds(1),
        );
        let mut scan = ev(
            ActorKind::Host,
            Known::ProcessOrphaned(ProcessOrphaned {
                host: "h".into(),
                pid: 42,
                cwd: Some("/w".into()),
                why: Some("worktree gone".into()),
                since: None,
                started: Some(started),
            }),
        )
        .into_event();
        scan.ts = at(2);
        s.apply(&scan);
        assert!(
            s.keep("h", 42).is_some(),
            "an owner may come back: a keep lapsed only by being down stays a record and vetoes automatic stops"
        );
    }

    #[test]
    fn an_invalid_scan_proof_does_not_end_a_lapsed_keep() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |min| t0 + chrono::Duration::minutes(min);
        let started = at(0);
        let mut s = State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 42,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "review server".into(),
            until: None,
            started,
            cwd: None,
            since: at(1),
        });
        s.agents.insert_away(
            "agent:h/s/a".into(),
            at(1) - KEEP_DOWN_GRACE - chrono::Duration::seconds(1),
        );
        let mut scan = ev(
            ActorKind::Host,
            Known::ProcessOrphaned(ProcessOrphaned {
                host: "h".into(),
                pid: 42,
                cwd: Some("/w".into()),
                why: Some("worktree gone".into()),
                since: None,
                started: None,
            }),
        )
        .into_event();
        scan.ts = at(2);
        s.apply(&scan);
        assert!(
            s.keep("h", 42).is_some(),
            "a positive proof without its process attempt must not end the keep it cannot replace"
        );
    }

    #[test]
    fn a_keep_whose_until_is_already_past_folds_nothing() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |min| t0 + chrono::Duration::minutes(min);
        let mut s = State::default();
        s.apply(&up_ev("agent:h/s/a"));
        let mut keep = ev(
            ActorKind::Agent,
            Known::ProcessKept(ProcessKept {
                start: None,
                host: "h".into(),
                pid: 42,
                agent: "agent:h/s/a".into(),
                why: "review server".into(),
                until: Some(at(0)),
                started: at(-1),
                cwd: None,
            }),
        )
        .into_event();
        keep.ts = at(1);
        s.apply(&keep);
        assert!(
            s.proof("h", 42).is_none(),
            "a keep already past its deadline is not a claim"
        );
    }

    #[test]
    fn an_unproved_tombstone_prunes_after_a_day() {
        let t0 = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |min| t0 + chrono::Duration::minutes(min);
        let mut s = State::default();
        let scan = |pid, started, why: Option<&str>, ts| {
            let mut e = ev(
                ActorKind::Host,
                Known::ProcessOrphaned(ProcessOrphaned {
                    host: "h".into(),
                    pid,
                    cwd: Some("/w".into()),
                    why: why.map(str::to_string),
                    since: None,
                    started,
                }),
            )
            .into_event();
            e.ts = ts;
            e
        };
        s.apply(&scan(42, Some(at(0)), Some("worktree gone"), at(1)));
        s.apply(&scan(42, Some(at(0)), None, at(2)));
        assert!(s.proof("h", 42).is_some(), "the clear leaves a tombstone");
        s.apply(&scan(
            43,
            None,
            None,
            at(2) + crate::state::PROOF_TOMBSTONE_KEPT + chrono::Duration::minutes(1),
        ));
        assert!(
            s.proof("h", 42).is_none(),
            "an old tombstone does not grow the state forever"
        );
    }

    #[test]
    fn a_live_worktree_scan_proof_folds_report_only_not_killable() {
        let mut s = State::default();
        let started = Utc::now();
        s.apply(
            &ev(
                ActorKind::Host,
                Known::ProcessOrphaned(ProcessOrphaned {
                    host: "h".into(),
                    pid: 42,
                    cwd: Some("/w".into()),
                    why: Some(crate::scan::LIVE_WHY.into()),
                    since: None,
                    started: Some(started),
                }),
            )
            .into_event(),
        );
        let proof = s.proof("h", 42).unwrap();
        assert!(proof.report_only());
        assert_eq!(
            crate::proof::may_kill(Some(proof), Some(started)),
            Err(crate::proof::KillRefusal::ReportOnly)
        );
    }

    #[test]
    fn a_service_report_folds_only_from_its_own_host_and_clears() {
        let mut s = State::default();
        let t0 = Utc::now();
        let report = |kind, host: &str, pid: u32, unit: Option<&str>, started| {
            ev(
                kind,
                Known::ProcessService(ProcessService {
                    host: host.into(),
                    pid,
                    unit: unit.map(str::to_string),
                    started,
                }),
            )
            .into_event()
        };
        s.apply(&report(
            ActorKind::Host,
            "h",
            100,
            Some("x.service"),
            Some(t0),
        ));
        assert_eq!(s.service("h", 100).unwrap().unit, "x.service");
        // Only the host it names may report or clear: an agent, or another host, folds
        // nothing — a token must not spare a pid another host would prove an orphan.
        s.apply(&report(
            ActorKind::Agent,
            "h",
            101,
            Some("y.service"),
            Some(t0),
        ));
        let mut foreign = report(ActorKind::Host, "h", 101, Some("y.service"), Some(t0));
        foreign.actor.id = "host:other".into();
        s.apply(&foreign);
        let mut own_other = report(ActorKind::Host, "other", 102, Some("z.service"), Some(t0));
        own_other.actor.id = "host:other".into();
        s.apply(&own_other);
        assert!(!s.service("h", 101).is_some());
        assert_eq!(s.service("other", 102).unwrap().unit, "z.service");
        // The record names the process it saw: a reused pid is no service's own.
        assert_eq!(s.service_of("h", 100, Some(t0)), Some("x.service"));
        assert_eq!(
            s.service_of("h", 100, Some(t0 + chrono::Duration::seconds(1))),
            None
        );
        assert_eq!(s.service_of("h", 100, None), None);
        // A service report that cannot name the process attempt folds nothing: it must
        // never erase the orphan proof already standing for the pid.
        s.apply(
            &ev(
                ActorKind::Host,
                Known::ProcessOrphaned(ProcessOrphaned {
                    host: "h".into(),
                    pid: 103,
                    cwd: Some("/w".into()),
                    why: Some("worktree gone".into()),
                    since: None,
                    started: Some(t0),
                }),
            )
            .into_event(),
        );
        s.apply(&report(
            ActorKind::Host,
            "h",
            103,
            Some("mystery.service"),
            None,
        ));
        assert!(
            s.service("h", 103).is_none()
                && s.proof("h", 103)
                    .and_then(ProcProof::killable_orphan)
                    .is_some(),
            "no start, no service claim over a killable proof"
        );
        // A re-report renames the unit, keeping the first `since`; none clears.
        let rename = report(ActorKind::Host, "h", 100, Some("x2.service"), Some(t0));
        let since = s.service("h", 100).unwrap().since;
        s.apply(&rename);
        assert_eq!(s.service("h", 100).unwrap().unit, "x2.service");
        assert_eq!(s.service("h", 100).unwrap().since, since);
        s.apply(&report(ActorKind::Host, "h", 100, None, None));
        assert!(!s.service("h", 100).is_some());
        assert!(s.service("other", 102).is_some());
    }
}
