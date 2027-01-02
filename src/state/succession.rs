//! A successor takes its predecessor's name (#1356): `agent.renamed` of rule `succeed`. One
//! fold step moves the earlier incarnation's own records (its presence, its spawn, what its
//! session said) to `prev`, leaves on the name what belongs to the job (role, tells, asks,
//! keeps, tasks, led agents), and gives the successor's records the name. Also the one place
//! that says which agent an id names now (`State::current`, `State::agents_named`).

use super::*;
use crate::event::AgentRenamed;
use crate::handoff::{Handoff, Input, NameMove};

/// `agent.renamed`'s rule for a successor that takes the name of an earlier incarnation.
pub const SUCCEED: &str = "succeed";

/// How long the tells of a name wait for its successor.
const RING_HELD: chrono::Duration = chrono::Duration::minutes(10);

/// Appended to `name`, which is cut so the result fits herdr's 32 characters.
fn suffixed(name: &str, suffix: &str) -> String {
    let base: String = name.chars().take(32 - suffix.len()).collect();
    format!("{}{suffix}", base.trim_end_matches(['-', '_']))
}

/// The names an earlier session of `name` may be kept under, in the order they are tried.
fn prev_names(name: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(suffixed(name, "-prev"))
        .chain((2..10).map(move |n| suffixed(name, &format!("-prev-{n}"))))
}

/// The working ids a successor of `name` may have until it takes the name, in the order they
/// are tried.
fn next_names(name: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(suffixed(name, "-next"))
        .chain((2..100).map(move |n| suffixed(name, &format!("-next-{n}"))))
}

/// Whether `id` is a working id of a successor of `of`.
fn is_next_of(id: &str, of: &str) -> bool {
    let (Some((a, name)), Some((b, of))) = (id.rsplit_once('/'), of.rsplit_once('/')) else {
        return false;
    };
    a == b && next_names(of).any(|n| n == name)
}

/// Whether `id` is what an earlier session of the agent `of` is kept under.
pub fn is_prev_of(id: &str, of: &str) -> bool {
    let (Some((a, name)), Some((b, of))) = (id.rsplit_once('/'), of.rsplit_once('/')) else {
        return false;
    };
    a == b && prev_names(of).any(|n| n == name)
}

/// Whether a pane named `n` is `agent`'s. A succession cut off after its pane rename leaves it
/// under a `-prev` name while the records still say `agent` (#1356). Whoever asks of the pane a
/// replacement replaced asks this; a retire asks [`State::retire_takes`].
pub(crate) fn goes_by(agent: &str, n: &str) -> bool {
    let (base, name) = agent.rsplit_once('/').unwrap_or(("", agent));
    n == name || is_prev_of(&format!("{base}/{n}"), agent)
}

/// A handoff whose successor is up and has still to take the name.
#[derive(Debug, Clone, PartialEq)]
pub struct NameDue {
    /// The id of the name.
    pub name: String,
    /// The id the successor works under until then.
    pub successor: String,
}

impl State {
    /// The agent `id` names now: itself, or what a rename or a succession made of it. Every
    /// lookup of an agent by an id that came from outside the fold (a command, a pane, an older
    /// event) goes through here or through `agents_named`.
    pub fn current<'a>(&'a self, id: &'a str) -> &'a str {
        self.renamed_to(id).map_or(id, String::as_str)
    }

    /// The up agent that runs the work of `id`, which a handoff replaced: the end of the chain of
    /// handoffs. `None` while that one has still to take the name of `id`, and with nobody up.
    pub(crate) fn heir(&self, id: &str) -> Option<String> {
        let by = match &self.spawn_of(id)?.handoff {
            Handoff::Replaced {
                name: NameMove::Due,
                ..
            } => return None,
            Handoff::Replaced { by, .. } => by,
            _ => return None,
        };
        Some(self.running_now(by)).filter(|now| now != id && self.agents.contains_key(now))
    }

    /// The up agents called `name` for short; when there is none, those that were called so
    /// until a rename or a succession.
    pub fn agents_named(&self, name: &str) -> Vec<&String> {
        let up: Vec<&String> = self
            .agents
            .keys()
            .filter(|a| crate::agent_id::short(a) == name)
            .collect();
        if !up.is_empty() {
            return up;
        }
        self.renamed
            .keys()
            .filter(|old| old.starts_with("agent:") && crate::agent_id::short(old) == name)
            .filter_map(|old| self.renamed_to(old))
            .filter(|id| self.agents.contains_key(id))
            .collect()
    }

    /// The succession `name` waits for: its current spawn was replaced by one that asked for the
    /// name, and that one is up.
    pub fn name_due(&self, name: &str) -> Option<NameDue> {
        match &self.spawn_of(name)?.handoff {
            Handoff::Replaced {
                by,
                name: NameMove::Due,
                ..
            } if self.agents.contains_key(by) => Some(NameDue {
                name: name.into(),
                successor: by.clone(),
            }),
            _ => None,
        }
    }

    /// The spawn `r` asked for, once its agent has the name it asked for.
    pub(crate) fn under_its_name(&self, r: &crate::event::SpawnRequested) -> Option<&Spawn> {
        let now = self.current(&r.agent);
        (r.takes_name == Some(true) && now != r.agent)
            .then(|| self.spawn_of(now))
            .flatten()
    }

    /// Whether a tell to `name` waits for the successor that is about to take the name, so it is
    /// rung once and to the session that stays. Only `RING_HELD` long: a succession that hangs
    /// does not make the name deaf.
    pub fn rings_held(&self, name: &str, now: DateTime<Utc>) -> bool {
        self.name_due(name).is_some_and(|due| {
            self.spawn_of(&due.successor)
                .and_then(Spawn::answered)
                .is_some_and(|at| now - at < RING_HELD)
        })
    }

    /// The id the present session of `name` is kept under once a successor has the name: the
    /// first nobody holds, or that an earlier incarnation of `name` left.
    pub fn prev_id(&self, name: &str) -> Option<String> {
        let (base, short) = name.rsplit_once('/')?;
        prev_names(short)
            .map(|n| format!("{base}/{n}"))
            .find(|id| self.prev_problem(id, name).is_none())
    }

    /// The id a successor of the lead `name` on `host` works under until it takes the name: the
    /// first `<name>-next` that `taken` does not know. `None` while a host does not follow
    /// successions: the hub would refuse the name, so the handoff keeps to names of its own.
    pub fn next_id(
        &self,
        name: &str,
        host: &str,
        now: DateTime<Utc>,
        taken: impl Fn(&str) -> bool,
    ) -> Option<String> {
        if self.succession_unfollowed(now, host).is_some() {
            return None;
        }
        let (base, short) = name.rsplit_once('/')?;
        next_names(short)
            .map(|n| format!("{base}/{n}"))
            .find(|id| !taken(id))
    }

    /// The `prev` with which a rename of `from` to `to` is a succession: nobody is up under
    /// `to`, and the records it still has are those of an earlier incarnation of `from`'s job.
    pub fn takes_name_over(&self, from: &str, to: &str) -> Option<String> {
        (!self.agents.contains_key(to) && self.mentions(to) && self.same_job(from, to))
            .then(|| self.prev_id(to))
            .flatten()
    }

    fn prev_problem(&self, prev: &str, name: &str) -> Option<String> {
        if !is_prev_of(prev, name) {
            return Some(format!("{prev} is no name of an earlier session of {name}"));
        }
        if self.agents.contains_key(prev) {
            return Some(format!("{prev} is up"));
        }
        // While a handoff of `name` waits, its earlier sessions point at the new successor too.
        let ours = self
            .successors
            .get(prev)
            .is_some_and(|now| now == name || self.successors.get(name) == Some(now));
        (!ours && self.mentions(prev))
            .then(|| format!("{prev} still names another agent's records"))
    }

    /// Whether the log proves that `from` does the job `name` did: it runs the work a chain of
    /// handoffs took from `name`, or it holds the standing lead declared under `name`.
    fn same_job(&self, from: &str, name: &str) -> bool {
        self.successors.get(name).is_some_and(|now| now == from)
            || self
                .standing_leads
                .values()
                .any(|s| s.agent == name && s.holder == from)
    }

    /// Why no succession may be written yet: a replica on an older binary would keep two ids.
    fn succession_unfollowed(&self, ts: DateTime<Utc>, host: &str) -> Option<String> {
        let newest = self.hosts.values().map(|h| h.ts).max().unwrap_or(ts);
        let recent = newest - chrono::Duration::days(7);
        let mut old: Vec<&str> = self
            .hosts
            .iter()
            .filter(|(name, h)| !h.succeeds && (h.ts >= recent || *name == host))
            .map(|(name, _)| name.as_str())
            .collect();
        if !self.hosts.contains_key(host) {
            old.push(host);
        }
        (!old.is_empty()).then(|| {
            format!(
                "host {} has not reported succeeds; update it (`agent-fleet self-update`)",
                old.join(", ")
            )
        })
    }

    /// Why the hub refuses an `agent.renamed` of rule `succeed`: only a live agent in its own
    /// pane takes a name, only the name of the agent whose handoff it is due from or, once
    /// nobody is up or coming up under it, of an earlier incarnation of its own job; written by
    /// its host or whoever may rename it.
    pub fn refuses_succession(&self, e: &Event) -> Option<String> {
        let is_one = matches!(&e.body, Body::Known(Known::AgentRenamed(r)) if r.rule == SUCCEED);
        self.against_succession(e)
            .or_else(|| is_one.then(|| self.unreadable()).flatten())
    }

    /// `refuses_succession` but for a state that does not read back, which `rename` tells.
    fn against_succession(&self, e: &Event) -> Option<String> {
        let Body::Known(Known::AgentRenamed(r)) = &e.body else {
            return None;
        };
        if r.rule != SUCCEED {
            return None;
        }
        let (Some(from), Some(prev)) = (r.from.as_deref(), r.prev.as_deref()) else {
            return Some("a succession names the successor (`from`) and `prev`".into());
        };
        let Some(a) = self.agents.get(from) else {
            return Some(format!("{from} is not up"));
        };
        let base = |id: &str| id.rsplit_once('/').map(|(b, _)| b.to_string());
        if from == r.agent || base(from) != base(&r.agent) {
            return Some(format!(
                "{} is not another name on {from}'s host and session",
                r.agent
            ));
        }
        if let Some(why) = name_problem(crate::agent_id::short(&r.agent)) {
            return Some(why);
        }
        if a.pane.as_deref() != Some(r.pane.as_str()) {
            return Some(format!("{from} is not in pane {}", r.pane));
        }
        // One pane runs one session: with the name up in it, the succession is done (#2923).
        let held = self.agents.get(&r.agent).and_then(|a| a.pane.as_deref());
        if held == Some(r.pane.as_str()) {
            return Some(format!(
                "{} is up in pane {} already",
                crate::agent_id::short(&r.agent),
                r.pane
            ));
        }
        let due = self.name_due(&r.agent).is_some_and(|d| d.successor == from);
        if !due {
            if self.agents.contains_key(&r.agent) {
                return Some(format!(
                    "{} is up and handed its name to nobody",
                    crate::agent_id::short(&r.agent)
                ));
            }
            if self
                .spawns
                .values()
                .any(|s| s.request.agent == r.agent && self.spawn_pending(s, e.ts))
            {
                return Some(format!("{} is being started", r.agent));
            }
            if !self.same_job(from, &r.agent) {
                return Some(format!(
                    "{} still names an earlier agent's records (a role, tells, keeps), and nothing proves it did {from}'s job: pick another name",
                    crate::agent_id::short(&r.agent)
                ));
            }
        }
        if let Some(why) = self.prev_problem(prev, &r.agent) {
            return Some(why);
        }
        if let Some(why) = self.succession_unfollowed(e.ts, &a.host) {
            return Some(why);
        }
        let by = e.actor.id.as_str();
        (by != format!("host:{}", a.host))
            .then(|| self.refuses_renamer(by, from))
            .flatten()
    }

    /// The fold of a succession; one the hub would refuse changes nothing.
    pub(super) fn fold_succession(&mut self, e: &Event, d: &AgentRenamed) {
        let (None, Some(from), Some(prev)) = (
            self.against_succession(e),
            d.from.as_deref(),
            d.prev.as_deref(),
        ) else {
            return;
        };
        let before = self.clone();
        self.retire_name(&d.agent, prev, from);
        self.merge_given(from, &d.agent);
        // A state `rename` cannot rewrite: then nothing moves.
        if self.rename(from, &d.agent).is_err() || !self.agents.contains_key(&d.agent) {
            *self = before;
            return;
        }
        // The successor's `agent.up` came under its working id: under the name it is new.
        self.goals_hear(Heard::NewSession(&d.agent));
        for sp in self.spawns.values_mut() {
            if sp.request.agent == d.agent {
                sp.request.name = crate::agent_id::short(&d.agent).into();
            }
        }
    }

    /// The records of the incarnation that had `name` go to `prev`: those of its session and its
    /// spawns, and its working ids. What is addressed to the name, or names it as a lead, owner
    /// or keeper, stays.
    fn retire_name(&mut self, name: &str, prev: &str, successor: &str) {
        // Unread, and rung to a conversation that is not the name's any more: rung again.
        self.forget_rings(name);
        self.agents.forget(prev);
        self.agents.rename(name, prev);
        self.agents.apply(prev, crate::presence::Move::Settle);
        macro_rules! moved {
            ($($map:ident),* $(,)?) => {$(
                match self.$map.remove(name) {
                    Some(v) => { self.$map.insert(prev.to_string(), v); }
                    None => { self.$map.remove(prev); }
                }
            )*};
        }
        moved!(
            waiting,
            reports,
            told,
            delivered,
            idle,
            first_cwd,
            rotations,
            episodes,
            stalls,
            never_started,
            stuck,
            signals,
            compactions,
            resets,
            context,
            context_dropped,
            tools,
            up_in,
        );
        // The working id it was spawned under is its scratch dir, not the successor's (#1634).
        // A name given by hand is an address, and stays with the name.
        for (old, now) in &mut self.renamed {
            if now == name && is_next_of(old, name) {
                *now = prev.into();
            }
        }
        for j in self.job_sessions.values_mut().filter(|j| j.agent == name) {
            j.agent = prev.into();
        }
        for k in self.killed.values_mut().filter(|k| k.agent == name) {
            k.agent = prev.into();
        }
        for r in self
            .retires
            .values_mut()
            .filter(|r| r.request.agent == name)
        {
            r.request.agent = prev.into();
        }
        for r in self
            .restarts
            .values_mut()
            .filter(|r| r.request.agent == name)
        {
            r.request.agent = prev.into();
        }
        let current = self.spawn_entry_of(name).map(|(id, _)| id.clone());
        if let Some(sp) = current.and_then(|id| self.spawns.get_mut(&id))
            && let Some(next) = crate::handoff::next(
                &sp.handoff,
                &Input::NameTaken {
                    by: successor.into(),
                },
            )
        {
            sp.handoff = next;
        }
        for sp in self.spawns.values_mut() {
            if sp.request.agent == name {
                sp.request.agent = prev.into();
                sp.request.name = crate::agent_id::short(prev).into();
            }
            // Written before #640: `replaces` names the agent, which is `prev` now.
            if sp.request.replaces.as_deref() == Some(name) {
                sp.request.replaces = Some(prev.into());
            }
        }
        if self.spawned.contains(name) {
            self.spawned.insert(prev.into());
        }
        self.renamed.remove(prev);
        self.successors.remove(name);
        self.successors.insert(prev.into(), successor.into());
    }

    /// The earlier session the name `now` was taken from that `is` holds for.
    fn earlier(&self, now: &str, is: impl Fn(&Agent) -> bool) -> Option<&String> {
        self.successors
            .iter()
            .filter(|(prev, n)| *n == now && is_prev_of(prev, now))
            .map(|(prev, _)| prev)
            .find(|prev| self.agents.get(prev).is_some_and(&is))
    }

    /// Whom a report about the session `session` of `agent` is about: an earlier session a
    /// successor took the name from may still be reported under it, by a host that has not
    /// folded the succession.
    pub(super) fn session_owner(&self, agent: &str, session: &str) -> Option<&String> {
        self.agents.get(agent).filter(|a| a.session != session)?;
        self.earlier(agent, |a| a.session == session)
    }

    /// The same for an `agent.up` in `pane`.
    pub(super) fn pane_owner(&self, agent: &str, host: &str, pane: &str) -> Option<&String> {
        self.agents
            .get(agent)
            .filter(|a| a.pane.as_deref() != Some(pane))?;
        self.earlier(agent, |a| a.host == host && a.pane.as_deref() == Some(pane))
    }

    /// Whether a retire of `agent` may close `pane`, which the multiplexer names `n`. Its own
    /// name always. A `-prev` one is also what a succession leaves its predecessor under, which
    /// may be alive: only where the fold has `agent` itself up in that very pane, and no earlier
    /// session in it, is it the succession cut off after its rename (#2864).
    pub(crate) fn retire_takes(&self, agent: &str, pane: &str, n: &str) -> bool {
        n == crate::agent_id::short(agent)
            || goes_by(agent, n)
                && self
                    .agents
                    .get(agent)
                    .is_some_and(|a| a.pane.as_deref() == Some(pane))
                && !self.earlier_pane(agent, pane)
    }

    /// Whether the fold has `pane` as an earlier session's of `agent`: nothing for `agent` is
    /// typed there, though the host's own record may still say so.
    pub fn earlier_pane(&self, agent: &str, pane: &str) -> bool {
        self.earlier(agent, |a| a.pane.as_deref() == Some(pane))
            .is_some()
    }
}

#[cfg(test)]
impl State {
    /// Test fixture: a state whose wire shape does not read back (a number that is none).
    pub(crate) fn make_unreadable(&mut self) {
        let h = self.hosts.get_mut("h").unwrap();
        let mut load: crate::event::MachineStats = serde_json::from_value(serde_json::json!({
            "load1": 0.0, "load5": 0.0, "load15": 0.0, "cores": 1,
            "memory_used": 0, "memory_total": 0 }))
        .unwrap();
        load.load1 = f64::NAN;
        h.machine = Some(load);
    }

    /// Test fixture: `host` reports, now, whether it follows successions.
    pub(crate) fn follows_successions(&mut self, host: &str, succeeds: bool) {
        self.follows_renames(host);
        self.hosts.get_mut(host).unwrap().succeeds = succeeds;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::from;
    use crate::tell::MailState;
    use chrono::Duration;

    pub(crate) const NAME: &str = "agent:h/s/ui-lead";
    pub(crate) const NEXT: &str = "agent:h/s/ui-lead-next";
    const NEXT_2: &str = "agent:h/s/ui-lead-next-2";
    const PREV: &str = "agent:h/s/ui-lead-prev";
    const HOST: &str = "host:h";

    /// A fold whose events are a second apart.
    pub(crate) struct Fleet {
        pub(crate) s: State,
        pub(crate) at: DateTime<Utc>,
        /// What `fold` folded, in order.
        log: Vec<Event>,
    }

    impl Fleet {
        fn new() -> Self {
            let mut s = State::default();
            s.follows_successions("h", true);
            Self {
                s,
                at: Utc::now() - Duration::hours(1),
                log: Vec::new(),
            }
        }

        pub(crate) fn event(&mut self, by: &str, body: Known, re: Option<&str>) -> Event {
            let mut e = from(by, body);
            e.re = re.map(Into::into);
            let mut e = e.into_event();
            self.at += Duration::seconds(1);
            e.ts = self.at;
            e
        }

        pub(crate) fn fold(&mut self, by: &str, body: Known, re: Option<&str>) -> Event {
            let e = self.event(by, body, re);
            self.s.apply(&e);
            self.log.push(e.clone());
            e
        }

        fn up(&mut self, agent: &str, pane: &str) -> String {
            let body = Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some(pane.into()),
            });
            self.fold(HOST, body, None).id
        }

        fn down(&mut self, agent: &str, session: &str) {
            let body = Known::AgentDown(AgentDown {
                agent: agent.into(),
                reason: None,
                session: Some(session.into()),
            });
            self.fold(HOST, body, None);
        }

        /// The pane of `agent` closed: it is gone and not due back.
        fn close(&mut self, agent: &str, session: &str) {
            let body = Known::AgentDown(AgentDown {
                agent: agent.into(),
                reason: Some("pane closed".into()),
                session: Some(session.into()),
            });
            self.fold(HOST, body, None);
            assert!(!self.s.agents.contains_key(agent), "{agent} is up");
            assert!(!self.s.agents.returning(agent), "{agent} is due back");
        }

        fn role(&mut self, agent: &str, level: Level, lead: &str) {
            let body = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: Some(lead.into()),
                domain: None,
            });
            self.fold(HOST, body, None);
        }

        pub(crate) fn ask(
            &mut self,
            agent: &str,
            replaces: Option<&str>,
            takes_name: bool,
        ) -> String {
            let mut r: SpawnRequested = serde_json::from_value(serde_json::json!({
                "name": crate::agent_id::short(agent), "agent": agent, "host": "h",
                "session": "s", "repo": "o/r", "branch": "b", "profile": "p", "brief": "x",
                "why": "t", "level": "domain-lead"
            }))
            .unwrap();
            r.replaces = replaces.map(Into::into);
            r.takes_name = takes_name.then_some(true);
            self.fold(HOST, Known::SpawnRequested(Box::new(r)), None).id
        }

        fn answer(&mut self, agent: &str, request: &str, pane: &str) {
            let body = Known::SpawnResult(SpawnResult {
                branch: None,
                agent: agent.into(),
                ok: true,
                pane: Some(pane.into()),
                worktree: None,
                error: None,
                model: None,
            });
            self.fold(HOST, body, Some(request));
        }

        fn tell(&mut self, to: &str) -> String {
            let body = Known::MsgSent(MsgSent {
                to: to.into(),
                kind: "GO".into(),
                reference: "x".into(),
                text: "hi".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            self.fold("agent:h/s/boss", body, None).id
        }

        fn rung(&mut self, to: &str, tell: &str) {
            let body = Known::MsgDelivered(MsgDelivered {
                to: to.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: true,
            });
            self.fold(HOST, body, Some(tell));
        }

        fn unread(&self, me: &str) -> Vec<String> {
            let now = self.at;
            let v = self.s.unread_for(me, now);
            v.into_iter().map(|(id, _)| id.clone()).collect()
        }

        fn read(&mut self, me: &str) -> Vec<String> {
            let ids = self.unread(me);
            for id in &ids {
                self.fold(me, Known::MsgRead(MsgRead {}), Some(id));
            }
            ids
        }

        /// `NAME` up in `w0`, a lead with one agent under it.
        pub(crate) fn lead() -> (Self, String) {
            let mut f = Self::new();
            f.up("agent:h/s/boss", "wb");
            let asked = f.ask(NAME, None, false);
            f.answer(NAME, &asked, "w0");
            let session = f.up(NAME, "w0");
            f.role(NAME, Level::DomainLead, "agent:h/s/boss");
            f.up("agent:h/s/worker", "ww");
            f.role("agent:h/s/worker", Level::Implementer, NAME);
            (f, session)
        }

        /// A handoff of `NAME` whose successor is up in `pane` and has the name to take.
        pub(crate) fn due(&mut self, pane: &str) {
            let asked = self.ask(NEXT, Some(NAME), true);
            self.up(NEXT, pane);
            self.answer(NEXT, &asked, pane);
            self.role(NEXT, Level::DomainLead, "agent:h/s/boss");
            assert_eq!(
                self.s.name_due(NAME).map(|d| d.successor).as_deref(),
                Some(NEXT)
            );
        }

        pub(crate) fn take(&mut self, pane: &str) -> Event {
            self.take_from(NEXT, pane)
        }

        fn take_from(&mut self, next: &str, pane: &str) -> Event {
            let prev = self.s.prev_id(NAME).unwrap();
            self.event(HOST, succeed(NAME, next, &prev, pane), None)
        }
    }

    pub(crate) fn succeed(name: &str, from: &str, prev: &str, pane: &str) -> Known {
        Known::AgentRenamed(AgentRenamed {
            agent: name.into(),
            pane: pane.into(),
            from: Some(from.into()),
            rule: SUCCEED.into(),
            prev: Some(prev.into()),
        })
    }

    /// #3075: the successor of a lead taken in has its name, role, tasks and reports, and a
    /// spawn's own record: nothing of "started by hand" goes over to it.
    #[test]
    fn the_successor_of_a_taken_in_lead_is_not_taken_in() {
        let mut f = Fleet::new();
        let boss = "agent:h/s/boss";
        f.up(boss, "wb");
        let top = Known::AgentRole(AgentRole {
            agent: boss.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        f.fold(HOST, top, None);
        f.up(NAME, "w0");
        f.role(NAME, Level::DomainLead, boss);
        f.up("agent:h/s/worker", "ww");
        f.role("agent:h/s/worker", Level::Implementer, NAME);
        let adopted = Known::AgentAdopted(crate::event::AgentAdopted {
            agent: NAME.into(),
            repo: "o/r".into(),
            profile: "p".into(),
            worktree: None,
            branch: None,
            lead: Some(boss.into()),
        });
        f.fold(HOST, adopted, None);
        let assigned = Known::TaskAssigned(crate::event::TaskAssigned {
            expect: None,
            agent: NAME.into(),
            lead: None,
        });
        let mut e = f.event(boss, assigned, None);
        e.task = Some("task:r/7".into());
        f.s.apply(&e);
        assert!(f.s.adopted(NAME));
        f.due("w1");
        let prev = f.s.prev_id(NAME).unwrap();
        let e = f.take("w1");
        f.s.apply(&e);

        assert!(!f.s.adopted(NAME) && f.s.adopted(&prev));
        assert_eq!(f.s.agents.get(NAME).unwrap().pane.as_deref(), Some("w1"));
        assert_eq!(f.s.roles[NAME].level, Level::DomainLead);
        assert_eq!(f.s.roles[NAME].lead.as_deref(), Some(boss));
        assert_eq!(f.s.tasks["task:r/7"].owner(), Some(NAME));
        assert_eq!(f.s.roles["agent:h/s/worker"].lead.as_deref(), Some(NAME));
    }

    /// What `agent`'s host says it was started with, for the session that is up (#3377).
    fn says_tools(f: &mut Fleet, agent: &str, server: &str) {
        let session = f.s.agents[agent].session.clone();
        let body = serde_json::json!({ "type": "agent.tools", "data": { "agent": agent,
            "host": "h", "session": session, "servers": [server] } });
        f.fold(HOST, serde_json::from_value(body).unwrap(), None);
        assert_eq!(servers(f, agent), Some(vec![server.to_string()]));
    }

    fn servers(f: &Fleet, agent: &str) -> Option<Vec<String>> {
        f.s.tools.get(agent)?.servers.clone()
    }

    #[test]
    fn each_keeps_the_tools_it_was_started_with_when_the_successor_takes_the_name() {
        let (mut f, _) = Fleet::lead();
        says_tools(&mut f, NAME, "old");
        f.due("w1");
        says_tools(&mut f, NEXT, "new");
        let e = f.take("w1");
        f.s.apply(&e);
        assert_eq!(f.s.agents[NAME].pane.as_deref(), Some("w1"));
        assert_eq!(servers(&f, NAME), Some(vec!["new".to_string()]));
        assert_eq!(servers(&f, PREV), Some(vec!["old".to_string()]));
        assert!(!f.s.tools.contains_key(NEXT));
    }

    /// The name never shows what its earlier holder was started with.
    #[test]
    fn a_successor_whose_tools_are_not_said_yet_has_none_under_the_name() {
        let (mut f, _) = Fleet::lead();
        says_tools(&mut f, NAME, "old");
        f.due("w1");
        let e = f.take("w1");
        f.s.apply(&e);
        assert_eq!(f.s.agents[NAME].pane.as_deref(), Some("w1"));
        assert_eq!(servers(&f, NAME), None);
        assert_eq!(servers(&f, PREV), Some(vec!["old".to_string()]));
    }

    /// #2923: an agent past a prompt held every rename of the fleet back, and after a restart
    /// the done one ran again. Folded anew from the log, it happens once and nothing is due.
    #[test]
    fn a_succession_folds_once_while_another_agent_works_past_a_prompt() {
        let worker = "agent:h/s/worker";
        let (mut f, _) = Fleet::lead();
        f.due("w1");
        f.tell(worker);
        for state in [AgentState::Blocked, AgentState::Working] {
            let body = Known::AgentState(AgentStateChanged {
                agent: worker.into(),
                state,
                session: None,
                bg_job: None,
            });
            f.fold(HOST, body, None);
        }
        let phase = f.s.prompts[worker].phase;
        assert!(
            matches!(phase, crate::state::PromptPhase::Working { .. }),
            "{phase:?}"
        );
        let e = f.take("w1");
        assert_eq!(f.s.refuses_succession(&e), None);
        f.s.apply(&e);
        f.log.push(e);
        assert_eq!(f.s.agents[NAME].pane.as_deref(), Some("w1"));

        // The restart: the same log, folded anew.
        let mut anew = Fleet::new();
        for e in &f.log {
            anew.s.apply(e);
        }
        assert_eq!(anew.s.agents[NAME].pane.as_deref(), Some("w1"));
        assert!(!anew.s.agents.contains_key(NEXT));
        assert_eq!(anew.s.name_due(NAME), None);
    }

    /// #2923: the name is up in the pane the event names, so that session has it already,
    /// though the handoff still says `due`.
    #[test]
    fn a_name_up_in_the_successors_pane_is_not_taken_again() {
        let (mut f, _) = Fleet::lead();
        f.due("w1");
        f.up(NAME, "w1");
        assert!(f.s.name_due(NAME).is_some() && f.s.agents.contains_key(NEXT));
        let e = f.take("w1");
        let why = f.s.refuses_succession(&e).unwrap_or_default();
        assert_eq!(why, "ui-lead is up in pane w1 already");
        f.s.apply(&e);
        assert_eq!(f.s.agents[NAME].pane.as_deref(), Some("w1"));
        assert!(f.s.agents.contains_key(NEXT) && !f.s.agents.contains_key(PREV));
    }

    /// #2923: never taken and without effect.
    #[test]
    fn a_succession_on_a_state_that_does_not_read_back_is_refused_with_the_reason() {
        let (mut f, _) = Fleet::lead();
        f.due("w1");
        f.s.make_unreadable();
        let e = f.take("w1");
        let why = f.s.refuses_succession(&e).unwrap();
        assert!(why.contains("does not read back"), "{why}");
        let pane = f.s.agents[NAME].pane.clone();
        f.s.apply(&e);
        assert_eq!(f.s.agents[NAME].pane, pane);
        assert!(f.s.agents.contains_key(NEXT) && !f.s.agents.contains_key(PREV));
        let why = f.s.rename(NEXT, "agent:h/s/other").unwrap_err();
        assert!(why.contains("does not read back"), "{why}");
        assert!(f.s.agents.contains_key(NEXT));
    }

    /// The fold learns from the rename itself whether the state reads back (#3019), and takes
    /// what the hub takes: else nothing moves, though a succession has begun by then.
    #[test]
    fn a_state_that_does_not_read_back_is_left_whole_by_every_rename() {
        let (mut f, _) = Fleet::lead();
        f.due("w1");
        f.s.follows_successions("h", true);
        let mut by_hand = succeed("agent:h/s/other", NEXT, "", "w1");
        if let Known::AgentRenamed(r) = &mut by_hand {
            (r.rule, r.prev) = (crate::state::RENAME.into(), None);
        }
        for e in [f.take("w1"), f.event(NEXT, by_hand, None)] {
            let refuses = |s: &State| s.refuses_succession(&e).or_else(|| s.refuses_rename(&e));
            assert_eq!(refuses(&f.s), None);
            let mut s = f.s.clone();
            s.apply(&e);
            assert!(!s.agents.contains_key(NEXT), "it is taken");

            let mut s = f.s.clone();
            s.make_unreadable();
            assert!(refuses(&s).unwrap().contains("does not read back"));
            let mut before = s.clone();
            before.last = Some(e.id.clone());
            s.apply(&e);
            // Compared as text: a number that is none equals nothing.
            assert_eq!(format!("{s:?}"), format!("{before:?}"));
        }
    }

    /// "Done when" of #1356: five handoffs, and a tell sent in each phase of each is read once.
    #[test]
    fn a_lead_handed_over_five_times_keeps_its_name_and_reads_each_tell_once() {
        let (mut f, mut session) = Fleet::lead();
        for n in 1..=5 {
            let pane = format!("w{n}");
            let before = f.tell(NAME);
            let asked = f.ask(NEXT, Some(NAME), true);
            // While the successor starts the present session has the name, and reads.
            let starting = f.tell(NAME);
            assert!(!f.s.rings_held(NAME, f.at));
            f.rung(NAME, &starting);
            assert_eq!(f.read(NAME), [before, starting]);
            let next = f.up(NEXT, &pane);
            f.answer(NEXT, &asked, &pane);
            f.role(NEXT, Level::DomainLead, "agent:h/s/boss");
            // The successor runs and has the name to take: nobody is rung meanwhile.
            assert!(f.s.rings_held(NAME, f.at));
            let held = f.tell(NAME);
            let e = f.take(&pane);
            assert_eq!(f.s.refuses_succession(&e), None, "handoff {n}");
            f.s.apply(&e);
            let after = f.tell(NAME);

            assert_eq!(f.s.agents[NAME].session, next, "handoff {n}");
            assert_eq!(f.s.agents[NAME].pane.as_deref(), Some(pane.as_str()));
            assert_eq!(f.s.agents[PREV].session, session, "still open");
            assert!(!f.s.rings_held(NAME, f.at));
            assert_eq!(f.unread(PREV), [""; 0], "nothing is the old session's");
            assert_eq!(f.read(NAME), [held, after], "handoff {n}");
            assert_eq!(f.s.led_by(NAME), ["agent:h/s/worker"]);
            assert_eq!(f.s.roles[NAME].level, Level::DomainLead);
            assert_eq!(f.s.spawn_of(NAME).unwrap().request.name, "ui-lead");
            assert_eq!(f.s.superseded(PREV), Some(NAME));
            assert_eq!(f.s.superseded(NAME), None);

            // The old session's host still reports it under the name: it is the old one's.
            f.down(NAME, &session);
            assert!(!f.s.agents.contains_key(PREV) && f.s.agents.contains_key(NAME));
            session = next;
        }
        let leads: Vec<_> =
            f.s.agents
                .keys()
                .filter(|a| a.contains("ui-lead"))
                .collect();
        assert_eq!(leads, [NAME]);
    }

    /// The old session hangs for ever: its name goes all the same, and the next handoff finds
    /// another place for the one after it.
    #[test]
    fn an_old_session_that_never_closes_costs_the_name_no_suffix() {
        let (mut f, _) = Fleet::lead();
        for (pane, prev) in [("w1", "ui-lead-prev"), ("w2", "ui-lead-prev-2")] {
            f.due(pane);
            let e = f.take(pane);
            assert_eq!(f.s.refuses_succession(&e), None);
            f.s.apply(&e);
            assert!(f.s.agents.contains_key(&format!("agent:h/s/{prev}")));
            assert_eq!(f.s.agents[NAME].pane.as_deref(), Some(pane));
        }
    }

    /// A tell the old session was rung for and did not read is rung again, to the new one.
    #[test]
    fn a_tell_rung_and_not_read_is_rung_to_the_successor_and_a_read_one_is_not() {
        let (mut f, _) = Fleet::lead();
        let read = f.tell(NAME);
        f.rung(NAME, &read);
        f.read(NAME);
        let open = f.tell(NAME);
        f.rung(NAME, &open);
        f.due("w1");
        let e = f.take("w1");
        f.s.apply(&e);
        assert!(matches!(
            f.s.mail[&open].state(),
            MailState::Delivered {
                rings: 0,
                to: None,
                ..
            }
        ));
        assert!(matches!(f.s.mail[&read].state(), MailState::Read { .. }));
        assert_eq!(f.read(NAME), [open]);
        assert_eq!(f.read(NAME), [""; 0]);
    }

    /// The working id names the successor in every way in: a full id or a short name, a tell, a
    /// role, a report of its own session and its own `read`; and no record names it any more,
    /// so what `ps` and the board draw from `/state` has the name.
    #[test]
    fn the_working_id_resolves_to_the_name_everywhere() {
        let (mut f, _) = Fleet::lead();
        f.due("w1");
        // Work the successor got under its working id before it took the name.
        f.role("agent:h/s/worker", Level::Implementer, NEXT);
        let early = f.tell(NEXT);
        let e = f.take("w1");
        f.s.apply(&e);

        assert!(!f.s.mentions(NEXT), "a record still names the working id");
        assert_eq!(f.s.led_by(NAME), ["agent:h/s/worker"]);
        assert_eq!(f.s.current(NEXT), NAME);
        assert_eq!(f.s.agents_named("ui-lead-next"), [NAME]);
        assert_eq!(f.s.agents_named("ui-lead"), [NAME]);
        assert_eq!(f.s.running_now(NEXT), NAME);
        assert_eq!(f.s.running_now(PREV), NAME);
        let late = f.tell(NEXT);
        assert_eq!(f.unread(NEXT), [early.clone(), late.clone()]);
        assert_eq!(f.unread(NAME), [early, late]);
        f.role("agent:h/s/worker2", Level::Implementer, NEXT);
        assert_eq!(
            f.s.roles["agent:h/s/worker2"].lead.as_deref(),
            Some(NAME),
            "written by an agent that knew the working id"
        );
        let session = f.s.agents[NAME].session.clone();
        f.down(NEXT, &session);
        assert!(!f.s.agents.contains_key(NAME), "its host's late report");
    }

    /// A host that has not folded the succession reports the old session under the name.
    #[test]
    fn a_late_report_of_the_old_session_is_about_it_and_not_the_successor() {
        let (mut f, old) = Fleet::lead();
        f.due("w1");
        let e = f.take("w1");
        f.s.apply(&e);
        let new = f.s.agents[NAME].clone();
        let of = |f: &Fleet, id: &str| f.s.agents[id].state;

        let state = Known::AgentState(AgentStateChanged {
            agent: NAME.into(),
            state: AgentState::Working,
            session: Some(old.clone()),
            bg_job: None,
        });
        f.fold(HOST, state, None);
        assert_eq!(of(&f, PREV), AgentState::Working);
        let seen = Known::AgentSeen(AgentSeen {
            agent: NAME.into(),
            session: old.clone(),
            state: AgentState::Blocked,
        });
        f.fold(HOST, seen, None);
        assert_eq!(of(&f, PREV), AgentState::Blocked);
        let usage = serde_json::json!({ "agent": NAME, "procs": 7, "session": old });
        let usage = Known::AgentUsage(serde_json::from_value(usage).unwrap());
        f.fold(HOST, usage, None);
        assert_eq!(f.s.agents[PREV].usage.as_ref().unwrap().procs, Some(7));
        f.up(NAME, "w0");
        assert_eq!(f.s.agents[PREV].pane.as_deref(), Some("w0"));

        let now = &f.s.agents[NAME];
        assert_eq!(
            (&now.session, now.state, &now.pane),
            (&new.session, new.state, &new.pane)
        );
        assert!(now.usage.is_none());
    }

    #[test]
    fn a_host_that_has_not_reported_succeeds_is_named_and_nothing_moves() {
        let (mut f, _) = Fleet::lead();
        f.due("w1");
        f.s.follows_successions("h2", false);
        let e = f.take("w1");
        let why = f.s.refuses_succession(&e).unwrap();
        assert!(
            why.contains("host h2 has not reported succeeds; update it"),
            "{why}"
        );
        let before = f.s.clone();
        f.s.apply(&e);
        f.s.last = before.last.clone();
        assert!(f.s == before, "a refused succession changes nothing");
        // Silent for more than a week, it holds nobody back.
        f.s.hosts.get_mut("h2").unwrap().ts -= Duration::days(8);
        assert_eq!(f.s.refuses_succession(&e), None);
    }

    #[test]
    fn a_name_goes_only_to_the_successor_it_is_due_to() {
        let (mut f, _) = Fleet::lead();
        f.up("agent:h/s/other", "w9");
        let why = |f: &mut Fleet, name: &str, from: &str, prev: &str, pane: &str| {
            let e = f.event(HOST, succeed(name, from, prev, pane), None);
            f.s.refuses_succession(&e).unwrap_or_default()
        };
        // An up agent that handed its name to nobody, or to another.
        let got = why(&mut f, NAME, "agent:h/s/other", PREV, "w9");
        assert!(got.contains("handed its name to nobody"), "{got}");
        f.due("w1");
        let got = why(&mut f, NAME, "agent:h/s/other", PREV, "w9");
        assert!(got.contains("handed its name to nobody"), "{got}");
        // Another pane: a late event of an earlier successor that used the same working name.
        let got = why(&mut f, NAME, NEXT, PREV, "w0");
        assert!(got.contains("is not in pane w0"), "{got}");
        let got = why(&mut f, NAME, NEXT, "agent:h/s/other", "w1");
        assert!(got.contains("no name of an earlier session"), "{got}");
        // A handoff that did not ask for the name leaves it where it is.
        let (mut f, _) = Fleet::lead();
        let asked = f.ask(NEXT, Some(NAME), false);
        f.up(NEXT, "w1");
        f.answer(NEXT, &asked, "w1");
        assert_eq!(f.s.name_due(NAME), None);
        let got = why(&mut f, NAME, NEXT, PREV, "w1");
        assert!(got.contains("handed its name to nobody"), "{got}");
    }

    /// Point 2 of #1356: the leads that already carry a suffix get their name back.
    #[test]
    fn a_name_only_earlier_incarnations_of_the_job_left_is_taken_over() {
        let (mut f, mut session) = Fleet::lead();
        let (mut now, mut pane) = (NAME.to_string(), String::new());
        // Three handoffs as they were before: each successor keeps its own suffixed name.
        for n in 1..=3 {
            let new = format!("{now}-2");
            pane = format!("w{n}");
            let asked = f.ask(&new, Some(&now), false);
            let up = f.up(&new, &pane);
            f.answer(&new, &asked, &pane);
            f.role(&new, Level::DomainLead, "agent:h/s/boss");
            f.down(&now, &session);
            (now, session) = (new, up);
        }
        f.role("agent:h/s/worker", Level::Implementer, &now);
        let e = f.event(&now.clone(), succeed(NAME, &now, PREV, &pane), None);
        assert_eq!(f.s.refuses_succession(&e), None);
        // Not by someone with no say over it.
        let stranger = f.event("agent:h/s/worker", succeed(NAME, &now, PREV, &pane), None);
        assert!(
            f.s.refuses_succession(&stranger)
                .unwrap()
                .contains("may not rename")
        );
        f.s.apply(&e);
        assert_eq!(f.s.agents[NAME].session, session);
        assert_eq!(f.s.led_by(NAME), ["agent:h/s/worker"]);
        assert_eq!(f.s.current(&now), NAME);

        // The same name with nothing that proves the job stays refused.
        let (mut f, session) = Fleet::lead();
        f.down(NAME, &session);
        f.up("agent:h/s/other", "w9");
        let e = f.event(
            "agent:h/s/other",
            succeed(NAME, "agent:h/s/other", PREV, "w9"),
            None,
        );
        let why = f.s.refuses_succession(&e).unwrap();
        assert!(why.contains("earlier agent's records"), "{why}");
    }

    /// The wire rule: what an older binary wrote reads, and what this one writes while no
    /// writer uses the new fields is the old shape.
    #[test]
    fn the_new_fields_are_absent_until_a_writer_sets_them() {
        let r = serde_json::json!({ "agent": NAME, "pane": "w1", "rule": "adopt" });
        let read: AgentRenamed = serde_json::from_value(r.clone()).unwrap();
        assert_eq!(read.prev, None);
        assert_eq!(serde_json::to_value(&read).unwrap(), r);
        let r = serde_json::json!({
            "name": "a", "agent": NAME, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        });
        let read: SpawnRequested = serde_json::from_value(r).unwrap();
        assert_eq!(read.takes_name, None);
        let out = serde_json::to_value(&read).unwrap();
        assert!(out.get("takes_name").is_none(), "{out}");
        let r = serde_json::json!({
            "host": "h", "disk_free": 1, "disk_total": 1, "agents": 1, "renames": true });
        let read: HostHealth = serde_json::from_value(r.clone()).unwrap();
        assert_eq!(read.succeeds, None);
        assert_eq!(serde_json::to_value(&read).unwrap(), r);
    }

    #[test]
    fn a_long_name_leaves_room_for_the_suffix() {
        let id = "agent:h/s/abcdefghijklmnopqrstuvwxyz-abcde";
        let prev = State::default().prev_id(id).unwrap();
        let short = crate::agent_id::short(&prev);
        assert!(short.len() <= 32 && short.ends_with("-prev"), "{short}");
        assert!(is_prev_of(&prev, id));
        assert!(!is_prev_of("agent:h2/s/ui-lead-prev", NAME));
        assert!(!is_prev_of("agent:h/s/ui-lead-2", NAME));
    }

    const FLEET: &str = r#"
session = "s"
brief = "b.md"
[profiles.one]
kind = "claude"
prefix = "c-"
[profiles.two]
kind = "claude"
prefix = "o-"
[[rules]]
profile = "one"
"#;

    /// "Done when" of #1356 from the writer's side: each request is what `handoff` writes, to
    /// another profile and to its own, and the name is the same after each.
    #[test]
    fn a_handoff_of_a_lead_asks_for_its_name_each_time() {
        let cfg = crate::spawn::tests::cfg(FLEET).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.md"), "You are @@NAME@@.").unwrap();
        let ask = |s: &State, agent: &str, to: &str| {
            let mut sp = s.spawn_of(agent).unwrap().clone();
            sp.request.worktree = Some("/w".into());
            sp.request.profile = "one".into();
            crate::handoff::handoff_request(s, &cfg, dir.path(), &sp, to, "", "", None).unwrap()
        };
        let (mut f, _) = Fleet::lead();
        // Renamed by hand before (#711): an address agents and people go on writing to.
        const OLD: &str = "agent:h/s/old-lead";
        f.s.renamed.insert(OLD.into(), NAME.into());
        let still_reaches = |s: &State| {
            let written = |v: serde_json::Value| {
                let mut e = from("agent:h/s/boss", serde_json::from_value(v).unwrap());
                s.canonical(&mut e);
                serde_json::to_value(&e).unwrap()["data"].clone()
            };
            let tell = written(serde_json::json!({ "type": "msg.sent", "data": {
                "to": OLD, "kind": "GO", "ref": "x", "text": "hi" } }));
            assert_eq!(tell["to"], NAME);
            let role = written(serde_json::json!({ "type": "agent.role", "data": {
                "agent": "agent:h/s/w", "level": "implementer", "lead": OLD } }));
            assert_eq!(role["lead"], NAME);
        };
        for (n, to) in ["two", "one", "one", "two", "one"].into_iter().enumerate() {
            let pane = format!("w{}", n + 1);
            let r = ask(&f.s, NAME, to);
            // The running lead's scratch dir is the working id it was spawned under, so the
            // two ids take turns. That alias leaves with it to `-prev` (#1634): left on the
            // name, the ids would count up and every dir would stay.
            let next = r.agent.clone();
            assert_eq!(next, [NEXT, NEXT_2][n % 2], "handoff {n}");
            assert_eq!(r.takes_name, Some(true));
            assert!(r.brief.contains("You are ui-lead."), "{}", r.brief);
            let level = r.level.unwrap();
            let asked = f.fold(HOST, Known::SpawnRequested(Box::new(r)), None).id;
            let old = f.s.agents[NAME].session.clone();
            let prev = f.s.prev_id(NAME).unwrap();
            f.up(&next, &pane);
            f.answer(&next, &asked, &pane);
            f.role(&next, level, "agent:h/s/boss");
            let e = f.take_from(&next, &pane);
            assert_eq!(f.s.refuses_succession(&e), None, "handoff {n}");
            f.s.apply(&e);
            f.close(&prev, &old);
            assert_eq!(f.s.agents[NAME].pane.as_deref(), Some(pane.as_str()));
            // Its own dir, the working id it was spawned under.
            // A name given by hand stays with it.
            still_reaches(&f.s);
            assert_eq!(
                f.s.scratch_names(NAME).collect::<Vec<_>>(),
                [NAME, OLD, &next]
            );
        }
        // Spawned an implementer and made a lead later (`agent-fleet role`): the same, twice.
        for sp in f.s.spawns.values_mut() {
            sp.request.level = Some(Level::Implementer);
        }
        for pane in ["w6", "w7"] {
            let r = ask(&f.s, NAME, "two");
            let next = r.agent.clone();
            assert_eq!(next, if pane == "w6" { NEXT_2 } else { NEXT }, "{pane}");
            assert_eq!(r.takes_name, Some(true), "{pane}");
            let level = r.level.unwrap();
            let asked = f.fold(HOST, Known::SpawnRequested(Box::new(r)), None).id;
            let old = f.s.agents[NAME].session.clone();
            let prev = f.s.prev_id(NAME).unwrap();
            f.up(&next, pane);
            f.answer(&next, &asked, pane);
            f.role(&next, level, "agent:h/s/boss");
            let e = f.take_from(&next, pane);
            assert_eq!(f.s.refuses_succession(&e), None, "{pane}");
            f.s.apply(&e);
            f.close(&prev, &old);
            assert_eq!(f.s.agents[NAME].pane.as_deref(), Some(pane));
            assert_eq!(f.s.roles[NAME].level, Level::DomainLead, "{pane}");
        }
        // An implementer's successor keeps a name of its own.
        let mut other = f.s.clone();
        other.roles.remove(NAME);
        for sp in other.spawns.values_mut() {
            sp.request.level = Some(Level::Implementer);
        }
        assert_eq!(ask(&other, NAME, "one").takes_name, None);
        // While one host does not follow, the handoff names its successor as before.
        f.s.follows_successions("h2", false);
        let r = ask(&f.s, NAME, "one");
        assert_eq!(r.takes_name, None);
        assert!(!r.agent.contains("-next"), "{}", r.agent);
    }

    #[test]
    fn a_working_id_in_use_is_skipped_and_an_unknown_host_gives_none() {
        let (f, _) = Fleet::lead();
        let taken = |id: &str| id == NEXT;
        assert_eq!(
            f.s.next_id(NAME, "h", f.at, taken).as_deref(),
            Some("agent:h/s/ui-lead-next-2")
        );
        assert_eq!(f.s.next_id(NAME, "unknown", f.at, taken), None);
    }

    /// `rename` onto a name: a succession only when the records on it are the same job's.
    #[test]
    fn a_rename_takes_over_only_a_name_of_its_own_job() {
        let (mut f, session) = Fleet::lead();
        let new = "agent:h/s/ui-lead-2";
        let asked = f.ask(new, Some(NAME), false);
        f.up(new, "w1");
        f.answer(new, &asked, "w1");
        assert_eq!(
            f.s.takes_name_over(new, NAME),
            None,
            "its holder is still up"
        );
        f.down(NAME, &session);
        assert_eq!(f.s.takes_name_over(new, NAME).as_deref(), Some(PREV));
        assert_eq!(f.s.takes_name_over("agent:h/s/worker", NAME), None);
        assert_eq!(f.s.takes_name_over(new, "agent:h/s/fresh"), None);
    }

    /// #2215: a handoff that replaced a lost agent ends the wait for it.
    #[test]
    fn a_handoff_that_replaced_a_lost_agent_ends_its_wait() {
        let (name, prev) = ("agent:h/s/a", "agent:h/s/a-was");
        let mut s = crate::state::State::default();
        let now = chrono::Utc::now();
        s.agents.insert_lost(name.into(), now);
        s.retire_name(name, prev, "agent:h/s/a-2");
        assert!(s.agents.away_since(prev).is_some(), "still remembered");
        assert_eq!(s.agents.lost_until(prev, now), None);
    }
}
