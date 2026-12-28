//! One order for what waits (#2823 part 9): the heavy queue, the spawn queue, merges and offers.
//! First a merge gate, then what has waited `CEILING_S`, then reviewers, then the place of the
//! work in the order of goals and tasks (#2576); ties by age. It only picks who goes next:
//! nothing that runs is stopped.
//!
//! The rank is pure (`key`, `places`, `ranks`). The heavy queue is local and asks no hub, so a
//! host writes the last ranks it saw on disk (`store`), and every waiter reads them (`load`):
//! a hub that is down leaves the last known ones, and with none the order is by age.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::state::State;

/// A waiter this old goes ahead of everything but a merge gate, oldest first.
pub const CEILING_S: i64 = 30 * 60;

/// What kind of work waits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", from = "String")]
pub enum Class {
    /// A merge gate: every merge behind it waits for it.
    Gate,
    Review,
    #[default]
    Work,
}

/// A class a newer host writes and this binary does not know is `Work`: the rest of its file
/// still counts.
impl From<String> for Class {
    fn from(name: String) -> Self {
        match name.as_str() {
            "gate" => Self::Gate,
            "review" => Self::Review,
            _ => Self::Work,
        }
    }
}

/// What is known of an agent's or a pull request's work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rank {
    #[serde(default)]
    pub class: Class,
    /// Its place in the order of goals and tasks, the first 0; `None` where it has none.
    #[serde(default)]
    pub place: Option<usize>,
}

/// By agent id and by `owner/repo#pr` in lower case.
pub type Ranks = BTreeMap<String, Rank>;

/// The smallest goes first.
pub type Key = (bool, bool, Class, usize, i64);

/// Where one waiter stands. `since` and `now` are unix seconds.
pub fn key(rank: Rank, since: i64, now: i64) -> Key {
    let gate = rank.class == Class::Gate;
    let long = now - since >= CEILING_S;
    // What waited too long goes by age alone.
    let (class, place) = match long {
        true => (Class::Gate, 0),
        false => (rank.class, rank.place.unwrap_or(usize::MAX)),
    };
    (!gate, !long, class, place, since)
}

/// Each open task of a goal: its place over the whole hub, and its goal's number there.
pub fn places(s: &State) -> BTreeMap<&str, (usize, usize)> {
    let goals = s.in_order().into_iter().enumerate();
    goals
        .flat_map(|(n, (_, tasks))| tasks.into_iter().map(move |t| (n + 1, t)))
        .enumerate()
        .map(|(at, (n, t))| (t, (at, n)))
        .collect()
}

/// The ranks of the agents of `host` and of the open pull requests.
pub fn ranks(s: &State, host: &str) -> Ranks {
    let places = places(s);
    let mut out = Ranks::new();
    // The best place among the tasks an agent holds.
    let mut held: BTreeMap<&str, usize> = BTreeMap::new();
    for (id, t) in &s.tasks {
        if let (Some(owner), Some((at, _))) = (t.owner(), places.get(id.as_str())) {
            let best = held.entry(owner).or_insert(*at);
            *best = (*best).min(*at);
        }
    }
    for (id, a) in &s.agents {
        if a.host == host {
            let place = held.get(id.as_str()).copied();
            out.insert(
                id.clone(),
                Rank {
                    class: Class::Work,
                    place,
                },
            );
        }
    }
    for (pr, lifecycle) in &s.prs {
        let crate::pr_lifecycle::PrLifecycle::Open(open) = lifecycle else {
            continue;
        };
        let place = open
            .implementer
            .as_deref()
            .and_then(|i| held.get(i))
            .copied();
        out.insert(
            pr.to_ascii_lowercase(),
            Rank {
                class: Class::Work,
                place,
            },
        );
        let Some((repo, n)) = pr
            .rsplit_once('#')
            .and_then(|(r, n)| Some((r, n.parse::<u64>().ok()?)))
        else {
            continue;
        };
        for (id, a) in &s.agents {
            if a.host == host && s.reviewer_of(repo, n, id).is_some() {
                out.insert(
                    id.clone(),
                    Rank {
                        class: Class::Review,
                        place,
                    },
                );
            }
        }
    }
    out
}

fn ranks_dir(root: &Path) -> PathBuf {
    root.join("heavy.ranks")
}

/// Keep `ranks` as the last known ones of the fleet `instance` on this machine.
pub fn store(root: &Path, instance: &str, ranks: &Ranks) -> anyhow::Result<()> {
    let dir = ranks_dir(root);
    std::fs::create_dir_all(&dir)?;
    let text = serde_json::to_string(ranks)?;
    let file = dir.join(format!("{instance}.json"));
    if std::fs::read_to_string(&file).is_ok_and(|old| old == text) {
        return Ok(());
    }
    // Whole or not at all: a waiter reads it at any moment.
    let part = dir.join(format!(".{instance}.{}", std::process::id()));
    std::fs::write(&part, text)?;
    std::fs::rename(&part, &file)?;
    Ok(())
}

/// The last known ranks of every fleet on this machine; what cannot be read counts as unknown.
pub fn load(root: &Path) -> Ranks {
    let Ok(files) = std::fs::read_dir(ranks_dir(root)) else {
        return Ranks::new();
    };
    files
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "json"))
        .filter_map(|f| std::fs::read_to_string(f.path()).ok())
        .filter_map(|t| serde_json::from_str::<Ranks>(&t).ok())
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(class: Class, place: Option<usize>) -> Rank {
        Rank { class, place }
    }

    #[test]
    fn a_gate_then_reviewers_then_the_order_then_age() {
        let now = 10_000;
        let mut waiting = [
            ("old, no place", key(rank(Class::Work, None), now - 60, now)),
            ("second", key(rank(Class::Work, Some(1)), now - 50, now)),
            ("first", key(rank(Class::Work, Some(0)), now - 10, now)),
            ("review", key(rank(Class::Review, None), now - 5, now)),
            ("gate", key(rank(Class::Gate, None), now - 1, now)),
            (
                "young, no place",
                key(rank(Class::Work, None), now - 2, now),
            ),
        ];
        waiting.sort_by_key(|w| w.1);
        let order: Vec<&str> = waiting.iter().map(|w| w.0).collect();
        assert_eq!(
            order,
            [
                "gate",
                "review",
                "first",
                "second",
                "old, no place",
                "young, no place"
            ]
        );
    }

    #[test]
    fn what_waited_the_ceiling_goes_by_age_behind_the_gate_only() {
        let now = 10_000;
        let long = key(rank(Class::Work, None), now - CEILING_S, now);
        let longer = key(rank(Class::Work, Some(9)), now - CEILING_S - 1, now);
        assert!(longer < long);
        assert!(long < key(rank(Class::Review, Some(0)), now, now));
        assert!(key(rank(Class::Gate, None), now, now) < longer);
    }

    #[test]
    fn a_class_of_a_newer_host_counts_as_work_and_the_file_is_still_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ranks_dir(dir.path())).unwrap();
        let text = r#"{"a":{"class":"later","place":3},"b":{"class":"review"}}"#;
        std::fs::write(ranks_dir(dir.path()).join("default.json"), text).unwrap();
        let want = Ranks::from([
            ("a".into(), rank(Class::Work, Some(3))),
            ("b".into(), rank(Class::Review, None)),
        ]);
        assert_eq!(load(dir.path()), want);
    }

    #[test]
    fn the_last_known_ranks_of_every_fleet_are_read_back() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Ranks::new());
        let one = Ranks::from([("agent:h/s/a".into(), rank(Class::Review, Some(2)))]);
        let two = Ranks::from([("o/r#7".into(), rank(Class::Work, None))]);
        store(dir.path(), "default", &one).unwrap();
        store(dir.path(), "other", &two).unwrap();
        let mut both = one;
        both.extend(two);
        assert_eq!(load(dir.path()), both);
    }
}
