//! What disk sweeps kept, as the reducer holds it: the newest record of each host and path, for
//! `SWEEP_KEPT_HOURS` and `SWEEP_KEPT_CAP` paths a host.

use std::collections::HashMap;

use super::*;

/// How many kept paths the state holds for one host; the longest unreported fall off first. A
/// host's cap is its own, so a busy host pushes out no other's. The log keeps all.
pub const SWEEP_KEPT_CAP: usize = 500;

/// A path its host has not reported for this long is dropped, at that host's next report. The
/// board shows a path for as long (`web/src/kept.ts`).
pub const SWEEP_KEPT_HOURS: i64 = 48;

/// One item a host's sweep kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct KeptItem {
    pub at: DateTime<Utc>,
    /// When the oldest record this one replaced was written; absent on a path reported once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<DateTime<Utc>>,
    pub host: String,
    pub path: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regenerable: Option<u64>,
}

/// Who last had each tree and the newest goal of each agent, worked out once for all the kept
/// paths: `GET /kept` answers under the hub's lock.
pub(crate) struct HadTrees<'a> {
    /// By `worktree_key`: since when, and who.
    agents: HashMap<String, (DateTime<Utc>, &'a str)>,
    /// By the agent's name now: the task's `since`, the goal and its words.
    goals: HashMap<&'a str, (DateTime<Utc>, &'a str, &'a str)>,
}

impl<'a> HadTrees<'a> {
    pub(crate) fn of(state: &'a State) -> Self {
        let mut agents: HashMap<String, (DateTime<Utc>, &str)> = HashMap::new();
        let mut had = |key: String, since: DateTime<Utc>, agent: &'a str| {
            let last = agents.entry(key).or_insert((since, agent));
            if since >= last.0 {
                *last = (since, agent);
            }
        };
        for s in state.spawns.values() {
            for tree in s.trees() {
                let key = crate::state::worktree_key(&s.request.host, tree);
                had(key, s.since, &s.request.agent);
            }
        }
        for (id, a) in &state.agents {
            if let Some((key, _)) = crate::state::worktree_of(state, a) {
                // When its session began: `since` moves with every change of state.
                let began = (!a.life.is_empty()).then(|| State::ulid_ts(&a.life));
                had(key.clone(), began.unwrap_or(a.since), id);
            }
        }
        let mut goals: HashMap<&str, (DateTime<Utc>, &str, &str)> = HashMap::new();
        for t in state.tasks.values() {
            let (Some(owner), Some(under)) = (t.owner_or_last_owner(), t.goal.as_ref()) else {
                continue;
            };
            let Some(goal) = state.goals.get(&under.goal) else {
                continue;
            };
            let newest = (t.since, under.goal.as_str(), goal.words.text.as_str());
            let last = goals.entry(state.current(owner)).or_insert(newest);
            if t.since >= last.0 {
                *last = newest;
            }
        }
        Self { agents, goals }
    }

    /// The agent that last had the tree at `path` on `host`, by the id it had then: the latest
    /// of the spawns into it and of the agents the hub still holds in that folder. `None`: no
    /// record.
    pub(crate) fn last_in_tree(&self, host: &str, path: &str) -> Option<&'a str> {
        let key = crate::state::worktree_key(host, path);
        self.agents.get(&key).map(|(_, agent)| *agent)
    }

    /// The goal of the newest task `agent` holds or held, of those that are under one.
    pub(crate) fn last_goal_of(&self, agent: &str) -> Option<(&'a str, &'a str)> {
        self.goals.get(agent).map(|(_, id, text)| (*id, *text))
    }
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
                // Age is counted by the reporting host's own records and clock only.
                let stale = e.ts - chrono::Duration::hours(SWEEP_KEPT_HOURS);
                let mut first: Option<DateTime<Utc>> = None;
                self.sweep_kept.retain(|k| {
                    if k.host != d.host {
                        return true;
                    }
                    let same = k.path == d.path;
                    if same && k.at >= stale {
                        let since = k.first.unwrap_or(k.at);
                        first = Some(first.map_or(since, |f| f.min(since)));
                    }
                    !same && k.at >= stale
                });
                self.sweep_kept.push(KeptItem {
                    at: e.ts,
                    first,
                    host: d.host.clone(),
                    path: d.path.clone(),
                    reason: d.reason.clone(),
                    bytes: d.bytes,
                    regenerable: d.regenerable,
                });
                let held = self.sweep_kept.iter().filter(|k| k.host == d.host);
                let mut over = held.count().saturating_sub(SWEEP_KEPT_CAP);
                self.sweep_kept.retain(|k| {
                    let drop = over > 0 && k.host == d.host;
                    over -= usize::from(drop);
                    !drop
                });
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

    fn at(path: &str, host: &str, hours: i64) -> Event {
        let mut e = kept(&format!("host:{host}"), host, path);
        e.ts = DateTime::UNIX_EPOCH + chrono::Duration::hours(hours);
        e
    }

    #[test]
    fn a_path_is_one_record_that_remembers_when_it_was_first_kept() {
        let mut s = State::default();
        for hours in [0, 25, 50] {
            s.apply(&at("/a", "h", hours));
        }
        s.apply(&at("/a", "other", 50));
        assert_eq!(s.sweep_kept.len(), 2);
        let hours = |h| DateTime::UNIX_EPOCH + chrono::Duration::hours(h);
        assert_eq!(s.sweep_kept[0].first, Some(hours(0)));
        assert_eq!(s.sweep_kept[0].at, hours(50));
        assert_eq!(s.sweep_kept[1].first, None);
        // Reported again only after the path was gone from the list: the count starts over.
        s.apply(&at("/a", "h", 99));
        assert_eq!(s.sweep_kept.last().unwrap().first, None);
    }

    #[test]
    fn a_hosts_report_drops_its_own_stale_paths_and_its_own_overflow_only() {
        let mut s = State::default();
        s.apply(&at("/quiet", "quiet", 0));
        s.apply(&at("/old", "busy", 0));
        s.apply(&at("/new", "busy", 49));
        let paths = |s: &State| {
            s.sweep_kept
                .iter()
                .map(|k| k.path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(&s), ["/quiet", "/new"]);
        for i in 0..SWEEP_KEPT_CAP {
            s.apply(&at(&format!("/t{i}"), "busy", 50));
        }
        assert_eq!(s.sweep_kept.len(), SWEEP_KEPT_CAP + 1);
        assert_eq!(s.sweep_kept[0].path, "/quiet");
        assert_eq!(s.sweep_kept[1].path, "/t0");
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
