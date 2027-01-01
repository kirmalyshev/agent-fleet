//! What was asked of the worktrees nobody owns, and which of them a person keeps: the record each
//! fleet of this machine writes, and the answer on a card. `leftovers` asks and writes it; the
//! host's cleanups and `dev clean` read it, so it stands below them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::state::{AskState, State};
use crate::worktree::Others;

/// Where one ownerless tree stands. No entry: nobody was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Stage {
    Maker {
        to: String,
        at: DateTime<Utc>,
    },
    Lead {
        to: String,
        at: DateTime<Utc>,
    },
    /// On the card. `asked`: a maker or a lead was asked about it first.
    Card {
        #[serde(default)]
        asked: bool,
    },
    GivenUp {
        at: DateTime<Utc>,
    },
    Kept,
}

/// The transition table. A tree that gets an owner, or goes, loses its entry instead.
pub(crate) fn may(from: Option<&Stage>, to: &Stage) -> bool {
    use Stage::*;
    matches!(
        (from, to),
        (None, Maker { .. } | Lead { .. } | Card { asked: false })
            | (Some(Maker { .. }), Lead { .. } | Card { asked: true })
            | (Some(Lead { .. }), Card { asked: true })
            | (Some(Card { asked: false }), Maker { .. } | Lead { .. })
            // An answer wins over an asking begun since the card that lists the tree.
            | (Some(Maker { .. } | Lead { .. } | Card { .. }), Kept | GivenUp { .. })
            | (Some(GivenUp { .. }), Card { asked: true })
    )
}

/// What the host remembers between passes.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    pub(crate) trees: BTreeMap<String, Stage>,
    /// When the last card was raised.
    #[serde(default)]
    pub(crate) raised: Option<DateTime<Utc>>,
    /// The answered card already applied.
    #[serde(default)]
    pub(crate) applied: Option<String>,
}

impl Ledger {
    pub(crate) fn put(&mut self, path: &str, to: Stage) -> bool {
        let ok = may(self.trees.get(path), &to);
        if ok {
            self.trees.insert(path.to_string(), to);
        }
        ok
    }
}

/// The host's latest card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: String,
    pub question: String,
    /// The operator is answering it now.
    pub pending: bool,
    pub open: bool,
    pub answer: Option<String>,
}

pub(crate) const LEDGER: &str = "ownerless.json";

/// The trees a card's question lists, in its order: its lines `<n>. <path> | …`.
pub(crate) fn listed(question: &str) -> Vec<String> {
    question
        .lines()
        .filter_map(|line| {
            let (n, rest) = line.split_once(". ")?;
            n.parse::<usize>().ok()?;
            Some(rest.split_once(" | ")?.0.to_string())
        })
        .collect()
}

/// What an answer says of each tree it names: `keep 1, 3; give up 2`, or `keep all`. `true` is
/// keep. A part between `;` or lines holds clauses, each begun by a verb. A word this cannot
/// read (`all except 3`, `not`) makes its whole part say nothing, and so does the whole answer
/// for a tree it says both of: a tree wrongly kept is never listed again.
pub(crate) fn verdicts(answer: &str, listed: &[String]) -> Vec<(String, bool)> {
    let mut said: BTreeMap<&String, Option<bool>> = BTreeMap::new();
    for part in answer.to_lowercase().split([';', '\n']) {
        let mut words = part
            .split([',', ' ', '\t'])
            .map(|w| w.trim_end_matches('.'))
            .filter(|w| !w.is_empty() && *w != "and");
        let mut verb = None;
        let mut here = Vec::new();
        let read = loop {
            let Some(word) = words.next() else {
                break true;
            };
            match word {
                "keep" => verb = Some(true),
                "give" if words.next() == Some("up") => verb = Some(false),
                _ => {
                    let Some(keep) = verb else {
                        break false;
                    };
                    if word == "all" {
                        here.extend(listed.iter().map(|p| (p, keep)));
                    } else if let Some(p) = word
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| listed.get(n.checked_sub(1)?))
                    {
                        here.push((p, keep));
                    } else {
                        break false;
                    }
                }
            }
        };
        if !read {
            continue;
        }
        for (path, keep) in here {
            said.entry(path)
                .and_modify(|v| *v = v.filter(|v| *v == keep))
                .or_insert(Some(keep));
        }
    }
    said.into_iter()
        .filter_map(|(p, v)| Some((p.clone(), v?)))
        .collect()
}

pub(crate) fn cause(host: &str) -> String {
    format!("ownerless@{host}")
}

/// The latest card of `host` the state still holds.
pub(crate) fn card_of(s: &State, host: &str) -> Option<Card> {
    let cause = cause(host);
    s.asks
        .iter()
        .filter(|(_, a)| a.ask().cause.as_ref() == Some(&cause))
        .max_by_key(|(_, a)| a.ask().since)
        .map(|(id, a)| Card {
            id: id.clone(),
            question: a.ask().question.clone(),
            pending: matches!(a, AskState::Pending(_)),
            open: matches!(a, AskState::Open(_) | AskState::Passed(_)),
            answer: match a {
                AskState::Answered(x) => Some(x.answer.clone()),
                _ => None,
            },
        })
}

/// The trees a person answered "keep" for on the card of any fleet on this machine, as
/// `scan::real` writes them (#3301): those on the fleets' records, and those of an answer no pass
/// has put there yet. `dir` is this fleet's data dir, `own` and `others` are the states. A record
/// that is missing keeps nothing; `Err`: one is there and cannot be read.
pub(crate) fn kept(
    dir: &Path,
    own: &State,
    others: &Others,
    host: &str,
) -> anyhow::Result<BTreeSet<String>> {
    let dirs = fleets(dir).ok_or_else(|| anyhow::anyhow!("the instances cannot be listed"))?;
    let others = others.iter().flatten().filter_map(|(_, s)| s.as_ref().ok());
    let states: Vec<&State> = others.chain([own]).collect();
    kept_in(&dirs, &states, host).map_err(anyhow::Error::msg)
}

/// The data dirs of the fleets on this machine, `dir` among them.
pub(crate) fn fleets(dir: &Path) -> Option<Vec<PathBuf>> {
    // A test's fleet has no other beside it: those of the machine it runs on are not its.
    let dirs = match cfg!(test) {
        true => Vec::new(),
        false => crate::client::Paths::instance_dirs()?,
    };
    let dirs = dirs.into_iter().map(|(_, dir)| PathBuf::from(dir));
    let dirs: BTreeSet<PathBuf> = dirs.chain([dir.to_path_buf()]).collect();
    Some(dirs.into_iter().collect())
}

pub(crate) fn kept_in(
    dirs: &[PathBuf],
    states: &[&State],
    host: &str,
) -> Result<BTreeSet<String>, String> {
    let mut kept = BTreeSet::new();
    let mut applied = BTreeSet::new();
    for dir in dirs {
        let ledger = read_ledger(&dir.join(LEDGER))?;
        let of_it = ledger.trees.iter().filter(|(_, s)| **s == Stage::Kept);
        kept.extend(of_it.map(|(p, _)| crate::scan::real(p)));
        applied.extend(ledger.applied);
    }
    for s in states {
        // Another fleet may name this machine otherwise.
        let hosts: BTreeSet<&str> = s.hosts.keys().map(String::as_str).chain([host]).collect();
        let cards = hosts.into_iter().filter_map(|host| card_of(s, host));
        for card in cards.filter(|c| !applied.contains(&c.id)) {
            let said = verdicts(
                card.answer.as_deref().unwrap_or_default(),
                &listed(&card.question),
            );
            let keeps = said.into_iter().filter(|(_, keep)| *keep);
            kept.extend(keeps.map(|(p, _)| crate::scan::real(&p)));
        }
    }
    Ok(kept)
}

/// The record at `file`; empty while there is none.
pub(crate) fn read_ledger(file: &Path) -> Result<Ledger, String> {
    let text = match std::fs::read_to_string(file) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Ledger::default()),
        read => read.map_err(|err| format!("{}: {err}", file.display()))?,
    };
    serde_json::from_str(&text).map_err(|err| format!("{}: {err}", file.display()))
}
