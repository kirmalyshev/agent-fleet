//! Who comes back after the multiplexer's server ended, how, and in what order (#2215): one
//! table over what is known of each agent. No I/O, no clock; `host/comeback.rs` gathers the
//! facts and the log shows the answer. Nothing here starts anything.

use serde::{Deserialize, Serialize};

use crate::seat::MayStart;
use crate::starts::{Origin, Read, Source};

/// The order of a return: who is brought back first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rank {
    Coordinator,
    Lead,
    ImplementationLead,
    /// Any other with an open task it can go on with.
    Working,
    /// Any other whose open tasks all wait on a question or a blocker.
    Waiting,
    Other,
}

/// What is in the pane it was in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spot {
    Shell,
    /// The pane is gone, or another program sits there.
    Taken,
}

/// Whether its session runs, somewhere, by the panes' processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Runs {
    Yes,
    No,
    /// Not known, with why. It never means "start it".
    Unknown(String),
}

pub(crate) struct Facts<'a> {
    /// Why it is not one of those to come back: retired, ended before the server did.
    pub(crate) ended: Option<&'a str>,
    pub(crate) record: &'a Read,
    /// Why its profile cannot be started from as it reads now.
    pub(crate) profile: Option<String>,
    /// Whether its program has a way to resume a session.
    pub(crate) resumes: bool,
    /// Whether its session's transcript is there to resume; `None`: not known.
    pub(crate) transcript: Option<bool>,
    /// The coordinator's seat; asked for an agent started from `[coordinator]` only.
    pub(crate) seat: MayStart,
    pub(crate) runs: Runs,
    /// The last session seen under the name is not the one proved the fleet's.
    pub(crate) moved: bool,
    pub(crate) spot: Spot,
    /// Why its multiplexer would refuse to start it under its name, with the way by hand.
    pub(crate) name: Option<String>,
    /// The folder it worked in, when that is proved gone: what took its record with it.
    pub(crate) gone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Way {
    SamePane,
    NewPane,
    /// Its session runs: nothing to start.
    Runs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Back(Way),
    /// Rightly not brought back.
    Stays(String),
    /// It should come back and the fleet cannot: somebody has to hear of it.
    Cannot(String),
}

pub(crate) fn decide(f: &Facts) -> Verdict {
    use Verdict::{Back, Cannot, Stays};
    if let Some(why) = f.ended {
        return Stays(why.into());
    }
    let record = match f.record {
        Read::Found(r) => r,
        Read::Missing => {
            return Cannot(match &f.gone {
                Some(folder) => format!("its folder is gone: {folder}"),
                None => "it has no start record".into(),
            });
        }
        Read::Unreadable(why) => {
            return Cannot(format!("its start record cannot be read: {why}"));
        }
    };
    match record.origin {
        Origin::Fleet | Origin::TakenIn { may_return: true } => {}
        Origin::TakenIn { may_return: false } => {
            return Stays("taken in, and nobody agreed to a return".into());
        }
        Origin::Unknown => return Cannot("its record says not whose it is".into()),
    }
    if record.fleet_session.is_none() {
        return Cannot("no session of it was ever proved the fleet's".into());
    }
    match &f.runs {
        Runs::Yes => return Back(Way::Runs),
        Runs::Unknown(why) => return Cannot(format!("whether it runs is not known: {why}")),
        Runs::No => {}
    }
    // After `/clear` the record names the old conversation until the new one is proved.
    if f.moved {
        return Cannot("the session last seen under its name is not the one proved".into());
    }
    match record.source {
        Source::Unknown => {
            return Cannot("its record says not what it was started from".into());
        }
        Source::Coordinator => match &f.seat {
            MayStart::Yes => {}
            MayStart::No => return Stays("the coordinator sits in a chat".into()),
            MayStart::Unreadable(why) | MayStart::Unproved(why) => return Cannot(why.clone()),
        },
        Source::Profile { .. } => {}
    }
    if let Some(why) = &f.profile {
        return Cannot(why.clone());
    }
    if !f.resumes {
        return Cannot(format!("{} cannot resume a session", record.kind));
    }
    if f.transcript == Some(false) {
        return Cannot("its session has no transcript (one with no first message yet has none), so it cannot be resumed".into());
    }
    if record.mux != "herdr" {
        return Cannot(format!("on {} a return is not built yet", record.mux));
    }
    // Last: the way by hand is for one the fleet would have started itself.
    if let Some(why) = &f.name {
        return Cannot(why.clone());
    }
    Back(match f.spot {
        Spot::Shell => Way::SamePane,
        Spot::Taken => Way::NewPane,
    })
}

/// One agent of the answer.
pub(crate) struct Line {
    pub(crate) rank: Rank,
    pub(crate) agent: String,
    pub(crate) verdict: Verdict,
    /// Its open tasks, and what blocks them.
    pub(crate) tasks: Vec<String>,
    pub(crate) blockers: Vec<String>,
    /// Booked lost at its shell after the server changed: it may have been ended by a person.
    pub(crate) at_shell: bool,
}

/// The whole answer as one block of the log: those to come back first, in their order.
pub(crate) fn block(mut all: Vec<Line>) -> String {
    all.sort_by(|a, b| {
        let out = |l: &Line| !matches!(l.verdict, Verdict::Back(_));
        (out(a), a.rank, &a.agent).cmp(&(out(b), b.rank, &b.agent))
    });
    let mut place = 0;
    let lines = all.iter().map(|line| {
        let Line { agent, verdict, .. } = line;
        let mut with = String::new();
        for (name, list) in [("tasks", &line.tasks), ("blocked by", &line.blockers)] {
            if !list.is_empty() {
                with.push_str(&format!("; {name}: {}", list.join(", ")));
            }
        }
        if line.at_shell {
            with.push_str("; booked lost at its shell, so a person may have ended it");
        }
        let rank = match line.rank {
            Rank::Coordinator => "coordinator",
            Rank::Lead => "lead",
            Rank::ImplementationLead => "implementation lead",
            Rank::Working => "open work",
            Rank::Waiting => "open work that waits",
            Rank::Other => "no open work",
        };
        let what = match verdict {
            Verdict::Back(way) => {
                place += 1;
                let way = match way {
                    Way::SamePane => "same pane",
                    Way::NewPane => "new pane",
                    Way::Runs => "runs already",
                };
                return format!("  {place:>3}. {agent} ({rank}): {way}{with}");
            }
            Verdict::Stays(why) => format!("stays away: {why}"),
            Verdict::Cannot(why) => format!("NOT: {why}"),
        };
        format!("    -. {agent} ({rank}): {what}{with}")
    });
    lines.collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::starts::Record;

    fn record() -> Record {
        Record {
            kind: "claude".into(),
            origin: Origin::Fleet,
            fleet_session: Some("s".into()),
            source: Source::Profile {
                profile: "p".into(),
                repo: "o/r".into(),
            },
            mux: "herdr".into(),
            ..Default::default()
        }
    }

    fn of(change: impl FnOnce(&mut Record)) -> Read {
        let mut r = record();
        change(&mut r);
        Read::Found(Box::new(r))
    }

    fn facts(record: &Read) -> Facts<'_> {
        Facts {
            ended: None,
            record,
            profile: None,
            resumes: true,
            seat: MayStart::Yes,
            transcript: None,
            runs: Runs::No,
            moved: false,
            spot: Spot::Shell,
            gone: None,
            name: None,
        }
    }

    #[test]
    fn one_the_multiplexer_will_not_name_is_said_unless_it_runs() {
        let ok = of(|_| {});
        let bad = || Facts {
            name: Some("by hand".into()),
            ..facts(&ok)
        };
        assert_eq!(decide(&bad()), Verdict::Cannot("by hand".into()));
        // What keeps the fleet from starting it says so itself: the way by hand would not do.
        let moved = Facts {
            moved: true,
            ..bad()
        };
        assert!(matches!(decide(&moved), Verdict::Cannot(why) if why.contains("last seen")));
        let untold = Facts {
            transcript: Some(false),
            ..bad()
        };
        assert!(matches!(decide(&untold), Verdict::Cannot(why) if why.contains("no transcript")));
        let runs = Facts {
            runs: Runs::Yes,
            ..bad()
        };
        assert_eq!(decide(&runs), Verdict::Back(Way::Runs));
    }

    #[test]
    fn one_whose_name_moved_to_another_session_is_held_unless_the_proved_one_runs() {
        let ok = of(|_| {});
        let moved = Facts {
            moved: true,
            ..facts(&ok)
        };
        assert!(matches!(decide(&moved), Verdict::Cannot(why) if why.contains("last seen")));
        let runs = Facts {
            runs: Runs::Yes,
            ..moved
        };
        assert_eq!(decide(&runs), Verdict::Back(Way::Runs));
    }

    #[test]
    fn who_comes_back_and_how() {
        use Verdict::{Back, Stays};
        let ok = of(|_| {});
        assert_eq!(decide(&facts(&ok)), Back(Way::SamePane));
        let taken = Facts {
            spot: Spot::Taken,
            ..facts(&ok)
        };
        assert_eq!(decide(&taken), Back(Way::NewPane));
        let runs = Facts {
            runs: Runs::Yes,
            spot: Spot::Taken,
            ..facts(&ok)
        };
        assert_eq!(decide(&runs), Back(Way::Runs));
        let unsure = Facts {
            runs: Runs::Unknown("no list".into()),
            ..facts(&ok)
        };
        assert_eq!(
            decide(&unsure),
            Verdict::Cannot("whether it runs is not known: no list".into())
        );
        let ended = Facts {
            ended: Some("retired"),
            runs: Runs::Yes,
            ..facts(&ok)
        };
        assert_eq!(decide(&ended), Stays("retired".into()));
        let coordinator = of(|r| r.source = Source::Coordinator);
        let chat = Facts {
            seat: MayStart::No,
            ..facts(&coordinator)
        };
        assert!(matches!(decide(&chat), Stays(_)));
        let not_asked = of(|r| r.origin = Origin::TakenIn { may_return: false });
        assert!(matches!(decide(&facts(&not_asked)), Stays(_)));
        let agreed = of(|r| r.origin = Origin::TakenIn { may_return: true });
        assert_eq!(decide(&facts(&agreed)), Back(Way::SamePane));
    }

    #[test]
    fn one_whose_folder_took_its_record_says_the_folder() {
        let gone = Facts {
            gone: Some("/w/tree".into()),
            ..facts(&Read::Missing)
        };
        let why = "its folder is gone: /w/tree".to_string();
        assert_eq!(decide(&gone), Verdict::Cannot(why));
    }

    #[test]
    fn what_cannot_come_back_says_why() {
        let broken = [
            (Read::Missing, "no start record"),
            (Read::Unreadable("torn".into()), "torn"),
            (of(|r| r.origin = Origin::Unknown), "whose"),
            (of(|r| r.fleet_session = None), "ever proved"),
            (of(|r| r.source = Source::Unknown), "started from"),
            (of(|r| r.mux = "tmux".into()), "not built"),
        ];
        for (record, part) in &broken {
            let got = decide(&facts(record));
            assert!(
                matches!(&got, Verdict::Cannot(why) if why.contains(part)),
                "{part}: {got:?}"
            );
        }
        let ok = of(|_| {});
        let profile = Facts {
            profile: Some("its profile cannot be read".into()),
            ..facts(&ok)
        };
        assert!(matches!(decide(&profile), Verdict::Cannot(_)));
        let mute = Facts {
            resumes: false,
            ..facts(&ok)
        };
        assert!(matches!(decide(&mute), Verdict::Cannot(_)));
        let coordinator = of(|r| r.source = Source::Coordinator);
        let unread = Facts {
            seat: MayStart::Unreadable("bad seat".into()),
            ..facts(&coordinator)
        };
        assert_eq!(decide(&unread), Verdict::Cannot("bad seat".into()));
        // #2409: held with the reason, which the report says once.
        let unproved = Facts {
            seat: MayStart::Unproved("may still run".into()),
            ..facts(&coordinator)
        };
        assert_eq!(decide(&unproved), Verdict::Cannot("may still run".into()));
    }

    #[test]
    fn a_session_without_a_transcript_is_held() {
        let ok = of(|_| {});
        let said = |transcript, runs| {
            decide(&Facts {
                transcript,
                runs,
                ..facts(&ok)
            })
        };
        assert!(matches!(said(Some(false), Runs::No), Verdict::Cannot(why)
            if why.contains("has no transcript")));
        for found in [None, Some(true)] {
            assert_eq!(said(found, Runs::No), Verdict::Back(Way::SamePane));
        }
        // One that runs has its conversation, whatever the disk says.
        assert_eq!(said(Some(false), Runs::Yes), Verdict::Back(Way::Runs));
    }

    #[test]
    fn the_block_has_those_to_come_back_first_and_in_order() {
        let line = |rank, agent: &str, verdict| Line {
            rank,
            agent: agent.into(),
            verdict,
            tasks: Vec::new(),
            blockers: Vec::new(),
            at_shell: false,
        };
        let mut all = vec![
            line(Rank::Other, "d", Verdict::Back(Way::Runs)),
            line(Rank::Lead, "x", Verdict::Cannot("why".into())),
            line(Rank::Working, "c", Verdict::Back(Way::NewPane)),
            line(Rank::Coordinator, "z", Verdict::Back(Way::SamePane)),
            line(Rank::Lead, "b", Verdict::Back(Way::SamePane)),
            line(Rank::Other, "a", Verdict::Stays("retired".into())),
        ];
        all[2].tasks = vec!["task:p/1".into(), "task:p/2".into()];
        all[2].blockers = vec!["a review".into()];
        let got = block(all);
        assert_eq!(
            got,
            "    1. z (coordinator): same pane\n    2. b (lead): same pane\n    \
             3. c (open work): new pane; tasks: task:p/1, task:p/2; blocked by: a review\n    4. d (no open work): runs already\n    \
             -. x (lead): NOT: why\n    -. a (no open work): stays away: retired"
        );
    }
}
