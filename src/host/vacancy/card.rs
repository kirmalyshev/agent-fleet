//! The operator's card while this host's coordinator is gone (#3163): one for each time.

use std::path::Path;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use super::{Host, roots, silent};
use crate::agent_id::short;
use crate::event::{AskRaised, AskWithdrawn, Body, COORDINATOR, Known};
use crate::mux::Mux;
use crate::program::start::{Fit, coordinates};
use crate::rotate::{self, Rotation, Vacancy};
use crate::seat::{MayStart, may_start_coordinator};
use crate::starts;
use crate::state::State;

/// How long there is no coordinator, outside a rotation, before the card: a restart passes
/// through such a gap.
const CARD_AFTER: TimeDelta = TimeDelta::minutes(5);
/// How long a first try may run before the card comes all the same.
const TRY_QUIET: TimeDelta = TimeDelta::minutes(2);
/// The coordinator last up here, since when there is none, and whether its card was raised.
const FILE: &str = "coordinator-seen.json";

/// Kept from one pass to the next.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Seen {
    /// The session of the coordinator last up here, an `agent.up` id, and its program.
    session: String,
    kind: String,
    /// Since when there is none; `None` while one is up.
    gone: Option<DateTime<Utc>>,
    carded: bool,
}

fn cause(host: &str) -> String {
    // Of the kind of the return after a crash: an older program knows it as no stall.
    format!("comeback:{COORDINATOR}@{host}")
}

/// Whether a card is this module's: the return after a crash leaves it alone.
pub(in crate::host) fn is_ours(cause: &str) -> bool {
    cause.starts_with(&format!("comeback:{COORDINATOR}@"))
}

/// What the card says of this machine and this time.
#[derive(Clone, Copy)]
struct Facts<'a> {
    host: &'a str,
    /// The fleet's program as this fleet's commands name it.
    fleet: &'a str,
    /// The program of the last coordinator; `None` where the card cannot name it.
    kind: Option<&'a str>,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    vacancy: Option<&'a Vacancy>,
    /// None was started since the computer came up, then.
    booted: Option<DateTime<Utc>>,
    /// The return after a crash brings it back.
    returns: bool,
    /// The old one's handover lies there.
    handover: bool,
}

fn card(f: &Facts) -> AskRaised {
    let time = |t: DateTime<Utc>| match f.now - t < TimeDelta::hours(20) {
        true => t.format("%H:%M UTC").to_string(),
        false => t.format("%-d %b %H:%M UTC").to_string(),
    };
    let host = f.host;
    let unclear = f.vacancy.is_some_and(|v| v.made.is_some());
    let question = match (f.vacancy, f.booted) {
        (Some(_), _) => format!(
            "No coordinator runs on {host} since {}. The old one was ended so that a fresh one \
             could take over, and the fresh one did not start. The fleet looks every minute and \
             starts it by itself as soon as it can.",
            time(f.since)
        ),
        (None, booted) => format!(
            "No coordinator runs on {host}: {}. {}",
            match booted {
                Some(at) => format!(
                    "none was started since the computer came up at {}",
                    time(at)
                ),
                None => format!("there is none since {}", time(f.since)),
            },
            match f.returns {
                true => "The fleet starts it by itself.",
                false => "The fleet does not start one by itself after this.",
            }
        ),
    };
    let context = f.vacancy.map(|v| match unclear {
        true => format!(
            "A start was tried and it cannot be told whether it runs. Look in the workspace \
             \"{COORDINATOR}\" first."
        ),
        false => format!(
            "Why it did not start: {}.",
            v.words.as_deref().unwrap_or("its start failed")
        ),
    });
    // Without a pane named: what stands in the old one may be a person's words.
    let mut says = format!(
        "{}{}open a new, empty pane and run there: {} coordinator {}",
        match f.kind {
            Some(_) => "",
            None => "The fleet cannot say which program ran last. ",
        },
        match f.vacancy {
            Some(_) => format!(
                "To start one yourself, look for a workspace \"{COORDINATOR}\" first; if nothing \
                 runs there, "
            ),
            None => "To start one yourself, ".into(),
        },
        f.fleet,
        f.kind.unwrap_or("<program>"),
    );
    if f.kind.is_none() {
        says += ", with the name of your program";
    }
    if f.handover {
        says += ". Then tell it to read coordinator-handover.md in the fleet's config folder: the \
                 old one's notes, which it does not get by itself";
    }
    if f.vacancy.is_none() {
        says += ". If it was ended on purpose, nothing need be done";
    }
    AskRaised {
        goal_yes: None,
        question,
        options: Vec::new(),
        recommendation: Some(says + "."),
        context,
        cause: Some(cause(host)),
        note_options: vec![],
        not_urgent: false,
        lead: None,
        reference: None,
        rule: Some("only a person can clear it".into()),
        why: Some("Without a coordinator nobody hands out work, and merges may wait.".into()),
        addressee: None,
        passes: vec![],
        merge_yes: None,
        builds: None,
    }
}

impl Host {
    fn seen(&self) -> Seen {
        let read = std::fs::read(self.cfg.data_dir.join(FILE));
        let why = match read.map(|b| serde_json::from_slice(&b)) {
            Ok(Ok(seen)) => return seen,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Seen::default(),
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        };
        eprintln!("agent-fleet host: {FILE}: {why}: taken as empty");
        Seen::default()
    }

    fn set_seen(&self, now: &Seen) {
        let done = serde_json::to_vec(now)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(crate::files::write_private(&self.cfg.data_dir, FILE, &b)?));
        if let Err(e) = done {
            eprintln!("agent-fleet host: {FILE}: {e:#}");
        }
    }

    /// The `agent.up` of the coordinator last up here, and its program, from the log: one that
    /// came and went between two passes was seen by none (#3231). `seen` is the one a pass saw
    /// last, and nothing before it is read.
    fn last_up(&self, s: &State, seen: &str) -> Option<(String, Option<String>)> {
        let ups = self
            .replica
            .lock()
            .unwrap()
            .of_types(&["agent.up"], 0, seen, usize::MAX);
        let ups = match ups {
            Ok(ups) => ups,
            Err(e) => {
                eprintln!("agent-fleet host: the last coordinator is not read: {e:#}");
                return None;
            }
        };
        let ours = ups.into_iter().filter_map(|(_, e)| match e.body {
            Body::Known(Known::AgentUp(up))
                if up.host == self.cfg.host
                    && (s.is_root(&up.agent) || short(&up.agent) == COORDINATOR) =>
            {
                Some((e.id, up.kind))
            }
            _ => None,
        });
        ours.max_by(|a, b| a.0.cmp(&b.0))
    }

    /// The operator's card while this host's coordinator is gone, in whatever way: one for each
    /// time, taken back when one is up. Nothing is said or taken back while the hub is away.
    pub(in crate::host) async fn vacancy_card(&self, dir: &Path) {
        let _one = self.vacancy_said.lock().await;
        if !self.following_hub() {
            return;
        }
        let (Ok(view), Ok(local)) = (self.view(), rotate::read_rotation(dir).await) else {
            return;
        };
        let (s, now) = (&view.state, Utc::now());
        let (vacancy, session, trying) = match &local {
            Rotation::Vacant {
                vacancy, session, ..
            } => (Some(vacancy), session.as_str(), false),
            Rotation::Rotating {
                again: Some(vacancy),
                session,
                ..
            } => (Some(vacancy), session.as_str(), true),
            // An ordinary rotation passes through a gap; its end is looked at.
            Rotation::Rotating { .. } => return,
            _ => (None, "", false),
        };
        let lost = vacancy.map(|v| (v.agent.as_str(), session));
        let mine = cause(&self.cfg.host);
        let open: Vec<&String> = s
            .asks
            .iter()
            .filter(|(_, a)| a.open().and_then(|a| a.cause.as_deref()) == Some(&mine))
            .map(|(id, _)| id)
            .collect();
        let ours = s
            .root_coordinator_holder()
            .and_then(crate::agent_id::agent_place)
            .is_some_and(|(host, _)| host == self.cfg.host);
        let seated = matches!(may_start_coordinator(&self.cfg.data_dir), MayStart::No);
        let up = roots(s, lost)
            .iter()
            .any(|r| vacancy.is_none() || silent(s, r, now).is_none_or(|h| h == self.cfg.host));
        if up || seated || (vacancy.is_none() && !ours) {
            for id in open {
                let body = Known::AskWithdrawn(AskWithdrawn {
                    answer: None,
                    reason: "a coordinator is up".into(),
                    standing: None,
                    quoted: None,
                });
                self.publish(self.presence(body).re(id)).await;
            }
            let known = self.seen();
            let mut seen = Seen {
                gone: None,
                carded: false,
                ..known.clone()
            };
            if let Some(session) = self.local_coordinator_session(&view)
                && let Some(kind) = s.coordinator().and_then(|c| s.agents.get(c))
            {
                seen.session = session;
                seen.kind = kind.kind.clone().unwrap_or_default();
            }
            if seen != known {
                self.set_seen(&seen);
            }
            return;
        }
        let known = self.seen();
        let since = known.gone.unwrap_or(vacancy.map_or(now, |v| v.since));
        let mut seen = Seen {
            gone: Some(since),
            carded: known.carded || !open.is_empty(),
            ..known.clone()
        };
        let away = now - since;
        let due = match vacancy {
            Some(_) => !trying || away >= TRY_QUIET,
            None => away >= CARD_AFTER,
        };
        if due && !seen.carded {
            let (session, kind) = self
                .last_up(s, &seen.session)
                .unwrap_or_else(|| (seen.session.clone(), Some(seen.kind.clone())));
            let last = ulid::Ulid::from_string(&session).ok();
            let last = last.map(|id| DateTime::<Utc>::from(id.datetime()));
            // A start by hand of another program since then: one the log does not show as a
            // coordinator may have run. A restart writes the record anew, with the same program.
            let other_since = match starts::read(&self.cfg.data_dir, &self.agent_id(COORDINATOR)) {
                starts::Read::Found(r) => r.at > last && Some(&r.kind) != kind.as_ref(),
                _ => false,
            };
            let root = s.root_coordinator_holder();
            let can = |kind: &String| !matches!(coordinates(kind), Fit::Refused(_));
            let kind = match vacancy {
                None => kind.filter(|k| !other_since && can(k)),
                // The one a rotation starts.
                Some(_) => Some(crate::setup::ROTATES_TO.into()),
            };
            let fleet = match &self.cfg.mux {
                Mux::Joined(j) => j.command(),
                _ => "agent-fleet".into(),
            };
            let card = card(&Facts {
                host: &self.cfg.host,
                fleet: &fleet,
                kind: kind.as_deref(),
                since,
                now,
                vacancy: vacancy.map(|v| v.as_ref()),
                booted: crate::platform::booted_at().filter(|b| last.is_some_and(|l| l < *b)),
                returns: root.is_some_and(|r| self.comeback_brings(r)),
                handover: rotate::handover_path(dir).exists(),
            });
            seen.carded = self.publish(self.presence(Known::AskRaised(card))).await;
        }
        if known != seen {
            self.set_seen(&seen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{ROOT, Rig};
    use super::*;
    use crate::host::tests::FakeStart;
    use serde_json::json;

    impl Rig {
        /// The cards of this module: open, and all there ever were.
        pub fn cards(&self) -> (Vec<AskRaised>, usize) {
            let all = self.host.replica.lock().unwrap().all().unwrap();
            let raised = all.iter().filter_map(|e| match &e.body {
                Body::Known(Known::AskRaised(a)) if a.cause.as_deref().is_some_and(is_ours) => {
                    Some((e.id.clone(), a.clone()))
                }
                _ => None,
            });
            let raised: Vec<_> = raised.collect();
            let view = self.host.view().unwrap();
            let open = |id: &String| view.state.asks.get(id).is_some_and(|a| a.open().is_some());
            let open = raised.iter().filter(|(id, _)| open(id));
            (open.map(|(_, a)| a.clone()).collect(), raised.len())
        }
    }

    #[tokio::test]
    async fn one_card_stands_through_every_try_until_a_coordinator_is_on_the_record() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start.lock().unwrap() = FakeStart::Fails;
        for _ in 0..4 {
            rig.pass().await;
            let (open, all) = rig.cards();
            assert_eq!((open.len(), all), (1, 1));
            rig.hurry();
        }
        // One that starts and ends at once is no end of it.
        *rig.fake.start.lock().unwrap() = FakeStart::Fleeting;
        rig.pass().await;
        rig.hurry();
        let (open, all) = rig.cards();
        assert_eq!((open.len(), all), (1, 1));
        let why = open[0].context.clone().unwrap();
        assert_eq!(why, "Why it did not start: its start failed.");
        *rig.fake.start.lock().unwrap() = FakeStart::Works;
        rig.pass().await;
        assert_eq!(rig.cards().0.len(), 1, "until the pass that sees it");
        rig.pass().await;
        assert_eq!(rig.cards().0.len(), 0);
    }

    /// Condition B: never silence, also with the lost session still up on the record.
    #[tokio::test]
    async fn what_stands_in_the_way_of_a_start_is_on_the_card() {
        let rig = Rig::vacant(true).await;
        *rig.fake.blind.lock().unwrap() = true;
        rig.pass().await;
        assert_eq!((rig.cards().0.len(), rig.starts()), (1, 0));
        let why = rig.cards().0[0].context.clone().unwrap();
        assert!(
            why.contains(super::super::MUTE),
            "in words, not the error: {why}"
        );
    }

    #[tokio::test]
    async fn no_card_goes_out_until_the_hub_answers() {
        let rig = Rig::vacant(false).await;
        *rig.fake.start.lock().unwrap() = FakeStart::Fails;
        rig.host.pretend_hub(false);
        rig.pass().await;
        assert_eq!(rig.cards().1, 0);
        rig.host.pretend_hub(true);
        rig.pass().await;
        assert_eq!(rig.cards().1, 1, "at the first pass after it");
    }

    #[tokio::test]
    async fn no_card_while_a_coordinator_is_up_elsewhere() {
        let rig = Rig::vacant(false).await;
        rig.root_up("agent:other/s/coordinator", "other", "w:7");
        rig.pass().await;
        assert_eq!(rig.cards().1, 0);
    }

    /// Condition 4: nothing is known of who and where: the card alone.
    #[tokio::test]
    async fn an_older_programs_failure_of_an_unknown_session_gives_the_card_alone() {
        let rig = Rig::up().await;
        *rig.fake.left.lock().unwrap() = true;
        rig.down();
        let since = Utc::now() - TimeDelta::hours(2);
        let file = json!({ "state": "failed", "attempt": 4, "session": "nobody",
            "reason": "gone", "at_shell": true, "at": since });
        std::fs::write(rotate::rotation_path(&rig.cfg), file.to_string()).unwrap();
        rig.host.set_seen(&Seen {
            gone: Some(since),
            ..rig.host.seen()
        });
        rig.pass().await;
        assert_eq!((rig.cards().0.len(), rig.starts()), (1, 0));
    }

    /// No rotation at all: a crash, a person's own `/exit`, a computer switched on in the morning.
    #[tokio::test]
    async fn a_coordinator_gone_in_another_way_gives_one_card_after_five_minutes() {
        let rig = Rig::up().await;
        rig.pass().await;
        assert_eq!(rig.cards().1, 0, "one is up");
        // Not before that pass: the host's own first look at the pane may come late, and would
        // rightly write that the agent left.
        *rig.fake.left.lock().unwrap() = true;
        rig.down();
        rig.pass().await;
        assert_eq!(rig.cards().1, 0, "a restart passes through this");
        let mut seen = rig.host.seen();
        assert_eq!(
            (&seen.session, seen.kind.as_str()),
            (&rig.session, "claude")
        );
        seen.gone = seen.gone.map(|t| t - CARD_AFTER);
        rig.host.set_seen(&seen);
        for _ in 0..3 {
            rig.pass().await;
        }
        let (open, all) = rig.cards();
        assert_eq!((open.len(), all, rig.starts()), (1, 1, 0));
        let says = open[0].recommendation.clone().unwrap();
        // The rig's fleet is named "i".
        assert!(
            says.contains("agent-fleet --instance i coordinator claude"),
            "{says}"
        );
        assert!(
            says.ends_with("If it was ended on purpose, nothing need be done."),
            "{says}"
        );
        assert!(open[0].question.contains("does not start one by itself"));
        rig.root_up("agent:h/s/coordinator", "h", "w:3");
        rig.pass().await;
        assert_eq!(rig.cards().0.len(), 0);
        assert!(rig.host.seen().gone.is_none());
    }

    /// #3231: one of another program that is up and gone between two passes was seen by none,
    /// and is the last all the same. It may have gone before it took the role. Where the card
    /// cannot tell which ran last, as with a start by hand that got no name and no role, no
    /// program is named in its place.
    #[tokio::test]
    async fn the_card_names_the_last_coordinator_up_also_one_no_pass_saw() {
        const NONE: &str = "coordinator <program>, with the name of your program";
        for (agent, kind, by_hand, named) in [
            (ROOT, Some("omp"), false, "coordinator omp."),
            (
                "agent:h/s/coordinator",
                Some("omp"),
                false,
                "coordinator omp.",
            ),
            (ROOT, None, false, NONE),
            ("agent:h/s/w:2", Some("omp"), true, NONE),
        ] {
            let rig = Rig::up().await;
            rig.pass().await;
            *rig.fake.left.lock().unwrap() = true;
            rig.down();
            if by_hand {
                // Written before the program starts, under the coordinator's name.
                let (data, id) = (&rig.host.cfg.data_dir, rig.host.agent_id(COORDINATOR));
                starts::coordinator(data, &id, "omp", &[], &rig.cfg);
            }
            let up = json!({ "agent": agent, "host": "h", "pane": "w:2", "kind": kind,
                "state": "idle" });
            let brief = rig.add(Known::AgentUp(serde_json::from_value(up).unwrap()));
            rig.add(Known::AgentDown(crate::event::AgentDown {
                agent: agent.into(),
                reason: Some("agent left the pane".into()),
                session: Some(brief),
            }));
            rig.pass().await;
            let mut seen = rig.host.seen();
            seen.gone = seen.gone.map(|t| t - CARD_AFTER);
            rig.host.set_seen(&seen);
            rig.pass().await;
            let (open, _) = rig.cards();
            let says = open[0].recommendation.clone().unwrap();
            assert!(says.contains(named), "{agent}: {says}");
        }
    }

    #[tokio::test]
    async fn a_broken_file_of_what_was_seen_is_written_anew() {
        let rig = Rig::up().await;
        std::fs::write(rig.host.cfg.data_dir.join(FILE), "{").unwrap();
        assert!(rig.host.seen() == Seen::default());
        rig.pass().await;
        assert_eq!(rig.host.seen().session, rig.session);
    }

    #[test]
    fn the_card_says_what_holds_on_this_machine() {
        let at = |h, m| {
            let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
            day.and_hms_opt(h, m, 0).unwrap().and_utc()
        };
        let facts = Facts {
            host: "h",
            fleet: "agent-fleet",
            kind: Some("omp"),
            since: at(8, 5),
            now: at(9, 0),
            vacancy: None,
            booted: None,
            returns: false,
            handover: false,
        };
        let gone = card(&facts);
        assert_eq!(
            gone.question,
            "No coordinator runs on h: there is none since 08:05 UTC. The fleet does not start \
             one by itself after this."
        );
        let says = gone.recommendation.unwrap();
        assert!(
            says.contains("run there: agent-fleet coordinator omp."),
            "{says}"
        );
        assert!(
            !says.contains("--pane") && !says.contains("handover"),
            "{says}"
        );
        let booted = card(&Facts {
            booted: Some(at(7, 10)),
            returns: true,
            handover: true,
            ..facts
        });
        assert_eq!(
            booted.question,
            "No coordinator runs on h: none was started since the computer came up at 07:10 UTC. \
             The fleet starts it by itself."
        );
        assert!(
            booted
                .recommendation
                .unwrap()
                .contains("coordinator-handover.md")
        );
        let mut v = Vacancy {
            agent: ROOT.into(),
            pane: "w:1".into(),
            since: at(8, 5),
            reason: "/a/path w:1".into(),
            words: Some("the old one may still run".into()),
            handover: String::new(),
            tries: 1,
            next: None,
            old: None,
            made: None,
        };
        let vacant = |v: &Vacancy| {
            card(&Facts {
                vacancy: Some(v),
                ..facts
            })
        };
        let context = vacant(&v).context.unwrap();
        assert_eq!(context, "Why it did not start: the old one may still run.");
        let says = vacant(&v).recommendation.unwrap();
        assert!(
            says.contains("if nothing runs there, open a new, empty pane"),
            "{says}"
        );
        v.made = Some(rotate::Made {
            pane: "n1:p1".into(),
            workspace: "n1".into(),
        });
        let context = vacant(&v).context.unwrap();
        assert!(
            context.contains("Look in the workspace \"coordinator\" first"),
            "{context}"
        );
    }
}
