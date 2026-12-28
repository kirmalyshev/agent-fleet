//! Where each agent stands on its way back after the multiplexer's server ended (#2215): one
//! state per agent and one table of moves. No I/O, no clock; `host/comeback.rs` keeps the list
//! on disk. Nothing here starts anything.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

/// How long a `Back` or `Left` entry stays when no new list takes its place.
const DONE_FOR: TimeDelta = TimeDelta::days(1);

/// How long an agent has to have been back before its failed starts are forgotten: one that
/// brings the server down each time is not started for ever.
const RAN_ENOUGH: TimeDelta = TimeDelta::minutes(30);

/// The starts an agent gets, one to a crash, without running for `RAN_ENOUGH` between: after
/// them it may be what brings the server down.
const MAX_STARTS: u32 = 3;

/// The longest a start is under way. Past it, or past a host's own start, it is looked at anew.
pub(crate) const STARTING_AT_MOST: TimeDelta = TimeDelta::minutes(5);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Raw", into = "Raw")]
pub(crate) enum State {
    /// To be brought back, not yet started.
    #[default]
    Wanted,
    Starting,
    /// Not started while this stands; looked at again.
    Held(String),
    /// Back, and no listing has named it yet (#2787): who is up is on disk from a listing only,
    /// so a crash before one takes it along as one still on its way.
    Unlisted,
    Back,
    /// Rightly not brought back.
    Left(String),
    /// Tried and not to be tried again.
    GivenUp(String),
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Raw {
    name: String,
    why: String,
    /// With `back`: `Unlisted`. An older build reads `back`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unlisted: bool,
}

impl From<Raw> for State {
    fn from(r: Raw) -> State {
        match r.name.as_str() {
            "wanted" => State::Wanted,
            "starting" => State::Starting,
            "held" => State::Held(r.why),
            "back" if r.unlisted => State::Unlisted,
            "back" => State::Back,
            "left" => State::Left(r.why),
            "given_up" => State::GivenUp(r.why),
            // A newer build's: held, not an unreadable file.
            other => State::Held(format!("unknown state {other:?}")),
        }
    }
}

impl From<State> for Raw {
    fn from(s: State) -> Raw {
        let unlisted = s == State::Unlisted;
        let (name, why) = match s {
            State::Wanted => ("wanted", String::new()),
            State::Starting => ("starting", String::new()),
            State::Held(why) => ("held", why),
            State::Unlisted | State::Back => ("back", String::new()),
            State::Left(why) => ("left", why),
            State::GivenUp(why) => ("given_up", why),
        };
        Raw {
            name: name.into(),
            why,
            unlisted,
        }
    }
}

/// The one table. `Back` and `Left` are ends: only a new list makes them anew. `Back` is
/// reached from `Unlisted` alone.
fn allowed(from: &State, to: &State) -> bool {
    use State::*;
    match from {
        Wanted => matches!(to, Starting | Held(_) | Unlisted | Left(_) | GivenUp(_)),
        Held(_) => matches!(to, Wanted | Held(_) | Unlisted | Left(_) | GivenUp(_)),
        Starting => matches!(to, Unlisted | Wanted | Held(_) | GivenUp(_) | Left(_)),
        GivenUp(_) => matches!(to, Unlisted | Left(_)),
        Unlisted => matches!(to, Back | Left(_)),
        Back | Left(_) => false,
    }
}

/// An open blocker as it stood, for its task's return.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Blocked {
    pub(crate) task: String,
    pub(crate) what: String,
    pub(crate) by: String,
    pub(crate) owner: Option<String>,
    pub(crate) until: Option<String>,
    pub(crate) wake_at: Option<DateTime<Utc>>,
}

/// What an agent held while it was up.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Holds {
    pub(crate) tasks: Vec<String>,
    /// By id.
    pub(crate) blockers: BTreeMap<String, Blocked>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Entry {
    pub(crate) state: State,
    /// When it took this state.
    pub(crate) since: DateTime<Utc>,
    /// Only grows; a move names the one it was made for.
    pub(crate) attempt: u32,
    /// Starts since it last ran for `RAN_ENOUGH`, save those that typed nothing.
    pub(crate) tries: u32,
    pub(crate) pane: String,
    pub(crate) holds: Holds,
    /// Booked lost at its shell: a person may have ended it.
    pub(crate) at_shell: bool,
    /// The last look could not tell whether it runs.
    pub(crate) unknown: bool,
    /// Its program's line was typed, or was about to be: it is not typed again in this list.
    pub(crate) typed: bool,
    /// A start that typed nothing is not tried again before this.
    pub(crate) not_before: Option<DateTime<Utc>>,
    /// It is back, and what it held was given back to it.
    pub(crate) gave: bool,
    /// Tasks and blockers of `holds` that are not written again: written, or refused by the hub.
    pub(crate) settled: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Made for an older attempt.
    Late,
    NotListed,
}

impl Entry {
    /// The one writer of `state`. A refused move changes nothing.
    pub(crate) fn to(
        &mut self,
        next: State,
        attempt: u32,
        now: DateTime<Utc>,
    ) -> Result<(), Refused> {
        if attempt != self.attempt {
            return Err(Refused::Late);
        }
        if !allowed(&self.state, &next) {
            return Err(Refused::NotListed);
        }
        // Counted on the way in: a start that takes the server down has no way out to count.
        if next == State::Starting {
            self.attempt += 1;
            self.tries += 1;
        }
        // Nothing was typed, so it was no start.
        if self.state == State::Starting && next != State::Starting && !self.typed {
            self.tries = self.tries.saturating_sub(1);
        }
        // Listed, it is back since it came back.
        let listed = self.state == State::Unlisted && next == State::Back;
        if self.state != next && !listed {
            self.since = now;
        }
        // A mark of the crash before says nothing of this life.
        if next == State::Unlisted {
            self.at_shell = false;
        }
        self.state = next;
        Ok(())
    }

    /// The tries, without a start still under way that has typed nothing.
    fn counted(&self) -> u32 {
        let untyped = self.state == State::Starting && !self.typed;
        self.tries.saturating_sub(u32::from(untyped))
    }

    /// Whether this is a start whose end nobody will say: too old, or begun by an earlier host.
    pub(crate) fn start_lost(&self, host_started: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        self.state == State::Starting
            && (self.since < host_started || now - self.since >= STARTING_AT_MOST)
    }

    /// Whether the entry has said all it will: `kept` is whether the fleet still holds the
    /// agent as up or lost.
    pub(crate) fn over(&self, kept: bool, now: DateTime<Utc>) -> bool {
        match self.state {
            State::Unlisted | State::Back | State::Left(_) => now - self.since >= DONE_FOR,
            _ => !kept,
        }
    }
}

/// The list after another server than the one it was made under: those up under the last one,
/// `up`, and those of `old` still on their way or given up, so that none is missing after a
/// second crash. A new server forgets neither a failed start nor a given up one.
pub(crate) fn anew(
    old: BTreeMap<String, Entry>,
    up: BTreeMap<String, (String, Holds)>,
    now: DateTime<Utc>,
) -> BTreeMap<String, Entry> {
    let mut list = BTreeMap::new();
    for (agent, (pane, holds)) in up {
        let was = old.get(&agent);
        let ran = was.is_some_and(|e| {
            matches!(e.state, State::Unlisted | State::Back) && now - e.since >= RAN_ENOUGH
        });
        let tries = was.filter(|_| !ran).map_or(0, Entry::counted);
        let entry = Entry {
            state: after_crash(was.map(|e| &e.state), tries),
            since: now,
            attempt: was.map_or(0, |e| e.attempt) + 1,
            tries,
            pane,
            holds,
            ..Entry::default()
        };
        list.insert(agent, entry);
    }
    for (agent, mut entry) in old {
        if list.contains_key(&agent) || matches!(entry.state, State::Back | State::Left(_)) {
            continue;
        }
        // Asked before the state changes: it says whether a start was under way.
        let tries = entry.counted();
        let state = after_crash(Some(&entry.state), tries);
        if entry.state != state {
            entry.since = now;
        }
        // What was of the last crash's list goes: each crash has its one start.
        let next = Entry {
            state,
            since: entry.since,
            attempt: entry.attempt + 1,
            tries,
            pane: entry.pane,
            holds: entry.holds,
            unknown: entry.unknown,
            ..Entry::default()
        };
        list.insert(agent, next);
    }
    list
}

/// The state an entry starts the list of another crash in.
fn after_crash(was: Option<&State>, tries: u32) -> State {
    match was {
        Some(given @ State::GivenUp(_)) => given.clone(),
        _ if tries >= MAX_STARTS => State::GivenUp(format!(
            "started {tries} times after a crash and never ran for {} minutes",
            RAN_ENOUGH.num_minutes()
        )),
        _ => State::Wanted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> [State; 7] {
        let why = || "why".to_string();
        [
            State::Wanted,
            State::Starting,
            State::Held(why()),
            State::Unlisted,
            State::Back,
            State::Left(why()),
            State::GivenUp(why()),
        ]
    }

    fn entry(state: State) -> Entry {
        Entry {
            state,
            attempt: 3,
            ..Entry::default()
        }
    }

    #[test]
    fn the_whole_table() {
        // Rows from, columns to, in `all`'s order.
        let table = [
            ".YYY.YY", // wanted
            "Y.YY.YY", // starting
            "Y.YY.YY", // held
            "....YY.", // unlisted
            ".......", // back
            ".......", // left
            "...Y.Y.", // given up
        ];
        for (from, row) in all().into_iter().zip(table) {
            for (to, may) in all().into_iter().zip(row.chars()) {
                let mut e = entry(from.clone());
                let got = e.to(to.clone(), 3, Utc::now());
                assert_eq!(got.is_ok(), may == 'Y', "{from:?} -> {to:?}");
                if got.is_err() {
                    assert_eq!((got, e), (Err(Refused::NotListed), entry(from.clone())));
                }
            }
        }
    }

    #[test]
    fn a_move_of_an_older_attempt_is_refused_and_tries_count_the_starts() {
        let now = Utc::now();
        let mut e = entry(State::Wanted);
        e.to(State::Starting, 3, now).unwrap();
        assert_eq!((e.attempt, e.tries), (4, 1));
        assert_eq!(e.to(State::Back, 3, now), Err(Refused::Late));
        assert_eq!(e.state, State::Starting);
        e.typed = true;
        e.to(State::Wanted, 4, now).unwrap();
        assert_eq!((e.attempt, e.tries), (4, 1));
    }

    #[test]
    fn one_not_up_at_the_next_crash_keeps_nothing_of_the_last_list_but_its_tries() {
        let now = Utc::now();
        let starting = |tries, typed| Entry {
            state: State::Starting,
            attempt: 1,
            tries,
            typed,
            gave: true,
            not_before: Some(now),
            settled: vec!["task:r/1".into()],
            ..Entry::default()
        };
        let next = |e: Entry| {
            let old = BTreeMap::from([("a".to_string(), e)]);
            anew(old, BTreeMap::new(), now)["a"].clone()
        };
        // Its line may be typed again: it is once to a crash.
        let e = next(starting(1, true));
        assert_eq!((&e.state, e.tries, e.attempt), (&State::Wanted, 1, 2));
        assert!(!e.typed && !e.gave && e.not_before.is_none() && e.settled.is_empty());
        // A start under way that typed nothing is no try.
        assert_eq!(next(starting(1, false)).tries, 0);
        assert!(matches!(next(starting(3, true)).state, State::GivenUp(_)));
    }

    #[test]
    fn a_start_that_typed_nothing_is_no_try() {
        let now = Utc::now();
        let up = || BTreeMap::from([("a".to_string(), Default::default())]);
        let mut list = anew(BTreeMap::new(), up(), now);
        let e = list.get_mut("a").unwrap();
        for _ in 0..3 {
            e.to(State::Starting, e.attempt, now).unwrap();
            e.to(State::Held("why".into()), e.attempt, now).unwrap();
            e.to(State::Wanted, e.attempt, now).unwrap();
        }
        assert_eq!(e.tries, 0);
        // Nor one the next crash found under way.
        e.to(State::Starting, e.attempt, now).unwrap();
        assert_eq!(anew(list, up(), now)["a"].tries, 0);
    }

    #[test]
    fn one_that_takes_the_server_down_after_it_is_back_counts_every_start() {
        let mut now = Utc::now();
        let up = || BTreeMap::from([("a".to_string(), Default::default())]);
        let mut list = anew(BTreeMap::new(), up(), now);
        for starts in 1..=3 {
            let e = list.get_mut("a").unwrap();
            let attempt = e.attempt;
            e.to(State::Starting, attempt, now).unwrap();
            e.typed = true;
            e.to(State::Unlisted, e.attempt, now).unwrap();
            now += TimeDelta::minutes(5);
            list = anew(list, up(), now);
            assert_eq!(list["a"].tries, starts);
        }
    }

    /// #2787: an older build reads `back`, and a file of an older build is of a listed one.
    #[test]
    fn unlisted_is_back_on_disk_with_a_mark_of_its_own() {
        let written = serde_json::to_value(State::Unlisted).unwrap();
        assert_eq!(
            written,
            serde_json::json!({ "name": "back", "why": "", "unlisted": true })
        );
        assert_eq!(
            serde_json::from_value::<State>(written).unwrap(),
            State::Unlisted
        );
        let older = serde_json::json!({ "name": "back", "why": "" });
        assert_eq!(serde_json::to_value(State::Back).unwrap(), older);
        assert_eq!(serde_json::from_value::<State>(older).unwrap(), State::Back);
    }

    #[test]
    fn being_listed_keeps_when_it_came_back_and_clears_no_count() {
        let then = Utc::now();
        let mut e = entry(State::Wanted);
        (e.tries, e.at_shell) = (2, true);
        e.to(State::Unlisted, 3, then).unwrap();
        assert!(!e.at_shell, "the mark was of the crash before");
        e.to(State::Back, 3, then + TimeDelta::minutes(9)).unwrap();
        assert_eq!((e.since, e.tries), (then, 2));
    }

    #[test]
    fn after_three_crashes_soon_after_its_start_it_is_given_up() {
        let mut now = Utc::now();
        let up = || BTreeMap::from([("a".to_string(), Default::default())]);
        let mut list = anew(BTreeMap::new(), up(), now);
        for _ in 0..3 {
            let e = list.get_mut("a").unwrap();
            assert_eq!(e.state, State::Wanted);
            e.to(State::Starting, e.attempt, now).unwrap();
            (e.typed, e.gave) = (true, true);
            e.to(State::Unlisted, e.attempt, now).unwrap();
            now += TimeDelta::minutes(5);
            list = anew(list, up(), now);
            assert!(!list["a"].typed && !list["a"].gave);
        }
        assert!(matches!(list["a"].state, State::GivenUp(_)));
    }

    #[test]
    fn a_start_nobody_will_end_is_found_and_an_entry_goes_when_it_is_over() {
        let now = Utc::now();
        let mut e = entry(State::Wanted);
        e.to(State::Starting, 3, now).unwrap();
        let before = now - TimeDelta::seconds(1);
        assert!(!e.start_lost(before, now));
        assert!(e.start_lost(now + TimeDelta::seconds(1), now));
        assert!(e.start_lost(before, now + STARTING_AT_MOST));

        for state in all() {
            let e = Entry {
                since: now,
                ..entry(state.clone())
            };
            let done = matches!(state, State::Unlisted | State::Back | State::Left(_));
            assert_eq!(e.over(false, now), !done, "{state:?}");
            assert_eq!(e.over(true, now + DONE_FOR), done, "{state:?}");
        }
    }

    #[test]
    fn after_a_second_crash_none_still_on_its_way_is_missing() {
        let then = Utc::now();
        let old: BTreeMap<String, Entry> = all()
            .into_iter()
            .enumerate()
            .map(|(i, state)| {
                let e = Entry {
                    since: then,
                    tries: 2,
                    at_shell: true,
                    typed: true,
                    ..entry(state)
                };
                (format!("a{i}"), e)
            })
            .collect();
        let list = anew(old.clone(), BTreeMap::new(), then);
        let got: Vec<_> = list
            .iter()
            .map(|(a, e)| (a.as_str(), e.state.clone(), e.attempt, e.tries, e.at_shell))
            .collect();
        let want = |a, state| (a, state, 4, 2, false);
        assert_eq!(
            got,
            [
                want("a0", State::Wanted),
                want("a1", State::Wanted),
                want("a2", State::Wanted),
                want("a3", State::Wanted),
                want("a6", State::GivenUp("why".into())),
            ]
        );

        // One that was back and is up again: its tries go only once it ran long enough.
        let up = |a: &str| BTreeMap::from([(a.to_string(), Default::default())]);
        let soon = anew(old.clone(), up("a3"), then + TimeDelta::minutes(1));
        assert_eq!(
            (soon["a3"].state.clone(), soon["a3"].tries),
            (State::Wanted, 2)
        );
        let late = anew(old.clone(), up("a3"), then + RAN_ENOUGH);
        assert_eq!(late["a3"].tries, 0);
        let given = anew(old, up("a6"), then);
        assert_eq!(given["a6"].state, State::GivenUp("why".into()));
    }

    #[test]
    fn a_state_this_build_does_not_know_is_held() {
        let e: Entry = serde_json::from_str(r#"{"state":{"name":"parked"}}"#).unwrap();
        assert!(matches!(&e.state, State::Held(why) if why.contains("parked")));
        for state in all() {
            let text = serde_json::to_string(&state).unwrap();
            assert_eq!(serde_json::from_str::<State>(&text).unwrap(), state);
        }
    }
}
