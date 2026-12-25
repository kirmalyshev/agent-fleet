//! Worktrees nobody owns (#1830): the host asks the likely maker once, then that agent's lead,
//! and keeps one card per host for the trees neither answered for. It deletes nothing: a claim
//! marks the tree, a lead removes what nothing needs, and the operator's answer on the card goes
//! to the root coordinator.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration as Wait, Instant};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{AskRaised, AskWithdrawn, Known, MsgSent};
use crate::host::Host;
use crate::presence::Life;
use crate::state::{AskState, State};

/// How long the one asked has before the next is.
const ANSWER_IN: Duration = Duration::minutes(30);
/// The least time between two cards nobody answered: a tree that joins waits for it, and a card
/// somebody else withdrew does not come straight back.
const CARD_EVERY: Duration = Duration::hours(1);
/// How long a tree the operator gave up may still stand before it is on a card again.
const GIVEN_UP_FOR: Duration = Duration::days(1);
/// A tree younger than this may still get its mark from the hook that saw it made.
const SETTLE: Wait = Wait::from_secs(15 * 60);
/// The most trees one card lists; the rest come on the next.
const LISTED: usize = 12;
/// The pass walks the disk, so it does not run at each turn of the host's loop.
const PASS_EVERY: Wait = Wait::from_secs(60);

/// Where one ownerless tree stands. No entry: nobody was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Stage {
    Maker { to: String, at: DateTime<Utc> },
    Lead { to: String, at: DateTime<Utc> },
    Card,
    GivenUp { at: DateTime<Utc> },
    Kept,
}

/// The transition table. A tree that gets an owner, or goes, loses its entry instead.
fn may(from: Option<&Stage>, to: &Stage) -> bool {
    use Stage::*;
    matches!(
        (from, to),
        (None, Maker { .. } | Lead { .. } | Card)
            | (Some(Maker { .. }), Lead { .. } | Card)
            | (Some(Lead { .. }), Card)
            | (Some(Card), Kept | GivenUp { .. })
            | (Some(GivenUp { .. }), Card)
    )
}

/// What the host remembers between passes.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    trees: BTreeMap<String, Stage>,
    /// When the last card was raised.
    #[serde(default)]
    raised: Option<DateTime<Utc>>,
    /// The answered card already applied.
    #[serde(default)]
    applied: Option<String>,
}

impl Ledger {
    fn put(&mut self, path: &str, to: Stage) -> bool {
        let ok = may(self.trees.get(path), &to);
        if ok {
            self.trees.insert(path.to_string(), to);
        }
        ok
    }
}

/// One ownerless tree as a pass sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    pub path: String,
    /// The likely maker, while it is up.
    pub maker: Option<String>,
    /// Who answers for the likely maker's task: asked when the maker does not.
    pub lead: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Ask {
        to: String,
        path: String,
        lead: bool,
    },
    /// Raise one card listing these.
    Raise(Vec<String>),
    Withdraw(String),
}

/// What a pass does, and the ledger after it.
pub fn plan(
    trees: &[Tree],
    mut ledger: Ledger,
    card: Option<&Card>,
    now: DateTime<Utc>,
) -> (Vec<Step>, Ledger) {
    let mut steps = Vec::new();
    ledger
        .trees
        .retain(|p, _| trees.iter().any(|t| t.path == *p));
    let mut answered = false;
    if let Some(c) = card
        && let Some(answer) = &c.answer
        && ledger.applied.as_ref() != Some(&c.id)
    {
        let said = verdicts(answer, &listed(&c.question));
        // One that names no tree: the card comes back, not at once.
        answered = !said.is_empty();
        if !answered {
            ledger.raised = Some(now);
        }
        for (path, keep) in said {
            let to = match keep {
                true => Stage::Kept,
                false => Stage::GivenUp { at: now },
            };
            ledger.put(&path, to);
        }
        ledger.applied = Some(c.id.clone());
    }
    for t in trees {
        let due = |at: &DateTime<Utc>| now - *at >= ANSWER_IN;
        let lead = || {
            t.lead.clone().map(|to| {
                (
                    Stage::Lead {
                        to: to.clone(),
                        at: now,
                    },
                    Some((to, true)),
                )
            })
        };
        let carded = (Stage::Card, None);
        let next = match ledger.trees.get(&t.path) {
            None => Some(match &t.maker {
                Some(m) => (
                    Stage::Maker {
                        to: m.clone(),
                        at: now,
                    },
                    Some((m.clone(), false)),
                ),
                None => lead().unwrap_or(carded),
            }),
            Some(Stage::Maker { to, at }) if due(at) || t.maker.as_ref() != Some(to) => {
                let other = t.lead.as_ref() != Some(to);
                Some(other.then(lead).flatten().unwrap_or(carded))
            }
            Some(Stage::Lead { at, .. }) if due(at) => Some(carded),
            Some(Stage::GivenUp { at }) if now - *at >= GIVEN_UP_FOR => Some(carded),
            _ => None,
        };
        let Some((stage, ask)) = next else {
            continue;
        };
        if ledger.put(&t.path, stage)
            && let Some((to, lead)) = ask
        {
            steps.push(Step::Ask {
                to,
                path: t.path.clone(),
                lead,
            });
        }
    }
    let wanted: Vec<String> = ledger
        .trees
        .iter()
        .filter(|(_, s)| **s == Stage::Card)
        .map(|(p, _)| p.clone())
        .take(LISTED)
        .collect();
    let open = card.filter(|c| c.open);
    if card.is_some_and(|c| c.pending) {
        return (steps, ledger);
    }
    let same = open.is_some_and(|c| {
        let has = listed(&c.question);
        has.len() == wanted.len() && wanted.iter().all(|p| has.contains(p))
    });
    let soon = !answered && ledger.raised.is_some_and(|at| now - at < CARD_EVERY);
    if wanted.is_empty() {
        steps.extend(open.map(|c| Step::Withdraw(c.id.clone())));
    } else if !same && !soon {
        steps.extend(open.map(|c| Step::Withdraw(c.id.clone())));
        steps.push(Step::Raise(wanted));
        ledger.raised = Some(now);
    }
    (steps, ledger)
}

/// The trees a card's question lists, in its order: its lines `<n>. <path> | …`.
fn listed(question: &str) -> Vec<String> {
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
/// keep. A clause that starts with neither says nothing.
fn verdicts(answer: &str, listed: &[String]) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for clause in answer.to_lowercase().split([';', '\n']) {
        let clause = clause.trim();
        let (keep, rest) = if let Some(rest) = clause.strip_prefix("keep") {
            (true, rest)
        } else if let Some(rest) = clause.strip_prefix("give up") {
            (false, rest)
        } else {
            continue;
        };
        for word in rest.split([',', ' ']).filter(|w| !w.is_empty()) {
            if word == "all" {
                out.extend(listed.iter().map(|p| (p.clone(), keep)));
            } else if let Some(p) = word
                .parse::<usize>()
                .ok()
                .and_then(|n| listed.get(n.checked_sub(1)?))
            {
                out.push((p.clone(), keep));
            }
        }
    }
    out
}

fn cause(host: &str) -> String {
    format!("ownerless@{host}")
}

/// The latest card of `host` the state still holds.
fn card_of(s: &State, host: &str) -> Option<Card> {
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

/// The likely maker of the tree at `path` while it is up, and who answers for its task.
fn who(s: &State, path: &str, now: DateTime<Utc>) -> (Option<String>, Option<String>) {
    let Some(maker) = Path::new(path)
        .file_name()
        .and_then(|n| crate::cache::tree_owner(s, n.to_str()?))
    else {
        return (None, None);
    };
    let lead = crate::doctor::escalate(s, &maker).map(str::to_string);
    let gone = matches!(
        s.life(&maker, now),
        Life::Down { .. } | Life::Gone { .. } | Life::Retired
    );
    let up = s.agents.contains_key(&maker) && !gone;
    (up.then_some(maker), lead)
}

fn ask_text(path: &str, lead: bool) -> String {
    match lead {
        false => format!(
            "the worktree {path} has no owner, and its name says you made it. If you did, run \
             `agent-fleet worktree claim {path}`."
        ),
        true => format!(
            "the worktree {path} has no owner, and the agent its name points to did not take it. \
             Look inside: if nothing in it is needed, remove the tree with git. Leave unsaved or \
             unpushed work; the operator gets a card for what stays."
        ),
    }
}

/// The card: what to answer, then one line a tree with its size, age, likely maker and contents.
fn question(s: &State, host: &str, paths: &[String]) -> String {
    let mut out = format!(
        "Worktrees on {host} that no agent claimed. Keep or give up each: a tree given up is \
         removed, and its branch with its commits stays. Answer one, or several like \
         `keep 1, 3; give up 2`."
    );
    for (i, path) in paths.iter().enumerate() {
        let (bytes, exact) = crate::tmpdir::size_known(Path::new(path));
        let at_least = if exact { "" } else { "at least " };
        let age = crate::sweep::made_at(path)
            .and_then(|m| m.elapsed().ok())
            .map_or_else(
                || "age unknown".to_string(),
                |a| format!("{} days old", a.as_secs() / 86400),
            );
        let maker = Path::new(path)
            .file_name()
            .and_then(|n| crate::cache::tree_owner(s, n.to_str()?))
            .map_or_else(|| "maker unknown".to_string(), |m| format!("maybe {m}'s"));
        let inside = crate::doctor::holds(s, host, path);
        out += &format!(
            "\n{}. {path} | {at_least}{} MB, {age}, {maker}; {inside}",
            i + 1,
            bytes >> 20
        );
    }
    out
}

fn options(n: usize) -> Vec<String> {
    let mut out = vec!["keep all".to_string(), "give up all".to_string()];
    for i in 1..=n {
        out.push(format!("keep {i}"));
        out.push(format!("give up {i}"));
    }
    out
}

/// What the loop remembers: when the pass last ran.
#[derive(Default)]
pub struct Seen(Option<Instant>);

/// Ask about this host's ownerless trees and keep its card.
pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    if seen.0.is_some_and(|at| at.elapsed() < PASS_EVERY) {
        return;
    }
    seen.0 = Some(Instant::now());
    let now = Utc::now();
    let name = host.cfg.host.as_str();
    let file = host.cfg.data_dir.join("ownerless.json");
    let before: Ledger = match std::fs::read_to_string(&file) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(ledger) => ledger,
            // Unread, it would ask everyone again.
            Err(err) => return eprintln!("agent-fleet host: {}: {err}", file.display()),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
        Err(err) => return eprintln!("agent-fleet host: {}: {err}", file.display()),
    };
    let trees: Vec<Tree> = crate::doctor::ownerless(s, name)
        .into_iter()
        .filter(|(_, w)| {
            // One already known stays; a new one must have settled.
            before.trees.contains_key(&w.state.path)
                || crate::sweep::made_at(&w.state.path)
                    .and_then(|m| m.elapsed().ok())
                    .is_some_and(|age| age >= SETTLE)
        })
        .map(|(_, w)| {
            let (maker, lead) = who(s, &w.state.path, now);
            Tree {
                path: w.state.path.clone(),
                maker,
                lead,
            }
        })
        .collect();
    let (steps, after) = plan(&trees, before.clone(), card_of(s, name).as_ref(), now);
    // Saved first: a pass that cannot remember what it asked asks nothing.
    if after != before {
        let tmp = file.with_extension("json.tmp");
        let saved = serde_json::to_vec_pretty(&after)
            .map_err(std::io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, &file));
        if let Err(err) = saved {
            return eprintln!("agent-fleet host: {}: {err}", file.display());
        }
    }
    for step in steps {
        let event = match step {
            Step::Ask { to, path, lead } => host.presence(Known::MsgSent(MsgSent {
                to,
                kind: "OWNERLESS".into(),
                text: ask_text(&path, lead),
                reference: path,
                closes: Vec::new(),
                group: None,
            })),
            Step::Raise(paths) => host.presence(Known::AskRaised(AskRaised {
                question: question(s, name, &paths),
                options: options(paths.len()),
                recommendation: None,
                context: None,
                cause: Some(cause(name)),
                note_options: vec![],
                not_urgent: false,
                lead: None,
                reference: None,
                rule: Some("only a person decides on work nobody owns".into()),
                why: Some("No maker or lead answered for these trees.".into()),
                addressee: None,
                passes: vec![],
            })),
            Step::Withdraw(ask) => host
                .presence(Known::AskWithdrawn(AskWithdrawn {
                    reason: "the list of ownerless worktrees changed".into(),
                    answer: None,
                }))
                .re(ask),
        };
        if !host.publish(event).await {
            eprintln!("agent-fleet host: an ownerless-worktree event was not sent");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(path: &str, maker: Option<&str>, lead: Option<&str>) -> Tree {
        Tree {
            path: path.into(),
            maker: maker.map(Into::into),
            lead: lead.map(Into::into),
        }
    }

    fn card(id: &str, paths: &[&str], answer: Option<&str>) -> Card {
        let lines: String = paths
            .iter()
            .enumerate()
            .map(|(i, p)| format!("\n{}. {p} | 1 MB", i + 1))
            .collect();
        Card {
            id: id.into(),
            question: format!("Worktrees. Answer like `keep 1`.{lines}"),
            pending: false,
            open: answer.is_none(),
            answer: answer.map(Into::into),
        }
    }

    fn ask(to: &str, path: &str, lead: bool) -> Step {
        Step::Ask {
            to: to.into(),
            path: path.into(),
            lead,
        }
    }

    fn raise(paths: &[&str]) -> Step {
        Step::Raise(paths.iter().map(|p| p.to_string()).collect())
    }

    #[test]
    fn the_maker_is_asked_once_then_the_lead_then_the_tree_is_carded() {
        let t0 = Utc::now();
        let at = |min| t0 + Duration::minutes(min);
        let trees = [tree("/w/a", Some("m"), Some("l"))];
        let (steps, l) = plan(&trees, Ledger::default(), None, t0);
        assert_eq!(steps, [ask("m", "/w/a", false)]);
        let (steps, l) = plan(&trees, l, None, at(29));
        assert!(steps.is_empty(), "not asked twice: {steps:?}");
        let (steps, l) = plan(&trees, l, None, at(30));
        assert_eq!(steps, [ask("l", "/w/a", true)]);
        let (steps, l) = plan(&trees, l, None, at(60));
        assert_eq!(steps, [raise(&["/w/a"])]);
        let (steps, l) = plan(&trees, l, Some(&card("c1", &["/w/a"], None)), at(300));
        assert!(steps.is_empty(), "the card stands: {steps:?}");
        // Claimed or removed: forgotten, and its card goes.
        let (steps, l) = plan(&[], l, Some(&card("c1", &["/w/a"], None)), at(301));
        assert_eq!(steps, [Step::Withdraw("c1".into())]);
        assert!(l.trees.is_empty());
    }

    #[test]
    fn a_maker_who_is_gone_is_skipped_and_nobody_at_all_means_the_card() {
        let now = Utc::now();
        let trees = [
            tree("/w/gone", None, Some("l")),
            tree("/w/nobody", None, None),
            tree("/w/self", Some("l"), Some("l")),
        ];
        let (steps, l) = plan(&trees, Ledger::default(), None, now);
        assert_eq!(
            steps,
            [
                ask("l", "/w/gone", true),
                ask("l", "/w/self", false),
                raise(&["/w/nobody"])
            ]
        );
        // A lead who is the maker is not asked twice.
        let (steps, l) = plan(&trees, l, None, now + Duration::minutes(30));
        assert!(steps.is_empty(), "within the hour: {steps:?}");
        assert_eq!(l.trees["/w/self"], Stage::Card);
    }

    #[test]
    fn a_new_tree_joins_the_one_card() {
        let t0 = Utc::now();
        let a = [tree("/w/a", None, None)];
        let (_, l) = plan(&a, Ledger::default(), None, t0);
        let both = [tree("/w/a", None, None), tree("/w/b", None, None)];
        let open = card("c1", &["/w/a"], None);
        let (steps, l) = plan(&both, l, Some(&open), t0 + Duration::minutes(5));
        assert!(steps.is_empty(), "{steps:?}");
        let (steps, l) = plan(&both, l, Some(&open), t0 + CARD_EVERY);
        assert_eq!(
            steps,
            [Step::Withdraw("c1".into()), raise(&["/w/a", "/w/b"])]
        );
        let pending = Card {
            pending: true,
            open: false,
            ..card("c2", &["/w/a"], None)
        };
        let (steps, _) = plan(&both, l, Some(&pending), t0 + Duration::days(1));
        assert!(steps.is_empty(), "not under the operator's hand: {steps:?}");
    }

    #[test]
    fn keep_is_not_asked_again_and_give_up_waits_a_day() {
        let t0 = Utc::now();
        let trees = [
            tree("/w/a", None, None),
            tree("/w/b", None, None),
            tree("/w/c", None, None),
        ];
        let (_, l) = plan(&trees, Ledger::default(), None, t0);
        let answered = card("c1", &["/w/a", "/w/b", "/w/c"], Some("Keep 1; give up 2"));
        let (steps, l) = plan(&trees, l, Some(&answered), t0 + Duration::minutes(1));
        assert_eq!(steps, [raise(&["/w/c"])], "the rest, at once");
        assert_eq!(l.trees["/w/a"], Stage::Kept);
        let (steps, l) = plan(&trees, l, Some(&answered), t0 + Duration::days(2));
        assert_eq!(
            steps,
            [raise(&["/w/b", "/w/c"])],
            "given up and still there"
        );
        assert_eq!(l.trees["/w/a"], Stage::Kept);
    }

    #[test]
    fn answers_name_trees_by_their_number() {
        let l: Vec<String> = ["/w/a", "/w/b"].map(String::from).into();
        let all = |keep| vec![("/w/a".to_string(), keep), ("/w/b".to_string(), keep)];
        assert_eq!(verdicts("keep all", &l), all(true));
        assert_eq!(verdicts("give up 1, 2", &l), all(false));
        assert!(verdicts("keep 3; keep 0; look later", &l).is_empty());
    }

    #[test]
    fn a_move_the_table_does_not_list_is_refused() {
        let now = Utc::now();
        let lead = Stage::Lead {
            to: "l".into(),
            at: now,
        };
        assert!(may(None, &lead));
        assert!(!may(Some(&Stage::Card), &lead));
        assert!(!may(Some(&Stage::Kept), &Stage::Card));
        assert!(!may(None, &Stage::Kept));
    }
}
