//! An agent's presence as one value: up in a session, or away; absent is never seen or
//! forgotten. `next` is the transition table and `Agents::apply` its only writer (#502).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::event::AgentState;
use crate::state::{Agent, State, Usage};

/// `idle` and `done`: the agent stands, whichever word its program says.
pub(crate) fn at_rest(state: AgentState) -> bool {
    matches!(state, AgentState::Idle | AgentState::Done)
}

/// Whether a change from `old` to `new` begins a new stretch. `idle` and `done` are one rest
/// (#2838, #2858): a change between them keeps the start, what was told of it and its ladder.
pub(crate) fn new_stretch(old: AgentState, new: AgentState) -> bool {
    old != new && !(at_rest(old) && at_rest(new))
}

/// Since when `old` rests or does what it does, once it is seen in `state` at `at`.
fn since_after(old: &Agent, state: AgentState, at: DateTime<Utc>) -> DateTime<Utc> {
    if new_stretch(old.state, state) {
        at
    } else {
        old.since
    }
}

/// How long an agent is down before it counts as gone: until then it may be back (a herdr
/// restart, a pane at its shell).
const DOWN_FOR: chrono::Duration = crate::tree::DEAD_AFTER;

/// How long an away agent is remembered.
pub(crate) use crate::tree::AWAY_KEPT;

/// How long the record of a lost agent is kept (#2215): `AWAY_KEPT` for its return, then as
/// long again, in which the rules may take what it left (the disk floor its scratch folder,
/// which nothing takes once the agent is forgotten).
pub(crate) const LOST_KEPT: chrono::Duration = chrono::Duration::hours(2 * AWAY_KEPT.num_hours());

/// Where an agent's latest incarnation is in its life, judged against its latest spawn:
/// derived here and only here; callers match on it instead of re-deriving (#502, #534).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Life {
    /// Nothing remembers it, or its spawn answered ok and it is still booting.
    Unknown,
    /// Not up, and the latest spawn under its id still claims: nobody answered it yet.
    Requested {
        at: DateTime<Utc>,
    },
    Up,
    /// Up, with a retire asked of this life and not answered yet. A re-up of a newer life
    /// supersedes the retire (it never kills an agent proved alive after the ask), so it reads
    /// `Up` again.
    Retiring,
    /// The log knows it ended at `since` — its down, its spawn's failed answer, a boot that
    /// never came up or a request nobody answered — under `DOWN_FOR` ago; it may still return.
    Down {
        since: DateTime<Utc>,
    },
    /// The same for `DOWN_FOR` or longer.
    Gone {
        since: DateTime<Utc>,
    },
    /// A retire newer than its latest spawn removed it.
    Retired,
}

impl State {
    /// Where `agent`'s latest incarnation stands at `now`: the one place liveness is derived;
    /// callers match on it (#502, #534). Up, down, booting and claimed are `tree::tree_of`'s
    /// reading, so a tree and its owner never disagree; a retire is the one fact added here.
    pub fn life(&self, agent: &str, now: DateTime<Utc>) -> Life {
        use crate::tree::Tree;
        if let Some(a) = self.agents.get(agent) {
            let asked = self.retires.values().any(|r| {
                r.request.agent == agent && r.open() && !r.newer_life(Some(a.life.as_str()))
            });
            return if asked { Life::Retiring } else { Life::Up };
        }
        let spawn = crate::state::find_spawn(self, agent);
        let tree = crate::tree::tree_of(self, &[agent.to_string()], now);
        if let (Tree::Claimed { .. }, Some(sp)) = (&tree, spawn) {
            return Life::Requested { at: sp.since };
        }
        let retired = self.retires.values().any(|r| {
            r.request.agent == agent && r.removed() && spawn.is_none_or(|sp| r.since >= sp.since)
        });
        if retired {
            return Life::Retired;
        }
        match tree {
            Tree::Dead { since } if now - since >= DOWN_FOR => Life::Gone { since },
            Tree::Dead { since } => Life::Down { since },
            _ => Life::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// One per agent in a map, moved rarely: boxing `Up` would cost more reading than it saves.
#[allow(clippy::large_enum_variant)]
pub enum Presence {
    Up(Agent),
    Away {
        since: DateTime<Utc>,
        went: Went,
        /// The session that ended: an older `agent.up` is refused. Empty when unknown.
        last_session: String,
    },
    /// Only read from an older hub's `/state` (before #513): left its pane, never seen up. The
    /// fold never makes it.
    LeftUnseen {
        at: DateTime<Utc>,
    },
}

/// How an agent that is not up went.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Went {
    /// Closed, or ended in any way not named below.
    Closed,
    /// It left its pane, which stayed, and may return: its spawn record is kept. The fold writes
    /// `since` here; an older hub's `/state` may hold a later time.
    Left(DateTime<Utc>),
    /// No close was proved (`gone from herdr`): its multiplexer went, or a listing missed it.
    /// What a return needs is kept for `AWAY_KEPT`.
    Lost,
}

#[derive(Debug)]
pub enum Move<'a> {
    /// `session` is the id of the `agent.up`.
    Up {
        host: &'a str,
        kind: Option<&'a str>,
        pane: Option<&'a str>,
        state: AgentState,
        session: &'a str,
        at: DateTime<Utc>,
    },
    /// `agent.state` and `agent.seen`.
    Run {
        session: Option<&'a str>,
        state: AgentState,
        /// Its screen says its own background shell runs (#853); every move restates it.
        bg_job: bool,
        at: DateTime<Utc>,
    },
    Usage {
        session: Option<&'a str>,
        usage: Usage,
    },
    Down {
        session: Option<&'a str>,
        went: Went,
        at: DateTime<Utc>,
    },
    /// Something ends the wait for a lost agent: a retire that removed it, a successful spawn
    /// under its name, a handoff that replaced it. (Up again is `Up`.)
    Settle,
    Expire {
        now: DateTime<Utc>,
    },
}

/// Whether an event naming `session` is about the session `a` is up in: one that names none (an
/// older writer) is (#455).
fn same(a: &Agent, session: Option<&str>) -> bool {
    session.is_none_or(|s| s == a.session)
}

/// Whether `session` was opened before `last`. Ids are ULIDs (either case) from the one host
/// that opens an agent's sessions, issued in order (`event::new_id`). An id that is no ULID is
/// never older.
pub(crate) fn older(session: &str, last: &str) -> bool {
    let id = ulid::Ulid::from_string;
    matches!((id(session), id(last)), (Ok(s), Ok(l)) if s < l)
}

/// The transition table: `None` refuses the move, `Some(None)` forgets the agent.
pub fn next(now: Option<&Presence>, m: &Move) -> Option<Option<Presence>> {
    use Presence::{Away, Up};
    Some(match (now, m) {
        (
            now,
            Move::Up {
                host,
                kind,
                pane,
                state,
                session,
                at,
            },
        ) => {
            let (old, last) = match now {
                Some(Up(a)) => (Some(a), a.session.as_str()),
                Some(Away { last_session, .. }) => (None, last_session.as_str()),
                _ => (None, ""),
            };
            if older(session, last) {
                return None;
            }
            // A re-up (host or herdr restart) keeps what the entry already knows.
            let working = *state == AgentState::Working;
            // One life: the same program in the same pane. A retire is asked of a life (#507).
            let life = old
                .filter(|a| {
                    a.pane.as_deref() == *pane && (kind.is_none() || a.kind.as_deref() == *kind)
                })
                .map_or_else(|| session.to_string(), |a| a.life.clone());
            Some(Up(Agent {
                bg_job: false,
                life,
                host: host.to_string(),
                kind: kind
                    .map(str::to_string)
                    .or_else(|| old.and_then(|a| a.kind.clone())),
                pane: pane.map(str::to_string),
                state: *state,
                since: old.map_or(*at, |a| since_after(a, *state, *at)),
                worked: working
                    .then_some(*at)
                    .or_else(|| old.and_then(|a| a.worked)),
                finished: (!working)
                    .then(|| {
                        (*state == AgentState::Done)
                            .then_some(*at)
                            .or_else(|| old.and_then(|a| a.finished))
                    })
                    .flatten(),
                usage: old.and_then(|a| a.usage.clone()),
                session: session.to_string(),
            }))
        }
        (
            Some(Up(a)),
            Move::Run {
                session,
                state,
                bg_job,
                at,
            },
        ) if same(a, *session) => {
            let mut a = a.clone();
            a.bg_job = *bg_job;
            match state {
                AgentState::Working => {
                    a.worked = Some(*at);
                    a.finished = None;
                }
                AgentState::Done => a.finished = Some(*at),
                _ => {}
            }
            a.since = since_after(&a, *state, *at);
            a.state = *state;
            Some(Up(a))
        }
        (Some(Up(a)), Move::Usage { session, usage }) if same(a, *session) => Some(Up(Agent {
            usage: Some(usage.clone()),
            ..a.clone()
        })),
        (Some(Up(a)), Move::Down { session, went, at }) if same(a, *session) => Some(Away {
            since: *at,
            went: *went,
            last_session: a.session.clone(),
        }),
        (
            Some(Away {
                since,
                went: Went::Lost,
                last_session,
            }),
            Move::Settle,
        ) => Some(Away {
            since: *since,
            went: Went::Closed,
            last_session: last_session.clone(),
        }),
        (
            Some(Away {
                since,
                went: Went::Lost,
                ..
            }),
            Move::Expire { now },
        ) if *now - *since > LOST_KEPT => None,
        (
            Some(Away {
                since: at, went, ..
            }),
            Move::Expire { now },
        ) if *went != Went::Lost && *now - *at > AWAY_KEPT => None,
        (Some(Presence::LeftUnseen { at }), Move::Expire { now }) if *now - *at > AWAY_KEPT => None,
        _ => return None,
    })
}

/// Every agent's presence. The map-like readers see the agents that are up; `away_since` and
/// `returning` read the others.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "Wire", into = "Wire")]
pub struct Agents(BTreeMap<String, Presence>);

// What `/state` shows: three maps, as before presence was one value.
#[derive(Default, Serialize, Deserialize, JsonSchema)]
pub struct Wire {
    agents: BTreeMap<String, Agent>,
    /// When each agent that is not up went down (`agent.down`), kept 24 h: a tell to it goes to
    /// the coordinator `GONE_AFTER` later, never on a listing flap.
    #[serde(default)]
    gone: BTreeMap<String, DateTime<Utc>>,
    /// When each agent last left its pane without the pane closing (`agent.down` "agent left the
    /// pane"): it is about to come back, so its spawn record outlives the usual 24 h meanwhile.
    #[serde(default)]
    left_pane: BTreeMap<String, DateTime<Utc>>,
    /// Of `gone`, those no close was proved of (`agent.down` "gone from herdr"), until something
    /// ends the wait for them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    lost: BTreeSet<String>,
}

impl From<Wire> for Agents {
    fn from(w: Wire) -> Self {
        let mut map = BTreeMap::new();
        for (id, since) in w.gone {
            let away = Presence::Away {
                since,
                went: match w.left_pane.get(&id) {
                    _ if w.lost.contains(&id) => Went::Lost,
                    Some(at) => Went::Left(*at),
                    None => Went::Closed,
                },
                // An older `/state` names no ended session: nothing is refused against it.
                last_session: String::new(),
            };
            map.insert(id, away);
        }
        for (id, at) in w.left_pane {
            map.entry(id).or_insert(Presence::LeftUnseen { at });
        }
        map.extend(w.agents.into_iter().map(|(id, a)| (id, Presence::Up(a))));
        Agents(map)
    }
}

impl From<Agents> for Wire {
    fn from(a: Agents) -> Self {
        let mut w = Wire::default();
        for (id, p) in a.0 {
            match p {
                Presence::Up(a) => {
                    w.agents.insert(id, a);
                }
                Presence::Away { since, went, .. } => {
                    match went {
                        Went::Left(at) => {
                            w.left_pane.insert(id.clone(), at);
                        }
                        Went::Lost => {
                            w.lost.insert(id.clone());
                        }
                        Went::Closed => {}
                    }
                    w.gone.insert(id, since);
                }
                Presence::LeftUnseen { at } => {
                    w.left_pane.insert(id, at);
                }
            }
        }
        w
    }
}

type Entry<'a> = (&'a String, &'a Presence);

/// The up agents, in id order.
pub type Iter<'a> = std::iter::FilterMap<
    std::collections::btree_map::Iter<'a, String, Presence>,
    fn(Entry<'a>) -> Option<(&'a String, &'a Agent)>,
>;

fn up<'a>((id, p): Entry<'a>) -> Option<(&'a String, &'a Agent)> {
    match p {
        Presence::Up(a) => Some((id, a)),
        Presence::Away { .. } | Presence::LeftUnseen { .. } => None,
    }
}

impl Agents {
    /// Whether `apply` would take the move, for a caller with work to do before it.
    pub(crate) fn allows(&self, id: &str, m: &Move) -> bool {
        next(self.0.get(id), m).is_some()
    }

    /// Moves, or changes nothing and says so.
    pub(crate) fn apply(&mut self, id: &str, m: Move) -> bool {
        match next(self.0.get(id), &m) {
            Some(Some(p)) => {
                self.0.insert(id.to_string(), p);
                true
            }
            Some(None) => {
                self.0.remove(id);
                true
            }
            None => false,
        }
    }

    pub(crate) fn expire(&mut self, now: DateTime<Utc>) {
        self.0
            .retain(|_, p| next(Some(p), &Move::Expire { now }) != Some(None));
    }

    pub(crate) fn retain_up(&mut self) {
        self.0.retain(|_, p| matches!(p, Presence::Up(_)));
    }

    pub fn get(&self, id: &str) -> Option<&Agent> {
        match self.0.get(id) {
            Some(Presence::Up(a)) => Some(a),
            _ => None,
        }
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    pub fn iter(&self) -> Iter<'_> {
        self.0.iter().filter_map(up)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.iter().map(|(id, _)| id)
    }

    pub fn values(&self) -> impl Iterator<Item = &Agent> {
        self.iter().map(|(_, a)| a)
    }

    pub fn len(&self) -> usize {
        self.iter().count()
    }

    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }

    /// When an agent that is not up went down.
    pub fn away_since(&self, id: &str) -> Option<DateTime<Utc>> {
        match self.0.get(id) {
            Some(Presence::Away { since, .. }) => Some(*since),
            _ => None,
        }
    }

    /// Whether the log still holds `id` at all: up, away or left.
    pub fn remembers(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    pub fn away_ids(&self) -> impl Iterator<Item = &String> {
        self.0
            .iter()
            .filter(|(_, p)| matches!(p, Presence::Away { .. }))
            .map(|(id, _)| id)
    }

    /// Every id the log remembers as not up: away, or left before it was ever seen.
    pub fn not_up_ids(&self) -> impl Iterator<Item = &String> {
        self.0
            .iter()
            .filter(|(_, p)| !matches!(p, Presence::Up(_)))
            .map(|(id, _)| id)
    }

    pub fn returning(&self, id: &str) -> bool {
        matches!(
            self.0.get(id),
            Some(
                Presence::Away {
                    went: Went::Left(_),
                    ..
                } | Presence::LeftUnseen { .. }
            )
        )
    }

    /// Whether the record of a lost agent is still kept at `now`: its spawn record stays too.
    pub(crate) fn lost_kept(&self, id: &str, now: DateTime<Utc>) -> bool {
        matches!(
            self.0.get(id),
            Some(Presence::Away {
                since,
                went: Went::Lost,
                ..
            }) if now - *since <= LOST_KEPT
        )
    }

    /// The log says how `id` ended, and it was not lost with its host or multiplexer.
    pub(crate) fn ended_otherwise(&self, id: &str) -> bool {
        matches!(
            self.0.get(id),
            Some(Presence::Away { went, .. }) if *went != Went::Lost
        ) || matches!(self.0.get(id), Some(Presence::LeftUnseen { .. }))
    }

    /// `remembers`, for a reader that takes the memory to mean the agent may return: a lost
    /// one past `AWAY_KEPT` will not, though its record is kept for the sweeps.
    pub(crate) fn may_be_remembered(&self, id: &str, now: DateTime<Utc>) -> bool {
        match self.0.get(id) {
            Some(Presence::Away {
                since,
                went: Went::Lost,
                ..
            }) => now - *since <= AWAY_KEPT,
            other => other.is_some(),
        }
    }

    /// Until when what a lost agent needs for its return is kept, if it is lost at `now`.
    pub fn lost_until(&self, id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self.0.get(id) {
            Some(Presence::Away {
                since,
                went: Went::Lost,
                ..
            }) => Some(*since + AWAY_KEPT).filter(|until| now < *until),
            _ => None,
        }
    }
}

impl std::ops::Index<&str> for Agents {
    type Output = Agent;
    fn index(&self, id: &str) -> &Agent {
        self.get(id).expect("agent is up")
    }
}

impl<'a> IntoIterator for &'a Agents {
    type Item = (&'a String, &'a Agent);
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl Agents {
    /// The session `agent` is up in, or was last in before its down.
    pub(crate) fn last_session(&self, agent: &str) -> Option<&str> {
        match self.0.get(agent)? {
            Presence::Up(a) => Some(&a.session),
            Presence::Away { last_session, .. } => Some(last_session),
            Presence::LeftUnseen { .. } => None,
        }
    }

    /// Every presence whole: `Wire` leaves an away agent's last session out.
    pub(crate) fn whole(&self) -> &BTreeMap<String, Presence> {
        &self.0
    }

    /// What `whole` gave, read back from the hub's saved state.
    pub(crate) fn from_whole(map: BTreeMap<String, Presence>) -> Self {
        Agents(map)
    }

    /// Nothing of `agent`, which is not up, is remembered.
    pub(crate) fn forget(&mut self, agent: &str) {
        self.0.remove(agent);
    }

    /// `rename` (#711): the presence of `from`, up or away, is `to`'s now.
    pub(crate) fn rename(&mut self, from: &str, to: &str) {
        if let Some(p) = self.0.remove(from) {
            self.0.insert(to.to_string(), p);
        }
    }
}

/// Fixtures only: the product writes through `apply`.
#[cfg(test)]
impl Agents {
    pub(crate) fn insert(&mut self, id: String, a: Agent) {
        self.0.insert(id, Presence::Up(a));
    }

    pub(crate) fn insert_away(&mut self, id: String, since: DateTime<Utc>) {
        self.0.insert(
            id,
            Presence::Away {
                since,
                went: Went::Closed,
                last_session: String::new(),
            },
        );
    }

    pub(crate) fn insert_lost(&mut self, id: String, since: DateTime<Utc>) {
        self.0.insert(
            id,
            Presence::Away {
                since,
                went: Went::Lost,
                last_session: String::new(),
            },
        );
    }

    pub(crate) fn get_mut(&mut self, id: &str) -> Option<&mut Agent> {
        match self.0.get_mut(id) {
            Some(Presence::Up(a)) => Some(a),
            _ => None,
        }
    }

    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut Agent> {
        self.0.values_mut().filter_map(|p| match p {
            Presence::Up(a) => Some(a),
            Presence::Away { .. } | Presence::LeftUnseen { .. } => None,
        })
    }

    pub(crate) fn remove(&mut self, id: &str) -> Option<Agent> {
        match self.0.remove(id) {
            Some(Presence::Up(a)) => Some(a),
            _ => None,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_000_000 + s, 0).unwrap()
    }

    fn agent() -> Agent {
        Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: None,
            pane: None,
            state: AgentState::Idle,
            since: t(0),
            worked: None,
            finished: None,
            session: String::new(),
            usage: None,
        }
    }

    fn spawn(since: DateTime<Utc>, result: Option<serde_json::Value>) -> crate::state::Spawn {
        serde_json::from_value(serde_json::json!({
            "request": {
                "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s",
                "repo": "r", "branch": "b", "profile": "p", "brief": "x", "why": "t"
            },
            "by": "human:x", "project": "p", "since": since, "result": result
        }))
        .unwrap()
    }

    fn retire(agent: &str, since: DateTime<Utc>) -> crate::state::Retire {
        crate::state::Retire::requested(
            crate::event::RetireRequested {
                agent: agent.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            },
            "agent:h/s/lead".into(),
            "default".into(),
            since,
            None,
        )
        .answered(crate::event::RetireOutcome::Retired)
    }

    #[test]
    fn life_is_one_answer_about_the_latest_incarnation() {
        let now = t(100_000);
        let a = "agent:h/s/a";
        let mut s = State::default();
        assert_eq!(s.life(a, now), Life::Unknown);
        s.agents
            .insert_away(a.into(), now - chrono::Duration::minutes(5));
        let since = now - chrono::Duration::minutes(5);
        assert_eq!(s.life(a, now), Life::Down { since });
        s.agents.insert_away(a.into(), now - DOWN_FOR);
        let since = now - DOWN_FOR;
        assert_eq!(s.life(a, now), Life::Gone { since });
        // A spawn requested under the id is a new incarnation being born, not a dead one.
        s.spawns
            .insert("sp".into(), spawn(now - chrono::Duration::minutes(5), None));
        assert_eq!(
            s.life(a, now),
            Life::Requested {
                at: now - chrono::Duration::minutes(5)
            }
        );
        s.agents.insert(a.into(), agent());
        assert_eq!(s.life(a, now), Life::Up);
    }

    #[test]
    fn an_open_retire_of_an_up_life_is_retiring_until_a_newer_life_or_an_answer() {
        let now = t(100_000);
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.agents.insert(a.into(), agent());
        let life = s.agents.get(a).unwrap().life.clone();
        let open = |life: Option<String>| {
            let mut r = retire(a, t(1));
            r = crate::state::Retire::requested(r.request, r.by, r.project, r.since, life);
            r
        };
        s.retires.insert("r".into(), open(Some(life.clone())));
        assert_eq!(s.life(a, now), Life::Retiring);
        // A re-up of a newer life is the proof of life: the retire no longer reads on it.
        s.retires.insert("r".into(), open(Some("older".into())));
        assert_eq!(s.life(a, now), Life::Up);
        // Answered: not retiring any more.
        s.retires.insert("r".into(), retire(a, t(1)));
        assert_eq!(s.life(a, now), Life::Up);
    }

    #[test]
    fn an_earlier_lifes_retire_is_not_a_new_requests_death() {
        let now = t(100_000);
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.retires.insert("r".into(), retire(a, t(1)));
        assert_eq!(s.life(a, now), Life::Retired);
        s.spawns
            .insert("sp".into(), spawn(now - chrono::Duration::minutes(5), None));
        assert_eq!(
            s.life(a, now),
            Life::Requested {
                at: now - chrono::Duration::minutes(5)
            }
        );
        // Answered and gone since: the old retire is older than this life and no longer says.
        s.spawns.insert(
            "sp".into(),
            spawn(t(50), Some(serde_json::json!({"agent": a, "ok": false}))),
        );
        assert_eq!(s.life(a, now), Life::Gone { since: t(50) });
    }

    #[test]
    fn an_older_open_request_is_no_shield_but_still_a_guard() {
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.spawns.insert("old".into(), spawn(t(1), None));
        let failed = serde_json::json!({ "agent": a, "ok": false });
        s.spawns.insert("new".into(), spawn(t(2), Some(failed)));
        // The latest spawn answered failed: the death is the answer, the older open
        // request does not shield it — but does still count as in use (#534).
        assert_eq!(s.life(a, t(3)), Life::Down { since: t(2) });
        assert!(crate::cache::in_use(&s, a));
    }

    #[test]
    fn a_down_of_an_older_life_is_not_this_lifes() {
        // The down before this spawn is the previous incarnation's (#502): a spawn
        // answered ok and still booting is not down, and a stale down must not retire it.
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.agents.insert_away(a.into(), t(10));
        let ok = serde_json::json!({ "agent": a, "ok": true });
        s.spawns.insert("sp".into(), spawn(t(20), Some(ok)));
        assert_eq!(s.life(a, t(21)), Life::Unknown);
    }

    #[test]
    fn a_boot_that_never_came_up_is_gone_at_the_boots_bound() {
        // Answered ok and no `agent.up` for `DOWN_FOR`: dead, as `tree::tree_of`'s
        // `BootTimeout` reads it, with an older life's down on record or none.
        let a = "agent:h/s/a";
        let ok = serde_json::json!({ "agent": a, "ok": true });
        let mut s = State::default();
        let mut sp = spawn(t(20), Some(ok));
        sp.set_answered_for_test(Some(t(30)));
        s.spawns.insert("sp".into(), sp);
        for _ in 0..2 {
            let just_before = t(30) + DOWN_FOR - chrono::Duration::seconds(1);
            assert_eq!(s.life(a, just_before), Life::Unknown);
            assert_eq!(s.life(a, t(30) + DOWN_FOR), Life::Gone { since: t(30) });
            s.agents.insert_away(a.into(), t(10));
        }
    }

    #[test]
    fn a_failed_answer_is_this_lifes_death() {
        // With no down of its own, the death the log knows is the failed answer,
        // counted from the answer — an older life's down does not start the clock.
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.agents.insert_away(a.into(), t(10));
        let mut sp = spawn(t(20), Some(serde_json::json!({ "agent": a, "ok": false })));
        sp.set_answered_for_test(Some(t(30)));
        s.spawns.insert("sp".into(), sp);
        let since = t(30);
        assert_eq!(s.life(a, t(10) + DOWN_FOR), Life::Down { since });
        assert_eq!(s.life(a, t(30) + DOWN_FOR), Life::Gone { since });
    }

    fn up(session: &str) -> Move<'_> {
        Move::Up {
            host: "h",
            kind: None,
            pane: None,
            state: AgentState::Idle,
            session,
            at: t(0),
        }
    }

    fn after(from: Option<&Presence>, m: Move) -> Option<Presence> {
        next(from, &m).expect("legal")
    }

    /// Every presence with every move, against the list of the legal ones.
    #[test]
    fn only_the_listed_moves_are_legal() {
        let is_up = after(None, up("B"));
        let away = after(
            is_up.as_ref(),
            Move::Down {
                session: None,
                went: Went::Closed,
                at: t(1),
            },
        );
        let left = after(
            is_up.as_ref(),
            Move::Down {
                session: None,
                went: Went::Left(t(1)),
                at: t(1),
            },
        );
        let lost = after(
            is_up.as_ref(),
            Move::Down {
                session: None,
                went: Went::Lost,
                at: t(1),
            },
        );
        let unseen = Some(Presence::LeftUnseen { at: t(1) });
        let states = [None, is_up, away, left, unseen, lost];
        let usage = Usage {
            rss_kb: None,
            cpu_pct: None,
            procs: None,
            cwd: None,
            ts: t(2),
            behind: None,
        };
        let moves = || {
            let mut all = Vec::new();
            for session in ["A", "B", "C"] {
                all.push((format!("up {session}"), up(session)));
            }
            for (name, session) in [("none", None), ("A", Some("A")), ("B", Some("B"))] {
                all.push((
                    format!("run {name}"),
                    Move::Run {
                        session,
                        state: AgentState::Working,
                        bg_job: false,
                        at: t(2),
                    },
                ));
                all.push((
                    format!("down {name}"),
                    Move::Down {
                        session,
                        went: Went::Left(t(2)),
                        at: t(2),
                    },
                ));
            }
            all.push((
                "usage".into(),
                Move::Usage {
                    session: None,
                    usage: usage.clone(),
                },
            ));
            all.push(("expire early".into(), Move::Expire { now: t(3) }));
            all.push(("expire late".into(), Move::Expire { now: t(90_000) }));
            all.push(("expire two days".into(), Move::Expire { now: t(180_000) }));
            all.push(("settle".into(), Move::Settle));
            all
        };
        let legal: &[&[&str]] = &[
            &["up A", "up B", "up C"],
            &[
                "up A",
                "up B",
                "up C",
                "run none",
                "down none",
                "run B",
                "down B",
                "usage",
            ],
            &["up A", "up B", "up C", "expire late", "expire two days"],
            &["up A", "up B", "up C", "expire late", "expire two days"],
            &["up A", "up B", "up C", "expire late", "expire two days"],
            &["up A", "up B", "up C", "expire two days", "settle"],
        ];
        assert_eq!(states.len(), legal.len());
        for (state, want) in states.iter().zip(legal) {
            let got: Vec<String> = moves()
                .into_iter()
                .filter(|(_, m)| next(state.as_ref(), m).is_some())
                .map(|(n, _)| n)
                .collect();
            assert_eq!(&got, want, "from {state:?}");
        }
    }

    #[test]
    fn a_rename_onto_a_lost_name_ends_its_wait() {
        let mut a = Agents::default();
        a.insert_lost("agent:h/s/a".into(), t(1));
        a.insert_away("agent:h/s/b".into(), t(1));
        assert!(a.lost_until("agent:h/s/a", t(2)).is_some());
        a.rename("agent:h/s/b", "agent:h/s/a");
        assert_eq!(a.lost_until("agent:h/s/a", t(2)), None);
    }

    #[test]
    fn a_lost_agent_is_read_back_from_state_and_an_older_state_has_none() {
        let older: Agents = serde_json::from_value(serde_json::json!({
            "agents": {}, "gone": { "agent:h/s/a": t(2) }
        }))
        .unwrap();
        assert_eq!(older.lost_until("agent:h/s/a", t(3)), None);
        let newer: Agents = serde_json::from_value(serde_json::json!({
            "agents": {}, "gone": { "agent:h/s/a": t(2) }, "lost": ["agent:h/s/a"]
        }))
        .unwrap();
        let back: Agents = serde_json::from_value(serde_json::to_value(&newer).unwrap()).unwrap();
        assert_eq!(back, newer);
        assert_eq!(back.lost_until("agent:h/s/a", t(3)), Some(t(2) + AWAY_KEPT));
        assert_eq!(back.lost_until("agent:h/s/a", t(2) + AWAY_KEPT), None);
    }

    #[test]
    fn an_older_up_is_refused_while_up_and_after_a_down() {
        let older = ulid::Ulid::from_parts(2_000, 1).to_string();
        let current = ulid::Ulid::from_parts(3_000, 1).to_string();
        let newer = ulid::Ulid::from_parts(4_000, 1).to_string();
        let is_up = after(None, up(&current));
        assert!(next(is_up.as_ref(), &up(&older)).is_none());
        assert!(next(is_up.as_ref(), &up(&newer)).is_some());
        let away = after(
            is_up.as_ref(),
            Move::Down {
                session: None,
                went: Went::Closed,
                at: t(1),
            },
        );
        assert!(next(away.as_ref(), &up(&older)).is_none());
        assert!(next(away.as_ref(), &up(&newer)).is_some());
    }

    #[test]
    fn session_order_reads_decoded_ulids_not_their_text() {
        let current = ulid::Ulid::from_parts(2_000, 2).to_string();
        let older_same_ms = ulid::Ulid::from_parts(2_000, 1).to_string().to_lowercase();
        let is_up = after(None, up(&current));
        assert!(next(is_up.as_ref(), &up(&older_same_ms)).is_none());
    }

    #[test]
    fn a_re_up_keeps_the_kind_and_the_usage() {
        let up = |kind, session| Move::Up {
            host: "h",
            kind,
            pane: None,
            state: AgentState::Idle,
            session,
            at: t(0),
        };
        let a = after(None, up(Some("claude"), "A"));
        let usage = Usage {
            rss_kb: None,
            cpu_pct: None,
            procs: None,
            cwd: Some("/w".into()),
            ts: t(1),
            behind: None,
        };
        let a = after(
            a.as_ref(),
            Move::Usage {
                session: None,
                usage,
            },
        );
        let Some(Presence::Up(a)) = after(a.as_ref(), up(None, "B")) else {
            panic!("up");
        };
        assert_eq!(a.kind.as_deref(), Some("claude"));
        assert_eq!(a.usage.and_then(|u| u.cwd).as_deref(), Some("/w"));
    }

    #[test]
    fn an_older_hubs_left_pane_reads_back_as_it_was() {
        // Before #513 a hub could hold a `left_pane` key with no `gone`, or a later time in it.
        let wire = serde_json::json!({
            "agents": {},
            "gone": { "agent:h/s/b": t(1), "agent:h/s/closed": t(4) },
            "left_pane": { "agent:h/s/a": t(2), "agent:h/s/b": t(3) },
        });
        let agents: Agents = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&agents).unwrap(), wire);
        assert!(agents.returning("agent:h/s/a") && agents.returning("agent:h/s/b"));
        assert_eq!(agents.away_since("agent:h/s/a"), None);
        assert_eq!(agents.away_since("agent:h/s/b"), Some(t(1)));
        // The usual case: its pane closed, so it is gone and not returning.
        assert_eq!(agents.away_since("agent:h/s/closed"), Some(t(4)));
        assert!(!agents.returning("agent:h/s/closed"));
    }

    #[test]
    fn a_re_up_keeps_the_stretch_and_the_last_work() {
        let a = after(None, up("A"));
        let a = after(
            a.as_ref(),
            Move::Run {
                session: None,
                state: AgentState::Working,
                bg_job: false,
                at: t(1),
            },
        );
        let Some(Presence::Up(a)) = after(
            a.as_ref(),
            Move::Up {
                host: "h",
                kind: None,
                pane: None,
                state: AgentState::Working,
                session: "B",
                at: t(9),
            },
        ) else {
            panic!("up");
        };
        assert_eq!(
            (a.since, a.worked, a.session.as_str()),
            (t(1), Some(t(9)), "B")
        );
    }

    /// #2838: `idle` and `done` are one rest, over a change and over a re-up; work ends it.
    #[test]
    fn idle_and_done_are_one_rest() {
        let up = |state, at| Move::Up {
            host: "h",
            kind: None,
            pane: None,
            state,
            session: "B",
            at: t(at),
        };
        let run = |state, at| Move::Run {
            session: None,
            state,
            bg_job: false,
            at: t(at),
        };
        let since = |moves: Vec<Move>| {
            let mut now = after(None, up(AgentState::Idle, 0));
            for m in moves {
                now = after(now.as_ref(), m);
            }
            let Some(Presence::Up(a)) = now else {
                panic!("up");
            };
            a.since
        };
        use AgentState::{Blocked, Done, Idle, Unknown, Working};
        assert_eq!(since(vec![run(Done, 1), run(Idle, 2)]), t(0));
        assert_eq!(since(vec![run(Done, 1), up(Idle, 2)]), t(0), "a re-up");
        for other in [Working, Blocked, Unknown] {
            assert_eq!(since(vec![run(other, 1), run(Done, 2)]), t(2), "{other:?}");
        }
    }
}
