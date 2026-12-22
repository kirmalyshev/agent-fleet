//! Standing leads in the reducer (#1265): one stored value per declared lead, its phase moved
//! only by `LeadPhase::next`. The fold reads the declaration (`lead.declared`), the host's own
//! starts and their answers, the holder's up and down, handoffs, renames, `retire
//! --replace-lead` and the host's `lead.stopped`. Nothing here depends on a spawn record that
//! expires or on a host's memory, so a handoff, a host restart or a pruned record cannot make
//! a second lead.

use super::*;
use crate::event::{DeclaredLead, LeadDeclared};

/// How many starts a slot remembers: enough for the host's cap.
pub const START_CAP: usize = 3;

/// One start the host wrote for a lead: its `spawn.requested` id and time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LeadStart {
    pub request: String,
    pub at: DateTime<Utc>,
}

/// What a declared lead is now. Data of one phase lives on that phase.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum LeadPhase {
    /// Not up and not starting, since `since`; `why` says what is known.
    Missing { since: DateTime<Utc>, why: String },
    /// The host asked for `request`; `answered` once its result came back ok.
    Starting {
        request: String,
        answered: Option<DateTime<Utc>>,
    },
    /// The holder is up.
    Up { since: DateTime<Utc> },
    /// The holder is up and a handoff to `to` (spawn `request`) is in flight.
    HandingOver { request: String, to: String },
    /// Not started again until a person starts it or the declaration changes.
    Stopped { why: String, at: DateTime<Utc> },
}

/// What can happen to a lead. Ids name the attempt, so a late event of an older one is refused.
#[derive(Debug, Clone, PartialEq)]
pub enum LeadInput {
    /// The declaring host asked for a start of the holder.
    Started {
        request: String,
    },
    /// The answer to a start.
    Answered {
        request: String,
        ok: bool,
        error: Option<String>,
        at: DateTime<Utc>,
    },
    HolderUp {
        at: DateTime<Utc>,
    },
    HolderDown {
        at: DateTime<Utc>,
    },
    /// `retire --replace-lead` of the holder.
    Retired {
        reason: String,
        at: DateTime<Utc>,
    },
    /// A spawn that replaces the holder (a handoff).
    HandoffAsked {
        request: String,
        to: String,
    },
    /// The replacement's `agent.up`: it holds the lead now.
    ReplacementUp {
        to: String,
        at: DateTime<Utc>,
    },
    /// The handoff's spawn failed; `holder_up` says whether the old holder still runs.
    HandoffFailed {
        request: String,
        holder_up: bool,
        at: DateTime<Utc>,
    },
    /// The holder was renamed: the slot follows it, the phase stays.
    Renamed {
        to: String,
    },
    /// The host stopped starting it (`lead.stopped`).
    Stopped {
        why: String,
        at: DateTime<Utc>,
    },
}

impl LeadPhase {
    /// The transition table. `None`: refused, the phase stays.
    pub fn next(&self, i: &LeadInput) -> Option<LeadPhase> {
        use LeadInput as I;
        use LeadPhase as P;
        match (self, i) {
            (P::Missing { .. }, I::Started { request })
            | (
                P::Starting {
                    answered: Some(_), ..
                },
                I::Started { request },
            ) => Some(P::Starting {
                request: request.clone(),
                answered: None,
            }),
            (P::Missing { .. } | P::Starting { .. } | P::Stopped { .. }, I::HolderUp { at }) => {
                Some(P::Up { since: *at })
            }
            (
                P::Starting {
                    request,
                    answered: None,
                },
                I::Answered {
                    request: r,
                    ok,
                    error,
                    at,
                },
            ) if request == r => Some(if *ok {
                P::Starting {
                    request: request.clone(),
                    answered: Some(*at),
                }
            } else {
                P::Missing {
                    since: *at,
                    why: format!(
                        "its last start failed: {}",
                        error.as_deref().unwrap_or("no reason given")
                    ),
                }
            }),
            (P::Up { .. }, I::HolderDown { at }) => Some(P::Missing {
                since: *at,
                why: "it went down".into(),
            }),
            (
                P::Missing { .. } | P::Starting { .. } | P::Up { .. } | P::HandingOver { .. },
                I::Retired { reason, at },
            ) => Some(P::Stopped {
                why: format!("retired with --replace-lead: {reason}"),
                at: *at,
            }),
            (P::Up { .. }, I::HandoffAsked { request, to }) => Some(P::HandingOver {
                request: request.clone(),
                to: to.clone(),
            }),
            (P::HandingOver { to, .. }, I::ReplacementUp { to: t, at }) if to == t => {
                Some(P::Up { since: *at })
            }
            (
                P::HandingOver { request, .. },
                I::HandoffFailed {
                    request: r,
                    holder_up,
                    at,
                },
            ) if request == r => Some(if *holder_up {
                P::Up { since: *at }
            } else {
                P::Missing {
                    since: *at,
                    why: "its handoff failed and it is down".into(),
                }
            }),
            // The old holder closes once its replacement is up, or just before: the handoff
            // still stands.
            (P::HandingOver { .. }, I::HolderDown { .. }) => Some(self.clone()),
            (_, I::Renamed { .. }) => Some(self.clone()),
            (P::Missing { .. } | P::Starting { .. }, I::Stopped { why, at }) => Some(P::Stopped {
                why: why.clone(),
                at: *at,
            }),
            _ => None,
        }
    }
}

/// One declared standing lead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LeadSlot {
    pub host: String,
    pub repo: String,
    /// The agent the declaration names.
    pub agent: String,
    pub profile: String,
    pub brief: String,
    /// When this declaration was first folded.
    pub since: DateTime<Utc>,
    /// Who holds the lead now: the declared agent, or whom a handoff or a rename moved it to.
    pub holder: String,
    /// The host's last starts of it, oldest first, at most `START_CAP`.
    pub starts: Vec<LeadStart>,
    phase: LeadPhase,
}

impl LeadSlot {
    pub fn phase(&self) -> &LeadPhase {
        &self.phase
    }

    /// The only writer of the phase: a move the table refuses changes nothing.
    fn step(&mut self, i: &LeadInput) -> bool {
        let Some(next) = self.phase.next(i) else {
            return false;
        };
        match i {
            LeadInput::ReplacementUp { to, .. } | LeadInput::Renamed { to } => {
                self.holder = to.clone();
            }
            _ => {}
        }
        self.phase = next;
        true
    }
}

impl State {
    /// A host's whole set replaces its earlier one. A repository another host already declared
    /// stays that host's (the first claim). An unchanged declaration keeps its slot; one whose
    /// profile or brief changed keeps its holder and leaves `Stopped`; another agent starts anew.
    fn declare_leads(&mut self, d: &LeadDeclared, ts: DateTime<Utc>) {
        let mine: BTreeMap<String, &DeclaredLead> = d
            .leads
            .iter()
            .map(|l| (l.repo.to_ascii_lowercase(), l))
            .collect();
        self.standing_leads
            .retain(|k, s| s.host != d.host || mine.contains_key(k));
        for (key, l) in mine {
            let now_phase = |holder: &str| {
                if self.agents.contains_key(holder) {
                    LeadPhase::Up { since: ts }
                } else {
                    LeadPhase::Missing {
                        since: ts,
                        why: "declared, not up".into(),
                    }
                }
            };
            let slot = match self.standing_leads.get(&key) {
                Some(s) if s.host != d.host => continue,
                Some(s) if s.agent == l.agent && s.profile == l.profile && s.brief == l.brief => {
                    continue;
                }
                Some(s) if s.agent == l.agent => {
                    let mut s = s.clone();
                    s.profile = l.profile.clone();
                    s.brief = l.brief.clone();
                    if matches!(s.phase, LeadPhase::Stopped { .. }) {
                        s.phase = now_phase(&s.holder);
                        s.starts.clear();
                    }
                    s
                }
                _ => LeadSlot {
                    host: d.host.clone(),
                    repo: l.repo.clone(),
                    agent: l.agent.clone(),
                    profile: l.profile.clone(),
                    brief: l.brief.clone(),
                    since: ts,
                    holder: l.agent.clone(),
                    starts: Vec::new(),
                    phase: now_phase(&l.agent),
                },
            };
            self.standing_leads.insert(key, slot);
        }
    }

    /// The input `k` is for the slot, if any; `down_counted`: the reducer counted this
    /// `agent.down` (not a late one of another session).
    fn lead_input(
        &self,
        slot: &LeadSlot,
        e: &Event,
        k: &Known,
        down_counted: bool,
    ) -> Option<LeadInput> {
        let host_actor = e.actor.id == format!("host:{}", slot.host);
        match k {
            Known::SpawnRequested(d) => match d.replaces.as_deref() {
                Some(r) if self.replaced_agent(r) == slot.holder => Some(LeadInput::HandoffAsked {
                    request: e.id.clone(),
                    to: d.agent.clone(),
                }),
                None if host_actor
                    && d.agent == slot.holder
                    && d.level == Some(Level::DomainLead) =>
                {
                    Some(LeadInput::Started {
                        request: e.id.clone(),
                    })
                }
                _ => None,
            },
            Known::SpawnResult(d) => {
                let re = e.re.as_deref()?;
                match &slot.phase {
                    LeadPhase::Starting { request, .. } if request == re => {
                        Some(LeadInput::Answered {
                            request: re.into(),
                            ok: d.ok,
                            error: d.error.clone(),
                            at: e.ts,
                        })
                    }
                    LeadPhase::HandingOver { request, .. } if request == re && !d.ok => {
                        Some(LeadInput::HandoffFailed {
                            request: re.into(),
                            holder_up: self.agents.contains_key(&slot.holder),
                            at: e.ts,
                        })
                    }
                    _ => None,
                }
            }
            Known::AgentUp(d) if d.agent == slot.holder => Some(LeadInput::HolderUp { at: e.ts }),
            Known::AgentUp(d) => match &slot.phase {
                LeadPhase::HandingOver { to, .. } if *to == d.agent => {
                    Some(LeadInput::ReplacementUp {
                        to: d.agent.clone(),
                        at: e.ts,
                    })
                }
                _ => None,
            },
            Known::AgentDown(d) if down_counted && d.agent == slot.holder => {
                Some(LeadInput::HolderDown { at: e.ts })
            }
            Known::RetireRequested(d) if d.agent == slot.holder => {
                d.replace_lead.as_ref().map(|reason| LeadInput::Retired {
                    reason: reason.clone(),
                    at: e.ts,
                })
            }
            Known::AgentRenamed(d) if d.from.as_deref() == Some(slot.holder.as_str()) => {
                Some(LeadInput::Renamed {
                    to: d.agent.clone(),
                })
            }
            Known::LeadStopped(d) if host_actor && d.repo.eq_ignore_ascii_case(&slot.repo) => {
                Some(LeadInput::Stopped {
                    why: d.why.clone(),
                    at: e.ts,
                })
            }
            _ => None,
        }
    }

    /// The leads' fold, after the main match (the holder's `agent.up` or `down` is folded).
    pub(super) fn apply_leads(&mut self, e: &Event, k: &Known, down_counted: bool) {
        if let Known::LeadDeclared(d) = k {
            // Only the named host declares its own leads.
            if e.actor.id == format!("host:{}", d.host) {
                self.declare_leads(d, e.ts);
            }
            return;
        }
        if self.standing_leads.is_empty() {
            return;
        }
        let moves: Vec<(String, LeadInput)> = self
            .standing_leads
            .iter()
            .filter_map(|(key, slot)| {
                self.lead_input(slot, e, k, down_counted)
                    .map(|i| (key.clone(), i))
            })
            .collect();
        for (key, i) in moves {
            let Some(slot) = self.standing_leads.get_mut(&key) else {
                continue;
            };
            if slot.step(&i)
                && let LeadInput::Started { request } = &i
            {
                slot.starts.push(LeadStart {
                    request: request.clone(),
                    at: e.ts,
                });
                let over = slot.starts.len().saturating_sub(START_CAP);
                slot.starts.drain(..over);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn the_lead_table_lists_every_legal_move_and_no_other() {
        let t = Utc::now();
        let phases = [
            (
                "missing",
                LeadPhase::Missing {
                    since: t,
                    why: "x".into(),
                },
            ),
            (
                "starting",
                LeadPhase::Starting {
                    request: "r1".into(),
                    answered: None,
                },
            ),
            (
                "starting-answered",
                LeadPhase::Starting {
                    request: "r1".into(),
                    answered: Some(t),
                },
            ),
            ("up", LeadPhase::Up { since: t }),
            (
                "handing-over",
                LeadPhase::HandingOver {
                    request: "r1".into(),
                    to: "n".into(),
                },
            ),
            (
                "stopped",
                LeadPhase::Stopped {
                    why: "x".into(),
                    at: t,
                },
            ),
        ];
        let inputs = [
            (
                "started",
                LeadInput::Started {
                    request: "r2".into(),
                },
            ),
            (
                "answered-ok",
                LeadInput::Answered {
                    request: "r1".into(),
                    ok: true,
                    error: None,
                    at: t,
                },
            ),
            (
                "answered-failed",
                LeadInput::Answered {
                    request: "r1".into(),
                    ok: false,
                    error: Some("e".into()),
                    at: t,
                },
            ),
            ("holder-up", LeadInput::HolderUp { at: t }),
            ("holder-down", LeadInput::HolderDown { at: t }),
            (
                "retired",
                LeadInput::Retired {
                    reason: "x".into(),
                    at: t,
                },
            ),
            (
                "handoff-asked",
                LeadInput::HandoffAsked {
                    request: "r2".into(),
                    to: "n".into(),
                },
            ),
            (
                "replacement-up",
                LeadInput::ReplacementUp {
                    to: "n".into(),
                    at: t,
                },
            ),
            (
                "handoff-failed",
                LeadInput::HandoffFailed {
                    request: "r1".into(),
                    holder_up: true,
                    at: t,
                },
            ),
            ("renamed", LeadInput::Renamed { to: "n".into() }),
            (
                "stopped",
                LeadInput::Stopped {
                    why: "x".into(),
                    at: t,
                },
            ),
        ];
        let legal: BTreeSet<(&str, &str)> = [
            ("missing", "started"),
            ("missing", "holder-up"),
            ("missing", "retired"),
            ("missing", "renamed"),
            ("missing", "stopped"),
            ("starting", "holder-up"),
            ("starting", "answered-ok"),
            ("starting", "answered-failed"),
            ("starting", "retired"),
            ("starting", "renamed"),
            ("starting", "stopped"),
            ("starting-answered", "started"),
            ("starting-answered", "holder-up"),
            ("starting-answered", "retired"),
            ("starting-answered", "renamed"),
            ("starting-answered", "stopped"),
            ("up", "holder-down"),
            ("up", "retired"),
            ("up", "handoff-asked"),
            ("up", "renamed"),
            ("handing-over", "retired"),
            ("handing-over", "replacement-up"),
            ("handing-over", "handoff-failed"),
            ("handing-over", "holder-down"),
            ("handing-over", "renamed"),
            ("stopped", "holder-up"),
            ("stopped", "renamed"),
        ]
        .into();
        for (pn, p) in &phases {
            for (inn, i) in &inputs {
                let got = p.next(i).is_some();
                assert_eq!(got, legal.contains(&(*pn, *inn)), "{pn} + {inn}");
            }
        }
    }

    #[test]
    fn a_late_answer_of_an_older_start_moves_nothing() {
        let t = Utc::now();
        let p = LeadPhase::Starting {
            request: "r2".into(),
            answered: None,
        };
        let late = LeadInput::Answered {
            request: "r1".into(),
            ok: false,
            error: None,
            at: t,
        };
        assert_eq!(p.next(&late), None);
        let h = LeadPhase::HandingOver {
            request: "r2".into(),
            to: "n".into(),
        };
        let late = LeadInput::HandoffFailed {
            request: "r1".into(),
            holder_up: false,
            at: t,
        };
        assert_eq!(h.next(&late), None);
        let other = LeadInput::ReplacementUp {
            to: "m".into(),
            at: t,
        };
        assert_eq!(h.next(&other), None);
    }
}
