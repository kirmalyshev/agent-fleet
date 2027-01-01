//! A batch merge (#2006): several approved PRs of one repository, stacked in merge order and
//! checked together. This is its one table; the reducer folds `merge.batch` events through it.
//! Pure: no I/O, no clock.
//!
//! What the table holds to: a red check counts only once the same tree was red a second time
//! (green then, it is a flake and blames nobody), a PR is blamed only when everything under it
//! in the stack was green, and a PR merges only under a green check.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::event::{BatchMember, BatchStep};

/// One batch, from its `started` to `done` or `stopped`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Batch {
    pub repo: String,
    /// Who runs it (the `started` event's actor id).
    pub by: String,
    pub project: String,
    pub since: DateTime<Utc>,
    /// The `ts` of the last step the table took: a batch whose command died falls silent.
    pub last: DateTime<Utc>,
    /// In merge order.
    pub members: Vec<Member>,
    pub phase: BatchPhase,
    /// The number of the newest check.
    #[serde(default)]
    pub round: u32,
    /// How many of the queued PRs, from the front, a green check covers.
    #[serde(default)]
    pub proven: usize,
    /// The shortest stack of queued PRs that was red twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red: Option<usize>,
    /// The stacks that were red once and green on the same tree.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flakes: Vec<Vec<u64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Member {
    pub pr: u64,
    /// The approved head.
    pub sha: String,
    pub state: MemberState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MemberState {
    Queued,
    Merged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// The check is red with it on top of the green stack under it.
    Broke {
        report: String,
        /// As in [`BatchStep::Broke`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    LeftOut {
        why: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BatchPhase {
    /// Between checks: stacking, merging what is proven, or blaming.
    Open,
    /// The check of the stack `prs`, whose tree is `tree`, runs; `again` is its second run.
    Checking {
        prs: Vec<u64>,
        tree: String,
        again: bool,
    },
    /// Red once: only the check of the same tree comes next.
    Red {
        prs: Vec<u64>,
        tree: String,
    },
    Done,
    Stopped {
        why: String,
    },
}

/// What a break for the body alone keeps of the body it refused: SHA-256 in lowercase hex of
/// the text with every CR removed and the newlines at its end cut, which a shell can make too.
pub fn body_hash(body: &str) -> String {
    let text = body.replace('\r', "");
    let text = text.trim_end_matches('\n');
    let sum = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    sum.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// What the runner of a batch does next.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// Merge the first queued PR: a green check covers it.
    Merge(u64),
    /// Check the stack of the first so many queued PRs.
    Check(usize),
    /// Say that this PR breaks the check.
    Blame(u64),
    Done,
}

impl Batch {
    /// The search for the PR that breaks a red stack: a green part merges at once, so what is
    /// left of a red stack is halved until one PR is left of it. `None` when the batch ended or
    /// a check runs.
    pub fn next(&self) -> Option<Next> {
        let queued = self.queued();
        match &self.phase {
            BatchPhase::Open => {}
            BatchPhase::Red { prs, .. } => return Some(Next::Check(prs.len())),
            _ => return None,
        }
        let Some(&first) = queued.first() else {
            return Some(Next::Done);
        };
        Some(match self.red {
            _ if self.proven > 0 => Next::Merge(first),
            Some(1) => Next::Blame(first),
            Some(red) => Next::Check(red / 2),
            None => Next::Check(queued.len()),
        })
    }

    /// `None` for a list that is empty or names a PR twice.
    pub fn new(
        repo: &str,
        members: &[BatchMember],
        by: &str,
        project: &str,
        at: DateTime<Utc>,
    ) -> Option<Self> {
        let twice = |(i, m): (usize, &BatchMember)| members[..i].iter().any(|o| o.pr == m.pr);
        if members.is_empty() || members.iter().enumerate().any(twice) {
            return None;
        }
        let members = members
            .iter()
            .map(|m| Member {
                pr: m.pr,
                sha: m.sha.clone(),
                state: MemberState::Queued,
            })
            .collect();
        Some(Self {
            repo: repo.into(),
            by: by.into(),
            project: project.into(),
            since: at,
            last: at,
            members,
            phase: BatchPhase::Open,
            round: 0,
            proven: 0,
            red: None,
            flakes: Vec::new(),
        })
    }

    /// The breaks of `pr` at `sha` that this batch holds: for each, the hash of the refused
    /// body when it was for the body alone.
    pub fn breaks<'a>(&'a self, pr: u64, sha: &'a str) -> impl Iterator<Item = Option<&'a str>> {
        let of = move |m: &&Member| m.pr == pr && m.sha == sha;
        self.members
            .iter()
            .filter(of)
            .filter_map(|m| match &m.state {
                MemberState::Broke { body, .. } => Some(body.as_deref()),
                _ => None,
            })
    }

    pub fn ended(&self) -> bool {
        matches!(self.phase, BatchPhase::Done | BatchPhase::Stopped { .. })
    }

    /// The PRs neither merged nor out, in merge order.
    pub fn queued(&self) -> Vec<u64> {
        let queued = |m: &&Member| m.state == MemberState::Queued;
        self.members.iter().filter(queued).map(|m| m.pr).collect()
    }

    /// The one table. A step it does not list changes nothing and returns false: one of an
    /// older check, or of anyone but the batch's runner. Anyone may stop it, so that the next
    /// batch can end one whose runner died.
    pub fn apply(&mut self, actor: &str, step: &BatchStep, at: DateTime<Utc>) -> bool {
        let stop = matches!(step, BatchStep::Stopped { .. });
        if self.ended() || (actor != self.by && !stop) || !self.take(step) {
            return false;
        }
        self.last = at;
        true
    }

    fn take(&mut self, step: &BatchStep) -> bool {
        use BatchPhase::{Checking, Open, Red};
        let queued = self.queued();
        let position = |pr: u64| queued.iter().position(|q| *q == pr);
        match (&self.phase, step) {
            (_, BatchStep::Stopped { why }) => {
                self.phase = BatchPhase::Stopped { why: why.clone() };
            }
            (Open, BatchStep::Done {}) if queued.is_empty() => self.phase = BatchPhase::Done,
            (Open, BatchStep::LeftOut { pr, why }) => {
                let Some(at) = position(*pr) else {
                    return false;
                };
                // The stacks that held it prove and disprove nothing any more.
                self.proven = self.proven.min(at);
                self.red = self.red.filter(|red| *red <= at);
                self.set(*pr, MemberState::LeftOut { why: why.clone() });
            }
            (Open, BatchStep::Checking { round, prs, tree })
                if *round > self.round
                    && prs.len() > self.proven
                    && self.red.is_none_or(|red| prs.len() < red)
                    && queued.starts_with(prs) =>
            {
                self.round = *round;
                self.phase = Checking {
                    prs: prs.clone(),
                    tree: tree.clone(),
                    again: false,
                };
            }
            (Red { prs: was, tree: of }, BatchStep::Checking { round, prs, tree })
                if *round > self.round && prs == was && tree == of =>
            {
                self.round = *round;
                self.phase = Checking {
                    prs: prs.clone(),
                    tree: tree.clone(),
                    again: true,
                };
            }
            (Checking { prs, tree, again }, BatchStep::Checked { round, ok })
                if *round == self.round =>
            {
                let (prs, tree, again) = (prs.clone(), tree.clone(), *again);
                self.phase = Open;
                match (ok, again) {
                    (true, _) => {
                        self.proven = prs.len();
                        if again {
                            self.flakes.push(prs);
                        }
                    }
                    (false, true) => self.red = Some(prs.len()),
                    (false, false) => self.phase = Red { prs, tree },
                }
            }
            (Open, BatchStep::Merged { pr, commit })
                if self.proven > 0 && position(*pr) == Some(0) =>
            {
                self.proven -= 1;
                self.red = self.red.map(|red| red - 1);
                let commit = commit.clone();
                self.set(*pr, MemberState::Merged { commit });
            }
            (Open, BatchStep::Broke { pr, report, body })
                if self.red == Some(self.proven + 1) && position(*pr) == Some(self.proven) =>
            {
                self.red = None;
                let (report, body) = (report.clone(), body.clone());
                self.set(*pr, MemberState::Broke { report, body });
            }
            _ => return false,
        }
        true
    }

    fn set(&mut self, pr: u64, state: MemberState) {
        if let Some(m) = self.members.iter_mut().find(|m| m.pr == pr) {
            m.state = state;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "agent:h/s/lead";

    fn batch(prs: &[u64]) -> Batch {
        let members: Vec<BatchMember> = prs
            .iter()
            .map(|&pr| BatchMember {
                pr,
                sha: format!("sha{pr}"),
            })
            .collect();
        Batch::new("o/r", &members, ME, "p", Utc::now()).unwrap()
    }

    fn check(round: u32, prs: &[u64]) -> BatchStep {
        BatchStep::Checking {
            round,
            prs: prs.to_vec(),
            tree: format!("tree{}", prs.len()),
        }
    }

    fn take(b: &mut Batch, step: BatchStep) -> bool {
        b.apply(ME, &step, Utc::now())
    }

    fn checked(b: &mut Batch, prs: &[u64], ok: bool) {
        let round = b.round + 1;
        assert!(take(b, check(round, prs)), "check {prs:?} of {b:?}");
        assert!(take(b, BatchStep::Checked { round, ok }));
    }

    fn merged(pr: u64) -> BatchStep {
        BatchStep::Merged { pr, commit: None }
    }

    fn broke(pr: u64) -> BatchStep {
        BatchStep::Broke {
            pr,
            report: "r".into(),
            body: None,
        }
    }

    fn left_out(pr: u64) -> BatchStep {
        BatchStep::LeftOut {
            pr,
            why: "w".into(),
        }
    }

    /// Every phase with every step, against the list of the moves that are legal.
    #[test]
    fn the_batch_table_lists_every_legal_move_and_no_other() {
        let red = || BatchPhase::Red {
            prs: vec![1, 2],
            tree: "tree2".into(),
        };
        let checking = |again| BatchPhase::Checking {
            prs: vec![1, 2],
            tree: "tree2".into(),
            again,
        };
        let done = BatchPhase::Done;
        let stopped = BatchPhase::Stopped { why: "w".into() };
        let phases = [
            BatchPhase::Open,
            checking(false),
            checking(true),
            red(),
            done,
            stopped,
        ];
        let steps = [
            ("check", check(2, &[1, 2])),
            ("green", BatchStep::Checked { round: 1, ok: true }),
            (
                "red",
                BatchStep::Checked {
                    round: 1,
                    ok: false,
                },
            ),
            ("merged", merged(1)),
            ("broke", broke(1)),
            ("left_out", left_out(1)),
            ("stopped", BatchStep::Stopped { why: "w".into() }),
            ("done", BatchStep::Done {}),
        ];
        let legal = [
            (0, "check"),
            (0, "left_out"),
            (0, "stopped"),
            (1, "green"),
            (1, "red"),
            (1, "stopped"),
            (2, "green"),
            (2, "red"),
            (2, "stopped"),
            (3, "check"),
            (3, "stopped"),
        ];
        for (i, phase) in phases.iter().enumerate() {
            for (name, step) in &steps {
                let mut b = batch(&[1, 2]);
                b.round = 1;
                b.phase = phase.clone();
                let before = b.clone();
                let took = take(&mut b, step.clone());
                assert_eq!(took, legal.contains(&(i, *name)), "{phase:?} {name}");
                assert!(took || b == before, "a refused move changes nothing");
            }
        }
    }

    #[test]
    fn a_green_stack_merges_in_order_and_is_done() {
        let mut b = batch(&[1, 2]);
        assert!(!take(&mut b, merged(1)), "nothing is proven yet");
        checked(&mut b, &[1, 2], true);
        assert!(!take(&mut b, merged(2)), "out of order");
        assert!(take(&mut b, merged(1)) && take(&mut b, merged(2)));
        assert!(take(&mut b, BatchStep::Done {}));
        assert_eq!(b.phase, BatchPhase::Done);
    }

    #[test]
    fn a_red_stack_that_is_green_on_the_same_tree_is_a_flake() {
        let mut b = batch(&[1, 2]);
        checked(&mut b, &[1, 2], false);
        assert!(!take(&mut b, broke(1)), "red once blames nobody");
        assert!(!take(&mut b, check(2, &[1])), "the same stack comes first");
        let other = BatchStep::Checking {
            round: 2,
            prs: vec![1, 2],
            tree: "other".into(),
        };
        assert!(!take(&mut b, other), "and the same tree");
        checked(&mut b, &[1, 2], true);
        assert_eq!(b.flakes, [vec![1, 2]]);
        assert_eq!((b.proven, b.red), (2, None));
    }

    #[test]
    fn a_pr_is_blamed_only_with_a_green_stack_under_it_and_a_twice_red_one_on_it() {
        let mut b = batch(&[1, 2, 3, 4]);
        checked(&mut b, &[1, 2, 3, 4], false);
        checked(&mut b, &[1, 2, 3, 4], false);
        assert!(!take(&mut b, broke(3)));
        checked(&mut b, &[1, 2], true);
        assert!(!take(&mut b, broke(3)), "3 is green or red: not known yet");
        checked(&mut b, &[1, 2, 3], false);
        checked(&mut b, &[1, 2, 3], false);
        assert!(!take(&mut b, broke(2)) && !take(&mut b, broke(4)));
        assert!(take(&mut b, broke(3)));
        assert!(take(&mut b, merged(1)) && take(&mut b, merged(2)));
        assert_eq!((b.queued(), b.proven, b.red), (vec![4], 0, None));
    }

    #[test]
    fn a_green_prefix_merges_while_the_rest_is_still_red() {
        let mut b = batch(&[1, 2, 3]);
        checked(&mut b, &[1, 2, 3], false);
        checked(&mut b, &[1, 2, 3], false);
        checked(&mut b, &[1], true);
        assert!(take(&mut b, merged(1)));
        assert_eq!((b.proven, b.red), (0, Some(2)));
        assert!(!take(&mut b, check(9, &[2, 3])), "known red");
    }

    #[test]
    fn a_pr_left_out_takes_the_proof_of_the_stacks_that_held_it() {
        let mut b = batch(&[1, 2, 3]);
        checked(&mut b, &[1, 2, 3], true);
        assert!(take(&mut b, left_out(2)));
        assert_eq!(b.proven, 1);
        assert!(take(&mut b, merged(1)));
        assert!(!take(&mut b, merged(3)), "3 was checked on top of 2");
    }

    #[test]
    fn a_late_result_and_another_writer_change_nothing() {
        let mut b = batch(&[1]);
        checked(&mut b, &[1], false);
        assert!(take(&mut b, check(2, &[1])));
        assert!(!take(&mut b, BatchStep::Checked { round: 1, ok: true }));
        let other = "agent:h/s/other";
        let green = BatchStep::Checked { round: 2, ok: true };
        assert!(!b.apply(other, &green, Utc::now()));
        let why = BatchStep::Stopped {
            why: "silent".into(),
        };
        assert!(b.apply(other, &why, Utc::now()), "anyone may stop it");
    }

    /// Runs `next` to the end with the PRs of `broken` red, and returns how many checks it
    /// took and which PRs were blamed.
    fn run(prs: &[u64], broken: &[u64]) -> (u32, Vec<u64>) {
        let mut b = batch(prs);
        let mut blamed = Vec::new();
        loop {
            match b.next().unwrap() {
                Next::Merge(pr) => assert!(take(&mut b, merged(pr))),
                Next::Blame(pr) => {
                    blamed.push(pr);
                    assert!(take(&mut b, broke(pr)));
                }
                Next::Check(n) => {
                    let stack = b.queued()[..n].to_vec();
                    let ok = !stack.iter().any(|pr| broken.contains(pr));
                    let round = b.round + 1;
                    assert!(take(&mut b, check(round, &stack)), "{stack:?} {b:?}");
                    assert!(take(&mut b, BatchStep::Checked { round, ok }));
                }
                Next::Done => return (b.round, blamed),
            }
        }
    }

    /// A green batch costs one check; a broken one of four costs these, every red one twice.
    #[test]
    fn the_search_blames_the_broken_prs_and_no_other() {
        let four = [1, 2, 3, 4];
        assert_eq!(run(&four, &[]), (1, vec![]));
        for (broken, checks) in [(1, 7), (2, 6), (3, 6), (4, 4)] {
            assert_eq!(run(&four, &[broken]), (checks, vec![broken]), "{broken}");
        }
        assert_eq!(run(&four, &[2, 4]).1, [2, 4]);
        assert_eq!(run(&four, &four).1, four);
    }

    /// #3225: a break written before the field reads, folds and is written as it was; one with
    /// it keeps the hash.
    #[test]
    fn a_break_reads_with_and_without_the_hash_of_its_body() {
        let old = serde_json::json!({"step": "broke", "pr": 1, "report": "r"});
        let new = serde_json::json!({"step": "broke", "pr": 1, "report": "r", "body": "h"});
        for (json, kept) in [(old, None), (new, Some("h"))] {
            let step: BatchStep = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(&step).unwrap(), json);
            let mut b = batch(&[1]);
            checked(&mut b, &[1], false);
            checked(&mut b, &[1], false);
            assert!(take(&mut b, step));
            assert_eq!(b.breaks(1, "sha1").collect::<Vec<_>>(), [kept]);
            assert_eq!(b.breaks(1, "other").count(), 0);
            let state = serde_json::to_value(&b.members[0].state).unwrap();
            assert_eq!(state.get("body").and_then(|v| v.as_str()), kept);
            assert_eq!(
                serde_json::from_value::<MemberState>(state).unwrap(),
                b.members[0].state
            );
        }
    }

    /// The same hash comes from `printf %s "$(... | tr -d '\r')" | sha256sum`.
    #[test]
    fn the_hash_of_a_body_does_not_see_its_line_ends() {
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        for body in ["abc", "abc\n", "abc\r\n\r\n"] {
            assert_eq!(body_hash(body), abc, "{body:?}");
        }
        assert_ne!(body_hash("abc "), abc);
    }

    #[test]
    fn a_list_that_is_empty_or_names_a_pr_twice_is_no_batch() {
        let twice = [1, 1].map(|pr| BatchMember {
            pr,
            sha: "s".into(),
        });
        for members in [&twice[..], &[]] {
            assert_eq!(Batch::new("o/r", members, ME, "p", Utc::now()), None);
        }
    }
}
