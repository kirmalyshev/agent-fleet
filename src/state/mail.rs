//! Tells and mail: the doorbells, their read model and the queries the host's delivery loop asks.

use super::*;
use crate::event::{Level, TellKind, TellRing};
use crate::program::Program;
use chrono::Duration;

/// One agent's `msg.sent`, kept for `broadcast::LOOP_WINDOW`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RecentTell {
    pub from: String,
    pub to: String,
    pub kind: String,
    #[serde(rename = "ref", default)]
    pub reference: String,
    pub text: String,
    pub ts: DateTime<Utc>,
}

/// Most `recent_tells` kept; the oldest go first.
pub(super) const MAX_RECENT_TELLS: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Msg {
    pub from: String,
    pub to: String,
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub text: String,
    pub since: DateTime<Utc>,
}

/// An agent's last `BLOCKED`, open until the lead tells it anything or it works. A `QUESTION` in
/// it is only what a state folded by a build before #2967 holds, and ends by the same rule; this
/// build folds the log anew and has it in `State::owed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Waiting {
    /// The id of the `msg.sent`.
    pub id: String,
    pub to: String,
    pub kind: String,
    pub text: String,
    pub since: DateTime<Utc>,
    /// The host already re-rang the lead (`STILL-WAITING`).
    #[serde(default)]
    pub rung: bool,
}

/// The ref prefix of the tell for a reviewer refused up front by Claude Code's trust dialog.
pub const TRUST_REF: &str = "review-trust";

/// A claude reviewer refused up front for an untrusted folder (#585), by the PR it waits on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewTrust {
    pub host: String,
    /// The repository Claude Code would ask about.
    pub repo: String,
    /// The PR under review, as `<owner/repo>#<n>` (its repository may be the parent's).
    pub pr: String,
    pub since: DateTime<Utc>,
}

/// An agent's last `msg.sent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Report {
    pub kind: String,
    /// The tell's `ref`, e.g. `owner/repo#12`: the PR a `READY` names (`review::due`).
    #[serde(default, rename = "ref")]
    pub reference: String,
    pub text: String,
    pub since: DateTime<Utc>,
}

/// A delivered doorbell not read yet, as `State::unread` lists it.
#[derive(Debug, Clone, Copy)]
pub struct Unread<'a> {
    pub msg: &'a Msg,
    /// The last delivery's `ts`: the retransmit clock starts here.
    pub delivered: DateTime<Utc>,
    /// Deliveries so far, the first one included.
    pub rings: u32,
}

/// Where a doorbell is, as its sender sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MailStatus {
    Sent,
    Delivered,
    Read,
    #[serde(rename = "dead-lettered")]
    DeadLettered,
    Dropped,
}

/// A doorbell still undelivered after this long counts as lost (`stats`), on top of what it
/// waits on purpose (`State::waits_for`).
pub const LOST_AFTER_S: i64 = 600;

/// How long a quiet tell to a lead waits at most for others to ring with (#2823).
pub const QUIET_WAIT: chrono::Duration = chrono::Duration::minutes(15);

/// A read doorbell is kept this long after the read, for its sender to see.
pub const READ_KEPT: chrono::Duration = chrono::Duration::hours(24);

/// A status report (`MERGED`, `DONE`, `RETIRE`, `OPEN`, `FIX`) still undelivered this long
/// after it was sent is history: its host was away, and what it announced has long been acted on.
pub const MSG_FRESH: chrono::Duration = chrono::Duration::hours(6);

/// Any doorbell still unread this long after it was sent has expired: it is no longer rung, and
/// its recipient's host hands it to the coordinator as a dead letter. Nothing is dropped.
pub const MSG_EXPIRE: chrono::Duration = chrono::Duration::hours(24);

/// Whether an agent of this program takes a prompt typed mid-turn (`Program::queues_input`). An
/// unknown program is never typed into while busy.
pub fn queues_input(kind: Option<&str>) -> bool {
    kind.and_then(Program::in_code)
        .is_some_and(|p| p.queues_input)
}

impl Msg {
    /// Whether this doorbell carries an answer of the operator's: the asker's, or one handed on.
    pub fn carries_answer(&self) -> bool {
        self.from == crate::event::BOARD_ACTOR
            && ["ANSWER", "APPROVED"].contains(&self.kind.as_str())
    }

    /// Whether this doorbell carries the answer `a`: the operator's, or the answering agent's
    /// own tell (#1750).
    pub fn carries_answer_of(&self, a: &super::Answered) -> bool {
        self.carries_answer() || (self.kind == "ANSWER" && a.by.as_deref() == Some(&self.from))
    }

    /// Why ringing this doorbell now would be a false alarm, if it would: a status report that
    /// waited out a host reconnect. Questions and instructions (`ASK`, `BLOCKED`, ...) never go
    /// stale; past `MSG_EXPIRE` a tell goes to the coordinator (`dead_letters`) or, a quiet
    /// one, drops unrung (`quiet_drops`).
    pub fn stale(&self, now: DateTime<Utc>) -> Option<String> {
        (crate::event::TellKind::parse(&self.kind).is_status() && now - self.since > MSG_FRESH)
            .then(|| {
                format!(
                    "{} sent {}h ago, before this host came back",
                    self.kind,
                    (now - self.since).num_hours()
                )
            })
    }
}

impl Msg {
    /// How many rings a tell gets while unread. A calm kind (a report, an `IDLE`, an `INFO`)
    /// gets one retransmit, in case its first was dropped from a queue, not the whole backoff:
    /// ringing it on only repeats what the recipient most likely saw (#803).
    pub fn max_rings(&self) -> u32 {
        // A HELD is news once: the same wait re-rung is noise a person, not the recipient,
        // is the one to clear, and idle.rs re-sends nothing of the same text either (#456).
        // A BACK is one turn after a crash: whatever rings later wakes the agent as well.
        if ["HELD", "BACK"].contains(&self.kind.as_str()) {
            1
        } else if DIGEST_CALM_KINDS.contains(&self.kind.as_str()) {
            2
        } else {
            crate::state::MAX_RINGS
        }
    }

    /// Unread `MSG_EXPIRE` after it was sent: no longer rung, it goes to the coordinator — or,
    /// a quiet kind, drops unrung. A dead letter itself never expires, and neither does the merge
    /// brake: a STOP or HOLD holds until it is read (#2714).
    pub fn expired(&self, now: DateTime<Utc>) -> bool {
        ![DEADLETTER, "STOP", "HOLD"].contains(&self.kind.as_str()) && now - self.since > MSG_EXPIRE
    }
}

impl Msg {
    /// A host's observation about an agent (`HELD`, `IDLE`, `SLOW`, ...): what the
    /// board already shows. It is never typed to a working recipient and never digested: it waits
    /// unread for the recipient's next `agent-fleet read`, and past `MSG_EXPIRE` it drops unrung
    /// like any quiet tell. Some also ring a recipient at rest (`rings_at_rest`). Ringing each one woke a
    /// lead with its whole context for a status line, about 35 times a day per lead (#1162). A host's `STILL-WAITING`, `SPAWN-FAILED`, `DEADLETTER`,
    /// `DECISION`, `HUNG`, `STALLED`, `QUOTA`, `ACCOUNT`, `ORPHAN` and the root's `WAKE`/`TICK` are calls to act and still ring.
    pub fn silent(&self) -> bool {
        self.from.starts_with("host:") && SILENT_HOST_KINDS.contains(&self.kind.as_str())
    }

    /// A status line its recipient is rung for, once, when it is idle or done: an agent at rest
    /// has no next turn to read it at (#1930).
    pub fn rings_at_rest(&self) -> bool {
        self.silent() && ["IDLE", "SLOW", UNREAD].contains(&self.kind.as_str())
    }
}

/// The host-written kinds `Msg::silent` keeps off the doorbell.
/// Not `HUNG`/`STALLED` (the stall ladder escalates to the root only from their delivery),
/// `QUOTA` (sent once: the lead must re-route), `ACCOUNT` (the only notice of an expired login) or
/// `ORPHAN` (a process to kill, possibly holding the simulator lock; the hog tell is one too).
pub const SILENT_HOST_KINDS: [&str; 8] = [
    "HELD",
    "IDLE",
    "SLOW",
    "RATE_LIMIT",
    "INFO",
    "FYI",
    "UNMANAGED",
    "UNREAD",
];

/// The kind of the tell that hands an expired or orphaned tell to the coordinator.
pub const DEADLETTER: &str = "DEADLETTER";

/// The end `agent-fleet tell` gives a report it sent to the sender's lead instead of the root
/// (`State::lead_route`): the lead sees why, and the host hands it to the root after
/// `REROUTED_RINGS` unread rings.
pub const REROUTED: &str = "[sent to the root; rerouted to you, its sender's lead]";

/// Unread rings after which a rerouted report goes to the root.
pub const REROUTED_RINGS: u32 = 2;

/// The kind of the host-written tell that represents a batch of relayed tells to the coordinator.
pub const TELL_DIGEST: &str = "TELL-DIGEST";

/// Calm kinds get one unread retransmit. Other kinds keep the full backoff, even though
/// both now wait for the root's five-minute digest.
pub(super) const DIGEST_CALM_KINDS: [&str; 14] = [
    "ACK",
    "INFO",
    "FYI",
    "REPORT",
    "OPEN",
    "DONE",
    "IDLE",
    "HELD",
    "UNMANAGED",
    "MERGED",
    "RETIRE",
    "FIX",
    "DIGEST",
    "orphan-pr",
];

/// What the delivery loop must do with relayed tells to the coordinator. `held` are not rung on
/// their own; once `digest` is `Some`, the digest represents every id it lists.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TellDigestPlan {
    pub held: BTreeSet<String>,
    pub digest: Option<(Vec<String>, MsgSent)>,
    /// While the window is not over: when it began, and the digest it began with (`None`: the
    /// oldest tell's own time).
    pub window_from: Option<(DateTime<Utc>, Option<String>)>,
}

/// The part of `MAX_EVENT_BYTES` a tell digest leaves for what is not its lines: the
/// envelope (id, time, actor) and the digest's other fields.
const DIGEST_ENVELOPE: usize = 4 * 1024;

/// How many of `lines` (event id and text line, oldest first) one digest event holds, counted
/// as written: each line JSON-escaped, plus its id in `closes`.
pub(super) fn digest_fit(lines: &[(&String, String)]) -> usize {
    let mut left = crate::event::MAX_EVENT_BYTES - DIGEST_ENVELOPE;
    lines
        .iter()
        .take_while(|(id, line)| {
            // Two quotes on the line stand in for the id's quotes and comma.
            let size = serde_json::Value::from(line.as_str()).to_string().len() + id.len() + 3;
            left.checked_sub(size).map(|rest| left = rest).is_some()
        })
        .count()
}

/// The kind of the tell that tells a sender its tell to a working agent is still unread.
pub const UNREAD: &str = "UNREAD";

/// The kind of the tell that re-rings a lead whose agent's BLOCKED or QUESTION got no reply.
pub const STILL_WAITING: &str = "STILL-WAITING";

/// The kind of the tell that tells a sender, once, that nobody answered its question (#2967).
pub const UNANSWERED: &str = "UNANSWERED";

/// A tell to a working agent still unread this long after its send goes back to its sender.
pub const UNREAD_ESCALATE: chrono::Duration = chrono::Duration::minutes(10);

/// A `working` agent with no turn boundary this long is likely hung: unread tells to it go back.
pub const WORKING_HUNG: chrono::Duration = chrono::Duration::minutes(60);

/// A STOP or HOLD that became a dead letter.
fn dead_brake(tell: &Mail) -> bool {
    matches!(tell.msg.kind.as_str(), "STOP" | "HOLD")
        && matches!(tell.state(), MailState::DeadLettered { .. })
}

/// A status report or an informational tell: nothing for anyone to act on (#456: `TellKind`).
pub(super) fn quiet_kind(kind: &str) -> bool {
    let k = crate::event::TellKind::parse(kind);
    k.is_status() || k.is_informational()
}

impl State {
    /// Whether `m` is a tell that waits on purpose where `[tells] quiet_to_leads` is on: an
    /// agent's word for information (`TellKind::ring`) to a lead. The coordinator has its digest.
    fn waits_quietly(&self, from: &str, to: &str, kind: &str) -> bool {
        from.starts_with("agent:")
            && TellKind::parse(kind).ring() == TellRing::Waits
            && self.recipient(to).is_some_and(|to| {
                self.roles.get(to).is_some_and(|r| {
                    matches!(r.level, Level::ImplementationLead | Level::DomainLead)
                })
            })
    }

    /// How long such a tell is left undelivered on purpose: nothing that counts it lost, stuck
    /// or unread starts before this is over. `quiet`: the switch.
    pub fn waits_for(&self, from: &str, to: &str, kind: &str, quiet: bool) -> chrono::Duration {
        match quiet && self.waits_quietly(from, to, kind) {
            true => QUIET_WAIT,
            false => chrono::Duration::zero(),
        }
    }

    /// Whether the undelivered quiet tell `id` is left waiting now. Where it is not, one ring
    /// stands for all that wait: the recipient's `read` brings them.
    pub fn held_quiet(&self, id: &str, now: DateTime<Utc>) -> bool {
        let Some(m) = self.mail.get(id).map(|m| &m.msg) else {
            return false;
        };
        if !self.waits_quietly(&m.from, &m.to, &m.kind) {
            return false;
        }
        let to = self.recipient(&m.to);
        let mut oldest = (m.since, id);
        for (other, mail) in self.queued() {
            let o = &mail.msg;
            if self.recipient(&o.to) != to {
                continue;
            }
            match *mail.state() {
                // Rung since this one was sent: that ring's `read` brings it too.
                MailState::Delivered { at, .. } if at >= m.since && now - at < QUIET_WAIT => {
                    return true;
                }
                MailState::Sent if self.waits_quietly(&o.from, &o.to, &o.kind) => {
                    oldest = oldest.min((o.since, other.as_str()));
                }
                // One that rings at once is on its way: this one goes with it.
                MailState::Sent if !o.silent() && now - o.since < QUIET_WAIT => return true,
                _ => {}
            }
        }
        oldest.1 != id || now - oldest.0 < QUIET_WAIT
    }

    /// A `MERGED` tell to the root coordinator about a PR whose `merge.done` the log already
    /// holds, and that carries nothing beyond the PR, a sha and "merged", says nothing new
    /// (#456): its host closes it unrung. Any other word (another `#n`, a follow-up) rings it.
    pub fn merge_already_said(&self, m: &Msg) -> bool {
        crate::event::TellKind::parse(&m.kind.trim().to_ascii_uppercase())
            == crate::event::TellKind::Merged
            && self
                .recipient(&m.to)
                .is_some_and(|to| Some(to) == self.coordinator())
            && self.pr_in(&m.reference, &m.text).is_some_and(|(repo, pr)| {
                let key = Self::verdict_key(&repo, pr);
                let only = |w: &str| {
                    let w = w.trim_matches(crate::state::PUNCT);
                    w.is_empty()
                        || ["merged", "at", "pr"].contains(&w.to_ascii_lowercase().as_str())
                        || (w.len() >= 7 && w.chars().all(|c| c.is_ascii_hexdigit()))
                        || w.strip_prefix("#pr") == Some(&pr.to_string())
                        || !self.numbers_apart(&repo)
                            && w.strip_prefix('#') == Some(&pr.to_string())
                        || self.refers_to_pr(w, &repo, pr)
                };
                self.pr_merged(&key)
                    && [&m.reference, &m.text]
                        .iter()
                        .flat_map(|s| s.split_whitespace())
                        .all(only)
            })
    }

    /// Whether an `ASK` or `BLOCKED` tell to `to` also raises its ask or blocker (#456): only
    /// to the root coordinator or a lead. A plain worker's question stays a tell.
    pub fn tell_raises(&self, to: &str) -> bool {
        self.recipient(to).is_some_and(|r| self.lead_or_root(r))
    }

    /// What an `ASK` (`ask`) or `BLOCKED` tell from `by` raises on its task (#456): nothing
    /// unless [`State::tell_raises`] and [`State::tell_task`] find one; the open one an earlier
    /// tell with the same text (and, for `ASK`, the same addressee) raised, so a re-sent tell
    /// raises no second one; else a new one. An ask raised any other way (`agent-fleet ask`,
    /// another question, or another addressee) is never reused: the tell's note would have its
    /// recipient answer or pass it on.
    pub fn tell_raise(
        &self,
        by: &str,
        to: &str,
        ask: bool,
        reference: &str,
        said: &str,
    ) -> TellRaise {
        if !self.tell_raises(to) {
            return TellRaise::NotRaised;
        }
        let Some(task) = self.tell_task(by, reference) else {
            return TellRaise::NoTask;
        };
        let on = |t: &Option<String>| t.as_deref() == Some(task.as_str());
        let from_tell = |c: &Option<String>| {
            c.as_deref()
                .and_then(|c| c.split_once(" tell to "))
                .is_some_and(|(k, _)| k.eq_ignore_ascii_case("ASK"))
        };
        let target = self.recipient(to).map(|r| self.running_now(r));
        let same_to = |a: &Option<String>| {
            target.is_some()
                && a.as_deref()
                    .and_then(|a| self.recipient(a))
                    .map(|r| self.running_now(r))
                    == target
        };
        let found = if ask {
            self.asks
                .iter()
                .find(|(_, a)| {
                    a.open().is_some_and(|a| {
                        a.by == by
                            && on(&a.task)
                            && a.question == said
                            && from_tell(&a.context)
                            && same_to(&a.addressee)
                    })
                })
                .map(|(id, _)| id)
        } else {
            self.blockers
                .iter()
                .find(|(_, b)| b.by == by && on(&b.task) && b.what == said)
                .map(|(id, _)| id)
        };
        match found {
            Some(id) => TellRaise::Reuse {
                task,
                id: id.clone(),
            },
            None => TellRaise::Raise { task },
        }
    }

    /// The open task an `ASK` or `BLOCKED` tell from `me` is about (#456): `reference` when it
    /// names an open task `me` owns or leads the owner of, else the one open task `me` owns.
    /// `None` when that is not one task.
    pub fn tell_task(&self, me: &str, reference: &str) -> Option<String> {
        let open = |t: &Task| !matches!(t.phase, TaskPhase::Finished { .. });
        if let Some(t) = self.tasks.get(reference).filter(|t| open(t))
            && t.owner().is_some_and(|o| o == me || self.is_lead_of(me, o))
        {
            return Some(reference.to_string());
        }
        let mut mine = self
            .tasks
            .iter()
            .filter(|(_, t)| open(t) && t.owner() == Some(me))
            .map(|(id, _)| id);
        match (mine.next(), mine.next()) {
            (Some(id), None) => Some(id.clone()),
            _ => None,
        }
    }
}

/// [`State::tell_raise`]'s decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TellRaise {
    /// To a plain worker: a question between agents stays a tell.
    NotRaised,
    /// No single task to raise it on.
    NoTask,
    /// This tell already raised it, open as `id`.
    Reuse {
        task: String,
        id: String,
    },
    Raise {
        task: String,
    },
}

/// What a tell that brings a question to a lead says of it (#1750).
pub fn how_to_answer(id: &str) -> String {
    format!(
        "[ask {id}: `agent-fleet ask answer {id} \"<text>\"`; if it is not yours to decide and is the operator's (money, access, publishing, customer data, production, a weaker guard, lost work, a goal, what users see): `agent-fleet ask <task> \"<question>\" --passes {id} --rule <rule> --why <why>`]"
    )
}

/// A tell whose recipient is not up this long after it was sent goes to the coordinator.
pub const GONE_AFTER: chrono::Duration = chrono::Duration::minutes(10);

impl State {
    /// Whether `from` is an agent this hub knows nothing of: a host can be up here while the
    /// agents on it belong to another hub (#2634). One of ours long forgotten reads so too; no
    /// tell reaches it either.
    pub fn of_another_hub(&self, from: &str, now: DateTime<Utc>) -> bool {
        // A chat that hands a task in (`agent:<host>/chat/<id>`) is this hub's, never up.
        from.starts_with("agent:")
            && from.split('/').nth(1) != Some("chat")
            && !self.knows_agent(from, now)
            && !self.agents.remembers(from)
    }

    /// How a tell's line names its sender: the short name, or for one of another hub the full
    /// id, so that nobody takes it for this hub's agent of that name (#2634).
    pub fn sender(&self, from: &str, now: DateTime<Utc>) -> String {
        match self.of_another_hub(from, now) {
            true => format!("{from} (of another hub)"),
            false => crate::agent_id::short(from).to_string(),
        }
    }

    /// The tells of another hub's agents that wait here or were read here, newest first.
    pub fn told_by_another_hub(&self, now: DateTime<Utc>) -> Vec<&Msg> {
        let mut v: Vec<&Msg> = self
            .mail
            .values()
            .map(|m| &m.msg)
            .filter(|m| self.of_another_hub(&m.from, now))
            .collect();
        v.sort_by_key(|m| std::cmp::Reverse(m.since));
        v
    }

    /// Tells not rung yet, by id.
    // ponytail: built per call, the fleet holds tens of tells; index by state if it grows.
    pub fn msgs(&self) -> BTreeMap<String, &Msg> {
        self.mail
            .iter()
            .filter(|(_, m)| *m.state() == MailState::Sent)
            .map(|(id, m)| (id.clone(), &m.msg))
            .collect()
    }

    /// Tells rung and not read, by id.
    pub fn unread(&self) -> BTreeMap<String, Unread<'_>> {
        self.mail
            .iter()
            .filter_map(|(id, m)| match m.state() {
                MailState::Delivered { at, rings, to, .. } => Some((
                    id.clone(),
                    Unread {
                        msg: &m.msg,
                        delivered: *at,
                        // Those of another holder of its role are not this one's.
                        rings: match to {
                            Some(to) if self.recipient(&m.msg.to) != Some(to) => 0,
                            _ => *rings,
                        },
                    },
                )),
                _ => None,
            })
            .collect()
    }

    /// Whether the digest `id` stands for nothing anymore: no tell is batched in it. A
    /// member's `msg.read` — written while the tell still waited for the digest window —
    /// lands validly after the digest folds (`digested` reads), so every member can end
    /// read without the wrapper ever read; its rings then are pure noise (#456). A digest
    /// never lands with no member moved, so an empty batch means every member moved on.
    pub fn digest_spent(&self, id: &str) -> bool {
        self.mail.get(id).is_some_and(|m| m.msg.kind == TELL_DIGEST) && self.batched(id).is_empty()
    }

    /// Whether a letter about the tell `id` that comes back late still has something to ring for:
    /// the tell is unread, its sender is up, and a question has no answer yet. A STOP or HOLD
    /// rings whoever sent it (#2714).
    pub fn rings_late(&self, id: &str) -> bool {
        let Some(mail) = self.mail.get(id) else {
            return false;
        };
        let m = &mail.msg;
        if m.kind == TELL_DIGEST {
            return self.batched(id).iter().any(|id| self.rings_late(id));
        }
        // One in a digest that nobody read is unread too.
        if mail.ended().is_some() {
            return false;
        }
        if ["STOP", "HOLD"].contains(&m.kind.as_str()) {
            return true;
        }
        let gone = m.from.starts_with("agent:") && !self.agents.contains_key(&m.from);
        // A `QUESTION` is in `owed`, or in the `waiting` of a build before #2967.
        let answered = ["BLOCKED", "QUESTION"].contains(&m.kind.as_str())
            && !self.waiting.values().any(|w| w.id == id)
            && !self.owed.get(id).is_some_and(|o| self.still_owed(o));
        !gone && !answered
    }

    /// The last ring of the tell `id`, or of the digest standing for it.
    pub fn delivered_at(&self, id: &str) -> Option<DateTime<Utc>> {
        match self.mail.get(id)?.state() {
            MailState::Delivered { at, .. } => Some(*at),
            MailState::Digested { digest } => self.delivered_at(digest),
            _ => None,
        }
    }

    /// Every tell still on its way (`Mail::queued`), by id.
    pub fn queued(&self) -> impl Iterator<Item = (&String, &Mail)> {
        self.mail.iter().filter(|(_, m)| m.queued())
    }

    /// The one writer of a tell's state: `false` when there is no such tell or the table
    /// refuses the move.
    pub(super) fn move_mail(&mut self, id: &str, event: MailEvent) -> bool {
        let Some(m) = self.mail.get_mut(id) else {
            return false;
        };
        let moved = m.apply(event);
        if let (Some(at), Some((due, _))) = (m.ended(), &mut self.mail_due.0) {
            *due = at.min(*due);
        }
        // A letter that ends releases the tell it held, which may be past due by now.
        if moved && m.msg.kind == DEADLETTER && m.ended().is_some() {
            self.mail_due = MailDue(None);
        }
        if moved {
            self.peer_follow(id);
            self.owed_follow(id);
            self.closing_follow(id);
        }
        moved
    }

    /// Drops the tells that ended more than `READ_KEPT` before `now`, an event's `ts`. The map is
    /// scanned only when one can be due (`MailDue`).
    pub(super) fn prune_mail(&mut self, now: DateTime<Utc>) {
        let cut = now - READ_KEPT;
        let expired = |m: &Mail| m.ended().is_some_and(|at| at < cut);
        if let Some((due, len)) = self.mail_due.0
            && due >= cut
            && len == self.mail.len()
        {
            debug_assert!(
                !self
                    .mail
                    .values()
                    .any(|m| expired(m) && !self.held_brake(m)),
                "a tell is past due"
            );
            return;
        }
        // A dead STOP or HOLD stays as long as its letter brakes, and its old end is kept out
        // of `due`: reading the letter asks for the next scan (`move_mail`). One pass over the
        // mail, as this runs for every new tell; only the past-due brakes are looked at again.
        let mut brakes = Vec::new();
        let mut due = DateTime::<Utc>::MAX_UTC;
        self.mail.retain(|id, m| {
            if !expired(m) {
                if let Some(at) = m.ended() {
                    due = due.min(at);
                }
                return true;
            }
            let brake = dead_brake(m);
            if brake {
                brakes.push(id.clone());
            }
            brake
        });
        for id in brakes {
            if !self.mail.get(&id).is_some_and(|m| self.held_brake(m)) {
                self.mail.remove(&id);
            }
        }
        self.mail_due = MailDue(Some((due, self.mail.len())));
    }

    /// A STOP or HOLD that became a dead letter nobody has read yet (#2714).
    fn held_brake(&self, tell: &Mail) -> bool {
        dead_brake(tell)
            && matches!(tell.state(), MailState::DeadLettered { letter, .. }
                if self.mail.get(letter).is_some_and(|l| l.ended().is_none()))
    }

    /// Whether `id` is the letter a dead STOP or HOLD brakes through.
    fn brake_letter(&self, id: &str) -> bool {
        self.mail.values().any(|m| {
            dead_brake(m)
                && matches!(m.state(), MailState::DeadLettered { letter, .. } if letter == id)
        })
    }

    /// The tells the digest `digest` stands for.
    pub(super) fn batched(&self, digest: &str) -> Vec<String> {
        self.mail
            .iter()
            .filter(|(_, m)| matches!(m.state(), MailState::Digested { digest: d } if d == digest))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// #456: the tell is moot — quiet (`quiet_kind`: a status report or informational, nothing
    /// for anyone to act on) and tied by its reference to a task in a terminal state, so what
    /// it says is dead with the task. The host drops it unrung instead of dead-lettering or
    /// relaying it to the coordinator. Only the id ties it: a tell without a task reference, or
    /// one naming an open task — and every action kind, `READY`, `ASK`, `HANDOFF` and the rest,
    /// task or not — keeps the dead-letter fallback.
    pub(super) fn moot(&self, m: &Msg) -> bool {
        quiet_kind(&m.kind)
            && self
                .tasks
                .get(&m.reference)
                .is_some_and(|t| t.state().is_terminal())
    }

    /// Queued quiet tells that are dead anyway, as `(tell id, recipient)`: `host` drops them
    /// unrung — `msg.delivered` with `attempts` 0 and no ack, one log line a drop, never a
    /// ring — instead of dead-lettering or digesting them to the coordinator. The recipient's
    /// host drops one expired, an `FYI` whose recipient is `GONE_AFTER` gone, or a `moot` one
    /// that would relay (recipient gone, rerouted and unread past its rings, or a stale
    /// undelivered report). The recipient's host writes them; an expired one is also the
    /// coordinator host's to write — the recipient's may be gone — the same event either
    /// way. The fold refuses any other host's word. A quiet tell that is none of these is
    /// in flight to a live reader: delivered, or digested, as before.
    pub fn quiet_drops(&self, host: &str, now: DateTime<Utc>) -> Vec<(String, String)> {
        self.queued()
            .filter(|(_, m)| {
                m.msg.kind != DEADLETTER
                    && (quiet_kind(&m.msg.kind)
                        || m.msg.silent()
                        // A card's tell dies without a letter: its cards come again (#2173).
                        || m.msg.kind == TellKind::Card.wire() && m.msg.expired(now))
            })
            .filter_map(|(id, mail)| {
                let m = &mail.msg;
                let to = self.recipient(&m.to)?;
                let mine = agent_host(to) == Some(host);
                let gone = !self.agents.contains_key(to)
                    && self
                        .agents
                        .away_since(to)
                        .is_some_and(|at| now - at >= GONE_AFTER);
                let rerouted = m.text.ends_with(REROUTED)
                    && matches!(mail.state(), MailState::Delivered { at, rings, .. }
                        if *rings >= REROUTED_RINGS
                            && now - *at >= crate::state::retransmit_after(*rings));
                let stale = *mail.state() == MailState::Sent && m.stale(now).is_some();
                let moot = self.moot(m);
                (m.expired(now) && (mine || self.coordinator_on(host))
                    || mine && (gone && m.kind == "FYI" || moot && (gone || rerouted || stale)))
                    .then(|| (id.clone(), to.to_string()))
            })
            .collect()
    }

    /// Tells `host` must hand to the coordinator now, as `(id, dead letter)`: unread (delivered or
    /// not) `MSG_EXPIRE` after the send, or to an agent down (`agent.down`) for `GONE_AFTER`. The
    /// recipient's host hands them over; an expired one also the coordinator's host, for a
    /// recipient whose host is gone (both write the same event). A tell to a role nobody holds waits.
    pub fn dead_letters(&self, host: &str, now: DateTime<Utc>) -> Vec<(String, MsgSent)> {
        self.queued()
            .filter(|(_, m)| m.msg.kind != TellKind::Card.wire())
            // #456: a quiet tell dead anyway — moot, or expired — is the drop of
            // `quiet_drops`, never a relay.
            .filter(|(_, m)| {
                !self.moot(&m.msg)
                    && !((quiet_kind(&m.msg.kind) || m.msg.silent()) && m.msg.expired(now))
            })
            // A digest standing for nothing stays unrung and never dead-letters either (#456).
            .filter(|(id, _)| !self.digest_spent(id))
            .filter_map(|(id, mail)| {
                let m = &mail.msg;
                // An undelivered stale report goes in the digest (`report_digest`) instead.
                if *mail.state() == MailState::Sent && m.stale(now).is_some() {
                    return None;
                }
                let to = self.recipient(&m.to)?;
                let mine = agent_host(to) == Some(host);
                let heir = self.heir(to).filter(|_| mine);
                let gone = !self.agents.contains_key(to)
                    && self
                        .agents
                        .away_since(to)
                        .is_some_and(|at| now - at >= GONE_AFTER);
                // A letter goes on down a chain of handoffs, and from a holder that is down once to
                // the coordinator's role, where it stays. One that a STOP or HOLD brakes through
                // brakes the successor where it is (`unread_brake`).
                let goes_on = heir.is_some() || gone && m.to != COORDINATOR;
                if m.kind == DEADLETTER && (!goes_on || self.brake_letter(id)) {
                    return None;
                }
                if gone && m.kind == "FYI" {
                    return None;
                }
                // #456: a tell to an agent a handoff superseded goes once to its live
                // replacement, not to the coordinator, also while the old session is still up
                // (#1390). The letter keeps the DEADLETTER kind: older readers fold it the same.
                let why = if m.expired(now) && (mine || self.coordinator_on(host)) {
                    "expired"
                } else if heir.is_some() {
                    match mail.state() {
                        MailState::Sent => "recipient replaced",
                        _ => "recipient replaced; its old session may have seen this",
                    }
                } else if mine && gone {
                    "recipient gone"
                } else if mine
                    && m.text.ends_with(REROUTED)
                    && matches!(mail.state(), MailState::Delivered { at, rings, .. }
                        if *rings >= REROUTED_RINGS
                            && now - *at >= crate::state::retransmit_after(*rings))
                {
                    // A report the root's tell sent to a lead instead: unread there after its
                    // rings, it goes to the root after all, not a day later (#803).
                    "unread by the lead"
                } else {
                    return None;
                };
                let age = now - m.since;
                let text = format!(
                    "[{why}, queued {}h{:02}m ago from {} to {}, sent {}] {}",
                    age.num_hours(),
                    age.num_minutes() % 60,
                    m.from,
                    m.to,
                    m.since.format("%Y-%m-%d %H:%MZ"),
                    m.text
                );
                Some((
                    id.clone(),
                    MsgSent {
                        to: heir
                            .or_else(|| self.back_to_writer(m, to).filter(|_| gone))
                            .unwrap_or_else(|| COORDINATOR.into()),
                        kind: DEADLETTER.into(),
                        reference: m.reference.clone(),
                        text,
                        closes: Vec::new(),
                        group: None,
                        answer_by: None,
                    },
                ))
            })
            .collect()
    }

    /// The agent a tell the reviewer `to` never read goes back to (#2822): who wrote it, or who runs
    /// its work now, if up. Only a reviewer's, spawned for a pull request: the work of any other
    /// agent that is down has nobody to take it up but the coordinator. Not a STOP or HOLD, whose letter brakes a merge until it is read, nor what
    /// was meant for the coordinator.
    fn back_to_writer(&self, m: &Msg, to: &str) -> Option<String> {
        made_parts(&self.spawn_of(to)?.request.why)?;
        let writer = self.running_now(&m.from);
        let back = self.agents.contains_key(&writer)
            && self.coordinator() != Some(writer.as_str())
            && !matches!(m.kind.as_str(), "STOP" | "HOLD")
            && !m.text.ends_with(REROUTED);
        back.then_some(writer)
    }

    /// Whether a tell after `since` gave `id` something to do. The last one does not count while
    /// it is known that nobody read it, nor any before it: a replaced agent's go to its
    /// successor (#1390).
    pub(crate) fn told_work(&self, id: &str, since: DateTime<Utc>) -> bool {
        let Some(last) = self.told.get(id).filter(|t| **t > since) else {
            return false;
        };
        let mine = || {
            let to = |m: &Msg| self.recipient(&m.to).unwrap_or(&m.to) == id;
            self.mail.values().filter(move |m| to(&m.msg))
        };
        let read = |m: &Mail| matches!(m.state(), MailState::Read { .. });
        mine().any(|m| m.msg.since > since && read(m))
            || !mine().any(|m| m.msg.since == *last && !read(m))
    }

    /// Agents on `host` that asked (`BLOCKED`/`QUESTION`) at least `min` ago, sit not working, and
    /// whose lead has told them nothing since: `(agent, ask)`. A host's `STILL-WAITING` marks `rung`.
    pub fn unanswered(
        &self,
        host: &str,
        now: DateTime<Utc>,
        min: chrono::Duration,
    ) -> Vec<(&String, &Waiting)> {
        self.waiting
            .iter()
            .filter(|(id, w)| {
                !w.rung
                    && now - w.since >= min
                    && self
                        .agents
                        .get(id)
                        .is_some_and(|a| a.host == host && a.state != AgentState::Working)
            })
            .collect()
    }

    /// Tells on `host` still unread `UNREAD_ESCALATE` after the send, by a recipient that is not
    /// visibly working (idle, blocked, done: and `UNREAD_ESCALATE` after the delivery) or that has been `working` `WORKING_HUNG` without a
    /// turn boundary (likely hung): one `UNREAD` letter back to each sender that is up per
    /// recipient, naming every such tell, as `(first tell id, letter)`; the letter's `closes` holds
    /// the other tells. Each tell goes back once (`escalated`) and stays queued. A recipient that
    /// is mid-turn is never bounced for it. Status reports, informational tells and the fleet's own
    /// letters never go back.
    /// `untried`: why the host has not tried to ring a tell yet, for one it has not (#2972).
    pub fn escalations(
        &self,
        host: &str,
        now: DateTime<Utc>,
        quiet: bool,
        untried: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<(String, MsgSent)> {
        // The recipient's state, and each tell with why it was not rung.
        type Group<'a> = (String, Vec<(&'a String, &'a Msg, Option<String>)>);
        let mut groups: BTreeMap<(&str, &str), Group> = BTreeMap::new();
        for (id, m, delivered) in self
            .queued()
            .map(|(id, m)| match *m.state() {
                MailState::Delivered { at, .. } => (id, &m.msg, Some(at)),
                _ => (id, &m.msg, None),
            })
            .filter(|(id, m, _)| {
                !self.escalated.contains(*id)
                    && ![DEADLETTER, UNREAD].contains(&m.kind.as_str())
                    && !quiet_kind(&m.kind)
                    // One not rung yet may still be waiting on purpose.
                    && now - m.since
                        >= UNREAD_ESCALATE
                            + match self.mail.get(*id).map(Mail::state) {
                                Some(MailState::Sent) => self.waits_for(&m.from, &m.to, &m.kind, quiet),
                                _ => chrono::Duration::zero(),
                            }
                    && !m.expired(now)
                    && self.agents.contains_key(&m.from)
                    // A pane outside the fleet tree is never rung on the fleet's own
                    // initiative.
                    && self.in_tree(&m.from)
            })
        {
            let Some(to) = self.recipient(&m.to) else {
                continue;
            };
            let Some(a) = self.agents.get(to) else {
                continue;
            };
            // An agent stopped on its account cannot read until a human logs in (#460).
            if a.host != host || m.from == to || self.stopped_on_account(to) {
                continue;
            }
            // An agent that just turned idle or blocked has had no chance to read yet: give it
            // `UNREAD_ESCALATE` from the delivery (which working<->idle flaps do not reset).
            let grace = delivered.is_some_and(|d| now - d >= UNREAD_ESCALATE);
            let mut unrung = None;
            let is = match a.state {
                AgentState::Working if now - a.since >= WORKING_HUNG => {
                    let t = now - a.since;
                    format!(
                        "working with no turn boundary for {}h{:02}m",
                        t.num_hours(),
                        t.num_minutes() % 60
                    )
                }
                // Mid-turn: it cannot take mail until the turn ends, and the tell is retransmitted.
                AgentState::Working => continue,
                AgentState::Blocked if grace => "blocked".into(),
                // Its screen is unreadable: it may be mid-turn, so keep retransmitting.
                AgentState::Unknown => continue,
                AgentState::Idle | AgentState::Done if grace => "idle".into(),
                // Never delivered: a dialog keeps the ring from being typed, or it was typed and
                // not seen on the screen, and is not typed again. Measured from the later of the
                // send and the state, so an agent that just turned idle is rung first.
                AgentState::Blocked | AgentState::Idle | AgentState::Done
                    if delivered.is_none()
                        && !m.silent()
                        && now - m.since.max(a.since) >= UNREAD_ESCALATE =>
                {
                    unrung = Some(match untried(id) {
                        Some(why) => format!(" (not rung: {why})"),
                        None => " (ring not delivered)".into(),
                    });
                    match a.state {
                        AgentState::Blocked => "blocked".into(),
                        _ => "idle".into(),
                    }
                }
                AgentState::Blocked | AgentState::Idle | AgentState::Done => continue,
            };
            groups
                .entry((m.from.as_str(), to))
                .or_insert_with(|| (is, Vec::new()))
                .1
                .push((id, m, unrung));
        }
        groups
            .into_iter()
            .map(|((from, to), (is, mut tells))| {
                tells.sort_by_key(|(id, m, _)| (m.since, *id));
                // One reason for all is said once; else each tell's line has its own.
                let same = tells.iter().all(|t| t.2 == tells[0].2);
                let why = match &tells[0].2 {
                    Some(unrung) if same => format!("{is}{unrung}"),
                    _ => is.clone(),
                };
                let line = |(_, m, unrung): &(&String, &Msg, Option<String>)| {
                    let age = now - m.since;
                    format!(
                        "{} {} ({}h{:02}m){}: {}",
                        m.kind,
                        m.reference,
                        age.num_hours(),
                        age.num_minutes() % 60,
                        unrung.as_deref().filter(|_| !same).unwrap_or_default(),
                        m.text
                    )
                };
                // The oldest that fit one written event; the rest go back on a later pass.
                let lines: Vec<(&String, String)> = tells.iter().map(|t| (t.0, line(t))).collect();
                tells.truncate(digest_fit(&lines).max(1));
                let text = if let [(_, m, unrung)] = tells.as_slice() {
                    let age = now - m.since;
                    format!(
                        "[unread {}h{:02}m: {to} is {is}{} and has not read it] {} {}: {}",
                        age.num_hours(),
                        age.num_minutes() % 60,
                        unrung.as_deref().unwrap_or_default(),
                        m.kind,
                        m.reference,
                        m.text
                    )
                } else {
                    let lines: Vec<String> = tells.iter().map(line).collect();
                    format!(
                        "[unread: {to} is {why} and has not read {} tells]\n{}",
                        tells.len(),
                        lines.join("\n")
                    )
                };
                let first = &tells[0];
                let letter = MsgSent {
                    to: from.into(),
                    kind: UNREAD.into(),
                    reference: first.1.reference.clone(),
                    text,
                    closes: tells[1..].iter().map(|(id, ..)| (*id).clone()).collect(),
                    group: None,
                    answer_by: None,
                };
                (first.0.clone(), letter)
            })
            .collect()
    }

    /// The oldest tell to `id` rung at least twice and still unread `min` after its send: the
    /// agent had a ring and the retransmit wait to read it and did not (#348). Status reports,
    /// informational tells, `DEADLETTER`/`UNREAD` and its own tells never count.
    pub fn unheeded(&self, id: &str, now: DateTime<Utc>, min: chrono::Duration) -> Option<&Msg> {
        self.unread()
            .into_values()
            .filter(|u| {
                u.rings >= 2
                    && now - u.msg.since >= min
                    && self.recipient(&u.msg.to) == Some(id)
                    && u.msg.from != id
                    && ![DEADLETTER, UNREAD].contains(&u.msg.kind.as_str())
                    && !quiet_kind(&u.msg.kind)
                    && !u.msg.expired(now)
            })
            .map(|u| u.msg)
            .min_by_key(|m| m.since)
    }

    /// Whether the agent holding the coordinator role is up on `host`.
    pub(super) fn coordinator_on(&self, host: &str) -> bool {
        self.coordinator()
            .and_then(|c| self.agents.get(c))
            .is_some_and(|c| c.host == host)
    }

    /// The root's five-minute digest holds every tell [`State::digest_bypass`] does not let
    /// through. The digest never nests.
    fn tell_digestible(&self, m: &Msg) -> bool {
        m.kind != TELL_DIGEST && !m.silent() && !self.digest_bypass(&m.from, &m.kind, &m.reference)
    }

    /// What wakes the root at once instead of waiting for its digest (#812): BLOCKED, ASK, the
    /// merge brake (STOP, HOLD: an unread one stops every merge, so it must not sit in a
    /// digest), a card for the person (CARD, #2173), a machine about to freeze (HIGH-LOAD, #2367), the turn of a
    /// coordinator brought back after a crash (BACK, #2548), a human's tell, which is rare and must not sit
    /// unseen, the task a person gave through their chat (#2722), who waits for it to start, and
    /// the result of that task ([`State::ends_a_chats_wait`], #2951).
    pub fn digest_bypass(&self, from: &str, kind: &str, reference: &str) -> bool {
        [
            "BLOCKED",
            "ASK",
            "STOP",
            "HOLD",
            "CHECKS",
            "CARD",
            "HIGH-LOAD",
            "BACK",
        ]
        .contains(&kind)
            || from.starts_with("human:")
            || (kind == BOARD_TASK && reference.starts_with(CHAT_REF))
            || self.ends_a_chats_wait(from, kind, reference)
    }

    /// Relayed tells to the root coordinator held for one digest, so the coordinator wakes once
    /// per window, not once per tell. The first batch waits from its oldest tell; later batches
    /// wait until the previous digest's window ends. The digest lists sender, kind,
    /// ref, text and event id, oldest first, and `closes` every tell it represents. `apart`: a
    /// tell another letter already stands for, or that rings as itself: it is neither held nor
    /// in the digest, so it stops no other (#2972). A digest dated after `now` (a clock that was
    /// off) starts no window: it would hold every tell until that date.
    pub fn tell_digest(
        &self,
        host: &str,
        now: DateTime<Utc>,
        window: chrono::Duration,
        apart: &dyn Fn(&str) -> bool,
    ) -> TellDigestPlan {
        let mut plan = TellDigestPlan::default();
        let Some(root) = self.coordinator() else {
            return plan;
        };
        if agent_host(root) != Some(host) {
            return plan;
        }
        // Not yet rung, or rung, unread and due its retransmit, which the digest then carries
        // instead of a ring of its own. A tell rung lately is not shown again (#803).
        let unread = self.unread();
        let due = |id: &String, m: &Mail| match m.state() {
            MailState::Sent => true,
            MailState::Delivered { .. } => unread.get(id).is_some_and(|u| {
                u.rings < m.msg.max_rings()
                    && (u.rings == 0
                        || now - u.delivered >= crate::state::retransmit_after(u.rings))
            }),
            _ => false,
        };
        let mut batch: Vec<(&String, &Msg)> = self
            .mail
            .iter()
            .filter(|(id, m)| due(id, m) && !apart(id))
            // Nor a brake's letter: a digest left unread becomes a dead letter itself and
            // takes what it holds with it, which would release the brake (#2714).
            .filter(|(id, m)| m.msg.kind != DEADLETTER || !self.brake_letter(id))
            .map(|(id, m)| (id, &m.msg))
            .filter(|(_, m)| {
                self.recipient(&m.to) == Some(root)
                    && self.tell_digestible(m)
                    // Its host closes it unrung instead (#456).
                    && !self.merge_already_said(m)
                    && !m.expired(now)
                    && m.stale(now).is_none()
            })
            .collect();
        if batch.is_empty() {
            return plan;
        }
        plan.held = batch.iter().map(|(id, _)| (*id).clone()).collect();
        batch.sort_by_key(|(id, m)| (m.since, *id));
        let last_digest = self
            .mail
            .iter()
            .filter(|(_, m)| m.msg.kind == TELL_DIGEST && self.recipient(&m.msg.to) == Some(root))
            .map(|(id, m)| (m.msg.since, Some(id.clone())))
            .filter(|(since, _)| *since <= now)
            .max();
        // The window runs from the later of the last digest and this batch's oldest tell: a
        // lone tell rings as itself and writes no digest, so after a quiet spell the next one
        // still waits a full window from its own send.
        let window_from = batch.first().map(|(_, m)| (m.since, None)).max(last_digest);
        if window_from
            .as_ref()
            .is_some_and(|(at, _)| now - *at < window)
        {
            plan.window_from = window_from;
            return plan;
        }
        // A digest of one tell is that tell in another envelope (#456): it goes direct.
        if batch.len() == 1 {
            plan.held.clear();
            return plan;
        }
        // The oldest tells that fit one written event; the rest wait for the next digest. A
        // tell that leaves no room for a second goes direct, so there is always progress.
        let lines: Vec<(&String, String)> = batch
            .iter()
            .map(|(id, m)| {
                let line = format!(
                    "\n- {} {} {}: {} (event {})",
                    m.from, m.kind, m.reference, m.text, id
                );
                (*id, line)
            })
            .collect();
        let mut from = 0;
        let fit = loop {
            let fit = digest_fit(&lines[from..]);
            if fit > 1 || from == lines.len() {
                break fit;
            }
            plan.held.remove(lines[from].0);
            from += 1;
        };
        if fit == 0 {
            return plan;
        }
        let taken = &lines[from..from + fit];
        let mut text = format!("{fit} relayed tells:");
        taken.iter().for_each(|(_, line)| text.push_str(line));
        let ids: Vec<String> = taken.iter().map(|(id, _)| (*id).clone()).collect();
        plan.digest = Some((
            ids.clone(),
            MsgSent {
                to: COORDINATOR.into(),
                kind: TELL_DIGEST.into(),
                reference: "digest".into(),
                text,
                closes: ids,
                group: None,
                answer_by: None,
            },
        ));
        plan
    }

    /// Status reports (`Msg::stale`) still undelivered and unexpired to an agent on `host`,
    /// oldest first, as one `DEADLETTER` digest to the coordinator: a count, then one line
    /// each. `None` with none. A long absence costs the coordinator one message per sweep,
    /// never one per report; past `MSG_EXPIRE` a report drops instead (`quiet_drops`).
    pub fn report_digest(&self, host: &str, now: DateTime<Utc>) -> Option<(Vec<String>, MsgSent)> {
        let mut stale: Vec<(&String, &Msg)> = self
            .mail
            .iter()
            .filter(|(_, m)| *m.state() == MailState::Sent)
            .map(|(id, m)| (id, &m.msg))
            .filter(|(_, m)| m.stale(now).is_some() && !m.expired(now))
            .filter(|(_, m)| {
                // The recipient's host only: an expired report is the drop of `quiet_drops`,
                // on that host or the coordinator's, not a relay.
                self.recipient(&m.to)
                    .is_some_and(|to| agent_host(to) == Some(host))
            })
            // #456: tied to an ended task, the same drop, never a relay.
            .filter(|(_, m)| !self.moot(m))
            .collect();
        if stale.is_empty() {
            return None;
        }
        stale.sort_by_key(|(id, m)| (m.since, *id));
        let n = stale.len();
        let mut text = format!(
            "{n} status report{} unread over 6 h:",
            if n == 1 { "" } else { "s" }
        );
        for (_, m) in &stale {
            let age = now - m.since;
            text.push_str(&format!(
                "\n- {}h{:02}m ago {} → {} {} {}: {}",
                age.num_hours(),
                age.num_minutes() % 60,
                self.sender(&m.from, now),
                crate::agent_id::short(&m.to),
                m.kind,
                m.reference,
                m.text
            ));
        }
        let ids: Vec<String> = stale.iter().map(|(id, _)| (*id).clone()).collect();
        Some((
            ids.clone(),
            MsgSent {
                to: COORDINATOR.into(),
                kind: DEADLETTER.into(),
                reference: "digest".into(),
                text,
                closes: ids,
                group: None,
                answer_by: None,
            },
        ))
    }

    /// Tells to `me` (by id, or by a role it holds) not read yet and not expired at `now`,
    /// delivered or not, oldest first: what `agent-fleet read` shows and acks.
    pub fn unread_for(&self, me: &str, now: DateTime<Utc>) -> Vec<(&String, &Msg)> {
        // herdr may still call the pane what a rename or a succession replaced.
        let me = self.current(me);
        let mine = |m: &Msg| m.to == me || self.recipient(&m.to) == Some(me);
        let mut v: Vec<_> = self
            .queued()
            .map(|(id, m)| (id, &m.msg))
            .filter(|(_, m)| mine(m) && m.stale(now).is_none() && !m.expired(now))
            .collect();
        v.sort_by_key(|(id, m)| (m.since, *id));
        v
    }

    /// An unread STOP or HOLD (the merge brake, #855) whose ref is `repo#pr`, to `me`, a role
    /// it holds (what `agent-fleet read` shows and releases) or one it replaced: the oldest. One
    /// that became a dead letter counts until the letter is read (#2714).
    pub fn unread_brake(&self, repo: &str, pr: u64, me: &str) -> Option<(&String, &Msg)> {
        // Either form, however the repository numbers: a brake too many only stops a merge.
        let targets = [format!("{repo}#{pr}"), format!("{repo}#pr{pr}")];
        let me = self.current(me);
        let mine = |to: &str| {
            let mut next = self.recipient(to);
            // Bounded: a chain of replacements is short, and a loop in one must not hang a merge.
            for _ in 0..16 {
                match next {
                    Some(id) if self.current(id) == me => return true,
                    Some(id) => next = self.superseded(id),
                    None => break,
                }
            }
            to == me
        };
        self.mail
            .iter()
            .filter(|(_, m)| m.queued() || self.held_brake(m))
            .filter(|(_, m)| matches!(m.msg.kind.as_str(), "STOP" | "HOLD"))
            .filter(|(_, m)| {
                targets
                    .iter()
                    .any(|t| m.msg.reference.eq_ignore_ascii_case(t))
            })
            .filter(|(_, m)| mine(&m.msg.to))
            // The one to read is the letter, once there is one.
            .map(|(id, m)| match m.state() {
                MailState::DeadLettered { letter, .. } => (letter, &m.msg),
                _ => (id, &m.msg),
            })
            .min_by_key(|(id, m)| (m.since, *id))
    }

    /// Whether the last ring of the tell `id` is proven taken by `me` (#811): rung to `me`, not
    /// to another holder of its role.
    pub fn taken(&self, id: &str, me: &str) -> bool {
        let me = self.current(me);
        matches!(
            self.mail.get(id).map(Mail::state),
            Some(MailState::Delivered { taken: true, to: Some(to), .. }) if to == me
        )
    }

    /// Tells `me` sent that the state still holds, oldest first, with where each is.
    pub fn outbox(&self, me: &str) -> Vec<(&String, &str, DateTime<Utc>, MailStatus)> {
        let me = self.current(me);
        let mut v: Vec<_> = self
            .mail
            .iter()
            .filter(|(_, m)| m.msg.from == me)
            .map(|(id, m)| {
                let status = match m.state() {
                    MailState::Sent => MailStatus::Sent,
                    MailState::Delivered { .. } => MailStatus::Delivered,
                    MailState::Digested { digest } => {
                        match self.mail.get(digest).map(Mail::state) {
                            Some(MailState::Delivered { .. }) => MailStatus::Delivered,
                            _ => MailStatus::Sent,
                        }
                    }
                    MailState::Read { .. } => MailStatus::Read,
                    MailState::DeadLettered { .. } => MailStatus::DeadLettered,
                    MailState::Dropped { .. } => MailStatus::Dropped,
                };
                (id, m.msg.to.as_str(), m.msg.since, status)
            })
            .collect();
        v.sort_by_key(|(id, _, since, _)| (*since, *id));
        v
    }

    /// Tells still undelivered to `to` (`coordinator` follows its holder): how many, and the oldest.
    pub fn pending_for(&self, to: &str) -> (usize, Option<DateTime<Utc>>) {
        let who = self.recipient(to);
        let msgs = self.msgs();
        let mine = msgs
            .values()
            .filter(|m| m.to == to || (who.is_some() && self.recipient(&m.to) == who));
        mine.fold((0, None), |(n, old), m| {
            (
                n + 1,
                Some(old.map_or(m.since, |o: DateTime<Utc>| o.min(m.since))),
            )
        })
    }
}

/// The window and the head-count of the loop guard: the same sender+type+text to this many other
/// agents within this long is forwarded to the sender's lead instead of rung.
pub const LOOP_WINDOW: Duration = Duration::minutes(10);

/// The kind of the host's nudge to rotate. The session that rotates acks it: it is that
/// session's, and the next one, under the same name, must never be rung with it (#414).
pub const NUDGE_KIND: &str = "ROTATE";

/// Deliveries after which an unread tell is rung no more (about 2 h 15 min of retransmits): an
/// agent that never runs `agent-fleet read` is not typed into all day. It stays unread on the board.
pub(crate) const MAX_RINGS: u32 = 6;

/// How long a delivered tell waits for its `msg.read` after its `rings`-th delivery before it is
/// rung again: 5 min, doubling, at most an hour.
pub(crate) fn retransmit_after(rings: u32) -> chrono::Duration {
    let first = chrono::Duration::minutes(5);
    (first * 2i32.saturating_pow(rings.saturating_sub(1))).min(chrono::Duration::hours(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::{ev, from, role, role_led};

    #[test]
    fn agent_tells_are_kept_ten_minutes_and_capped() {
        let mut s = State::default();
        let tell = |mins: i64, to: &str| {
            let mut e = ev(
                ActorKind::Agent,
                Known::MsgSent(MsgSent {
                    to: to.into(),
                    kind: "INFO".into(),
                    reference: "x".into(),
                    text: "hi".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
            .into_event();
            e.ts = "2026-12-06T10:00:00Z".parse::<DateTime<Utc>>().unwrap()
                + chrono::Duration::minutes(mins);
            e
        };
        s.apply(&tell(0, "agent:h/s/x"));
        s.apply(&tell(5, "agent:h/s/y"));
        assert_eq!(s.recent_tells.len(), 2);
        assert_eq!(s.recent_tells[0].from, "agent:h/s/a");
        assert_eq!(s.recent_tells[0].reference, "x");
        s.apply(&tell(11, "agent:h/s/z"));
        let to: Vec<&str> = s.recent_tells.iter().map(|t| t.to.as_str()).collect();
        assert_eq!(to, ["agent:h/s/y", "agent:h/s/z"], "the first aged out");
        for _ in 0..MAX_RECENT_TELLS + 5 {
            s.apply(&tell(11, "agent:h/s/w"));
        }
        assert_eq!(s.recent_tells.len(), MAX_RECENT_TELLS);
    }

    impl State {
        /// Where the doorbell `id` is: sent (waiting for a ring), delivered (not read), or read.
        fn mail_status(&self, id: &str) -> Option<MailStatus> {
            Some(match self.mail.get(id)?.state() {
                MailState::Sent => MailStatus::Sent,
                MailState::Delivered { .. } => MailStatus::Delivered,
                MailState::Digested { .. } => return None,
                MailState::Read { .. } => MailStatus::Read,
                MailState::DeadLettered { .. } => MailStatus::DeadLettered,
                MailState::Dropped { .. } => MailStatus::Dropped,
            })
        }
    }

    #[test]
    fn a_lead_answer_written_before_the_question_does_not_close_it() {
        let t0: DateTime<Utc> = "2026-11-22T10:00:00Z".parse().unwrap();
        let tell = |s: &mut State, m: i64, from: &str, to: &str, kind: &str| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: from.into(),
            };
            let body = Known::MsgSent(MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: "r".into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let mut e = Envelope::new(actor, "p", body).into_event();
            e.ts = t0 + chrono::Duration::minutes(m);
            s.apply(&e);
        };
        let (a, lead) = ("agent:h/s/a", "agent:h/s/lead");
        let mut s = State::default();
        for id in [a, lead] {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: id.into(),
            };
            let up = Known::AgentUp(AgentUp {
                agent: id.into(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
            });
            s.apply(&Envelope::new(actor, "p", up).into_event());
        }
        tell(&mut s, 10, a, lead, "BLOCKED");
        tell(&mut s, 9, lead, a, "FIX");
        assert!(s.waiting.contains_key(a));
        tell(&mut s, 11, lead, a, "FIX");
        assert!(!s.waiting.contains_key(a));
    }

    #[test]
    fn a_tell_from_anyone_but_a_host_is_remembered() {
        let t0 = Utc::now();
        let at = |mins: i64, actor: &str, body| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: actor.into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0 + chrono::Duration::minutes(mins);
            e
        };
        let (a, lead, peer) = ("agent:h/s/a", "agent:h/s/lead", "agent:h/s/peer");
        let tell = |to: &str| {
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: "FIX".into(),
                reference: "r".into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        };
        let mut s = State::default();
        for id in [a, lead, peer] {
            s.apply(&at(
                0,
                id,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                }),
            ));
        }
        s.roles.insert(
            a.into(),
            Role {
                level: Level::Implementer,
                lead: Some(lead.into()),
                domain: None,
                by: "x".into(),
                since: t0,
            },
        );
        s.apply(&at(1, peer, tell(a)));
        assert_eq!(s.told[a], t0 + chrono::Duration::minutes(1), "a peer too");
        s.apply(&at(2, lead, tell(a)));
        assert_eq!(s.told[a], t0 + chrono::Duration::minutes(2));
        // a broadcast is new work only from its lead
        for (mins, from) in [(7, peer), (8, lead)] {
            let mut e = at(mins, from, tell(a));
            let Body::Known(Known::MsgSent(m)) = &mut e.body else {
                unreachable!()
            };
            m.group = Some("g".into());
            s.apply(&e);
            let want = if from == lead { 8 } else { 2 };
            assert_eq!(s.told[a], t0 + chrono::Duration::minutes(want), "{from}");
        }
        s.apply(&at(2, lead, tell(a)));
        // neither its own tell nor one to an agent that is not up counts
        s.apply(&at(2, a, tell(a)));
        s.apply(&at(2, lead, tell("agent:h/s/ghost")));
        assert_eq!(s.told.len(), 1);
        for kind in [ActorKind::Host, ActorKind::Hub] {
            let mut e = at(9, "host:h", tell(a));
            e.actor.kind = kind;
            s.apply(&e);
        }
        assert_eq!(s.told[a], t0 + chrono::Duration::minutes(2));
        s.apply(&at(
            3,
            "host:h",
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: None,
                session: None,
            }),
        ));
        assert!(s.told.is_empty());
    }

    #[test]
    fn a_blocked_tell_stays_unanswered_until_the_lead_tells_the_agent_or_it_works() {
        let t0 = Utc::now();
        let at = |mins: i64, kind: ActorKind, actor: &str, id: &str, re: Option<&str>, body| {
            let mut e = Envelope::new(
                Actor {
                    kind,
                    id: actor.into(),
                },
                "p",
                body,
            );
            e.id = id.into();
            e.re = re.map(str::to_string);
            let mut e = e.into_event();
            e.ts = t0 + chrono::Duration::minutes(mins);
            e
        };
        let (a, lead) = ("agent:h/s/a", "agent:h/s/lead");
        let msg = |to: &str, kind: &str| {
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: kind.into(),
                reference: "r".into(),
                text: "which way?".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        };
        let up = |state| {
            Known::AgentUp(AgentUp {
                agent: a.into(),
                host: "h".into(),
                kind: None,
                pane: None,
                state,
            })
        };
        let min = chrono::Duration::minutes(10);
        let at20 = t0 + chrono::Duration::minutes(20);
        let fresh = || {
            let mut s = State::default();
            s.apply(&at(0, ActorKind::Agent, a, "u", None, up(AgentState::Idle)));
            s.apply(&at(1, ActorKind::Agent, a, "m", None, msg(lead, "BLOCKED")));
            s
        };
        // idle, nobody answered, past the limit: unanswered; before it: not yet
        let s = fresh();
        assert_eq!(s.unanswered("h", at20, min).len(), 1);
        assert!(
            s.unanswered("h", t0 + chrono::Duration::minutes(5), min)
                .is_empty()
        );
        assert!(s.unanswered("other", at20, min).is_empty());
        // an ask from an agent that is not up is not tracked
        let mut s = State::default();
        s.apply(&at(1, ActorKind::Agent, a, "m", None, msg(lead, "BLOCKED")));
        assert!(s.waiting.is_empty());
        // a status kind is no ask
        let mut s = State::default();
        s.apply(&at(0, ActorKind::Agent, a, "u", None, up(AgentState::Idle)));
        s.apply(&at(1, ActorKind::Agent, a, "m", None, msg(lead, "DONE")));
        assert!(s.unanswered("h", at20, min).is_empty());
        // the lead tells the agent anything: answered
        let mut s = fresh();
        s.apply(&at(2, ActorKind::Agent, lead, "r", None, msg(a, "ANSWER")));
        assert!(s.unanswered("h", at20, min).is_empty());
        // somebody else telling it is no answer
        let mut s = fresh();
        s.apply(&at(
            2,
            ActorKind::Agent,
            "agent:h/s/z",
            "r",
            None,
            msg(a, "HI"),
        ));
        assert_eq!(s.unanswered("h", at20, min).len(), 1);
        // the agent resumes working: answered
        let mut s = fresh();
        s.apply(&at(
            2,
            ActorKind::Host,
            "host:h",
            "w",
            None,
            Known::AgentState(AgentStateChanged {
                bg_job: None,
                agent: a.into(),
                state: AgentState::Working,
                session: None,
            }),
        ));
        assert!(s.unanswered("h", at20, min).is_empty());
        // the host's STILL-WAITING (re = the ask) is rung once
        let mut s = fresh();
        s.apply(&at(
            12,
            ActorKind::Host,
            "host:h",
            "sw",
            Some("m"),
            msg(lead, STILL_WAITING),
        ));
        assert!(s.unanswered("h", at20, min).is_empty());
        // a role-addressed ask is answered by whoever holds the role
        let mut s = State::default();
        s.apply(&at(0, ActorKind::Agent, a, "u", None, up(AgentState::Idle)));
        s.apply(&at(
            1,
            ActorKind::Agent,
            a,
            "m",
            None,
            msg(COORDINATOR, "BLOCKED"),
        ));
        assert_eq!(s.unanswered("h", at20, min).len(), 1);
    }

    #[test]
    fn a_tell_goes_sent_then_delivered_then_read_and_only_its_recipient_reads_it() {
        let t0 = Utc::now();
        let at = |mins, actor: &str, re: Option<&str>, body| {
            let kind = if actor.starts_with("host:") {
                ActorKind::Host
            } else {
                ActorKind::Agent
            };
            let mut e = Envelope::new(
                Actor {
                    kind,
                    id: actor.into(),
                },
                "p",
                body,
            );
            e.id = format!("e{mins}");
            e.re = re.map(str::to_string);
            let mut e = e.into_event();
            e.ts = t0 + chrono::Duration::minutes(mins);
            e
        };
        let to = "agent:h/s/b";
        let sent = Known::MsgSent(MsgSent {
            to: to.into(),
            kind: "ASK".into(),
            reference: "r".into(),
            text: "t".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let delivered = || {
            Known::MsgDelivered(MsgDelivered {
                to: to.into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            })
        };
        let mut s = State::default();
        s.apply(&at(0, "agent:h/s/a", None, sent));
        assert_eq!(s.mail_status("e0"), Some(MailStatus::Sent));
        s.apply(&at(1, "host:h", Some("e0"), delivered()));
        assert!(
            s.msgs().is_empty(),
            "delivered: no longer waiting for a ring"
        );
        assert_eq!(s.mail_status("e0"), Some(MailStatus::Delivered));
        assert_eq!(
            s.unread_for(to, t0 + chrono::Duration::minutes(9)).len(),
            1,
            "delivered and unread: still in the inbox"
        );
        assert!(s.unread_for("agent:h/s/a", t0).is_empty());
        assert_eq!(s.outbox("agent:h/s/a")[0].3, MailStatus::Delivered);
        let u = &s.unread()["e0"];
        assert_eq!(
            (u.rings, u.delivered, u.msg.since),
            (1, t0 + chrono::Duration::minutes(1), t0)
        );
        // A retransmit: delivered again, the ring counted, the clock restarted.
        s.apply(&at(6, "host:h", Some("e0"), delivered()));
        assert_eq!(s.unread()["e0"].rings, 2);
        assert_eq!(
            s.unread()["e0"].delivered,
            t0 + chrono::Duration::minutes(6)
        );
        // Someone else's ack is not an ack.
        s.apply(&at(
            7,
            "agent:h/s/c",
            Some("e0"),
            Known::MsgRead(MsgRead {}),
        ));
        assert_eq!(s.mail_status("e0"), Some(MailStatus::Delivered));
        s.apply(&at(8, to, Some("e0"), Known::MsgRead(MsgRead {})));
        assert!(s.unread().is_empty());
        assert_eq!(s.mail_status("e0"), Some(MailStatus::Read));
        assert_eq!(
            s.mail["e0"].ended(),
            Some(t0 + chrono::Duration::minutes(8))
        );
        assert!(
            s.unread_for(to, t0 + chrono::Duration::minutes(9))
                .is_empty()
        );
        assert_eq!(s.outbox("agent:h/s/a")[0].3, MailStatus::Read);
        // An expired tell is never shown, even before its host closes it.
        s.apply(&at(
            10,
            "agent:h/s/a",
            None,
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: "FYI".into(),
                reference: "r".into(),
                text: "old".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert_eq!(s.unread_for(to, t0 + chrono::Duration::hours(23)).len(), 1);
        assert!(
            s.unread_for(to, t0 + chrono::Duration::hours(25))
                .is_empty()
        );
        // Read is kept 24 h, then pruned by a later event.
        s.apply(&at(
            8 + 24 * 60 + 1,
            "agent:h/s/a",
            None,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/c".into(),
                kind: "FYI".into(),
                reference: "r".into(),
                text: "later".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        ));
        assert_eq!(s.mail_status("e0"), None);
    }

    #[test]
    fn a_tell_pulled_before_its_ring_is_never_rung_and_a_dropped_report_is_not_unread() {
        let t0 = Utc::now();
        let at = |mins, actor: &str, re: Option<&str>, body| {
            let kind = if actor.starts_with("host:") {
                ActorKind::Host
            } else {
                ActorKind::Agent
            };
            let mut e = Envelope::new(
                Actor {
                    kind,
                    id: actor.into(),
                },
                "p",
                body,
            );
            e.id = format!("e{mins}");
            e.re = re.map(str::to_string);
            let mut e = e.into_event();
            e.ts = t0 + chrono::Duration::minutes(mins);
            e
        };
        let sent = |to: &str| {
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: "DONE".into(),
                reference: "r".into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        };
        let mut s = State::default();
        s.apply(&at(0, "agent:h/s/a", None, sent("agent:h/s/b")));
        s.apply(&at(
            1,
            "agent:h/s/b",
            Some("e0"),
            Known::MsgRead(MsgRead {}),
        ));
        assert!(s.msgs().is_empty() && s.unread().is_empty());
        assert_eq!(s.mail_status("e0"), Some(MailStatus::Read));
        // A stale report closed unrung (`attempts: 0`) was never shown: it is not unread.
        s.apply(&at(2, "agent:h/s/a", None, sent("agent:h/s/b")));
        s.apply(&at(
            3,
            "host:h",
            Some("e2"),
            Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/b".into(),
                observed: AgentState::Idle,
                rung: None,
                attempts: Some(0),
                ack: false,
                session: None,
                taken: false,
            }),
        ));
        assert!(s.unread().is_empty());
        assert_eq!(s.mail_status("e2"), Some(MailStatus::Dropped));
        // A ring older than the ack (no `ack`): delivered for good, never unread, never rung again.
        s.apply(&at(4, "agent:h/s/a", None, sent("agent:h/s/b")));
        s.apply(&at(
            5,
            "host:h",
            Some("e4"),
            Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/b".into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: false,
                session: None,
                taken: false,
            }),
        ));
        assert!(s.msgs().is_empty() && s.unread().is_empty());
    }

    #[test]
    fn expired_and_orphaned_tells_go_to_the_coordinator_from_the_recipients_host_once() {
        let now = Utc::now();
        let mut s = State::default();
        let msg = |to: &str, kind: &str, mins: i64| Msg {
            from: "agent:h/s/lead".into(),
            to: to.into(),
            kind: kind.into(),
            reference: "x#1".into(),
            text: "which?".into(),
            since: now - chrono::Duration::minutes(mins),
        };
        let up = |s: &mut State, id: &str| {
            s.agents.insert(
                id.into(),
                serde_json::from_value(serde_json::json!({
                    "host": agent_host(id), "state": "idle", "since": now
                }))
                .unwrap(),
            );
        };
        up(&mut s, "agent:h/s/a");
        up(&mut s, "agent:k/s/far");
        s.mail.insert(
            "fresh".into(),
            crate::tell::Mail::sent(msg("agent:h/s/a", "ASK", 60)),
        );
        s.mail.insert(
            "old".into(),
            crate::tell::Mail::sent(msg("agent:h/s/a", "ASK", 25 * 60)),
        );
        s.mail.insert(
            "unread-old".into(),
            crate::tell::Mail::delivered(
                msg("agent:h/s/a", "FYI", 25 * 60),
                now - chrono::Duration::hours(24),
                6,
            ),
        );
        // Down 11 min: its tells go. Down 2 min (a listing flap) with a 30 min old tell: it waits.
        s.agents
            .insert_away("agent:h/s/gone".into(), now - chrono::Duration::minutes(11));
        s.agents
            .insert_away("agent:h/s/flap".into(), now - chrono::Duration::minutes(2));
        s.mail.insert(
            "gone".into(),
            crate::tell::Mail::sent(msg("agent:h/s/gone", "ASK", 12)),
        );
        s.mail.insert(
            "flap".into(),
            crate::tell::Mail::sent(msg("agent:h/s/flap", "ASK", 30)),
        );
        s.mail.insert(
            "never-seen".into(),
            crate::tell::Mail::sent(msg("agent:h/s/nobody", "ASK", 30)),
        );
        s.mail.insert(
            "elsewhere".into(),
            crate::tell::Mail::sent(msg("agent:k/s/far", "ASK", 25 * 60)),
        );
        s.mail.insert(
            "dl".into(),
            crate::tell::Mail::sent(msg(COORDINATOR, DEADLETTER, 50 * 60)),
        );
        let got = s.dead_letters("h", now);
        let ids: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
        // An expired FYI is quiet: it drops unrung (`quiet_drops`), never a dead letter.
        assert_eq!(ids, vec!["gone", "old"], "{got:?}");
        assert!(
            s.quiet_drops("h", now)
                .contains(&("unread-old".to_string(), "agent:h/s/a".to_string())),
            "the expired FYI drops instead: {:?}",
            s.quiet_drops("h", now)
        );
        let (_, dl) = &got[1];
        assert_eq!(
            (dl.to.as_str(), dl.kind.as_str()),
            (COORDINATOR, DEADLETTER)
        );
        assert_eq!(dl.reference, "x#1");
        assert!(
            dl.text.starts_with(
                "[expired, queued 25h00m ago from agent:h/s/lead to agent:h/s/a, sent "
            ) && dl.text.ends_with("] which?"),
            "{}",
            dl.text
        );
        assert!(got[0].1.text.starts_with("[recipient gone, "));
        assert_eq!(s.dead_letters("k", now).len(), 1, "the far host's own");
        // The coordinator's host also hands over expired tells, for a recipient's host that is gone:
        // the same events, by the same ids.
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AgentRole(AgentRole {
                    agent: "agent:k/s/far".into(),
                    level: Some(Level::RootCoordinator),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        let ids: Vec<String> = s
            .dead_letters("k", now)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec!["elsewhere", "old"], "never a gone one");
        // And the coordinator's host drops an expired quiet tell for a recipient whose host
        // is gone: the same event the recipient's host would write.
        assert!(
            s.quiet_drops("k", now)
                .contains(&("unread-old".to_string(), "agent:h/s/a".to_string())),
            "the coordinator's host drops it too: {:?}",
            s.quiet_drops("k", now)
        );

        // The host's dead letter closes the original in the same event; an agent's does not.
        let dead = |actor: ActorKind, re: &str| {
            let mut e = ev(actor, Known::MsgSent(got[1].1.clone()))
                .re(re)
                .into_event();
            e.ts = now;
            e
        };
        s.apply(&dead(ActorKind::Agent, "old"));
        assert!(s.msgs().contains_key("old"));
        s.apply(&dead(ActorKind::Host, "old"));
        s.apply(&dead(ActorKind::Host, "unread-old"));
        assert!(!s.msgs().contains_key("old") && s.unread().is_empty());
        let ids: Vec<String> = s
            .dead_letters("h", now)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec!["gone".to_string()], "each goes once");
        // A second hand-over of a tell already closed (a lagging view) adds nothing.
        let n = s.msgs().len();
        s.apply(&dead(ActorKind::Host, "old"));
        assert_eq!(s.msgs().len(), n);
    }

    /// #456: the coordinator's digest once relayed hundreds of dead letters at once, every one
    /// about a task that had already ended — nothing in them to act on. A quiet tell whose
    /// reference names a task in a terminal state is moot: it is dropped at the recipient
    /// host's word, never dead-lettered or digested to the coordinator. An action kind —
    /// `READY`, `ASK`, `HANDOFF` — keeps the dead-letter fallback, ended task or not.
    #[test]
    fn a_quiet_tell_tied_to_an_ended_task_is_dropped_not_relayed() {
        let now = Utc::now();
        let mut s = State::default();
        let msg = |to: &str, kind: &str, reference: &str, mins: i64| Msg {
            from: "agent:h/s/lead".into(),
            to: to.into(),
            kind: kind.into(),
            reference: reference.into(),
            text: "which?".into(),
            since: now - chrono::Duration::minutes(mins),
        };
        s.agents.insert(
            "agent:h/s/a".into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "state": "idle", "since": now
            }))
            .unwrap(),
        );
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "ended",
                crate::event::TaskState::Completed,
                Some("agent:h/s/a".into()),
                now - chrono::Duration::hours(30),
            ),
        );
        s.tasks.insert(
            "task:p/2".into(),
            crate::state::task_for_test(
                "p",
                "open",
                crate::event::TaskState::Working,
                Some("agent:h/s/a".into()),
                now - chrono::Duration::hours(30),
            ),
        );
        // Expired, quiet, tied to the ended task: moot.
        s.mail.insert(
            "moot-expired".into(),
            crate::tell::Mail::sent(msg("agent:h/s/a", "DONE", "task:p/1", 25 * 60)),
        );
        // Expired and quiet without a task at all — a record-check's `FYI`: dropped too.
        s.mail.insert(
            "quiet-expired".into(),
            crate::tell::Mail::sent(msg("agent:h/s/a", "FYI", "record-check", 25 * 60)),
        );
        // Expired, tied to the ended task, but an action kind: still the root's to hear.
        s.mail.insert(
            "action-ended".into(),
            crate::tell::Mail::sent(msg("agent:h/s/a", "ASK", "task:p/1", 25 * 60)),
        );
        // Expired, tied to an open task: still the root's to hear.
        s.mail.insert(
            "open-task".into(),
            crate::tell::Mail::sent(msg("agent:h/s/a", "ASK", "task:p/2", 25 * 60)),
        );
        // Expired, no task in its reference at all: still relayed.
        s.mail.insert(
            "no-task".into(),
            crate::tell::Mail::sent(msg("agent:h/s/a", "ASK", "x#1", 25 * 60)),
        );
        let dead: BTreeSet<String> = s
            .dead_letters("h", now)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            dead,
            BTreeSet::from([
                "action-ended".to_string(),
                "open-task".to_string(),
                "no-task".to_string()
            ]),
            "the quiet ones are missing"
        );
        assert_eq!(
            s.quiet_drops("h", now),
            vec![
                ("moot-expired".to_string(), "agent:h/s/a".to_string()),
                ("quiet-expired".to_string(), "agent:h/s/a".to_string())
            ],
            "and they are the drop, on the recipient's host"
        );
        assert_eq!(
            s.quiet_drops("k", now),
            vec![],
            "a host that is neither the recipient's nor the coordinator's neither relays nor drops"
        );
    }

    /// #456: a quiet tell to a recipient gone, tied to an ended task, drops like an expired
    /// one — the recipient will never read it and the task it spoke of no longer exists. An
    /// action kind to the same gone recipient keeps the dead-letter fallback.
    #[test]
    fn a_gone_recipients_quiet_tell_tied_to_an_ended_task_is_dropped_not_relayed() {
        let now = Utc::now();
        let mut s = State::default();
        s.agents
            .insert_away("agent:h/s/gone".into(), now - chrono::Duration::minutes(11));
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "ended",
                crate::event::TaskState::Completed,
                None,
                now - chrono::Duration::hours(30),
            ),
        );
        for (id, kind) in [("moot-gone", "DONE"), ("action-gone", "READY")] {
            s.mail.insert(
                id.into(),
                crate::tell::Mail::sent(Msg {
                    from: "host:h".into(),
                    to: "agent:h/s/gone".into(),
                    kind: kind.into(),
                    reference: "task:p/1".into(),
                    text: "done".into(),
                    since: now - chrono::Duration::minutes(12),
                }),
            );
        }
        let dead: Vec<String> = s
            .dead_letters("h", now)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(dead, vec!["action-gone"], "the READY still dead-letters");
        assert_eq!(
            s.quiet_drops("h", now),
            vec![("moot-gone".to_string(), "agent:h/s/gone".to_string())]
        );
    }

    /// #456: a stale status report tied to an ended task is dropped, never digested to the
    /// coordinator — the report's task is no longer there to be slow or stuck.
    #[test]
    fn a_stale_report_tied_to_an_ended_task_is_dropped_not_digested() {
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "state": "idle", "since": now
            }))
            .unwrap(),
        );
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "ended",
                crate::event::TaskState::Completed,
                Some("agent:h/s/a".into()),
                now - chrono::Duration::hours(30),
            ),
        );
        let report = |reference: &str| Msg {
            from: "agent:h/s/a".into(),
            to: "agent:h/s/a".into(),
            kind: "DONE".into(),
            reference: reference.into(),
            text: "still working".into(),
            since: now - chrono::Duration::hours(7),
        };
        s.mail.insert(
            "moot-report".into(),
            crate::tell::Mail::sent(report("task:p/1")),
        );
        s.mail.insert(
            "plain-report".into(),
            crate::tell::Mail::sent(report("x#1")),
        );
        let digest = s.report_digest("h", now);
        assert!(
            digest
                .as_ref()
                .is_some_and(|(ids, _)| ids == &["plain-report".to_string()]),
            "only the live report digests: {digest:?}"
        );
        assert!(
            s.quiet_drops("h", now)
                .contains(&("moot-report".to_string(), "agent:h/s/a".to_string())),
            "the moot report drops: {:?}",
            s.quiet_drops("h", now)
        );
    }

    /// #456: the fold closes a dead quiet tell at the recipient host's `attempts: 0` word, as
    /// it does an FYI to a gone agent — moot, or expired. An action kind on the same ended
    /// task, and a quiet tell still live, are not closed by it.
    #[test]
    fn the_fold_drops_a_dead_quiet_tell_at_the_recipient_hosts_word() {
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "state": "idle", "since": now
            }))
            .unwrap(),
        );
        for (task, state) in [
            ("task:p/1", crate::event::TaskState::Completed),
            ("task:p/2", crate::event::TaskState::Working),
        ] {
            s.tasks.insert(
                task.into(),
                crate::state::task_for_test(
                    "p",
                    "t",
                    state,
                    Some("agent:h/s/a".into()),
                    now - chrono::Duration::hours(30),
                ),
            );
        }
        for (id, kind, reference, hours) in [
            ("moot", "DONE", "task:p/1", 1),
            ("action", "READY", "task:p/1", 25),
            ("expired", "DONE", "task:p/2", 25),
            ("live", "DONE", "task:p/2", 1),
        ] {
            s.mail.insert(
                id.into(),
                crate::tell::Mail::delivered(
                    Msg {
                        from: "host:h".into(),
                        to: "agent:h/s/a".into(),
                        kind: kind.into(),
                        reference: reference.into(),
                        text: "t".into(),
                        since: now - chrono::Duration::hours(hours),
                    },
                    now - chrono::Duration::hours(24),
                    6,
                ),
            );
        }
        let drop = |re: &str| {
            let mut e = ev(
                ActorKind::Host,
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/a".into(),
                    observed: AgentState::Done,
                    rung: None,
                    attempts: Some(0),
                    ack: false,
                    session: None,
                    taken: false,
                }),
            )
            .re(re)
            .into_event();
            e.ts = now;
            e
        };
        s.apply(&drop("moot"));
        assert_eq!(
            s.mail_status("moot"),
            Some(MailStatus::Dropped),
            "the moot tell closes unrung: {:?}",
            s.mail.get("moot").map(|m| m.state())
        );
        s.apply(&drop("expired"));
        assert_eq!(
            s.mail_status("expired"),
            Some(MailStatus::Dropped),
            "an expired quiet tell closes unrung too: {:?}",
            s.mail.get("expired").map(|m| m.state())
        );
        s.apply(&drop("action"));
        assert_ne!(
            s.mail_status("action"),
            Some(MailStatus::Dropped),
            "an action kind keeps the dead-letter fallback: {:?}",
            s.mail.get("action").map(|m| m.state())
        );
        s.apply(&drop("live"));
        assert_ne!(
            s.mail_status("live"),
            Some(MailStatus::Dropped),
            "a quiet tell still live is no drop: {:?}",
            s.mail.get("live").map(|m| m.state())
        );
    }

    /// #456: the recipient's host may be gone itself: an expired quiet tell is also the
    /// coordinator host's to close — the same `attempts: 0` word, and no third host's.
    #[test]
    fn an_expired_quiet_tell_drops_at_the_coordinator_hosts_word_too() {
        let now = Utc::now();
        let mut s = State::default();
        // The coordinator is up on host k; the recipient's host h does not write.
        s.agents.insert(
            "agent:k/s/root".into(),
            serde_json::from_value(serde_json::json!({
                "host": "k", "state": "idle", "since": now
            }))
            .unwrap(),
        );
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AgentRole(AgentRole {
                    agent: "agent:k/s/root".into(),
                    level: Some(Level::RootCoordinator),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        for (id, hours) in [("expired", 25), ("fresh", 1)] {
            s.mail.insert(
                id.into(),
                crate::tell::Mail::sent(Msg {
                    from: "agent:h/s/lead".into(),
                    to: "agent:h/s/a".into(),
                    kind: "FYI".into(),
                    reference: "record-check".into(),
                    text: "3 tasks ended by their record".into(),
                    since: now - chrono::Duration::hours(hours),
                }),
            );
        }
        assert_eq!(
            s.quiet_drops("k", now),
            vec![("expired".to_string(), "agent:h/s/a".to_string())],
            "the coordinator's host drops the expired one"
        );
        assert!(
            s.dead_letters("k", now).is_empty(),
            "and never dead-letters it: {:?}",
            s.dead_letters("k", now)
        );
        let drop = |re: &str, host: &str| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: format!("host:{host}"),
                },
                "p",
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/a".into(),
                    observed: AgentState::Done,
                    rung: None,
                    attempts: Some(0),
                    ack: false,
                    session: None,
                    taken: false,
                }),
            )
            .re(re)
            .into_event();
            e.ts = now;
            e
        };
        // A third host's word is refused.
        s.apply(&drop("expired", "x"));
        assert_ne!(
            s.mail_status("expired"),
            Some(MailStatus::Dropped),
            "no third host closes it: {:?}",
            s.mail.get("expired").map(|m| m.state())
        );
        s.apply(&drop("expired", "k"));
        assert_eq!(
            s.mail_status("expired"),
            Some(MailStatus::Dropped),
            "the coordinator's host closes the expired one: {:?}",
            s.mail.get("expired").map(|m| m.state())
        );
        // A quiet tell not yet expired is not the coordinator host's to close.
        s.apply(&drop("fresh", "k"));
        assert_ne!(
            s.mail_status("fresh"),
            Some(MailStatus::Dropped),
            "a fresh tell is not its word: {:?}",
            s.mail.get("fresh").map(|m| m.state())
        );
    }

    /// #456: a report the root's tell rerouted to a lead, unread there past its rings, tied to
    /// an ended task — moot: it drops rather than dead-lettering on to the root (#803).
    #[test]
    fn a_rerouted_unread_quiet_tell_tied_to_an_ended_task_is_dropped_not_relayed() {
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/lead".into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "state": "idle", "since": now
            }))
            .unwrap(),
        );
        for (task, state) in [
            ("task:p/1", crate::event::TaskState::Completed),
            ("task:p/2", crate::event::TaskState::Working),
        ] {
            s.tasks.insert(
                task.into(),
                crate::state::task_for_test(
                    "p",
                    "t",
                    state,
                    Some("agent:h/s/lead".into()),
                    now - chrono::Duration::hours(30),
                ),
            );
        }
        let rerouted = |reference: &str| {
            crate::tell::Mail::delivered(
                Msg {
                    from: "agent:h/s/a".into(),
                    to: "agent:h/s/lead".into(),
                    kind: "DONE".into(),
                    reference: reference.into(),
                    text: format!("done {REROUTED}"),
                    since: now - chrono::Duration::hours(2),
                },
                now - crate::host::retransmit_after(REROUTED_RINGS) - chrono::Duration::minutes(1),
                REROUTED_RINGS,
            )
        };
        s.mail.insert("rerouted-moot".into(), rerouted("task:p/1"));
        s.mail.insert("rerouted-open".into(), rerouted("task:p/2"));
        assert_eq!(
            s.quiet_drops("h", now),
            vec![("rerouted-moot".to_string(), "agent:h/s/lead".to_string())],
            "the moot one drops: {:?}",
            s.quiet_drops("h", now)
        );
        let dead: Vec<String> = s
            .dead_letters("h", now)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            dead,
            vec!["rerouted-open"],
            "unread by the lead, an open task's report still goes to the root"
        );
    }

    /// #456: a quiet tell in flight to a live reader — rung lately, not expired, its recipient
    /// up — is none of the drop's cases even when its task ended: it is delivered as before.
    #[test]
    fn a_quiet_tell_in_flight_to_a_live_reader_is_not_dropped() {
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "state": "idle", "since": now
            }))
            .unwrap(),
        );
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "ended",
                crate::event::TaskState::Completed,
                Some("agent:h/s/a".into()),
                now - chrono::Duration::hours(30),
            ),
        );
        // Moot but fresh and just rung: in flight.
        s.mail.insert(
            "rung".into(),
            crate::tell::Mail::delivered(
                Msg {
                    from: "agent:h/s/lead".into(),
                    to: "agent:h/s/a".into(),
                    kind: "DONE".into(),
                    reference: "task:p/1".into(),
                    text: "done".into(),
                    since: now - chrono::Duration::minutes(30),
                },
                now - chrono::Duration::minutes(5),
                1,
            ),
        );
        // Moot, unrung and not yet stale or expired: in flight.
        s.mail.insert(
            "sent".into(),
            crate::tell::Mail::sent(Msg {
                from: "agent:h/s/lead".into(),
                to: "agent:h/s/a".into(),
                kind: "FYI".into(),
                reference: "task:p/1".into(),
                text: "noted".into(),
                since: now - chrono::Duration::minutes(30),
            }),
        );
        assert!(
            s.quiet_drops("h", now).is_empty()
                && s.dead_letters("h", now).is_empty()
                && s.report_digest("h", now).is_none(),
            "neither drops nor relays: {:?}",
            s.quiet_drops("h", now)
        );
    }

    /// #1390: down a chain of handoffs a tell goes to the agent at its end, with its words and
    /// what the old session may have seen; one that was read, and one whose name is about to go
    /// over, stay. The question stays owed, by whoever holds the letter.
    #[test]
    fn a_tell_follows_the_chain_of_handoffs_once() {
        use crate::event::{Actor, ActorKind, Envelope};
        let (a, b, c) = ("agent:h/s/a", "agent:h/s/b", "agent:h/s/c");
        let lead = "agent:h/s/lead";
        let mut s = State::default();
        let host = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let by = |id: &str| Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        };
        let known = |ty: &str, data: serde_json::Value| -> Known {
            serde_json::from_value(serde_json::json!({ "type": ty, "data": data })).unwrap()
        };
        let up = |s: &mut State, id: &str| {
            let up = known(
                "agent.up",
                serde_json::json!({"agent": id, "host": "h", "state": "idle"}),
            );
            s.apply(&Envelope::new(host(), "p", up).into_event());
        };
        // `new` is started in place of `old`, and answered ok.
        let handed = |s: &mut State, new: &str, old: Option<&str>| {
            let asked = known(
                "spawn.requested",
                serde_json::json!({
                    "name": crate::agent_id::short(new), "agent": new, "host": "h",
                    "session": "s", "repo": "o/r", "branch": "b", "profile": "p",
                    "brief": "x", "why": "t", "replaces": old
                }),
            );
            let asked = Envelope::new(by(lead), "p", asked).into_event();
            s.apply(&asked);
            let ok = known(
                "spawn.result",
                serde_json::json!({"agent": new, "ok": true}),
            );
            s.apply(&Envelope::new(host(), "p", ok).re(&asked.id).into_event());
            up(s, new);
        };
        up(&mut s, lead);
        handed(&mut s, a, None);
        handed(&mut s, b, Some(a));
        assert_eq!(s.heir(a).as_deref(), Some(b));
        let tell = |s: &mut State, to: &str, text: &str| {
            let ask = known(
                "msg.sent",
                serde_json::json!({
                    "to": to, "kind": "ASK", "ref": "r", "text": text,
                    "answer_by": Utc::now() + chrono::Duration::hours(1)
                }),
            );
            let e = Envelope::new(by(lead), "p", ask).into_event();
            s.apply(&e);
            e.id
        };
        let read = |s: &mut State, who: &str, id: &str| {
            let read = known("msg.read", serde_json::json!({}));
            s.apply(&Envelope::new(by(who), "p", read).re(id).into_event());
        };
        let done = tell(&mut s, a, "read already");
        read(&mut s, a, &done);
        let quiet = tell(&mut s, a, "never rung");
        let rung = tell(&mut s, a, "rung");
        let ring = known(
            "msg.delivered",
            serde_json::json!({"to": a, "observed": "idle", "attempts": 1, "ack": true}),
        );
        s.apply(&Envelope::new(host(), "p", ring).re(&rung).into_event());
        let hand_on = |s: &mut State| {
            let letters = s.dead_letters("h", Utc::now());
            let mut out = Vec::new();
            for (id, m) in letters {
                let (to, text) = (m.to.clone(), m.text.clone());
                let e = Envelope::new(host(), "p", Known::MsgSent(m))
                    .re(&id)
                    .into_event();
                s.apply(&e);
                out.push((id, to, text, e.id));
            }
            out
        };
        let first = hand_on(&mut s);
        let got = |id: &str| first.iter().find(|l| l.0 == id);
        assert!(got(&done).is_none(), "{first:?}");
        for (id, seen) in [(&quiet, false), (&rung, true)] {
            let (_, to, text, _) = got(id).unwrap();
            assert_eq!(to, b);
            assert_eq!(text.contains("may have seen this"), seen, "{text}");
        }
        assert!(hand_on(&mut s).is_empty(), "once");
        assert!(s.unread_for(a, Utc::now()).is_empty());
        let owed = &s.owed[&quiet];
        assert!(
            owed.by.is_some() && s.still_owed(owed),
            "the deadline stands"
        );

        // The next handoff takes the letters along, and a late tell to the first one.
        handed(&mut s, c, Some(b));
        let late = tell(&mut s, a, "late");
        let second = hand_on(&mut s);
        assert_eq!(second.len(), 3, "{second:?}");
        assert!(second.iter().all(|l| l.1 == c), "{second:?}");
        assert!(second.iter().any(|l| l.0 == late));
        assert!(second.iter().any(|l| l.2.contains("never rung")));
        // Its answer settles the question, whoever it was put to first.
        let answer = known(
            "msg.sent",
            serde_json::json!({"to": lead, "kind": "DONE", "ref": quiet, "text": "yes"}),
        );
        s.apply(&Envelope::new(by(c), "p", answer).into_event());
        assert!(!s.still_owed(&s.owed[&quiet]), "c answered it");

        // A name that is about to go over keeps its tells.
        let waits = tell(&mut s, a, "waits");
        let of = s.spawns.values_mut().find(|sp| sp.request.agent == a);
        of.unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: b.into(),
            old_closed: false,
            name: crate::handoff::NameMove::Due,
        };
        assert!(hand_on(&mut s).iter().all(|l| l.0 != waits));
    }

    /// #456: an unread tell to an agent a handoff superseded goes once to its live replacement,
    /// and never to the coordinator.
    #[test]
    fn a_tell_to_a_superseded_agent_is_rerouted_to_its_replacement() {
        let now = Utc::now();
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        let mut s = State::default();
        let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "old", "agent": old, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        s.spawns.insert(
            "r1".into(),
            crate::state::Spawn::requested(req, "host:h".into(), String::new(), now),
        );
        s.spawns.get_mut("r1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: new.into(),
            old_closed: true,
            name: Default::default(),
        };
        s.agents
            .insert_away(old.into(), now - chrono::Duration::minutes(11));
        s.mail.insert(
            "t".into(),
            crate::tell::Mail::sent(Msg {
                from: "agent:h/s/lead".into(),
                to: old.into(),
                kind: "ASK".into(),
                reference: "r".into(),
                text: "question".into(),
                since: now - chrono::Duration::minutes(12),
            }),
        );
        let to = |s: &State| {
            s.dead_letters("h", now)
                .into_iter()
                .map(|(_, m)| m.to)
                .collect::<Vec<_>>()
        };
        assert_eq!(to(&s), [COORDINATOR], "no replacement up: as before");
        s.agents.insert(
            new.into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        assert_eq!(to(&s), [new]);
    }

    #[test]
    fn phase_two_fyi_to_a_gone_agent_drops_without_dead_letter_but_action_tells_fall_back() {
        let now = Utc::now();
        let gone = "agent:h/s/gone";
        let mut s = State::default();
        s.agents
            .insert_away(gone.into(), now - chrono::Duration::minutes(11));
        for kind in ["FYI", "READY", "HANDOFF", "SPAWN-FAILED", "BLOCKED", "ASK"] {
            s.mail.insert(
                kind.into(),
                crate::tell::Mail::sent(Msg {
                    from: "host:h".into(),
                    to: gone.into(),
                    kind: kind.into(),
                    reference: "r".into(),
                    text: "task ended".into(),
                    since: now - chrono::Duration::minutes(12),
                }),
            );
        }
        assert_eq!(s.quiet_drops("h", now), vec![("FYI".into(), gone.into())]);
        let dead: BTreeSet<_> = s
            .dead_letters("h", now)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            dead,
            BTreeSet::from([
                "READY".into(),
                "HANDOFF".into(),
                "SPAWN-FAILED".into(),
                "BLOCKED".into(),
                "ASK".into()
            ])
        );
        let mut drop = ev(
            ActorKind::Host,
            Known::MsgDelivered(MsgDelivered {
                to: gone.into(),
                observed: AgentState::Done,
                rung: None,
                attempts: Some(0),
                ack: false,
                session: None,
                taken: false,
            }),
        )
        .re("FYI")
        .into_event();
        drop.ts = now;
        s.apply(&drop);
        assert_eq!(s.mail_status("FYI"), Some(MailStatus::Dropped));
    }

    #[test]
    fn informational_tells_never_go_back_unread_while_a_task_does() {
        let now = Utc::now();
        let (worker, lead) = ("agent:h/s/worker", "agent:h/s/lead");
        let up = |agent: &str, state: AgentState| {
            let mut e = ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state,
                }),
            )
            .into_event();
            e.ts = now - chrono::Duration::minutes(30);
            e
        };
        let tell = |kind: &str| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: lead.into(),
                },
                "p",
                Known::MsgSent(MsgSent {
                    to: worker.into(),
                    kind: kind.into(),
                    reference: "x#1".into(),
                    text: "nothing to do".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
            .into_event();
            e.ts = now - chrono::Duration::minutes(11);
            e
        };
        for kind in ["ACK", "INFO", "FYI"] {
            let events = [
                up(worker, AgentState::Idle),
                up(lead, AgentState::Idle),
                role("agent:h/s/root", Level::RootCoordinator),
                role_led(lead, Level::DomainLead, Some("agent:h/s/root")),
                tell(kind),
            ];
            let s = State::fold(&events);
            assert!(
                s.escalations("h", now, false, &|_| None).is_empty(),
                "{kind}"
            );
        }

        let events = [
            up(worker, AgentState::Idle),
            up(lead, AgentState::Idle),
            role("agent:h/s/root", Level::RootCoordinator),
            role_led(lead, Level::DomainLead, Some("agent:h/s/root")),
            tell("TASK"),
        ];
        let mut s = State::fold(&events);
        // Delivered 11 min ago, still unread.
        for (id, msg) in std::mem::take(&mut s.mail) {
            let delivered = now - chrono::Duration::minutes(11);
            s.mail
                .insert(id, crate::tell::Mail::delivered(msg.msg, delivered, 1));
        }
        assert_eq!(s.escalations("h", now, false, &|_| None).len(), 1, "TASK");
    }

    /// #2823: a lead's tells for information wait and ring once; the rest ring as before.
    #[test]
    fn quiet_tells_to_a_lead_wait_and_one_ring_stands_for_all() {
        let now = Utc::now();
        let min = chrono::Duration::minutes;
        let (lead, imp) = ("agent:h/s/lead", "agent:h/s/imp");
        let mut s = State::fold(&[
            role("agent:h/s/root", Level::RootCoordinator),
            role_led(lead, Level::DomainLead, Some("agent:h/s/root")),
            role_led(imp, Level::Implementer, Some(lead)),
        ]);
        let msg = |to: &str, from: &str, kind: &str, ago: i64| Msg {
            from: from.into(),
            to: to.into(),
            kind: kind.into(),
            reference: "x".into(),
            text: "t".into(),
            since: now - min(ago),
        };
        let put = |s: &mut State, id: &str, m: Msg| {
            s.mail.insert(id.into(), crate::tell::Mail::sent(m));
        };
        put(&mut s, "1", msg(lead, imp, "INFO", 5));
        put(&mut s, "2", msg(lead, imp, "ACK", 1));
        // Not a lead, the root, a person, a result: none of these waits.
        put(&mut s, "3", msg(imp, lead, "INFO", 1));
        put(&mut s, "4", msg("agent:h/s/root", lead, "INFO", 1));
        put(&mut s, "5", msg(lead, "human:board", "NOTE", 1));
        assert!(!s.held_quiet("3", now) && !s.held_quiet("4", now) && !s.held_quiet("5", now));
        s.mail.remove("5");
        assert!(s.held_quiet("1", now) && s.held_quiet("2", now));
        assert_eq!(s.waits_for(imp, lead, "INFO", true), QUIET_WAIT);
        assert!(s.waits_for(imp, lead, "INFO", false).is_zero());
        // 15 minutes after the oldest: that one rings, for all.
        let later = now + min(10);
        assert!(!s.held_quiet("1", later));
        assert!(s.held_quiet("2", later));
        let rung = crate::tell::Mail::delivered(s.mail["1"].msg.clone(), later, 1);
        s.mail.insert("1".into(), rung);
        assert!(s.held_quiet("2", later + min(10)), "its `read` brings it");
        assert!(!s.held_quiet("2", later + min(16)), "it was not read");
        // One that rings at once takes it along.
        s.mail.remove("1");
        put(&mut s, "6", msg(lead, imp, "DONE", 0));
        assert!(!s.held_quiet("6", now));
        assert!(s.held_quiet("2", now + min(14)));
    }

    #[test]
    fn unheeded_is_the_oldest_tell_rung_again_and_unread_past_the_stall() {
        let now = Utc::now();
        let min = chrono::Duration::minutes(15);
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/a".into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "state": "done", "since": now
            }))
            .unwrap(),
        );
        let put = |s: &mut State, id: &str, from: &str, kind: &str, mins: i64, rings: u32| {
            s.mail.insert(
                id.into(),
                crate::tell::Mail::delivered(
                    Msg {
                        from: from.into(),
                        to: "agent:h/s/a".into(),
                        kind: kind.into(),
                        reference: "x#1".into(),
                        text: "t".into(),
                        since: now - chrono::Duration::minutes(mins),
                    },
                    now,
                    rings,
                ),
            );
        };
        // Rung once (no retransmit wait yet), too fresh, a status report, an FYI, its own: none.
        put(&mut s, "once", "agent:h/s/lead", "ASK", 40, 1);
        put(&mut s, "fresh", "agent:h/s/lead", "ASK", 10, 3);
        put(&mut s, "fix", "agent:h/s/lead", "FIX", 40, 3);
        put(&mut s, "fyi", "agent:h/s/lead", "FYI", 40, 3);
        put(&mut s, "own", "agent:h/s/a", "NOTE", 40, 3);
        assert!(s.unheeded("agent:h/s/a", now, min).is_none());
        put(&mut s, "go", "agent:h/s/lead", "GO", 20, 2);
        put(&mut s, "ask", "agent:h/s/lead", "ASK", 30, 4);
        let m = s.unheeded("agent:h/s/a", now, min).expect("unheeded");
        assert_eq!(m.kind, "ASK");
        assert!(s.unheeded("agent:h/s/other", now, min).is_none());
    }

    fn esc_state(state: &str, since_mins: i64, now: DateTime<Utc>) -> State {
        let mut s = State::default();
        for (id, st, since) in [
            (
                "agent:h/s/a",
                state,
                now - chrono::Duration::minutes(since_mins),
            ),
            ("agent:h/s/lead", "idle", now),
        ] {
            s.agents.insert(
                id.into(),
                serde_json::from_value(serde_json::json!({
                    "host": "h", "state": st, "since": since
                }))
                .unwrap(),
            );
        }
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&role_led(
            "agent:h/s/lead",
            Level::DomainLead,
            Some("agent:h/s/root"),
        ));
        s
    }

    fn esc_tell(s: &mut State, id: &str, now: DateTime<Utc>) {
        esc_tell_delivered(s, id, now, 11);
    }

    /// An 11 min old tell, delivered `mins` ago and unread.
    fn esc_tell_delivered(s: &mut State, id: &str, now: DateTime<Utc>, mins: i64) {
        let msg = Msg {
            from: "agent:h/s/lead".into(),
            to: "agent:h/s/a".into(),
            kind: "ASK".into(),
            reference: format!("x#{id}"),
            text: "go".into(),
            since: now - chrono::Duration::minutes(11),
        };
        let at = now - chrono::Duration::minutes(mins);
        s.mail
            .insert(id.into(), crate::tell::Mail::delivered(msg, at, 1));
    }

    #[test]
    fn a_recipient_working_30_min_is_not_bounced_but_one_working_over_an_hour_is() {
        let now = Utc::now();
        let mut s = esc_state("working", 30, now);
        esc_tell(&mut s, "t", now);
        assert!(s.escalations("h", now, false, &|_| None).is_empty());
        let mut s = esc_state("working", 61, now);
        esc_tell(&mut s, "t", now);
        let got = s.escalations("h", now, false, &|_| None);
        assert_eq!(got.len(), 1);
        assert!(
            got[0].1.text.contains("no turn boundary for 1h01m"),
            "{}",
            got[0].1.text
        );
    }

    #[test]
    fn the_letter_names_why_and_the_hung_boundary_is_60_min() {
        let now = Utc::now();
        for (state, mins, want) in [
            ("idle", 10, Some("is idle")),
            ("done", 10, Some("is idle")),
            ("blocked", 10, Some("is blocked")),
            ("unknown", 0, None),
            ("working", 59, None),
            ("working", 60, Some("no turn boundary for 1h00m")),
        ] {
            let mut s = esc_state(state, mins, now);
            esc_tell(&mut s, "t", now);
            let got = s.escalations("h", now, false, &|_| None);
            match want {
                None => assert!(got.is_empty(), "{state} {mins}"),
                Some(w) => assert!(got[0].1.text.contains(w), "{state}: {}", got[0].1.text),
            }
        }
    }

    #[test]
    fn an_agent_that_just_went_idle_gets_ten_minutes_from_the_delivery_and_a_later_tell_goes_alone()
    {
        let now = Utc::now();
        let mut s = esc_state("idle", 0, now);
        esc_tell_delivered(&mut s, "t", now, 0);
        assert!(
            s.escalations("h", now, false, &|_| None).is_empty(),
            "just delivered"
        );
        // A tell never delivered to an idle agent is still to be rung for the first minutes,
        // then goes back to its sender once (#1217).
        for (mins, n) in [(2, 0), (10, 1), (30, 1)] {
            let mut s = esc_state("idle", mins, now);
            esc_tell(&mut s, "t", now);
            let msg = s.mail["t"].msg.clone();
            s.mail.insert("t".into(), crate::tell::Mail::sent(msg));
            let got = s.escalations("h", now, false, &|_| None);
            assert_eq!(got.len(), n, "idle {mins} min");
            if n == 1 {
                assert!(got[0].1.text.contains("is idle (ring not delivered)"));
                s.escalated.insert("t".into());
                assert!(s.escalations("h", now, false, &|_| None).is_empty(), "once");
            }
        }
        // Blocked: the dialog keeps the ring out, so it bounces 10 min after the later of the
        // send and the block.
        for (mins, n) in [(10, 1), (2, 0)] {
            let mut s = esc_state("blocked", mins, now);
            esc_tell(&mut s, "t", now);
            let msg = s.mail["t"].msg.clone();
            s.mail.insert("t".into(), crate::tell::Mail::sent(msg));
            let got = s.escalations("h", now, false, &|_| None);
            assert_eq!(got.len(), n, "blocked {mins} min");
            if n == 1 {
                assert!(got[0].1.text.contains("is blocked (ring not delivered)"));
            }
        }
        let mut s = esc_state("blocked", 0, now);
        esc_tell(&mut s, "t", now);
        s.mail
            .retain(|_, m| !matches!(m.state(), crate::tell::MailState::Delivered { .. }));
        s.mail.insert(
            "u".into(),
            crate::tell::Mail::sent(Msg {
                from: "agent:h/s/lead".into(),
                to: "agent:h/s/a".into(),
                kind: "ASK".into(),
                reference: "x#u".into(),
                text: "go".into(),
                since: now - chrono::Duration::minutes(30),
            }),
        );
        assert!(
            s.escalations("h", now, false, &|_| None).is_empty(),
            "never delivered"
        );
        let mut s = esc_state("idle", 0, now);
        esc_tell_delivered(&mut s, "t", now, 10);
        let got = s.escalations("h", now, false, &|_| None);
        assert_eq!(got.len(), 1);
        s.apply(
            &ev(ActorKind::Host, Known::MsgSent(got[0].1.clone()))
                .re("t")
                .into_event(),
        );
        // A later tell, delivered 10 min ago, bounces once on its own.
        esc_tell_delivered(&mut s, "u", now, 10);
        let got = s.escalations("h", now, false, &|_| None);
        assert_eq!(got.len(), 1);
        assert!(got[0].1.closes.is_empty() && got[0].1.text.contains("x#u"));
        s.apply(
            &ev(ActorKind::Host, Known::MsgSent(got[0].1.clone()))
                .re("u")
                .into_event(),
        );
        assert!(s.escalations("h", now, false, &|_| None).is_empty());
    }

    #[test]
    fn two_senders_get_their_own_letters_and_a_read_tell_does_not_hide_the_rest() {
        let now = Utc::now();
        let mut s = esc_state("idle", 30, now);
        esc_tell(&mut s, "a", now);
        esc_tell(&mut s, "b", now);
        let mut other = s.mail["a"].clone();
        other.msg.from = "agent:h/s/root".into();
        s.agents
            .insert("agent:h/s/root".into(), s.agents["agent:h/s/lead"].clone());
        s.mail.insert("c".into(), other);
        let got = s.escalations("h", now, false, &|_| None);
        let mut to: Vec<&str> = got.iter().map(|(_, l)| l.to.as_str()).collect();
        to.sort();
        assert_eq!(to, ["agent:h/s/lead", "agent:h/s/root"]);
        // The lead's letter names a and b; `a` is read before the host's letter folds.
        let (id, l) = got.iter().find(|(_, l)| l.to == "agent:h/s/lead").unwrap();
        s.mail.remove(id);
        s.apply(
            &ev(ActorKind::Host, Known::MsgSent(l.clone()))
                .re(id)
                .into_event(),
        );
        assert_eq!(s.escalated.len(), 1, "only the still-queued one is marked");
        // An agent's UNREAD marks nothing.
        let n = s.escalated.len();
        s.apply(
            &ev(ActorKind::Agent, Known::MsgSent(l.clone()))
                .re("b")
                .into_event(),
        );
        assert_eq!(s.escalated.len(), n);
        // A second letter for tells already handed back is dropped.
        let before = s.unread().len();
        s.apply(
            &ev(ActorKind::Host, Known::MsgSent(l.clone()))
                .re(id)
                .into_event(),
        );
        assert_eq!(s.unread().len(), before);
    }

    #[test]
    fn three_unread_tells_to_one_recipient_are_one_letter_naming_all_three() {
        let now = Utc::now();
        let mut s = esc_state("idle", 30, now);
        for id in ["a", "b", "c"] {
            esc_tell(&mut s, id, now);
        }
        let got = s.escalations("h", now, false, &|_| None);
        assert_eq!(got.len(), 1);
        let (_, l) = &got[0];
        assert_eq!(l.closes.len(), 2);
        assert!(
            ["x#a", "x#b", "x#c"].iter().all(|r| l.text.contains(r)),
            "{}",
            l.text
        );
        s.apply(
            &ev(ActorKind::Host, Known::MsgSent(l.clone()))
                .re(&got[0].0)
                .into_event(),
        );
        assert!(
            s.escalations("h", now, false, &|_| None).is_empty(),
            "all three marked"
        );
    }

    /// #2972: in one letter each tell has its own reason, not that of the oldest.
    #[test]
    fn a_letter_about_a_held_and_a_rung_tell_gives_each_its_own_reason() {
        let now = Utc::now();
        let mut s = esc_state("idle", 30, now);
        for id in ["held", "rung"] {
            esc_tell(&mut s, id, now);
        }
        let msg = s.mail["held"].msg.clone();
        s.mail.insert("held".into(), crate::tell::Mail::sent(msg));
        let held = |_: &str| Some("it waits for a digest".to_string());
        let got = s.escalations("h", now, false, &held);
        assert_eq!(got.len(), 1);
        let lines: Vec<&str> = got[0].1.text.lines().collect();
        assert!(lines[0].contains("is idle and has not read 2"), "{lines:?}");
        let of = |id: &str| *lines.iter().find(|l| l.contains(id)).unwrap();
        assert!(of("x#held").contains("(not rung: it waits for a digest)"));
        assert!(!of("x#rung").contains("digest"), "{lines:?}");
    }

    /// #2822: what a reviewer never read goes back to who wrote it, when that one is up. What any
    /// other agent that is down never read is the coordinator's, as its work is.
    #[test]
    fn a_tell_to_a_gone_reviewer_goes_to_its_writer_if_up_and_to_a_gone_lead_to_the_coordinator() {
        const REVIEWER: &str = "agent:h/s/rv";
        const LEAD: &str = "agent:h/s/lead";
        let now = Utc::now();
        let mut s = State::default();
        let up = serde_json::json!({"host": "h", "state": "idle", "since": now});
        let up: Agent = serde_json::from_value(up).unwrap();
        s.agents.insert(LEAD.into(), up.clone());
        s.agents.insert("agent:h/s/other".into(), up);
        let down = now - chrono::Duration::minutes(11);
        for gone in [REVIEWER, "agent:h/s/old-lead"] {
            s.agents.insert_away(gone.into(), down);
        }
        // Its own lead, and the reviewer it has spawned for a pull request.
        s.apply(&role_led(REVIEWER, Level::Implementer, Some(LEAD)));
        for (id, agent, why) in [
            (
                "sp1",
                REVIEWER,
                "agent:h/s/w READY o/r#7 at 01234567; profile p has review",
            ),
            ("sp2", "agent:h/s/old-lead", "a lead"),
        ] {
            let req = serde_json::from_value(serde_json::json!({
                "agent": agent, "name": "a", "host": "h", "session": "s", "profile": "p",
                "repo": "o/r", "branch": "b", "brief": "x", "why": why
            }))
            .unwrap();
            let sp = Spawn::requested(req, LEAD.into(), "p".into(), down);
            s.spawns.insert(id.into(), sp);
        }
        let to = |s: &mut State, from: &str, to: &str, kind: &str| {
            let msg = Msg {
                from: from.into(),
                to: to.into(),
                kind: kind.into(),
                reference: "x#1".into(),
                text: "which?".into(),
                since: now - chrono::Duration::minutes(12),
            };
            s.mail.insert("t".into(), crate::tell::Mail::sent(msg));
            let got = s.dead_letters("h", now);
            assert_eq!(got.len(), 1, "{from} {kind}");
            got[0].1.to.clone()
        };
        for kind in ["ASK", "READY", "HANDOFF", "INFO"] {
            assert_eq!(to(&mut s, LEAD, REVIEWER, kind), LEAD, "its own lead");
            assert_eq!(
                to(&mut s, "agent:h/s/other", REVIEWER, kind),
                "agent:h/s/other"
            );
            for from in [LEAD, "agent:h/s/other"] {
                assert_eq!(to(&mut s, from, "agent:h/s/old-lead", kind), COORDINATOR);
            }
        }
        assert_eq!(to(&mut s, "agent:h/s/down", REVIEWER, "ASK"), COORDINATOR);
        assert_eq!(to(&mut s, "host:h", REVIEWER, "ASK"), COORDINATOR);
        // It brakes a merge through its letter, which is the coordinator's to read.
        assert_eq!(to(&mut s, LEAD, REVIEWER, "STOP"), COORDINATOR);
    }

    /// #2822: the writer gone too, its letter goes on once to the coordinator, and there it stays.
    /// A letter whose holder was replaced goes to the successor (#1390).
    #[test]
    fn a_letter_to_a_writer_that_is_down_goes_on_to_the_coordinator_once() {
        let now = Utc::now();
        let mut s = State::default();
        let old = now - chrono::Duration::minutes(11);
        for id in ["agent:h/s/writer", "agent:h/s/root"] {
            s.agents.insert_away(id.into(), old);
        }
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        let letter = Msg {
            from: "host:h".into(),
            to: "agent:h/s/writer".into(),
            kind: DEADLETTER.into(),
            reference: "x#1".into(),
            text: "[recipient gone] which?".into(),
            since: old,
        };
        s.mail.insert("l1".into(), crate::tell::Mail::sent(letter));
        let first = s.dead_letters("h", now);
        assert_eq!(first.len(), 1);
        assert_eq!(
            (first[0].0.as_str(), first[0].1.to.as_str()),
            ("l1", COORDINATOR)
        );
        let mut on = ev(ActorKind::Host, Known::MsgSent(first[0].1.clone())).re("l1");
        on.id = "l2".into();
        let on = on.into_event();
        s.apply(&on);
        // After a restart the host folds the same log, and would write the same event.
        s.apply(&on);
        assert_eq!(s.mail["l2"].msg.to, COORDINATOR);
        let later = now + chrono::Duration::hours(30);
        assert!(s.dead_letters("h", later).is_empty(), "sent on again");
    }

    #[test]
    fn a_tell_an_idle_agent_leaves_unread_goes_back_to_its_sender_once_and_stays_queued() {
        let now = Utc::now();
        let mut s = State::default();
        let msg = |from: &str, kind: &str, mins: i64| Msg {
            from: from.into(),
            to: "agent:h/s/a".into(),
            kind: kind.into(),
            reference: "x#1".into(),
            text: "stop and rebase".into(),
            since: now - chrono::Duration::minutes(mins),
        };
        let up = |s: &mut State, id: &str, state: &str| {
            s.agents.insert(
                id.into(),
                serde_json::from_value(serde_json::json!({
                    "host": agent_host(id), "state": state, "since": now
                }))
                .unwrap(),
            );
        };
        up(&mut s, "agent:h/s/a", "idle");
        up(&mut s, "agent:h/s/lead", "idle");
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&role_led(
            "agent:h/s/lead",
            Level::DomainLead,
            Some("agent:h/s/root"),
        ));
        s.mail.insert(
            "old".into(),
            crate::tell::Mail::sent(msg("agent:h/s/lead", "ASK", 11)),
        );
        s.mail.insert(
            "young".into(),
            crate::tell::Mail::sent(msg("agent:h/s/lead", "ASK", 9)),
        );
        // Nobody to tell: a sender that is not up, or one that is up but unmanaged (no spawn
        // record, no role): the fleet never rings it on its own.
        s.mail.insert(
            "orphan".into(),
            crate::tell::Mail::sent(msg("agent:h/s/gone", "ASK", 30)),
        );
        up(&mut s, "agent:h/s/stray", "idle");
        s.mail.insert(
            "stray".into(),
            crate::tell::Mail::sent(msg("agent:h/s/stray", "ASK", 30)),
        );
        // Nothing for the sender to act on: a status report, or the fleet's own letters.
        s.mail.insert(
            "report".into(),
            crate::tell::Mail::sent(msg("agent:h/s/lead", "DONE", 30)),
        );
        s.mail.insert(
            "dl".into(),
            crate::tell::Mail::sent(msg("agent:h/s/lead", DEADLETTER, 30)),
        );
        s.mail.insert(
            "rung".into(),
            crate::tell::Mail::delivered(
                Msg {
                    to: "agent:h/s/b".into(),
                    ..msg("agent:h/s/lead", "TASK", 20)
                },
                now - chrono::Duration::minutes(15),
                2,
            ),
        );
        up(&mut s, "agent:h/s/b", "idle");
        // All delivered 11 min ago and unread: the recipient had its 10 min.
        for (id, msg) in std::mem::take(&mut s.mail) {
            let delivered = now - chrono::Duration::minutes(11);
            s.mail
                .insert(id, crate::tell::Mail::delivered(msg.msg, delivered, 1));
        }
        let got = s.escalations("h", now, false, &|_| None);
        let ids: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["old", "rung"], "{got:?}");
        let (_, back) = &got[0];
        assert_eq!(
            (
                back.to.as_str(),
                back.kind.as_str(),
                back.reference.as_str()
            ),
            ("agent:h/s/lead", UNREAD, "x#1")
        );
        assert!(
            back.text
                .starts_with("[unread 0h11m: agent:h/s/a is idle and has not read it")
                && back.text.ends_with("] ASK x#1: stop and rebase"),
            "{}",
            back.text
        );
        assert!(
            s.escalations("k", now, false, &|_| None).is_empty(),
            "only the recipient's host"
        );
        // #460: stopped on its account, the agent cannot read until a human logs in.
        let mut stopped = s.clone();
        stopped.episodes.insert(
            "agent:h/s/a".into(),
            signalled("account", None, "claude", now).unwrap(),
        );
        let ids: Vec<String> = stopped
            .escalations("h", now, false, &|_| None)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, ["rung"], "only b's tell goes back");
        // Mid-turn, the agent cannot read: no escalation.
        up(&mut s, "agent:h/s/a", "working");
        up(&mut s, "agent:h/s/b", "working");
        assert!(s.escalations("h", now, false, &|_| None).is_empty());
        up(&mut s, "agent:h/s/a", "blocked");
        up(&mut s, "agent:h/s/b", "blocked");

        // The host's letter marks the tell, which stays queued; an agent's does not.
        let letter = |actor: ActorKind, re: &str| {
            ev(actor, Known::MsgSent(got[0].1.clone()))
                .re(re)
                .into_event()
        };
        s.apply(&letter(ActorKind::Agent, "old"));
        assert_eq!(s.escalations("h", now, false, &|_| None).len(), 2);
        s.apply(&letter(ActorKind::Host, "old"));
        s.apply(&letter(ActorKind::Host, "rung"));
        assert!(
            s.escalations("h", now, false, &|_| None).is_empty(),
            "each goes back once"
        );
        assert!(s.unread().contains_key("old") && s.unread().contains_key("rung"));
        // Read: the mark goes with the tell, and a letter for it (a lagging view) adds nothing.
        s.apply(
            &ev(ActorKind::Agent, Known::MsgRead(MsgRead {}))
                .re("old")
                .into_event(),
        );
        assert!(!s.escalated.contains("old"), "pruned with its tell");
        let n = s.msgs().len();
        s.apply(&letter(ActorKind::Host, "old"));
        assert_eq!(s.msgs().len(), n);
    }

    #[test]
    fn stale_reports_go_to_the_coordinator_as_one_digest_that_closes_them_all() {
        let now = Utc::now();
        let mut s = State::default();
        let msg = |kind: &str, hours: i64, text: &str| Msg {
            from: "agent:h/s/o-1".into(),
            to: "agent:h/s/lead".into(),
            kind: kind.into(),
            reference: "r#1".into(),
            text: text.into(),
            since: now - chrono::Duration::hours(hours),
        };
        s.mail.insert(
            "01B".into(),
            crate::tell::Mail::sent(msg("MERGED", 7, "merged abc")),
        );
        s.mail.insert(
            "01A".into(),
            crate::tell::Mail::sent(msg("DONE", 30, "done")),
        );
        s.mail.insert(
            "01C".into(),
            crate::tell::Mail::sent(msg("MERGED", 5, "fresh")),
        );
        s.mail.insert(
            "01D".into(),
            crate::tell::Mail::sent(msg("ASK", 7, "a question")),
        );
        s.mail.insert(
            "01E".into(),
            crate::tell::Mail::sent(msg("SLOW", 30, "open too long")),
        );
        let (ids, d) = s.report_digest("h", now).unwrap();
        // An expired report is past acting on: it drops unrung (`quiet_drops`), never a relay.
        assert_eq!(ids, vec!["01B"], "oldest first, reports only");
        assert!(
            s.quiet_drops("h", now)
                .contains(&("01A".to_string(), "agent:h/s/lead".to_string())),
            "the expired one drops instead: {:?}",
            s.quiet_drops("h", now)
        );
        assert_eq!((d.to.as_str(), d.kind.as_str()), (COORDINATOR, DEADLETTER));
        let lines: Vec<&str> = d.text.lines().collect();
        assert_eq!(lines[0], "1 status report unread over 6 h:");
        assert_eq!(lines.len(), 2);
        assert!(s.report_digest("k", now).is_none(), "another host's");
        let dl: Vec<String> = s
            .dead_letters("h", now)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(
            !dl.contains(&"01A".to_string()),
            "an expired report drops, never dead-letters"
        );
        assert!(
            dl.contains(&"01E".to_string()),
            "SLOW is not a status report: it dead-letters, never digests"
        );
        let e = ev(ActorKind::Host, Known::MsgSent(d)).into_event();
        s.apply(&e);
        assert!(!s.msgs().contains_key("01B"));
        assert!(
            s.msgs().contains_key("01A")
                && s.msgs().contains_key("01C")
                && s.msgs().contains_key("01D")
        );
        assert!(s.report_digest("h", now).is_none(), "handed over once");
    }

    fn digesting_state(now: DateTime<Utc>, state: &str) -> State {
        let mut s = State::default();
        let root = "agent:h/s/root";
        s.agents.insert(
            root.into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "state": state, "since": now
            }))
            .unwrap(),
        );
        s.roles.insert(
            root.into(),
            Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: root.into(),
                since: now,
            },
        );
        s
    }

    fn relay(id: &str, from: &str, kind: &str, text: &str, since: DateTime<Utc>) -> (String, Msg) {
        (
            id.into(),
            Msg {
                from: from.into(),
                to: COORDINATOR.into(),
                kind: kind.into(),
                reference: "owner/repo#1".into(),
                text: text.into(),
                since,
            },
        )
    }

    /// #456: a MERGED to the root is news only until the log holds its `merge.done`.
    #[test]
    fn a_merged_tell_is_already_said_once_merge_done_ended_its_pr() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        let (_, merged) = relay("m", "agent:h/s/worker", "merged", "merged at abc1234", now);
        assert!(!s.merge_already_said(&merged), "no merge.done yet");
        s.apply(
            &from(
                "host:h",
                Known::MergeDone(MergeDone {
                    repo: "Owner/Repo".into(),
                    pr: 1,
                    sha: "abc".into(),
                    commit: Some("m".into()),
                    skip_review: None,
                }),
            )
            .into_event(),
        );
        assert!(s.merge_already_said(&merged));
        let (_, done) = relay("d", "agent:h/s/worker", "DONE", "done", now);
        assert!(!s.merge_already_said(&done), "another kind");
        let mut other_pr = merged.clone();
        other_pr.reference = "owner/repo#2".into();
        assert!(!s.merge_already_said(&other_pr), "another PR");
        let mut to_worker = merged.clone();
        to_worker.to = "agent:h/s/worker".into();
        assert!(!s.merge_already_said(&to_worker), "not to the root");
        // Anything beyond the PR, a sha and "merged" is news: it rings.
        for text in [
            "merged; filed #813 for partials",
            "owner/repo#1 merged, owner/repo#2 still red, needs you",
            "merged, next: rebase the others",
        ] {
            let mut more = merged.clone();
            more.text = text.into();
            assert!(!s.merge_already_said(&more), "{text}");
        }
        let mut bare = merged.clone();
        bare.text = "Owner/Repo#1 merged at abc1234def (#1).".into();
        assert!(s.merge_already_said(&bare), "only the PR, a sha and merged");
        // Held out of the digest only while it says nothing new.
        s.mail.insert("m".into(), crate::tell::Mail::sent(merged));
        let (id, more) = relay("n", "agent:h/s/worker", "MERGED", "merged; #2 next", now);
        s.mail.insert(id, crate::tell::Mail::sent(more));
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert_eq!(plan.held, ["n".to_string()].into_iter().collect());
    }

    /// #456: an ASK or BLOCKED tell's task: the open task its ref names, else the sender's one
    /// open task; two, or none, is no task.
    #[test]
    fn a_tells_task_is_its_ref_or_the_senders_one_open_task() {
        let mut s = State::default();
        let me = "agent:h/s/a";
        let task = |s: &mut State, t: &str, agent: &str| {
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::TaskCreated(TaskCreated {
                        title: t.into(),
                        url: None,
                    }),
                )
                .task(t)
                .into_event(),
            );
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::TaskAssigned(TaskAssigned {
                        expect: None,
                        agent: agent.into(),
                        lead: None,
                    }),
                )
                .task(t)
                .into_event(),
            );
        };
        assert_eq!(s.tell_task(me, "o/r#1"), None, "no task");
        task(&mut s, "task:p/one", me);
        task(&mut s, "task:p/theirs", "agent:h/s/b");
        task(&mut s, "task:p/led", "agent:h/s/c");
        task(&mut s, "task:p/closed", me);
        s.apply(
            &from(
                me,
                Known::TaskState(TaskStateChanged {
                    state: crate::event::TaskState::Completed,
                    reason: None,
                }),
            )
            .task("task:p/closed")
            .into_event(),
        );
        for (agent, lead) in [("agent:h/s/c", Some(me)), ("agent:h/s/b", None)] {
            s.roles.insert(
                agent.into(),
                Role {
                    level: Level::Implementer,
                    lead: lead.map(Into::into),
                    domain: None,
                    by: agent.into(),
                    since: Utc::now(),
                },
            );
        }
        s.roles.insert(
            "agent:h/s/root".into(),
            Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/root".into(),
                since: Utc::now(),
            },
        );
        assert_eq!(s.tell_task(me, "o/r#1").as_deref(), Some("task:p/one"));
        assert_eq!(
            s.tell_task(me, "task:p/theirs").as_deref(),
            Some("task:p/one"),
            "another agent's task, not led by me: my own one"
        );
        assert_eq!(
            s.tell_task(me, "task:p/led").as_deref(),
            Some("task:p/led"),
            "a task whose owner I lead"
        );
        assert_eq!(
            s.tell_task(me, "task:p/closed").as_deref(),
            Some("task:p/one"),
            "a closed task: my one open task"
        );
        task(&mut s, "task:p/two", me);
        assert_eq!(s.tell_task(me, "o/r#1"), None, "two open tasks");
    }

    /// #456 (operator on I2, review N1/N2): an ASK or BLOCKED tell raises only to the root or a
    /// lead, and reuses only the open one an earlier tell raised with the same text.
    #[test]
    fn a_tell_raises_to_the_root_or_a_lead_once_and_never_to_a_worker() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        let me = "agent:h/s/worker";
        for (agent, level) in [
            ("agent:h/s/lead", Level::DomainLead),
            ("agent:h/s/impl", Level::ImplementationLead),
            ("agent:h/s/peer", Level::Implementer),
        ] {
            s.roles.insert(
                agent.into(),
                Role {
                    level,
                    lead: None,
                    domain: None,
                    by: agent.into(),
                    since: now,
                },
            );
        }
        assert!(s.tell_raises(COORDINATOR) && s.tell_raises("agent:h/s/root"));
        assert!(s.tell_raises("agent:h/s/lead") && s.tell_raises("agent:h/s/impl"));
        assert!(!s.tell_raises("agent:h/s/peer"), "a plain worker");
        assert!(!s.tell_raises("agent:h/s/nobody"), "no role");

        for t in ["task:p/t", "task:p/other"] {
            s.apply(
                &ev(
                    ActorKind::Host,
                    Known::TaskCreated(TaskCreated {
                        title: t.into(),
                        url: None,
                    }),
                )
                .task(t)
                .into_event(),
            );
        }
        s.apply(
            &ev(
                ActorKind::Host,
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: me.into(),
                    lead: None,
                }),
            )
            .task("task:p/t")
            .into_event(),
        );
        let t = "task:p/t";
        let raise = TellRaise::Raise { task: t.into() };
        let decide =
            |s: &State, to: &str, ask: bool, said: &str| s.tell_raise(me, to, ask, t, said);
        assert_eq!(
            decide(&s, "agent:h/s/peer", true, "q"),
            TellRaise::NotRaised,
            "a worker"
        );
        assert_eq!(
            s.tell_raise(me, COORDINATOR, true, "task:p/other", "q"),
            raise,
            "not my task: my one open task"
        );
        assert_eq!(
            s.tell_raise("agent:h/s/idle", COORDINATOR, true, t, "q"),
            TellRaise::NoTask
        );
        assert_eq!(decide(&s, COORDINATOR, true, "q"), raise);

        let raised = |s: &mut State, by: &str, kind| {
            let e = from(by, kind).task(t).into_event();
            s.apply(&e);
            e.id
        };
        let ask = |q: &str, to: Option<&str>, context: Option<&str>| {
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: to.map(Into::into),
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: q.into(),
                options: Vec::new(),
                recommendation: None,
                context: context.map(Into::into),
                cause: None,
            })
        };
        // An operator card from `agent-fleet ask`, or an older binary's tell with no addressee,
        // is never reused or named.
        raised(&mut s, me, ask("q", None, None));
        raised(&mut s, me, ask("q", None, Some("from the CLI")));
        raised(
            &mut s,
            me,
            ask("q", None, Some("ASK tell to lead on o/r#1")),
        );
        assert_eq!(
            decide(&s, COORDINATOR, true, "q"),
            raise,
            "an operator card"
        );
        assert_eq!(
            decide(&s, "agent:h/s/lead", true, "q"),
            raise,
            "an ask with no addressee is not reused"
        );
        let by_tell = raised(
            &mut s,
            me,
            ask(
                "q",
                Some("agent:h/s/lead"),
                Some("ASK tell to lead on o/r#1"),
            ),
        );
        raised(
            &mut s,
            "agent:h/s/peer",
            ask("p", Some(COORDINATOR), Some("ASK tell to root on o/r#1")),
        );
        let reuse = |id: &str| TellRaise::Reuse {
            task: t.into(),
            id: id.into(),
        };
        assert_eq!(
            decide(&s, "agent:h/s/lead", true, "q"),
            reuse(&by_tell),
            "re-sent to the same lead"
        );
        assert_eq!(
            decide(&s, "agent:h/s/impl", true, "q"),
            raise,
            "same question to a second lead raises a new ask"
        );
        assert_eq!(
            decide(&s, COORDINATOR, true, "q"),
            raise,
            "same question to the coordinator raises a new ask"
        );
        assert_eq!(
            decide(&s, "agent:h/s/impl", true, "q2"),
            raise,
            "another question"
        );
        assert_eq!(decide(&s, COORDINATOR, true, "p"), raise, "another asker's");
        assert_eq!(
            decide(&s, COORDINATOR, false, "q"),
            raise,
            "an ask is no blocker"
        );
        s.apply(
            &from(
                me,
                Known::AskWithdrawn(AskWithdrawn {
                    answer: None,
                    reason: "x".into(),
                    standing: None,
                    quoted: None,
                }),
            )
            .re(&by_tell)
            .into_event(),
        );
        assert_eq!(decide(&s, "agent:h/s/lead", true, "q"), raise, "withdrawn");

        let blocker = raised(
            &mut s,
            me,
            Known::BlockerRaised(BlockerRaised {
                agent: None,
                what: "w".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }),
        );
        assert_eq!(decide(&s, COORDINATOR, false, "w"), reuse(&blocker));
        assert_eq!(
            decide(&s, COORDINATOR, false, "w2"),
            raise,
            "another blocker"
        );
        assert!(how_to_answer(&by_tell).contains(&format!("agent-fleet ask answer {by_tell}")));
    }

    #[test]
    fn relayed_tells_to_a_busy_coordinator_batch_into_one_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        for (id, secs, text) in [
            ("z-last", 20, "fifth"),
            ("a-first", 100, "first"),
            ("m-third", 60, "third"),
            ("b-second", 80, "second"),
            ("y-fourth", 40, "fourth"),
        ] {
            let (id, m) = relay(
                id,
                "agent:h/s/worker",
                "INFO",
                text,
                now - chrono::Duration::seconds(secs),
            );
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let window = chrono::Duration::seconds(120);
        let plan = s.tell_digest("h", now, window, &|_| false);
        assert_eq!(plan.held.len(), 5);
        assert!(plan.digest.is_none(), "inside the window");

        let remote = s.tell_digest(
            "elsewhere",
            now + chrono::Duration::seconds(21),
            window,
            &|_| false,
        );
        assert!(
            remote.held.is_empty(),
            "only the coordinator's host digests"
        );
        let plan = s.tell_digest("h", now + chrono::Duration::seconds(21), window, &|_| false);
        let (ids, digest) = plan.digest.expect("oldest crossed the window");
        assert_eq!(
            ids,
            vec!["a-first", "b-second", "m-third", "y-fourth", "z-last"]
        );
        assert_eq!(digest.to, COORDINATOR);
        assert_eq!(digest.kind, TELL_DIGEST);
        assert_eq!(digest.reference, "digest");
        assert_eq!(digest.closes, ids);
        let lines: Vec<&str> = digest.text.lines().collect();
        assert_eq!(lines[0], "5 relayed tells:");
        assert_eq!(
            lines[1],
            "- agent:h/s/worker INFO owner/repo#1: first (event a-first)"
        );
        assert!(lines[5].ends_with("fifth (event z-last)"), "{lines:?}");
    }

    /// #2972: a tell that stands apart is neither held nor in the digest, and stops no other;
    /// one alone that is left rings as itself.
    #[test]
    fn a_tell_apart_stops_no_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        for (id, secs) in [("a-apart", 400), ("b-new", 390), ("c-new", 380)] {
            let since = now - chrono::Duration::seconds(secs);
            let (id, m) = relay(id, "agent:h/s/worker", "INFO", "x", since);
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let window = chrono::Duration::seconds(300);
        let plan = s.tell_digest("h", now, window, &|id| id == "a-apart");
        assert!(!plan.held.contains("a-apart"));
        assert_eq!(plan.digest.unwrap().0, ["b-new", "c-new"]);
        let plan = s.tell_digest("h", now, window, &|id| id != "c-new");
        assert_eq!(plan, TellDigestPlan::default(), "one is not wrapped");
    }

    /// #2972: a ring nobody tried has not failed.
    #[test]
    fn the_letter_says_why_no_ring_was_tried() {
        let now = Utc::now();
        for state in ["idle", "blocked"] {
            let mut s = esc_state(state, 60, now);
            esc_tell(&mut s, "t1", now);
            let msg = s.mail["t1"].msg.clone();
            s.mail.insert("t1".into(), crate::tell::Mail::sent(msg));
            let held = |_: &str| Some("it waits for a digest".to_string());
            let got = s.escalations("h", now, false, &held);
            let text = &got[0].1.text;
            let want = format!("is {state} (not rung: it waits for a digest)");
            assert!(text.contains(&want), "{text}");
            assert!(!text.contains("not delivered"), "{text}");
        }
    }

    #[test]
    fn a_hosts_status_line_is_silent_but_its_calls_to_act_and_agents_tells_are_not() {
        let m = |from: &str, kind: &str| Msg {
            from: from.into(),
            to: "agent:h/s/lead".into(),
            kind: kind.into(),
            reference: "o/r#1".into(),
            text: "t".into(),
            since: Utc::now(),
        };
        for kind in SILENT_HOST_KINDS {
            assert!(m("host:h", kind).silent(), "{kind} from a host");
        }
        for kind in [
            "STILL-WAITING",
            "SPAWN-FAILED",
            "DEADLETTER",
            "DECISION",
            "WAKE",
            "TICK",
            "HUNG",
            "STALLED",
            "QUOTA",
            "ACCOUNT",
            "ORPHAN",
        ] {
            assert!(!m("host:h", kind).silent(), "{kind} is a call to act");
        }
        // The same words from an agent are its own: a lead's FIX, a worker's INFO, an IDLE.
        for kind in ["HELD", "IDLE", "INFO", "FIX", "READY"] {
            assert!(
                !m("agent:h/s/worker", kind).silent(),
                "{kind} from an agent"
            );
        }
    }

    #[test]
    fn a_hosts_status_line_to_the_root_is_not_digested() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        let (id, held) = relay(
            "held",
            "host:h",
            "HELD",
            "waits",
            now - chrono::Duration::seconds(100),
        );
        s.mail.insert(id, crate::tell::Mail::sent(held));
        let (id, info) = relay(
            "info",
            "agent:h/s/worker",
            "INFO",
            "x",
            now - chrono::Duration::seconds(90),
        );
        s.mail.insert(id, crate::tell::Mail::sent(info));
        let (id, info2) = relay(
            "info2",
            "agent:h/s/worker",
            "INFO",
            "y",
            now - chrono::Duration::seconds(80),
        );
        s.mail.insert(id, crate::tell::Mail::sent(info2));
        let plan = s.tell_digest(
            "h",
            now + chrono::Duration::seconds(60),
            chrono::Duration::seconds(120),
            &|_| false,
        );
        let (ids, _) = plan.digest.expect("the worker's INFO is digested");
        assert_eq!(
            ids,
            vec!["info", "info2"],
            "the host's HELD waits for the root's read"
        );
    }

    #[test]
    fn an_expired_silent_tell_drops_unrung_instead_of_dead_lettering() {
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/lead".into(),
            serde_json::from_value(serde_json::json!({"host": "h", "state": "idle", "since": now}))
                .unwrap(),
        );
        s.mail.insert(
            "held".into(),
            crate::tell::Mail::sent(Msg {
                from: "host:h".into(),
                to: "agent:h/s/lead".into(),
                kind: "HELD".into(),
                reference: "o/r#1".into(),
                text: "waits".into(),
                since: now - MSG_EXPIRE - chrono::Duration::minutes(1),
            }),
        );
        assert!(s.dead_letters("h", now).is_empty(), "never a dead letter");
        assert_eq!(
            s.quiet_drops("h", now),
            vec![("held".to_string(), "agent:h/s/lead".to_string())]
        );
    }

    #[test]
    fn an_urgent_relay_waits_for_the_same_five_minute_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        for (id, kind, secs) in [("i1", "INFO", 30), ("r1", "READY", 10)] {
            let (id, m) = relay(
                id,
                "agent:h/s/worker",
                kind,
                "ready for review",
                now - chrono::Duration::seconds(secs),
            );
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert!(plan.digest.is_none(), "READY waits for the window");
        let plan = s.tell_digest(
            "h",
            now + chrono::Duration::seconds(91),
            chrono::Duration::seconds(120),
            &|_| false,
        );
        let (ids, _) = plan.digest.expect("one digest after the window");
        assert_eq!(ids, vec!["i1", "r1"]);
    }

    /// #2722: a person waits on what they handed in; an agent's report still waits.
    #[test]
    fn a_task_from_a_chat_is_not_held_for_the_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        for (id, from, kind, reference) in [
            ("wish", "agent:h/chat/abc", BOARD_TASK, "chat:abc"),
            ("report", "agent:h/s/worker", "READY", "owner/repo#1"),
        ] {
            let (id, mut m) = relay(id, from, kind, "say hello", now);
            m.reference = reference.into();
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(300), &|_| false);
        assert_eq!(plan.held.iter().collect::<Vec<_>>(), ["report"]);
    }

    /// #803: a tell its own ring already showed is not shown a second time in a digest.
    #[test]
    fn a_relayed_tell_already_rung_stays_out_of_the_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        // Alone it is never wrapped (#456): it rings as itself.
        let (id, m) = relay(
            "u0",
            "agent:h/s/worker",
            "INFO",
            "alone",
            now - chrono::Duration::minutes(3),
        );
        s.mail.insert(
            id,
            crate::tell::Mail::delivered(m, now - chrono::Duration::minutes(2), 1),
        );
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert!(plan.digest.is_none() && plan.held.is_empty(), "{plan:?}");
        let (id, m) = relay(
            "u1",
            "agent:h/s/worker",
            "INFO",
            "already rung once",
            now - chrono::Duration::minutes(3),
        );
        s.mail.insert(
            id,
            crate::tell::Mail::delivered(m, now - chrono::Duration::minutes(2), 1),
        );
        let (id, m) = relay(
            "n1",
            "agent:h/s/worker",
            "INFO",
            "not rung yet",
            now - chrono::Duration::minutes(3),
        );
        s.mail.insert(id, crate::tell::Mail::sent(m));
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        // n1 alone is not wrapped (#456); u1 was rung lately and stays out (#803).
        assert!(plan.digest.is_none(), "{plan:?}");
        assert!(!plan.held.contains("u1"));
        // Due its retransmit (5 min after its first ring), it rides in the digest instead.
        let plan = s.tell_digest(
            "h",
            now + chrono::Duration::minutes(4),
            chrono::Duration::seconds(120),
            &|_| false,
        );
        let (ids, _) = plan.digest.expect("all three");
        assert_eq!(ids, vec!["n1", "u0", "u1"]);
    }

    /// #456: a HELD is news once — the same text re-rung in digest after digest is noise a
    /// person, not the coordinator, is the one to clear. Rung once, it is never retransmitted;
    /// an actionable relay still is.
    #[test]
    fn a_held_tell_is_never_retransmitted_in_a_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        // h1 rung once, plus two actionable relays rung once and due their retransmit, so
        // the batch is big enough to wrap at all.
        for (id, kind) in [("h1", "HELD"), ("r1", "INFO"), ("r2", "INFO")] {
            let (id, m) = relay(
                id,
                "agent:h/s/worker",
                kind,
                "same text",
                now - chrono::Duration::minutes(10),
            );
            s.mail.insert(
                id,
                crate::tell::Mail::delivered(m, now - chrono::Duration::minutes(9), 1),
            );
        }
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert!(
            !plan.held.contains("h1"),
            "a HELD already rung is news no more: {plan:?}"
        );
        let (ids, _) = plan.digest.expect("the two relays still wrap");
        assert_eq!(ids, vec!["r1", "r2"], "actionable relays still retransmit");
        // Never rung at all, a HELD still gets its one ring.
        let (id, m) = relay(
            "h2",
            "agent:h/s/worker",
            "HELD",
            "fresh",
            now - chrono::Duration::minutes(1),
        );
        s.mail.insert(id, crate::tell::Mail::sent(m));
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert!(plan.held.contains("h2"), "{plan:?}");
    }

    /// #2548: a coordinator brought back after a crash does not wait for its digest to go on.
    #[test]
    fn the_turn_of_a_coordinator_that_is_back_is_in_no_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        for (id, kind) in [("b", "BACK"), ("t", "TICK")] {
            let (id, m) = relay(id, "host:h", kind, "x", now - chrono::Duration::minutes(1));
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(300), &|_| false);
        assert_eq!(plan.held, BTreeSet::from(["t".to_string()]));
    }

    /// #803: an agent under a domain lead reports to it; the root keeps a BLOCKED, and an
    /// agent the root leads, or a lead that is down, changes nothing.
    #[test]
    fn a_tell_to_the_root_from_a_domain_leads_agent_goes_to_that_lead() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        let (root, lead, a, b) = (
            "agent:h/s/root",
            "agent:h/s/lead",
            "agent:h/s/a",
            "agent:h/s/b",
        );
        for id in [lead, a, b] {
            s.agents.insert(
                id.into(),
                serde_json::from_value(serde_json::json!({
                    "host": "h", "state": "idle", "since": now
                }))
                .unwrap(),
            );
        }
        let role = |level, lead: Option<&str>| Role {
            level,
            lead: lead.map(str::to_string),
            domain: None,
            by: "x".into(),
            since: now,
        };
        s.roles
            .insert(lead.into(), role(Level::DomainLead, Some(root)));
        s.roles
            .insert(a.into(), role(Level::Implementer, Some(lead)));
        s.roles
            .insert(b.into(), role(Level::Implementer, Some(root)));
        let route = |s: &State, from: &str, to: &str, kind: &str| {
            s.lead_route(from, to, kind, "o/r#1", now)
        };
        assert_eq!(route(&s, a, COORDINATOR, "DONE"), Some(lead.into()));
        assert_eq!(route(&s, a, root, "READY"), Some(lead.into()));
        assert_eq!(s.outcome_recipient_for_work(root, a, now), lead);
        assert_eq!(s.outcome_recipient_for_work(root, b, now), root);
        // The root asked for `a`'s spawn under `lead`: the lead hears once, marked rerouted, so
        // an unread SPAWN-FAILED still falls back to the root.
        assert_eq!(
            s.reject_recipients(Some(lead), root, a, now),
            vec![(lead.to_string(), true)]
        );
        assert_eq!(
            s.reject_recipients(Some(lead), lead, a, now),
            vec![(lead.to_string(), false)]
        );
        for kind in ["HANDOFF", "SPAWN-FAILED"] {
            assert_eq!(route(&s, a, COORDINATOR, kind), Some(lead.into()), "{kind}");
        }
        for kind in ["BLOCKED", "ASK", "QUESTION", "ANSWER"] {
            assert_eq!(
                route(&s, a, COORDINATOR, kind),
                None,
                "{kind} stays the root's"
            );
        }
        assert_eq!(route(&s, a, lead, "DONE"), None, "not to the root");
        assert_eq!(route(&s, b, COORDINATOR, "DONE"), None, "the root leads it");
        assert_eq!(route(&s, lead, COORDINATOR, "DONE"), None);
        assert_eq!(route(&s, "host:h", COORDINATOR, "DONE"), None, "a host");
        assert_eq!(route(&s, "human:k", COORDINATOR, "DONE"), None, "a person");
        // A lead that cannot read keeps nothing: parked on a rate limit, the root has it.
        s.episodes.insert(
            lead.into(),
            Stop {
                cause: EpisodeCause::RateLimit {
                    until: Some(now + chrono::Duration::hours(1)),
                },
                detail: String::new(),
                program: None,
                recorded: true,
                since: now,
                session: String::new(),
            },
        );
        assert_eq!(route(&s, a, COORDINATOR, "DONE"), None, "lead limited");
        s.episodes.clear();
        // A reply to the root stays the root's: it asked since a's last report, or on that ref.
        s.reports.insert(
            a.into(),
            Report {
                kind: "OPEN".into(),
                reference: "o/r#1".into(),
                text: "pr".into(),
                since: now - chrono::Duration::minutes(30),
            },
        );
        let ask = |ref_: &str, since| {
            crate::tell::Mail::sent(Msg {
                from: root.into(),
                to: a.into(),
                kind: "ASK".into(),
                reference: ref_.into(),
                text: "status?".into(),
                since,
            })
        };
        s.mail.insert(
            "q1".into(),
            ask("o/r#9", now - chrono::Duration::minutes(5)),
        );
        assert_eq!(
            route(&s, a, COORDINATOR, "REPORT"),
            None,
            "asked since its report"
        );
        s.mail
            .insert("q1".into(), ask("o/r#9", now - chrono::Duration::hours(1)));
        assert_eq!(
            route(&s, a, COORDINATOR, "REPORT"),
            Some(lead.into()),
            "an old ask"
        );
        s.mail
            .insert("q1".into(), ask("o/r#1", now - chrono::Duration::hours(1)));
        assert_eq!(route(&s, a, COORDINATOR, "REPORT"), None, "the same ref");
        s.mail.clear();
        // An implementer is no lead: the helper it spawned reports to the root.
        s.roles
            .insert(lead.into(), role(Level::Implementer, Some(root)));
        assert_eq!(
            route(&s, a, COORDINATOR, "DONE"),
            None,
            "not a declared lead"
        );
        s.roles
            .insert(lead.into(), role(Level::DomainLead, Some(root)));
        s.agents.remove(lead);
        assert_eq!(route(&s, a, COORDINATOR, "DONE"), None, "lead down");
    }

    #[test]
    fn digesting_holds_everything_except_blocked_ask_the_brake_and_a_human() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        let lead = "agent:h/s/lead";
        s.roles.insert(
            lead.into(),
            Role {
                level: Level::DomainLead,
                lead: Some("agent:h/s/root".into()),
                domain: None,
                by: lead.into(),
                since: now,
            },
        );
        for (id, from, kind, text) in [
            ("human", "human:board", "ANSWER", "picked"),
            (
                "forced",
                "agent:h/s/worker",
                "DONE",
                "done [forced past 1 unread tell: ASK r from lead]",
            ),
            ("ask", lead, "ASK", "please confirm"),
            ("stop", lead, "STOP", "do not merge #12"),
            ("hold", "agent:h/s/worker", "HOLD", "wait for my fix"),
            ("bug", lead, "BUG", "this is wrong"),
        ] {
            let (id, m) = relay(id, from, kind, text, now - chrono::Duration::minutes(3));
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert_eq!(plan.held, BTreeSet::from(["forced".into(), "bug".into()]));
        assert!(!plan.held.contains("ask"));
        assert!(
            !plan.held.contains("stop") && !plan.held.contains("hold"),
            "the merge brake goes direct"
        );
        assert!(!plan.held.contains("human"), "a human's tell goes direct");
        assert!(plan.digest.is_some());
    }

    /// #855: an unread STOP or HOLD on a PR is the merge brake; a read one, another PR's or
    /// another kind is not.
    #[test]
    fn an_unread_stop_or_hold_on_the_pr_is_the_brake() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        let me = s.coordinator().unwrap().to_string();
        assert!(s.unread_brake("owner/repo", 1, &me).is_none());
        for (id, kind) in [("note", "NOTE"), ("stop", "STOP")] {
            let (id, m) = relay(id, "agent:h/s/worker", kind, "x", now);
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        assert_eq!(
            s.unread_brake("Owner/Repo", 1, &me)
                .map(|(id, _)| id.as_str()),
            Some("stop")
        );
        assert!(s.unread_brake("owner/repo", 2, &me).is_none(), "another PR");
        assert!(
            s.unread_brake("owner/repo", 1, "agent:h/s/other").is_none(),
            "mail to the root is not the brake of another agent"
        );
        let mut hold = relay("hold", "agent:h/s/worker", "HOLD", "x", now).1;
        hold.reference = "owner/repo#2".into();
        s.mail.insert("hold".into(), crate::tell::Mail::sent(hold));
        assert_eq!(
            s.unread_brake("owner/repo", 2, &me)
                .map(|(id, _)| id.as_str()),
            Some("hold")
        );
        assert!(s.move_mail(
            "stop",
            crate::tell::MailEvent::Read {
                by: COORDINATOR,
                at: now
            }
        ));
        assert!(
            s.unread_brake("owner/repo", 1, &me).is_none(),
            "read: the brake is released"
        );
    }

    /// #2714: a STOP to an agent that is gone becomes a dead letter; it still brakes that agent
    /// and the one that replaced it, however old, until the letter is read.
    #[test]
    fn a_dead_lettered_stop_brakes_until_its_letter_is_read() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        let (old, new) = ("agent:h/s/old", "agent:h/s/new");
        let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "old", "agent": old, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        s.spawns.insert(
            "r1".into(),
            crate::state::Spawn::requested(req, "host:h".into(), String::new(), now),
        );
        s.spawns.get_mut("r1").unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: new.into(),
            old_closed: true,
            name: Default::default(),
        };
        let (id, mut stop) = relay("stop", "agent:h/s/worker", "STOP", "x", now);
        stop.to = old.into();
        s.mail.insert(id, crate::tell::Mail::sent(stop));
        let (id, letter) = relay("letter", "host:h", DEADLETTER, "x", now);
        s.mail.insert(id, crate::tell::Mail::sent(letter));
        let at = now;
        assert!(s.move_mail(
            "stop",
            crate::tell::MailEvent::DeadLetter {
                letter: "letter",
                at
            }
        ));
        s.prune_mail(now + chrono::Duration::days(3));
        for me in [old, new] {
            assert_eq!(
                s.unread_brake("owner/repo", 1, me)
                    .map(|(id, _)| id.as_str()),
                Some("letter"),
                "{me}"
            );
        }
        assert!(s.unread_brake("owner/repo", 1, "agent:h/s/other").is_none());
        // Its old end is not what the next scan waits for, or every step would scan the mail.
        let later = now + chrono::Duration::days(3);
        assert!(s.mail_due.0.is_some_and(|(due, _)| due > later - READ_KEPT));
        // It goes to the root on its own, never in a digest.
        for id in ["b1", "b2"] {
            let (id, m) = relay(id, "agent:h/s/worker", "BUG", "x", later);
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let soon = later + chrono::Duration::minutes(3);
        let plan = s.tell_digest("h", soon, chrono::Duration::seconds(120), &|_| false);
        assert_eq!(plan.held, BTreeSet::from(["b1".into(), "b2".into()]));
        // An older host still digests it: in a digest is not read.
        assert!(s.move_mail("letter", crate::tell::MailEvent::Digest { digest: "d" }));
        assert!(s.unread_brake("owner/repo", 1, new).is_some(), "digested");
        let by = COORDINATOR;
        let read = crate::tell::MailEvent::Read { by, at: later };
        assert!(s.move_mail("letter", read));
        assert!(s.unread_brake("owner/repo", 1, new).is_none());
        s.prune_mail(later);
        assert!(!s.mail.contains_key("stop"), "released, then pruned");
    }

    /// A rotation nudge joins the root's digest; `rotate_acks` reads its original id.
    #[test]
    fn the_hosts_rotate_nudge_joins_a_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        let root = s.coordinator().unwrap().to_string();
        let (id, mut m) = relay(
            "rot",
            "host:h",
            crate::state::NUDGE_KIND,
            "rotate",
            now - chrono::Duration::minutes(3),
        );
        m.to = root;
        s.mail.insert(id, crate::tell::Mail::sent(m));
        let (id, m) = relay(
            "i1",
            "agent:h/s/worker",
            "INFO",
            "calm",
            now - chrono::Duration::minutes(3),
        );
        s.mail.insert(id, crate::tell::Mail::sent(m));
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert!(plan.held.contains("rot"), "{plan:?}");
        let (ids, _) = plan.digest.expect("one digest after the window");
        assert!(ids.contains(&"rot".to_string()), "{ids:?}");
    }

    /// The scheduler's TICK folds into the same five-minute root digest.
    #[test]
    fn a_tick_wake_joins_the_same_digest() {
        let now = Utc::now();
        let mut s = digesting_state(now, "working");
        for (id, kind, secs) in [
            ("done", "DONE", 4),
            ("tick", crate::tick::TICK_KIND, 3),
            ("ready", "READY", 2),
        ] {
            let from = if id == "tick" {
                "host:h"
            } else {
                "agent:h/s/worker"
            };
            let (id, m) = relay(
                id,
                from,
                kind,
                "state changed",
                now - chrono::Duration::minutes(secs),
            );
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert!(plan.held.contains("tick"), "{plan:?}");
        let (ids, _) = plan.digest.expect("one digest after five minutes");
        assert_eq!(ids, vec!["done", "tick", "ready"]);
    }

    #[test]
    fn a_lone_calm_relay_to_an_idle_coordinator_waits_out_the_window() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        let (id, m) = relay(
            "one",
            "agent:h/s/worker",
            "DONE",
            "one",
            now - chrono::Duration::seconds(10),
        );
        s.mail.insert(id, crate::tell::Mail::sent(m));
        let window = chrono::Duration::seconds(120);
        let plan = s.tell_digest("h", now, window, &|_| false);
        assert_eq!(plan.held, BTreeSet::from(["one".to_string()]));
        assert!(plan.digest.is_none(), "inside the window");
        // The window is up and it is still alone: it rings as itself, never wrapped (#456).
        let plan = s.tell_digest("h", now + chrono::Duration::seconds(111), window, &|_| {
            false
        });
        assert!(plan.digest.is_none() && plan.held.is_empty(), "{plan:?}");
    }

    #[test]
    fn a_digest_takes_only_the_oldest_tells_that_fit_one_event() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        let add = |s: &mut State, id: &str, age: i64, len: usize| {
            // Newlines and quotes double when written.
            let text = "\"\n".repeat(len / 2);
            let at = now - chrono::Duration::seconds(age);
            let (id, m) = relay(id, "agent:h/s/worker", "DONE", &text, at);
            s.mail.insert(id, crate::tell::Mail::sent(m));
        };
        add(&mut s, "a", 500, 40 * 1024);
        add(&mut s, "b", 400, 12_000);
        add(&mut s, "c", 300, 12_000);
        add(&mut s, "d", 200, 12_000);
        let window = chrono::Duration::seconds(120);
        let plan = s.tell_digest("h", now, window, &|_| false);
        // "a" leaves no room beside it: it goes direct, the oldest of the rest digest.
        assert!(!plan.held.contains("a"), "{:?}", plan.held);
        assert_eq!(plan.held.len(), 3);
        let (ids, digest) = plan.digest.unwrap();
        assert_eq!(ids, ["b", "c"]);
        assert_eq!(digest.closes, ids);
        let written = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "session",
            Known::MsgSent(digest),
        );
        parse_strict(&serde_json::to_value(written).unwrap()).unwrap();
    }

    /// After a quiet spell a lone tell does not ring at once: the window runs from the later
    /// of the last digest and the batch's oldest tell, so lone tells stay one wake per window.
    #[test]
    fn lone_tells_after_a_quiet_spell_still_wait_out_their_window() {
        let t0 = Utc::now();
        let mut s = digesting_state(t0, "idle");
        let min = chrono::Duration::minutes;
        s.mail.insert(
            "old-digest".into(),
            crate::tell::Mail::sent(Msg {
                from: "host:h".into(),
                to: COORDINATOR.into(),
                kind: TELL_DIGEST.into(),
                reference: "digest".into(),
                text: "earlier batch".into(),
                since: t0,
            }),
        );
        for (id, kind, at) in [("i6", "INFO", 6), ("d7", "DONE", 7)] {
            let (id, m) = relay(id, "agent:h/s/worker", kind, "calm", t0 + min(at));
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        for at in [6, 8, 10] {
            let plan = s.tell_digest(
                "h",
                t0 + min(at) + chrono::Duration::seconds(59),
                min(5),
                &|_| false,
            );
            assert_eq!(plan.held.len(), 2, "minute {at}: {plan:?}");
            assert!(plan.digest.is_none(), "minute {at}: no wake before T+11");
        }
        let plan = s.tell_digest("h", t0 + min(11), min(5), &|_| false);
        let (ids, _) = plan.digest.expect("one wake carries both");
        assert_eq!(ids, vec!["i6", "d7"]);
    }

    #[test]
    fn two_batches_cannot_wake_the_root_inside_one_window() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        let (id, m) = relay("new", "agent:h/s/worker", "READY", "ready", now);
        s.mail.insert(id, crate::tell::Mail::sent(m));
        s.mail.insert(
            "previous-digest".into(),
            crate::tell::Mail::sent(Msg {
                from: "host:h".into(),
                to: COORDINATOR.into(),
                kind: TELL_DIGEST.into(),
                reference: "digest".into(),
                text: "earlier batch".into(),
                since: now - chrono::Duration::minutes(2),
            }),
        );
        let window = chrono::Duration::minutes(5);
        let plan = s.tell_digest(
            "h",
            now + chrono::Duration::minutes(2) + chrono::Duration::seconds(59),
            window,
            &|_| false,
        );
        assert!(plan.held.contains("new"));
        assert!(plan.digest.is_none(), "five minutes since the last digest");
        let plan = s.tell_digest("h", now + chrono::Duration::minutes(3), window, &|_| false);
        assert!(plan.held.contains("new"), "and a window from its own send");
        let plan = s.tell_digest("h", now + chrono::Duration::minutes(5), window, &|_| false);
        assert!(plan.digest.is_none(), "a lone tell is never wrapped (#456)");
        assert!(
            !plan.held.contains("new"),
            "the next window releases it to ring as itself"
        );
    }

    #[test]
    fn only_blocked_and_ask_go_direct_to_an_idle_coordinator() {
        let now = Utc::now();
        let mut s = digesting_state(now, "idle");
        for kind in ["BLOCKED", "ASK"] {
            s.mail.clear();
            let (id, m) = relay(
                "one",
                "agent:h/s/worker",
                kind,
                "stuck",
                now - chrono::Duration::seconds(10),
            );
            s.mail.insert(id, crate::tell::Mail::sent(m));
            let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
            assert!(plan.held.is_empty(), "{kind}: {plan:?}");
            assert!(plan.digest.is_none(), "{kind}");
        }
        let mut s = digesting_state(now, "working");
        let (id, m) = relay(
            "one",
            "agent:h/s/worker",
            "BLOCKED",
            "stuck",
            now - chrono::Duration::seconds(10),
        );
        s.mail.insert(id, crate::tell::Mail::sent(m));
        // A busy coordinator gets it now too, as itself: a lone tell is never wrapped (#456).
        let plan = s.tell_digest("h", now, chrono::Duration::seconds(120), &|_| false);
        assert!(plan.digest.is_none() && plan.held.is_empty(), "{plan:?}");
    }

    /// #504: only the recipient's host reports a ring; a batched tell can be read on its own.
    #[test]
    fn a_ring_from_another_host_counts_for_nothing_and_a_digested_tell_can_be_read() {
        let mut s = State::default();
        let apply = |s: &mut State, id: &str, kind, actor: &str, re: Option<&str>, body| {
            let mut e = Envelope::new(
                Actor {
                    kind,
                    id: actor.into(),
                },
                "p",
                body,
            );
            e.id = id.into();
            e.re = re.map(str::to_string);
            s.apply(&e.into_event());
        };
        let sent = |kind: &str, closes: &[&str]| {
            Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: kind.into(),
                reference: "r".into(),
                text: "t".into(),
                closes: closes.iter().map(|s| s.to_string()).collect(),
                group: None,
                answer_by: None,
            })
        };
        let ring = |ack| {
            Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/b".into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack,
                session: None,
                taken: false,
            })
        };
        use ActorKind::{Agent, Host};
        apply(&mut s, "t1", Agent, "agent:h/s/a", None, sent("ASK", &[]));
        apply(&mut s, "d0", Host, "host:old", Some("t1"), ring(false));
        assert_eq!(s.mail_status("t1"), Some(MailStatus::Sent), "not removed");
        apply(&mut s, "d1", Host, "host:h", Some("t1"), ring(true));
        apply(&mut s, "d2", Host, "host:old", Some("t1"), ring(true));
        assert_eq!(s.unread()["t1"].rings, 1, "a second host's ring");
        apply(&mut s, "t2", Agent, "agent:h/s/a", None, sent("OK", &[]));
        apply(
            &mut s,
            "g",
            Host,
            "host:h",
            None,
            sent(TELL_DIGEST, &["t2"]),
        );
        apply(
            &mut s,
            "r",
            Agent,
            "agent:h/s/b",
            Some("t2"),
            Known::MsgRead(MsgRead {}),
        );
        assert_eq!(s.mail_status("t2"), Some(MailStatus::Read));
    }

    /// #504: a late `msg.delivered` counts neither while the role is vacant nor after the
    /// recipient was born again.
    #[test]
    fn a_late_ring_of_a_gone_recipient_counts_for_nothing() {
        let mut s = State::default();
        let apply = |s: &mut State, id: &str, actor: &str, re: Option<&str>, body| {
            let kind = if actor.starts_with("host:") {
                ActorKind::Host
            } else {
                ActorKind::Agent
            };
            let id_ = actor.to_string();
            let mut e = Envelope::new(Actor { kind, id: id_ }, "p", body);
            e.id = id.into();
            e.re = re.map(str::to_string);
            s.apply(&e.into_event());
        };
        let up = || {
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/b".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            })
        };
        let sent = |to: &str| {
            Known::MsgSent(MsgSent {
                to: to.into(),
                kind: "ASK".into(),
                reference: "r".into(),
                text: "t".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })
        };
        let ring = |session: Option<&str>| {
            Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/b".into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: session.map(str::to_string),
                taken: false,
            })
        };
        apply(&mut s, "t1", "agent:h/s/a", None, sent(COORDINATOR));
        apply(&mut s, "d1", "host:h", Some("t1"), ring(None));
        assert_eq!(s.mail_status("t1"), Some(MailStatus::Sent), "vacant role");
        apply(&mut s, "u1", "agent:h/s/b", None, up());
        apply(&mut s, "u2", "agent:h/s/b", None, up());
        apply(&mut s, "t2", "agent:h/s/a", None, sent("agent:h/s/b"));
        apply(&mut s, "d2", "host:h", Some("t2"), ring(Some("u1")));
        assert_eq!(s.mail_status("t2"), Some(MailStatus::Sent), "older session");
        apply(&mut s, "d3", "host:h", Some("t2"), ring(Some("u2")));
        assert_eq!(s.mail_status("t2"), Some(MailStatus::Delivered));
    }

    /// #504: a report naming a session of an agent that is down counts for nothing, and a digest
    /// never holds a digest.
    #[test]
    fn a_down_agents_report_and_a_nested_digest_are_refused() {
        let mut s = State::default();
        let apply = |s: &mut State, id: &str, actor: &str, re: Option<&str>, body| {
            let kind = if actor.starts_with("host:") {
                ActorKind::Host
            } else {
                ActorKind::Agent
            };
            let id_ = actor.to_string();
            let mut e = Envelope::new(Actor { kind, id: id_ }, "p", body);
            e.id = id.into();
            e.re = re.map(str::to_string);
            s.apply(&e.into_event());
        };
        let sent = |kind: &str, closes: &[&str]| {
            Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: kind.into(),
                reference: "r".into(),
                text: "t".into(),
                closes: closes.iter().map(|s| s.to_string()).collect(),
                group: None,
                answer_by: None,
            })
        };
        let up = Known::AgentUp(AgentUp {
            agent: "agent:h/s/b".into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        let down = Known::AgentDown(AgentDown {
            agent: "agent:h/s/b".into(),
            reason: None,
            session: None,
        });
        let ring = Known::MsgDelivered(MsgDelivered {
            to: "agent:h/s/b".into(),
            observed: AgentState::Working,
            rung: None,
            attempts: Some(1),
            ack: true,
            session: Some("u1".into()),
            taken: false,
        });
        apply(&mut s, "u1", "agent:h/s/b", None, up);
        apply(&mut s, "t1", "agent:h/s/a", None, sent("ASK", &[]));
        apply(&mut s, "x", "host:h", None, down);
        apply(&mut s, "d1", "host:h", Some("t1"), ring);
        assert_eq!(s.mail_status("t1"), Some(MailStatus::Sent), "down agent");
        apply(&mut s, "g1", "host:h", None, sent(TELL_DIGEST, &["t1"]));
        apply(&mut s, "g2", "host:h", None, sent(TELL_DIGEST, &["g1"]));
        assert_eq!(s.mail_status("g2"), None, "a digest of a digest");
        let read = Known::MsgRead(MsgRead {});
        apply(&mut s, "r", "agent:h/s/b", Some("g1"), read);
        assert_eq!(s.mail_status("t1"), Some(MailStatus::Read));
    }

    /// #548: rings are counted against who was rung: the next holder of a role, or a program
    /// started after that one left, has had none.
    #[test]
    fn a_new_recipient_has_had_no_ring() {
        let mut s = State::default();
        let apply = |s: &mut State, id: &str, at: i64, actor: &str, re: Option<&str>, body| {
            let kind = if actor.starts_with("host:") {
                ActorKind::Host
            } else {
                ActorKind::Agent
            };
            let id_ = actor.to_string();
            let mut e = Envelope::new(Actor { kind, id: id_ }, "p", body);
            e.id = id.into();
            e.re = re.map(str::to_string);
            e.ts = DateTime::from_timestamp(at, 0).unwrap();
            s.apply(&e.into_event());
        };
        let up = |name: &str| {
            Known::AgentUp(AgentUp {
                agent: format!("agent:h/s/{name}"),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            })
        };
        let role = |name: &str| {
            Known::AgentRole(AgentRole {
                agent: format!("agent:h/s/{name}"),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            })
        };
        let ring = |name: &str| {
            Known::MsgDelivered(MsgDelivered {
                to: format!("agent:h/s/{name}"),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            })
        };
        let sent = Known::MsgSent(MsgSent {
            to: COORDINATOR.into(),
            kind: "ASK".into(),
            reference: "r".into(),
            text: "t".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        apply(&mut s, "u1", 1, "agent:h/s/b", None, up("b"));
        apply(&mut s, "r1", 2, "agent:h/s/b", None, role("b"));
        apply(&mut s, "t1", 3, "agent:h/s/a", None, sent);
        apply(&mut s, "d1", 4, "host:h", Some("t1"), ring("b"));
        apply(&mut s, "d2", 5, "host:h", Some("t1"), ring("b"));
        assert_eq!(s.unread()["t1"].rings, 2);
        apply(&mut s, "u2", 6, "agent:h/s/c", None, up("c"));
        apply(&mut s, "r2", 7, "agent:h/s/c", None, role("c"));
        assert_eq!(s.unread()["t1"].rings, 0, "the new holder");
        apply(&mut s, "d3", 8, "host:h", Some("t1"), ring("c"));
        assert_eq!(s.unread()["t1"].rings, 1);
        let down = Known::AgentDown(AgentDown {
            agent: "agent:h/s/c".into(),
            reason: Some("agent left the pane".into()),
            session: None,
        });
        apply(&mut s, "x", 9, "host:h", None, down);
        apply(&mut s, "u3", 10, "agent:h/s/c", None, up("c"));
        apply(&mut s, "r3", 11, "agent:h/s/c", None, role("c"));
        assert_eq!(s.unread()["t1"].rings, 0, "a new program");
        apply(&mut s, "d4", 12, "host:h", Some("t1"), ring("c"));
        let cleared = Known::AgentCleared(AgentCleared {
            agent: "agent:h/s/c".into(),
        });
        apply(&mut s, "c", 13, "host:h", None, cleared);
        assert_eq!(s.unread()["t1"].rings, 0, "a cleared conversation");
    }

    #[test]
    fn reading_a_tell_digest_acks_every_batched_tell() {
        let now = Utc::now();
        let root = "agent:h/s/root";
        let mut s = digesting_state(now, "working");
        for (id, text) in [("t1", "first"), ("t2", "second")] {
            let (id, m) = relay(id, "agent:h/s/worker", "INFO", text, now);
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let digest = MsgSent {
            to: COORDINATOR.into(),
            kind: TELL_DIGEST.into(),
            reference: "digest".into(),
            text: "2 relayed tells:
- agent:h/s/worker INFO owner/repo#1: first (event t1)
- agent:h/s/worker INFO owner/repo#1: second (event t2)"
                .into(),
            closes: vec!["t1".into(), "t2".into()],
            group: None,
            answer_by: None,
        };
        let mut sent = ev(ActorKind::Host, Known::MsgSent(digest)).into_event();
        sent.id = "d1".into();
        s.apply(&sent);
        assert!(!s.msgs().contains_key("t1") && !s.msgs().contains_key("t2"));
        assert!(s.msgs().contains_key("d1"));
        assert_eq!(s.batched("d1").len(), 2);
        assert_eq!(s.unread_for(root, now).len(), 1, "only the digest shows");

        let read = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: root.into(),
            },
            "p",
            Known::MsgRead(MsgRead {}),
        )
        .re("d1")
        .into_event();
        s.apply(&read);
        assert!(s.batched("d1").is_empty());
        for id in ["d1", "t1", "t2"] {
            assert_eq!(s.mail_status(id), Some(MailStatus::Read), "{id}");
        }
        assert!(
            s.outbox("agent:h/s/worker")
                .iter()
                .all(|(_, _, _, status)| *status == MailStatus::Read)
        );
    }

    /// #456: a member read after it was digested — its `msg.read`, written while the tell
    /// still waited for the digest window, lands after the digest folds — is a valid move
    /// (`digested` reads). Every member read that way leaves the wrapper standing for nothing:
    /// it is spent, and never rings again however its own ring state looks.
    #[test]
    fn a_digest_whose_members_are_all_read_is_spent() {
        let now = Utc::now();
        let root = "agent:h/s/root";
        let mut s = digesting_state(now, "working");
        for (id, text) in [("t1", "first"), ("t2", "second")] {
            let (id, m) = relay(id, "agent:h/s/worker", "INFO", text, now);
            s.mail.insert(id, crate::tell::Mail::sent(m));
        }
        let digest = MsgSent {
            to: COORDINATOR.into(),
            kind: TELL_DIGEST.into(),
            reference: "digest".into(),
            text: "2 relayed tells".into(),
            closes: vec!["t1".into(), "t2".into()],
            group: None,
            answer_by: None,
        };
        let mut sent = ev(ActorKind::Host, Known::MsgSent(digest)).into_event();
        sent.id = "d1".into();
        s.apply(&sent);
        assert!(!s.digest_spent("d1"), "unread members hold it");
        let read = |id: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: root.into(),
                },
                "p",
                Known::MsgRead(MsgRead {}),
            )
            .re(id)
            .into_event()
        };
        s.apply(&read("t1"));
        assert_eq!(
            s.mail_status("t1"),
            Some(MailStatus::Read),
            "digested reads"
        );
        assert!(!s.digest_spent("d1"), "one member still unread");
        s.apply(&read("t2"));
        assert!(s.digest_spent("d1"), "nothing left it stands for");
        assert!(
            s.dead_letters("h", now + chrono::Duration::hours(25))
                .is_empty(),
            "a spent digest never dead-letters"
        );
    }

    /// #803: a report rerouted to a lead and unread there after its rings goes to the root,
    /// not a day later; a plain tell rung as often does not.
    #[test]
    fn a_rerouted_report_unread_by_the_lead_goes_to_the_root_after_its_rings() {
        let now = Utc::now();
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/lead".into(),
            serde_json::from_value(serde_json::json!({
                "host": "h", "state": "idle", "since": now
            }))
            .unwrap(),
        );
        let msg = |text: String| Msg {
            from: "agent:h/s/a".into(),
            to: "agent:h/s/lead".into(),
            kind: "DONE".into(),
            reference: "o/r#1".into(),
            text,
            since: now - chrono::Duration::minutes(30),
        };
        let rerouted = msg(format!("merged {REROUTED}"));
        let rung = |m: &Msg, ago: i64, rings: u32| {
            crate::tell::Mail::delivered(m.clone(), now - chrono::Duration::minutes(ago), rings)
        };
        s.mail.insert("r1".into(), rung(&rerouted, 11, 1));
        assert!(s.dead_letters("h", now).is_empty(), "one ring");
        s.mail.insert("r1".into(), rung(&rerouted, 9, 2));
        assert!(s.dead_letters("h", now).is_empty(), "inside its wait");
        s.mail.insert("r1".into(), rung(&rerouted, 11, 2));
        let got = s.dead_letters("h", now);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].1.to, COORDINATOR);
        assert!(
            got[0].1.text.starts_with("[unread by the lead"),
            "{}",
            got[0].1.text
        );
        s.mail
            .insert("r1".into(), rung(&msg("merged".into()), 11, 2));
        assert!(s.dead_letters("h", now).is_empty(), "not rerouted");
    }

    #[test]
    fn a_status_report_older_than_six_hours_is_stale_and_any_tell_but_a_dead_letter_expires_at_a_day()
     {
        let now = Utc::now();
        let msg = |kind: &str, ago: i64| Msg {
            from: "agent:h/s/a".into(),
            to: "coordinator".into(),
            kind: kind.into(),
            reference: "x#1".into(),
            text: "t".into(),
            since: now - chrono::Duration::hours(ago),
        };
        for k in ["MERGED", "DONE", "RETIRE", "OPEN", "FIX"] {
            assert!(msg(k, 5).stale(now).is_none(), "{k} at 5h is still news");
            assert!(msg(k, 7).stale(now).unwrap().contains("7h ago"), "{k}");
        }
        assert!(
            !msg(DEADLETTER, 100).expired(now),
            "a dead letter waits for the coordinator"
        );
        for k in ["STOP", "HOLD"] {
            assert!(!msg(k, 100).expired(now), "{k} brakes until it is read");
        }
        for k in ["BLOCKED", "ASK", "FYI"] {
            assert!(msg(k, 30).stale(now).is_none(), "{k} is never stale");
            assert!(!msg(k, 23).expired(now), "{k} at 23h still rings");
            assert!(msg(k, 25).expired(now), "{k}");
        }
    }

    #[test]
    fn a_read_tell_goes_a_day_after_its_read_however_the_reads_and_prunes_are_ordered() {
        let t0 = Utc::now();
        let h = |n: i64| t0 + chrono::Duration::hours(n);
        let mut s = State::default();
        for id in ["late", "early", "unread"] {
            let tell = Msg {
                from: "agent:h/s/a".into(),
                to: "agent:h/s/b".into(),
                kind: "FYI".into(),
                reference: "x#1".into(),
                text: "t".into(),
                since: t0,
            };
            s.mail.insert(id.into(), crate::tell::Mail::sent(tell));
            s.prune_mail(t0);
        }
        // The later end is folded first: the earlier one must move the due time back.
        assert!(s.move_mail("late", MailEvent::Drop { at: h(5) }));
        s.prune_mail(h(5));
        assert!(s.move_mail("early", MailEvent::Drop { at: h(1) }));
        let left = |s: &State| s.mail.keys().cloned().collect::<Vec<_>>();
        s.prune_mail(h(25));
        assert_eq!(left(&s), ["early", "late", "unread"], "24 h is still kept");
        s.prune_mail(h(26));
        assert_eq!(left(&s), ["late", "unread"]);
        // An event with an older time brings nothing back and drops nothing.
        s.prune_mail(h(3));
        s.prune_mail(h(30));
        assert_eq!(left(&s), ["unread"]);
    }
}
