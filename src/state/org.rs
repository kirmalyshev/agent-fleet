//! The org chart and renames: lead chains, the root and coordinator, where a report or an
//! outcome goes, the fleet tree, and `agent.renamed` with the aliases it leaves.

use super::*;

/// How long a spawn that answered may take to have its agent up, for its lead to count it.
const STARTING: chrono::Duration = chrono::Duration::minutes(30);

/// `agent.renamed`'s rule for `agent-fleet rename` (#711).
pub const RENAME: &str = "rename";

/// The state fields that hold what a session said, was told and left of its presence: all that a
/// herdr pane renamed for a while leaves under the other name (#1533).
const SESSION_RECORDS: [&str; 16] = [
    "mail",
    "owed",
    "recent_tells",
    "escalated",
    "reports",
    "told",
    "gone",
    "left_pane",
    "rotations",
    "never_started",
    "first_cwd",
    "context",
    "context_dropped",
    "resets",
    "tokens",
    "tools",
];

fn cannot_rename(e: serde_json::Error) -> String {
    format!("nothing can be renamed: the fleet's state does not read back ({e})")
}

impl State {
    /// Why the hub refuses an `agent.renamed` of rule `rename` (#711): only a live agent, to a
    /// name herdr takes that nothing names, on its own host and session, in its own pane, on a
    /// host that follows renames; written by the agent itself, its lead chain, its own domain's
    /// lead or the root coordinator.
    pub fn refuses_rename(&self, e: &Event) -> Option<String> {
        let is_one = matches!(&e.body, Body::Known(Known::AgentRenamed(r)) if r.rule == RENAME);
        self.against_rename(e)
            .or_else(|| is_one.then(|| self.unreadable()).flatten())
    }

    /// `refuses_rename` but for a state that does not read back: the fold learns that from
    /// `rename`, and does not write and read the whole state twice.
    fn against_rename(&self, e: &Event) -> Option<String> {
        let Body::Known(Known::AgentRenamed(r)) = &e.body else {
            return None;
        };
        if r.rule != RENAME {
            return None;
        }
        let Some(from) = r.from.as_deref() else {
            return Some("a rename names the agent it renames (`from`)".into());
        };
        if let Some(why) = self.rename_problem(from, &r.agent, &r.pane, e.ts) {
            return Some(why);
        }
        self.refuses_renamer(&e.actor.id, from)
    }

    /// Why no rename can be folded now: `rename` rewrites the state through its wire shape, and
    /// this one does not read back (#2923). Every refusal of a rename asks it, last: a whole
    /// state round trip.
    pub(super) fn unreadable(&self) -> Option<String> {
        let back = serde_json::to_value(self).and_then(serde_json::from_value::<State>);
        back.err().map(cannot_rename)
    }

    /// Why `by` may not rename `from`.
    pub(super) fn refuses_renamer(&self, by: &str, from: &str) -> Option<String> {
        let domain = |id: &str| self.roles.get(id).and_then(|r| r.domain.as_deref());
        let may = by == from
            || self.chain(from).contains(&by)
            || self
                .roles
                .get(by)
                .is_some_and(|r| r.level == Level::RootCoordinator)
            || self.roles.get(by).is_some_and(|r| {
                r.level == Level::DomainLead && domain(by).is_some() && domain(by) == domain(from)
            });
        (!may).then(|| {
            format!(
                "{by} may not rename {from}: the agent, its lead chain, its domain's lead or the root coordinator may"
            )
        })
    }

    /// Why `from` cannot be renamed to `to` in `pane`, whoever asks: the part of the hub's check
    /// that does not depend on the writer. `doctor` runs it before suggesting a rename (#759).
    pub fn rename_problem(
        &self,
        from: &str,
        to: &str,
        pane: &str,
        ts: DateTime<Utc>,
    ) -> Option<String> {
        let Some(a) = self.agents.get(from) else {
            return Some(format!("{from} is not up"));
        };
        let base = |id: &str| id.rsplit_once('/').map(|(b, _)| b.to_string());
        let (old_base, name) = (base(from), crate::agent_id::short(to));
        if base(to) != old_base {
            return Some(format!("{} is not on {from}'s host and session", to));
        }
        if let Some(why) = crate::state::name_problem(name) {
            return Some(why);
        }
        if self.agents.contains_key(to) {
            return Some(format!("{name} is already up"));
        }
        // Its pane close would delete the dir too.
        if let Some(why) = self.scratch_in_use(to, Some(from)) {
            return Some(why);
        }
        if self.mentions(to) && !self.own_records(to, pane) {
            return Some(format!(
                "{name} still names an earlier agent's records (a role, tells, keeps): pick another name"
            ));
        }
        if a.pane.as_deref() != Some(pane) {
            return Some(format!("{from} is not in pane {}", pane));
        }
        if let Some(why) = self.renames_unfollowed(ts, Some(&a.host)) {
            return Some(why);
        }
        None
    }

    /// Whether the records that name `id` are those of the agent now in `pane` (#1533): its herdr
    /// pane alone was called so for a while. No agent was ever up as `id` in another pane or
    /// spawned as `id`, and only what a session says and the traces of its presence name it. A
    /// role, a task, a keep or any other record is somebody's decision about that name.
    fn own_records(&self, id: &str, pane: &str) -> bool {
        let here = self
            .up_in
            .get(id)
            .is_none_or(|p| p.as_deref() == Some(pane));
        here && !self.spawned.contains(id) && !self.named_outside(id, &SESSION_RECORDS)
    }

    /// Why the hub does not yet take a rename onto a name with records (#1533): a host on
    /// another build than the hub's (`build`) may still fold it as refused, and keep two ids
    /// until its next start. The hub's check only: the fold cannot know which build runs it.
    pub fn takeover_unfollowed(&self, e: &Event, build: Option<&str>) -> Option<String> {
        let Body::Known(Known::AgentRenamed(r)) = &e.body else {
            return None;
        };
        if r.rule != RENAME || !self.mentions(&r.agent) {
            return None;
        }
        let newest = self.hosts.values().map(|h| h.ts).max()?;
        let recent = newest - chrono::Duration::days(7);
        let old: Vec<&str> = self
            .hosts
            .iter()
            .filter(|(_, h)| h.ts >= recent && (build.is_none() || h.commit.as_deref() != build))
            .map(|(name, _)| name.as_str())
            .collect();
        (!old.is_empty()).then(|| {
            format!(
                "{} has records of this session, and host {} does not run the hub's build: update both (`agent-fleet self-update`), then rename",
                crate::agent_id::short(&r.agent),
                old.join(", ")
            )
        })
    }

    /// Why the hub refuses a `task.renamed` (#711): the task must exist, the new id be free and
    /// in the same project, and an owned task is its owner's, its lead chain's or the root
    /// coordinator's to rename.
    pub fn refuses_task_rename(&self, e: &Event) -> Option<String> {
        let Body::Known(Known::TaskRenamed(r)) = &e.body else {
            return None;
        };
        let Some(id) = e.task.as_deref() else {
            return Some("a task rename names its task".into());
        };
        if let Some(why) = self.renames_unfollowed(e.ts, None) {
            return Some(why);
        }
        let Some(t) = self.tasks.get(id) else {
            return Some(format!("no task {id}"));
        };
        if r.to.is_none() && r.title.is_none() {
            return Some("nothing to rename: give a new slug, a title or both".into());
        }
        if r.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
            return Some("the title is empty".into());
        }
        if r.to.as_deref() == Some(id) && r.title.is_none() {
            return Some(format!("{id} already has that slug: nothing changed"));
        }
        if let Some(to) = r.to.as_deref().filter(|to| *to != id) {
            let project = |t: &str| t.rsplit_once('/').map(|(p, _)| p.to_string());
            let slug = to.rsplit_once('/').map_or("", |(_, s)| s);
            if !to.starts_with("task:") || project(to) != project(id) {
                return Some(format!("{to} is not in {id}'s project"));
            }
            if slug.is_empty() || slug.contains(|c: char| c.is_whitespace() || c == ':') {
                return Some(format!("{slug:?} is not a task slug"));
            }
            if self.tasks.contains_key(to) {
                return Some(format!("{to} already exists"));
            }
            if self.mentions(to) {
                return Some(format!(
                    "{to} is still named by other records (a dep, an ask): pick another slug"
                ));
            }
        }
        let by = e.actor.id.as_str();
        match t.owner() {
            Some(owner) if !self.may_write_task(by, owner) => Some(format!(
                "{by} may not rename {id}: its owner {owner}, the owner's lead chain or the root coordinator may"
            )),
            _ => self.unreadable(),
        }
    }

    /// Whether any record but the rename aliases names `id`: a rename onto it would merge the
    /// earlier holder's records into the renamed one (#711).
    pub(super) fn mentions(&self, id: &str) -> bool {
        self.named_outside(id, &[])
    }

    /// `mentions`, but for the state fields `except`.
    fn named_outside(&self, id: &str, except: &[&str]) -> bool {
        fn names(v: &serde_json::Value, id: &str) -> bool {
            use serde_json::Value;
            match v {
                Value::String(s) => s == id,
                Value::Array(a) => a.iter().any(|v| names(v, id)),
                Value::Object(m) => m.contains_key(id) || m.values().any(|v| names(v, id)),
                _ => false,
            }
        }
        let Ok(mut v) = serde_json::to_value(self) else {
            return true;
        };
        if let Some(m) = v.as_object_mut() {
            // Where an id was up is history, not a record that still addresses it (#1533); so
            // is what the lead load keeps, which decides nothing about a name (#2055).
            for field in ["renamed", "up_in", "lead_load"].iter().chain(except) {
                m.remove(*field);
            }
        }
        // The name a lead is declared under is fleet.toml's, not a record of an agent (#1265).
        if let Some(leads) = v["standing_leads"].as_object_mut() {
            for l in leads.values_mut().filter_map(|l| l.as_object_mut()) {
                l.remove("agent");
            }
        }
        names(&v, id)
    }

    /// The hub's rewrite of an event that names an id a rename replaced (#711), before it
    /// checks and appends it. The writer and every recipient field go to the current id. The
    /// renamed agent's own host may still report it under the old id (it has not folded the
    /// rename yet): an `agent.up` in the renamed agent's host and pane, and an `agent.seen`,
    /// `agent.state` or `agent.down` of its session, are its. A `task.created`, a
    /// `spawn.requested`, or any other agent coming up under the old id is a new holder of
    /// the name and is left alone; its fold ends the alias.
    pub fn canonical(&self, e: &mut crate::event::Envelope<Known>) {
        let now = |id: &str| self.renamed_to(id).cloned();
        let swap = |id: &mut String| {
            if let Some(n) = now(id) {
                *id = n;
            }
        };
        // PR evidence is pinned to the writing pane's own herdr name: a pane that took a freed
        // old name must not write it as the renamed agent.
        if !matches!(e.body, Known::ReviewVerdict(_) | Known::ReviewPosted(_)) {
            swap(&mut e.actor.id);
        }
        if !matches!(e.body, Known::TaskCreated(_))
            && let Some(t) = e.task.as_mut()
        {
            swap(t);
        }
        let session_of = |id: &str| self.renamed_to(id).and_then(|n| self.agents.get(n));
        // An earlier session, reported under the name its successor took (#1356).
        let earlier = |agent: &mut String, session: Option<&str>| {
            if let Some(prev) = session.and_then(|s| self.session_owner(agent, s)) {
                *agent = prev.clone();
            }
        };
        match &mut e.body {
            Known::AgentUp(u) => {
                if let Some(prev) = u
                    .pane
                    .as_deref()
                    .and_then(|p| self.pane_owner(&u.agent, &u.host, p))
                {
                    u.agent = prev.clone();
                }
            }
            Known::AgentSeen(d) => earlier(&mut d.agent, Some(&d.session)),
            Known::AgentState(d) => earlier(&mut d.agent, d.session.as_deref()),
            Known::AgentDown(d) => earlier(&mut d.agent, d.session.as_deref()),
            Known::AgentUsage(d) => earlier(&mut d.agent, d.session.as_deref()),
            Known::AgentTools(d) => earlier(&mut d.agent, Some(&d.session)),
            _ => {}
        }
        match &mut e.body {
            Known::MsgSent(m) => swap(&mut m.to),
            Known::MsgDelivered(m) => swap(&mut m.to),
            Known::DepAdded(d) | Known::DepRemoved(d) => swap(&mut d.on),
            Known::AgentCleared(d) => swap(&mut d.agent),
            Known::AgentTools(d) => swap(&mut d.agent),
            Known::GoalGiven(d) => swap(&mut d.lead),
            Known::BlockerRaised(d) => {
                if let Some(agent) = d.agent.as_mut() {
                    swap(agent);
                }
            }
            Known::Handoff(h) => swap(&mut h.to),
            Known::ReviewerNamed(d) => swap(&mut d.reviewer),
            Known::TaskAssigned(a) => swap(&mut a.agent),
            Known::AgentRole(r) => {
                swap(&mut r.agent);
                if let Some(l) = r.lead.as_mut() {
                    swap(l);
                }
            }
            Known::AgentUsage(d) => swap(&mut d.agent),
            Known::TokensUsed(d) => swap(&mut d.agent),
            Known::AgentAdopted(d) => {
                swap(&mut d.agent);
                if let Some(l) = d.lead.as_mut() {
                    swap(l);
                }
            }
            Known::AgentUp(u)
                if session_of(&u.agent)
                    .is_some_and(|a| a.host == u.host && a.pane.is_some() && a.pane == u.pane) =>
            {
                swap(&mut u.agent)
            }
            Known::AgentSeen(d) if session_of(&d.agent).is_some_and(|a| a.session == d.session) => {
                swap(&mut d.agent)
            }
            Known::AgentState(d)
                if session_of(&d.agent).is_some_and(|a| Some(&a.session) == d.session.as_ref()) =>
            {
                swap(&mut d.agent)
            }
            Known::AgentDown(d)
                if session_of(&d.agent).is_some_and(|a| Some(&a.session) == d.session.as_ref()) =>
            {
                swap(&mut d.agent)
            }
            _ => {}
        }
    }

    /// The id `id` has now, when a rename replaced it and nothing holds it again (#711).
    pub fn renamed_to(&self, id: &str) -> Option<&String> {
        if self.agents.contains_key(id) || self.tasks.contains_key(id) {
            return None;
        }
        self.renamed.get(id)
    }

    /// The names `agent`'s scratch dir can be under: its own, then each one a rename replaced
    /// with it, since the dir keeps the name of the spawn (#711, #1627). A name something holds
    /// again lost its alias: that dir is the new holder's.
    pub fn scratch_names<'a>(&'a self, agent: &'a str) -> impl Iterator<Item = &'a str> {
        let olds = self.renamed.iter().filter(move |(old, now)| {
            now.as_str() == agent && !self.agents.contains_key(old.as_str())
        });
        std::iter::once(agent).chain(olds.map(|(old, _)| old.as_str()))
    }

    /// Why nothing new may take `id`: it is the spawn-time name of a renamed agent that runs or
    /// is due back, so that agent's `TMPDIR` is `id`'s scratch dir (#1634, #711). `but`: the
    /// agent asking for the name, which may take its own back.
    pub fn scratch_in_use(&self, id: &str, but: Option<&str>) -> Option<String> {
        let now = self.renamed.get(id)?;
        let running = self.agents.contains_key(now) || self.agents.returning(now);
        (running && Some(now.as_str()) != but).then(|| {
            format!(
                "{} is still {now}'s scratch dir, from before its rename: pick another name",
                crate::agent_id::short(id)
            )
        })
    }

    /// The hub's refusal of a spawn under such a name: the two would write into one dir, and
    /// the new one's pane close would delete it.
    pub fn refuses_old_name(&self, e: &Event) -> Option<String> {
        let Body::Known(Known::SpawnRequested(r)) = &e.body else {
            return None;
        };
        self.scratch_in_use(&r.agent, None)
    }

    /// Why a rename `e` would split the replicas: a host that reported in the week before it
    /// has not said it follows renames, so it would fold the rename the old way (`must`: a host
    /// that has to have said so, whenever it last reported), or no host has said so at all. The
    /// newest host report keeps the fold pure; a host silent longer does not hold renames back.
    fn renames_unfollowed(&self, ts: DateTime<Utc>, must: Option<&str>) -> Option<String> {
        // The newest host report, not `e.ts`: the writer sets that and the hub does not bound it (#757).
        let newest = self.hosts.values().map(|h| h.ts).max().unwrap_or(ts);
        let recent = newest - chrono::Duration::days(7);
        let old: Vec<&str> = self
            .hosts
            .iter()
            .filter(|(name, h)| !h.renames && (h.ts >= recent || Some(name.as_str()) == must))
            .map(|(name, _)| name.as_str())
            .collect();
        if let Some(host) = must.filter(|m| !self.hosts.contains_key(*m)) {
            return Some(format!(
                "host {host} has not reported: it does not follow renames yet"
            ));
        }
        if old.is_empty() {
            // No host at all has said so: nothing proves a replica would follow.
            return (!self.hosts.values().any(|h| h.renames))
                .then(|| "no host follows renames yet: upgrade the hosts first".into());
        }
        Some(format!(
            "host {} does not follow renames yet: upgrade it first",
            old.join(", ")
        ))
    }

    /// Test fixture: `host` reports that it follows renames, as its `host.health` would.
    #[cfg(test)]
    pub(crate) fn follows_renames(&mut self, host: &str) {
        let h = serde_json::json!({
            "disk_free": 0, "disk_total": 0, "agents": 0, "ts": Utc::now(), "renames": true });
        self.hosts
            .insert(host.into(), serde_json::from_value(h).unwrap());
    }

    /// Every record that names `from` names `to` instead (#711). It goes through the `/state`
    /// wire shape, which every reader already round-trips (`Client::state`), so a record added
    /// later moves too. Ids are matched whole, never inside text. `Err`: the state does not read
    /// back, and is left as it was.
    pub(super) fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        fn swap(v: &mut serde_json::Value, from: &str, to: &str) {
            use serde_json::Value;
            match v {
                Value::String(s) if s == from => *s = to.to_string(),
                Value::Array(a) => a.iter_mut().for_each(|v| swap(v, from, to)),
                Value::Object(m) => {
                    if let Some(x) = m.remove(from) {
                        m.insert(to.to_string(), x);
                    }
                    m.values_mut().for_each(|v| swap(v, from, to));
                }
                _ => {}
            }
        }
        // Moved by hand, not through the wire: its shape drops part of the record (an away
        // agent's last session; an idle episode's `#unmanaged` key; `HostUpdate::Current`).
        let mut agents = std::mem::take(&mut self.agents);
        let mut idle = std::mem::take(&mut self.idle);
        let mut updates = std::mem::take(&mut self.updates);
        let mut tokens = std::mem::take(&mut self.tokens);
        let restore = |s: &mut State, agents, idle, updates, tokens| {
            s.tokens = tokens;
            s.agents = agents;
            s.idle = idle;
            s.updates = updates;
        };
        // They are no part of the trip below, and have to read back too.
        let apart = State {
            agents,
            idle,
            updates,
            tokens,
            ..State::default()
        };
        let unread = apart.unreadable();
        State {
            agents,
            idle,
            updates,
            tokens,
            ..
        } = apart;
        if let Some(why) = unread {
            restore(self, agents, idle, updates, tokens);
            return Err(why);
        }
        // ponytail: a whole-state round trip per rename; renames are rare.
        let back = serde_json::to_value(&*self).and_then(|mut v| {
            swap(&mut v, from, to);
            serde_json::from_value::<State>(v)
        });
        let mut s = match back {
            Ok(s) => s,
            Err(e) => {
                restore(self, agents, idle, updates, tokens);
                return Err(cannot_rename(e));
            }
        };
        s.read_starts();
        // The name a lead is declared under stays: fleet.toml still holds it (#1265). The swap
        // moves no key here (they are repositories), so both maps are in one order.
        for (new, old) in s
            .standing_leads
            .values_mut()
            .zip(self.standing_leads.values())
        {
            new.agent = old.agent.clone();
            new.name_due &= new.holder != new.agent;
        }
        agents.rename(from, to);
        if let Some(e) = idle.remove(from) {
            idle.insert(to.to_string(), e);
        }
        tokens.rename(from, to);
        restore(&mut s, agents, idle, updates, tokens);
        // `to` is in use now: no older alias of it stands (the swap also pointed every alias of
        // `from` at `to`).
        s.renamed.remove(to);
        s.renamed.insert(from.to_string(), to.to_string());
        *self = s;
        Ok(())
    }

    /// The leads above `id`, nearest first, following declared roles; a cycle ends the walk.
    pub fn chain(&self, id: &str) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        let mut at = self.roles.get(id).and_then(|r| r.lead.as_deref());
        while let Some(lead) = at {
            if out.contains(&lead) {
                break;
            }
            out.push(lead);
            at = self.roles.get(lead).and_then(|r| r.lead.as_deref());
        }
        out
    }

    /// The agents up that report to `id`, by declared role; a report that is down is not listed.
    pub fn led_by(&self, id: &str) -> Vec<&String> {
        self.roles
            .iter()
            .filter(|(k, r)| r.lead.as_deref() == Some(id) && self.agents.contains_key(k))
            .map(|(k, _)| k)
            .collect()
    }

    /// Whether no agent that is up, starting or due back has `id` as its lead (#2891).
    pub(crate) fn leads_nobody(&self, id: &str, now: DateTime<Utc>) -> bool {
        use crate::presence::Life;
        let live = |agent: &str| {
            self.agents.returning(agent)
                || matches!(
                    self.life(agent, now),
                    Life::Up | Life::Retiring | Life::Requested { .. } | Life::Down { .. }
                )
        };
        // A spawn that answered and whose agent is not up yet is still starting.
        let starting = |sp: &crate::state::Spawn| {
            sp.result().is_some_and(|r| r.ok)
                && matches!(self.life(&sp.request.agent, now), Life::Unknown)
                && now - sp.since < STARTING
        };
        let mut reports = self
            .roles
            .iter()
            .filter(|(_, r)| r.lead.as_deref() == Some(id));
        let mut spawns = self
            .spawns
            .values()
            .filter(|sp| sp.request.lead.as_deref() == Some(id));
        !reports.any(|(agent, _)| live(agent))
            && !spawns.any(|sp| live(&sp.request.agent) || starting(sp))
    }

    /// The up agent holding the root-coordinator role; of several, the latest declared, so a
    /// handover is followed even before the old holder drops its role.
    pub fn coordinator(&self) -> Option<&str> {
        self.roles
            .iter()
            .filter(|(id, r)| r.level == Level::RootCoordinator && self.agents.contains_key(id))
            .max_by_key(|(_, r)| r.since)
            .map(|(id, _)| id.as_str())
    }

    /// Whether the root coordinator is listed in `pane`.
    pub fn coordinator_in(&self, pane: &str) -> bool {
        let held = self.coordinator().and_then(|id| self.agents.get(id));
        held.is_some_and(|a| a.pane.as_deref() == Some(pane))
    }

    /// Whether `host` says the chat of a move under way stopped before it took its place.
    pub fn new_chat_refused_on(&self, host: &str) -> bool {
        let said = Some(crate::state::AWAY_NEW_REFUSED);
        self.hosts
            .get(host)
            .is_some_and(|h| h.away.as_deref() == said)
    }

    /// [`Self::new_chat_refused_on`] of any host, for a sender that cannot read the seat: not
    /// where a coordinator is up, nor by a host that is no longer heard of.
    pub fn new_chat_refused(&self, now: DateTime<Utc>) -> bool {
        self.coordinator().is_none()
            && self.hosts.iter().any(|(name, h)| {
                now - h.ts < spawns::HOST_DOWN_AFTER && self.new_chat_refused_on(name)
            })
    }

    /// Why no root coordinator is started on `host`: one is up, or asked for, on another host
    /// that was heard of less than `HOST_DOWN_AFTER` before `now`, or never (#2494). One on
    /// `host` itself is left to what sees its panes: there a rotation, a return after a restart
    /// and a move between a pane and a chat go on.
    pub fn second_root(
        &self,
        host: &str,
        now: DateTime<Utc>,
        instance: Option<&str>,
    ) -> Option<String> {
        let elsewhere = |other: &str| {
            other != host
                && self
                    .hosts
                    .get(other)
                    .is_none_or(|h| now - h.ts <= crate::state::HOST_DOWN_AFTER)
        };
        let host_of = |id: &str| crate::agent_id::agent_place(id).map(|(h, _)| h.to_string());
        let up = self.roles.iter().find_map(|(id, r)| {
            (r.level == Level::RootCoordinator && self.agents.contains_key(id))
                .then(|| host_of(id))
                .flatten()
                .filter(|h| elsewhere(h))
                .map(|h| (id.as_str(), h, "is up"))
        });
        let (id, other, how) = up.or_else(|| {
            self.spawns.values().find_map(|s| {
                let r = &s.request;
                (r.level == Some(Level::RootCoordinator)
                    && elsewhere(&r.host)
                    && self.spawn_pending(s, now))
                .then(|| (r.agent.as_str(), r.host.clone(), "is being started"))
            })
        })?;
        let inst = instance
            .filter(|i| *i != "default")
            .map(|i| format!(" --instance {i}"))
            .unwrap_or_default();
        Some(format!(
            "another coordinator {how}: {id}, on the computer {other}. If you were just started \
             as the coordinator: stop here and do nothing. To have the new one instead: on \
             {other}, type /exit in the old one's window, wait until `agent-fleet{inst} ps` no \
             longer lists it, then start the new one again. Only if it is listed and has no window \
             left: on {other}, run `agent-fleet{inst} role {id} --clear --as {id}`. If {other} is gone for good: start the new one again {} minutes after its \
             last report",
            crate::state::HOST_DOWN_AFTER.num_minutes()
        ))
    }

    /// [`Self::second_root`] for a write that would start one: a root spawn, or the root role
    /// for an agent that does not hold it.
    pub fn refuses_second_root(&self, e: &Event, instance: Option<&str>) -> Option<String> {
        let host = match &e.body {
            Body::Known(Known::SpawnRequested(r)) if r.level == Some(Level::RootCoordinator) => {
                r.host.clone()
            }
            Body::Known(Known::AgentRole(d)) if d.level == Some(Level::RootCoordinator) => {
                let holds = self.agents.contains_key(&d.agent)
                    && self
                        .roles
                        .get(&d.agent)
                        .is_some_and(|r| r.level == Level::RootCoordinator);
                if holds {
                    return None;
                }
                crate::agent_id::agent_place(&d.agent)?.0.to_string()
            }
            _ => return None,
        };
        self.second_root(&host, e.ts, instance)
    }

    /// The agents the board names by themselves (#1718): the coordinator, then the domain leads
    /// that are up. Panes offers these; every other tab folds the rest under them.
    pub fn board_seats(&self) -> Vec<&str> {
        let root = self.coordinator();
        let leads = self.roles.iter().filter_map(|(id, r)| {
            (r.level == Level::DomainLead
                && Some(id.as_str()) != root
                && self.agents.contains_key(id))
            .then_some(id.as_str())
        });
        root.into_iter().chain(leads).collect()
    }

    /// The board seat each other up agent stands under: the first one up its lead chain, past a
    /// lead that is down. An agent with none above it is not listed, and stands by itself.
    pub fn folded_under(&self) -> BTreeMap<&str, &str> {
        let seats = self.board_seats();
        self.agents
            .keys()
            .map(String::as_str)
            .filter(|id| !seats.contains(id))
            .filter_map(|id| {
                let head = self.chain(id).into_iter().find(|l| seats.contains(l))?;
                Some((id, head))
            })
            .collect()
    }

    /// The newest root-coordinator role holder, up or down. Rotation recovery needs the id even
    /// when the failed rotation is exactly why no coordinator is up.
    pub fn root_coordinator_holder(&self) -> Option<&str> {
        self.roles
            .iter()
            .filter(|(_, r)| r.level == Level::RootCoordinator)
            .max_by_key(|(_, r)| r.since)
            .map(|(id, _)| id.as_str())
    }

    /// Whether `id` names the root: `coordinator`, or an agent holding the root role.
    pub fn is_root(&self, id: &str) -> bool {
        id == COORDINATOR
            || self
                .roles
                .get(id)
                .is_some_and(|r| r.level == Level::RootCoordinator)
    }

    /// `id`'s lead when that is a declared lead below the root (domain or implementation lead)
    /// that is up and can read: not stopped on its account, not parked on a limit. What owns
    /// `id`'s reports and PRs instead of the root (#803); `None` leaves them the root's.
    pub fn reporting_lead(&self, id: &str, now: DateTime<Utc>) -> Option<String> {
        self.tree_lead(id).filter(|l| {
            l != id
                && !self.is_root(l)
                && self.agents.contains_key(l)
                && self.roles.get(l).is_some_and(|r| {
                    matches!(r.level, Level::DomainLead | Level::ImplementationLead)
                })
                && !self.stopped_on_account(l)
                && !crate::state::limited(self, l, now)
        })
    }

    /// Where a report `from` an agent to the root goes instead (#803): to its `reporting_lead`.
    /// Reports and lead-owned READY, HANDOFF and SPAWN-FAILED move; a `BLOCKED`, an `ASK`, a `QUESTION` or an `ANSWER`
    /// stays the root's. So does a reply: the root told `from` something since `from`'s last
    /// report, or told it something under the same `reference` (a tell is kept a day after it
    /// is read).
    pub fn lead_route(
        &self,
        from: &str,
        to: &str,
        kind: &str,
        reference: &str,
        now: DateTime<Utc>,
    ) -> Option<String> {
        let report = DIGEST_CALM_KINDS.contains(&kind)
            || ["READY", "HANDOFF", "SPAWN-FAILED"].contains(&kind);
        if !report || !self.is_root(to) || self.is_root(from) {
            return None;
        }
        let last = self.reports.get(from).map(|r| r.since);
        let asked = self.mail.values().map(|m| &m.msg).any(|m| {
            self.is_root(&m.from)
                && self.recipient(&m.to) == Some(from)
                && (last.is_none_or(|l| m.since > l) || m.reference == reference)
        });
        if asked {
            return None;
        }
        self.reporting_lead(from, now)
    }

    /// The agent a `msg.sent` to `to` goes to now: `coordinator` is the role's current holder.
    pub fn recipient<'a>(&'a self, to: &'a str) -> Option<&'a str> {
        match to {
            COORDINATOR => self.coordinator(),
            _ => Some(to),
        }
    }

    /// `id`'s lead in the tree: its declared role's lead, else its spawn record's
    /// (`lead_of`, which falls back to `coordinator`). A requester pane that is
    /// itself outside the fleet — an agent id with no role and no spawn — acts for the
    /// coordinator: the spawn joins the tree under it.
    pub(crate) fn tree_lead(&self, id: &str) -> Option<String> {
        if let Some(l) = self.roles.get(id).and_then(|r| r.lead.as_deref()) {
            return Some(l.to_string());
        }
        let l = crate::state::lead_of(self.spawn_of(id)?);
        if l != COORDINATOR && !self.roles.contains_key(&l) && self.spawn_of(&l).is_none() {
            return Some(COORDINATOR.into());
        }
        Some(l)
    }

    /// Who a fleet-initiated outcome tell (`SPAWN-FAILED` and the like) goes to: `by` itself,
    /// unless it is an up pane outside the tree — the fleet never rings that on its own,
    /// the coordinator hears instead. A `by` that is no agent id is the coordinator's too.
    pub fn outcome_recipient(&self, by: &str) -> String {
        if crate::event::is_agent_id(by) && !self.outside_tree(by) {
            by.to_string()
        } else {
            COORDINATOR.into()
        }
    }

    /// Who hears that the spawn of `worker` failed: its `lead` and its requester `by`, each
    /// through `outcome_recipient_for_work`, one tell per recipient. The flag is the `REROUTED`
    /// marker: set when any copy that recipient gets was rerouted, so an unread one still
    /// dead-letters to the root.
    pub fn reject_recipients(
        &self,
        lead: Option<&str>,
        by: &str,
        worker: &str,
        now: DateTime<Utc>,
    ) -> Vec<(String, bool)> {
        let mut to: BTreeMap<String, bool> = BTreeMap::new();
        for a in lead.into_iter().chain([by]) {
            let dest = self.outcome_recipient_for_work(a, worker, now);
            let rerouted = dest != self.outcome_recipient(a);
            *to.entry(dest).or_default() |= rerouted;
        }
        to.into_iter().collect()
    }

    pub fn outcome_recipient_for_work(&self, by: &str, worker: &str, now: DateTime<Utc>) -> String {
        let original = self.outcome_recipient(by);
        if self.is_root(&original) {
            self.reporting_lead(worker, now).unwrap_or(original)
        } else {
            original
        }
    }

    /// In the fleet tree: a root-coordinator role holder, or an agent whose lead chain —
    /// declared role's lead, else its spawn record's — reaches one. A pane `agent.up` with
    /// no spawn record and no role, or one whose chain dead-ends short of the root, is
    /// outside it: never in a broadcast audience and never rung on the fleet's own
    /// initiative — see `outside_tree`.
    pub fn in_tree(&self, id: &str) -> bool {
        let mut seen: Vec<String> = vec![id.to_string()];
        let mut at = id.to_string();
        loop {
            if at == COORDINATOR
                || self
                    .roles
                    .get(&at)
                    .is_some_and(|r| r.level == Level::RootCoordinator)
            {
                return true;
            }
            let Some(next) = self.tree_lead(&at) else {
                return false;
            };
            if seen.contains(&next) {
                return false;
            }
            seen.push(next.clone());
            at = next;
        }
    }

    /// An up pane outside the fleet tree (`in_tree`): no broadcast audience may name it and
    /// no fleet nudge (a digest, an unread retransmit, an IDLE/SLOW/STALLED push or a lock
    /// notice) may ring it; only a `tell` that names it reaches it.
    pub fn outside_tree(&self, id: &str) -> bool {
        self.agents.contains_key(id) && !self.in_tree(id)
    }

    /// Whether `id` holds a lead or root role (implementation-lead, domain-lead,
    /// root-coordinator).
    pub(crate) fn lead_or_root(&self, id: &str) -> bool {
        matches!(
            self.roles.get(id).map(|r| r.level),
            Some(
                crate::event::Level::ImplementationLead
                    | crate::event::Level::DomainLead
                    | crate::event::Level::RootCoordinator
            )
        )
    }

    /// Whether `id` already held a lead or root role at `at`. A later promotion must not
    /// authorize evidence written before it, however early the events fold.
    pub(super) fn lead_or_root_before(&self, id: &str, at: DateTime<Utc>) -> bool {
        self.roles.get(id).is_some_and(|r| {
            r.since <= at
                && matches!(
                    r.level,
                    crate::event::Level::ImplementationLead
                        | crate::event::Level::DomainLead
                        | crate::event::Level::RootCoordinator
                )
        })
    }

    /// The lead chain as it was knowable at `at`: every role edge must already have been
    /// declared then. A later role rewrite fails closed rather than laundering old evidence.
    pub(super) fn chain_before(&self, id: &str, at: DateTime<Utc>) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        let mut next = self
            .roles
            .get(id)
            .filter(|r| r.since <= at)
            .and_then(|r| r.lead.as_deref());
        while let Some(lead) = next {
            if out.contains(&lead) {
                break;
            }
            out.push(lead);
            next = self
                .roles
                .get(lead)
                .filter(|r| r.since <= at)
                .and_then(|r| r.lead.as_deref());
        }
        out
    }

    /// Whether `from` is a lead above `agent`, or the coordinator.
    pub(crate) fn above(&self, from: &str, agent: &str) -> bool {
        let from = self.current(from);
        from != agent && (self.chain(agent).contains(&from) || self.coordinator() == Some(from))
    }

    /// `from` is `agent`'s recorded lead, or the coordinator when it has none.
    pub(crate) fn is_lead_of(&self, from: &str, agent: &str) -> bool {
        let lead = self.roles.get(agent).and_then(|r| r.lead.as_deref());
        lead == Some(from) || (lead.is_none() && self.coordinator() == Some(from))
    }
}

impl State {
    /// The fold of `agent.renamed` and `agent.role`. An `agent-fleet rename` (rule `RENAME`)
    /// rewrites every record in the state that names the agent (`rename`). Any other
    /// `agent.renamed` moves only roles and leads in the org chart, and a role sets the agent's
    /// place in it.
    /// Moved verbatim from `fold_one`, in the order it held them; `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_org(&mut self, e: &Event, k: &Known) {
        let ts = e.ts;
        match k {
            // `agent-fleet rename`: the live agent and everything that names it move to the new
            // id, in its incarnation (#711).
            Known::AgentRenamed(d) if d.rule == RENAME => {
                if self.against_rename(e).is_none()
                    && let Some(from) = &d.from
                {
                    // Changes nothing when the state does not read back.
                    let _ = self.rename(from, &d.agent);
                }
            }
            // A successor takes its predecessor's name (#1356).
            Known::AgentRenamed(d) if d.rule == SUCCEED => self.fold_succession(e, d),
            // The `agent.up` after a rename carries the new id; the role, and every role that
            // names the old id as its lead, move with it (#268).
            Known::AgentRenamed(d) => {
                if let Some(from) = d.from.as_deref().filter(|f| *f != d.agent) {
                    self.goals_hear(Heard::Renamed { from, to: &d.agent });
                    // The newer of the two roles wins.
                    if let Some(r) = self.roles.remove(from)
                        && self.roles.get(&d.agent).is_none_or(|n| n.since <= r.since)
                    {
                        self.roles.insert(d.agent.clone(), r);
                    }
                    for r in self.roles.values_mut() {
                        if r.lead.as_deref() == Some(from) {
                            r.lead = Some(d.agent.clone());
                        }
                    }
                }
            }
            Known::AgentRole(d) => {
                if let Some(level) = d.level {
                    self.roles.insert(
                        d.agent.clone(),
                        Role {
                            level,
                            lead: d.lead.clone(),
                            domain: d.domain.clone(),
                            by: e.actor.id.clone(),
                            since: ts,
                        },
                    );
                } else {
                    self.roles.remove(&d.agent);
                }
            }
            _ => {}
        }
    }
}

/// Why herdr would refuse `name` as an agent name (`invalid_agent_name`): it starts with a
/// lowercase letter and holds only lowercase letters, digits, `-` and `_`, 1-32 characters.
/// Checked before `spawn.requested`, which would otherwise fail at the host (#338).
pub fn name_problem(name: &str) -> Option<String> {
    let ok = name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    let fix: String = name
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let example = if fix.starts_with(|c: char| c.is_ascii_lowercase()) {
        format!("{fix}, not {name}")
    } else {
        format!("r-1154, not {name}")
    };
    (!ok).then(|| {
        format!(
            "agent name {name:?}: herdr wants a lowercase letter first, then only lowercase \
             letters, digits, '-' or '_', 1-32 characters (e.g. {example})"
        )
    })
}

/// A snapshot older than this is a dead hook's or a closed pane's, not a context size.
pub(crate) const SNAPSHOT_FRESH: chrono::Duration = chrono::Duration::minutes(10);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::{ev, from, role, role_led};

    #[test]
    fn a_message_to_coordinator_follows_the_role_to_its_current_holder() {
        let t0 = Utc::now();
        let at = |mins, body| {
            let mut e = ev(ActorKind::Host, body).into_event();
            e.ts = t0 + chrono::Duration::minutes(mins);
            e
        };
        let up = |name: &str| {
            Known::AgentUp(AgentUp {
                agent: format!("agent:h/s/{name}"),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: Some(name.into()),
            })
        };
        let root = |name: &str| {
            Known::AgentRole(AgentRole {
                agent: format!("agent:h/s/{name}"),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            })
        };
        let down = |name: &str| {
            Known::AgentDown(AgentDown {
                agent: format!("agent:h/s/{name}"),
                reason: None,
                session: None,
            })
        };
        let sent = Known::MsgSent(MsgSent {
            to: COORDINATOR.into(),
            kind: "DONE".into(),
            reference: "x".into(),
            text: "t".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let mut s = State::default();
        s.apply(&at(0, sent));
        assert_eq!(s.recipient(COORDINATOR), None, "nobody holds the role yet");
        s.apply(&at(1, root("w1:p1")));
        assert_eq!(
            s.coordinator(),
            None,
            "a holder that is not up is no holder"
        );
        s.apply(&at(2, up("w1:p1")));
        assert_eq!(s.recipient(COORDINATOR), Some("agent:h/s/w1:p1"));
        // A handover: the new holder wins while the old one is still up with its role.
        s.apply(&at(3, up("w2:p1")));
        s.apply(&at(4, root("w2:p1")));
        assert_eq!(s.recipient(COORDINATOR), Some("agent:h/s/w2:p1"));
        // The new holder gone: the old one, still up and still declared, holds it again.
        s.apply(&at(5, down("w2:p1")));
        assert_eq!(s.recipient(COORDINATOR), Some("agent:h/s/w1:p1"));
        // A restart in another pane: the old pane is gone, the role is declared again.
        s.apply(&at(6, down("w1:p1")));
        assert_eq!(s.recipient(COORDINATOR), None);
        s.apply(&at(7, up("w3:p1")));
        s.apply(&at(8, root("w3:p1")));
        assert_eq!(s.recipient(COORDINATOR), Some("agent:h/s/w3:p1"));
        assert!(s.coordinator_in("w3:p1"));
        assert!(!s.coordinator_in("w1:p1"), "it left that pane");
        // `coordinator rotate`: a fresh session under the same name in the same pane holds the
        // role with no new declaration.
        s.apply(&at(9, down("w3:p1")));
        s.apply(&at(10, up("w3:p1")));
        assert_eq!(s.recipient(COORDINATOR), Some("agent:h/s/w3:p1"));
        // The queued message still names the role, not a pane.
        assert_eq!(s.msgs().values().next().unwrap().to, COORDINATOR);
        assert_eq!(s.recipient("agent:h/s/b"), Some("agent:h/s/b"));
    }

    #[test]
    fn an_agent_stands_under_the_next_shown_seat_up_its_chain_and_never_nowhere() {
        let a = |name: &str| format!("agent:h/s/{name}");
        let mut s = State::default();
        let up = |s: &mut State, name: &str, level: Level, lead: Option<&str>| {
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::AgentUp(AgentUp {
                        agent: a(name),
                        host: "h".into(),
                        kind: None,
                        state: AgentState::Idle,
                        pane: None,
                    }),
                )
                .into_event(),
            );
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::AgentRole(AgentRole {
                        agent: a(name),
                        level: Some(level),
                        lead: lead.map(a),
                        domain: None,
                    }),
                )
                .into_event(),
            );
        };
        up(&mut s, "root", Level::RootCoordinator, None);
        up(&mut s, "domain", Level::DomainLead, Some("root"));
        up(
            &mut s,
            "impl-lead",
            Level::ImplementationLead,
            Some("domain"),
        );
        up(&mut s, "worker", Level::Implementer, Some("impl-lead"));
        up(&mut s, "loose", Level::Implementer, None);
        let under = |s: &State, name: &str| {
            s.folded_under()
                .get(a(name).as_str())
                .map(|h| h.to_string())
        };
        assert_eq!(s.board_seats(), [a("root"), a("domain")]);
        assert_eq!(under(&s, "impl-lead"), Some(a("domain")));
        assert_eq!(under(&s, "worker"), Some(a("domain")));
        assert_eq!(under(&s, "loose"), None);
        let down = |s: &mut State, name: &str| {
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::AgentDown(AgentDown {
                        agent: a(name),
                        reason: None,
                        session: None,
                    }),
                )
                .into_event(),
            )
        };
        down(&mut s, "impl-lead");
        assert_eq!(
            under(&s, "worker"),
            Some(a("domain")),
            "past a lead that is down"
        );
        down(&mut s, "domain");
        assert_eq!(under(&s, "worker"), Some(a("root")));
        down(&mut s, "root");
        assert_eq!(under(&s, "worker"), None, "by itself");
    }

    #[test]
    fn the_chain_walks_leads_and_stops_at_a_cycle() {
        let a = |name| format!("agent:h/s/{name}");
        let role = |level, lead: Option<&str>| AgentRole {
            agent: a("x"),
            level,
            lead: lead.map(str::to_string),
            domain: None,
        };
        let set = |id: &str, level, lead: Option<&str>| {
            let mut d = role(Some(level), lead);
            d.agent = id.to_string();
            ev(ActorKind::Agent, Known::AgentRole(d)).into_event()
        };
        let events: Vec<Event> = [
            set(&a("impl"), Level::Implementer, Some(&a("lead"))),
            set(&a("lead"), Level::DomainLead, Some(&a("root"))),
            set(&a("root"), Level::RootCoordinator, None),
            set(&a("loop-a"), Level::Implementer, Some(&a("loop-b"))),
            set(&a("loop-b"), Level::Implementer, Some(&a("loop-a"))),
        ]
        .into_iter()
        .collect();
        let s = State::fold(&events);
        assert_eq!(s.chain(&a("impl")), [a("lead").as_str(), "agent:h/s/root"]);
        assert_eq!(
            s.chain(&a("loop-a")),
            ["agent:h/s/loop-b", "agent:h/s/loop-a"]
        );
        assert!(
            s.led_by(&a("lead")).is_empty(),
            "a report that is not up is not listed"
        );
        let mut s = s;
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a("impl"),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event(),
        );
        let reports: Vec<&str> = s.led_by(&a("lead")).iter().map(|s| s.as_str()).collect();
        assert_eq!(reports, ["agent:h/s/impl"]);
    }

    #[test]
    fn the_fleet_tree_is_the_root_and_every_chain_that_reaches_it() {
        let mut s = State::default();
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AgentUp(AgentUp {
                    agent: "agent:h/s/stray".into(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                }),
            )
            .into_event(),
        );
        assert!(s.outside_tree("agent:h/s/stray"));
        assert!(!s.in_tree("agent:h/s/stray"));
        // A role whose lead chain stops short of the root is still outside.
        s.apply(&role("agent:h/s/stray", Level::Implementer));
        assert!(s.outside_tree("agent:h/s/stray"));
        assert!(!s.in_tree("agent:h/s/stray"));
        // Reach the root and the pane is in the tree; a name that is not up is no pane.
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&role_led(
            "agent:h/s/stray",
            Level::Implementer,
            Some("agent:h/s/root"),
        ));
        assert!(s.in_tree("agent:h/s/stray"));
        assert!(!s.outside_tree("agent:h/s/stray"));
        assert!(!s.outside_tree("agent:h/s/ghost"));
        assert!(!s.in_tree("agent:h/s/ghost"));
        // A spawn record's lead is the same chain — and a requester pane that is itself
        // outside the fleet (no role, no spawn) acts for the coordinator: the spawn joins
        // the tree under it. `agent:h/s/a` here has no role and no spawn.
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-1", "agent": "agent:h/s/dv-1", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let req = ev(ActorKind::Agent, Known::SpawnRequested(Box::new(req)));
        s.apply(&req.into_event());
        assert!(s.in_tree("agent:h/s/dv-1"));
        // A requester WITH a role passes its own chain through: a dead end stays outside.
        let mut s2 = State::default();
        s2.apply(&role("agent:h/s/a", Level::Implementer));
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "dv-1", "agent": "agent:h/s/dv-1", "host": "h", "session": "s", "repo": "r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        s2.apply(&ev(ActorKind::Agent, Known::SpawnRequested(Box::new(req))).into_event());
        assert!(!s2.in_tree("agent:h/s/dv-1"));
        // A cycle in the chain never counts as reaching the root.
        let mut s = State::default();
        s.apply(&role_led(
            "agent:h/s/x",
            Level::Implementer,
            Some("agent:h/s/y"),
        ));
        s.apply(&role_led(
            "agent:h/s/y",
            Level::Implementer,
            Some("agent:h/s/x"),
        ));
        assert!(!s.in_tree("agent:h/s/x"));
    }

    #[test]
    fn a_rename_moves_the_role_and_the_leads_that_name_it() {
        let role = |agent: &str, level, lead: Option<&str>| {
            ev(
                ActorKind::Agent,
                Known::AgentRole(AgentRole {
                    agent: agent.into(),
                    level: Some(level),
                    lead: lead.map(str::to_string),
                    domain: None,
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&role("agent:h/s/w1:p1", Level::RootCoordinator, None));
        s.apply(&role(
            "agent:h/s/lead",
            Level::DomainLead,
            Some("agent:h/s/w1:p1"),
        ));
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentRenamed(AgentRenamed {
                    agent: "agent:h/s/coordinator".into(),
                    pane: "w1:p1".into(),
                    from: Some("agent:h/s/w1:p1".into()),
                    rule: "t".into(),
                    prev: None,
                }),
            )
            .into_event(),
        );
        assert!(!s.roles.contains_key("agent:h/s/w1:p1"));
        assert_eq!(
            s.roles["agent:h/s/coordinator"].level,
            Level::RootCoordinator
        );
        assert_eq!(
            s.roles["agent:h/s/lead"].lead.as_deref(),
            Some("agent:h/s/coordinator"),
            "#268"
        );
        // A newer role already on the new id is not overwritten by the moved one.
        let mut newer = role("agent:h/s/x", Level::DomainLead, None);
        newer.ts += chrono::Duration::hours(1);
        s.apply(&role("agent:h/s/p9", Level::Implementer, None));
        s.apply(&newer);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentRenamed(AgentRenamed {
                    agent: "agent:h/s/x".into(),
                    pane: "p9".into(),
                    from: Some("agent:h/s/p9".into()),
                    rule: "t".into(),
                    prev: None,
                }),
            )
            .into_event(),
        );
        assert_eq!(s.roles["agent:h/s/x"].level, Level::DomainLead);
    }

    /// #2797: what an agent gave back, and its lead's last work for it, follow its new name.
    #[test]
    fn a_rename_takes_along_what_an_agent_gave_back() {
        let mut s = State::default();
        let (at, by_lead) = (chrono::Utc::now(), true);
        let back = crate::state::GivenBack { by_lead, at };
        let of = std::collections::BTreeMap::from([("task:p/1".to_string(), back)]);
        s.given_back.insert("agent:h/s/x".into(), of.clone());
        s.lead_work.insert("agent:h/s/x".into(), at);
        s.rename("agent:h/s/x", "agent:h/s/y").unwrap();
        assert_eq!(s.given_back.get("agent:h/s/y"), Some(&of));
        assert_eq!(s.lead_work.get("agent:h/s/y"), Some(&at));
        assert!(!s.given_back.contains_key("agent:h/s/x"));
    }

    /// `agent-fleet rename` as `by` writes it.
    fn rename_by(by: &str, old: &str, new: &str, pane: &str) -> Event {
        from(
            by,
            Known::AgentRenamed(AgentRenamed {
                agent: new.into(),
                pane: pane.into(),
                from: Some(old.into()),
                rule: RENAME.into(),
                prev: None,
            }),
        )
        .into_event()
    }

    fn known(v: serde_json::Value) -> Known {
        serde_json::from_value(v).unwrap()
    }

    fn up_in(agent: &str, pane: &str) -> Event {
        from(
            "host:h",
            known(serde_json::json!({ "type": "agent.up", "data": {
                "agent": agent, "host": "h", "state": "idle", "pane": pane } })),
        )
        .into_event()
    }

    /// The lead load must never refuse or half-do a rename (#2055): what it holds of the agent
    /// moves with it, and what it still holds of an earlier one under the new name is history.
    #[test]
    fn a_rename_of_an_agent_the_lead_load_holds_moves_its_role_task_and_waits() {
        let (old, new, lead) = ("agent:h/s/old-1", "agent:h/s/new-1", "agent:h/s/lead");
        let mut s = State::default();
        for (a, pane) in [(old, "w1:p1"), (lead, "w2:p1")] {
            s.apply(&up_in(a, pane));
        }
        s.follows_renames("h");
        let role = Known::AgentRole(AgentRole {
            agent: old.into(),
            level: Some(Level::Implementer),
            lead: Some(lead.into()),
            domain: None,
        });
        s.apply(&from(lead, role).into_event());
        let assign =
            known(serde_json::json!({ "type": "task.assigned", "data": { "agent": old } }));
        s.apply(&from(lead, assign).task("task:p/7").into_event());
        let ready = known(serde_json::json!({ "type": "msg.sent", "data": {
            "to": lead, "kind": "READY", "ref": "r", "text": "t" } }));
        s.apply(&from(old, ready).into_event());
        let tree = crate::state::TreeAreas {
            lead: lead.into(),
            repo: "o/r".into(),
            areas: ["src/sweep".to_string()].into(),
            at: Utc::now(),
        };
        s.lead_load.trees.insert("h:/w/old-1".into(), tree);
        assert_eq!(s.lead_load.waits.len(), 1);
        assert!(s.lead_load.active.contains_key(lead));
        // An earlier agent of the new name led someone: only the load remembers.
        s.lead_load.active.insert(new.into(), Utc::now());

        let e = rename_by(lead, old, new, "w1:p1");
        assert_eq!(s.refuses_rename(&e), None);
        s.apply(&e);
        assert_eq!(s.renamed_to(old).map(String::as_str), Some(new));
        assert_eq!(s.roles[new].lead.as_deref(), Some(lead));
        assert_eq!(s.tasks["task:p/7"].owner(), Some(new));
        let w = &s.lead_load.waits[0];
        assert_eq!((w.who.as_str(), w.lead.as_str()), (new, lead));

        // A rename of the lead moves its waits, trees and activity.
        let led = "agent:h/s/lead-2";
        s.apply(&rename_by(lead, lead, led, "w2:p1"));
        assert_eq!(s.lead_load.waits[0].lead, led);
        assert_eq!(s.lead_load.trees["h:/w/old-1"].lead, led);
        assert!(s.lead_load.active.contains_key(led) && !s.lead_load.active.contains_key(lead));
    }

    #[test]
    fn a_rename_of_another_rule_moves_the_lead_load_after_the_fold() {
        let (old, new, lead) = ("agent:h/s/w1:p1", "agent:h/s/named", "agent:h/s/lead");
        let mut s = State::default();
        for (a, pane) in [(old, "w1:p1"), (lead, "w2:p1")] {
            s.apply(&up_in(a, pane));
        }
        let role = Known::AgentRole(AgentRole {
            agent: old.into(),
            level: Some(Level::Implementer),
            lead: Some(lead.into()),
            domain: None,
        });
        s.apply(&from(lead, role).into_event());
        let ready = known(serde_json::json!({ "type": "msg.sent", "data": {
            "to": lead, "kind": "READY", "ref": "r", "text": "t" } }));
        s.apply(&from(old, ready).into_event());
        let renamed = known(serde_json::json!({ "type": "agent.renamed", "data": {
            "agent": new, "pane": "w1:p1", "from": old, "rule": "session" } }));
        s.apply(&from(lead, renamed).into_event());
        assert_eq!(s.roles[new].lead.as_deref(), Some(lead));
        assert_eq!(s.lead_load.waits[0].who, new);
    }

    #[test]
    fn a_rename_moves_the_live_agent_and_every_record_that_names_it() {
        let (old, new, lead) = ("agent:h/s/old-1", "agent:h/s/new-1", "agent:h/s/lead");
        let other = "agent:h/s/other";
        let mut s = State::default();
        for (a, pane) in [(old, "w1:p1"), (lead, "w2:p1"), (other, "w3:p1")] {
            s.apply(&up_in(a, pane));
        }
        s.apply(
            &from(
                lead,
                Known::AgentRole(AgentRole {
                    agent: old.into(),
                    level: Some(Level::Implementer),
                    lead: Some(lead.into()),
                    domain: None,
                }),
            )
            .into_event(),
        );
        let assign =
            known(serde_json::json!({ "type": "task.assigned", "data": { "agent": old } }));
        s.apply(&from(lead, assign).task("task:p/7").into_event());
        let tell = known(serde_json::json!({ "type": "msg.sent", "data": {
            "to": old, "kind": "NOTE", "ref": "r", "text": "queued before the rename" } }));
        s.apply(&from(lead, tell).into_event());
        s.apply(
            &from(
                old,
                Known::ProcessKept(ProcessKept {
                    start: None,
                    host: "h".into(),
                    pid: 42,
                    agent: old.into(),
                    why: "dev server".into(),
                    until: None,
                    started: Utc::now(),
                    cwd: None,
                }),
            )
            .into_event(),
        );
        let session = s.agents.get(old).unwrap().session.clone();

        let old_host = s
            .refuses_rename(&rename_by(lead, old, new, "w1:p1"))
            .unwrap();
        assert!(old_host.contains("does not follow renames"), "{old_host}");
        s.follows_renames("h");
        // Every host folds the rename, so another one on an older binary holds it back too.
        let mut h2 = s.hosts["h"].clone();
        h2.renames = false;
        s.hosts.insert("h2".into(), h2);
        let why = s
            .refuses_rename(&rename_by(lead, old, new, "w1:p1"))
            .unwrap();
        assert!(why.contains("host h2 does not follow renames"), "{why}");
        s.follows_renames("h2");
        // A stranger, a name already up and a name herdr refuses are refused and change nothing.
        let stranger = rename_by(other, old, new, "w1:p1");
        let why = s.refuses_rename(&stranger).unwrap();
        assert!(why.contains("may not rename"), "{why}");
        let taken = s
            .refuses_rename(&rename_by(lead, old, other, "w1:p1"))
            .unwrap();
        assert!(taken.contains("already up"), "{taken}");
        assert!(
            s.refuses_rename(&rename_by(lead, old, "agent:h/s/Bad", "w1:p1"))
                .is_some()
        );
        assert!(
            s.refuses_rename(&rename_by(lead, old, "agent:h2/s/x", "w1:p1"))
                .is_some()
        );
        let mut before = s.clone();
        s.apply(&stranger);
        before.last = s.last.clone();
        assert_eq!(s, before, "a refused rename folds to nothing");

        s.apply(&rename_by(lead, old, new, "w1:p1"));
        assert!(!s.agents.contains_key(old));
        let a = s.agents.get(new).unwrap();
        assert_eq!(
            (a.session.as_str(), a.pane.as_deref()),
            (session.as_str(), Some("w1:p1")),
            "the same incarnation, under the new id"
        );
        assert_eq!(s.roles[new].lead.as_deref(), Some(lead));
        assert_eq!(s.owner_of("task:p/7"), Some(new));
        assert!(s.mail.values().all(|m| m.msg.to == new), "the queued tell");
        assert_eq!(s.keep("h", 42).map(|k| k.agent.as_str()), Some(new));
        assert_eq!(s.renamed_to(old).map(String::as_str), Some(new));
        // Renamed back: the alias turns around, it never points at a live id.
        s.apply(&rename_by(new, new, old, "w1:p1"));
        assert_eq!(s.renamed_to(new).map(String::as_str), Some(old));
        assert_eq!(s.renamed_to(old), None, "{:?}", s.renamed);
    }

    fn tell(by: &str, to: &str, text: &str) -> Event {
        let body = known(serde_json::json!({ "type": "msg.sent", "data": {
            "to": to, "kind": "NOTE", "ref": "r", "text": text } }));
        from(by, body).into_event()
    }

    fn down(agent: &str) -> Event {
        let body = known(serde_json::json!({ "type": "agent.down", "data": { "agent": agent } }));
        from("host:h", body).into_event()
    }

    /// #1533: `a` in `w1:p1`, `other` in `w2:p1`, and tells from and to `b`, the name the pane
    /// of `a` had in herdr for a while.
    fn misnamed() -> (State, [&'static str; 3]) {
        let ids @ [a, b, other] = ["agent:h/s/a", "agent:h/s/b", "agent:h/s/other"];
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&up_in(a, "w1:p1"));
        s.apply(&up_in(other, "w2:p1"));
        s.apply(&tell(b, other, "from b"));
        s.apply(&tell(other, b, "to b"));
        (s, ids)
    }

    #[test]
    fn a_rename_takes_over_what_its_own_session_left_under_the_name() {
        let (s, [a, b, other]) = misnamed();
        // The host may have had the pane up under that name meanwhile, or not.
        let mut seen = s.clone();
        for e in [down(a), up_in(b, "w1:p1"), down(b), up_in(a, "w1:p1")] {
            seen.apply(&e);
        }
        assert!(seen.agents.remembers(b));
        for mut s in [s, seen] {
            let session = s.agents.get(a).unwrap().session.clone();
            let e = rename_by(a, a, b, "w1:p1");
            assert_eq!(s.refuses_rename(&e), None);
            s.apply(&e);
            assert_eq!(s.agents.get(b).unwrap().session, session);
            assert!(!s.agents.contains_key(a));
            let tells: Vec<_> = s
                .mail
                .values()
                .map(|m| (m.msg.from.as_str(), m.msg.to.as_str()))
                .collect();
            assert_eq!(tells, [(b, other), (other, b)]);
            assert_eq!(s.renamed_to(a).map(String::as_str), Some(b));
            assert_eq!(s.up_in.get(b), Some(&Some("w1:p1".to_string())));
            assert!(!s.up_in.contains_key(a), "the new id has the history");
        }
    }

    #[test]
    fn a_rename_onto_the_records_of_another_agent_stays_refused() {
        let (clean, [a, b, other]) = misnamed();
        let refused = |s: &State, what: &str| {
            let why = s.refuses_rename(&rename_by(a, a, b, "w1:p1"));
            let why = why.unwrap_or_else(|| panic!("{what}: accepted"));
            assert!(why.contains("earlier agent's records"), "{what}: {why}");
        };
        // Another agent was up as `b`: in its own pane, or in both, in either order.
        for panes in [&["w9:p1"][..], &["w9:p1", "w1:p1"], &["w1:p1", "w9:p1"]] {
            let mut s = clean.clone();
            for pane in panes {
                s.apply(&up_in(b, pane));
                s.apply(&down(b));
            }
            refused(&s, &format!("{panes:?}"));
            // Presence forgets a day later; where it was up is kept.
            let mut late = tell(other, a, "later");
            late.ts += chrono::Duration::hours(30);
            s.apply(&late);
            assert!(!s.agents.remembers(b));
            refused(&s, &format!("{panes:?}, a day later"));
        }
        // A role under the name, or a spawn that answered under it, is not the session's.
        let mut s = clean.clone();
        let role = AgentRole {
            agent: b.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        };
        s.apply(&from(other, Known::AgentRole(role)).into_event());
        refused(&s, "a role");
        let mut s = clean.clone();
        s.spawned.insert(b.into());
        refused(&s, "a spawn");
    }

    #[test]
    fn a_takeover_waits_until_every_host_runs_the_hubs_build() {
        let (mut s, [a, b, _]) = misnamed();
        let onto = |new: &str| rename_by(a, a, new, "w1:p1");
        let why = s.takeover_unfollowed(&onto(b), Some("new")).unwrap();
        assert!(why.contains("host h does not run the hub's build"), "{why}");
        assert_eq!(
            s.takeover_unfollowed(&onto("agent:h/s/c"), Some("new")),
            None
        );
        s.hosts.get_mut("h").unwrap().commit = Some("new".into());
        assert_eq!(s.takeover_unfollowed(&onto(b), Some("new")), None);
        assert!(s.takeover_unfollowed(&onto(b), None).is_some(), "unknown");
        // A host silent for a week does not hold it back.
        let mut old = s.hosts["h"].clone();
        old.commit = Some("old".into());
        old.ts -= chrono::Duration::days(8);
        s.hosts.insert("h2".into(), old);
        assert_eq!(s.takeover_unfollowed(&onto(b), Some("new")), None);
    }

    #[test]
    fn a_rename_during_a_handoff_or_a_retire_moves_what_they_name() {
        let (old, new) = ("agent:h/s/old-1", "agent:h/s/new-1");
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&up_in(old, "w1:p1"));
        let retiring = from(
            "host:h",
            Known::WorktreeRetiring(crate::event::WorktreeRetiring {
                host: "h".into(),
                path: "/w/a".into(),
                by: "h".into(),
                at: Utc::now(),
                agent: Some(old.into()),
            }),
        )
        .into_event();
        s.apply(&retiring);
        assert_eq!(s.refuses_rename(&rename_by(old, old, new, "w1:p1")), None);
        s.apply(&rename_by(old, old, new, "w1:p1"));
        let tree = s.retiring.values().next().unwrap();
        assert_eq!(tree.agent.as_deref(), Some(new), "the retire's agent");
        // A handoff written to the old name after the rename reaches the renamed agent.
        let mut handoff = from(
            "agent:h/s/lead",
            Known::Handoff(crate::event::Handoff {
                to: old.into(),
                next: "continue".into(),
                done: None,
                evidence: Vec::new(),
                learned: None,
            }),
        );
        s.canonical(&mut handoff);
        assert!(matches!(&handoff.body, Known::Handoff(h) if h.to == new));
    }

    fn role_ev(
        by: &str,
        agent: &str,
        level: Level,
        lead: Option<&str>,
        domain: Option<&str>,
    ) -> Event {
        from(
            by,
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: domain.map(str::to_string),
            }),
        )
        .into_event()
    }

    #[test]
    fn a_rename_onto_a_name_old_records_still_hold_is_refused() {
        let mut s = State::default();
        s.apply(&up_in("agent:h/s/y", "w1:p1"));
        s.apply(&up_in("agent:h/s/x", "w2:p1"));
        s.apply(&role_ev(
            "agent:h/s/x",
            "agent:h/s/x",
            Level::Implementer,
            None,
            None,
        ));
        s.apply(
            &from(
                "host:h",
                known(
                    serde_json::json!({ "type": "agent.down", "data": { "agent": "agent:h/s/x" } }),
                ),
            )
            .into_event(),
        );
        let why = s
            .refuses_rename(&rename_by(
                "agent:h/s/y",
                "agent:h/s/y",
                "agent:h/s/x",
                "w1:p1",
            ))
            .unwrap();
        assert!(why.contains("earlier agent's records"), "{why}");
    }

    #[test]
    fn only_the_agents_own_domain_lead_may_rename_it() {
        let mut s = State::default();
        s.follows_renames("h");
        for (a, pane) in [
            ("agent:h/s/w", "w1:p1"),
            ("agent:h/s/dl", "w2:p1"),
            ("agent:h/s/dl2", "w3:p1"),
        ] {
            s.apply(&up_in(a, pane));
        }
        s.apply(&role_ev(
            "agent:h/s/w",
            "agent:h/s/w",
            Level::Implementer,
            None,
            Some("ios"),
        ));
        s.apply(&role_ev(
            "agent:h/s/dl",
            "agent:h/s/dl",
            Level::DomainLead,
            None,
            Some("ios"),
        ));
        s.apply(&role_ev(
            "agent:h/s/dl2",
            "agent:h/s/dl2",
            Level::DomainLead,
            None,
            Some("web"),
        ));
        let by = |who: &str| rename_by(who, "agent:h/s/w", "agent:h/s/w2", "w1:p1");
        assert!(
            s.refuses_rename(&by("agent:h/s/dl2")).is_some(),
            "another domain's lead"
        );
        assert_eq!(s.refuses_rename(&by("agent:h/s/dl")), None);
    }

    #[test]
    fn the_hub_writes_a_renamed_agents_late_reports_and_recipients_under_its_new_id() {
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&up_in(old, "w1:p1"));
        let session = s.agents.get(old).unwrap().session.clone();
        s.apply(&rename_by(old, old, new, "w1:p1"));
        let canon = |actor: &str, body: serde_json::Value| {
            let mut e = from(actor, known(body));
            s.canonical(&mut e);
            serde_json::to_value(&e).unwrap()
        };
        // The renamed agent's own host, before it folded the rename: its pane, its session.
        let up = |pane: &str| {
            serde_json::json!({ "type": "agent.up", "data": {
                "agent": old, "host": "h", "state": "idle", "pane": pane } })
        };
        assert_eq!(canon("host:h", up("w1:p1"))["data"]["agent"], new);
        assert_eq!(
            canon("host:h", up("w9:p1"))["data"]["agent"],
            old,
            "another pane"
        );
        let seen = serde_json::json!({ "type": "agent.seen", "data": {
            "agent": old, "session": session, "state": "idle" } });
        assert_eq!(canon("host:h", seen)["data"]["agent"], new);
        let down = serde_json::json!({ "type": "agent.down", "data": {
            "agent": old, "session": "another" } });
        assert_eq!(
            canon("host:h", down)["data"]["agent"],
            old,
            "another session"
        );
        // The writer and the recipients.
        let assign = serde_json::json!({ "type": "task.assigned", "data": { "agent": old } });
        let e = canon(old, assign);
        assert_eq!(
            (e["actor"]["id"].clone(), e["data"]["agent"].clone()),
            (new.into(), new.into())
        );
        let role = serde_json::json!({ "type": "agent.role", "data": {
            "agent": "agent:h/s/w", "level": "implementer", "lead": old } });
        assert_eq!(canon("agent:h/s/w", role)["data"]["lead"], new);
        // PR evidence keeps its writer: another pane that took the freed old name in herdr does
        // not write it as the renamed agent.
        let verdict = serde_json::json!({ "type": "review.verdict", "data": {
            "repo": "o/r", "pr": 1, "sha": "abc1234", "verdict": "ready" } });
        assert_eq!(canon(old, verdict)["actor"]["id"], old);
        let dep = serde_json::json!({ "type": "task.dep.added", "data": { "on": "task:p/x" } });
        assert_eq!(
            canon(new, dep)["data"]["on"],
            "task:p/x",
            "no alias, no rewrite"
        );
    }

    /// #1627: an agent's scratch can be under a name it was renamed from, unless that name is
    /// held again.
    #[test]
    fn scratch_names_are_the_agents_own_and_its_free_old_ones() {
        let mut s = State::default();
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        s.renamed.insert(old.into(), new.into());
        s.renamed.insert("agent:h/s/x".into(), "agent:h/s/y".into());
        assert_eq!(s.scratch_names(new).collect::<Vec<_>>(), [new, old]);
        s.agents.insert_away(old.into(), Utc::now());
        assert_eq!(s.scratch_names(new).count(), 2, "away holds no name");
    }

    /// #1634: another agent may not be renamed onto a running agent's scratch name; the agent
    /// itself may go back to it.
    #[test]
    fn a_rename_onto_a_running_agents_scratch_name_is_refused() {
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&up_in(old, "w1:p1"));
        s.apply(&up_in("agent:h/s/other", "w2:p1"));
        s.apply(&rename_by(old, old, new, "w1:p1"));
        let why = s.rename_problem("agent:h/s/other", old, "w2:p1", Utc::now());
        assert!(why.is_some_and(|w| w.contains("scratch dir")));
        assert_eq!(s.rename_problem(new, old, "w1:p1", Utc::now()), None);
    }

    #[test]
    fn a_new_holder_of_a_renamed_id_ends_the_alias() {
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&up_in(old, "w1:p1"));
        s.apply(&rename_by(old, old, new, "w1:p1"));
        // A new agent under the old name, in another pane: the hub leaves it alone.
        let mut e = from(
            "host:h",
            known(serde_json::json!({ "type": "agent.up", "data": {
            "agent": old, "host": "h", "state": "idle", "pane": "w2:p1" } })),
        );
        s.canonical(&mut e);
        s.apply(&e.into_event());
        assert!(s.agents.contains_key(old) && s.agents.contains_key(new));
        assert!(s.renamed.is_empty(), "{:?}", s.renamed);

        // A task created again under its old slug is a new task, not the renamed one.
        let created = |t: &str| {
            from(
                old,
                known(serde_json::json!({ "type": "task.created", "data": { "title": t } })),
            )
            .task("task:p/7")
        };
        s.apply(&created("seven").into_event());
        s.apply(
            &from(
                old,
                Known::TaskRenamed(crate::event::TaskRenamed {
                    to: Some("task:p/renamed".into()),
                    title: None,
                }),
            )
            .task("task:p/7")
            .into_event(),
        );
        let mut again = created("again");
        s.canonical(&mut again);
        assert_eq!(again.task.as_deref(), Some("task:p/7"));
        s.apply(&again.into_event());
        assert_eq!(s.tasks["task:p/7"].title, "again");
        assert_eq!(s.tasks["task:p/renamed"].title, "seven");
        assert!(s.renamed.is_empty(), "{:?}", s.renamed);
    }

    #[test]
    fn an_alias_is_dropped_once_its_agent_is_gone_for_good() {
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&up_in(old, "w1:p1"));
        s.apply(&rename_by(old, old, new, "w1:p1"));
        let down = from(
            "host:h",
            known(serde_json::json!({ "type": "agent.down", "data": { "agent": new } })),
        )
        .into_event();
        s.apply(&down);
        s.apply(&up_in("agent:h/s/later", "w3:p1"));
        assert!(s.renamed.contains_key(old), "kept while it is away");
        let mut later = up_in("agent:h/s/later2", "w4:p1");
        later.ts += chrono::Duration::hours(25);
        s.apply(&later);
        assert!(s.renamed.is_empty(), "{:?}", s.renamed);
    }

    #[test]
    fn a_log_with_no_rename_folds_as_before_and_an_older_state_still_loads() {
        let mut s = State::default();
        s.apply(&up_in("agent:h/s/a", "w1:p1"));
        let assign = known(
            serde_json::json!({ "type": "task.assigned", "data": { "agent": "agent:h/s/a" } }),
        );
        s.apply(&from("agent:h/s/a", assign).task("task:p/1").into_event());
        // The adopt rule folds as it did: it moves the role only.
        s.apply(
            &from(
                "agent:h/s/a",
                Known::AgentRenamed(AgentRenamed {
                    agent: "agent:h/s/b".into(),
                    pane: "w1:p1".into(),
                    from: Some("agent:h/s/a".into()),
                    rule: "adopt".into(),
                    prev: None,
                }),
            )
            .into_event(),
        );
        assert!(s.agents.contains_key("agent:h/s/a") && s.renamed.is_empty());
        let mut v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["renamed"], serde_json::json!({}));
        v.as_object_mut().unwrap().remove("renamed");
        let mut old: State = serde_json::from_value(v).unwrap();
        old.read_starts();
        assert_eq!(old, s);
    }

    #[test]
    fn a_rename_of_an_id_nothing_names_round_trips_the_whole_state() {
        let mut s = State::default();
        s.apply(&up_in("agent:h/s/a", "w1:p1"));
        let assign = known(
            serde_json::json!({ "type": "task.assigned", "data": { "agent": "agent:h/s/a" } }),
        );
        s.apply(&from("agent:h/s/a", assign).task("task:p/1").into_event());
        // What the wire shape drops: an away agent's last session, an idle stamp.
        s.apply(&up_in("agent:h/s/gone", "w2:p1"));
        let down = known(
            serde_json::json!({ "type": "agent.down", "data": { "agent": "agent:h/s/gone" } }),
        );
        s.apply(&from("host:h", down).into_event());
        let ended = s.agents.last_session("agent:h/s/gone").map(str::to_string);
        assert!(ended.as_deref().is_some_and(|e| !e.is_empty()));
        let mut stamp = Episode::default();
        stamp.unmanaged = Some(Utc::now());
        s.idle.insert("agent:h/s/a".into(), stamp.clone());
        let mut t = s.clone();
        t.rename("agent:h/s/nobody", "agent:h/s/x").unwrap();
        t.renamed.clear();
        assert_eq!(t, s);
        // Renamed for real: the stamp moves, the away agent's last session stays.
        t.rename("agent:h/s/a", "agent:h/s/b").unwrap();
        assert_eq!(t.idle.get("agent:h/s/b"), Some(&stamp));
        assert!(!t.idle.contains_key("agent:h/s/a"));
        assert_eq!(
            t.agents.last_session("agent:h/s/gone").map(str::to_string),
            ended
        );
    }

    #[test]
    fn a_replica_folds_its_hosts_own_late_report_under_the_new_id_too() {
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&up_in(old, "w1:p1"));
        let session = s.agents.get(old).unwrap().session.clone();
        s.apply(&rename_by(old, old, new, "w1:p1"));
        // The host's own copy, which the hub's rewrite never replaces in its replica.
        let state = known(serde_json::json!({ "type": "agent.state", "data": {
            "agent": old, "state": "working", "session": session } }));
        s.apply(&from("host:h", state).into_event());
        assert_eq!(s.agents.get(new).unwrap().state, AgentState::Working);
        assert!(!s.agents.contains_key(old));
    }

    #[test]
    fn a_task_rename_keeps_its_owner_history_and_blockers_and_the_old_slug_resolves() {
        let (owner, stranger) = ("agent:h/s/a", "agent:h/s/b");
        let mut s = State::default();
        s.apply(&up_in(owner, "w1:p1"));
        s.apply(&up_in(stranger, "w2:p1"));
        let created =
            known(serde_json::json!({ "type": "task.created", "data": { "title": "old-1" } }));
        s.apply(&from(owner, created).task("task:p/7").into_event());
        let assign =
            known(serde_json::json!({ "type": "task.assigned", "data": { "agent": owner } }));
        s.apply(&from(owner, assign).task("task:p/7").into_event());
        let block =
            known(serde_json::json!({ "type": "blocker.raised", "data": { "what": "creds" } }));
        s.apply(&from(owner, block).task("task:p/7").into_event());
        let other = known(serde_json::json!({ "type": "task.created", "data": { "title": "o" } }));
        s.apply(&from(stranger, other).task("task:p/other").into_event());
        let dep =
            known(serde_json::json!({ "type": "task.dep.added", "data": { "on": "task:p/7" } }));
        s.apply(&from(stranger, dep).task("task:p/other").into_event());
        let rename = |by: &str, to: &str| {
            from(
                by,
                Known::TaskRenamed(crate::event::TaskRenamed {
                    to: Some(to.into()),
                    title: Some("the renamed task".into()),
                }),
            )
            .task("task:p/7")
            .into_event()
        };
        // No host has said it follows renames: a replica on an older binary would keep the
        // task under its old slug, so even the owner's rename is refused.
        let why = s.refuses_task_rename(&rename(owner, "task:p/x")).unwrap();
        assert!(why.contains("no host follows renames"), "{why}");
        s.follows_renames("h");
        // Another host that reported lately and has not said so holds it back too.
        let mut older = s.hosts["h"].clone();
        older.renames = false;
        s.hosts.insert("h2".into(), older);
        let why = s.refuses_task_rename(&rename(owner, "task:p/x")).unwrap();
        assert!(why.contains("host h2 does not follow renames"), "{why}");
        // Silent for over a week, it does not.
        s.hosts.get_mut("h2").unwrap().ts = Utc::now() - chrono::Duration::days(8);
        assert_eq!(s.refuses_task_rename(&rename(owner, "task:p/x")), None);
        // A rename dated 8 days ahead does not push the recent host out of the window (#757).
        let mut ahead = rename(owner, "task:p/x");
        ahead.ts = Utc::now() + chrono::Duration::days(8);
        s.hosts.get_mut("h2").unwrap().ts = Utc::now();
        let why = s.refuses_task_rename(&ahead).unwrap();
        assert!(why.contains("host h2 does not follow renames"), "{why}");
        s.hosts.get_mut("h2").unwrap().ts = Utc::now() - chrono::Duration::days(8);
        let why = s
            .refuses_task_rename(&rename(stranger, "task:p/x"))
            .unwrap();
        assert!(why.contains("may not rename"), "{why}");
        // The same slug changes nothing (#759); with a title it is a retitle.
        let same = |title: Option<&str>| {
            from(
                owner,
                Known::TaskRenamed(crate::event::TaskRenamed {
                    to: Some("task:p/7".into()),
                    title: title.map(str::to_string),
                }),
            )
            .task("task:p/7")
            .into_event()
        };
        let why = s.refuses_task_rename(&same(None)).unwrap();
        assert!(why.contains("nothing changed"), "{why}");
        assert_eq!(s.refuses_task_rename(&same(Some("t"))), None);
        let taken = s
            .refuses_task_rename(&rename(owner, "task:p/other"))
            .unwrap();
        assert!(taken.contains("already exists"), "{taken}");
        assert!(s.refuses_task_rename(&rename(owner, "task:q/x")).is_some());
        assert!(
            s.refuses_task_rename(&rename(owner, "task:p/a:b"))
                .is_some()
        );

        let was = s.tasks["task:p/7"].clone();
        s.apply(&rename(owner, "task:p/renamed"));
        assert!(!s.tasks.contains_key("task:p/7"));
        let t = &s.tasks["task:p/renamed"];
        assert_eq!(t.title, "the renamed task");
        assert_eq!(
            (t.phase.clone(), t.since),
            (was.phase, was.since),
            "its history"
        );
        assert_eq!(s.owner_of("task:p/renamed"), Some(owner));
        assert!(
            s.blockers
                .values()
                .all(|b| b.task.as_deref() == Some("task:p/renamed"))
        );
        assert!(
            s.tasks["task:p/other"]
                .blocked_by
                .contains("task:p/renamed")
        );
        assert_eq!(
            s.renamed_to("task:p/7").map(String::as_str),
            Some("task:p/renamed")
        );
        // A later dep that names the old slug names the task under its new one.
        let dep = |on: &str| {
            known(serde_json::json!({ "type": "task.dep.removed", "data": { "on": on } }))
        };
        let mut e = from(stranger, dep("task:p/7")).task("task:p/other");
        s.canonical(&mut e);
        assert_eq!(e.body, dep("task:p/renamed"));
    }
}
