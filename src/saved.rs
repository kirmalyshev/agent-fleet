//! The time the fleet saved the person (#2725): how many minutes of their attention one thing of
//! a kind would have taken, and the sum. This is the only place the minutes stand: the page and
//! `stats --did` print what [`Saved::of`] says. They are our estimate, set low, and not measured.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// One kind of thing a person would else have done, and what one takes, in minutes.
///
/// Set low on purpose, in the counts too: a question, a change or a command of an agent that held
/// ONE task counted here is part of that task, whatever else the agent did. So for a lead that
/// lives long too little is counted, never too much.
///
/// A handover and an agent closed have no minutes. If one ever gets them, not both: the agent that
/// is handed over is closed afterwards and stands in both rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    /// To hand a task to an agent and to look once at how it ended: a card is answered about two
    /// minutes after it comes, by one who is at the board.
    Task,
    /// To read an agent's question and answer it: the same.
    Question,
    /// To see what is wrong with a change and say so: at least as much as answering a question.
    SentBack,
    /// To notice that a command hangs and end it: nothing to read or write.
    Hung,
    /// A kind a newer hub counts: an older command reads the rest of the answer all the same, and
    /// the line's own `each` and the hub's sum say what it took. Never written.
    #[serde(other)]
    Other,
}

impl What {
    pub const ALL: [What; 4] = [Self::Task, Self::Question, Self::SentBack, Self::Hung];

    pub fn minutes(self) -> u64 {
        match self {
            Self::Task | Self::Question | Self::SentBack => 2,
            Self::Hung => 1,
            Self::Other => 0,
        }
    }
}

/// Before this day the log does not hold all four kinds: a question that a lead passed on is
/// recorded from here, and with a card of a task unknown the sum would come out too high.
pub fn first_day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 27).expect("a day of the calendar")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub what: What,
    pub n: u64,
    /// Minutes for one.
    pub each: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// Only the kinds there are.
    pub lines: Vec<Line>,
    pub minutes: u64,
    /// The day it counts from, where the period begins earlier: it stands beside the number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<NaiveDate>,
}

impl Saved {
    /// The sum of what `count` says of each kind, or none where it is under one minute: no box,
    /// and never a zero.
    pub fn of(count: impl Fn(What) -> u64, since: Option<NaiveDate>) -> Option<Self> {
        let lines: Vec<Line> = What::ALL
            .into_iter()
            .map(|what| Line {
                what,
                n: count(what),
                each: what.minutes(),
            })
            .filter(|l| l.n > 0)
            .collect();
        let minutes = lines.iter().map(|l| l.n * l.each).sum();
        (minutes > 0).then_some(Self {
            lines,
            minutes,
            since,
        })
    }

    /// In hours from one hour on, before that in minutes; rounded down.
    pub fn words(&self) -> String {
        let (n, unit) = match self.minutes / 60 {
            0 => (self.minutes, "minute"),
            hours => (hours, "hour"),
        };
        format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
    }

    /// `words`, with the day it counts from beside it.
    pub fn beside(&self) -> String {
        let since = self.since.map(|d| format!(" since {}", d.format("%-d %B")));
        format!("{}{}", self.words(), since.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hung(n: u64) -> Option<Saved> {
        Saved::of(|w| if w == What::Hung { n } else { 0 }, None)
    }

    #[test]
    fn the_time_is_rounded_down_and_never_a_zero() {
        assert_eq!(hung(0), None);
        for (minutes, words) in [
            (1, "1 minute"),
            (59, "59 minutes"),
            (60, "1 hour"),
            (119, "1 hour"),
            (120, "2 hours"),
        ] {
            assert_eq!(hung(minutes).unwrap().words(), words);
        }
    }

    #[test]
    fn the_lines_add_up_and_a_kind_with_none_has_no_line() {
        let s = Saved::of(
            |w| match w {
                What::Task => 5,
                What::Question => 0,
                What::SentBack => 3,
                What::Hung => 7,
                What::Other => 0,
            },
            None,
        )
        .unwrap();
        assert_eq!(s.lines.len(), 3);
        assert_eq!(s.minutes, 5 * 2 + 3 * 2 + 7);
        assert_eq!(s.minutes, s.lines.iter().map(|l| l.n * l.each).sum::<u64>());
    }

    /// The hub and the hosts update at different times: a kind this binary does not know must not
    /// cost the whole answer, and the sum is the hub's.
    #[test]
    fn a_kind_of_a_newer_hub_is_read_and_its_sum_kept() {
        let newer = r#"{"lines":[{"what":"hung","n":3,"each":1},{"what":"made_up","n":4,"each":30}],"minutes":123}"#;
        let s: Saved = serde_json::from_str(newer).unwrap();
        assert_eq!(s.lines[0].what, What::Hung);
        assert_eq!((s.lines[1].what, s.lines[1].each), (What::Other, 30));
        assert_eq!(s.words(), "2 hours");
        assert!(!What::ALL.contains(&What::Other), "no hub writes it");
    }

    /// The operator said yes to these: another number is a decision, not a mend.
    #[test]
    fn the_minutes_are_those_agreed() {
        assert_eq!(What::ALL.map(What::minutes), [2, 2, 2, 1]);
    }

    #[test]
    fn the_day_it_counts_from_stands_beside_the_number() {
        let mut s = hung(130).unwrap();
        assert_eq!(s.beside(), "2 hours");
        s.since = Some(first_day());
        assert_eq!(s.beside(), "2 hours since 27 December");
    }
}
