//! A merge asked of a host that says nothing of it (#1388). The hub counts, by its own clock and
//! from when the request reached its log; whoever reads its state only says it.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{HOST_DOWN_AFTER, Merge, MergeRun, State};
use crate::pr_lifecycle::PrLifecycle;

/// A host says within seconds what it does with a merge, unless it restarts: no word for this
/// long is said to who asked.
pub const UNTAKEN: Duration = Duration::minutes(5);

/// How long who asked for a merge waits for its answer; the host runs no older request.
pub const MERGE_WAIT: std::time::Duration = std::time::Duration::from_secs(75 * 60);

/// A merge its host said nothing of for [`UNTAKEN`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Untaken {
    /// Seconds since the request reached the hub.
    pub asked_s: i64,
    /// Seconds since the host's last report; none: it never sent this hub one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard_s: Option<i64>,
}

/// What is known of the host that says nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Asked {
    Up,
    /// It is off, or cut off from the hub: from here the two look the same.
    Away,
    /// A fresh hub, or a name no host has: it proves neither.
    Unheard,
}

impl Untaken {
    pub fn host(&self) -> Asked {
        match self.heard_s {
            None => Asked::Unheard,
            Some(s) if s > HOST_DOWN_AFTER.num_seconds() => Asked::Away,
            Some(_) => Asked::Up,
        }
    }

    /// Why nothing happens, of the merge `m`.
    pub fn says(&self, m: &Merge) -> String {
        let host = &m.request.host;
        let asked = self.asked_s / 60;
        match self.host() {
            Asked::Up => format!(
                "{host} is up and has said nothing of it in the {asked} min since it was asked"
            ),
            Asked::Away => format!(
                "{host} is off or cut off from the hub, last heard of {} min ago; asked {asked} min ago, it takes the merge up if it is back within {} min of that",
                self.heard_s.unwrap_or_default() / 60,
                MERGE_WAIT.as_secs() / 60
            ),
            Asked::Unheard => format!(
                "{host} has not reported to this hub yet; asked {asked} min ago: does a host of that name run?"
            ),
        }
    }
}

impl State {
    /// The merges asked at least [`UNTAKEN`] and less than [`MERGE_WAIT`] ago that their host
    /// said nothing of, by request id. `arrived`: when the hub's log took the event of an id;
    /// one it cannot say is not judged. `now` is the hub's clock too. One whose pull request
    /// ended meanwhile waits for nothing.
    pub fn untaken_merges(
        &self,
        arrived: &dyn Fn(&str) -> Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> BTreeMap<String, Untaken> {
        let silent = |m: &Merge| {
            m.result.is_none()
                && m.run == MergeRun::Requested { why: None }
                && !matches!(
                    self.prs
                        .get(&Self::verdict_key(&m.request.repo, m.request.pr)),
                    Some(PrLifecycle::Ended(_))
                )
        };
        (self.merges.iter().filter(|(_, m)| silent(m)))
            .filter_map(|(id, m)| {
                let asked = now - arrived(id)?;
                let over = asked.to_std().is_ok_and(|a| a >= MERGE_WAIT);
                (asked >= UNTAKEN && !over).then(|| {
                    let heard = self.hosts.get(&m.request.host).map(|h| now - h.ts);
                    let untaken = Untaken {
                        asked_s: asked.num_seconds(),
                        heard_s: heard.map(|d| d.num_seconds().max(0)),
                    };
                    (id.clone(), untaken)
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        Known, MergeDone, MergeRequested, MergeResult, MergeStarted, MergeWait, MergeWaiting,
    };
    use crate::state::tests::by;

    fn asked() -> (State, String) {
        let mut s = State::default();
        let request = MergeRequested {
            repo: "o/r".into(),
            pr: 7,
            sha: "abcdef1".into(),
            host: "box".into(),
            allow_pin_rewind: None,
            skip_review: None,
        };
        let e = by("agent:mac/s/me", Known::MergeRequested(request)).into_event();
        s.apply(&e);
        (s, e.id)
    }

    fn min(n: i64) -> Duration {
        Duration::minutes(n)
    }

    #[test]
    fn a_merge_nobody_speaks_of_is_named_from_five_minutes_on_until_its_asker_stops() {
        let (s, id) = asked();
        let t0 = Utc::now();
        let at = |m: i64| s.untaken_merges(&|_| Some(t0), t0 + min(m));
        assert!(at(4).is_empty());
        assert_eq!(at(5)[&id].asked_s, 300);
        assert!(at(74).contains_key(&id));
        assert!(at(75).is_empty(), "who asked has its answer: no result");
        // A request the hub's log does not hold yet.
        assert!(s.untaken_merges(&|_| None, t0 + min(9)).is_empty());
    }

    /// The asker's own clock, which its request carries, decides nothing.
    #[test]
    fn the_time_counts_from_the_arrival_at_the_hub() {
        let (mut s, id) = asked();
        let now = Utc::now();
        s.merges.get_mut(&id).unwrap().since = now - min(30);
        assert!(s.untaken_merges(&|_| Some(now - min(1)), now).is_empty());
        s.merges.get_mut(&id).unwrap().since = now + min(30);
        assert_eq!(s.untaken_merges(&|_| Some(now - min(6)), now).len(), 1);
    }

    #[test]
    fn a_word_of_its_host_an_answer_or_the_end_of_the_pull_request_ends_it() {
        let now = Utc::now();
        let named = |s: &State| !s.untaken_merges(&|_| Some(now - min(9)), now).is_empty();
        let why = MergeWait::gate(6);
        let result = MergeResult {
            ok: false,
            text: "no".into(),
        };
        for word in [
            Known::MergeWaiting(MergeWaiting { why }),
            Known::MergeStarted(MergeStarted {}),
            Known::MergeResult(result),
        ] {
            let (mut s, id) = asked();
            s.apply(&by("host:mac", word.clone()).re(&id).into_event());
            assert!(named(&s), "another host's word: {word:?}");
            s.apply(&by("host:box", word.clone()).re(&id).into_event());
            assert!(!named(&s), "{word:?}");
        }
        let (mut s, _) = asked();
        let done = MergeDone {
            repo: "o/r".into(),
            pr: 7,
            sha: "abcdef1".into(),
            commit: Some("c1".into()),
            skip_review: None,
        };
        s.apply(&by("agent:mac/s/me", Known::MergeDone(done)).into_event());
        assert!(!named(&s), "merged another way");
    }

    #[test]
    fn a_host_that_is_off_is_said_to_be_off() {
        let (s, id) = asked();
        let m = &s.merges[&id];
        let says = |heard_s| {
            let u = Untaken {
                asked_s: 360,
                heard_s,
            };
            (u.host(), u.says(m))
        };
        let (host, text) = says(Some(180));
        assert_eq!(host, Asked::Up, "its next report is not late yet");
        assert!(text.starts_with("box is up and has said nothing"), "{text}");
        let (host, text) = says(Some(1260));
        assert_eq!(host, Asked::Away);
        let want = "box is off or cut off from the hub, last heard of 21 min ago; asked 6 min ago";
        assert!(text.starts_with(want), "{text}");
        assert!(!text.contains("said nothing"), "{text}");
        let (host, text) = says(None);
        assert_eq!(host, Asked::Unheard);
        assert!(
            text.starts_with("box has not reported to this hub yet"),
            "{text}"
        );
    }
}
