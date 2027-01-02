//! Tasks: a task's phase and its transition table, the legacy wire, who may write a task,
//! and the release of a gone owner's tasks.

use super::*;
use std::path::PathBuf;

/// The open states an owned or released task can be in. `submitted` is no state of an owned
/// task: it is what `Queued` means, so the impossible pair cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum OpenTaskState {
    Working,
    InputRequired,
}

/// How a task finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TaskOutcome {
    Completed,
    Failed,
    Canceled,
}

/// Task ownership as one explicit state. The id of the `task.assigned` that opened the current
/// or last ownership is the attempt: state and release events name it in `re`, so a late event
/// of an older ownership cannot change the task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TaskPhase {
    /// Submitted work nobody has claimed.
    Queued,
    Owned {
        owner: String,
        assignment: String,
        assigned_at: DateTime<Utc>,
        sub: OpenTaskState,
    },
    /// Owned once, now released or its owner ended. The sub-state is kept for the next owner.
    Orphaned {
        last_owner: String,
        assignment: String,
        /// When the owner released it or ended. A handoff may gather the orphan only into the
        /// incarnation that was already current then, never into a later same-id one.
        #[serde(default)]
        released_at: DateTime<Utc>,
        sub: OpenTaskState,
    },
    Finished {
        outcome: TaskOutcome,
        /// Who owned the task when it finished; kept as history, never as a live claim.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_owner: Option<String>,
        by: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment: Option<String>,
        /// The id of the `task.state` event that closed the task; a reclaim names it in `re`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal: Option<String>,
    },
}

fn task_compatibility_schema(schema: &mut schemars::Schema) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    let Some(serde_json::Value::Object(properties)) = object.get_mut("properties") else {
        return;
    };
    let mut state = schemars::schema_for!(TaskState).to_value();
    if let Some(object) = state.as_object_mut() {
        object.remove("$schema");
        object.insert(
            "description".to_string(),
            "Compatibility view of `phase` for readers before the task phase.".into(),
        );
    }
    properties.insert("state".to_string(), state);
    properties.insert(
        "owner".to_string(),
        serde_json::json!({
            "type": ["string", "null"],
            "description": "Compatibility view of the current owner, or the owner a finished task had."
        }),
    );
    properties.insert(
        "assigned_at".to_string(),
        serde_json::json!({
            "format": "date-time",
            "type": ["string", "null"],
            "description": "Compatibility view of when the current owner's `task.assigned` was written."
        }),
    );
    if let Some(serde_json::Value::Array(required)) = object.get_mut("required") {
        required.push("state".into());
    }
}

#[derive(Debug, Clone, PartialEq, JsonSchema)]
#[schemars(transform = task_compatibility_schema)]
pub struct Task {
    pub project: String,
    pub title: String,
    pub url: Option<String>,
    pub(super) phase: TaskPhase,
    pub since: DateTime<Utc>,
    pub lead: Option<String>,
    /// The expected open time the current task carries; an assignment without one leaves it unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<crate::event::Expect>,
    pub blocked_by: BTreeSet<String>,
    /// Ids of `handoff` events, oldest first.
    pub handoffs: Vec<String>,
    /// Whom the newest owner had it from. Beside the phase, not in it: it holds through a
    /// release and a finish, until another agent owns the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<OwnedBefore>,
    /// The goal it hangs on (#2130).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<super::goals::TaskGoal>,
    /// `task.linked` (#2823), the first added first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<super::goals::Link>,
    /// Who wrote its `task.created`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// What the forge last said of its record (#2573); none yet is `open`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<crate::event::TaskRecord>,
    /// When it is due (#2656). It outlives the task's end: a reopened one is due as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<Due>,
    /// The assignment a `task.unassigned` ended, for as long as it is the newest: an owner
    /// that gave the task up, not one that only went down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub let_go: Option<String>,
    /// The `reason` of the `task.state` that ended it, or what was said of the end later
    /// (#3172); gone once somebody claims it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The end of its newest blocker (#3185): `None` too in a state from before the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freed: Option<Freed>,
}

/// Whom a task waits for (#3241), the one that keeps the fleet furthest from going on by itself
/// first. Worked out from what is recorded: nothing stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskWaitKind {
    Operator,
    Outside,
    /// No party is named: never guessed to be outside.
    NotSaid,
    Inside,
}

/// What a waiting task says instead of that it is in work.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskWait {
    pub kind: TaskWaitKind,
    /// As a page names them; none when not said.
    pub who: Option<String>,
    pub what: String,
    /// None for a task before it: nothing records since when.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    /// A blocker holds it, which a time can end; a question and a task before it have none.
    pub timed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub again: Option<DateTime<Utc>>,
    /// Its owner agent does not work, or it has none.
    pub idle: bool,
    /// The task reads `waits` in place of `working`: a blocker or a task before it holds it, or
    /// nobody works on it. An open question alone stops no agent.
    pub holds: bool,
}

impl TaskWait {
    /// For a list: for whom, and per kind only what helps. `task show` has the whole sentence,
    /// the `Display`.
    pub(crate) fn short(&self, now: DateTime<Utc>) -> String {
        let time = |t: DateTime<Utc>| match t.date_naive() == now.date_naive() {
            true => t.format("%H:%MZ").to_string(),
            false => t.format("%-d %b %H:%MZ").to_string(),
        };
        let who = self.who.as_deref().unwrap_or_default();
        let mut out = match self.kind {
            TaskWaitKind::Operator => "Waits for the operator".to_string(),
            TaskWaitKind::Outside => format!("Waits for {who}, outside the fleet"),
            TaskWaitKind::Inside => format!("Waits for {who}"),
            TaskWaitKind::NotSaid => "Waits, for whom is not said".to_string(),
        };
        if let Some(since) = self.since {
            out += &format!(" · since {}", time(since));
        }
        let outside = self.kind == TaskWaitKind::Outside;
        match self.again {
            Some(again) => out += &format!(" · next look {}", time(again)),
            None if outside && self.timed => out += " · no next look set",
            None => {}
        }
        if outside && self.idle {
            out += " · no agent works on it";
        }
        out
    }
}

impl std::fmt::Display for TaskWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let time = |t: DateTime<Utc>| t.format("%-d %b %H:%MZ");
        let who = self.who.as_deref().unwrap_or_default();
        match self.kind {
            TaskWaitKind::Operator => write!(f, "waits for the operator")?,
            TaskWaitKind::Outside => write!(f, "waits for {who}, outside the fleet")?,
            TaskWaitKind::Inside => write!(f, "waits for {who}, inside the fleet")?,
            TaskWaitKind::NotSaid => write!(f, "waits (for whom is not said): {}", self.what)?,
        }
        if let Some(since) = self.since {
            write!(f, ", since {}", time(since))?;
        }
        match self.again {
            Some(again) => write!(f, ", looked at again {}", time(again))?,
            None if self.timed => write!(f, ", no time is set to look again")?,
            None => {}
        }
        if self.idle && self.kind != TaskWaitKind::Inside {
            write!(f, "; no agent works on it")?;
        }
        Ok(())
    }
}

/// A `blocker.resolved` of a task, and what had held it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Freed {
    pub event: String,
    pub at: DateTime<Utc>,
    pub what: String,
}

/// A due time, the `task.due` that set it, and whom it has rung.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Due {
    pub at: DateTime<Utc>,
    pub set: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rung: Option<Rung>,
}

/// The newest day past due that was rung for, and who heard it then.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Rung {
    /// Whole days of 24 hours past the due time.
    pub day: i64,
    /// `<recipient> <assignment>` of each ring of that day.
    pub heard: BTreeSet<String>,
    /// When the message of the pieces nobody holds last named it (#3172).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
}

/// One ring a due task asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct DueRing {
    pub task: String,
    pub project: String,
    pub to: String,
    pub text: String,
}

/// Whether a due task's ring can go to an agent.
enum Hears {
    Yes(String),
    /// Away for a moment: a restart, a comeback, a start not answered yet.
    Wait,
    No,
}

/// The owner directly before the newest one (#1586), a release in between or not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OwnedBefore {
    pub agent: String,
    /// A person, a lead or the root gave the task to its newest owner, or asked for the spawn it
    /// came with. False: that owner took it itself.
    pub given: bool,
}

/// `/state` keeps the flat fields readers before `TaskPhase` needed. `phase` is authoritative
/// for new readers; the flat fields are a compatibility view of it, so host agents and CLIs can
/// still upgrade independently of the hub.
impl Serialize for Task {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;

        let mut out = serializer.serialize_map(None)?;
        out.serialize_entry("project", &self.project)?;
        out.serialize_entry("title", &self.title)?;
        out.serialize_entry("url", &self.url)?;
        out.serialize_entry("phase", &self.phase)?;
        out.serialize_entry("since", &self.since)?;
        out.serialize_entry("owner", &self.owner_or_finisher())?;
        out.serialize_entry("lead", &self.lead)?;
        out.serialize_entry("assigned_at", &self.assigned_at())?;
        if let Some(expect) = &self.expect {
            out.serialize_entry("expect", expect)?;
        }
        out.serialize_entry("blocked_by", &self.blocked_by)?;
        out.serialize_entry("handoffs", &self.handoffs)?;
        if let Some(before) = &self.before {
            out.serialize_entry("before", before)?;
        }
        if let Some(goal) = &self.goal {
            out.serialize_entry("goal", goal)?;
        }
        if !self.links.is_empty() {
            out.serialize_entry("links", &self.links)?;
        }
        if let Some(by) = &self.created_by {
            out.serialize_entry("created_by", by)?;
        }
        if let Some(record) = &self.record {
            out.serialize_entry("record", record)?;
        }
        if let Some(due) = &self.due {
            out.serialize_entry("due", due)?;
        }
        if let Some(let_go) = &self.let_go {
            out.serialize_entry("let_go", let_go)?;
        }
        if let Some(reason) = &self.reason {
            out.serialize_entry("reason", reason)?;
        }
        if let Some(freed) = &self.freed {
            out.serialize_entry("freed", freed)?;
        }
        out.serialize_entry("state", &self.state())?;
        out.end()
    }
}

fn heard_as(to: &str, t: &Task) -> String {
    format!("{to} {}", t.attempt().unwrap_or_default())
}

/// Appended to a refusal for a missing `re`: the writer is a build from before task attempts (#606).
const NEEDS_RE_HINT: &str =
    "; the writer predates task attempts: update it (writers first, the hub last), then retry";

const LEGACY_ASSIGNMENT: &str = "legacy-assignment";

const LEGACY_UNKNOWN_OWNER: &str = "unknown";

/// The phase of a task in a `/state` document written before ownership became explicit. The old
/// document had no assignment id, so the compatibility value is a marker: it is never the id of
/// an event a new hub sequenced. A legacy `submitted` pair with an owner was already impossible;
/// keeping it owned preserves the live claim the old document still made.
fn legacy_task_phase(
    state: TaskState,
    owner: Option<String>,
    assigned_at: Option<DateTime<Utc>>,
    since: DateTime<Utc>,
) -> TaskPhase {
    let at = assigned_at.unwrap_or(since);
    let assignment = || LEGACY_ASSIGNMENT.to_string();
    let unknown = || LEGACY_UNKNOWN_OWNER.to_string();
    match state {
        TaskState::Submitted => match owner {
            None => TaskPhase::Queued,
            Some(owner) => TaskPhase::Owned {
                owner,
                assignment: assignment(),
                assigned_at: at,
                sub: OpenTaskState::Working,
            },
        },
        TaskState::Working | TaskState::InputRequired => {
            let sub = match state {
                TaskState::Working => OpenTaskState::Working,
                TaskState::InputRequired => OpenTaskState::InputRequired,
                _ => unreachable!(),
            };
            match owner {
                Some(owner) => TaskPhase::Owned {
                    owner,
                    assignment: assignment(),
                    assigned_at: at,
                    sub,
                },
                None => TaskPhase::Orphaned {
                    last_owner: unknown(),
                    assignment: assignment(),
                    // A pre-phase state document did not know when the owner left. The epoch is
                    // deliberately conservative: it proves nothing about a later incarnation.
                    released_at: DateTime::default(),
                    sub,
                },
            }
        }
        TaskState::Completed | TaskState::Failed | TaskState::Canceled => {
            let outcome = match state {
                TaskState::Completed => TaskOutcome::Completed,
                TaskState::Failed => TaskOutcome::Failed,
                TaskState::Canceled => TaskOutcome::Canceled,
                _ => unreachable!(),
            };
            let had_owner = owner.is_some() || assigned_at.is_some();
            TaskPhase::Finished {
                outcome,
                by: owner.clone().unwrap_or_else(unknown),
                last_owner: owner,
                assignment: had_owner.then(assignment),
                terminal: None,
            }
        }
    }
}

#[derive(Deserialize)]
struct TaskJson {
    project: String,
    title: String,
    url: Option<String>,
    phase: Option<TaskPhase>,
    state: Option<TaskState>,
    since: DateTime<Utc>,
    owner: Option<String>,
    assigned_at: Option<DateTime<Utc>>,
    lead: Option<String>,
    expect: Option<crate::event::Expect>,
    #[serde(default)]
    blocked_by: BTreeSet<String>,
    #[serde(default)]
    handoffs: Vec<String>,
    #[serde(default)]
    before: Option<OwnedBefore>,
    #[serde(default)]
    goal: Option<super::goals::TaskGoal>,
    #[serde(default)]
    links: Vec<super::goals::Link>,
    #[serde(default)]
    created_by: Option<String>,
    #[serde(default)]
    record: Option<crate::event::TaskRecord>,
    #[serde(default)]
    due: Option<Due>,
    #[serde(default)]
    let_go: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    freed: Option<Freed>,
}

impl<'de> Deserialize<'de> for Task {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let t = TaskJson::deserialize(deserializer)?;
        let phase = match (t.phase, t.state) {
            (Some(phase), _) => phase,
            (None, Some(state)) => legacy_task_phase(state, t.owner, t.assigned_at, t.since),
            (None, None) => return Err(serde::de::Error::missing_field("phase")),
        };
        Ok(Task {
            project: t.project,
            title: t.title,
            url: t.url,
            phase,
            since: t.since,
            lead: t.lead,
            expect: t.expect,
            blocked_by: t.blocked_by,
            handoffs: t.handoffs,
            before: t.before,
            goal: t.goal,
            links: t.links,
            created_by: t.created_by,
            record: t.record,
            due: t.due,
            let_go: t.let_go,
            reason: t.reason,
            freed: t.freed,
        })
    }
}

impl Task {
    /// Whether the task is open and `agent` owns it, or was the last to: an agent that ended has
    /// released all of its own.
    pub(crate) fn left_open_by(&self, agent: &str) -> bool {
        match &self.phase {
            TaskPhase::Owned { owner, .. } => owner == agent,
            TaskPhase::Orphaned { last_owner, .. } => last_owner == agent,
            TaskPhase::Queued | TaskPhase::Finished { .. } => false,
        }
    }

    /// The A2A lifecycle state this ownership phase presents.
    pub fn state(&self) -> TaskState {
        match &self.phase {
            TaskPhase::Queued => TaskState::Submitted,
            TaskPhase::Owned { sub, .. } | TaskPhase::Orphaned { sub, .. } => match sub {
                OpenTaskState::Working => TaskState::Working,
                OpenTaskState::InputRequired => TaskState::InputRequired,
            },
            TaskPhase::Finished { outcome, .. } => match outcome {
                TaskOutcome::Completed => TaskState::Completed,
                TaskOutcome::Failed => TaskState::Failed,
                TaskOutcome::Canceled => TaskState::Canceled,
            },
        }
    }

    /// The current owner. A finished task has a finisher in its phase, not an owner.
    pub fn owner(&self) -> Option<&str> {
        match &self.phase {
            TaskPhase::Owned { owner, .. } => Some(owner),
            _ => None,
        }
    }

    /// When the current ownership started.
    pub fn assigned_at(&self) -> Option<DateTime<Utc>> {
        match &self.phase {
            TaskPhase::Owned { assigned_at, .. } => Some(*assigned_at),
            _ => None,
        }
    }

    /// When the owner it has, or finished with, was given it.
    pub(crate) fn begun_at(&self) -> Option<DateTime<Utc>> {
        match &self.phase {
            TaskPhase::Finished { assignment, .. } => assignment.as_deref().map(State::ulid_ts),
            _ => self.assigned_at(),
        }
    }

    /// When its owner released it or ended, if nobody owns it since.
    pub(crate) fn released_at(&self) -> Option<DateTime<Utc>> {
        match &self.phase {
            TaskPhase::Orphaned { released_at, .. } => Some(*released_at),
            _ => None,
        }
    }

    /// Who held it last: also once it was given back (#2576), when no phase names an owner and
    /// `before` alone does.
    pub(crate) fn last_held(&self) -> Option<&str> {
        let given_back = || match self.phase {
            TaskPhase::Queued => self.before.as_ref().map(|b| b.agent.as_str()),
            _ => None,
        };
        self.owner_or_last_owner().or_else(given_back)
    }

    /// The owner while the task is open, or the owner it finished with. This is the view the
    /// fleet's finished-work logic reads; it is never a claim the hub protects.
    pub fn owner_or_finisher(&self) -> Option<&str> {
        match &self.phase {
            TaskPhase::Owned { owner, .. } => Some(owner),
            TaskPhase::Finished { last_owner, .. } => last_owner.as_deref(),
            _ => None,
        }
    }

    /// The owner now, or the owner it was last released or finished from: the exemption the
    /// one-implementer-one-PR rule gives work already bound to this agent.
    pub(crate) fn owner_or_last_owner(&self) -> Option<&str> {
        match &self.phase {
            TaskPhase::Owned { owner, .. } => Some(owner),
            TaskPhase::Orphaned { last_owner, .. } => Some(last_owner),
            TaskPhase::Finished { last_owner, .. } => last_owner.as_deref(),
            TaskPhase::Queued => None,
        }
    }

    /// When `owner` released this orphan, if it is that owner's orphan.
    pub(crate) fn orphan_released_at(&self, owner: &str) -> Option<DateTime<Utc>> {
        match &self.phase {
            TaskPhase::Orphaned {
                last_owner,
                released_at,
                ..
            } if last_owner == owner => Some(*released_at),
            _ => None,
        }
    }

    /// Whether this is an orphan `owner` released at or after spawn time `since`: work of
    /// that incarnation, not of an earlier same-id one.
    pub(crate) fn orphaned_during(&self, owner: &str, since: DateTime<Utc>) -> bool {
        self.orphan_released_at(owner)
            .is_some_and(|released_at| released_at >= since)
    }

    /// The assignment attempt a state or release event must name in `re`. A task read from a
    /// pre-attempt `/state` document has a compatibility marker here, not an event id; its
    /// writer sends no `re`, exactly as a writer before attempts did.
    pub fn attempt(&self) -> Option<&str> {
        match &self.phase {
            TaskPhase::Owned { assignment, .. } | TaskPhase::Orphaned { assignment, .. } => {
                (assignment != LEGACY_ASSIGNMENT).then_some(assignment)
            }
            _ => None,
        }
    }

    /// The terminal `task.state` a deliberate reclaim names in `re`: proof the claim was made
    /// after the finish it reopens, not on a view from before it.
    pub fn terminal(&self) -> Option<&str> {
        match &self.phase {
            TaskPhase::Finished {
                terminal: Some(terminal),
                ..
            } => Some(terminal),
            _ => None,
        }
    }
}

#[cfg(test)]
pub(crate) fn task_phase_for_test(
    state: TaskState,
    owner: Option<String>,
    since: DateTime<Utc>,
) -> TaskPhase {
    let owned = |owner: String, sub| TaskPhase::Owned {
        owner,
        assignment: "test-assignment".into(),
        assigned_at: since,
        sub,
    };
    match (state, owner) {
        (TaskState::Submitted, None) => TaskPhase::Queued,
        (TaskState::Working, Some(owner)) => owned(owner, OpenTaskState::Working),
        (TaskState::InputRequired, Some(owner)) => owned(owner, OpenTaskState::InputRequired),
        (TaskState::Working, None) => TaskPhase::Orphaned {
            last_owner: "agent:h/s/tester".into(),
            assignment: "test-assignment".into(),
            released_at: since,
            sub: OpenTaskState::Working,
        },
        (TaskState::InputRequired, None) => TaskPhase::Orphaned {
            last_owner: "agent:h/s/tester".into(),
            assignment: "test-assignment".into(),
            released_at: since,
            sub: OpenTaskState::InputRequired,
        },
        (TaskState::Completed | TaskState::Failed | TaskState::Canceled, owner) => {
            TaskPhase::Finished {
                outcome: match state {
                    TaskState::Completed => TaskOutcome::Completed,
                    TaskState::Failed => TaskOutcome::Failed,
                    TaskState::Canceled => TaskOutcome::Canceled,
                    _ => unreachable!(),
                },
                last_owner: owner.clone(),
                by: owner.clone().unwrap_or_else(|| "agent:h/s/tester".into()),
                assignment: owner.map(|_| "test-assignment".into()),
                terminal: Some("test-terminal".into()),
            }
        }
        (TaskState::Submitted, Some(_)) => panic!("a submitted owner is an impossible task"),
    }
}

#[cfg(test)]
pub(crate) fn task_for_test(
    project: &str,
    title: &str,
    state: TaskState,
    owner: Option<String>,
    since: DateTime<Utc>,
) -> Task {
    Task {
        links: Vec::new(),
        project: project.into(),
        title: title.into(),
        url: None,
        phase: task_phase_for_test(state, owner, since),
        since,
        lead: None,
        expect: None,
        blocked_by: Default::default(),
        handoffs: vec![],
        before: None,
        goal: None,
        created_by: None,
        record: None,
        due: None,
        let_go: None,
        reason: None,
        freed: None,
    }
}

/// What moves a task. Ownership end is part of the same table as the events: `agent.down` and a
/// successful retire do not write fields behind its back.
pub(super) enum TaskMove<'a> {
    Event(&'a Event),
    /// `agent` ended (down, retire): `record` is whether the task names a GitHub record —
    /// a record's task orphans and waits for its close; a bare task ends with the owner.
    OwnerEnded(&'a str, DateTime<Utc>, bool),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Blocker {
    /// The agent somebody above it keeps at rest on purpose (#2576): `State::kept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub task: Option<String>,
    pub what: String,
    pub owner: Option<String>,
    pub unblocks_when: Option<String>,
    /// When the hold ends (#183): the host tells the agent `WAKE` then; no `HELD` before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at: Option<DateTime<Utc>>,
    /// The process it waits on, on the raiser's host, and when that process started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<DateTime<Utc>>,
    pub by: String,
    pub since: DateTime<Utc>,
    /// The `WAKE` this hold has been given (`State::due_wake`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub woken: Option<Woken>,
}

/// Who was told that a hold ended, and for which wake time: a new time, or a successor that took
/// the task over, is told again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Woken {
    pub agent: String,
    pub wake_at: DateTime<Utc>,
}

/// How long the word that an agent rests on purpose keeps its lead's rings away when it names no
/// time (#2576): a forgotten one must not hide an idle agent for ever.
const KEPT_FOR: chrono::Duration = chrono::Duration::days(7);

impl Blocker {
    /// Until when nobody is rung about the agent it keeps at rest.
    pub(crate) fn quiet_until(&self) -> DateTime<Utc> {
        self.wake_at.unwrap_or(self.since + KEPT_FOR)
    }

    /// When it ends, or is looked at again: `wake_at`, else `unblocks_when` where that is a whole
    /// time with its zone (#3299). A day in words, or a time with no zone, is none: nothing guesses.
    pub(crate) fn ends(&self) -> Option<DateTime<Utc>> {
        self.wake_at
            .or_else(|| whole_time(self.unblocks_when.as_deref()?))
    }

    /// `unblocks_when` where it is words, for whoever `ends` tells nothing of them.
    pub(crate) fn until_words(&self) -> Option<&str> {
        let words = self.unblocks_when.as_deref()?.trim();
        (!words.is_empty() && whole_time(words).is_none()).then_some(words)
    }

    /// `quiet_until` as it is typed and read, the form of a due time.
    pub(crate) fn rests_until(&self) -> impl std::fmt::Display {
        self.quiet_until().format("%Y-%m-%dT%H:%MZ")
    }
}

/// RFC 3339 with its zone, the seconds left out if wanted.
pub(crate) fn whole_time(text: &str) -> Option<DateTime<Utc>> {
    let text = text.trim();
    let zoned = match text.strip_suffix(['Z', 'z']) {
        Some(local) => format!("{local}+00:00"),
        None => text.to_string(),
    };
    DateTime::parse_from_rfc3339(&zoned)
        .or_else(|_| DateTime::parse_from_str(&zoned, "%Y-%m-%dT%H:%M%:z"))
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// An agent's id as a wait names it; any other name as it is.
fn agent_name(id: &str) -> String {
    match crate::event::is_agent_id(id) {
        true => id.rsplit('/').next().unwrap_or(id).to_string(),
        false => id.to_string(),
    }
}

/// How long after a declared wait the agent may still be seen working before the wait counts as
/// over: the turn that raised it is still ending.
const WAIT_GRACE: chrono::Duration = chrono::Duration::minutes(2);

/// How long a task has no owner before it is the coordinator's (#1852): a lead creates a task
/// and gives it away seconds later, and in between it is nobody's news.
const UNOWNED_GRACE: chrono::Duration = chrono::Duration::minutes(2);

/// Under a text that names a task by its id alone.
pub const WHERE_TO_LOOK: &str = "What one is about: agent-fleet task show <task>";

/// The start of the `WAKE` that tells an idle coordinator which tasks it can act on (#1779).
pub const IDLE_WITH: &str = "idle with ";

/// The 3 oldest of `tasks` by title, then how many more: one line, to type into a pane.
pub fn named_tasks(tasks: &[(&str, &Task)]) -> String {
    let shown: Vec<_> = tasks.iter().take(3).map(|(id, t)| t.said(id)).collect();
    match tasks.len().saturating_sub(3) {
        0 => shown.join("; "),
        more => format!("{} and {more} more", shown.join("; ")),
    }
}

/// Ids of the 3 oldest of `ids`, then how many more.
fn first_ids(ids: &[&str]) -> String {
    let shown = ids[..ids.len().min(3)].join(", ");
    match ids.len().saturating_sub(3) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

impl State {
    /// The `WAKE` to an idle coordinator about `open`, on one line, to type into a pane: what is
    /// wrong with each kind, by id, and the commands that settle it (#1852).
    pub fn idle_wake(&self, open: &[(&str, &Task)]) -> String {
        let (mut unowned, mut gone, mut owned) = (Vec::new(), Vec::new(), Vec::new());
        for (id, t) in open {
            match &t.phase {
                TaskPhase::Queued => unowned.push(*id),
                TaskPhase::Orphaned { .. } => gone.push(*id),
                _ if t
                    .owner_or_finisher()
                    .is_some_and(|o| !self.agents.contains_key(o)) =>
                {
                    gone.push(*id)
                }
                _ => owned.push(*id),
            }
        }
        let kinds: Vec<_> = [
            ("no owner", &unowned),
            ("its owner is gone", &gone),
            ("yours or your agents'", &owned),
        ]
        .into_iter()
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(kind, ids)| format!("{kind}: {}", first_ids(ids)))
        .collect();
        let mut text = format!(
            "{IDLE_WITH}{} open task(s): {}",
            open.len(),
            kinds.join("; ")
        );
        if !unowned.is_empty() || !gone.is_empty() {
            text += ". For one with no owner or a gone one: give it away \
                     `agent-fleet task add <task> --to <agent>`, close it \
                     `agent-fleet task rm <task>` (finished: `task done`), or say what it \
                     waits for `agent-fleet block <task> \"<what>\"`";
        }
        text
    }

    /// The rings open tasks past their due time ask for at `now` (#2656): one for each whole
    /// day of 24 hours since the due time, to the owner, else the task's lead, else the
    /// coordinator, whoever of them is an agent in the fleet tree. One that is away for a moment
    /// is waited for. Who has heard a day is not asked again. What nobody holds goes to each
    /// lead in one message a day (#3172), which begins again when a piece joins it.
    pub fn due_rings(&self, now: DateTime<Utc>) -> Vec<DueRing> {
        let mut out = Vec::new();
        let mut unheld: BTreeMap<String, Vec<(bool, &String, &Task, &Due)>> = BTreeMap::new();
        for (tid, t) in &self.tasks {
            let Some((due, to, held)) = self.due_to(t, now) else {
                continue;
            };
            let day = (now - due.at).num_days();
            let rung = due.rung.as_ref();
            let heard = rung.is_some_and(|r| {
                day < r.day || day == r.day && r.heard.contains(&heard_as(&to, t))
            });
            if !held {
                let last = rung.and_then(|r| r.at);
                let heard = match last {
                    Some(at) => {
                        now - at < chrono::Duration::days(1)
                            && rung.is_some_and(|r| r.heard.contains(&heard_as(&to, t)))
                    }
                    None => heard,
                };
                unheld.entry(to).or_default().push((heard, tid, t, due));
                continue;
            }
            if heard {
                continue;
            }
            let mut text = format!(
                "due since {}: {}",
                due.at.format("%Y-%m-%dT%H:%MZ"),
                t.said(tid)
            );
            if let Some((_, b)) = self.holding(tid).next() {
                text += &format!(" (blocked: {})", b.what);
            }
            text += &format!(". Ended: agent-fleet task done {tid}");
            out.push(DueRing {
                task: tid.clone(),
                project: t.project.clone(),
                to,
                text,
            });
        }
        for (to, mut all) in unheld {
            // What was not named yet comes first.
            all.sort_by_key(|(heard, _, _, due)| (*heard, due.at));
            let (heard, first, t, _) = all[0];
            if heard {
                continue;
            }
            out.push(DueRing {
                task: first.clone(),
                project: t.project.clone(),
                to,
                text: self.unheld_text(&all),
            });
        }
        out
    }

    /// The one message of the due pieces that do not ring who holds them: nobody does, or one
    /// the fleet cannot ring, such as a person.
    fn unheld_text(&self, all: &[(bool, &String, &Task, &Due)]) -> String {
        const NAMED: usize = 20;
        let mut text = format!("{} due, for you to look at:", all.len());
        for (_, tid, t, due) in all.iter().take(NAMED) {
            let begun = match (t.owner(), t.last_held()) {
                (Some(owner), _) => format!("{owner} holds it and is not rung"),
                (None, None) => "nobody has begun".into(),
                (None, Some(_)) => "nobody has it now".into(),
            };
            let since = due.at.format("%Y-%m-%dT%H:%MZ");
            text += &format!("\n- {}: {begun}, due since {since}", t.said(tid));
            if let Some((_, b)) = self.holding(tid).next() {
                text += &format!(" (blocked: {})", b.what);
            }
            // Named by its id, it has that already.
            if t.said(tid) != *tid {
                text += &format!(" ({tid})");
            }
        }
        if all.len() > NAMED {
            text += &format!("\n- and {} more: agent-fleet task ls", all.len() - NAMED);
        }
        if (all.iter().take(NAMED)).any(|(_, tid, t, _)| t.own_title(tid).is_none()) {
            text += &format!("\n{WHERE_TO_LOOK}");
        }
        text + "\nWhat nobody holds, give away: agent-fleet task add <task> --to <agent>. Later: agent-fleet task \
                due <task> <time>. Not to be done: agent-fleet task done <task> --given-up \"<why>\""
    }

    /// The due time of `t` if it has passed at `now`, whom it rings, and whether that is the one
    /// that holds it. None too while whom it would ring is away for a moment.
    fn due_to<'a>(&self, t: &'a Task, now: DateTime<Utc>) -> Option<(&'a Due, String, bool)> {
        let due = t.due.as_ref()?;
        if t.state().is_terminal() || now < due.at {
            return None;
        }
        let owner = match &t.phase {
            TaskPhase::Owned { owner, .. } => Some(owner.as_str()),
            TaskPhase::Orphaned {
                last_owner,
                assignment,
                ..
            } if t.let_go.as_ref() != Some(assignment) => Some(last_owner.as_str()),
            _ => None,
        };
        let lead = t.lead.as_deref();
        // Work nobody was given yet has no lead of its own: who planned it, if that one leads,
        // else the leads above.
        let planned = match (&t.phase, lead, t.created_by.as_deref()) {
            (TaskPhase::Queued, None, Some(by)) => {
                let by = self.current(by);
                let own = self.lead_or_root(by).then_some(by);
                own.into_iter().chain(self.chain(by)).collect()
            }
            _ => Vec::new(),
        };
        let asked = owner.into_iter().map(|o| (o, true));
        let others = lead.into_iter().chain(planned).map(|l| (l, false));
        for (id, held) in asked.chain(others) {
            match self.hears(id, now) {
                Hears::Yes(id) => return Some((due, id, held)),
                Hears::Wait => return None,
                Hears::No => {}
            }
        }
        Some((due, self.coordinator()?.to_string(), false))
    }

    fn hears(&self, id: &str, now: DateTime<Utc>) -> Hears {
        use crate::presence::Life;
        let id = self.current(id);
        match self.life(id, now) {
            Life::Up | Life::Retiring if !self.outside_tree(id) => Hears::Yes(id.to_string()),
            Life::Requested { .. } | Life::Down { .. } => Hears::Wait,
            Life::Unknown if crate::state::find_spawn(self, id).is_some() => Hears::Wait,
            _ => Hears::No,
        }
    }

    /// The hub's ring of a due task, as the log holds it: who heard which day. A ring of a
    /// piece nobody holds named all of them that were that recipient's.
    pub(super) fn note_due_ring(&mut self, task: &str, to: &str, at: DateTime<Utc>) {
        let of = |t: &Task| {
            let (_, who, held) = self.due_to(t, at)?;
            (!held).then_some(who)
        };
        let unheld = self.tasks.get(task).and_then(of).is_some();
        let mut named = vec![task.to_string()];
        if unheld {
            let theirs = |t: &Task| of(t).as_deref() == Some(to);
            let others = self.tasks.iter().filter(|(id, t)| *id != task && theirs(t));
            named.extend(others.map(|(id, _)| id.clone()));
        }
        for task in named {
            let Some(t) = self.tasks.get_mut(&task) else {
                continue;
            };
            let heard = heard_as(to, t);
            let Some(due) = t.due.as_mut().filter(|d| d.at <= at) else {
                continue;
            };
            let day = (at - due.at).num_days();
            let rung = due.rung.get_or_insert_with(|| Rung {
                day,
                heard: BTreeSet::new(),
                at: None,
            });
            if day > rung.day {
                rung.day = day;
                rung.heard.clear();
            }
            if day == rung.day {
                rung.heard.insert(heard);
            }
            rung.at = unheld.then_some(at);
        }
    }

    /// #1069: a question the agent put to its lead (a BLOCKED tell: raised by it, owned by the
    /// recipient) is answered once its lead chain told it something since; that is no hold. A
    /// letter of anybody else answers nothing.
    pub(crate) fn blocker_answered(&self, id: &str, b: &Blocker) -> bool {
        b.by == id
            && b.owner.as_deref().is_some_and(|o| self.is_lead_of(o, id))
            && self.lead_told.get(id).is_some_and(|t| *t > b.since)
    }

    /// The open blockers that hold `task`, by their ids: not a question its lead has answered.
    /// The one rule of "blocked by a blocker" for `doctor`, the goals, the board and the rest
    /// (#2714); a task is also blocked while a dependency is unfinished.
    pub(crate) fn holding<'a>(
        &'a self,
        task: &'a str,
    ) -> impl Iterator<Item = (&'a String, &'a Blocker)> {
        (self.blockers.iter()).filter(move |(_, b)| {
            b.task.as_deref() == Some(task) && !self.blocker_answered(&b.by, b)
        })
    }

    /// The hold of an open task of `id` whose end it is to be told of at `now`: the earliest
    /// wake time that has come and that it was not told of. The host rings the `WAKE` for this
    /// one, and the fold marks this one when it sees that `WAKE`: one for each hold and time.
    pub(crate) fn due_wake(&self, id: &str, now: DateTime<Utc>) -> Option<(&str, &Blocker)> {
        let told = |b: &Blocker, at| {
            b.woken
                .as_ref()
                .is_some_and(|w| w.agent == id && w.wake_at == at)
        };
        let its = |b: &Blocker| {
            let task = b.task.as_ref().and_then(|t| self.tasks.get(t));
            task.is_some_and(|t| t.owner() == Some(id) && !t.state().is_terminal())
        };
        self.blockers
            .iter()
            .filter(|(_, b)| b.wake_at.is_some_and(|at| at <= now && !told(b, at)))
            .filter(|(_, b)| its(b) && !self.blocker_answered(&b.by, b))
            .min_by_key(|(bid, b)| (b.wake_at, &b.what, *bid))
            .map(|(bid, b)| (bid.as_str(), b))
    }

    /// The host's `WAKE` to `agent` for a hold stands in the log at `at`.
    pub(crate) fn woke(&mut self, agent: &str, at: DateTime<Utc>) {
        let Some(id) = self.due_wake(agent, at).map(|(id, _)| id.to_string()) else {
            return;
        };
        if let Some(b) = self.blockers.get_mut(&id) {
            b.woken = b.wake_at.map(|wake_at| Woken {
                agent: agent.into(),
                wake_at,
            });
        }
    }

    /// The open tasks `id` gave back that nobody holds now: a lead that ends it is told them.
    pub(crate) fn nobodys<'a>(&'a self, id: &str) -> Vec<&'a str> {
        let back = self.given_back.get(id).into_iter().flat_map(|b| b.keys());
        back.filter(|task| {
            (self.tasks.get(*task))
                .is_some_and(|t| t.owner_or_finisher().is_none() && !t.state().is_terminal())
        })
        .map(String::as_str)
        .collect()
    }

    /// What holds a blocked task up: its open blocker's words, the task it waits for, or that it
    /// failed.
    ///
    /// For a page only: it has the title, and the count of reads of a title sees no call of this.
    /// A message of the fleet asks `why_blocked_said`.
    pub(crate) fn why_blocked(&self, id: &str, task: &Task) -> Option<String> {
        self.blocked_on(id, task, |_, t| crate::event::clean_title(&t.title))
    }

    /// `why_blocked` for a message of the fleet, not a page: a task before it is named as such a
    /// message names one.
    pub(crate) fn why_blocked_said(&self, id: &str, task: &Task) -> Option<String> {
        self.blocked_on(id, task, |on, t| t.said(on).to_string())
    }

    fn blocked_on(
        &self,
        id: &str,
        task: &Task,
        name: impl Fn(&str, &Task) -> String,
    ) -> Option<String> {
        if task.state() == TaskState::Failed {
            return Some("failed".into());
        }
        if let Some((_, b)) = self.holding(id).next() {
            return Some(b.what.clone());
        }
        task.blocked_by.iter().find_map(|on| {
            let t = self.tasks.get(on)?;
            (!t.state().is_terminal()).then(|| format!("waits for: {}", name(on, t)))
        })
    }

    /// Whom the open task `id` waits for (#3241): its open questions, its holding blockers and
    /// the tasks before it, the one of the first `TaskWaitKind`, the oldest of that kind. Words
    /// only: no rule of a ring reads it.
    pub(crate) fn task_wait(&self, id: &str, task: &Task) -> Option<TaskWait> {
        if task.state().is_terminal() {
            return None;
        }
        let idle = task.owner().is_none_or(|o| match self.agents.get(o) {
            Some(a) => a.state != AgentState::Working && !a.bg_job,
            None => true,
        });
        let wait = |kind, who: Option<String>, what: &str, since| TaskWait {
            kind,
            who,
            what: what.to_string(),
            since,
            timed: false,
            again: None,
            idle,
            holds: idle,
        };
        let mut all = Vec::new();
        for x in self.asks.values() {
            let Some(a) = x.open().filter(|a| a.task.as_deref() == Some(id)) else {
                continue;
            };
            let asked = match x {
                AskState::Passed(_) => None,
                _ => self.answerer(a),
            };
            let (kind, who) = match asked {
                Some(l) => (TaskWaitKind::Inside, Some(agent_name(&l))),
                None => (TaskWaitKind::Operator, None),
            };
            all.push(wait(kind, who, &a.question, Some(a.since)));
        }
        for (_, b) in self.holding(id) {
            let (kind, who) = self.party(b);
            all.push(TaskWait {
                timed: true,
                again: b.wake_at,
                ..wait(kind, who, &b.what, Some(b.since))
            });
        }
        let before = task
            .blocked_by
            .iter()
            .find(|on| (self.tasks.get(*on)).is_some_and(|t| !t.state().is_terminal()));
        if let Some(on) = before {
            let on = on.strip_prefix("task:").unwrap_or(on);
            all.push(wait(TaskWaitKind::Inside, Some(on.to_string()), "", None));
        }
        let stopped = self.holding(id).next().is_some() || before.is_some();
        let named = all.into_iter().min_by_key(|w| (w.kind, w.since))?;
        Some(TaskWait {
            holds: idle || stopped,
            ..named
        })
    }

    /// The holding blocker of `id` that `task_wait` would name, and who has to act on it.
    pub(crate) fn blocker_of<'a>(
        &'a self,
        id: &'a str,
    ) -> Option<(&'a str, &'a Blocker, TaskWaitKind, Option<String>)> {
        self.holding(id)
            .map(|(bid, b)| {
                let (kind, who) = self.party(b);
                (bid.as_str(), b, kind, who)
            })
            .min_by_key(|(_, b, kind, _)| (*kind, b.since))
    }

    /// Who has to act on a blocker, from its `pid` and `owner` as typed.
    fn party(&self, b: &Blocker) -> (TaskWaitKind, Option<String>) {
        let owner = b.owner.as_deref().map(str::trim).filter(|o| !o.is_empty());
        if let Some(o) = owner
            && (o.starts_with("human:")
                || o.eq_ignore_ascii_case("operator")
                || o.eq_ignore_ascii_case("the operator"))
        {
            return (TaskWaitKind::Operator, None);
        }
        if let Some(pid) = b.pid {
            return (TaskWaitKind::Inside, Some(format!("process {pid}")));
        }
        let Some(o) = owner else {
            return (TaskWaitKind::NotSaid, None);
        };
        let mut known = self.agents.keys().chain(self.roles.keys());
        let inside = crate::event::is_agent_id(o)
            || o.starts_with("task:")
            || o == crate::event::COORDINATOR
            || self.tasks.contains_key(o)
            || known.any(|a| a == o || agent_name(a) == o);
        match inside {
            true => {
                let name = agent_name(o);
                let name = name.strip_prefix("task:").unwrap_or(&name);
                (TaskWaitKind::Inside, Some(name.to_string()))
            }
            false => (TaskWaitKind::Outside, Some(o.to_string())),
        }
    }

    /// An agent's own `agent-fleet wait` (#254): a blocker on no task, no owner, raised by the
    /// agent itself (a `BLOCKED` tell always has an owner). It lapses once the agent works again.
    pub(crate) fn wait_of(&self, id: &str) -> Option<&Blocker> {
        let worked = self.agents.get(id).and_then(|a| a.worked);
        self.blockers
            .values()
            .filter(|b| b.task.is_none() && b.owner.is_none() && b.agent.is_none() && b.by == id)
            .filter(|b| worked.is_none_or(|w| w <= b.since + WAIT_GRACE))
            .max_by_key(|b| b.since)
    }

    /// The word of a lead above `id`, or of a person, that it rests on purpose (#2576), with the
    /// blocker's id. Unlike the agent's own wait it outlasts a turn: it ends when it is resolved,
    /// at its time, when the agent is given a task after it, or with the agent. The latest word
    /// decides, then its time: an older one that names a later time does not come back.
    pub(crate) fn kept(&self, id: &str, now: DateTime<Utc>) -> Option<(&str, &Blocker)> {
        self.agents.get(id)?;
        let given = self.last_given(id);
        self.blockers
            .iter()
            .filter(|(_, b)| b.agent.as_deref() == Some(id))
            .filter(|(_, b)| given.is_none_or(|g| g <= b.since))
            .max_by_key(|(_, b)| b.since)
            .filter(|(_, b)| now < b.quiet_until())
            .map(|(k, b)| (k.as_str(), b))
    }

    /// When `id` was last given an open task it holds.
    fn last_given(&self, id: &str) -> Option<DateTime<Utc>> {
        (self.tasks.values())
            .filter(|t| t.owner() == Some(id) && !t.state().is_terminal())
            .filter_map(|t| t.assigned_at())
            .max()
    }

    /// Whether a word of `ts` that `agent` rests is news: none newer stands, and no task was
    /// given to it since. An agent has one word, so the older ones go: whatever ends the new one
    /// brings none of them back.
    fn takes_rest(&mut self, agent: &str, ts: DateTime<Utc>) -> bool {
        let of = |b: &Blocker| b.agent.as_deref() == Some(agent);
        let newer = self.blockers.values().any(|b| of(b) && b.since > ts);
        if newer || self.last_given(agent).is_some_and(|given| given > ts) {
            return false;
        }
        self.blockers.retain(|_, b| !of(b));
        true
    }

    /// Whether `actor` may keep `agent` at rest: a person, or somebody above it.
    fn may_rest(&self, actor: &crate::event::Actor, agent: &str) -> bool {
        actor.kind == ActorKind::Human
            || (actor.id != agent && self.may_write_task(&actor.id, agent))
    }

    /// The open tasks the coordinator can act on now (#1779), oldest first: what its `WAKE`
    /// and the `root-idle` card are about. Left out: a task with an open question to a person
    /// by the coordinator or its owner; one of a domain lead that is up, or of an agent under
    /// one; one whose owner declared a wait, or that has an open blocker or unfinished dep; and
    /// one that has had no owner for less than `UNOWNED_GRACE`.
    pub fn coordinator_work(&self, now: DateTime<Utc>) -> Vec<(&str, &Task)> {
        let Some(root) = self.coordinator() else {
            return Vec::new();
        };
        let lead_up = |id: &str| {
            self.agents.contains_key(id)
                && self
                    .roles
                    .get(id)
                    .is_some_and(|r| r.level == crate::event::Level::DomainLead)
        };
        let mut out: Vec<(&str, &Task)> = self
            .tasks
            .iter()
            .map(|(id, t)| (id.as_str(), t))
            .filter(|(id, t)| {
                if t.state().is_terminal() {
                    return false;
                }
                let owner = t.owner_or_finisher();
                let freed = match &t.phase {
                    TaskPhase::Orphaned { released_at, .. } => (*released_at).max(t.since),
                    _ => t.since,
                };
                if owner.is_none() && now - freed < UNOWNED_GRACE {
                    return false;
                }
                let asked = self.asks.values().filter_map(|a| a.open()).any(|a| {
                    // A question addressed to an agent (#1750) is not one a person holds.
                    self.asked_of(a).is_none()
                        && a.task.as_deref() == Some(id)
                        && (a.by == root || Some(a.by.as_str()) == owner)
                });
                let led = owner
                    .filter(|o| *o != root)
                    .is_some_and(|o| lead_up(o) || self.chain(o).into_iter().any(lead_up));
                let blocked = self.holding(id).next().is_some();
                let dep = t
                    .blocked_by
                    .iter()
                    .any(|d| self.tasks.get(d).is_none_or(|d| !d.state().is_terminal()));
                let waits =
                    owner.is_some_and(|o| self.wait_of(o).is_some() || self.kept(o, now).is_some());
                !(asked || led || blocked || dep || waits)
            })
            .collect();
        out.sort_by_key(|(_, t)| t.since);
        out
    }

    /// Takes what is held back now out of what the coordinator was told (#1779): once its
    /// blocker, question, dependency or wait ends, it is news again. A task that ended goes too,
    /// and leaves the rest a smaller set.
    pub(super) fn forget_held(&mut self, now: DateTime<Utc>) {
        if self.coordinator().is_none() || (self.woken_for.is_empty() && self.carded_for.is_empty())
        {
            return;
        }
        let work = self.coordinator_work_ids(now);
        self.woken_for.retain(|t| work.contains(t));
        self.carded_for.retain(|t| work.contains(t));
    }

    /// [`State::coordinator_work`] by id, as it is remembered once told.
    pub fn coordinator_work_ids(&self, now: DateTime<Utc>) -> BTreeSet<String> {
        self.coordinator_work(now)
            .into_iter()
            .map(|(id, _)| id.to_string())
            .collect()
    }
}

impl State {
    /// Why the hub refuses `task` to `agent` when `by` assigns it: one implementer, one PR
    /// (#457), unless its lead says otherwise. An implementer that already sent a `READY` this
    /// incarnation (`delivered`) gets no task it does not own, except from its lead chain or the
    /// root coordinator: whether one PR or several is faster is the lead's call (qaf456). The
    /// sequencer and the fold use this same rule.
    pub fn refuses_assignment(&self, agent: &str, task: &str, by: &str) -> Option<String> {
        let d = self.delivered.get(agent)?;
        let implementer = self
            .roles
            .get(agent)
            .is_some_and(|r| r.level == crate::event::Level::Implementer);
        let owns = self.tasks.get(task).and_then(|t| t.last_held()) == Some(agent);
        let lead = self.chain(agent).contains(&by)
            || self
                .roles
                .get(by)
                .is_some_and(|r| r.level == crate::event::Level::RootCoordinator)
            // A handoff's host moves the work the replacement inherited with the READY (#477).
            || self.replaced_by(agent, by).next().is_some();
        (implementer && !owns && !lead).then(|| {
            format!(
                "{agent} is an implementer that already delivered ({}): one implementer, one PR; \
                 only its lead or the coordinator may give it more, else spawn a fresh one",
                d.what
            )
        })
    }

    /// The agent holding `task`, if the task is assigned and still open.
    pub fn owner_of(&self, task: &str) -> Option<&str> {
        self.tasks.get(task)?.owner()
    }

    /// Who may write an owned task's state or release it: the owner, its lead chain, or the
    /// root coordinator. A host's special right is limited to a handoff assignment.
    pub(super) fn may_write_task(&self, actor: &str, owner: &str) -> bool {
        actor == owner
            || self.chain(owner).contains(&actor)
            || self
                .roles
                .get(actor)
                .is_some_and(|r| r.level == Level::RootCoordinator)
    }

    /// Whether `actor` is `host:<h>` where `h` reports serving the repository the task's record
    /// resolves to — the same resolution `close_ended` makes before it writes, against every
    /// connected repo. The fold trusts each host's last reported repo list; a stale write is
    /// still refused on `re`. The right reaches `completed` and `canceled` only — the host ends
    /// the task when the record says the work is over, it never reports progress for it.
    fn host_serves_task(&self, actor: &str, task: &str) -> bool {
        let (Some(h), Some(t)) = (
            actor.strip_prefix("host:").and_then(|h| self.hosts.get(h)),
            self.tasks.get(task),
        ) else {
            return false;
        };
        let connected = self.connected_repos();
        crate::state::record_of(task, t.url.as_deref(), &connected)
            .is_some_and(|rec| h.repos.contains(&rec.repo))
    }

    /// Whether a state or release event names the task's current ownership attempt. Events from
    /// before attempts existed carry no `re`; for those the actor check is the only guard.
    fn current_attempt(e: &Event, phase: &TaskPhase) -> bool {
        let current = match phase {
            TaskPhase::Owned { assignment, .. } | TaskPhase::Orphaned { assignment, .. } => {
                Some(assignment.as_str())
            }
            _ => None,
        };
        e.re.as_deref().is_none_or(|re| Some(re) == current)
    }

    /// Whether an assignment by `actor` is somebody giving `agent` the task: a person, a lead or
    /// the root, or a host answering the spawn one of them asked for. An agent that takes a task
    /// itself gives nothing.
    fn gives_tasks(&self, actor: &crate::event::Actor, agent: &str) -> bool {
        let ranks = |id: &str| id != agent && (id.starts_with("human:") || self.lead_or_root(id));
        match actor.kind {
            ActorKind::Human => true,
            ActorKind::Host => {
                crate::state::find_spawn(self, agent).is_some_and(|sp| ranks(&sp.by))
            }
            _ => ranks(&actor.id),
        }
    }

    /// The one task-ownership transition table. `Ok` is the next phase (often unchanged);
    /// `Err` is a move the table does not list, and the fold leaves the task exactly as it was.
    pub(super) fn next_task(
        &self,
        current: &TaskPhase,
        mv: TaskMove<'_>,
    ) -> Result<TaskPhase, String> {
        self.next_task_mode(current, mv, false)
    }

    fn next_task_mode(
        &self,
        current: &TaskPhase,
        mv: TaskMove<'_>,
        strict_attempts: bool,
    ) -> Result<TaskPhase, String> {
        if let TaskMove::OwnerEnded(agent, at, record) = mv {
            return Ok(match current {
                TaskPhase::Owned {
                    owner,
                    assignment,
                    sub,
                    ..
                } if owner == agent => {
                    if record {
                        TaskPhase::Orphaned {
                            last_owner: owner.clone(),
                            assignment: assignment.clone(),
                            released_at: at,
                            sub: *sub,
                        }
                    } else {
                        TaskPhase::Finished {
                            outcome: TaskOutcome::Canceled,
                            last_owner: Some(owner.clone()),
                            by: agent.into(),
                            assignment: Some(assignment.clone()),
                            // A bare task has no closing `task.state`; a reclaim names the
                            // assignment it reopens instead.
                            terminal: Some(assignment.clone()),
                        }
                    }
                }
                TaskPhase::Orphaned {
                    last_owner,
                    assignment,
                    ..
                } if !record && last_owner == agent => TaskPhase::Finished {
                    outcome: TaskOutcome::Canceled,
                    last_owner: Some(last_owner.clone()),
                    by: agent.into(),
                    assignment: Some(assignment.clone()),
                    terminal: Some(assignment.clone()),
                },
                _ => current.clone(),
            });
        }
        let TaskMove::Event(e) = mv else {
            unreachable!()
        };
        let actor = e.actor.id.as_str();
        let Body::Known(body) = &e.body else {
            return Ok(current.clone());
        };
        // Ownership writes before attempts existed carry no `re`. The fold keeps those already
        // sequenced writes under the writer rules of their time; in a modern log a missing `re`
        // is either such history or a write the sequencer already checked. Actor and one-PR
        // checks still apply to every modern attempt-carrying event.
        let legacy = !strict_attempts && e.re.is_none();
        // #3172: said of an end afterwards. It moves nothing; only the kept reason changes.
        if let Known::TaskState(d) = body
            && d.said_later().is_some()
        {
            let TaskPhase::Finished {
                outcome,
                last_owner,
                terminal,
                ..
            } = current
            else {
                return Err("the task has not ended: end it with those words".into());
            };
            let same = matches!(
                (outcome, d.state),
                (TaskOutcome::Completed, TaskState::Completed)
                    | (TaskOutcome::Failed, TaskState::Failed)
                    | (TaskOutcome::Canceled, TaskState::Canceled)
            );
            if !same || e.re != *terminal {
                return Err("the words are of another end than the task's last".into());
            }
            let may = last_owner.as_deref();
            if may.is_some_and(|owner| !self.may_write_task(actor, owner)) {
                return Err(format!("{actor} did not own the task and is not its lead"));
            }
            return Ok(current.clone());
        }
        if matches!(body, Known::TaskUnassigned(_) | Known::TaskState(_)) {
            let release = matches!(body, Known::TaskUnassigned(_));
            let attempt = match current {
                TaskPhase::Owned { assignment, .. } | TaskPhase::Orphaned { assignment, .. } => {
                    Some(assignment.as_str())
                }
                _ => None,
            };
            if strict_attempts && e.re.is_none() && attempt.is_some_and(|a| a != LEGACY_ASSIGNMENT)
            {
                return Err(if release {
                    format!(
                        "the release must name the current assignment{}",
                        NEEDS_RE_HINT
                    )
                } else {
                    format!(
                        "the state change must name the current assignment{}",
                        NEEDS_RE_HINT
                    )
                });
            }
            if !Self::current_attempt(e, current) {
                return Err(if release {
                    "the release names an older assignment".into()
                } else {
                    "the state change names an older assignment".into()
                });
            }
        }
        match body {
            Known::TaskAssigned(d) => {
                if !legacy
                    && let Some(why) = self.refuses_assignment(
                        &d.agent,
                        e.task.as_deref().unwrap_or_default(),
                        actor,
                    )
                {
                    return Err(why);
                }
                let owned = |sub| TaskPhase::Owned {
                    owner: d.agent.clone(),
                    assignment: e.id.clone(),
                    assigned_at: e.ts,
                    sub,
                };
                match current {
                    TaskPhase::Queued => Ok(owned(OpenTaskState::Working)),
                    TaskPhase::Orphaned {
                        assignment,
                        sub,
                        last_owner,
                        ..
                    } => {
                        if strict_attempts
                            && assignment != LEGACY_ASSIGNMENT
                            && self.takes_over(&d.agent, last_owner, actor)
                            && e.re.is_none()
                        {
                            Err(format!(
                                "the takeover must name the current assignment{}",
                                NEEDS_RE_HINT
                            ))
                        } else if e.re.as_deref().is_some_and(|re| re != assignment) {
                            Err("the claim names an older assignment".into())
                        } else {
                            Ok(owned(*sub))
                        }
                    }
                    TaskPhase::Finished { terminal, .. } => {
                        if self.replaced_by(&d.agent, actor).next().is_some() {
                            Err("a handoff does not reopen a finished task".into())
                        } else if terminal
                            .as_deref()
                            .is_some_and(|t| e.re.as_deref() == Some(t))
                            || (e.re.is_none() && !strict_attempts)
                        {
                            Ok(owned(OpenTaskState::Working))
                        } else {
                            Err("the reclaim must name the terminal state it reopens".into())
                        }
                    }
                    TaskPhase::Owned {
                        owner,
                        assignment,
                        sub,
                        ..
                    } => {
                        if !self.takes_over(&d.agent, owner, actor) {
                            Err(format!(
                                "{} is already assigned to {owner}",
                                e.task.as_deref().unwrap_or("task")
                            ))
                        } else if strict_attempts
                            && assignment != LEGACY_ASSIGNMENT
                            && e.re.is_none()
                        {
                            Err(format!(
                                "the takeover must name the current assignment{}",
                                NEEDS_RE_HINT
                            ))
                        } else if e.re.as_deref().is_some_and(|re| re != assignment) {
                            Err("the takeover names an older assignment".into())
                        } else {
                            Ok(owned(*sub))
                        }
                    }
                }
            }
            Known::TaskUnassigned(_) => match current {
                TaskPhase::Owned {
                    owner,
                    assignment,
                    sub,
                    ..
                } => {
                    if !legacy && !self.may_write_task(actor, owner) {
                        Err(format!("{actor} does not own the task and is not its lead"))
                    } else {
                        Ok(TaskPhase::Orphaned {
                            last_owner: owner.clone(),
                            assignment: assignment.clone(),
                            released_at: e.ts,
                            sub: *sub,
                        })
                    }
                }
                // Releasing what is already ownerless is idempotent: the orphan sweep writes the
                // release before its cancel without depending on which shape the corpse has.
                TaskPhase::Queued | TaskPhase::Orphaned { .. } => Ok(current.clone()),
                TaskPhase::Finished { .. } => Err("a finished task has no owner to release".into()),
            },
            Known::TaskState(d) => {
                // #460: a reviewer's task is done only with its REVIEW. The sequencer refuses a
                // `completed` without it (a reviewer stopped on its account, or one that ends
                // without posting); a cancel or fail stays the lead's call. An old log replays
                // as it was written.
                if strict_attempts
                    && d.state == TaskState::Completed
                    && let Some(sha) = e.task.as_deref().and_then(|t| self.review_task_unposted(t))
                {
                    return Err(format!(
                        "no REVIEW at {sha} yet: post it and run `agent-fleet review-posted` first, or the lead cancels the task"
                    ));
                }
                let outcome = match d.state {
                    TaskState::Completed => Some(TaskOutcome::Completed),
                    TaskState::Failed => Some(TaskOutcome::Failed),
                    TaskState::Canceled => Some(TaskOutcome::Canceled),
                    _ => None,
                };
                // A host ends a task of a repository it serves when the record says it is
                // over; it has no other say in the task's state.
                let host_close = matches!(d.state, TaskState::Completed | TaskState::Canceled)
                    && self.host_serves_task(actor, e.task.as_deref().unwrap_or_default());
                match current {
                    TaskPhase::Owned {
                        owner,
                        assignment,
                        assigned_at,
                        ..
                    } => {
                        if !legacy && !(self.may_write_task(actor, owner) || host_close) {
                            Err(format!("{actor} does not own the task and is not its lead"))
                        } else {
                            let owned = |sub| TaskPhase::Owned {
                                owner: owner.clone(),
                                assignment: assignment.clone(),
                                assigned_at: *assigned_at,
                                sub,
                            };
                            match d.state {
                                TaskState::Working => Ok(owned(OpenTaskState::Working)),
                                TaskState::InputRequired => Ok(owned(OpenTaskState::InputRequired)),
                                TaskState::Submitted => {
                                    Err("an owned task cannot go back to submitted".into())
                                }
                                TaskState::Completed | TaskState::Failed | TaskState::Canceled => {
                                    Ok(TaskPhase::Finished {
                                        outcome: outcome.expect("terminal state"),
                                        last_owner: Some(owner.clone()),
                                        by: actor.to_string(),
                                        assignment: Some(assignment.clone()),
                                        terminal: Some(e.id.clone()),
                                    })
                                }
                            }
                        }
                    }
                    TaskPhase::Orphaned {
                        assignment,
                        last_owner,
                        ..
                    } => {
                        if let Some(outcome) = outcome {
                            // The last owner's late finish still lands (its pane may have closed
                            // first); nobody outside its lead chain closes the work it left —
                            // but the host that serves its repository.
                            if !legacy && !(self.may_write_task(actor, last_owner) || host_close) {
                                Err(format!("{actor} did not own the task and is not its lead"))
                            } else {
                                Ok(TaskPhase::Finished {
                                    outcome,
                                    last_owner: Some(last_owner.clone()),
                                    by: actor.to_string(),
                                    assignment: Some(assignment.clone()),
                                    terminal: Some(e.id.clone()),
                                })
                            }
                        } else if d.state == TaskState::Submitted
                            && (e.re.is_some() || assignment == LEGACY_ASSIGNMENT)
                        {
                            // #2576: nobody works on it, so it is work to claim again. It names
                            // the release's assignment, or a late write of an older one could.
                            if e.actor.kind == ActorKind::Host
                                || self.may_write_task(actor, last_owner)
                            {
                                Ok(TaskPhase::Queued)
                            } else {
                                Err(format!("{actor} did not own the task and is not its lead"))
                            }
                        } else {
                            Err("an ownerless task has no owner to report progress".into())
                        }
                    }
                    TaskPhase::Queued => match d.state {
                        TaskState::Submitted => Ok(current.clone()),
                        TaskState::Completed | TaskState::Failed | TaskState::Canceled => {
                            Ok(TaskPhase::Finished {
                                outcome: outcome.expect("terminal state"),
                                last_owner: None,
                                by: actor.to_string(),
                                assignment: None,
                                terminal: Some(e.id.clone()),
                            })
                        }
                        _ => Err("a queued task must be claimed before it can work".into()),
                    },
                    TaskPhase::Finished { .. } => {
                        Err("a finished task changes only by a new task.assigned".into())
                    }
                }
            }
            _ => Ok(current.clone()),
        }
    }

    /// The task move this event would make, or why it is refused. A task that does not exist
    /// starts only at its assignment; a state, release, dependency or handoff write about one
    /// is no sighting.
    fn checked_task_move_mode(
        &self,
        e: &Event,
        strict_attempts: bool,
    ) -> Option<Result<TaskPhase, String>> {
        if !matches!(
            e.body,
            Body::Known(
                Known::TaskAssigned(_)
                    | Known::TaskUnassigned(_)
                    | Known::TaskState(_)
                    | Known::DepAdded(_)
                    | Known::DepRemoved(_)
                    | Known::Handoff(_)
            )
        ) {
            return None;
        }
        let id = e.task.as_deref()?;
        if !self.tasks.contains_key(id) && !matches!(e.body, Body::Known(Known::TaskAssigned(_))) {
            return Some(Err(format!("no task {id}")));
        }
        let queued = TaskPhase::Queued;
        let current = self.tasks.get(id).map(|t| &t.phase).unwrap_or(&queued);
        Some(self.next_task_mode(current, TaskMove::Event(e), strict_attempts))
    }

    pub(super) fn checked_task_move(&self, e: &Event) -> Option<Result<TaskPhase, String>> {
        self.checked_task_move_mode(e, false)
    }

    /// Why the sequencer refuses this task event, when it does. The fold uses the same table and
    /// drops the same move instead of re-deciding it differently; only sequencing is stricter
    /// about new takeovers that omit the attempt, so a pre-attempt log still folds as written.
    /// Sequencing also refuses a duplicate opening (`refuses_duplicate_record`): a refusal the
    /// fold never makes, so an old log — duplicates and all — folds exactly as written.
    pub fn refuses_task_event(&self, e: &Event) -> Option<String> {
        if let Some(why) = self.refuses_duplicate_record(e) {
            return Some(why);
        }
        self.checked_task_move_mode(e, true)?.err()
    }

    /// The repositories every host reports, keyed for `record_of`.
    pub(crate) fn connected_repos(&self) -> BTreeMap<String, std::path::PathBuf> {
        self.hosts
            .values()
            .flat_map(|h| {
                h.repos
                    .iter()
                    .map(|r| (r.clone(), std::path::PathBuf::new()))
            })
            .collect()
    }

    /// #456: one issue is one task. A first-sighting `task.created` is refused when another
    /// open task already tracks the same issue, proven by the record its url or its digit
    /// slug names; a second task would split the ownership, the blockers and the digest, as
    /// `task add` in the wrong project did for the issue's example. Only `task.created` is
    /// checked: it is the deliberate opening act, where a bare assignment is how a spawn
    /// claims the task its id already names. A pull request is never proof — serial review
    /// rounds of one PR are several tasks by design — a terminal task is no bar, and without
    /// proof (no url, no connected repository for the project) there is nothing to refuse on.
    fn refuses_duplicate_record(&self, e: &Event) -> Option<String> {
        let Body::Known(Known::TaskCreated(d)) = &e.body else {
            return None;
        };
        let id = e.task.as_deref()?;
        if self.tasks.contains_key(id) {
            return None;
        }
        let connected = self.connected_repos();
        let rec = record_of(id, d.url.as_deref(), &connected)?;
        if rec.kind != RecordKind::Issue {
            return None;
        }
        let other_id = self.open_task_of(&rec, id)?;
        Some(format!(
            "{other_id} already tracks {}#{}: one issue is one task — use {other_id}, or `task rm` it first",
            rec.repo, rec.n
        ))
    }

    /// The open task, other than `but`, that tracks the issue `rec`.
    pub(crate) fn open_task_of(&self, rec: &Record, but: &str) -> Option<&str> {
        let connected = self.connected_repos();
        let tracks = |id: &str, t: &Task| {
            let other = record_of(id, t.url.as_deref(), &connected);
            other.is_some_and(|o| o.kind == RecordKind::Issue && o.repo == rec.repo && o.n == rec.n)
        };
        (self.tasks.iter())
            .find(|(id, t)| *id != but && !t.state().is_terminal() && tracks(id, t))
            .map(|(id, _)| id.as_str())
    }

    /// The issue `task` tracks.
    pub(crate) fn issue_tracked(&self, task: &str) -> Option<Record> {
        let t = self.tasks.get(task)?;
        record_of(task, t.url.as_deref(), &self.connected_repos())
            .filter(|r| r.kind == RecordKind::Issue)
    }

    /// Whether `id` leads the work on `t` or coordinates the fleet: not who only holds it. Of
    /// work nobody holds, or ever held, a lead that planned it is one too.
    pub(crate) fn leads_task(&self, id: &str, t: &Task) -> bool {
        let id = self.current(id);
        let by = t.last_held().or(t.created_by.as_deref());
        self.coordinator() == Some(id)
            || by.is_some_and(|by| self.above(id, by))
            || t.lead.as_deref() == Some(id) && by != Some(id)
            || (t.phase == TaskPhase::Queued || t.last_held().is_none())
                && t.created_by.as_deref() == Some(id)
                && self.lead_or_root(id)
    }

    /// Open tasks with no live owner, leaving out a `submitted` task that has no owner: that
    /// shape is work queued before any agent exists, not a corpse. A lead that is merely down
    /// keeps its task across the restart, but once no live agent owns it the backlog sweep may
    /// close it.
    pub fn orphaned_tasks(&self) -> Vec<&str> {
        self.tasks
            .iter()
            .filter_map(|(id, t)| {
                if t.state().is_terminal() {
                    return None;
                }
                let orphaned = match t.owner() {
                    Some(owner) => !self.agents.contains_key(owner),
                    None => t.state() != TaskState::Submitted,
                };
                if orphaned { Some(id.as_str()) } else { None }
            })
            .collect()
    }

    /// Whether `agent` holds a level whose tasks survive one incarnation of the agent.
    fn lead_task_owner(&self, agent: &str) -> bool {
        matches!(
            self.roles.get(agent).map(|r| r.level),
            Some(Level::DomainLead | Level::RootCoordinator)
        )
    }

    /// Release on `agent.down`. Domain-lead and root-coordinator tasks survive it: the role
    /// survives the pane, and the lead comes back under the same id.
    pub(super) fn release_tasks_of_gone(&mut self, agent: &str, at: DateTime<Utc>) {
        if !self.lead_task_owner(agent) {
            // An `agent.down` — even `gone from herdr` — is a listing gap the agent may come
            // back from: its tasks orphan, none of them ends (#785).
            self.release_tasks_of(agent, at, false);
        }
    }

    /// Release every open task `agent` owns or last owned and resolve the blockers open on
    /// the tasks that changed. `gone` is the difference between a retire and a down: a retire
    /// ends a task that names no GitHub record — with the record gone from the question there
    /// is nothing left to wait on — while a down orphans it like the rest (#785).
    pub(super) fn release_tasks_of(&mut self, agent: &str, at: DateTime<Utc>, gone: bool) {
        let releases: Vec<(String, TaskPhase)> = self
            .tasks
            .iter()
            .filter(|(_, t)| !t.state().is_terminal() && t.owner_or_last_owner() == Some(agent))
            .filter_map(|(id, t)| {
                let record = crate::state::names_record(id, t.url.as_deref()) || !gone;
                self.next_task(&t.phase, TaskMove::OwnerEnded(agent, at, record))
                    .ok()
                    .filter(|next| *next != t.phase)
                    .map(|phase| (id.clone(), phase))
            })
            .collect();
        let released: BTreeSet<String> = releases.iter().map(|(id, _)| id.clone()).collect();
        for (id, phase) in releases {
            if let Some(t) = self.tasks.get_mut(&id) {
                let before = t.state();
                t.phase = phase;
                if t.state() != before {
                    t.since = at;
                }
            }
        }
        if gone {
            self.blockers
                .retain(|_, b| b.agent.as_deref() != Some(agent));
        }
        if !released.is_empty() {
            self.blockers.retain(|_, b| {
                b.task
                    .as_deref()
                    .is_none_or(|task| !released.contains(task))
            });
        }
    }

    /// A task first seen through its creation or an ownership-changing event is created on the
    /// spot; a write the table accepts as a no-op is not a sighting.
    pub(super) fn task_mut(&mut self, id: &str, project: &str, ts: DateTime<Utc>) -> &mut Task {
        self.tasks.entry(id.to_string()).or_insert_with(|| Task {
            project: project.to_string(),
            title: id.to_string(),
            url: None,
            phase: TaskPhase::Queued,
            since: ts,
            lead: None,
            expect: None,
            blocked_by: BTreeSet::new(),
            handoffs: Vec::new(),
            before: None,
            goal: None,
            links: Vec::new(),
            created_by: None,
            record: None,
            due: None,
            let_go: None,
            reason: None,
            freed: None,
        })
    }
}

impl State {
    /// #2573: a task with no link to a record is linked by its id, so under a new one what
    /// the forge said of the old one no longer stands.
    pub(super) fn forget_record_by_id(&mut self, id: &str) {
        if let Some(t) = self.tasks.get_mut(id)
            && t.url.as_deref().and_then(record_url).is_none()
        {
            t.record = None;
        }
    }

    /// The fold of the events only tasks read: a task's creation, assignment and state, its
    /// dependencies and blockers, and a handoff's task move.
    /// Moved verbatim from `fold_one`, in the order it held them; `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_tasks(&mut self, e: &Event, k: &Known) {
        let ts = e.ts;
        match k {
            Known::TaskLinked(d) => {
                if let Some(t) = e.task.as_ref().and_then(|id| self.tasks.get_mut(id)) {
                    super::goals::set_link(
                        &mut t.links,
                        &d.url,
                        d.title.as_deref(),
                        d.role,
                        d.removed,
                    );
                }
            }
            Known::TaskCreated(d) => {
                // A task still titled with its id takes the title from the next `task.created`;
                // once it has another title, a racing duplicate does not rename it.
                if let Some(id) = &e.task {
                    let t = self.task_mut(id, &e.project, ts);
                    if t.title == *id {
                        t.title = d.title.clone();
                    }
                    if t.url.is_none() && d.url.is_some() {
                        t.url = d.url.clone();
                        // #2573: the record read before spoke of another link.
                        t.record = None;
                    }
                    t.created_by.get_or_insert_with(|| e.actor.id.clone());
                }
            }
            Known::TaskAssigned(d) => {
                let id = e.task.as_deref();
                let before = id.and_then(|id| self.tasks.get(id).map(|t| t.phase.clone()));
                if let Some(id) = id {
                    let existed = before.is_some();
                    let current = before.unwrap_or(TaskPhase::Queued);
                    if let Ok(next) = self.next_task(&current, TaskMove::Event(e))
                        && (next != current || existed)
                    {
                        let given = self.gives_tasks(&e.actor, &d.agent);
                        if let Some(back) = self.given_back.get_mut(&d.agent) {
                            back.remove(id);
                            if back.is_empty() {
                                self.given_back.remove(&d.agent);
                            }
                        }
                        let t = self.task_mut(id, &e.project, ts);
                        let last = t.last_held().map(str::to_string);
                        t.before = match (last, t.before.take()) {
                            // It took the task itself, and is now given it.
                            // Not from itself: once given back, `was` names it.
                            (Some(last), was) if last == d.agent => {
                                was.filter(|b| b.agent != last).map(|b| OwnedBefore {
                                    given: b.given || given,
                                    ..b
                                })
                            }
                            (Some(agent), _) => Some(OwnedBefore { agent, given }),
                            (None, _) => None,
                        };
                        let before_state = t.state();
                        if next != t.phase {
                            t.phase = next;
                            if t.state() != before_state {
                                t.since = ts;
                            }
                            t.reason = None;
                        }
                        if d.expect.is_some() {
                            t.expect = d.expect;
                        }
                        if d.lead.is_some() {
                            t.lead = d.lead.clone();
                        }
                        // A task ends the word that its new owner rests, also once it is done.
                        if t.owner() == Some(&d.agent) && t.assigned_at() == Some(ts) {
                            self.blockers.retain(|_, b| {
                                b.agent.as_deref() != Some(&d.agent) || b.since >= ts
                            });
                        }
                    }
                }
            }
            Known::TaskUnassigned(_) | Known::TaskState(_) => {
                let id = e.task.as_deref();
                let before = id.and_then(|id| self.tasks.get(id).map(|t| t.phase.clone()));
                if let Some(id) = id {
                    let existed = before.is_some();
                    let current = before.unwrap_or(TaskPhase::Queued);
                    if let Some(Ok(next)) = self.checked_task_move(e)
                        && (next != current || existed)
                    {
                        if let (Known::TaskUnassigned(_), TaskPhase::Owned { owner, .. }) =
                            (k, &current)
                            && self.agents.contains_key(owner)
                        {
                            let by_lead =
                                e.actor.kind == ActorKind::Agent && self.above(&e.actor.id, owner);
                            let back = super::GivenBack { by_lead, at: ts };
                            let of = self.given_back.entry(owner.clone()).or_default();
                            of.insert(id.to_string(), back);
                        }
                        let t = self.task_mut(id, &e.project, ts);
                        let before_state = t.state();
                        // #2576: given back, it still says whom it is taken over from.
                        if let (TaskPhase::Queued, TaskPhase::Orphaned { last_owner, .. }) =
                            (&next, &t.phase)
                        {
                            t.before = Some(OwnedBefore {
                                agent: last_owner.clone(),
                                given: false,
                            });
                        }
                        if next != t.phase {
                            if matches!(k, Known::TaskUnassigned(_))
                                && let TaskPhase::Orphaned { assignment, .. } = &next
                            {
                                t.let_go = Some(assignment.clone());
                            }
                            t.phase = next;
                            if t.state() != before_state {
                                t.since = ts;
                            }
                        }
                        if let Known::TaskState(d) = k
                            && t.state().is_terminal()
                        {
                            let said = d.said_later().or(d.reason.as_deref());
                            t.reason = said.map(str::to_string);
                        }
                        // #1222: a task that has ended waits on nothing.
                        if t.state().is_terminal() {
                            self.blockers.retain(|_, b| b.task.as_deref() != Some(id));
                        }
                    }
                }
            }
            Known::DepAdded(d) => {
                if let Some(t) = e.task.as_deref().and_then(|id| self.tasks.get_mut(id)) {
                    t.blocked_by.insert(d.on.clone());
                }
            }
            Known::TaskRecord(d) => {
                // A record of a task nobody wrote of makes none.
                if let Some(t) = e.task.as_deref().and_then(|id| self.tasks.get_mut(id))
                    && d.may_follow(t.record.as_ref())
                {
                    t.record = Some(d.clone());
                }
            }
            Known::TaskDue(d) => {
                // Whoever may say which goal a task hangs on may say when it is due.
                let may = |t: &Task| self.may_set_goal(&e.actor, t);
                let id = e.task.as_deref().unwrap_or_default();
                if self.tasks.get(id).is_some_and(may)
                    && let Some(t) = self.tasks.get_mut(id)
                {
                    t.due = d.due.map(|at| Due {
                        at,
                        set: e.id.clone(),
                        rung: None,
                    });
                }
            }
            Known::DepRemoved(d) => {
                if let Some(t) = e.task.as_deref().and_then(|id| self.tasks.get_mut(id)) {
                    t.blocked_by.remove(&d.on);
                }
            }
            // A word on another agent counts only from above it, and on no task.
            Known::BlockerRaised(d)
                if (d.agent.as_deref())
                    .is_some_and(|a| e.task.is_some() || !self.may_rest(&e.actor, a)) => {}
            Known::BlockerRaised(d) => {
                if let Some(agent) = &d.agent
                    && !self.takes_rest(agent, ts)
                {
                    return;
                }
                self.blockers.insert(
                    e.id.clone(),
                    Blocker {
                        agent: d.agent.clone(),
                        task: e.task.clone(),
                        what: d.what.clone(),
                        owner: d.owner.clone(),
                        unblocks_when: d.unblocks_when.clone(),
                        wake_at: d.wake_at,
                        pid: d.pid,
                        started: d.started,
                        by: e.actor.id.clone(),
                        since: ts,
                        woken: None,
                    },
                );
            }
            Known::BlockerResolved(_) => {
                if let Some(b) = e.re.as_ref().and_then(|re| self.blockers.remove(re))
                    && let Some(t) = b.task.as_ref().and_then(|id| self.tasks.get_mut(id))
                {
                    t.freed = Some(Freed {
                        event: e.id.clone(),
                        at: ts,
                        what: b.what,
                    });
                }
            }
            Known::Handoff(_) => {
                let event_id = e.id.clone();
                if let Some(t) = e.task.as_deref().and_then(|id| self.tasks.get_mut(id)) {
                    t.handoffs.push(event_id);
                }
            }
            _ => {}
        }
    }
}

/// The kind of GitHub record an open task's check asks after.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RecordKind {
    Issue,
    Pull,
}

/// The issue or pull request of `repo` (`owner/name`) that is an open task's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    pub repo: String,
    pub kind: RecordKind,
    pub n: u64,
}

/// The record the task's history links: its `url` when that names a GitHub issue or pull
/// request, else `task:<project>/<n>` with `n` all digits names issue `n` of the one
/// connected repository the project names. `None` is work with no record — or a project
/// name two connected repositories share, which cannot be told apart.
pub(crate) fn record_of(
    id: &str,
    url: Option<&str>,
    checkouts: &BTreeMap<String, PathBuf>,
) -> Option<Record> {
    if let Some(r) = url.and_then(record_url) {
        return Some(r);
    }
    let (p, n) = crate::state::issue_of(id)?;
    let mut hits = checkouts
        .keys()
        .filter(|k| crate::state::task_project(k) == p);
    match (hits.next(), hits.next()) {
        (Some(repo), None) => Some(Record {
            repo: repo.clone(),
            kind: RecordKind::Issue,
            n,
        }),
        _ => None,
    }
}

/// The issue the task `id` is of.
pub(crate) fn issue_record(
    id: &str,
    t: &Task,
    connected: &BTreeMap<String, PathBuf>,
) -> Option<Record> {
    record_of(id, t.url.as_deref(), connected).filter(|r| r.kind == RecordKind::Issue)
}

/// Whether a task names a GitHub record at all — by its `task:<project>/<n>` id or by its
/// url. The rule the owner's end and `repo rm` share: a record's task outlives its owner, a
/// bare one does not (#785).
pub(crate) fn names_record(id: &str, url: Option<&str>) -> bool {
    crate::state::issue_of(id).is_some() || url.is_some_and(|u| record_url(u).is_some())
}

/// `https://github.com/<owner>/<repo>/issues|pull/<n>`; anything else is no record.
fn record_url(url: &str) -> Option<Record> {
    let mut it = url.strip_prefix("https://github.com/")?.split('/');
    let (o, r, kind, n) = (it.next()?, it.next()?, it.next()?, it.next()?);
    let kind = match kind {
        "issues" => RecordKind::Issue,
        "pull" => RecordKind::Pull,
        _ => return None,
    };
    Some(Record {
        repo: format!("{o}/{r}"),
        kind,
        n: n.parse().ok()?,
    })
}

/// The project an `owner/repo` issue's task lives in: the repo's name.
pub fn task_project(repo: &str) -> &str {
    repo.rsplit('/').next().unwrap_or(repo)
}

/// `task:<repo name>/<issue>`: the one id an issue has, whether a spawn assigns it or the agent
/// runs `AGENT_FLEET_PROJECT=<repo name> agent-fleet task add <issue>`.
pub fn task_id(repo: &str, issue: u64) -> String {
    format!("task:{}/{issue}", task_project(repo))
}

impl Task {
    /// The title a message of the fleet may quote. None for a task of an issue or with a link:
    /// its title may be a forge's words (#2573). Any link counts: `record_of` knows those of
    /// GitHub alone, and none with a word behind the number.
    pub(crate) fn own_title(&self, id: &str) -> Option<&str> {
        (self.url.is_none() && issue_of(id).is_none()).then_some(self.title.as_str())
    }

    /// How such a message names the task: by that title, else by its id.
    pub(crate) fn said<'a>(&'a self, id: &'a str) -> &'a str {
        self.own_title(id).unwrap_or(id)
    }
}

/// `task:<project>/<n>` with `n` all digits is the task of issue `n` of the repository the
/// project names; a slug that is not all digits names work with no issue (#785).
pub fn issue_of(task: &str) -> Option<(&str, u64)> {
    let (p, n) = task.strip_prefix("task:")?.split_once('/')?;
    n.bytes().all(|b| b.is_ascii_digit()).then_some(n)?;
    n.parse().ok().map(|n| (p, n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;
    use crate::state::tests::{
        agent_ev, by, ev, from, handoff_req_ev, role, spawn_req_ev, spawn_result_ev, up_ev,
    };

    #[test]
    fn task_lifecycle_and_ownership() {
        let t = "task:p/1";
        let events: Vec<Event> = [
            agent_ev(Known::TaskCreated(TaskCreated {
                title: "one".into(),
                url: None,
            })),
            agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/a".into(),
                lead: None,
            })),
            agent_ev(Known::DepAdded(Dep {
                on: "task:p/0".into(),
            })),
        ]
        .into_iter()
        .map(Envelope::into_event)
        .collect();
        let mut s = State::fold(&events);
        assert_eq!(s.tasks[t].title, "one");
        assert_eq!(s.tasks[t].state(), TaskState::Working);
        assert_eq!(s.owner_of(t), Some("agent:h/s/a"));
        assert!(s.tasks[t].blocked_by.contains("task:p/0"));

        s.apply(
            &agent_ev(Known::DepRemoved(Dep {
                on: "task:p/0".into(),
            }))
            .into_event(),
        );
        assert!(s.tasks[t].blocked_by.is_empty());
        s.apply(
            &agent_ev(Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }))
            .into_event(),
        );
        assert_eq!(s.owner_of(t), None, "a finished task is free");
        assert_eq!(
            s.tasks[t].owner_or_finisher(),
            Some("agent:h/s/a"),
            "history kept"
        );
    }

    /// #2573: what the forge says of a task's record is one value, moved by the table: by date,
    /// whatever the state, and a task nobody wrote of is not made.
    #[test]
    fn a_record_moves_only_as_the_table_lists() {
        use RecordState::{Completed, NotPlanned, Open};
        let mut s = State::default();
        s.apply(&said(Completed, 2));
        assert!(s.tasks.is_empty(), "a record makes no task");
        s.apply(&created(None));
        for (state, day, then) in [
            // A first `open` is kept with its date: an older close stays out.
            (Open, 3, (Open, 3)),
            (Completed, 2, (Open, 3)),
            (Completed, 4, (Completed, 4)),
            // The same state, later: a reopening between the two was missed.
            (Completed, 6, (Completed, 6)),
            (Open, 5, (Completed, 6)),
            (NotPlanned, 1, (Completed, 6)),
            (Completed, 1, (Completed, 6)),
            (Completed, 6, (Completed, 6)),
            (Open, 7, (Open, 7)),
            (NotPlanned, 8, (NotPlanned, 8)),
        ] {
            s.apply(&said(state, day));
            let got = s.tasks["task:p/1"].record.as_ref().map(|r| (r.state, r.at));
            assert_eq!(got, Some((then.0, date(then.1))), "{state:?} on {day}");
        }
        let kept = serde_json::to_value(&s.tasks["task:p/1"]).unwrap();
        let back: Task = serde_json::from_value(kept.clone()).unwrap();
        assert_eq!(back, s.tasks["task:p/1"]);
        // A state file from before the field, or from a binary rolled back to.
        let mut old = kept;
        old.as_object_mut().unwrap().remove("record");
        let old: Task = serde_json::from_value(old).unwrap();
        assert_eq!(old.record, None);
    }

    /// #2573: a record stands for the link it was read of.
    #[test]
    fn a_changed_link_drops_the_record() {
        use RecordState::Completed;
        let url = "https://github.com/o/p/issues/9";
        let rename = |from: &str, to: &str| {
            let body = Known::TaskRenamed(crate::event::TaskRenamed {
                title: None,
                to: Some(to.into()),
            });
            let mut e = agent_ev(body).into_event();
            e.task = Some(from.into());
            e
        };
        // A link given to a task that had none; the same words again change nothing.
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&created(None));
        s.apply(&said(Completed, 2));
        s.apply(&created(Some(url)));
        assert_eq!(s.tasks["task:p/1"].record, None);
        s.apply(&said(Completed, 2));
        s.apply(&created(Some(url)));
        assert!(s.tasks["task:p/1"].record.is_some());
        // Linked by its url, a new id leaves it; linked by its id, it does not.
        s.apply(&rename("task:p/1", "task:p/linked"));
        assert!(s.tasks["task:p/linked"].record.is_some());
        let mut s = State::default();
        s.follows_renames("h");
        s.apply(&created(None));
        s.apply(&said(Completed, 2));
        s.apply(&rename("task:p/1", "task:p/2"));
        assert_eq!(s.tasks["task:p/2"].record, None);
    }

    fn date(day: u32) -> DateTime<Utc> {
        format!("2026-03-{day:02}T00:00:00Z").parse().unwrap()
    }

    fn said(state: RecordState, day: u32) -> Event {
        let at = date(day);
        agent_ev(Known::TaskRecord(TaskRecord { state, at })).into_event()
    }

    fn created(url: Option<&str>) -> Event {
        agent_ev(Known::TaskCreated(TaskCreated {
            title: "one".into(),
            url: url.map(str::to_string),
        }))
        .into_event()
    }

    #[test]
    fn unassign_frees_the_task() {
        let mut s = State::default();
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/a".into(),
                lead: None,
            }))
            .into_event(),
        );
        assert_eq!(
            s.tasks["task:p/1"].title, "task:p/1",
            "created on first sight"
        );
        s.apply(&agent_ev(Known::TaskUnassigned(TaskUnassigned { reason: None })).into_event());
        assert_eq!(s.owner_of("task:p/1"), None);
    }

    fn task_ev(actor: &str, body: Known) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: actor.into(),
            },
            "p",
            body,
        )
        .task("task:p/1")
    }

    fn assign_ev(actor: &str, agent: &str) -> Envelope<Known> {
        task_ev(
            actor,
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: agent.into(),
                lead: None,
            }),
        )
    }

    /// The replaced agent's own spawn, then the replacement request and its answer when one is
    /// given: the evidence the handoff state machine folds (#640).
    fn handoff_evidence(
        agent: &str,
        replaces: &str,
        result: Option<(bool, Option<&str>)>,
    ) -> Vec<Event> {
        let old = spawn_req_ev(replaces, None);
        let replacement = handoff_req_ev(agent, replaces);
        let mut out = vec![old, replacement.clone()];
        if let Some((ok, error)) = result {
            out.push(spawn_result_ev(&replacement, agent, ok, error));
        }
        out
    }

    #[test]
    fn a_late_state_naming_an_old_attempt_does_not_close_the_new_owners_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&first.id)
            .into_event();
        let second = assign_ev(b, b).into_event();
        // Written by the new owner, who may write the task: only the stale attempt stops it.
        let late = task_ev(
            b,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&first.id)
        .into_event();
        let s = State::fold(&[first, release, second, late]);
        assert_eq!(s.owner_of("task:p/1"), Some(b));
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
    }

    #[test]
    fn a_late_state_of_the_same_owners_old_attempt_does_not_close_its_reclaim() {
        let a = "agent:h/s/a";
        let first = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&first.id)
            .into_event();
        let reclaim = assign_ev(a, a).into_event();
        let reclaim_id = reclaim.id.clone();
        let late = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&first.id)
        .into_event();
        let s = State::fold(&[first, release, reclaim, late]);
        assert_eq!(s.owner_of("task:p/1"), Some(a));
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
        assert_eq!(s.tasks["task:p/1"].attempt(), Some(reclaim_id.as_str()));
    }

    #[test]
    fn a_failed_or_expired_replacement_spawn_has_no_takeover_authority() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        for error in [Some("brief did not start"), Some(SPAWN_EXPIRED)] {
            let first = assign_ev(a, a).into_event();
            let takeover = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: b.into(),
                    lead: None,
                }),
            )
            .task("task:p/1")
            .re(&first.id)
            .into_event();
            let mut events = handoff_evidence(b, a, Some((false, error)));
            events.extend([first, takeover]);
            let s = State::fold(&events);
            assert_eq!(
                s.owner_of("task:p/1"),
                Some(a),
                "a replacement answered {error:?} is not a live handoff"
            );
        }
    }

    #[test]
    fn a_pending_replacement_has_no_authority_and_a_successful_retry_does() {
        let (a, b, c) = ("agent:h/s/a", "agent:h/s/b", "agent:h/s/c");
        let target = spawn_req_ev(a, None);
        let first = assign_ev(a, a).into_event();
        let failed_req = handoff_req_ev(b, a);
        let failed = spawn_result_ev(&failed_req, b, false, Some("brief did not start"));
        let retry_req = handoff_req_ev(c, a);
        let retry_ok = spawn_result_ev(&retry_req, c, true, None);
        let takeover = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: c.into(),
                lead: None,
            }),
        )
        .task("task:p/1")
        .re(&first.id)
        .into_event();
        let mut s = State::fold([&target, &first, &failed_req]);
        assert!(
            !s.takes_over(b, a, "host:h"),
            "a requested but unanswered replacement is no authority"
        );
        s.apply(&failed);
        assert!(!s.takes_over(b, a, "host:h"));
        s.apply(&retry_req);
        assert!(
            !s.takes_over(c, a, "host:h"),
            "the retry's request alone is no authority either"
        );
        s.apply(&retry_ok);
        assert!(
            s.takes_over(c, a, "host:h"),
            "the successful retry is the handoff"
        );
        s.apply(&takeover);
        assert_eq!(s.owner_of("task:p/1"), Some(c));
    }

    #[test]
    fn a_legacy_handoff_result_closes_its_incarnation_without_lasting_authority() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let target = spawn_req_ev(a, None);
        let first = assign_ev(a, a).into_event();
        let replacement = handoff_req_ev(b, a);
        let later_incarnation = spawn_req_ev(a, None);
        let ok = spawn_result_ev(&replacement, b, true, None);
        let takeover = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: b.into(),
                lead: None,
            }),
        )
        .task("task:p/1")
        .re(&first.id)
        .into_event();
        // The later incarnation folds before the replacement's result. The result still belongs
        // to the incarnation whose handoff names this replacement request, but authority over
        // the agent id's work ended when that newer incarnation appeared.
        let s = State::fold([
            &target,
            &first,
            &replacement,
            &later_incarnation,
            &ok,
            &takeover,
        ]);
        assert!(
            matches!(
                &s.spawns[&target.id].handoff,
                crate::handoff::Handoff::Replaced { by, .. } if by == b
            ),
            "the result landed on the incarnation that opened the handoff"
        );
        assert_eq!(s.owner_of("task:p/1"), Some(a));
    }

    #[test]
    fn a_legacy_handoff_does_not_outlive_the_replaced_incarnation() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let takeover = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: b.into(),
                lead: None,
            }),
        )
        .task("task:p/1")
        .re(&first.id)
        .into_event();
        let mut events = vec![first];
        events.extend(handoff_evidence(b, a, Some((true, None))));
        // A legacy `replaces` names the agent id. Once that id has a later incarnation, the
        // older incarnation's successful handoff is history, not authority over its work.
        events.push(spawn_req_ev(a, None));
        events.push(takeover);
        let s = State::fold(&events);
        assert_eq!(s.owner_of("task:p/1"), Some(a));
    }

    #[test]
    fn a_stale_takeover_does_not_steal_a_reclaimed_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&first.id)
            .into_event();
        let reclaim = assign_ev(a, a).into_event();
        let takeover = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: b.into(),
                lead: None,
            }),
        )
        .task("task:p/1")
        .re(&first.id)
        .into_event();
        let mut events = vec![first, release, reclaim];
        events.extend(handoff_evidence(b, a, Some((true, None))));
        events.push(takeover);
        let s = State::fold(&events);
        assert_eq!(s.owner_of("task:p/1"), Some(a));
    }

    #[test]
    fn a_stale_takeover_does_not_claim_an_orphaned_task_of_a_later_attempt() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&first.id)
            .into_event();
        let reclaim = assign_ev(a, a).into_event();
        let reclaim_id = reclaim.id.clone();
        let release_again = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&reclaim.id)
            .into_event();
        let takeover = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: b.into(),
                lead: None,
            }),
        )
        .task("task:p/1")
        .re(&first.id)
        .into_event();
        let mut events = vec![first, release, reclaim, release_again];
        events.extend(handoff_evidence(b, a, Some((true, None))));
        events.push(takeover);
        let s = State::fold(&events);
        assert_eq!(s.owner_of("task:p/1"), None);
        assert_eq!(s.tasks["task:p/1"].attempt(), Some(reclaim_id.as_str()));
    }

    #[test]
    fn a_takeover_that_names_the_current_assignment_moves_the_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let takeover = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: b.into(),
                lead: None,
            }),
        )
        .task("task:p/1")
        .re(&first.id)
        .into_event();
        let mut events = vec![first];
        events.extend(handoff_evidence(b, a, Some((true, None))));
        events.push(takeover);
        let s = State::fold(&events);
        assert_eq!(s.owner_of("task:p/1"), Some(b));
    }

    #[test]
    fn reclaiming_an_orphaned_task_keeps_its_open_substate_and_refreshes_the_attempt() {
        let a = "agent:h/s/a";
        let assigned = assign_ev(a, a).into_event();
        let input_required = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::InputRequired,
                reason: None,
            }),
        )
        .re(&assigned.id)
        .into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&assigned.id)
            .into_event();
        let reclaim = assign_ev(a, a).into_event();
        let reclaim_id = reclaim.id.clone();
        let reclaim_ts = reclaim.ts;
        let s = State::fold(&[assigned, input_required, release, reclaim]);
        let t = &s.tasks["task:p/1"];
        assert_eq!(t.state(), TaskState::InputRequired);
        assert_eq!(t.attempt(), Some(reclaim_id.as_str()));
        assert_eq!(t.assigned_at(), Some(reclaim_ts));
    }

    #[test]
    fn a_legacy_orphan_without_released_at_proves_no_incarnation() {
        let task: Task = serde_json::from_value(serde_json::json!({
            "project": "p",
            "title": "t",
            "url": null,
            "phase": {
                "kind": "orphaned",
                "last_owner": "agent:h/s/a",
                "assignment": "legacy-assignment",
                "sub": "working"
            },
            "since": Utc::now(),
            "owner": null,
            "lead": null,
            "assigned_at": null,
            "blocked_by": [],
            "handoffs": [],
            "state": "working"
        }))
        .unwrap();
        assert_eq!(task.owner_or_last_owner(), Some("agent:h/s/a"));
        assert!(
            !task.orphaned_during("agent:h/s/a", Utc::now() - chrono::Duration::minutes(1)),
            "the missing time defaults to the epoch: compatibility, never handoff proof"
        );
    }

    #[test]
    fn the_task_transition_table_lists_every_state_event_pair() {
        let owner = "agent:h/s/a";
        let attempt = "attempt-1";
        let at = Utc::now();
        let phases = [
            ("queued", TaskPhase::Queued),
            (
                "owned",
                TaskPhase::Owned {
                    owner: owner.into(),
                    assignment: attempt.into(),
                    assigned_at: at,
                    sub: OpenTaskState::InputRequired,
                },
            ),
            (
                "orphaned",
                TaskPhase::Orphaned {
                    last_owner: owner.into(),
                    assignment: attempt.into(),
                    released_at: at,
                    sub: OpenTaskState::InputRequired,
                },
            ),
            (
                "finished",
                TaskPhase::Finished {
                    outcome: TaskOutcome::Completed,
                    last_owner: Some(owner.into()),
                    by: owner.into(),
                    assignment: Some(attempt.into()),
                    terminal: Some("terminal-1".into()),
                },
            ),
        ];
        let moves = [
            "assigned",
            "unassigned",
            "submitted",
            "working",
            "input-required",
            "completed",
            "failed",
            "canceled",
            "owner-ended",
            "owner-ended-bare",
        ];
        // Rows are the phases above, columns the moves, each written by the owner naming the
        // current attempt (a reclaim names the terminal state), with no handoff in the context.
        // A cell is where the move lands, or `-` for a refusal. No-op releases on ownerless
        // tasks are listed moves: the orphan sweep writes release before its cancel without
        // caring which ownerless shape it found.
        let table = [
            [
                "owned/working",
                "queued",
                "queued",
                "-",
                "-",
                "finished/completed",
                "finished/failed",
                "finished/canceled",
                "queued",
                "queued",
            ],
            [
                "-",
                "orphaned/input-required",
                "-",
                "owned/working",
                "owned/input-required",
                "finished/completed",
                "finished/failed",
                "finished/canceled",
                "orphaned/input-required",
                "finished/canceled",
            ],
            [
                "owned/input-required",
                "orphaned/input-required",
                "queued",
                "-",
                "-",
                "finished/completed",
                "finished/failed",
                "finished/canceled",
                "orphaned/input-required",
                "finished/canceled",
            ],
            [
                "owned/working",
                "-",
                "-",
                "-",
                "-",
                "-",
                "-",
                "-",
                "finished/completed",
                "finished/completed",
            ],
        ];
        let name = |v: serde_json::Value| v.as_str().unwrap().to_string();
        let shape = |p: Result<TaskPhase, String>| match p {
            Err(_) => "-".to_string(),
            Ok(TaskPhase::Queued) => "queued".into(),
            Ok(TaskPhase::Owned { sub, .. }) => format!("owned/{}", name(serde_json::json!(sub))),
            Ok(TaskPhase::Orphaned { sub, .. }) => {
                format!("orphaned/{}", name(serde_json::json!(sub)))
            }
            Ok(TaskPhase::Finished { outcome, .. }) => {
                format!("finished/{}", name(serde_json::json!(outcome)))
            }
        };
        let s = State::default();
        for (row, (phase_name, phase)) in phases.iter().enumerate() {
            for (col, mv) in moves.iter().enumerate() {
                let state = |state| {
                    Known::TaskState(TaskStateChanged {
                        state,
                        reason: None,
                    })
                };
                let body = match *mv {
                    "owner-ended" | "owner-ended-bare" => {
                        for strict in [false, true] {
                            assert_eq!(
                                shape(s.next_task_mode(
                                    phase,
                                    TaskMove::OwnerEnded(owner, at, *mv == "owner-ended"),
                                    strict
                                )),
                                table[row][col],
                                "{phase_name} + {mv}"
                            );
                        }
                        continue;
                    }
                    "assigned" => Known::TaskAssigned(TaskAssigned {
                        expect: None,
                        agent: owner.into(),
                        lead: None,
                    }),
                    "unassigned" => Known::TaskUnassigned(TaskUnassigned { reason: None }),
                    "submitted" => state(TaskState::Submitted),
                    "working" => state(TaskState::Working),
                    "input-required" => state(TaskState::InputRequired),
                    "completed" => state(TaskState::Completed),
                    "failed" => state(TaskState::Failed),
                    "canceled" => state(TaskState::Canceled),
                    _ => unreachable!(),
                };
                let mut e = task_ev(owner, body);
                match phase {
                    TaskPhase::Finished {
                        terminal: Some(terminal),
                        ..
                    } if *mv == "assigned" => e = e.re(terminal.clone()),
                    TaskPhase::Owned { assignment, .. }
                    | TaskPhase::Orphaned { assignment, .. } => e = e.re(assignment.clone()),
                    _ => {}
                }
                let e = e.into_event();
                // The hub's check and the fold agree on every listed move.
                for strict in [false, true] {
                    assert_eq!(
                        shape(s.next_task_mode(phase, TaskMove::Event(&e), strict)),
                        table[row][col],
                        "{phase_name} + {mv} (strict: {strict})"
                    );
                }
            }
        }

        // Off the table: on a claimed task, a write that names no attempt or an older one, or
        // comes from outside the owner's chain, is refused by the hub; the fold keeps a write
        // with no `re` as history.
        for (phase_name, phase) in &phases[1..3] {
            for body in [
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
            ] {
                let bare = task_ev(owner, body.clone()).into_event();
                assert!(
                    s.next_task_mode(phase, TaskMove::Event(&bare), true)
                        .unwrap_err()
                        .contains("must name the current assignment"),
                    "{phase_name}: no re"
                );
                assert!(
                    s.next_task_mode(phase, TaskMove::Event(&bare), false)
                        .is_ok(),
                    "{phase_name}: history with no re"
                );
                let stale = task_ev(owner, body.clone()).re("attempt-0").into_event();
                for strict in [false, true] {
                    assert!(
                        s.next_task_mode(phase, TaskMove::Event(&stale), strict)
                            .unwrap_err()
                            .contains("older assignment"),
                        "{phase_name}: stale re"
                    );
                }
                // Releasing what is already ownerless stays the idempotent no-op from the table.
                let noop = matches!(phase, TaskPhase::Orphaned { .. })
                    && matches!(body, Known::TaskUnassigned(_));
                let foreign = task_ev("agent:h/s/z", body).re(attempt).into_event();
                for strict in [false, true] {
                    let next = s.next_task_mode(phase, TaskMove::Event(&foreign), strict);
                    if noop {
                        assert_eq!(next.as_ref(), Ok(phase), "{phase_name}: foreign no-op");
                    } else {
                        assert!(
                            next.unwrap_err().contains("is not its lead"),
                            "{phase_name}: foreign writer"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_handoff_does_not_reopen_a_finished_task_even_naming_its_terminal_state() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let done = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&first.id)
        .into_event();
        let done_id = done.id.clone();
        let mut events = vec![first];
        events.extend(handoff_evidence(b, a, Some((true, None))));
        events.push(done);
        let s = State::fold(&events);
        let takeover = assign_ev("host:h", b).re(&done_id);
        let mut takeover = takeover.into_event();
        takeover.actor.kind = ActorKind::Host;
        assert_eq!(
            s.refuses_task_event(&takeover).as_deref(),
            Some("a handoff does not reopen a finished task")
        );
    }

    #[test]
    fn the_hub_refuses_a_takeover_of_an_orphaned_task_that_names_no_assignment() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let first_id = first.id.clone();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&first.id)
            .into_event();
        let mut events = vec![first];
        events.extend(handoff_evidence(b, a, Some((true, None))));
        events.push(release);
        let s = State::fold(&events);
        let takeover = |re: Option<&str>| {
            let e = assign_ev("host:h", b);
            let mut e = match re {
                Some(re) => e.re(re),
                None => e,
            }
            .into_event();
            e.actor.kind = ActorKind::Host;
            e
        };
        assert_eq!(
            s.refuses_task_event(&takeover(None)).as_deref(),
            Some(&*format!(
                "the takeover must name the current assignment{NEEDS_RE_HINT}"
            ))
        );
        assert_eq!(s.refuses_task_event(&takeover(Some(&first_id))), None);
    }

    #[test]
    fn a_foreign_state_change_does_not_close_an_owned_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let up = up_ev(a);
        let assigned = assign_ev(a, a).into_event();
        let foreign = task_ev(
            b,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&assigned.id)
        .into_event();
        let s = State::fold(&[up, assigned, foreign]);
        assert_eq!(s.owner_of("task:p/1"), Some(a));
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
    }

    #[test]
    fn a_foreign_release_does_not_free_an_owned_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let assigned = assign_ev(a, a).into_event();
        let foreign = task_ev(b, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&assigned.id)
            .into_event();
        let s = State::fold(&[assigned, foreign]);
        assert_eq!(s.owner_of("task:p/1"), Some(a));
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
    }

    #[test]
    fn a_foreign_state_change_does_not_close_an_orphaned_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let assigned = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&assigned.id)
            .into_event();
        let foreign = task_ev(
            b,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&assigned.id)
        .into_event();
        let s = State::fold(&[assigned, release, foreign]);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
    }

    #[test]
    fn the_last_owners_late_terminal_state_closes_an_orphaned_task() {
        let a = "agent:h/s/a";
        let assigned = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&assigned.id)
            .into_event();
        let done = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&assigned.id)
        .into_event();
        let s = State::fold(&[assigned, release, done]);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Completed);
    }

    /// #2576: the one road from a released task back to `submitted`, and who may not take it.
    #[test]
    fn a_released_task_goes_back_to_submitted_only_by_a_write_that_names_it() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let assigned = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&assigned.id)
            .into_event();
        let released = [assigned.clone(), release];
        // A release as it was always written folds as it did: the owner is kept.
        let s = State::fold(&released);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
        assert_eq!(s.tasks["task:p/1"].owner_or_last_owner(), Some(a));

        let back = |actor: &str, re: &str| {
            let reason = Some("released".into());
            let state = TaskState::Submitted;
            task_ev(actor, Known::TaskState(TaskStateChanged { state, reason }))
                .re(re)
                .into_event()
        };
        let mut host = back("host:h", &assigned.id);
        host.actor.kind = ActorKind::Host;
        assert_eq!(s.refuses_task_event(&host), None);
        let mut bare = back(a, &assigned.id);
        bare.re = None;
        for refused in [back(b, &assigned.id), back(a, "older"), bare] {
            let s = State::fold(released.iter().chain([&refused]));
            assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
        }

        // Back in the queue, a late write of the old owner changes nothing.
        let state = TaskState::Completed;
        let done = Known::TaskState(TaskStateChanged {
            state,
            reason: None,
        });
        let late = task_ev(a, done).re(&assigned.id).into_event();
        let s = State::fold(released.iter().chain([&host, &late]));
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Submitted);
        assert_eq!(s.tasks["task:p/1"].owner_or_last_owner(), None);
    }

    #[test]
    fn a_task_state_written_without_a_reason_reads_and_writes_as_it_did() {
        let old = serde_json::json!({"state": "working"});
        let d: TaskStateChanged = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(d.reason, None);
        assert_eq!(serde_json::to_value(&d).unwrap(), old);
    }

    #[test]
    fn a_task_serializes_the_legacy_fields_old_readers_need() {
        #[derive(serde::Deserialize)]
        struct LegacyTask {
            state: TaskState,
            owner: Option<String>,
        }

        let a = "agent:h/s/a";
        let assigned = assign_ev(a, a).into_event();
        let s = State::fold(std::slice::from_ref(&assigned));
        let json = serde_json::to_value(&s.tasks["task:p/1"]).unwrap();
        assert_eq!(json["state"], "working");
        assert_eq!(json["owner"], a);
        assert!(json["assigned_at"].is_string());
        assert_eq!(json["phase"]["kind"], "owned");
        assert!(json.get("expect").is_none(), "an unset expect stays absent");
        let legacy: LegacyTask = serde_json::from_value(json).unwrap();
        assert_eq!(legacy.state, TaskState::Working);
        assert_eq!(legacy.owner.as_deref(), Some(a));

        // Old readers find who finished a task in `owner`; queued and released tasks have none.
        let created = task_ev(
            a,
            Known::TaskCreated(TaskCreated {
                title: "t".into(),
                url: None,
            }),
        )
        .into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&assigned.id)
            .into_event();
        let done = |re: &str| {
            task_ev(
                a,
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
            )
            .re(re)
            .into_event()
        };
        for (events, state, owner) in [
            (vec![created.clone()], "submitted", None),
            (vec![assigned.clone(), release.clone()], "working", None),
            (
                vec![assigned.clone(), done(&assigned.id)],
                "completed",
                Some(a),
            ),
            (
                vec![assigned.clone(), release, done(&assigned.id)],
                "completed",
                Some(a),
            ),
        ] {
            let json = serde_json::to_value(&State::fold(&events).tasks["task:p/1"]).unwrap();
            assert_eq!(json["state"], state, "{json}");
            assert_eq!(json["owner"].as_str(), owner, "{json}");
        }

        let schema = schemars::schema_for!(Task).to_value();
        for field in ["state", "owner", "assigned_at"] {
            assert!(
                schema["properties"].get(field).is_some(),
                "schema is missing compatibility field {field}"
            );
        }
        assert!(
            schema["properties"]["state"].get("enum").is_some(),
            "the compatibility state schema must not reference a definition Task does not have"
        );
    }

    /// `host` reports it serves `repos` (`owner/name` slugs, as `host.health` carries them).
    fn host_serves(s: &mut State, host: &str, repos: &[&str]) {
        s.hosts.insert(
            host.into(),
            serde_json::from_value(serde_json::json!({
                "disk_free": 0, "disk_total": 0, "agents": 0,
                "ts": Utc::now(), "repos": repos,
            }))
            .unwrap(),
        );
    }

    /// A host ends an open task of a repository it serves when GitHub, the record, says the
    /// work is over: `completed` and `canceled` only, and only its own repositories' tasks.
    #[test]
    fn a_serving_host_closes_an_owned_task_of_its_repo() {
        let a = "agent:h/s/a";
        let mut s = State::default();
        host_serves(&mut s, "h", &["o/p"]);
        let assigned = assign_ev(a, a).into_event();
        s.apply(&assigned);
        let host_write = |state| {
            by(
                "host:h",
                Known::TaskState(TaskStateChanged {
                    state,
                    reason: None,
                }),
            )
            .task("task:p/1")
            .re(&assigned.id)
        };
        for (state, ok) in [
            (TaskState::Completed, true),
            (TaskState::Canceled, true),
            (TaskState::Failed, false),
            (TaskState::Working, false),
        ] {
            let e = host_write(state).into_event();
            assert_eq!(
                s.refuses_task_event(&e).is_none(),
                ok,
                "{state:?} by a serving host"
            );
        }
        s.apply(&host_write(TaskState::Completed).into_event());
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Completed);
        assert_eq!(s.tasks["task:p/1"].owner_or_finisher(), Some(a));
    }

    #[test]
    fn a_serving_host_closes_an_orphaned_task_of_its_repo() {
        let a = "agent:h/s/a";
        let mut s = State::default();
        host_serves(&mut s, "h", &["o/p"]);
        let assigned = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&assigned.id)
            .into_event();
        s.apply(&assigned);
        s.apply(&release);
        let close = by(
            "host:h",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Canceled,
                reason: None,
            }),
        )
        .task("task:p/1")
        .re(&assigned.id)
        .into_event();
        assert!(s.refuses_task_event(&close).is_none());
        s.apply(&close);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Canceled);
        assert_eq!(s.tasks["task:p/1"].owner_or_finisher(), Some(a));
    }

    #[test]
    fn a_host_of_another_repo_cannot_close_the_task() {
        let a = "agent:h/s/a";
        let mut s = State::default();
        host_serves(&mut s, "h", &["o/q"]);
        let assigned = assign_ev(a, a).into_event();
        s.apply(&assigned);
        let close = by(
            "host:h",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .task("task:p/1")
        .re(&assigned.id)
        .into_event();
        assert!(s.refuses_task_event(&close).is_some());
        s.apply(&close);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
    }

    #[test]
    fn a_serving_host_closes_a_task_whose_url_its_repo_records() {
        let a = "agent:h/s/a";
        let mut s = State::default();
        host_serves(&mut s, "h", &["o/p"]);
        let assigned = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: a.into(),
            },
            "x",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: a.into(),
                lead: None,
            }),
        )
        .task("task:x/review-fix")
        .into_event();
        s.apply(&assigned);
        let t = s.tasks.get_mut("task:x/review-fix").unwrap();
        t.url = Some("https://github.com/o/p/pull/7".into());
        let close = by(
            "host:h",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .task("task:x/review-fix")
        .re(&assigned.id)
        .into_event();
        assert!(s.refuses_task_event(&close).is_none());
        s.apply(&close);
        assert_eq!(s.tasks["task:x/review-fix"].state(), TaskState::Completed);
    }

    #[test]
    fn a_serving_host_does_not_close_a_task_the_record_does_not_name() {
        // A bare task is nobody's record to end: matching the project's name is not enough.
        let a = "agent:h/s/a";
        let mut s = State::default();
        host_serves(&mut s, "h", &["o/p"]);
        let assigned = agent_ev(Known::TaskAssigned(TaskAssigned {
            expect: None,
            agent: a.into(),
            lead: None,
        }))
        .task("task:p/fix")
        .into_event();
        s.apply(&assigned);
        let close = by(
            "host:h",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Canceled,
                reason: None,
            }),
        )
        .task("task:p/fix")
        .re(&assigned.id)
        .into_event();
        assert!(s.refuses_task_event(&close).is_some());
        s.apply(&close);
        assert_eq!(s.tasks["task:p/fix"].state(), TaskState::Working);
    }

    #[test]
    fn a_finished_task_does_not_reopen_or_move_between_terminals_on_a_state_event() {
        let a = "agent:h/s/a";
        let assigned = assign_ev(a, a).into_event();
        let done = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&assigned.id)
        .into_event();
        let reopen = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Working,
                reason: None,
            }),
        )
        .into_event();
        let failed = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Failed,
                reason: None,
            }),
        )
        .into_event();
        let s = State::fold(&[assigned, done, reopen, failed]);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Completed);
    }

    #[test]
    fn a_stale_release_does_not_free_the_new_owners_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let release = task_ev(a, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&first.id)
            .into_event();
        let second = assign_ev(b, b).into_event();
        // Written by the new owner, who may release the task: only the stale attempt stops it.
        let stale_release = task_ev(b, Known::TaskUnassigned(TaskUnassigned { reason: None }))
            .re(&first.id)
            .into_event();
        let s = State::fold(&[first, release, second, stale_release]);
        assert_eq!(s.owner_of("task:p/1"), Some(b));
    }

    #[test]
    fn a_task_state_written_before_phases_deserializes() {
        let at = "2025-01-02T03:04:05Z";
        let legacy = |state: &str, owner: serde_json::Value| {
            serde_json::json!({
                "project": "p",
                "title": "t",
                "url": null,
                "state": state,
                "since": at,
                "owner": owner,
                "lead": null,
                "assigned_at": at,
                "blocked_by": [],
                "handoffs": []
            })
        };
        let owned: Task =
            serde_json::from_value(legacy("input-required", "agent:h/s/a".into())).unwrap();
        assert_eq!(owned.state(), TaskState::InputRequired);
        assert_eq!(owned.owner(), Some("agent:h/s/a"));
        assert!(owned.assigned_at().is_some());
        assert_eq!(
            owned.attempt(),
            None,
            "a compatibility attempt is not an event id a writer may name"
        );

        let orphaned: Task =
            serde_json::from_value(legacy("working", serde_json::Value::Null)).unwrap();
        assert_eq!(orphaned.state(), TaskState::Working);
        assert_eq!(orphaned.owner(), None);

        let finished: Task =
            serde_json::from_value(legacy("completed", "agent:h/s/a".into())).unwrap();
        assert_eq!(finished.state(), TaskState::Completed);
        assert_eq!(finished.owner_or_finisher(), Some("agent:h/s/a"));
    }

    #[test]
    fn a_pre_attempt_takeover_without_re_still_folds_as_written() {
        let old = "agent:h/s/a";
        let new = "agent:h/s/a-2";
        let first = assign_ev(old, old).into_event();
        let mut events = vec![first.clone()];
        events.extend(handoff_evidence(new, old, Some((true, None))));
        let takeover = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: new.into(),
                lead: None,
            }),
        )
        .task("task:p/1")
        .into_event();
        events.push(takeover);
        let s = State::fold(&events);
        assert_eq!(s.owner_of("task:p/1"), Some(new));
    }

    #[test]
    fn a_terminal_state_of_a_task_never_created_does_not_create_it() {
        let done = task_ev(
            "agent:h/s/a",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .into_event();
        let s = State::fold(&[done]);
        assert!(!s.tasks.contains_key("task:p/1"));
    }

    #[test]
    fn a_no_op_state_or_release_write_does_not_create_the_task() {
        let ownerless = task_ev(
            "agent:h/s/a",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .into_event();
        let submitted = task_ev(
            "agent:h/s/a",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Submitted,
                reason: None,
            }),
        )
        .into_event();
        let s = State::fold(&[ownerless, submitted]);
        assert!(!s.tasks.contains_key("task:p/1"));
    }

    #[test]
    fn a_dependency_or_handoff_of_a_task_never_created_does_not_create_it() {
        let dep = task_ev(
            "agent:h/s/a",
            Known::DepAdded(Dep {
                on: "task:p/0".into(),
            }),
        )
        .into_event();
        let handoff = task_ev(
            "agent:h/s/a",
            Known::Handoff(Handoff {
                to: "agent:h/s/b".into(),
                next: "continue".into(),
                done: None,
                evidence: Vec::new(),
                learned: None,
            }),
        )
        .into_event();
        let s = State::fold(&[dep.clone(), handoff.clone()]);
        assert!(!s.tasks.contains_key("task:p/1"));

        let created = task_ev(
            "agent:h/s/a",
            Known::TaskCreated(TaskCreated {
                title: "created after its metadata".into(),
                url: None,
            }),
        )
        .into_event();
        let s = State::fold(&[dep, handoff, created]);
        assert!(s.tasks["task:p/1"].blocked_by.is_empty());
        assert!(s.tasks["task:p/1"].handoffs.is_empty());
    }

    #[test]
    fn a_second_assignment_is_refused_in_the_fold() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let second = assign_ev(b, b).into_event();
        let s = State::fold(&[first, second]);
        assert_eq!(s.owner_of("task:p/1"), Some(a));
    }

    /// #1222: `task done` (and a cancel or fail) resolves the task's blockers, on a replay of an
    /// old log too; another task's blocker stays.
    #[test]
    fn a_task_that_ends_resolves_its_blockers() {
        let owner = "agent:h/s/a";
        let blocker = |task: &str| {
            agent_ev(Known::BlockerRaised(BlockerRaised {
                agent: None,
                what: "wait".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }))
            .task(task)
            .into_event()
        };
        for state in [TaskState::Completed, TaskState::Canceled, TaskState::Failed] {
            let assigned = agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: owner.into(),
                lead: None,
            }))
            .task("task:p/1")
            .into_event();
            let ended = agent_ev(Known::TaskState(TaskStateChanged {
                state,
                reason: None,
            }))
            .task("task:p/1")
            .re(&assigned.id)
            .into_event();
            let s = State::fold(&[
                up_ev(owner),
                assigned,
                blocker("task:p/1"),
                blocker("task:p/2"),
                ended,
            ]);
            assert!(s.tasks["task:p/1"].state().is_terminal(), "{state:?}");
            let left: Vec<_> = s.blockers.values().map(|b| b.task.as_deref()).collect();
            assert_eq!(left, [Some("task:p/2")], "{state:?}");
        }
    }

    /// #3241: one task of each kind of wait, and one that has none.
    #[test]
    fn a_waiting_task_says_for_whom_and_never_guesses_that_it_is_outside() {
        let now = Utc::now();
        let ago = |m: i64| now - chrono::Duration::minutes(m);
        let agent = |n: &str| format!("agent:studio/acme/{n}");
        let mut s = State::default();
        let mut n = 0;
        let mut put = |s: &mut State,
                       by: &str,
                       kind: &str,
                       task: Option<&str>,
                       m: i64,
                       data: serde_json::Value| {
            n += 1;
            let who = by.split(':').next().unwrap();
            let mut e = serde_json::json!({"id": format!("e{n:03}"), "v": 1, "ts": ago(m),
                "actor": {"kind": who, "id": by}, "project": "acme/shop", "type": kind,
                "data": data});
            if let Some(task) = task {
                e["task"] = serde_json::json!(task);
            }
            s.apply(&serde_json::from_value(e).unwrap());
        };
        let tasks = [
            (
                "task:acme/shop#41",
                "payments-implementer",
                "Card payments: a sandbox key",
            ),
            (
                "task:acme/shop#44",
                "search-implementer",
                "Search: rebuild the index",
            ),
            (
                "task:acme/shop#47",
                "checkout-implementer",
                "Checkout: choose the shipping price",
            ),
            (
                "task:acme/shop#52",
                "notes-writer",
                "Release notes for June",
            ),
            (
                "task:acme/shop#55",
                "reviews-implementer",
                "Search: rank by reviews",
            ),
            (
                "task:acme/shop#58",
                "theme-implementer",
                "Dark theme: contrast of prices",
            ),
        ];
        for (task, name, title) in tasks {
            let a = agent(name);
            let up = serde_json::json!({"agent": a, "host": "studio", "state": "idle"});
            put(&mut s, "host:studio", "agent.up", None, 300, up);
            let made = serde_json::json!({"title": title});
            put(&mut s, "human:p", "task.created", Some(task), 290, made);
            let given = serde_json::json!({"agent": a});
            put(&mut s, "human:p", "task.assigned", Some(task), 280, given);
        }
        let working = serde_json::json!({"agent": agent("theme-implementer"), "state": "working"});
        put(&mut s, "host:studio", "agent.state", None, 5, working);
        let held = [
            (
                "task:acme/shop#41",
                "payments-implementer",
                190,
                serde_json::json!({
                "what": "a sandbox key for the test payments", "owner": "Acme Pay support",
                "unblocks_when": "they send the key", "wake_at": now + chrono::Duration::minutes(95)}),
            ),
            (
                "task:acme/shop#44",
                "search-implementer",
                40,
                serde_json::json!({
                "what": "the new index fields", "owner": agent("catalogue-lead")}),
            ),
            (
                "task:acme/shop#47",
                "checkout-implementer",
                65,
                serde_json::json!({
                "what": "free shipping from which price", "owner": "human:owner"}),
            ),
            (
                "task:acme/shop#52",
                "notes-writer",
                25,
                serde_json::json!({
                "what": "the list of what changed"}),
            ),
        ];
        for (task, name, m, data) in held {
            put(&mut s, &agent(name), "blocker.raised", Some(task), m, data);
        }
        let after = serde_json::json!({"on": "task:acme/shop#44"});
        put(
            &mut s,
            "human:p",
            "task.dep.added",
            Some("task:acme/shop#55"),
            30,
            after,
        );

        let of = |s: &State, n: u32| {
            let id = format!("task:acme/shop#{n}");
            s.task_wait(&id, &s.tasks[&id])
        };
        let said = |s: &State, n: u32| {
            let w = of(s, n)
                .unwrap_or_else(|| panic!("no wait on {n}: {:?} {:?}", s.blockers, s.tasks.keys()));
            (w.kind, w.who.clone())
        };
        use TaskWaitKind::*;
        let who = |w: &str| Some(w.to_string());
        assert_eq!(said(&s, 41), (Outside, who("Acme Pay support")));
        assert_eq!(said(&s, 44), (Inside, who("catalogue-lead")));
        assert_eq!(said(&s, 47), (Operator, None));
        assert_eq!(said(&s, 52), (NotSaid, None));
        assert_eq!(said(&s, 55), (Inside, who("acme/shop#44")));
        assert_eq!(of(&s, 58), None);
        let outside = of(&s, 41).unwrap();
        assert!(outside.idle && outside.again.is_some());
        let text = outside.to_string();
        assert!(
            text.starts_with("waits for Acme Pay support, outside the fleet, since "),
            "{text}"
        );
        assert!(text.contains(", looked at again "), "{text}");
        assert!(text.ends_with("; no agent works on it"), "{text}");
        let at = |t: DateTime<Utc>| t.format("%H:%MZ").to_string();
        let w = of(&s, 44).unwrap();
        let since = w.since.unwrap();
        assert_eq!(
            w.short(since),
            format!("Waits for catalogue-lead · since {}", at(since))
        );
        let tomorrow = w.short(since + chrono::Duration::days(1));
        assert!(
            tomorrow.contains(&since.format("%-d %b").to_string()),
            "{tomorrow}"
        );
        let listed = of(&s, 41).unwrap().short(now);
        assert!(
            listed.starts_with("Waits for Acme Pay support, outside the fleet · since "),
            "{listed}"
        );
        assert!(listed.contains(" · next look "), "{listed}");
        assert!(listed.ends_with(" · no agent works on it"), "{listed}");
        let listed = of(&s, 47).unwrap().short(now);
        assert!(
            listed.starts_with("Waits for the operator · since "),
            "{listed}"
        );
        assert!(
            !listed.contains("look") && !listed.contains("agent"),
            "{listed}"
        );
        assert_eq!(of(&s, 55).unwrap().short(now), "Waits for acme/shop#44");
        let listed = of(&s, 52).unwrap().short(now);
        assert!(
            listed.starts_with("Waits, for whom is not said · since "),
            "{listed}"
        );
        let text = of(&s, 52).unwrap().to_string();
        assert!(text.contains("no time is set to look again"), "{text}");
        assert!(!text.contains("outside"), "{text}");

        // An open question alone, with its owner at work and at rest.
        let mut asking = s.clone();
        let q = serde_json::json!({"question": "which price?", "options": ["One", "Two"]});
        put(
            &mut asking,
            &agent("theme-implementer"),
            "ask.raised",
            Some("task:acme/shop#58"),
            1,
            q,
        );
        let w = of(&asking, 58).unwrap();
        assert!(w.kind == Operator && !w.holds, "{w:?}");
        let listed = crate::ui::tasks(&asking, false, now);
        let row = listed
            .lines()
            .find(|l| l.starts_with("task:acme/shop#58"))
            .unwrap();
        assert!(
            row.contains("working") && listed.contains("Waits for the operator"),
            "{listed}"
        );
        let shown = crate::ui::task(&asking, "task:acme/shop#58", now).unwrap();
        assert!(shown.contains("state     working"), "{shown}");
        let idle = serde_json::json!({"agent": agent("theme-implementer"), "state": "idle"});
        put(&mut asking, "host:studio", "agent.state", None, 1, idle);
        assert!(of(&asking, 58).unwrap().holds);
        assert!(of(&s, 41).unwrap().holds);

        // What the command line says, and that the stored state stays.
        let listed = crate::ui::tasks(&s, false, now);
        assert!(
            listed.contains("waits") && listed.contains("Waits for catalogue-lead · since "),
            "{listed}"
        );
        let shown = crate::ui::task(&s, "task:acme/shop#41", now).unwrap();
        assert!(
            shown.contains("state     waiting") && shown.contains("owner=Acme Pay support"),
            "{shown}"
        );
        let under = crate::ui::waiting_tasks(&s, now);
        assert!(under.starts_with("\nTASKS THAT WAIT\n"));
        let mut queued = s.clone();
        let made = serde_json::json!({"title": "later"});
        put(
            &mut queued,
            "human:p",
            "task.created",
            Some("task:acme/shop#60"),
            9,
            made,
        );
        let after = serde_json::json!({"on": "task:acme/shop#44"});
        put(
            &mut queued,
            "human:p",
            "task.dep.added",
            Some("task:acme/shop#60"),
            8,
            after,
        );
        assert!(of(&queued, 60).is_some());
        assert_eq!(crate::ui::waiting_tasks(&queued, now), under);
        assert_eq!(
            s.tasks["task:acme/shop#41"].state(),
            crate::event::TaskState::Working
        );

        // Of several blockers: the operator, else outside, else not said, else inside.
        let mut more = s.clone();
        let notes = agent("notes-writer");
        let on = |owner: Option<&str>| serde_json::json!({"what": "more", "owner": owner});
        put(
            &mut more,
            &notes,
            "blocker.raised",
            Some("task:acme/shop#52"),
            3,
            on(Some("search-implementer")),
        );
        assert_eq!(said(&more, 52), (NotSaid, None));
        put(
            &mut more,
            &notes,
            "blocker.raised",
            Some("task:acme/shop#52"),
            2,
            on(Some("the printer")),
        );
        assert_eq!(said(&more, 52), (Outside, who("the printer")));
        put(
            &mut more,
            &notes,
            "blocker.raised",
            Some("task:acme/shop#52"),
            1,
            on(Some("operator")),
        );
        assert_eq!(said(&more, 52), (Operator, None));

        // An owner agent that is gone works on nothing; one named as the party stays inside.
        let mut gone = s.clone();
        gone.agents.remove(&agent("payments-implementer"));
        gone.agents.remove(&agent("search-implementer"));
        assert!(of(&gone, 41).unwrap().idle);
        let on = serde_json::json!({"what": "its index", "owner": agent("search-implementer")});
        put(
            &mut gone,
            &agent("notes-writer"),
            "blocker.raised",
            Some("task:acme/shop#58"),
            1,
            on,
        );
        assert_eq!(said(&gone, 58), (Inside, who("search-implementer")));

        // A task whose owner agent works is not said to have none.
        let working =
            serde_json::json!({"agent": agent("payments-implementer"), "state": "working"});
        put(&mut s, "host:studio", "agent.state", None, 1, working);
        let text = of(&s, 41).unwrap().to_string();
        assert!(!text.contains("no agent works"), "{text}");

        // An open card to the operator comes before an outside party on the same task.
        let asked = serde_json::json!({"question": "pay for the key?", "options": ["Yes", "No"]});
        put(
            &mut s,
            &agent("payments-implementer"),
            "ask.raised",
            Some("task:acme/shop#41"),
            1,
            asked,
        );
        assert_eq!(said(&s, 41), (Operator, None));

        // A task that ended waits for nobody.
        let done = serde_json::json!({"state": "completed"});
        put(
            &mut s,
            &agent("checkout-implementer"),
            "task.state",
            Some("task:acme/shop#47"),
            1,
            done,
        );
        assert_eq!(of(&s, 47), None);
    }

    /// #2576: a lead keeps an agent of its own at rest on purpose.
    #[test]
    fn a_word_that_an_agent_rests_on_purpose_counts_from_above_it_and_ends() {
        let (lead, worker, other) = ("agent:h/s/lead", "agent:h/s/w", "agent:h/s/x");
        let at = |m: i64| DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::minutes(m);
        let event = |m: i64, by: &str, kind: &str, data: serde_json::Value| -> Event {
            let who = by.split(':').next().unwrap();
            serde_json::from_value(serde_json::json!({"id": format!("e{m:03}"), "v": 1,
                "ts": at(m), "actor": {"kind": who, "id": by}, "project": "p", "type": kind,
                "data": data}))
            .unwrap()
        };
        let mut log = Vec::new();
        for (m, a) in [(1, lead), (2, worker), (3, other)] {
            let up = serde_json::json!({"agent": a, "host": "h", "state": "idle"});
            log.push(event(m, "host:h", "agent.up", up));
        }
        for (m, a, level) in [(4, lead, "domain-lead"), (5, other, "domain-lead")] {
            let role = serde_json::json!({"agent": a, "level": level});
            log.push(event(m, "human:p", "agent.role", role));
        }
        let role = serde_json::json!({"agent": worker, "level": "implementer", "lead": lead});
        log.push(event(6, "human:p", "agent.role", role));
        let keep = |m: i64, by: &str| {
            let data = serde_json::json!({"agent": worker, "what": "kept for a trial"});
            event(m, by, "blocker.raised", data)
        };
        let with = |more: Vec<Event>| State::fold(&[log.clone(), more].concat());
        let kept = |s: &State| s.kept(worker, at(60)).map(|(id, _)| id.to_string());

        assert_eq!(kept(&with(vec![keep(10, lead)])).as_deref(), Some("e010"));
        assert_eq!(
            kept(&with(vec![keep(10, "human:p")])).as_deref(),
            Some("e010")
        );
        for by in [other, worker] {
            let s = with(vec![keep(10, by)]);
            assert!(s.blockers.is_empty(), "{by} is not above it");
        }
        let s = with(vec![keep(10, lead)]);
        assert!(s.wait_of(lead).is_none(), "it is no wait of the lead's own");
        assert!(s.wait_of(worker).is_none());
        let text = crate::doctor::held(&s, worker, at(60)).unwrap();
        assert_eq!(text, "held: kept for a trial · until 1970-01-08T00:10Z");

        // It outlasts a turn, and ends with a task given after it, an unblock or a retire.
        let state = |m: i64, to: &str| {
            let data = serde_json::json!({"agent": worker, "state": to});
            event(m, "host:h", "agent.state", data)
        };
        let s = with(vec![
            keep(10, lead),
            state(20, "working"),
            state(30, "idle"),
        ]);
        assert!(kept(&s).is_some());
        let mut given = event(
            20,
            lead,
            "task.assigned",
            serde_json::json!({"agent": worker}),
        );
        given.task = Some("task:p/1".into());
        assert_eq!(kept(&with(vec![keep(10, lead), given.clone()])), None);
        let mut done = event(
            30,
            worker,
            "task.state",
            serde_json::json!({"state": "completed"}),
        );
        done.task = Some("task:p/1".into());
        let s = with(vec![keep(10, lead), given.clone(), done]);
        assert!(s.tasks["task:p/1"].state().is_terminal());
        assert_eq!(kept(&s), None, "it does not come back with the task's end");
        let s = with(vec![given, keep(10, lead)]);
        assert!(s.blockers.is_empty(), "a word that came late is no news");
        let mut ended = event(20, lead, "blocker.resolved", serde_json::json!({}));
        ended.re = Some("e010".into());
        assert_eq!(kept(&with(vec![keep(10, lead), ended])), None);
        let down = event(
            20,
            "host:h",
            "agent.down",
            serde_json::json!({"agent": worker}),
        );
        let s = with(vec![keep(10, lead), down]);
        assert!(
            crate::doctor::held(&s, worker, at(60)).is_none(),
            "it keeps no tree of an agent that is gone"
        );

        // An agent has one word: nothing that ends the later one brings the earlier back.
        let until = |m: i64, wake: i64| {
            let data = serde_json::json!({"agent": worker, "what": "w", "wake_at": at(wake)});
            event(m, lead, "blocker.raised", data)
        };
        let s = with(vec![until(10, 500), until(20, 100)]);
        let word = |s: &State, m: i64| s.kept(worker, at(m)).map(|(id, _)| id.to_string());
        assert_eq!(word(&s, 99).as_deref(), Some("e020"));
        assert_eq!(word(&s, 100), None, "its time is over");
        let mut ended = event(30, lead, "blocker.resolved", serde_json::json!({}));
        ended.re = Some("e020".into());
        let s = with(vec![until(10, 500), until(20, 100), ended]);
        assert_eq!(word(&s, 40), None);
        let s = with(vec![until(20, 100), until(10, 500)]);
        assert_eq!(word(&s, 99).as_deref(), Some("e020"), "the older came late");
        assert_eq!(word(&s, 100), None);
        // A state that holds both, of a binary from before that rule: the latest decides alone.
        let mut both = with(vec![until(10, 500)]);
        let old = both.blockers.clone();
        both = with(vec![until(20, 100)]);
        both.blockers.extend(old);
        assert_eq!(word(&both, 99).as_deref(), Some("e020"));
        assert_eq!(word(&both, 100), None);
        // One that names no time ends after 7 days, for every reader.
        let s = with(vec![keep(10, lead)]);
        let week = 7 * 24 * 60 + 10;
        assert!(word(&s, week - 1).is_some() && word(&s, week).is_none());
        assert!(crate::doctor::held(&s, worker, at(week)).is_none());

        // A task the root may act on waits while its owner is kept, and is news after it.
        let root = "agent:h/s/root";
        let root_role = serde_json::json!({"agent": root, "level": "root-coordinator"});
        let up = serde_json::json!({"agent": root, "host": "h", "state": "idle"});
        let lone = serde_json::json!({"agent": worker, "level": "implementer", "lead": root});
        let mut mine = event(
            9,
            root,
            "task.assigned",
            serde_json::json!({"agent": worker}),
        );
        mine.task = Some("task:p/2".into());
        let mut kept = until(20, 100);
        (kept.actor.id, kept.id) = (root.into(), "e020".into());
        let s = with(vec![
            event(7, "host:h", "agent.up", up),
            event(7, "human:p", "agent.role", root_role),
            event(8, "human:p", "agent.role", lone),
            mine,
            kept,
        ]);
        let work = |m: i64| s.coordinator_work_ids(at(m)).len();
        assert_eq!((work(99), work(100)), (0, 1));
    }

    #[test]
    fn a_blocker_of_the_old_shape_reads_and_is_what_is_written() {
        let old = serde_json::json!({"what": "w"});
        let d: BlockerRaised = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(d.agent, None);
        assert_eq!(serde_json::to_value(&d).unwrap(), old);
        let kept: Blocker = serde_json::from_value(serde_json::json!({"task": null, "what": "w",
            "owner": null, "unblocks_when": null, "by": "agent:h/s/a",
            "since": "2026-12-31T00:00:00Z"}))
        .unwrap();
        assert_eq!(kept.agent, None);
        assert!(serde_json::to_value(&kept).unwrap().get("agent").is_none());
    }

    #[test]
    fn a_gone_owner_releases_open_tasks_and_resolves_their_blockers() {
        let owner = "agent:h/s/a";
        let blocker = |task: &str| {
            agent_ev(Known::BlockerRaised(BlockerRaised {
                agent: None,
                what: "wait".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }))
            .task(task)
            .into_event()
        };
        let events: Vec<Event> = [
            up_ev(owner),
            agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: owner.into(),
                lead: None,
            }))
            .into_event(),
            blocker("task:p/1"),
            blocker("task:p/2"),
            ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: owner.into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        ]
        .into();
        let s = State::fold(&events);
        assert_eq!(s.owner_of("task:p/1"), None);
        assert_eq!(
            s.blockers.len(),
            1,
            "only the blocker on the released task resolves"
        );
        assert_eq!(
            s.blockers.values().next().and_then(|b| b.task.as_deref()),
            Some("task:p/2")
        );
    }

    #[test]
    fn a_late_answer_spares_a_replacement_that_has_since_gone_down_again() {
        let owner = "agent:h/s/a";
        let up = |pane: &str| {
            by(
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: owner.into(),
                    host: "h".into(),
                    kind: None,
                    pane: Some(pane.into()),
                    state: AgentState::Idle,
                }),
            )
            .into_event()
        };
        let assigned = agent_ev(Known::TaskAssigned(TaskAssigned {
            expect: None,
            agent: owner.into(),
            lead: None,
        }))
        .into_event();
        let req = by(
            "agent:h/s/lead",
            Known::RetireRequested(RetireRequested {
                agent: owner.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        );
        let id = req.id.clone();
        let down = by(
            "host:h",
            Known::AgentDown(AgentDown {
                agent: owner.into(),
                session: None,
                reason: None,
            }),
        )
        .into_event();
        let result = by(
            "host:h",
            Known::RetireResult(RetireResult::new(
                owner.into(),
                RetireOutcome::Retired,
                "t".into(),
            )),
        )
        .re(&id)
        .into_event();
        let mut s = State::default();
        // A domain lead's task survives `agent.down`.
        for e in [up("p1"), assigned, req.into_event(), up("p2")] {
            s.apply(&e);
        }
        s.roles.insert(
            owner.into(),
            Role {
                level: crate::event::Level::DomainLead,
                lead: None,
                domain: None,
                by: owner.into(),
                since: chrono::Utc::now(),
            },
        );
        s.apply(&down);
        s.apply(&result);
        assert_eq!(s.owner_of("task:p/1"), Some(owner));
        assert!(!s.retires[&id].removed());
    }

    #[test]
    fn an_older_hosts_keep_answer_releases_nothing() {
        let owner = "agent:h/s/a";
        let assigned = agent_ev(Known::TaskAssigned(TaskAssigned {
            expect: None,
            agent: owner.into(),
            lead: None,
        }))
        .into_event();
        let req = by(
            "agent:h/s/lead",
            Known::RetireRequested(RetireRequested {
                agent: owner.into(),
                host: "h".into(),
                decide: Some("keep".into()),
                rule: None,
                replace_lead: None,
            }),
        );
        let id = req.id.clone();
        let result = by(
            "host:h",
            Known::RetireResult(RetireResult {
                agent: owner.into(),
                ok: true,
                outcome: None,
                text: "kept".into(),
            }),
        )
        .re(&id)
        .into_event();
        let s = State::fold(&[assigned, req.into_event(), result]);
        assert_eq!(s.owner_of("task:p/1"), Some(owner));
    }

    #[test]
    fn a_retired_owner_releases_open_tasks_but_a_refused_retire_does_not() {
        let owner = "agent:h/s/a";
        let retire = |outcomes: &[RetireOutcome], re_up: bool| {
            let assigned = agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: owner.into(),
                lead: None,
            }))
            .into_event();
            let blocker = agent_ev(Known::BlockerRaised(BlockerRaised {
                agent: None,
                what: "wait".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            }))
            .into_event();
            let req = by(
                "agent:h/s/lead",
                Known::RetireRequested(RetireRequested {
                    agent: owner.into(),
                    host: "h".into(),
                    decide: None,
                    rule: None,
                    replace_lead: None,
                }),
            );
            let id = req.id.clone();
            let results = outcomes.iter().map(|outcome| {
                by(
                    "host:h",
                    Known::RetireResult(RetireResult::new(owner.into(), *outcome, "t".into())),
                )
                .re(&id)
                .into_event()
            });
            let up = |pane: &str| {
                by(
                    "host:h",
                    Known::AgentUp(AgentUp {
                        agent: owner.into(),
                        host: "h".into(),
                        kind: None,
                        pane: Some(pane.into()),
                        state: AgentState::Idle,
                    }),
                )
                .into_event()
            };
            let mut events = vec![up("p1"), assigned, blocker, req.into_event()];
            if re_up {
                events.push(up("p2"));
            }
            events.extend(results);
            State::fold(&events)
        };
        // Kept, refused and expired answers release nothing; nor does a late `retired` for
        // a life that has since been replaced (#507).
        for (outcome, re_up) in [
            (RetireOutcome::Kept, false),
            (RetireOutcome::Expired, false),
            (RetireOutcome::Retired, true),
        ] {
            let s = retire(&[outcome], re_up);
            assert_eq!(s.owner_of("task:p/1"), Some(owner), "{outcome:?} {re_up}");
        }
        let refused = retire(&[RetireOutcome::Refused], false);
        assert_eq!(refused.owner_of("task:p/1"), Some(owner));
        assert_eq!(refused.blockers.len(), 1);
        let retired = retire(&[RetireOutcome::Retired], false);
        assert_eq!(retired.owner_of("task:p/1"), None);
        assert!(retired.blockers.is_empty());
        // A retire that ran after another session said `expired` releases all the same (#572).
        let late = retire(&[RetireOutcome::Expired, RetireOutcome::Retired], false);
        assert_eq!(late.owner_of("task:p/1"), None);
        assert!(late.blockers.is_empty());
        let replaced = retire(&[RetireOutcome::Expired, RetireOutcome::Retired], true);
        assert_eq!(replaced.owner_of("task:p/1"), Some(owner));
    }

    #[test]
    fn an_implementation_leads_task_is_released_on_down() {
        let owner = "agent:h/s/lead";
        let events: Vec<Event> = [
            up_ev(owner),
            role(owner, Level::ImplementationLead),
            agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: owner.into(),
                lead: None,
            }))
            .into_event(),
            ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: owner.into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        ]
        .into();
        let s = State::fold(&events);
        assert_eq!(s.owner_of("task:p/1"), None);
    }

    #[test]
    fn a_domain_or_root_leads_task_survives_down_but_not_an_explicit_retire() {
        for level in [Level::DomainLead, Level::RootCoordinator] {
            let owner = "agent:h/s/lead";
            let down = |s: &mut State| {
                s.apply(
                    &ev(
                        ActorKind::Host,
                        Known::AgentDown(AgentDown {
                            agent: owner.into(),
                            reason: None,
                            session: None,
                        }),
                    )
                    .into_event(),
                );
            };
            let assign = |s: &mut State| {
                s.apply(&role(owner, level));
                s.apply(
                    &agent_ev(Known::TaskAssigned(TaskAssigned {
                        expect: None,
                        agent: owner.into(),
                        lead: None,
                    }))
                    .into_event(),
                );
            };

            let mut restarted = State::default();
            assign(&mut restarted);
            down(&mut restarted);
            assert_eq!(
                restarted.owner_of("task:p/1"),
                Some(owner),
                "{level} comes back under the same id"
            );
            restarted.apply(
                &ev(
                    ActorKind::Host,
                    Known::AgentUp(AgentUp {
                        agent: owner.into(),
                        host: "h".into(),
                        kind: None,
                        state: AgentState::Idle,
                        pane: None,
                    }),
                )
                .into_event(),
            );
            assert_eq!(restarted.owner_of("task:p/1"), Some(owner));

            let mut retired = State::default();
            assign(&mut retired);
            let req = by(
                "agent:h/s/root",
                Known::RetireRequested(RetireRequested {
                    agent: owner.into(),
                    host: "h".into(),
                    decide: None,
                    rule: None,
                    replace_lead: Some("respawn of a broken pane".into()),
                }),
            );
            let id = req.id.clone();
            retired.apply(&req.into_event());
            retired.apply(
                &by(
                    "host:h",
                    Known::RetireResult(RetireResult {
                        agent: owner.into(),
                        ok: true,
                        outcome: None,
                        text: "retired".into(),
                    }),
                )
                .re(&id)
                .into_event(),
            );
            assert_eq!(
                retired.owner_of("task:p/1"),
                None,
                "a replacement retire releases even a {level}'s task"
            );
        }
    }

    #[test]
    fn releasing_a_dead_owners_task_clears_its_assignment_age() {
        let mut s = State::default();
        s.apply(&up_ev("agent:h/s/gone"));
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/gone".into(),
                lead: None,
            }))
            .into_event(),
        );
        assert!(s.tasks["task:p/1"].assigned_at().is_some());
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: "agent:h/s/gone".into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        assert_eq!(s.owner_of("task:p/1"), None);
        assert_eq!(s.tasks["task:p/1"].assigned_at(), None);
    }

    #[test]
    fn orphaned_open_tasks_are_open_tasks_whose_owner_is_not_a_live_agent() {
        let mut s = State::default();
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/gone".into(),
                lead: None,
            }))
            .into_event(),
        );
        s.apply(
            &task_ev(
                "agent:h/s/gone",
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
            )
            .into_event(),
        );
        assert_eq!(
            s.orphaned_tasks(),
            vec!["task:p/1"],
            "ownerless is orphaned too: the fold itself may have released a dead owner"
        );
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/gone".into(),
                lead: None,
            }))
            .into_event(),
        );
        assert_eq!(s.orphaned_tasks(), vec!["task:p/1"]);
        s.apply(&role("agent:h/s/lead", Level::DomainLead));
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/lead".into(),
                lead: None,
            }))
            .task("task:p/2")
            .into_event(),
        );
        assert_eq!(
            s.orphaned_tasks(),
            vec!["task:p/1", "task:p/2"],
            "a lead with no live agent is part of the backlog sweep"
        );
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: "agent:h/s/gone".into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event(),
        );
        assert_eq!(
            s.orphaned_tasks(),
            vec!["task:p/2"],
            "a live owner is not orphaned"
        );
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: "agent:h/s/lead".into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event(),
        );
        assert!(s.orphaned_tasks().is_empty());
    }

    #[test]
    fn a_never_assigned_submitted_task_is_queued_work_not_orphaned() {
        let mut s = State::default();
        s.apply(
            &agent_ev(Known::TaskCreated(TaskCreated {
                title: "queued".into(),
                url: None,
            }))
            .into_event(),
        );
        assert!(
            s.orphaned_tasks().is_empty(),
            "a submitted task that never had an owner is queued work, not orphaned"
        );
    }

    #[test]
    fn a_down_orphans_what_only_a_retire_ends() {
        // #785: GitHub is the record — a record's task waits for its close as an orphan. A
        // down is a gap the agent may come back from: every task waits. A retire ends the
        // bare ones.
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event(),
        );
        let assign = |task: &str| {
            agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: a.into(),
                lead: None,
            }))
            .task(task)
            .into_event()
        };
        s.apply(&assign("task:p/1"));
        s.apply(&assign("task:p/fix"));
        s.apply(&assign("task:x/review"));
        s.tasks.get_mut("task:x/review").unwrap().url =
            Some("https://github.com/o/p/issues/7".into());
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: a.into(),
                    reason: Some("gone from herdr".into()),
                    session: None,
                }),
            )
            .into_event(),
        );
        for id in ["task:p/1", "task:p/fix", "task:x/review"] {
            assert!(
                matches!(s.tasks[id].phase, TaskPhase::Orphaned { .. }),
                "{id} orphans on a down, record or not"
            );
        }
        let req = ev(
            ActorKind::Agent,
            Known::RetireRequested(RetireRequested {
                agent: a.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        )
        .into_event();
        let re = req.id.clone();
        s.apply(&req);
        s.apply(
            &from(
                "host:h",
                Known::RetireResult(RetireResult {
                    agent: a.into(),
                    ok: true,
                    outcome: Some(RetireOutcome::Retired),
                    text: "done".into(),
                }),
            )
            .re(&re)
            .into_event(),
        );
        assert!(
            matches!(
                s.tasks["task:p/fix"].phase,
                TaskPhase::Finished {
                    outcome: TaskOutcome::Canceled,
                    ..
                }
            ),
            "a bare task ends canceled with the retire"
        );
        assert!(
            matches!(s.tasks["task:p/1"].phase, TaskPhase::Orphaned { .. }),
            "an issue task still waits on its record"
        );
        assert!(
            matches!(s.tasks["task:x/review"].phase, TaskPhase::Orphaned { .. }),
            "a url-named record keeps the task waiting too"
        );
        assert_eq!(
            s.tasks["task:p/fix"].owner_or_last_owner(),
            Some(a),
            "the close remembers who it ended with"
        );
    }

    #[test]
    fn a_bare_task_waited_through_a_down_reopens_when_the_owner_comes_back() {
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event(),
        );
        let assigned = assign_ev(a, a).task("task:p/fix").into_event();
        s.apply(&assigned);
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentDown(AgentDown {
                    agent: a.into(),
                    reason: Some("gone from herdr".into()),
                    session: None,
                }),
            )
            .into_event(),
        );
        assert!(matches!(
            s.tasks["task:p/fix"].phase,
            TaskPhase::Orphaned { .. }
        ));
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Working,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event(),
        );
        let reclaim = assign_ev(a, a).task("task:p/fix").into_event();
        s.apply(&reclaim);
        assert!(matches!(
            s.tasks["task:p/fix"].phase,
            TaskPhase::Owned { .. }
        ));
        s.apply(
            &task_ev(
                a,
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
            )
            .task("task:p/fix")
            .re(&reclaim.id)
            .into_event(),
        );
        assert_eq!(s.tasks["task:p/fix"].state(), TaskState::Completed);
    }

    #[test]
    fn a_released_bare_task_still_ends_with_its_owner() {
        // Already orphaned when the owner retires is still bare: nothing to wait on (#785).
        let a = "agent:h/s/a";
        let mut s = State::default();
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event(),
        );
        let assign = |task: &str| {
            agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: a.into(),
                lead: None,
            }))
            .task(task)
            .into_event()
        };
        let bare = assign("task:p/fix");
        let issue = assign("task:p/2");
        s.apply(&bare);
        s.apply(&issue);
        for t in [&bare, &issue] {
            s.apply(
                &agent_ev(Known::TaskUnassigned(TaskUnassigned { reason: None }))
                    .task(t.task.clone().unwrap())
                    .re(&t.id)
                    .into_event(),
            );
        }
        assert!(matches!(
            s.tasks["task:p/fix"].phase,
            TaskPhase::Orphaned { .. }
        ));
        let req = ev(
            ActorKind::Agent,
            Known::RetireRequested(RetireRequested {
                agent: a.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        )
        .into_event();
        let re = req.id.clone();
        s.apply(&req);
        s.apply(
            &from(
                "host:h",
                Known::RetireResult(RetireResult {
                    agent: a.into(),
                    ok: true,
                    outcome: Some(RetireOutcome::Retired),
                    text: "done".into(),
                }),
            )
            .re(&re)
            .into_event(),
        );
        assert!(
            matches!(
                s.tasks["task:p/fix"].phase,
                TaskPhase::Finished {
                    outcome: TaskOutcome::Canceled,
                    ..
                }
            ),
            "a released bare task ends with its last owner's retire"
        );
        assert!(
            matches!(s.tasks["task:p/2"].phase, TaskPhase::Orphaned { .. }),
            "a record still waits on its close"
        );
    }

    #[test]
    fn an_owner_ended_bare_task_reopens_naming_the_assignment() {
        // No closing `task.state` exists to name: the reclaim names the ended assignment.
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let mut s = State::default();
        s.apply(
            &ev(
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: Some("w:1".into()),
                }),
            )
            .into_event(),
        );
        let assigned = assign_ev(a, a).task("task:p/fix").into_event();
        s.apply(&assigned);
        let req = ev(
            ActorKind::Agent,
            Known::RetireRequested(RetireRequested {
                agent: a.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        )
        .into_event();
        let re = req.id.clone();
        s.apply(&req);
        s.apply(
            &from(
                "host:h",
                Known::RetireResult(RetireResult {
                    agent: a.into(),
                    ok: true,
                    outcome: Some(RetireOutcome::Retired),
                    text: "done".into(),
                }),
            )
            .re(&re)
            .into_event(),
        );
        let claim = |re: Option<&str>| {
            let mut e = assign_ev(b, b).task("task:p/fix");
            if let Some(re) = re {
                e = e.re(re);
            }
            e.into_event()
        };
        assert_eq!(
            s.refuses_task_event(&claim(None)).as_deref(),
            Some("the reclaim must name the terminal state it reopens")
        );
        assert_eq!(s.refuses_task_event(&claim(Some(&assigned.id))), None);
    }

    #[test]
    fn a_retire_ends_the_retiring_agents_bare_tasks() {
        let b = "agent:h/s/b";
        let mut s = State::default();
        let assign = |task: &str| {
            agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: b.into(),
                lead: None,
            }))
            .task(task)
            .into_event()
        };
        s.apply(&assign("task:p/3"));
        s.apply(&assign("task:p/fix"));
        let req = ev(
            ActorKind::Agent,
            Known::RetireRequested(RetireRequested {
                agent: b.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        )
        .into_event();
        let re = req.id.clone();
        s.apply(&req);
        s.apply(
            &from(
                "host:h",
                Known::RetireResult(RetireResult {
                    agent: b.into(),
                    ok: true,
                    outcome: Some(RetireOutcome::Retired),
                    text: "done".into(),
                }),
            )
            .re(&re)
            .into_event(),
        );
        assert!(matches!(
            s.tasks["task:p/3"].phase,
            TaskPhase::Orphaned { .. }
        ));
        assert!(matches!(
            s.tasks["task:p/fix"].phase,
            TaskPhase::Finished {
                outcome: TaskOutcome::Canceled,
                ..
            }
        ));
    }

    #[test]
    fn reclaiming_a_finished_task_reopens_it() {
        let mut s = State::default();
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/a".into(),
                lead: None,
            }))
            .into_event(),
        );
        s.apply(
            &agent_ev(Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }))
            .into_event(),
        );
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/b".into(),
                lead: None,
            }))
            .into_event(),
        );
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
        assert_eq!(s.owner_of("task:p/1"), Some("agent:h/s/b"));
    }

    #[test]
    fn a_claim_naming_an_old_attempt_does_not_reopen_a_finished_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let done = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&first.id)
        .into_event();
        let stale_claim = assign_ev(b, b).re(&first.id).into_event();
        let s = State::fold(&[first, done, stale_claim]);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Completed);
        assert_eq!(s.owner_of("task:p/1"), None);
    }

    #[test]
    fn a_claim_without_the_close_does_not_reopen_a_finished_task() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let done = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&first.id)
        .into_event();
        let close = done.id.clone();
        let s = State::fold(&[first, done]);

        let stale_claim = assign_ev(b, b).into_event();
        assert_eq!(
            s.refuses_task_event(&stale_claim).as_deref(),
            Some("the reclaim must name the terminal state it reopens"),
            "a claim decided before the close must not reopen it"
        );
        let stale_claim = assign_ev(b, b).re("some-other-close").into_event();
        assert_eq!(
            s.refuses_task_event(&stale_claim).as_deref(),
            Some("the reclaim must name the terminal state it reopens")
        );

        let reclaim = assign_ev(b, b).re(&close).into_event();
        assert_eq!(s.refuses_task_event(&reclaim), None);
    }

    #[test]
    fn a_pre_attempt_foreign_orphan_sweep_still_folds_as_written() {
        let owner = "agent:h/s/a";
        let sweeper = "agent:h/s/sweeper";
        let assigned = assign_ev(owner, owner).into_event();
        let release = task_ev(
            sweeper,
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .into_event();
        let cancel = task_ev(
            sweeper,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Canceled,
                reason: None,
            }),
        )
        .into_event();
        let s = State::fold(&[assigned, release, cancel]);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Canceled);
        assert_eq!(s.owner_of("task:p/1"), None);
    }

    #[test]
    fn a_pre_attempt_reclaim_of_a_finished_task_still_folds_as_written() {
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        let first = assign_ev(a, a).into_event();
        let done = task_ev(
            a,
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .re(&first.id)
        .into_event();
        let legacy_reclaim = assign_ev(b, b).into_event();
        let s = State::fold(&[first, done, legacy_reclaim]);
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
        assert_eq!(s.owner_of("task:p/1"), Some(b));
    }

    #[test]
    fn first_task_created_names_the_task() {
        let mut s = State::default();
        let created = |title: &str| {
            agent_ev(Known::TaskCreated(TaskCreated {
                title: title.into(),
                url: None,
            }))
            .into_event()
        };
        s.apply(&created("winner"));
        s.apply(&created("loser"));
        assert_eq!(s.tasks["task:p/1"].title, "winner");
    }

    #[test]
    fn a_finished_task_stays_finished_on_a_bare_state_event() {
        let mut s = State::default();
        s.apply(
            &agent_ev(Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: "agent:h/s/a".into(),
                lead: None,
            }))
            .into_event(),
        );
        s.apply(
            &agent_ev(Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }))
            .into_event(),
        );
        s.apply(
            &agent_ev(Known::TaskState(TaskStateChanged {
                state: TaskState::Working,
                reason: None,
            }))
            .into_event(),
        );
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Completed);
        assert_eq!(
            s.owner_of("task:p/1"),
            None,
            "a finished task has no live owner"
        );
    }

    #[test]
    fn deps_accumulate_per_task() {
        let created = agent_ev(Known::TaskCreated(TaskCreated {
            title: "t".into(),
            url: None,
        }))
        .into_event();
        let mut events = vec![created];
        events.extend((0..20).map(|i| {
            agent_ev(Known::DepAdded(Dep {
                on: format!("task:p/{i}"),
            }))
            .into_event()
        }));
        assert_eq!(State::fold(&events).tasks["task:p/1"].blocked_by.len(), 20);
    }

    #[test]
    fn a_task_record_is_its_issue_or_the_url_its_record_names() {
        let mut checkouts = BTreeMap::from([
            ("o/app".to_string(), PathBuf::from("/a")),
            ("o/tool".to_string(), PathBuf::from("/b")),
        ]);
        let rec = |id: &str, url: Option<&str>| record_of(id, url, &checkouts);
        assert_eq!(
            rec("task:app/12", None),
            Some(Record {
                repo: "o/app".into(),
                kind: RecordKind::Issue,
                n: 12,
            })
        );
        assert_eq!(rec("task:app/fix-the-thing", None), None, "named work");
        assert_eq!(rec("task:gone/1", None), None, "no connected repo names it");
        assert_eq!(
            rec("task:tool/1", Some("https://elsewhere/o/tool/issues/1")),
            Some(Record {
                repo: "o/tool".into(),
                kind: RecordKind::Issue,
                n: 1,
            }),
            "a url that is no github record falls back to the id"
        );
        checkouts.insert("x/app".to_string(), PathBuf::from("/c"));
        assert_eq!(
            record_of("task:app/12", None, &checkouts),
            None,
            "two connected repositories share the name"
        );
        assert_eq!(
            record_of(
                "task:app/12",
                Some("https://github.com/x/app/issues/12"),
                &checkouts
            ),
            Some(Record {
                repo: "x/app".into(),
                kind: RecordKind::Issue,
                n: 12,
            }),
            "the url names its repository"
        );
        assert_eq!(
            record_of(
                "task:app/rev",
                Some("https://github.com/o/app/pull/7"),
                &checkouts
            ),
            Some(Record {
                repo: "o/app".into(),
                kind: RecordKind::Pull,
                n: 7,
            })
        );
    }

    /// A `task.created` envelope for `task` from the generic writer.
    fn created_ev(task: &str, url: Option<&str>) -> Envelope<Known> {
        agent_ev(Known::TaskCreated(TaskCreated {
            title: task.into(),
            url: url.map(str::to_string),
        }))
        .task(task)
    }

    /// #456: one issue is one task. Opening a second task for a record an open task already
    /// tracks — the proof its url or its digit slug carries — is refused at creation, so
    /// `task add` in the wrong project cannot split one issue into two tasks. A closed task
    /// is no bar: the work may start again. A pull request is never proof: serial review
    /// rounds of one PR are several tasks by design.
    #[test]
    fn a_duplicate_issue_record_is_refused_at_creation() {
        let url = "https://github.com/o/app/issues/7";
        let mut s = State::default();
        host_serves(&mut s, "h", &["o/app"]);
        // The open task: the digit-slug one a spawn assigns, proven by the connected repo.
        s.apply(&created_ev("task:app/7", None).into_event());
        s.apply(
            &assign_ev("agent:h/s/a", "agent:h/s/a")
                .task("task:app/7")
                .into_event(),
        );

        // The live-example duplicate: `task add` in the wrong project, the same issue url.
        let dup = created_ev("task:default/7", Some(url)).into_event();
        let why = s.refuses_task_event(&dup).unwrap_or_default();
        assert!(
            why.contains("task:app/7"),
            "the refusal names the task that already tracks it: {why}"
        );

        // The other direction: the url-carrying task open first, the digit task second.
        let mut s2 = State::default();
        host_serves(&mut s2, "h", &["o/app"]);
        s2.apply(&created_ev("task:default/7", Some(url)).into_event());
        assert!(
            s2.refuses_task_event(&created_ev("task:app/7", None).into_event())
                .is_some(),
            "the digit task duplicating a url-proven one is refused too"
        );

        // A closed task is no bar: the issue may be worked again.
        let mut s3 = State::default();
        host_serves(&mut s3, "h", &["o/app"]);
        s3.apply(&created_ev("task:app/7", None).into_event());
        s3.apply(
            &assign_ev("agent:h/s/a", "agent:h/s/a")
                .task("task:app/7")
                .into_event(),
        );
        s3.apply(
            &agent_ev(Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }))
            .task("task:app/7")
            .into_event(),
        );
        assert_eq!(
            s3.refuses_task_event(&created_ev("task:default/7", Some(url)).into_event()),
            None,
            "a terminal task does not bar the record's next round"
        );

        // A pull request is never proof: serial review rounds share it by design.
        let mut s4 = State::default();
        s4.apply(
            &created_ev("task:app/rv-7", Some("https://github.com/o/app/pull/7")).into_event(),
        );
        assert_eq!(
            s4.refuses_task_event(
                &created_ev("task:app/rv-7b", Some("https://github.com/o/app/pull/7")).into_event()
            ),
            None,
            "the next review round of one pull request is not a duplicate"
        );

        // No proof, no refusal: a digit task of an unconnected project with no url.
        assert_eq!(
            s.refuses_task_event(&created_ev("task:nowhere/7", None).into_event()),
            None
        );
        // A different number or a different repository is different work.
        assert_eq!(
            s.refuses_task_event(
                &created_ev("task:default/8", Some("https://github.com/o/app/issues/8"))
                    .into_event()
            ),
            None
        );
        assert_eq!(
            s.refuses_task_event(
                &created_ev(
                    "task:default/7",
                    Some("https://github.com/o/other/issues/7")
                )
                .into_event()
            ),
            None
        );
        // Not a first sighting: a `task.created` restating an existing task is no creation.
        assert_eq!(
            s.refuses_task_event(&created_ev("task:app/7", Some(url)).into_event()),
            None,
            "restating the same task is not opening a second one"
        );
    }

    /// #456: the fold never refuses — the duplicate check is the sequencer's, so an old log
    /// (or a rollback) folds exactly what was written, duplicates and all.
    #[test]
    fn the_fold_keeps_a_duplicate_pair_as_written() {
        let mut s = State::default();
        host_serves(&mut s, "h", &["o/app"]);
        for e in [
            created_ev("task:app/7", None).into_event(),
            created_ev("task:default/7", Some("https://github.com/o/app/issues/7")).into_event(),
        ] {
            // Applied one at a time, as the fold applies them, with the repository connected:
            // the proof the sequencer would refuse on is present, and the fold still keeps both.
            s.apply(&e);
        }
        assert!(s.tasks.contains_key("task:app/7"));
        assert!(s.tasks.contains_key("task:default/7"));
    }

    /// A lead, a peer and `a` under it, which put a question about `task:p/1` to the lead; then a
    /// letter from `by`.
    fn answered_by(by: &str) -> State {
        let (lead, peer, a) = ("agent:h/s/lead", "agent:h/s/peer", "agent:h/s/a");
        let mut s = State::default();
        let mut at = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
        let mut put = |s: &mut State, by: &str, kind: &str, data: serde_json::Value| {
            at += chrono::Duration::minutes(1);
            let actor = by.split(':').next().unwrap();
            let e = serde_json::json!({"id": crate::event::new_id(), "v": 1, "ts": at,
                "actor": {"kind": actor, "id": by}, "project": "p", "type": kind, "data": data});
            // A letter names no task.
            let mut e = e;
            if kind.starts_with("task.") || kind == "blocker.raised" {
                e["task"] = serde_json::json!("task:p/1");
            }
            s.apply(&serde_json::from_value(e).unwrap());
        };
        for (agent, level, above) in [
            (lead, "domain-lead", None),
            (peer, "implementer", Some(lead)),
            (a, "implementer", Some(lead)),
        ] {
            let up = serde_json::json!({"agent": agent, "host": "h", "state": "idle"});
            put(&mut s, "host:h", "agent.up", up);
            let role = serde_json::json!({"agent": agent, "level": level, "lead": above});
            put(&mut s, "host:h", "agent.role", role);
        }
        let work = serde_json::json!({"agent": a});
        put(&mut s, lead, "task.assigned", work);
        let asked = serde_json::json!({"what": "which one?", "owner": lead});
        put(&mut s, a, "blocker.raised", asked);
        let letter = serde_json::json!({"to": a, "kind": "FYI", "ref": "x", "text": "t"});
        put(&mut s, by, "msg.sent", letter);
        s
    }

    /// #2714: only the lead chain's letter answers a question put to the lead.
    #[test]
    fn only_the_lead_chain_answers_a_blocked_question() {
        let held = |by| answered_by(by).holding("task:p/1").count();
        assert_eq!(held("agent:h/s/peer"), 1, "a peer's letter is no answer");
        assert_eq!(held("agent:h/s/lead"), 0, "its lead's is");
    }

    /// #2714: an answered question blocks nothing anywhere: not the goals' numbers, not the board.
    #[test]
    fn an_answered_question_blocks_neither_the_goals_nor_the_board() {
        for (by, blocked) in [("agent:h/s/peer", true), ("agent:h/s/lead", false)] {
            let s = answered_by(by);
            let row = s.task_row("task:p/1", &s.tasks["task:p/1"]);
            assert_eq!(
                row == Some(crate::state::TaskRow::Blocked),
                blocked,
                "goals: {row:?}"
            );
            let shown = s.board_projection(chrono::DateTime::UNIX_EPOCH, false);
            assert_eq!(!shown.blockers.is_empty(), blocked, "board");
        }
    }

    const ROOT: &str = "agent:h/s/root";
    const LEAD: &str = "agent:h/s/lead";
    const OWNER: &str = "agent:other/s/own";

    fn due_ev(at: Option<&str>) -> Event {
        due_by(LEAD, at)
    }

    fn due_by(actor: &str, at: Option<&str>) -> Event {
        let data = match at {
            Some(at) => serde_json::json!({ "due": at }),
            None => serde_json::json!({}),
        };
        let d: TaskDue = serde_json::from_value(data).unwrap();
        from(actor, Known::TaskDue(d)).task("task:p/1").into_event()
    }

    /// Due `ago` before now.
    fn due_since(s: &mut State, ago: chrono::Duration) {
        s.apply(&due_ev(Some(&(Utc::now() - ago).to_rfc3339())));
    }

    fn down(s: &mut State, agent: &str) {
        let down = AgentDown {
            agent: agent.into(),
            reason: None,
            session: None,
        };
        s.apply(&ev(ActorKind::Host, Known::AgentDown(down)).into_event());
    }

    fn when(t: &str) -> DateTime<Utc> {
        t.parse().unwrap()
    }

    /// A fleet with a coordinator, a lead under it, and `task:p/1` that the lead's agent owns.
    fn fleet() -> State {
        use crate::state::tests::role_led;
        let mut s = State::default();
        for id in [ROOT, LEAD, OWNER] {
            s.apply(&up_ev(id));
        }
        s.apply(&role(ROOT, Level::RootCoordinator));
        s.apply(&role_led(LEAD, Level::DomainLead, Some(ROOT)));
        s.apply(&role_led(OWNER, Level::Implementer, Some(LEAD)));
        let title = TaskCreated {
            title: "renew".into(),
            url: None,
        };
        s.apply(&agent_ev(Known::TaskCreated(title)).into_event());
        let to = TaskAssigned {
            agent: OWNER.into(),
            lead: Some(LEAD.into()),
            expect: None,
        };
        s.apply(
            &from(LEAD, Known::TaskAssigned(to))
                .task("task:p/1")
                .into_event(),
        );
        s
    }

    fn heard(s: &State, now: DateTime<Utc>) -> Vec<String> {
        s.due_rings(now).into_iter().map(|r| r.to).collect()
    }

    /// #2656: a due time given with any zone is kept in UTC, and one with no zone is no event.
    #[test]
    fn a_due_time_needs_a_zone_and_is_kept_in_utc() {
        let mut s = fleet();
        s.apply(&due_ev(Some("2026-03-02T05:00:00+02:00")));
        let due = s.tasks["task:p/1"].due.clone().unwrap();
        assert_eq!(due.at, when("2026-03-02T03:00:00Z"));
        let zoneless = serde_json::json!({ "due": "2026-03-02T05:00:00" });
        assert!(serde_json::from_value::<TaskDue>(zoneless).is_err());
        s.apply(&due_ev(None));
        assert_eq!(s.tasks["task:p/1"].due, None);
    }

    /// A state saved before loads, and a task with no due time is written as it always was.
    #[test]
    fn a_task_without_a_due_time_reads_and_writes_as_before() {
        let s = fleet();
        let written = serde_json::to_value(&s.tasks["task:p/1"]).unwrap();
        assert!(written.get("due").is_none());
        let back: Task = serde_json::from_value(written).unwrap();
        assert_eq!(back.due, None);
        let mut s = fleet();
        s.apply(&due_ev(Some("2026-03-02T03:00:00Z")));
        let t = &s.tasks["task:p/1"];
        let back: Task = serde_json::from_value(serde_json::to_value(t).unwrap()).unwrap();
        assert_eq!(back.due, t.due);
    }

    #[test]
    fn a_due_task_rings_its_owner_once_for_each_whole_day_past_due() {
        let mut s = fleet();
        assert!(
            heard(&s, when("2030-01-01T00:00:00Z")).is_empty(),
            "no due time"
        );
        s.apply(&due_ev(Some("2026-03-02T03:00:00Z")));
        assert!(heard(&s, when("2026-03-02T02:59:59Z")).is_empty());
        let rung = |s: &mut State, at: &str| s.note_due_ring("task:p/1", OWNER, when(at));
        assert_eq!(heard(&s, when("2026-03-02T03:00:00Z")), [OWNER]);
        rung(&mut s, "2026-03-02T04:00:00Z");
        assert!(
            heard(&s, when("2026-03-03T02:59:59Z")).is_empty(),
            "one day, one ring"
        );
        // A clock stepped back over the due time itself, and forward again.
        assert!(heard(&s, when("2026-03-02T02:00:00Z")).is_empty());
        assert!(heard(&s, when("2026-03-02T03:30:00Z")).is_empty());
        assert_eq!(heard(&s, when("2026-03-03T03:00:00Z")), [OWNER]);
        // After an outage: one ring, for the day it is.
        rung(&mut s, "2026-03-09T12:00:00Z");
        assert!(heard(&s, when("2026-03-04T12:00:00Z")).is_empty());
        assert!(heard(&s, when("2026-03-10T02:00:00Z")).is_empty());
        assert_eq!(heard(&s, when("2026-03-10T03:00:00Z")), [OWNER]);
    }

    #[test]
    fn only_who_may_set_a_tasks_goal_sets_its_due_time() {
        let mut s = fleet();
        let stranger = "agent:h/s/stranger";
        s.apply(&up_ev(stranger));
        s.apply(&due_by(stranger, Some("2026-03-02T03:00:00Z")));
        assert_eq!(s.tasks["task:p/1"].due, None);
        for actor in [OWNER, LEAD, ROOT] {
            s.apply(&due_by(actor, None));
            s.apply(&due_by(actor, Some("2026-03-02T03:00:00Z")));
            assert!(s.tasks["task:p/1"].due.is_some(), "{actor}");
        }
    }

    #[test]
    fn an_owner_away_for_a_moment_is_waited_for_and_a_gone_one_is_the_leads() {
        let mut s = fleet();
        due_since(&mut s, chrono::Duration::days(3));
        assert_eq!(heard(&s, Utc::now()), [OWNER]);
        down(&mut s, OWNER);
        assert!(heard(&s, Utc::now()).is_empty(), "a restart rings nobody");
        // Started again after the day's due time: its own, though the down released the task.
        s.apply(&up_ev(OWNER));
        assert_eq!(heard(&s, Utc::now()), [OWNER]);
        down(&mut s, OWNER);
        let later = Utc::now() + chrono::Duration::hours(2);
        assert_eq!(heard(&s, later), [LEAD]);
        // No lead either: the coordinator.
        down(&mut s, LEAD);
        assert_eq!(heard(&s, later), [ROOT]);
    }

    #[test]
    fn a_task_given_up_or_owned_by_a_person_is_the_leads() {
        let mut s = fleet();
        due_since(&mut s, chrono::Duration::days(3));
        let release = TaskUnassigned { reason: None };
        let mut e = from(OWNER, Known::TaskUnassigned(release)).task("task:p/1");
        e.re = s.tasks["task:p/1"].attempt().map(str::to_string);
        s.apply(&e.into_event());
        assert!(s.tasks["task:p/1"].let_go.is_some());
        assert_eq!(heard(&s, Utc::now()), [LEAD]);
        s.tasks.get_mut("task:p/1").unwrap().phase = TaskPhase::Owned {
            owner: "human:op".into(),
            assignment: "a".into(),
            assigned_at: Utc::now(),
            sub: OpenTaskState::Working,
        };
        let rings = s.due_rings(Utc::now());
        assert_eq!((rings.len(), rings[0].to.as_str()), (1, LEAD));
        let text = &rings[0].text;
        assert!(text.contains("human:op holds it and is not rung"), "{text}");
        assert!(!text.contains("nobody has"), "{text}");
    }

    #[test]
    fn a_blocked_task_still_rings_and_an_ended_one_is_silent() {
        let mut s = fleet();
        due_since(&mut s, chrono::Duration::days(3));
        let blocker = BlockerRaised {
            agent: None,
            what: "the key".into(),
            owner: None,
            unblocks_when: None,
            wake_at: None,
            pid: None,
            started: None,
        };
        s.apply(
            &from(OWNER, Known::BlockerRaised(blocker))
                .task("task:p/1")
                .into_event(),
        );
        let ring = &s.due_rings(Utc::now())[0];
        assert!(ring.text.contains("(blocked: the key)"), "{}", ring.text);
        let due = s.tasks["task:p/1"].due.clone();
        let done = TaskStateChanged {
            state: TaskState::Completed,
            reason: None,
        };
        let mut e = from(OWNER, Known::TaskState(done)).task("task:p/1");
        e.re = s.tasks["task:p/1"].attempt().map(str::to_string);
        s.apply(&e.into_event());
        assert!(heard(&s, Utc::now()).is_empty());
        assert_eq!(s.tasks["task:p/1"].due, due, "it outlives the end");
    }

    fn planned(s: &mut State, id: &str, title: &str, by: &str, due: &str) {
        let created = TaskCreated {
            title: title.into(),
            url: None,
        };
        s.apply(&from(by, Known::TaskCreated(created)).task(id).into_event());
        let due = TaskDue {
            due: Some(when(due)),
        };
        s.apply(&from(by, Known::TaskDue(due)).task(id).into_event());
    }

    /// The hub's write of a ring, as the log has it.
    fn ring(s: &mut State, now: DateTime<Utc>) -> Vec<DueRing> {
        let rings = s.due_rings(now);
        for r in &rings {
            s.note_due_ring(&r.task, &r.to, now);
        }
        rings
    }

    /// #3172: what nobody has begun goes to the lead of who planned it, all of it in one message,
    /// and once a day.
    #[test]
    fn due_pieces_nobody_holds_are_one_message_a_day_to_the_lead() {
        let mut s = fleet();
        planned(
            &mut s,
            "task:p/a",
            "the page",
            OWNER,
            "2026-03-02T21:00:00Z",
        );
        planned(
            &mut s,
            "task:p/b",
            "the sound",
            OWNER,
            "2026-03-02T22:00:00Z",
        );
        assert!(ring(&mut s, when("2026-03-02T20:59:00Z")).is_empty());
        let first = ring(&mut s, when("2026-03-02T21:00:00Z"));
        assert_eq!(first.len(), 1);
        assert_eq!(
            (first[0].to.as_str(), first[0].task.as_str()),
            (LEAD, "task:p/a")
        );
        let text = &first[0].text;
        assert!(text.contains("the page: nobody has begun"), "{text}");
        assert!(!text.contains("the sound"), "{text}");
        assert!(ring(&mut s, when("2026-03-02T21:01:00Z")).is_empty());
        // The second one joins at its own time, named first, and the day begins again for both.
        let joined = ring(&mut s, when("2026-03-02T22:00:00Z"));
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].task, "task:p/b");
        assert!(joined[0].text.contains("the page"), "{}", joined[0].text);
        assert!(ring(&mut s, when("2026-03-03T21:59:00Z")).is_empty());
        assert_eq!(ring(&mut s, when("2026-03-03T22:00:00Z")).len(), 1);
        // A state on disk keeps it.
        let kept = serde_json::to_value(&s.tasks["task:p/a"]).unwrap();
        s.tasks
            .insert("task:p/a".into(), serde_json::from_value(kept).unwrap());
        assert!(ring(&mut s, when("2026-03-03T22:01:00Z")).is_empty());
        // Somebody takes one: it is that agent's again, in the words of before.
        let to = TaskAssigned {
            agent: OWNER.into(),
            lead: None,
            expect: None,
        };
        s.apply(
            &from(OWNER, Known::TaskAssigned(to))
                .task("task:p/a")
                .into_event(),
        );
        let taken = ring(&mut s, when("2026-03-04T22:00:00Z"));
        let to: Vec<_> = taken
            .iter()
            .map(|r| (r.to.as_str(), r.task.as_str()))
            .collect();
        assert_eq!(to, [(OWNER, "task:p/a"), (LEAD, "task:p/b")]);
        assert!(taken[0].text.starts_with("due since"), "{}", taken[0].text);
    }

    /// #3172: a task that ended takes words about that end, from who may end it, and nothing
    /// else moves; a new claim forgets them.
    #[test]
    fn words_after_the_end_change_the_kept_reason_only() {
        let mut s = fleet();
        let state = |state, reason: Option<&str>| TaskStateChanged {
            state,
            reason: reason.map(str::to_string),
        };
        let write = |by: &str, d: TaskStateChanged, re: Option<&str>| {
            let mut e = from(by, Known::TaskState(d)).task("task:p/1");
            e.re = re.map(str::to_string);
            e.into_event()
        };
        let words = TaskStateChanged::later(TaskState::Completed, "all");
        let attempt = s.tasks["task:p/1"].attempt().unwrap().to_string();
        let early = write(OWNER, words.clone(), Some(&attempt));
        assert!(s.refuses_task_event(&early).unwrap().contains("not ended"));
        s.apply(&write(
            OWNER,
            state(TaskState::Completed, Some("rest: the page")),
            Some(&attempt),
        ));
        let ended = s.tasks["task:p/1"].clone();
        assert_eq!(ended.reason.as_deref(), Some("rest: the page"));
        let back: Task = serde_json::from_value(serde_json::to_value(&ended).unwrap()).unwrap();
        assert_eq!(back, ended);
        let end = ended.terminal().unwrap().to_string();
        let refused = [
            write(OWNER, words.clone(), Some(&attempt)),
            write(OWNER, words.clone(), None),
            write("agent:h/s/other", words.clone(), Some(&end)),
            write(
                OWNER,
                TaskStateChanged::later(TaskState::Failed, "all"),
                Some(&end),
            ),
            write(OWNER, state(TaskState::Completed, Some("all")), Some(&end)),
        ];
        for e in refused {
            assert!(s.refuses_task_event(&e).is_some(), "{e:?}");
            s.apply(&e);
            assert_eq!(s.tasks["task:p/1"], ended);
        }
        for by in [OWNER, LEAD, ROOT] {
            let e = write(by, words.clone(), Some(&end));
            assert_eq!(s.refuses_task_event(&e), None, "{by}");
        }
        s.apply(&write(OWNER, words, Some(&end)));
        let after = s.tasks["task:p/1"].clone();
        assert_eq!(after.reason.as_deref(), Some("all"));
        assert_eq!((&after.phase, after.since), (&ended.phase, ended.since));
        let claim = TaskAssigned {
            agent: OWNER.into(),
            lead: None,
            expect: None,
        };
        let mut claim = from(OWNER, Known::TaskAssigned(claim)).task("task:p/1");
        claim.re = Some(end);
        s.apply(&claim.into_event());
        assert_eq!(s.tasks["task:p/1"].reason, None);
    }
}
