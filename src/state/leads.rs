//! Standing leads in the reducer (#1265): one stored value per declared lead, its phase moved
//! only by `LeadPhase::next`. The fold reads the declaration (`lead.declared`), the host's own
//! starts and their answers, the holder's up and down, handoffs, renames, `retire
//! --replace-lead` and the host's `lead.stopped`. Nothing here depends on a spawn record that
//! expires or on a host's memory, so a handoff, a host restart or a pruned record cannot make
//! a second lead.

use super::*;
use crate::event::{DeclaredLead, LeadDeclared, RetireOutcome};

/// The host's caps on starts (`standing`): this many in an hour, and this many in a day. A slot
/// remembers the last `DAY_CAP`.
pub const START_CAP: usize = 3;
pub const DAY_CAP: usize = 6;
/// A claim lapses once its host has sent no health for this long: another host may declare the
/// repository then.
pub const CLAIM_LAPSE: chrono::Duration = chrono::Duration::hours(24);

/// After an ok answer to a start or a handoff the `agent.up` may still be on its way: past this
/// it is lost.
pub const START_GRACE: chrono::Duration = chrono::Duration::minutes(3);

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
    /// A handoff of the holder to `to` (spawn `request`) is in flight; `answered` once its
    /// result came back ok, `holder_down` while the old holder is down before `to` came up,
    /// `stopped` when the lead was stopped, and why: a handoff that fails leaves it so.
    HandingOver {
        request: String,
        to: String,
        answered: Option<DateTime<Utc>>,
        holder_down: Option<DateTime<Utc>>,
        #[serde(default)]
        stopped: Option<String>,
    },
    /// `retire --replace-lead` of the holder (`request`) waits for its result: up or down, it
    /// is not started.
    Retiring {
        request: String,
        since: DateTime<Utc>,
    },
    /// Not started again until a person starts it or the declaration changes.
    Stopped { why: String, at: DateTime<Utc> },
}

/// What can happen to a lead. Ids name the attempt, so a late event of an older one is refused.
#[derive(Debug, Clone, PartialEq)]
pub enum LeadInput {
    /// The entry takes effect: it is new or changed while nobody held the lead, or the holder
    /// went after its name changed. `holder` has the lead now, up or not.
    Declared {
        holder: String,
        up: bool,
        at: DateTime<Utc>,
    },
    /// The declaring host asked for a start of `agent`: the holder, or the agent a changed
    /// entry names.
    Started {
        request: String,
        agent: String,
    },
    /// The answer to a start, or the ok answer to a handoff.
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
    /// `retire --replace-lead` of the holder was asked.
    RetireAsked {
        request: String,
        at: DateTime<Utc>,
    },
    /// Its result removed nobody (refused, kept, expired); `holder_up` says whether the holder
    /// runs.
    RetireFailed {
        request: String,
        holder_up: bool,
        at: DateTime<Utc>,
    },
    /// Its result removed the holder.
    Retired {
        reason: String,
        at: DateTime<Utc>,
    },
    /// A spawn that replaces the holder (a handoff); `holder_up` says whether the holder runs.
    HandoffAsked {
        request: String,
        to: String,
        holder_up: bool,
        at: DateTime<Utc>,
    },
    /// The replacement is up and its spawn was answered ok, in either order: it holds the lead
    /// now.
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
    /// The holder, or the replacement a handoff waits for, was renamed: the slot follows it.
    Renamed {
        from: String,
        to: String,
    },
    /// The host stopped starting it (`lead.stopped`).
    Stopped {
        why: String,
        at: DateTime<Utc>,
    },
}

impl LeadPhase {
    /// The first phase of a declared lead that is not up.
    fn declared(since: DateTime<Utc>) -> Self {
        Self::Missing {
            since,
            why: "declared, not up".into(),
        }
    }

    /// Whether this is a handoff that was answered ok and whose replacement is not up
    /// `START_GRACE` later. It binds nobody any more; a live one still decides who leads.
    fn lost_handoff(&self, now: DateTime<Utc>) -> bool {
        matches!(self, Self::HandingOver { answered: Some(a), .. } if now - *a >= START_GRACE)
    }

    /// The transition table. `None`: refused, the phase stays.
    pub fn next(&self, i: &LeadInput) -> Option<LeadPhase> {
        use LeadInput as I;
        use LeadPhase as P;
        match (self, i) {
            // Not during a handoff: that decides first.
            (
                P::Missing { .. }
                | P::Starting { .. }
                | P::Up { .. }
                | P::Retiring { .. }
                | P::Stopped { .. },
                I::Declared { up, at, .. },
            ) => Some(if *up {
                P::Up { since: *at }
            } else {
                P::declared(*at)
            }),
            (P::Missing { .. }, I::Started { request, .. })
            | (
                P::Starting {
                    answered: Some(_), ..
                }
                | P::HandingOver {
                    answered: Some(_),
                    holder_down: Some(_),
                    stopped: None,
                    ..
                },
                I::Started { request, .. },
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
                P::Missing { .. } | P::Starting { .. } | P::Up { .. },
                I::RetireAsked { request, at },
            ) => Some(P::Retiring {
                request: request.clone(),
                since: *at,
            }),
            // A live handoff still decides; there only the retire's result counts, below.
            (P::HandingOver { stopped: None, .. }, I::RetireAsked { request, at })
                if self.lost_handoff(*at) =>
            {
                Some(P::Retiring {
                    request: request.clone(),
                    since: *at,
                })
            }
            // A host restart re-ups it, and the retire itself takes it down: the result decides.
            (P::Retiring { .. }, I::HolderUp { .. } | I::HolderDown { .. }) => Some(self.clone()),
            (
                P::Retiring { request, .. },
                I::RetireFailed {
                    request: r,
                    holder_up,
                    at,
                },
            ) if request == r => Some(if *holder_up {
                P::Up { since: *at }
            } else {
                P::Missing {
                    since: *at,
                    why: "it went down and its retire removed nothing".into(),
                }
            }),
            // Also without `Retiring`: a removal may follow an `expired` answer.
            (
                P::Missing { .. } | P::Starting { .. } | P::Up { .. } | P::Retiring { .. },
                I::Retired { reason, at },
            ) => Some(P::Stopped {
                why: retired_why(reason),
                at: *at,
            }),
            (P::HandingOver { .. }, I::Retired { reason, at }) if self.lost_handoff(*at) => {
                Some(P::Stopped {
                    why: retired_why(reason),
                    at: *at,
                })
            }
            // The live handoff goes on, but the retired holder is not started if it fails.
            (
                P::HandingOver {
                    request,
                    to,
                    answered,
                    ..
                },
                I::Retired { reason, at },
            ) => Some(P::HandingOver {
                request: request.clone(),
                to: to.clone(),
                answered: *answered,
                holder_down: Some(*at),
                stopped: Some(retired_why(reason)),
            }),
            // From any phase: of a lead that is down too, or the host would start the old holder
            // beside the replacement. A newer handoff replaces the older one, whose late events
            // are refused by its request and its replacement's name.
            (
                _,
                I::HandoffAsked {
                    request,
                    to,
                    holder_up,
                    at,
                },
            ) => Some(P::HandingOver {
                request: request.clone(),
                to: to.clone(),
                answered: None,
                holder_down: (!holder_up).then_some(*at),
                stopped: match self {
                    P::Stopped { why, .. } => Some(why.clone()),
                    P::HandingOver { stopped, .. } => stopped.clone(),
                    _ => None,
                },
            }),
            (
                P::HandingOver {
                    request,
                    to,
                    answered: None,
                    holder_down,
                    stopped,
                },
                I::Answered {
                    request: r,
                    ok: true,
                    at,
                    ..
                },
            ) if request == r => Some(P::HandingOver {
                request: request.clone(),
                to: to.clone(),
                answered: Some(*at),
                holder_down: *holder_down,
                stopped: stopped.clone(),
            }),
            // Up is not enough: a spawn that fails after its agent came up (a startup screen, a
            // brief not taken) closes it again, and the old holder leads on.
            (
                P::HandingOver {
                    to,
                    answered: Some(_),
                    ..
                },
                I::ReplacementUp { to: t, at },
            ) if to == t => Some(P::Up { since: *at }),
            (
                P::HandingOver {
                    request, stopped, ..
                },
                I::HandoffFailed {
                    request: r,
                    holder_up,
                    at,
                },
            ) if request == r => Some(if *holder_up {
                P::Up { since: *at }
            } else if let Some(why) = stopped {
                P::Stopped {
                    why: why.clone(),
                    at: *at,
                }
            } else {
                P::Missing {
                    since: *at,
                    why: "its handoff failed and it is down".into(),
                }
            }),
            // The holder was down and is back, and the handoff is lost: it leads on.
            (
                P::HandingOver {
                    holder_down: Some(_),
                    ..
                },
                I::HolderUp { at },
            ) if self.lost_handoff(*at) => Some(P::Up { since: *at }),
            // The old holder closes once its replacement is up, or just before, and a host
            // restart re-ups it: the handoff still stands.
            (
                P::HandingOver {
                    request,
                    to,
                    answered,
                    stopped,
                    ..
                },
                I::HolderDown { .. } | I::HolderUp { .. },
            ) => Some(P::HandingOver {
                request: request.clone(),
                to: to.clone(),
                answered: *answered,
                holder_down: match i {
                    I::HolderDown { at } => Some(*at),
                    _ => None,
                },
                // Up by hand ends a stop.
                stopped: match i {
                    I::HolderDown { .. } => stopped.clone(),
                    _ => None,
                },
            }),
            (
                P::HandingOver {
                    request,
                    to,
                    answered,
                    holder_down,
                    stopped,
                },
                I::Renamed { from, to: new },
            ) if to == from => Some(P::HandingOver {
                request: request.clone(),
                to: new.clone(),
                answered: *answered,
                holder_down: *holder_down,
                stopped: stopped.clone(),
            }),
            (_, I::Renamed { .. }) => Some(self.clone()),
            (
                P::Missing { .. }
                | P::Starting { .. }
                | P::HandingOver {
                    answered: Some(_),
                    holder_down: Some(_),
                    stopped: None,
                    ..
                },
                I::Stopped { why, at },
            ) => Some(P::Stopped {
                why: why.clone(),
                at: *at,
            }),
            _ => None,
        }
    }
}

fn retired_why(reason: &str) -> String {
    format!("retired with --replace-lead: {reason}")
}

/// One declared standing lead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LeadSlot {
    pub host: String,
    pub repo: String,
    /// The agent the declaration names. It is the file's: no rename moves it (`State::rename`).
    pub agent: String,
    pub profile: String,
    pub brief: String,
    /// When this declaration was first folded.
    pub since: DateTime<Utc>,
    /// Who holds the lead now: the declared agent, or whom a handoff or a rename moved it to.
    pub holder: String,
    /// The host's last starts of it, oldest first, at most `DAY_CAP`.
    pub starts: Vec<LeadStart>,
    /// A holder has been up in this slot. Until then an up lead of which nothing says what it
    /// leads may be the one (`State::other_lead`).
    pub was_up: bool,
    /// The entry's agent name changed while another agent held the lead: that one keeps it
    /// while it runs, and `agent` is started, or takes it, once it is gone.
    #[serde(default)]
    pub name_due: bool,
    phase: LeadPhase,
}

impl LeadSlot {
    pub fn phase(&self) -> &LeadPhase {
        &self.phase
    }

    /// Whom the host starts when the lead is missing.
    pub fn next_agent(&self) -> &str {
        if self.name_due {
            &self.agent
        } else {
            &self.holder
        }
    }

    /// The only writer of the phase after a slot is made: a move the table refuses changes
    /// nothing.
    fn step(&mut self, i: &LeadInput) -> bool {
        let Some(next) = self.phase.next(i) else {
            return false;
        };
        match i {
            // Another agent, or an entry that takes effect: the caps count anew.
            LeadInput::Declared { holder, .. } => {
                self.holder = holder.clone();
                self.name_due = false;
                self.starts.clear();
            }
            LeadInput::Started { agent, .. } if *agent != self.holder => {
                self.holder = agent.clone();
                self.starts.clear();
            }
            LeadInput::ReplacementUp { to, .. } => self.holder = to.clone(),
            LeadInput::Renamed { from, to } if *from == self.holder => self.holder = to.clone(),
            _ => {}
        }
        self.name_due &= self.holder != self.agent;
        if matches!(next, LeadPhase::Up { .. }) {
            self.was_up = true;
            // Up by hand after a stop: a person looked, so the caps count anew.
            if matches!(
                self.phase,
                LeadPhase::Stopped { .. }
                    | LeadPhase::HandingOver {
                        stopped: Some(_),
                        ..
                    }
            ) {
                self.starts.clear();
            }
        }
        self.phase = next;
        true
    }
}

impl State {
    /// Whether the slot's host has been silent for so long that its claim no longer stands.
    pub fn claim_lapsed(&self, slot: &LeadSlot, now: DateTime<Utc>) -> bool {
        let heard = self.hosts.get(&slot.host).map(|h| h.ts);
        now - heard.map_or(slot.since, |h| h.max(slot.since)) > CLAIM_LAPSE
    }

    fn up_leads(&self) -> impl Iterator<Item = &String> {
        self.roles
            .iter()
            .filter(|(id, r)| r.level == Level::DomainLead && self.agents.contains_key(id))
            .map(|(id, _)| id)
    }

    /// Whether `agent` holds, or is to take, the lead of a repository `of` accepts.
    fn holds_slot(&self, agent: &str, of: impl Fn(&LeadSlot) -> bool) -> bool {
        self.standing_leads.values().any(|s| {
            of(s)
                && (s.holder == agent
                    || matches!(&s.phase, LeadPhase::HandingOver { to, .. } if to == agent))
        })
    }

    /// Whether `agent` works for `repo`, as far as the hub knows: by its spawn (kept 24 h), the
    /// domain it declared, or the directory it runs in. `None`: nothing says.
    fn leads_repo(&self, agent: &str, repo: &str) -> Option<bool> {
        if let Some(sp) = self.spawn_of(agent) {
            return Some(sp.request.repo.eq_ignore_ascii_case(repo));
        }
        let short = repo.rsplit('/').next().unwrap_or(repo);
        let named = |s: &str| s.eq_ignore_ascii_case(repo) || s.eq_ignore_ascii_case(short);
        if self
            .roles
            .get(agent)
            .and_then(|r| r.domain.as_deref())
            .is_some_and(named)
        {
            return Some(true);
        }
        let cwd = self.agents.get(agent)?.usage.as_ref()?.cwd.as_deref()?;
        Some(cwd.split('/').any(|c| c.eq_ignore_ascii_case(short)))
    }

    /// The invariant behind every start (`standing::plan`), whatever the phase says: a domain
    /// lead of the slot's repository that is up, so none may be started. Until a holder was up
    /// in this slot, one of which nothing says what it leads counts too.
    pub fn other_lead(&self, slot: &LeadSlot, now: DateTime<Utc>) -> Option<&str> {
        self.up_leads()
            .filter(|id| !self.holds_slot(id, |s| !s.repo.eq_ignore_ascii_case(&slot.repo)))
            // One on a host silent for a day proves nothing; a host never heard of may run it.
            .filter(|id| {
                self.agents
                    .get(id)
                    .and_then(|a| self.hosts.get(&a.host))
                    .is_none_or(|h| now - h.ts <= CLAIM_LAPSE)
            })
            .find(|id| self.leads_repo(id, &slot.repo).unwrap_or(!slot.was_up))
            .map(String::as_str)
    }

    /// Who holds a lead declared now for the first time: the declared agent, itself or as a
    /// rename left it, else a domain lead the host already runs for the repository.
    fn first_holder(&self, host: &str, l: &DeclaredLead) -> String {
        if self.agents.contains_key(&l.agent) {
            return l.agent.clone();
        }
        if let Some(now) = self.renamed_to(&l.agent)
            && self.agents.contains_key(now)
        {
            return now.clone();
        }
        self.up_leads()
            .filter(|id| self.superseded(id).is_none() && !self.holds_slot(id, |_| true))
            .filter(|id| self.agents.get(id).is_some_and(|a| a.host == host))
            .find(|id| {
                self.spawn_of(id)
                    .is_some_and(|sp| sp.request.repo.eq_ignore_ascii_case(&l.repo))
            })
            .unwrap_or(&l.agent)
            .clone()
    }

    /// A host's whole set replaces its earlier one. A repository another host already declared
    /// stays that host's (the first claim) until that claim lapses. An unchanged declaration
    /// keeps its slot. A changed one keeps its holder and leaves `Stopped`; another agent name
    /// takes the lead once nobody holds it (`name_due`). A new slot takes the lead that already
    /// runs.
    fn declare_leads(&mut self, d: &LeadDeclared, ts: DateTime<Utc>) {
        let mine: BTreeMap<String, &DeclaredLead> = d
            .leads
            .iter()
            .map(|l| (l.repo.to_ascii_lowercase(), l))
            .collect();
        self.standing_leads
            .retain(|k, s| s.host != d.host || mine.contains_key(k));
        for (key, l) in mine {
            let declared = |holder: String| LeadInput::Declared {
                up: self.agents.contains_key(&holder),
                holder,
                at: ts,
            };
            let slot = match self.standing_leads.get(&key) {
                Some(s) if s.host != d.host && !self.claim_lapsed(s, ts) => continue,
                Some(s) if s.host == d.host => {
                    if s.agent == l.agent && s.profile == l.profile && s.brief == l.brief {
                        continue;
                    }
                    let mut s = s.clone();
                    let renamed = s.agent != l.agent;
                    s.agent = l.agent.clone();
                    s.profile = l.profile.clone();
                    s.brief = l.brief.clone();
                    match s.phase {
                        LeadPhase::Stopped { .. } | LeadPhase::Missing { .. } if renamed => {
                            s.step(&declared(self.first_holder(&d.host, l)));
                        }
                        LeadPhase::Stopped { .. } => {
                            s.step(&declared(s.holder.clone()));
                        }
                        _ if renamed => {
                            s.name_due =
                                s.holder != l.agent && self.renamed_to(&l.agent) != Some(&s.holder);
                        }
                        _ => {}
                    }
                    s
                }
                _ => {
                    let mut s = LeadSlot {
                        host: d.host.clone(),
                        repo: l.repo.clone(),
                        agent: l.agent.clone(),
                        profile: l.profile.clone(),
                        brief: l.brief.clone(),
                        since: ts,
                        holder: l.agent.clone(),
                        starts: Vec::new(),
                        was_up: false,
                        name_due: false,
                        phase: LeadPhase::declared(ts),
                    };
                    s.step(&declared(self.first_holder(&d.host, l)));
                    s
                }
            };
            self.standing_leads.insert(key, slot);
        }
    }

    /// The agent a changed entry names, when it is up already: it takes the lead from a holder
    /// that is gone.
    fn due_name_up(&self, slot: &LeadSlot, at: DateTime<Utc>) -> Option<LeadInput> {
        (slot.name_due && self.agents.contains_key(&slot.agent)).then(|| LeadInput::Declared {
            holder: slot.agent.clone(),
            up: true,
            at,
        })
    }

    /// The input `k` is for the slot, if any; `down_counted`: the reducer counted this
    /// `agent.down` (not a late one of another session); `retire_was`: the outcome the retire
    /// this event answers had before it.
    fn lead_input(
        &self,
        slot: &LeadSlot,
        e: &Event,
        k: &Known,
        down_counted: bool,
        retire_was: Option<RetireOutcome>,
    ) -> Option<LeadInput> {
        let host_actor = e.actor.id == format!("host:{}", slot.host);
        match k {
            Known::SpawnRequested(d) => match d.replaces.as_deref() {
                // A second handoff counts only if the replaced spawn took it: one that was
                // refused must not end a live handoff.
                Some(_)
                    if matches!(slot.phase, LeadPhase::HandingOver { .. })
                        && !self
                            .spawns
                            .values()
                            .any(|t| crate::handoff::requests(&t.handoff, &e.id)) =>
                {
                    None
                }
                Some(r) if self.replaced_agent(r) == slot.holder => Some(LeadInput::HandoffAsked {
                    request: e.id.clone(),
                    to: d.agent.clone(),
                    holder_up: self.agents.contains_key(&slot.holder),
                    at: e.ts,
                }),
                None if host_actor
                    && (d.agent == slot.holder || d.agent == slot.next_agent())
                    && d.level == Some(Level::DomainLead) =>
                {
                    Some(LeadInput::Started {
                        request: e.id.clone(),
                        agent: d.agent.clone(),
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
                    LeadPhase::HandingOver { request, .. } if request == re && d.ok => {
                        Some(LeadInput::Answered {
                            request: re.into(),
                            ok: true,
                            error: None,
                            at: e.ts,
                        })
                    }
                    LeadPhase::HandingOver { request, .. } if request == re => {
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
                LeadPhase::Missing { .. } | LeadPhase::Starting { .. } if d.agent == slot.agent => {
                    self.due_name_up(slot, e.ts)
                }
                _ => None,
            },
            Known::AgentDown(d) if down_counted && d.agent == slot.holder => match &slot.phase {
                LeadPhase::Up { .. } => self.due_name_up(slot, e.ts),
                _ => None,
            }
            .or(Some(LeadInput::HolderDown { at: e.ts })),
            Known::RetireRequested(d)
                if d.agent == slot.holder && d.host == slot.host && d.replace_lead.is_some() =>
            {
                Some(LeadInput::RetireAsked {
                    request: e.id.clone(),
                    at: e.ts,
                })
            }
            // The retire's own table judged the answer: only one that changed it counts.
            Known::RetireResult(_) => {
                let re = e.re.as_deref()?;
                let r = self.retires.get(re)?;
                let (outcome, _) = r.closed()?;
                let reason = r.request.replace_lead.as_ref()?;
                if r.request.agent != slot.holder || retire_was == Some(outcome) {
                    return None;
                }
                let holder_up = self.agents.contains_key(&slot.holder);
                if !holder_up && let Some(i) = self.due_name_up(slot, e.ts) {
                    return Some(i);
                }
                Some(if r.removed() && slot.name_due {
                    // Its entry names another agent already: that one is started.
                    LeadInput::Declared {
                        holder: slot.agent.clone(),
                        up: self.agents.contains_key(&slot.agent),
                        at: e.ts,
                    }
                } else if r.removed() {
                    LeadInput::Retired {
                        reason: reason.clone(),
                        at: e.ts,
                    }
                } else {
                    LeadInput::RetireFailed {
                        request: re.into(),
                        holder_up,
                        at: e.ts,
                    }
                })
            }
            // Rule `rename` moved every record that names the agent already (`State::rename`),
            // or was refused.
            Known::AgentRenamed(d) if d.rule != org::RENAME => {
                let from = d.from.as_deref()?;
                let awaited =
                    matches!(&slot.phase, LeadPhase::HandingOver { to, .. } if to == from);
                (from == slot.holder || awaited).then(|| LeadInput::Renamed {
                    from: from.into(),
                    to: d.agent.clone(),
                })
            }
            _ => None,
        }
    }

    /// The fold of the events only the leads read. `fold_one` calls it for these variants only;
    /// only the host a set or a slot is of may write them.
    pub(super) fn fold_leads(&mut self, e: &Event, k: &Known) {
        match k {
            Known::LeadDeclared(d) => {
                if e.actor.id == format!("host:{}", d.host) {
                    self.declare_leads(d, e.ts);
                }
            }
            Known::LeadStopped(d) => {
                if let Some(slot) = self.standing_leads.get_mut(&d.repo.to_ascii_lowercase())
                    && e.actor.id == format!("host:{}", slot.host)
                {
                    slot.step(&LeadInput::Stopped {
                        why: d.why.clone(),
                        at: e.ts,
                    });
                }
            }
            _ => {}
        }
    }

    /// The events other contexts read too, after the main match: the holder's `agent.up` or
    /// `down`, the spawn and the retire are folded.
    pub(super) fn apply_leads(
        &mut self,
        e: &Event,
        k: &Known,
        down_counted: bool,
        retire_was: Option<RetireOutcome>,
    ) {
        if self.standing_leads.is_empty() {
            return;
        }
        let moves: Vec<(String, LeadInput)> = self
            .standing_leads
            .iter()
            .filter_map(|(key, slot)| {
                self.lead_input(slot, e, k, down_counted, retire_was)
                    .map(|i| (key.clone(), i))
            })
            .collect();
        for (key, i) in moves {
            let Some(slot) = self.standing_leads.get_mut(&key) else {
                continue;
            };
            let moved = slot.step(&i);
            // The ok answer of a handoff whose replacement came up before it.
            if let (LeadInput::Answered { at, .. }, LeadPhase::HandingOver { to, .. }) =
                (&i, &slot.phase)
                && self.agents.contains_key(to)
            {
                let (to, at) = (to.clone(), *at);
                slot.step(&LeadInput::ReplacementUp { to, at });
            }
            if moved && let LeadInput::Started { request, .. } = &i {
                slot.starts.push(LeadStart {
                    request: request.clone(),
                    at: e.ts,
                });
                let over = slot.starts.len().saturating_sub(DAY_CAP);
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
                    answered: None,
                    holder_down: None,
                    stopped: None,
                },
            ),
            (
                "handing-over-stopped",
                LeadPhase::HandingOver {
                    request: "r1".into(),
                    to: "n".into(),
                    answered: Some(t),
                    holder_down: Some(t),
                    stopped: Some("x".into()),
                },
            ),
            (
                "handing-over-lost",
                LeadPhase::HandingOver {
                    request: "r1".into(),
                    to: "n".into(),
                    answered: Some(t - START_GRACE),
                    holder_down: Some(t),
                    stopped: None,
                },
            ),
            (
                "retiring",
                LeadPhase::Retiring {
                    request: "r1".into(),
                    since: t,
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
                    agent: "a".into(),
                },
            ),
            (
                "declared",
                LeadInput::Declared {
                    holder: "a".into(),
                    up: false,
                    at: t,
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
                "retire-asked",
                LeadInput::RetireAsked {
                    request: "r2".into(),
                    at: t,
                },
            ),
            (
                "retire-failed",
                LeadInput::RetireFailed {
                    request: "r1".into(),
                    holder_up: true,
                    at: t,
                },
            ),
            (
                "handoff-asked",
                LeadInput::HandoffAsked {
                    request: "r2".into(),
                    to: "n".into(),
                    holder_up: true,
                    at: t,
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
            (
                "renamed",
                LeadInput::Renamed {
                    from: "n".into(),
                    to: "m".into(),
                },
            ),
            (
                "stopped",
                LeadInput::Stopped {
                    why: "x".into(),
                    at: t,
                },
            ),
        ];
        let legal: BTreeSet<(&str, &str)> = [
            ("missing", "declared"),
            ("starting", "declared"),
            ("starting-answered", "declared"),
            ("up", "declared"),
            ("retiring", "declared"),
            ("stopped", "declared"),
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
            ("missing", "retire-asked"),
            ("starting", "retire-asked"),
            ("starting-answered", "retire-asked"),
            ("up", "retire-asked"),
            ("retiring", "holder-up"),
            ("retiring", "holder-down"),
            ("retiring", "retire-failed"),
            ("retiring", "retired"),
            ("retiring", "handoff-asked"),
            ("missing", "handoff-asked"),
            ("starting", "handoff-asked"),
            ("starting-answered", "handoff-asked"),
            ("stopped", "handoff-asked"),
            ("handing-over-stopped", "holder-up"),
            ("handing-over-stopped", "holder-down"),
            ("handing-over-stopped", "replacement-up"),
            ("handing-over-stopped", "handoff-failed"),
            ("handing-over-stopped", "renamed"),
            ("retiring", "renamed"),
            ("handing-over", "retired"),
            ("handing-over", "handoff-asked"),
            ("handing-over-stopped", "retired"),
            ("handing-over-stopped", "handoff-asked"),
            ("handing-over-lost", "retire-asked"),
            ("handing-over-lost", "retired"),
            ("handing-over-lost", "handoff-asked"),
            ("handing-over", "answered-ok"),
            ("handing-over", "holder-up"),
            ("handing-over-lost", "started"),
            ("handing-over-lost", "stopped"),
            ("handing-over-lost", "holder-up"),
            ("handing-over-lost", "holder-down"),
            ("handing-over-lost", "replacement-up"),
            ("handing-over-lost", "handoff-failed"),
            ("handing-over-lost", "renamed"),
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
            answered: None,
            holder_down: None,
            stopped: None,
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
        let r = LeadPhase::Retiring {
            request: "r2".into(),
            since: t,
        };
        let late = LeadInput::RetireFailed {
            request: "r1".into(),
            holder_up: true,
            at: t,
        };
        assert_eq!(r.next(&late), None);
    }
}
