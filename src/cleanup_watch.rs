//! The daily look at a repository's own cleanup (#1891): what one run says, the state each reason
//! is in, and the card that offers to have an agent write one. Pure: the host runs the scripts,
//! keeps the state and publishes the card.

use serde::{Deserialize, Serialize};

/// The most lines of `left` one card names.
pub const NAMED: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// `clean` exits non-zero, times out or cannot start.
    Fails,
    /// `clean` succeeded and `left` still lists something; or there is a `retire` and no `clean`,
    /// and `left` lists something (#3183).
    Leftovers,
    /// No `clean` and no `retire`, and something shows it is needed.
    Missing,
}

impl Reason {
    pub const ALL: [Reason; 3] = [Reason::Fails, Reason::Leftovers, Reason::Missing];

    fn word(self) -> &'static str {
        match self {
            Reason::Fails => "fails",
            Reason::Leftovers => "leftovers",
            Reason::Missing => "missing",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Clean {
    /// The repository has none.
    #[default]
    None,
    Ok,
    /// What it exited with, or why it gave no exit.
    Failed(String),
    /// Skipped: nothing is known.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Left {
    #[default]
    None,
    /// One line for each thing that belongs to no worktree.
    Listed(Vec<String>),
    /// It failed, timed out or may not run: it proves nothing.
    Unknown,
}

/// What one daily run saw of one repository.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Seen {
    pub repo: String,
    pub clean: Clean,
    pub left: Left,
    /// A `retire` key, or the repository's own `retire.sh`.
    pub has_retire: bool,
    /// Finished trees the sweep keeps for files only a `retire` hook could remove.
    pub unreadable: Vec<String>,
}

/// Where one reason of one repository stands. `Clear` is no entry. Only daily runs move it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Offer {
    /// One bad day: not news yet.
    Suspect,
    /// The card was raised; `good` counts the good days since.
    Asked { good: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Raise,
    Withdraw,
}

/// The good days after which an asked reason is `Clear` again, so a later break is asked again.
const HEALED: u8 = 7;

/// The one transition table. `bad` is `None` when the run proves nothing.
pub fn next(was: Option<Offer>, bad: Option<bool>) -> (Option<Offer>, Option<Act>) {
    match (was, bad) {
        (was, None) => (was, None),
        (None, Some(true)) => (Some(Offer::Suspect), None),
        (None | Some(Offer::Suspect), Some(false)) => (None, None),
        (Some(Offer::Suspect), Some(true)) => (Some(Offer::Asked { good: 0 }), Some(Act::Raise)),
        (Some(Offer::Asked { .. }), Some(true)) => (Some(Offer::Asked { good: 0 }), None),
        (Some(Offer::Asked { good }), Some(false)) if good + 1 >= HEALED => {
            (None, Some(Act::Withdraw))
        }
        (Some(Offer::Asked { good }), Some(false)) => (Some(Offer::Asked { good: good + 1 }), None),
    }
}

/// Whether `seen` is bad for `reason`; `None`: it cannot tell.
pub fn verdict(reason: Reason, seen: &Seen) -> Option<bool> {
    let listed = match &seen.left {
        Left::Listed(lines) => Some(!lines.is_empty()),
        Left::None => Some(false),
        Left::Unknown => None,
    };
    match (reason, &seen.clean) {
        (_, Clean::Unknown) => None,
        (Reason::Fails, clean) => Some(matches!(clean, Clean::Failed(_))),
        (Reason::Leftovers, Clean::Ok) => listed,
        (Reason::Leftovers, Clean::Failed(_)) => None,
        // No `clean` but a `retire`: what `left` lists stays behind for good, so it is told (#3183).
        (Reason::Leftovers, Clean::None) if seen.has_retire => listed,
        (Reason::Leftovers, Clean::None) => Some(false),
        (Reason::Missing, Clean::None) if !seen.has_retire => {
            if !seen.unreadable.is_empty() {
                Some(true)
            } else {
                listed
            }
        }
        (Reason::Missing, _) => Some(false),
    }
}

/// The card's `cause`: what makes it this offer and no other.
pub fn cause(reason: Reason, repo: &str, host: &str) -> String {
    format!("cleanup:{}:{repo}@{host}", reason.word())
}

/// How every cause of `repo` on `host` ends: one card of a repository is open at a time.
pub fn about(repo: &str, host: &str) -> String {
    format!(":{repo}@{host}")
}

const RAN: &str = "The fleet ran the repository's own cleanup.";

/// The host writes this into the card and the hub compares the answer with it.
pub const WRITE: &str = "Have an agent analyse the cleanup";
/// The label a binary from before #2027 wrote; its yes counts still.
const WROTE: &str = "Have an agent write the cleanup";

/// What the coordinator is told to do when this card is answered with a yes: it reads the
/// question and not the card's context, so the command has to be in what it is sent.
pub fn order(cause: &str, answer: &str) -> Option<String> {
    let (_, about) = cause.strip_prefix("cleanup:")?.split_once(':')?;
    let (repo, _) = about.split_once('@')?;
    (answer == WRITE || answer == WROTE).then(|| {
        format!(
            "Run `agent-fleet repo sample {repo} --yes`; if it refuses, tell the operator why. \
             Do not start another agent for this."
        )
    })
}

pub struct Card {
    pub question: String,
    /// How the fleet knows.
    pub why: String,
    /// What was seen, and what a yes starts.
    pub context: String,
}

pub fn card(reason: Reason, seen: &Seen, host: &str) -> Card {
    let repo = &seen.repo;
    let (what, why) = match (reason, &seen.clean) {
        (Reason::Fails, _) => ("its cleanup fails", RAN),
        (Reason::Leftovers, Clean::None) => (
            "things stay there that belong to no worktree",
            "The fleet looked at what stays behind.",
        ),
        (Reason::Leftovers, _) => ("its cleanup leaves things behind", RAN),
        (Reason::Missing, _) => (
            "the fleet uses no cleanup command there, and things stay",
            "The fleet looked at what stays behind.",
        ),
    };
    let mut context = Vec::new();
    if let Clean::Failed(line) = &seen.clean {
        context.push(format!("clean: {line}"));
    }
    if let Left::Listed(lines) = &seen.left {
        context.extend(lines.iter().take(NAMED).map(|l| format!("left: {l}")));
        if lines.len() > NAMED {
            context.push(format!("and {} more", lines.len() - NAMED));
        }
    }
    for tree in seen.unreadable.iter().take(NAMED) {
        context.push(format!("finished tree kept, files unreadable: {tree}"));
    }
    context.push(format!(
        "On \"{WRITE}\": `agent-fleet repo sample {repo} --yes` starts one of your agents, which \
         is asked to read and propose first, and to build only what you accept, in a draft pull \
         request."
    ));
    Card {
        question: format!("{repo} on {host}: {what}. Have an agent analyse it?"),
        why: why.into(),
        context: context.join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_bad_days_raise_one_card_and_seven_good_ones_take_it_back() {
        let bad = |was| next(was, Some(true));
        let good = |was| next(was, Some(false));
        let (suspect, act) = bad(None);
        assert_eq!((suspect, act), (Some(Offer::Suspect), None));
        assert_eq!(good(suspect), (None, None), "one bad day is not news");
        let (mut at, act) = bad(suspect);
        assert_eq!(act, Some(Act::Raise));
        assert_eq!(bad(at), (at, None), "not asked again while it stays bad");
        for _ in 0..6 {
            let (now, act) = good(at);
            assert_eq!(act, None);
            at = now;
        }
        assert_eq!(
            bad(at).0,
            Some(Offer::Asked { good: 0 }),
            "a bad day restarts"
        );
        assert_eq!(good(at), (None, Some(Act::Withdraw)));
        for was in [None, suspect, at] {
            assert_eq!(next(was, None), (was, None), "unknown moves nothing");
        }
    }

    #[test]
    fn only_proof_is_bad_and_a_skip_is_unknown() {
        let seen = |clean, left, has_retire| Seen {
            repo: "o/r".into(),
            clean,
            left,
            has_retire,
            unreadable: Vec::new(),
        };
        let of = |s: &Seen| Reason::ALL.map(|r| verdict(r, s));
        let some = || Left::Listed(vec!["- db_x".into()]);
        assert_eq!(
            of(&seen(Clean::None, Left::None, false)),
            [Some(false); 3],
            "no cleanup and nothing to show it is needed"
        );
        assert_eq!(
            of(&seen(Clean::None, some(), false)),
            [Some(false), Some(false), Some(true)]
        );
        assert_eq!(
            of(&seen(Clean::None, some(), true)),
            [Some(false), Some(true), Some(false)],
            "a retire and no clean: what stays behind is a leftover"
        );
        assert_eq!(
            of(&seen(Clean::None, Left::None, true)),
            [Some(false); 3],
            "a retire and no clean, nothing listed"
        );
        assert_eq!(
            of(&seen(Clean::None, Left::Unknown, true)),
            [Some(false), None, Some(false)],
            "a retire and no clean, left unknown"
        );
        assert_eq!(
            of(&seen(Clean::Ok, some(), false)),
            [Some(false), Some(true), Some(false)]
        );
        assert_eq!(
            of(&seen(Clean::Failed("exit 1".into()), some(), false)),
            [Some(true), None, Some(false)]
        );
        assert_eq!(of(&seen(Clean::Unknown, some(), false)), [None; 3]);
        assert_eq!(of(&seen(Clean::Ok, Left::Unknown, false))[1], None);
        let mut kept = seen(Clean::None, Left::None, false);
        kept.unreadable.push("/w/t".into());
        assert_eq!(verdict(Reason::Missing, &kept), Some(true));
    }

    #[test]
    fn the_card_names_what_was_seen_and_what_a_yes_starts() {
        let seen = Seen {
            repo: "o/r".into(),
            clean: Clean::Ok,
            left: Left::Listed((0..25).map(|n| format!("- db_{n}")).collect()),
            ..Seen::default()
        };
        let Card {
            question,
            why,
            context,
        } = card(Reason::Leftovers, &seen, "h");
        assert_eq!(why, RAN);
        let missing = card(Reason::Missing, &seen, "h");
        assert_ne!(missing.why, RAN, "there is none to run");
        // Not "knows of": it may have seen a `./dev clean` (#2895).
        let said = "o/r on h: the fleet uses no cleanup command there, and things stay.";
        assert!(missing.question.starts_with(said), "{}", missing.question);
        assert!(
            question.starts_with("o/r on h: its cleanup leaves"),
            "{question}"
        );
        let kept = card(
            Reason::Leftovers,
            &Seen {
                clean: Clean::None,
                ..seen.clone()
            },
            "h",
        );
        assert!(
            kept.question
                .starts_with("o/r on h: things stay there that belong to no worktree."),
            "{}",
            kept.question
        );
        assert_ne!(kept.why, RAN, "no cleanup ran there");
        assert!(context.contains("left: - db_0") && context.contains("and 5 more"));
        assert!(context.contains("agent-fleet repo sample o/r --yes"));
        let cause = cause(Reason::Leftovers, "o/r", "h");
        assert_eq!(cause, "cleanup:leftovers:o/r@h");
        assert!(cause.ends_with(&about("o/r", "h")));
        let said = order(&cause, WRITE).unwrap();
        assert!(said.starts_with("Run `agent-fleet repo sample o/r --yes`"));
        assert_eq!(order(&cause, "No"), None);
        assert_eq!(order(&cause, WROTE).unwrap(), said);
        assert_eq!(order("sweep:full", WRITE), None);
    }
}
