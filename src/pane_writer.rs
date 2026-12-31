//! What a machine remembers of a page that types into one of its panes (#2879): up to which input
//! all is settled, and what the one call under way is. After a cut the page sends again what has
//! no answer, and nothing is typed twice. Two tables, no I/O and no clock.

/// The inputs of one write, by the page's numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) first: u64,
    pub(crate) last: u64,
}

/// Why the call under way is not made again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Again {
    May,
    LineGone,
    /// It wins over a line that is gone: what waited through a sleep is refused, not sent again.
    Slept,
}

/// One call: a number that rises with every try for the life of the name, so that a late word of
/// another never fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Call {
    pub(crate) id: u64,
    pub(crate) span: Span,
    /// The page's socket it came on.
    pub(crate) line: u64,
    /// An earlier try of it may have arrived.
    pub(crate) maybe: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Writer {
    /// All up to `settled` has its answer.
    Idle {
        settled: u64,
    },
    Writing {
        call: Call,
        again: Again,
    },
    /// Nothing of the last try was sent, or the multiplexer types it only once: tried again soon.
    Held {
        call: Call,
    },
    /// Something was not typed, or perhaps not: nothing is, until the page says that it heard.
    GivenUp {
        settled: u64,
    },
    /// The page needs a new name.
    Stopped {
        settled: u64,
        why: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// The next inputs. `late`: too old to be typed.
    Take {
        span: Span,
        line: u64,
        late: bool,
    },
    /// The page knows of everything up to `n`, a gap included.
    Heard {
        n: u64,
        line: u64,
    },
    Typed {
        id: u64,
    },
    /// The pane, its multiplexer or a question on its screen says no.
    Refused {
        id: u64,
    },
    /// Surely nothing of it was sent.
    Unsent {
        id: u64,
    },
    /// It may have arrived. `once`: the multiplexer types it only once however often it is made.
    Unsure {
        id: u64,
        once: bool,
    },
    /// Its time was over with no answer.
    Unanswered {
        id: u64,
    },
    Retry,
    TimeOver,
    LineGone {
        line: u64,
    },
    /// The machine slept.
    Slept,
    /// Typing ended here: revoked, turned off, or another agent or terminal.
    Stop {
        why: String,
    },
}

/// What a move says to the page of the inputs it settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Told {
    Typed,
    NotSent,
    MayHaveArrived,
    TooLate,
}

impl Told {
    /// Of a call that ends with nothing sent by its last try.
    fn unsent(call: &Call) -> Told {
        match call.maybe {
            true => Told::MayHaveArrived,
            false => Told::NotSent,
        }
    }
}

/// A move: the next state, and what it says of which inputs.
type Move = (Writer, Option<(Span, Told)>);

impl Writer {
    /// `newest`: the page's socket that counts. `id`: the number of the call that a move starts.
    /// `None`: the event changes nothing.
    fn next(&self, newest: Option<u64>, id: u64, event: &Event) -> Option<Move> {
        use Event as E;
        let counts = |line: &u64| newest == Some(*line);
        let gave_up = |span: Span, told| {
            let settled = span.last;
            Some((Writer::GivenUp { settled }, Some((span, told))))
        };
        let stopped = |settled, why: &String, told| {
            let why = why.clone();
            Some((Writer::Stopped { settled, why }, told))
        };
        // A hole before it was not typed either: what settles has its end said, whole.
        let from = |settled: &u64, span: &Span| Span {
            first: settled + 1,
            last: span.last,
        };
        // The page still has it, and sends it again.
        let given_back = |call: &Call| {
            let settled = call.span.first - 1;
            Some((Writer::Idle { settled }, None))
        };
        match (self, event) {
            (Writer::Idle { settled }, E::Take { span, line, late })
                if counts(line) && span.first > *settled =>
            {
                if span.first != settled + 1 {
                    return gave_up(from(settled, span), Told::NotSent);
                }
                if *late {
                    return gave_up(*span, Told::TooLate);
                }
                let call = Call {
                    id,
                    span: *span,
                    line: *line,
                    maybe: false,
                };
                let again = Again::May;
                Some((Writer::Writing { call, again }, None))
            }
            (Writer::GivenUp { settled }, E::Take { span, line, .. })
                if counts(line) && span.last > *settled =>
            {
                gave_up(from(settled, span), Told::NotSent)
            }
            (Writer::Idle { settled } | Writer::GivenUp { settled }, E::Heard { n, line })
                if counts(line) && n >= settled =>
            {
                Some((Writer::Idle { settled: *n }, None))
            }
            (Writer::Stopped { settled, why }, E::Take { span, line, .. })
                if counts(line) && span.last > *settled =>
            {
                stopped(span.last, why, Some((from(settled, span), Told::NotSent)))
            }

            (Writer::Writing { call, .. }, E::Typed { id }) if *id == call.id => {
                let settled = call.span.last;
                Some((Writer::Idle { settled }, Some((call.span, Told::Typed))))
            }
            (Writer::Writing { call, .. }, E::Refused { id }) if *id == call.id => {
                gave_up(call.span, Told::unsent(call))
            }
            (Writer::Writing { call, again }, E::Unsent { id }) if *id == call.id => match again {
                Again::May => Some((Writer::Held { call: *call }, None)),
                Again::LineGone if !call.maybe => given_back(call),
                Again::LineGone | Again::Slept => gave_up(call.span, Told::unsent(call)),
            },
            (Writer::Writing { call, again }, E::Unsure { id, once }) if *id == call.id => {
                if *once && *again == Again::May {
                    let call = Call {
                        maybe: true,
                        ..*call
                    };
                    return Some((Writer::Held { call }, None));
                }
                gave_up(call.span, Told::MayHaveArrived)
            }
            (Writer::Writing { call, .. }, E::Unanswered { id }) if *id == call.id => {
                gave_up(call.span, Told::MayHaveArrived)
            }
            (
                Writer::Writing {
                    call,
                    again: Again::May,
                },
                E::LineGone { line },
            ) if *line == call.line => {
                let again = Again::LineGone;
                Some((Writer::Writing { call: *call, again }, None))
            }
            (
                Writer::Writing {
                    call,
                    again: Again::May | Again::LineGone,
                },
                E::Slept,
            ) => {
                let again = Again::Slept;
                Some((Writer::Writing { call: *call, again }, None))
            }

            (Writer::Held { call }, E::Retry) => {
                let again = Again::May;
                Some((
                    Writer::Writing {
                        call: Call { id, ..*call },
                        again,
                    },
                    None,
                ))
            }
            (Writer::Held { call }, E::TimeOver | E::Slept) => {
                gave_up(call.span, Told::unsent(call))
            }
            (Writer::Held { call }, E::LineGone { line }) if *line == call.line => {
                match call.maybe {
                    false => given_back(call),
                    true => gave_up(call.span, Told::MayHaveArrived),
                }
            }

            (Writer::Idle { settled } | Writer::GivenUp { settled }, E::Stop { why }) => {
                stopped(*settled, why, None)
            }
            (Writer::Writing { call, .. }, E::Stop { why }) => {
                let told = (call.span, Told::MayHaveArrived);
                stopped(call.span.last, why, Some(told))
            }
            (Writer::Held { call }, E::Stop { why }) => {
                let told = (call.span, Told::unsent(call));
                stopped(call.span.last, why, Some(told))
            }
            _ => None,
        }
    }
}

/// Which of a page's sockets counts. The page numbers them, and a word of an older one changes
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Line {
    Open {
        line: u64,
    },
    /// `since`: of the caller's clock.
    Away {
        line: u64,
        since: u64,
    },
    Forgotten,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineEvent {
    Opened {
        line: u64,
    },
    Closed {
        line: u64,
        at: u64,
    },
    /// Nobody came back for long enough. `busy`: a call is under way.
    Old {
        busy: bool,
    },
}

impl Line {
    fn next(self, event: LineEvent) -> Option<Line> {
        use LineEvent as E;
        match (self, event) {
            (Line::Open { line: old } | Line::Away { line: old, .. }, E::Opened { line })
                if line > old =>
            {
                Some(Line::Open { line })
            }
            (Line::Open { line: open }, E::Closed { line, at }) if line == open => {
                Some(Line::Away { line, since: at })
            }
            (Line::Away { .. }, E::Old { busy: false }) => Some(Line::Forgotten),
            _ => None,
        }
    }

    fn open(self) -> Option<u64> {
        match self {
            Line::Open { line } => Some(line),
            Line::Away { .. } | Line::Forgotten => None,
        }
    }
}

/// One page's name on one pane: the only writer of both values.
#[derive(Debug)]
pub(crate) struct Page {
    writer: Writer,
    line: Line,
    /// The number of the last call.
    calls: u64,
}

impl Page {
    /// A name that is not known, on the socket `line`. `sent`: the newest number the page has
    /// sent; `ended`: up to where each has its end. One without an end may have arrived, and
    /// what comes after it waits for the page to know of that gap.
    pub(crate) fn new(line: u64, sent: u64, ended: u64) -> Page {
        let writer = match ended >= sent {
            true => Writer::Idle { settled: sent },
            false => Writer::GivenUp { settled: sent },
        };
        Page {
            writer,
            line: Line::Open { line },
            calls: 0,
        }
    }

    pub(crate) fn writer(&self) -> &Writer {
        &self.writer
    }

    pub(crate) fn line(&self) -> Line {
        self.line
    }

    /// `Err`: the event changes nothing.
    pub(crate) fn step(&mut self, event: Event) -> Result<Option<(Span, Told)>, Event> {
        let id = self.calls + 1;
        let Some((next, told)) = self.writer.next(self.line.open(), id, &event) else {
            return Err(event);
        };
        if let Writer::Writing { call, .. } = &next {
            self.calls = self.calls.max(call.id);
        }
        self.writer = next;
        Ok(told)
    }

    /// Of a socket that opened or closed, or a name that nobody came back to. The writer hears of
    /// the socket that is gone by it.
    pub(crate) fn line_step(
        &mut self,
        event: LineEvent,
    ) -> Result<Option<(Span, Told)>, LineEvent> {
        let before = self.line.open();
        self.line = self.line.next(event).ok_or(event)?;
        match before {
            Some(line) if self.line.open() != before => {
                Ok(self.step(Event::LineGone { line }).unwrap_or(None))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPAN: Span = Span { first: 5, last: 7 };
    /// The socket that counts, and the call under way.
    const LINE: u64 = 3;
    const ID: u64 = 9;

    fn call(maybe: bool) -> Call {
        Call {
            id: ID,
            span: SPAN,
            line: LINE,
            maybe,
        }
    }

    fn stopped() -> Writer {
        let why = "off".into();
        Writer::Stopped { settled: 4, why }
    }

    fn states() -> Vec<(&'static str, Writer)> {
        let writing = |maybe, again| Writer::Writing {
            call: call(maybe),
            again,
        };
        vec![
            ("idle", Writer::Idle { settled: 4 }),
            ("writing", writing(false, Again::May)),
            ("writing maybe", writing(true, Again::May)),
            ("writing gone", writing(false, Again::LineGone)),
            ("writing gone maybe", writing(true, Again::LineGone)),
            ("writing slept", writing(false, Again::Slept)),
            ("writing slept maybe", writing(true, Again::Slept)),
            ("held", Writer::Held { call: call(false) }),
            ("held maybe", Writer::Held { call: call(true) }),
            ("given up", Writer::GivenUp { settled: 4 }),
            ("stopped", stopped()),
        ]
    }

    fn events() -> Vec<(&'static str, Event)> {
        let take = |first, last, line, late| Event::Take {
            span: Span { first, last },
            line,
            late,
        };
        vec![
            ("take", take(5, 7, LINE, false)),
            ("take late", take(5, 7, LINE, true)),
            ("take hole", take(6, 7, LINE, false)),
            ("take settled", take(3, 4, LINE, false)),
            ("take old line", take(5, 7, LINE - 1, false)),
            ("heard", Event::Heard { n: 4, line: LINE }),
            ("heard more", Event::Heard { n: 8, line: LINE }),
            ("heard less", Event::Heard { n: 3, line: LINE }),
            (
                "heard old line",
                Event::Heard {
                    n: 8,
                    line: LINE - 1,
                },
            ),
            ("typed", Event::Typed { id: ID }),
            ("typed late", Event::Typed { id: ID - 1 }),
            ("refused", Event::Refused { id: ID }),
            ("refused late", Event::Refused { id: ID - 1 }),
            ("unsent", Event::Unsent { id: ID }),
            ("unsent late", Event::Unsent { id: ID - 1 }),
            (
                "unsure",
                Event::Unsure {
                    id: ID,
                    once: false,
                },
            ),
            ("unsure once", Event::Unsure { id: ID, once: true }),
            (
                "unsure late",
                Event::Unsure {
                    id: ID - 1,
                    once: true,
                },
            ),
            ("unanswered", Event::Unanswered { id: ID }),
            ("unanswered late", Event::Unanswered { id: ID - 1 }),
            ("retry", Event::Retry),
            ("time over", Event::TimeOver),
            ("line gone", Event::LineGone { line: LINE }),
            ("old line gone", Event::LineGone { line: LINE - 1 }),
            ("slept", Event::Slept),
            ("stop", Event::Stop { why: "off".into() }),
        ]
    }

    /// Written by hand: state, event, next state, what the page is told.
    const LEGAL: &[(&str, &str, &str, &str)] = &[
        ("idle", "take", "writing 10", ""),
        ("idle", "take late", "given up 7", "5-7 too late"),
        ("idle", "take hole", "given up 7", "5-7 not sent"),
        ("idle", "heard", "idle 4", ""),
        ("idle", "heard more", "idle 8", ""),
        ("idle", "stop", "stopped 4", ""),
        ("writing", "typed", "idle 7", "5-7 typed"),
        ("writing", "refused", "given up 7", "5-7 not sent"),
        ("writing", "unsent", "held", ""),
        ("writing", "unsure", "given up 7", "5-7 maybe"),
        ("writing", "unsure once", "held maybe", ""),
        ("writing", "unanswered", "given up 7", "5-7 maybe"),
        ("writing", "line gone", "writing gone", ""),
        ("writing", "slept", "writing slept", ""),
        ("writing", "stop", "stopped 7", "5-7 maybe"),
        ("writing maybe", "typed", "idle 7", "5-7 typed"),
        ("writing maybe", "refused", "given up 7", "5-7 maybe"),
        ("writing maybe", "unsent", "held maybe", ""),
        ("writing maybe", "unsure", "given up 7", "5-7 maybe"),
        ("writing maybe", "unsure once", "held maybe", ""),
        ("writing maybe", "unanswered", "given up 7", "5-7 maybe"),
        ("writing maybe", "line gone", "writing gone maybe", ""),
        ("writing maybe", "slept", "writing slept maybe", ""),
        ("writing maybe", "stop", "stopped 7", "5-7 maybe"),
        ("writing gone", "typed", "idle 7", "5-7 typed"),
        ("writing gone", "refused", "given up 7", "5-7 not sent"),
        ("writing gone", "unsent", "idle 4", ""),
        ("writing gone", "unsure", "given up 7", "5-7 maybe"),
        ("writing gone", "unsure once", "given up 7", "5-7 maybe"),
        ("writing gone", "unanswered", "given up 7", "5-7 maybe"),
        ("writing gone", "slept", "writing slept", ""),
        ("writing gone", "stop", "stopped 7", "5-7 maybe"),
        ("writing gone maybe", "typed", "idle 7", "5-7 typed"),
        ("writing gone maybe", "refused", "given up 7", "5-7 maybe"),
        ("writing gone maybe", "unsent", "given up 7", "5-7 maybe"),
        ("writing gone maybe", "unsure", "given up 7", "5-7 maybe"),
        (
            "writing gone maybe",
            "unsure once",
            "given up 7",
            "5-7 maybe",
        ),
        (
            "writing gone maybe",
            "unanswered",
            "given up 7",
            "5-7 maybe",
        ),
        ("writing gone maybe", "slept", "writing slept maybe", ""),
        ("writing gone maybe", "stop", "stopped 7", "5-7 maybe"),
        ("writing slept", "typed", "idle 7", "5-7 typed"),
        ("writing slept", "refused", "given up 7", "5-7 not sent"),
        ("writing slept", "unsent", "given up 7", "5-7 not sent"),
        ("writing slept", "unsure", "given up 7", "5-7 maybe"),
        ("writing slept", "unsure once", "given up 7", "5-7 maybe"),
        ("writing slept", "unanswered", "given up 7", "5-7 maybe"),
        ("writing slept", "stop", "stopped 7", "5-7 maybe"),
        ("writing slept maybe", "typed", "idle 7", "5-7 typed"),
        ("writing slept maybe", "refused", "given up 7", "5-7 maybe"),
        ("writing slept maybe", "unsent", "given up 7", "5-7 maybe"),
        ("writing slept maybe", "unsure", "given up 7", "5-7 maybe"),
        (
            "writing slept maybe",
            "unsure once",
            "given up 7",
            "5-7 maybe",
        ),
        (
            "writing slept maybe",
            "unanswered",
            "given up 7",
            "5-7 maybe",
        ),
        ("writing slept maybe", "stop", "stopped 7", "5-7 maybe"),
        ("held", "retry", "writing 10", ""),
        ("held", "time over", "given up 7", "5-7 not sent"),
        ("held", "slept", "given up 7", "5-7 not sent"),
        ("held", "line gone", "idle 4", ""),
        ("held", "stop", "stopped 7", "5-7 not sent"),
        ("held maybe", "retry", "writing 10 maybe", ""),
        ("held maybe", "time over", "given up 7", "5-7 maybe"),
        ("held maybe", "slept", "given up 7", "5-7 maybe"),
        ("held maybe", "line gone", "given up 7", "5-7 maybe"),
        ("held maybe", "stop", "stopped 7", "5-7 maybe"),
        ("given up", "take", "given up 7", "5-7 not sent"),
        ("given up", "take late", "given up 7", "5-7 not sent"),
        ("given up", "take hole", "given up 7", "5-7 not sent"),
        ("given up", "heard", "idle 4", ""),
        ("given up", "heard more", "idle 8", ""),
        ("given up", "stop", "stopped 4", ""),
        ("stopped", "take", "stopped 7", "5-7 not sent"),
        ("stopped", "take late", "stopped 7", "5-7 not sent"),
        ("stopped", "take hole", "stopped 7", "5-7 not sent"),
    ];

    fn named(writer: &Writer) -> String {
        match writer {
            Writer::Idle { settled } => format!("idle {settled}"),
            Writer::GivenUp { settled } => format!("given up {settled}"),
            Writer::Stopped { settled, .. } => format!("stopped {settled}"),
            Writer::Writing { call, again } => {
                assert_eq!((call.span, call.line), (SPAN, LINE));
                let id = if call.id == ID {
                    ""
                } else {
                    &format!(" {}", call.id)
                };
                let again = match again {
                    Again::May => "",
                    Again::LineGone => " gone",
                    Again::Slept => " slept",
                };
                let maybe = if call.maybe { " maybe" } else { "" };
                format!("writing{id}{again}{maybe}")
            }
            Writer::Held { call } => {
                assert_eq!((call.span, call.line, call.id), (SPAN, LINE, ID));
                format!("held{}", if call.maybe { " maybe" } else { "" })
            }
        }
    }

    fn said(told: Option<(Span, Told)>) -> String {
        told.map_or(String::new(), |(span, told)| {
            let told = match told {
                Told::Typed => "typed",
                Told::NotSent => "not sent",
                Told::MayHaveArrived => "maybe",
                Told::TooLate => "too late",
            };
            format!("{}-{} {told}", span.first, span.last)
        })
    }

    #[test]
    fn the_writer_table_lists_every_legal_move_and_no_other() {
        let mut seen = 0;
        for (from, state) in states() {
            for (what, event) in events() {
                let got = (state.next(Some(LINE), ID + 1, &event))
                    .map(|(next, told)| (named(&next), said(told)));
                let listed = (LEGAL.iter())
                    .find(|(s, e, ..)| (*s, *e) == (from, what))
                    .map(|(_, _, next, told)| (next.to_string(), told.to_string()));
                seen += usize::from(listed.is_some());
                assert_eq!(got, listed, "{from} + {what}");
            }
        }
        assert_eq!(seen, LEGAL.len(), "a row that names no state or event");
    }

    /// With no socket open, no input and no word of the page counts.
    #[test]
    fn a_page_that_is_away_types_nothing() {
        for (from, state) in states() {
            for (what, event) in events() {
                if matches!(event, Event::Take { .. } | Event::Heard { .. }) {
                    assert_eq!(state.next(None, ID + 1, &event), None, "{from} + {what}");
                }
            }
        }
    }

    #[test]
    fn the_line_table_lists_every_legal_move_and_no_other() {
        let open = |line| Line::Open { line };
        let away = |line, since| Line::Away { line, since };
        let (opened, closed) = (
            |line| LineEvent::Opened { line },
            |line| LineEvent::Closed { line, at: 60 },
        );
        let events = [
            opened(2),
            opened(3),
            opened(4),
            closed(2),
            closed(3),
            closed(4),
            LineEvent::Old { busy: false },
            LineEvent::Old { busy: true },
        ];
        let legal = [
            (open(3), opened(4), open(4)),
            (open(3), closed(3), away(3, 60)),
            (away(3, 50), opened(4), open(4)),
            (away(3, 50), LineEvent::Old { busy: false }, Line::Forgotten),
        ];
        for state in [open(3), away(3, 50), Line::Forgotten] {
            for event in events {
                let listed = (legal.iter())
                    .find(|(s, e, _)| (*s, *e) == (state, event))
                    .map(|(_, _, next)| *next);
                assert_eq!(state.next(event), listed, "{state:?} + {event:?}");
            }
        }
    }

    fn take(
        page: &mut Page,
        first: u64,
        last: u64,
        line: u64,
    ) -> Result<Option<(Span, Told)>, Event> {
        page.step(Event::Take {
            span: Span { first, last },
            line,
            late: false,
        })
    }

    /// A late word of another call settles nothing: each try has a number of its own.
    #[test]
    fn a_late_answer_does_not_settle_the_next_call() {
        let mut page = Page::new(1, 0, 0);
        take(&mut page, 1, 3, 1).unwrap();
        page.step(Event::Typed { id: 1 }).unwrap();
        take(&mut page, 4, 5, 1).unwrap();
        assert!(page.step(Event::Typed { id: 1 }).is_err());
        page.step(Event::Unsent { id: 2 }).unwrap();
        page.step(Event::Retry).unwrap();
        assert!(page.step(Event::Typed { id: 2 }).is_err());
        page.step(Event::Typed { id: 3 }).unwrap();
        assert_eq!(page.writer(), &Writer::Idle { settled: 5 });
    }

    /// The page came back on a new socket while a call ran: the call is not made again for the old
    /// one, and the page's next try of it goes in once.
    #[test]
    fn a_new_socket_ends_the_tries_of_the_old_one() {
        let mut page = Page::new(1, 0, 0);
        take(&mut page, 1, 2, 1).unwrap();
        assert_eq!(page.line_step(LineEvent::Opened { line: 2 }), Ok(None));
        page.step(Event::Unsent { id: 1 }).unwrap();
        assert_eq!(page.writer(), &Writer::Idle { settled: 0 });
        assert!(take(&mut page, 1, 2, 1).is_err(), "the old socket");
        take(&mut page, 1, 2, 2).unwrap();
        // The old socket's end comes late.
        assert!(
            page.line_step(LineEvent::Closed { line: 1, at: 9 })
                .is_err()
        );
        page.step(Event::Typed { id: 2 }).unwrap();
        assert_eq!(page.writer(), &Writer::Idle { settled: 2 });
        assert_eq!(page.line(), Line::Open { line: 2 });
    }

    /// A name that is not known, after a kill and after a last word.
    #[test]
    fn an_unknown_name_with_something_unanswered_begins_with_a_gap() {
        let mut page = Page::new(1, 8, 6);
        let refused = take(&mut page, 9, 9, 1).unwrap().unwrap();
        assert_eq!(refused.1, Told::NotSent);
        page.step(Event::Heard { n: 9, line: 1 }).unwrap();
        take(&mut page, 10, 10, 1).unwrap();
        assert!(matches!(page.writer(), Writer::Writing { .. }));

        let mut page = Page::new(1, 6, 6);
        take(&mut page, 7, 9, 1).unwrap();
        assert!(matches!(page.writer(), Writer::Writing { .. }));
    }
}
